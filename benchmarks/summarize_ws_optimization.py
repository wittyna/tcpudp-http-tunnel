"""Validate alternating before/after runs and generate an optimization report."""
import argparse
import csv
import hashlib
import json
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prefix", default="ws-opt-final")
    args = parser.parse_args()
    directory = ROOT / "benchmarks/results"
    manifest = json.loads((directory / f"{args.prefix}-manifest.json").read_text())
    runs = manifest["runs"]
    expected = {(s, v, i) for s in manifest["scenarios"] for v in ("before", "after") for i in range(3)}
    keys = [(r["scenario"], r["variant"], r["round"]) for r in runs]
    assert len(keys) == len(set(keys)) and set(keys) == expected, "Incomplete or duplicate runs"
    groups = {}
    for run in runs:
        path = directory / run["csv"]
        assert hashlib.sha256(path.read_bytes()).hexdigest() == run["sha256"], path
        rows = list(csv.DictReader(path.open()))
        workloads = {"cold_ready", "warm_ready", "rtt_64b", "rtt_16k", "upload", "download", "duplex", "mixed"}
        rtt = manifest["scenarios"][run["scenario"]][2]
        if rtt == 0:
            workloads.add("slowreader")
        assert len(rows) == len(workloads) and {r["workload"] for r in rows} == workloads, path
        for row in rows:
            assert row["label"] == path.stem and row["repeat"] == "0" and row["mode"] == "https2"
            assert int(row["rtt_ms"]) == rtt
            assert int(row["bandwidth_mbps"]) == (1000 if rtt else 0)
            row["round"] = run["round"]
        groups.setdefault((run["scenario"], run["variant"]), []).extend(rows)

    def values(scenario, variant, workload, metric):
        rows = sorted((r for r in groups[scenario, variant] if r["workload"] == workload), key=lambda r: r["round"])
        if metric == "cpu_per_gib":
            return [float(r["cpu_cores"]) * float(r["seconds"]) * 2**30 /
                    (int(r["upload_bytes"]) + int(r["download_bytes"])) for r in rows]
        return [float(r[metric]) for r in rows]

    def compare(scenario, workload, metric):
        before = values(scenario, "before", workload, metric)
        after = values(scenario, "after", workload, metric)
        return median(before), median(after), median((a / b - 1) * 100 for b, a in zip(before, after))

    names = {"ws-lan": "WSS 正向 / 本机", "ws-wan40": "WSS 正向 / WAN 模型",
             "ws-reverse-lan": "WSS 反向 / 本机", "http-lan": "HTTPS H2 正向 / 本机"}
    report = f"""# 0.3.1 优化：与 0.3.0 交替对照

日期：{manifest['date'][:10]}（Asia/Shanghai）。环境为 macOS ARM64 / Apple M1 Max、Rust 1.95.0、两层真实 Nginx 1.28.0、TLS。旧程序是已交付的 0.3.0 原始二进制，所有测量使用同一个基准驱动和相同配置。每个场景 3 轮，顺序为旧→新、新→旧、旧→新；串行运行，期间没有编译或功能测试。

本轮保留的优化：

1. 服务端 WS 升级后的流直接交给认证与业务帧处理，删除中间的双向内存管道及复制任务，减少逐字节复制、缓冲和任务唤醒。
2. WS 单次写入上限从 65536 调整为 65541 字节，使 64 KiB DATA 加 5 字节帧头能放入一个 WS 消息。接收帧/消息上限仍为 128 KiB，写队列仍有界。
3. 合并认证挑战、客户端证明和路由元数据的零碎写入。协议字节顺序、认证校验和发送业务数据前必须确认身份的规则不变。

反向隧道转交给监听任务后，HTTP/WS 任务等待其完成，再释放连接名额。新增测试专门覆盖该生命周期，避免优化后绕过物理连接上限。

## 吞吐与 CPU 成本

每种持续负载 3 秒。上传/下载为应用有效载荷，全双工为两个方向合计；计时包括排空。吞吐和 CPU 单位成本是三次中位数，变化列是每轮新旧比值的中位数，因此可能不等于两个中位数的比值。CPU 成本为客户端、服务端、两层 Nginx 的合计 CPU 秒 / GiB，不含压测驱动；不是单个服务器进程的 CPU。

| 场景 | 负载 | 旧 Mbps | 新 Mbps | 吞吐变化 | 旧 CPU秒/GiB | 新 CPU秒/GiB | CPU成本变化 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
"""
    for scenario in manifest["scenarios"]:
        for workload in ("upload", "download", "duplex"):
            b, a, delta = compare(scenario, workload, "mbps")
            cb, ca, cd = compare(scenario, workload, "cpu_per_gib")
            report += f"| {names[scenario]} | {workload} | {b:.1f} | {a:.1f} | {delta:+.1f}% | {cb:.2f} | {ca:.2f} | {cd:+.1f}% |\n"
    report += """
## 延迟及满载表现

本机空闲 RTT 每轮 150 个样本，WAN 每轮 20 个；建立耗时每轮 10 个，含新数据隧道握手、认证、路由和目标就绪响应，控制连接已建立。`mixed` 为 8 路下载加一条 64B 探针。表中 p95 为三轮 p95 的中位数；满载样本少，不能解释为长期尾延迟保证。

| 场景 | 旧空闲 p95 ms | 新空闲 p95 ms | 旧建立 p50 ms | 新建立 p50 ms | 旧满载 p95 ms | 新满载 p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
"""
    for scenario in manifest["scenarios"]:
        numbers = []
        for workload, metric in (("rtt_64b", "p95_ms"), ("warm_ready", "p50_ms"), ("mixed", "p95_ms")):
            numbers.extend(compare(scenario, workload, metric)[:2])
        report += f"| {names[scenario]} | " + " | ".join(f"{n:.3f}" for n in numbers) + " |\n"
    report += """
| 场景 / 版本 | 三轮满载探针样本数 | 慢读探针 p95 ms | 最大合计 RSS 采样 MiB |
| --- | --- | ---: | ---: |
"""
    for scenario in manifest["scenarios"]:
        for variant in ("before", "after"):
            rows = groups[scenario, variant]
            samples = "/".join(str(int(v)) for v in values(scenario, variant, "mixed", "samples"))
            slow = "未测" if scenario == "ws-wan40" else f"{median(values(scenario, variant, 'slowreader', 'p95_ms')):.3f}"
            rss = max(float(r["rss_kib"]) for r in rows) / 1024
            report += f"| {names[scenario]} / {'0.3.0' if variant == 'before' else '0.3.1'} | {samples} | {slow} | {rss:.1f} |\n"
    report += """
本轮优化主要针对复制和调度成本，没有加入业务限速。满载探针延迟仍明显高于空闲，不能宣称已经解决饱和排队或所有场景都更快。独立 WS 连接仍共享代理、CPU、网卡和实际链路；大量传输时需要保障 SSH 响应，可在部署侧为交互业务预留带宽或隔离负载，不能单靠增大缓冲。

WAN 是应用层每方向 1 Gbps、RTT 40 ms 的有界整形模型，不模拟丢包、TCP 拥塞控制或真实公网连接握手。该模型的全局队列会人为放大停止读取造成的跨连接阻塞，因此只在本机场景运行 slowreader。RSS 是负载后的进程合计采样，不是峰值或理论上限。短时三轮对照用于判断优化方向，没有进行长期统计显著性检验或原生 Linux amd64 性能测试。

WS 场景的 `mode=https2` 表示入口支持 TLS/H2，实际 WSS 使用 HTTP/1.1 Upgrade；HTTP 回退场景才使用 H2 配对 POST。所有场景的 Nginx 上游为 HTTP/1.1。

## 兼容性与交付验证

- fmt、Clippy `-D warnings`、57 项普通测试和 2 项真实 Nginx 测试通过，共 59 项。涵盖认证、回退、多端口、双向/半关闭、限额、心跳、超时、重启和取消。
- Linux amd64 静态 musl 程序在 Docker amd64 模拟环境通过 20 项 lib、10 项 runtime 测试和三轮启动/SIGTERM；没有原生 amd64 性能或 systemd 开机验证。
- 专用 `/helloworld → /tunnel` 配置分别验证 0.3.1 两端、0.3.1 服务端/0.3.0 客户端、0.3.0 服务端/0.3.1 客户端三种组合；每种均覆盖 WSS、HTTP/2 回退和 HTTP/1.1 回退，三路各传输 256 KiB 并验证半关闭。
- 原客户端 URL、密钥、三个端口映射及 Nginx 配置保持兼容。已有 0.3.0 部署替换两端程序并重启即可；已配置 WS 的 Nginx 不需要再改。没有访问或修改线上服务器。

## 原始数据与复现

```sh
cargo build --release --locked --bin tcp-http-tunnel --example perf
python3 benchmarks/run_ws_optimization.py --before /path/to/extracted-0.3.0 --prefix ws-opt-retest
python3 benchmarks/summarize_ws_optimization.py --prefix ws-opt-retest
```

旧版本目录应含 `tcp-http-tunnel`，新版本默认使用 `target/release`。每次复测指定新前缀，脚本拒绝覆盖已有结果。清单记录程序版本、SHA-256、每轮 CSV 及其摘要；CSV/log 均随源码包保存。测量期间应关闭其他构建或压测任务。

"""
    report += f"清单：`results/{args.prefix}-manifest.json`。共 {len(runs)} 次独立运行、{sum(len(rows) for rows in groups.values())} 条指标记录。\n\n"
    for variant, info in manifest["binaries"].items():
        report += f"- {variant} / {info['version']}: `{info['sha256']}`\n"
    path = ROOT / "benchmarks/WS_OPTIMIZATION.md"
    path.write_text(report)
    print(path)
    for scenario in manifest["scenarios"]:
        for workload in ("upload", "download", "duplex"):
            print(scenario, workload, "Mbps:", compare(scenario, workload, "mbps"),
                  "CPU seconds/GiB:", compare(scenario, workload, "cpu_per_gib"))


if __name__ == "__main__":
    main()
