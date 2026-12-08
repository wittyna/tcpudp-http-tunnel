"""Validate 0.3.2 probe-burst and transfer measurements and write a separate report."""
import argparse
import csv
import hashlib
import json
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parents[1]


def load_runs(prefix, directory, rounds, workloads=None):
    manifest = json.loads((directory / f'{prefix}-manifest.json').read_text())
    expected = {(s, v, i) for s in manifest['scenarios'] for v in ('before', 'after') for i in range(rounds)}
    keys = [(r['scenario'], r['variant'], r['round']) for r in manifest['runs']]
    assert len(keys) == len(set(keys)) and set(keys) == expected, 'Incomplete or duplicate runs'
    groups = {}
    for run in manifest['runs']:
        path = directory / run['csv']
        assert hashlib.sha256(path.read_bytes()).hexdigest() == run['sha256'], path
        rows = list(csv.DictReader(path.open()))
        if workloads:
            rtt = manifest['scenarios'][run['scenario']][2]
            expected_workloads = set(workloads) | ({'slowreader'} if rtt == 0 else set())
            assert len(rows) == len(expected_workloads) and {r['workload'] for r in rows} == expected_workloads
            for row in rows:
                assert row['label'] == path.stem and row['repeat'] == '0' and row['mode'] == 'https2'
                assert int(row['rtt_ms']) == rtt and int(row['bandwidth_mbps']) == (1000 if rtt else 0)
        else:
            assert len(rows) == 1 and rows[0]['connections'] == '32'
            assert rows[0]['version'] == ('0.3.1' if run['variant'] == 'before' else '0.3.2')
            assert rows[0]['ws_attempts'] == ('32' if run['variant'] == 'before' else '1')
        for row in rows:
            row['round'] = run['round']
        groups.setdefault((run['scenario'], run['variant']), []).extend(rows)
    return manifest, groups


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--transfer-prefix', default='ws-probe-opt-final')
    parser.add_argument('--burst-prefix', default='probe-burst-final')
    parser.add_argument('--upload-prefix', default='probe-upload-diagnostic')
    args = parser.parse_args()
    results = ROOT / 'benchmarks/results'
    transfer, groups = load_runs(args.transfer_prefix, results, 3,
        {'cold_ready', 'warm_ready', 'rtt_64b', 'rtt_16k', 'upload', 'download', 'duplex', 'mixed'})
    burst, probes = load_runs(args.burst_prefix, results, 3)
    diagnostic = json.loads((results / f'{args.upload_prefix}-manifest.json').read_text())
    assert diagnostic['duration_ms'] == 10000
    assert len(diagnostic['runs']) == 6
    assert {(r['variant'], r['round']) for r in diagnostic['runs']} == {(v, i) for v in ('before', 'after') for i in range(3)}
    longer_upload = {'before': [], 'after': []}
    for run in sorted(diagnostic['runs'], key=lambda r: r['round']):
        path = results / run['csv']
        assert hashlib.sha256(path.read_bytes()).hexdigest() == run['sha256']
        assert diagnostic['binaries'][run['variant']] == transfer['binaries'][run['variant']]['sha256']
        rows = list(csv.DictReader(path.open()))
        assert len(rows) == 2 and {r['workload'] for r in rows} == {'cold_ready', 'upload'}
        assert all(r['label'] == path.stem and r['mode'] == 'https2' and r['rtt_ms'] == '0' for r in rows)
        longer_upload[run['variant']].append(float(next(r['mbps'] for r in rows if r['workload'] == 'upload')))

    def values(scenario, variant, workload, metric):
        rows = sorted((r for r in groups[scenario, variant] if r['workload'] == workload), key=lambda r: r['round'])
        if metric == 'cpu_per_gib':
            return [float(r['cpu_cores']) * float(r['seconds']) * 2**30 /
                    (int(r['upload_bytes']) + int(r['download_bytes'])) for r in rows]
        return [float(r[metric]) for r in rows]

    def compare(scenario, workload, metric):
        before = values(scenario, 'before', workload, metric)
        after = values(scenario, 'after', workload, metric)
        return median(before), median(after), median((a / b - 1) * 100 for b, a in zip(before, after))

    text = f'''# 0.3.2：合并并发 WS 探测

日期：{transfer['date'][:10]}，Asia/Shanghai。对照版本为已交付的 0.3.1。此轮改进集中在客户端自动模式的协议发现，不改变转发数据路径、WS 字节协议、认证或配置格式。

首次使用或 HTTP 回退缓存 60 秒到期时，同一 Client 只允许一个 WS 能力探测。等待者共享其发现结果；确认支持 WS 后，握手继续并行。单个探测取消会释放锁，客户端关闭会唤醒全部等待者。Client 内部的锁等待预算包含正在进行的探测，避免短 connect_timeout 与探测超时同时到期而提前拒绝等待者；统一程序外层的总建连超时仍生效，没有延长用户配置的总期限。认证失败、证书失败、错误的 101 证明仍直接报错，不缓存为 HTTP。

在已知支持 WS 时同时发出的请求，可能在代理刚失去 WS 能力时各自失败；此优化不声称消除所有在途失败。HTTP 缓存有效期和自动探测最多 2 秒的预算保持原值。

## 并发探测的可重复对照

使用同一份 `examples/probe_burst.rs` 分别链接 0.3.1、0.3.2 源码。32 个任务共享一个 Client，同时发起连接；全部回退 HTTP/1.1，并各自校验 4 KiB 原样回显，随后验证缓存内连接不再探测。每场景 3 轮，交替旧→新、新→旧、旧→新。

这是本机模拟代理，只测协议选择与重复建连开销，不是生产入口或真实 Nginx 的延迟。表中耗时包括连接建立和回显；各指标取三轮中位数。

| 模拟代理行为 | 旧 WS 探测次数 | 新 WS 探测次数 | 旧 p95 ms | 新 p95 ms |
| --- | ---: | ---: | ---: | ---: |
'''
    names = {'parallel-rejection': '32 路可并行，100 ms 后拒绝 WS',
             'limited-proxy': '只允许 1 个拒绝处理器，每个 40 ms',
             'silent-proxy': '2.5 秒无响应，触发 2 秒探测预算'}
    for scenario in burst['scenarios']:
        row = [median(float(r[m]) for r in probes[scenario, v])
               for m in ('ws_attempts', 'p95_ms') for v in ('before', 'after')]
        text += f'| {names[scenario]} | {row[0]:.0f} | {row[1]:.0f} | {row[2]:.2f} | {row[3]:.2f} |\n'
    text += '''
32 次探测减少为 1 次，减少 96.875% 的重复探测连接。代理能并行拒绝或完全无响应时，首批连接仍需等一次拒绝/超时，不能把这个结果描述成所有连接延迟下降 96.875%。单处理器场景用于演示受限代理的排队成本，不代表 Nginx 默认串行处理升级请求。

## 正常转发的性能回归

macOS ARM64 / Apple M1 Max，Rust 1.95.0，两层真实 Nginx 1.28.0，TLS 和路径改写。WS 场景两端使用 transport=auto，实际走 HTTP/1.1 Upgrade；入口支持 HTTP/2，HTTP 回退场景使用 H2 配对 POST。每个场景 3 轮交替对照，每种持续负载 3 秒，测试期间没有编译或功能测试。

WAN 为应用层有界整形模型：RTT 40 ms，每方向 1 Gbps；不模拟 TCP 握手、拥塞控制或丢包。吞吐是应用有效载荷，双向为两方向合计。CPU 为两端进程与两层 Nginx 合计 CPU 秒/GiB，不含压测驱动。

| 场景 | 负载 | 旧 Mbps | 新 Mbps | 每轮吞吐变化中位数 | 旧 CPU秒/GiB | 新 CPU秒/GiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
'''
    scene_names = {'ws-lan': 'WSS 本机正向', 'ws-wan40': 'WSS WAN 模型',
                   'ws-reverse-lan': 'WSS 本机反向', 'http-lan': 'H2 本机正向'}
    for scenario in transfer['scenarios']:
        for workload in ('upload', 'download', 'duplex'):
            b, a, delta = compare(scenario, workload, 'mbps')
            cb, ca, _ = compare(scenario, workload, 'cpu_per_gib')
            text += f'| {scene_names[scenario]} | {workload} | {b:.1f} | {a:.1f} | {delta:+.1f}% | {cb:.2f} | {ca:.2f} |\n'
    text += '''
| 场景 | 旧空闲 p95 ms | 新空闲 p95 ms | 旧建立 p50 ms | 新建立 p50 ms | 旧满载 p95 ms | 新满载 p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
'''
    for scenario in transfer['scenarios']:
        numbers = []
        for workload, metric in (('rtt_64b', 'p95_ms'), ('warm_ready', 'p50_ms'), ('mixed', 'p95_ms')):
            numbers.extend(compare(scenario, workload, metric)[:2])
        text += f'| {scene_names[scenario]} | ' + ' | '.join(f'{n:.3f}' for n in numbers) + ' |\n'
    text += '''
空闲 RTT 每轮本机 150 样本、WAN 20 样本，建立耗时 10 样本。满载为 8 路下载加 64B 往返探针；短时样本少且波动大，不保证长期尾延迟。以下 RSS 是负载后采样合计，非峰值。

| 场景/版本 | 三轮满载样本数 | 慢读 p95 ms | 最大 RSS 采样 MiB |
| --- | --- | ---: | ---: |
'''
    for scenario in transfer['scenarios']:
        for variant, version in (('before', '0.3.1'), ('after', '0.3.2')):
            samples = '/'.join(str(int(n)) for n in values(scenario, variant, 'mixed', 'samples'))
            slow = '未测' if scenario == 'ws-wan40' else f"{median(values(scenario, variant, 'slowreader', 'p95_ms')):.3f}"
            rss = max(float(r['rss_kib']) for r in groups[scenario, variant]) / 1024
            text += f'| {scene_names[scenario]} / {version} | {samples} | {slow} | {rss:.1f} |\n'
    text += '''
WAN 模型的共享队列会人为放大停读导致的跨连接阻塞，因此 WAN 不运行 slowreader。普通转发路径没有性能改动，此处用于检查回归，不把短时波动当作新的带宽提升。满载排队仍存在，本次不解决链路饱和时的 SSH 尾延迟。
'''
    b, a = longer_upload['before'], longer_upload['after']
    delta = median((new / old - 1) * 100 for old, new in zip(b, a))
    text += f'''
### 上传下降的补充对照

三秒本机正向上传测得每轮变化中位数 -4.2%。因此追加一组预先固定的三轮交替测试，每次只测 10 秒上传，期间不构建或运行功能测试，结束后不再根据结果加测。仍使用同一两层 Nginx、auto/WSS 配置和同一对二进制。

- 0.3.1 三轮 Mbps：{' / '.join(f'{x:.1f}' for x in b)}；中位数 {median(b):.1f}。
- 0.3.2 三轮 Mbps：{' / '.join(f'{x:.1f}' for x in a)}；中位数 {median(a):.1f}。
- 每轮新旧吞吐变化中位数：{delta:+.1f}%。

两组结果都保留，不能只选择有利结果。没有做长期统计显著性检验，不能据此承诺普通传输更快或排除小幅性能差异；本轮明确收益是减少不支持 WS 时的并发探测连接。补充原始数据见 `results/{args.upload_prefix}-manifest.json`。
'''
    text += '''
## 撤回的试验

曾尝试复用 WS 发送 BytesMut 分配。三轮两层 Nginx WSS 交替对照中，上传、下载和双向吞吐的每轮比值中位数分别为 -1.8%、-1.1%、-4.4%，没有稳定收益，已完全撤回；0.3.2 的 src/websocket.rs 与 0.3.1 相同。原始数据保留在 `pilots/ws-reuse-pilot-*`，不把这次试验算成正式版本优化。

## 验证与部署

- fmt、Clippy -D warnings；25 项 lib、10 项 runtime、27 项 legacy tunnel、2 项真实 Nginx 测试通过，共 64 项。新增 5 项覆盖并发发现、缓存过期、恢复并行、取消/关闭、无响应、认证错误和短超时等待预算。
- Linux amd64 静态 musl 构建在 Docker amd64 模拟环境通过 25 项 lib、10 项 runtime 和三次 CLI 启动/SIGTERM。没有原生 Linux 性能或 systemd 开机验证。
- 本地验证三种版本组合：两端 0.3.2、新服务端/0.3.1 客户端、0.3.1 服务端/新客户端。每组验证 `/helloworld → /tunnel`、三路各 256 KiB 双向/半关闭、WSS/H2/H1 回退。
- 客户端 URL、认证密钥、22/3000/3306 映射与 Nginx 配置兼容。升级客户端即可获得本轮改进；Linux 服务端包同步提供。重启会中断旧 TCP 会话。没有访问或修改线上入口。

## 复现与摘要

```sh
cargo build --release --locked --bin tcp-http-tunnel --examples
# 将同一 examples/probe_burst.rs 复制到 0.3.1 源码树并编译该 example。
python3 benchmarks/run_probe_burst.py --before /old/target/release/examples/probe_burst --prefix probe-new-run
python3 benchmarks/run_ws_optimization.py --before /old/bin --ws-mode auto --prefix transfer-new-run
# 补充对照使用相同 perf 参数，但 --workloads upload --duration-ms 10000；固定三轮交替。
python3 benchmarks/summarize_probe_optimization.py --burst-prefix probe-new-run --transfer-prefix transfer-new-run --upload-prefix probe-upload-diagnostic
```

每次指定新的前缀以保留旧数据。清单记录二进制与 CSV 的 SHA-256，全部 CSV/log/manifest 随客户端源码包提供；服务端包附本报告和平台、配置、混合版本验证记录。

'''
    text += f"转发清单：`results/{args.transfer_prefix}-manifest.json`，{len(transfer['runs'])} 次运行、{sum(map(len, groups.values()))} 条指标。探测清单：`results/{args.burst_prefix}-manifest.json`，{len(burst['runs'])} 次运行。\n\n"
    for variant, info in transfer['binaries'].items():
        text += f"- {variant} / {info['version']}: `{info['sha256']}`\n"
    (ROOT / 'benchmarks/PROBE_OPTIMIZATION.md').write_text(text)
    print(text)


if __name__ == '__main__':
    main()
