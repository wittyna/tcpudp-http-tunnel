"""Validate retained 0.4.1 measurements and regenerate their release report."""
import csv
import hashlib
import json
from pathlib import Path
import re
import statistics

ROOT = Path(__file__).resolve().parents[1]
DATA = ROOT / 'benchmarks/pilots'


def sha(p):
    return hashlib.sha256(p.read_bytes()).hexdigest()


def checked(prefix, count):
    m = json.loads((DATA / f'{prefix}-manifest.json').read_text())
    assert len(m['runs']) == count, (prefix, len(m['runs']))
    for r in m['runs']:
        for name, digest in r['files'].items():
            assert sha(DATA / name) == digest, name
        r['data'] = json.loads((DATA / r['result']).read_text())
        if 'duplicates' in r['data']:
            d = r['data']
            assert d['duplicates'] == 0 and 0 <= d['received_in_window'] <= d['received'] <= d['sent']
            assert abs(d['delivered_mbps'] - d['received_in_window'] * d['size'] * 8 / (d['duration_ms'] * 1000)) < 1e-6
    return m


def groups(m):
    for s in dict.fromkeys(r['scenario'] for r in m['runs']):
        yield s, {(r['round'], r['variant']): r['data'] for r in m['runs'] if r['scenario'] == s}


def med(rows, v, k):
    return statistics.median(d[k] for (i, variant), d in rows.items() if variant == v)


def delta(rows, k):
    return statistics.median(100 * (rows[i, 'after'][k] / d[k] - 1)
                             for (i, v), d in rows.items() if v == 'before')


def table(m):
    t = '| 场景 | 旧 Mbps | 新 Mbps | 配对变化 | 旧丢包 % | 新丢包 % | 旧负载 p95 ms | 新负载 p95 ms | 配对 p95 变化 |\n'
    t += '| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n'
    for scene, rows in groups(m):
        t += f"| {scene} | {med(rows,'before','delivered_mbps'):.2f} | {med(rows,'after','delivered_mbps'):.2f} | {delta(rows,'delivered_mbps'):+.1f}% | {med(rows,'before','loss_pct'):.3f} | {med(rows,'after','loss_pct'):.3f} | {med(rows,'before','loaded_p95_ms'):.3f} | {med(rows,'after','loaded_p95_ms'):.3f} | {delta(rows,'loaded_p95_ms'):+.1f}% |\n"
    return t


def main():
    candidate_prefixes = {'udp-reader-v1': 24, 'udp-adaptive-v2': 24, 'udp-adaptive-memory-v2': 6,
                          'udp041-final': 48, 'udp041-small-long': 8, 'udp041-memory': 6}
    candidates = {prefix: checked(prefix, count) for prefix, count in candidate_prefixes.items()}
    final = checked('udp041-retained-main', 42)
    small = checked('udp041-retained-small', 8)
    h2_long = checked('udp041-retained-h2long', 8)
    nginx_long = checked('udp041-retained-nginxlong', 8)
    memory = checked('udp041-retained-memory', 6)
    assert final['binaries'] == small['binaries'] == memory['binaries']
    assert final['binaries'] == h2_long['binaries'] == nginx_long['binaries']
    assert sha(ROOT / 'target/release/tcp-http-tunnel') == final['binaries']['after']
    assert sha(ROOT / 'target/udp-0.4.0-baseline/tcp-http-tunnel') == final['binaries']['before']
    for name, digest in final['sources'].items():
        assert sha(ROOT / name) == digest, name
    assert sha(DATA / 'udp041-buffered-reader-candidate.rs') == candidates['udp041-final']['sources']['src/udp.rs']
    for prefix in ['udp-reader-v1', 'udp-adaptive-v2']:
        assert sha(DATA / f'{prefix}-candidate.rs') == candidates[prefix]['sources']['src/udp.rs']

    text = '''# 0.4.1：UDP 按需缓冲与优化取舍

日期：2026-12-08（Asia/Shanghai）。基线为已发布 0.4.0 归档中的程序。本轮保留 UDP 按需缓冲，**撤回合并读取候选**：它虽然改善部分 HTTP/2 结果，但连续小包的高负载尾延迟明显变差。不能把撤回候选的 HTTP/2 收益归到正式版本。

## 最终改动

监听来源的上传缓冲由约 128 KiB、下载报文缓冲由约 64 KiB，改为各从 8 KiB 起步，随实际报文与就绪批次需要增长；会话内不反复缩容。目标 UDP socket 仍保留完整接收空间，检测超长报文并整包拒绝。心跳帧处理遵守 Tokio 任务预算。

逐帧读取与校验继续使用 0.4.0 的实现；原有 16 个已就绪报文批次上限、立即 flush、来源队列大小、认证、路径、反向转发和 idle 回收不变。TCP 热路径未改动，未新增依赖。每个平台仍只有一个通用包和一个可执行程序，通过 TOML `mode` 选择 server/client。配置格式及 UDP 帧与 0.4.0 兼容，原有三个 TCP 映射保持不变。

## 测量条件

macOS ARM64 / Apple M1 Max 本机回环，使用真实 release CLI；UDP 测试每端固定 4 个 Tokio worker。Nginx 场景经两层 Nginx 1.28.0、TLS 与 `/helloworld → /internal → /tunnel` 改写。各测试依次运行，期间未同时编译或运行本任务其他压测。这不是原生 Linux 性能，也未模拟广域网丢包和拥塞。

常规场景三轮、每次发送 5 秒；小包复核四轮、每次 10 秒，交替 before/after 顺序。发送停止后另接收 350 ms。Mbps 仅统计发送窗口内实际回包；收尾回复只用于丢包与 RTT。丢包率包含收尾结束后仍未到达的包，不能据此定位实际丢包层。每次另采样 200 个 64 字节顺序请求的空闲 RTT；setup 包含启动探测，不能当作网络握手延迟。

低负载为 1200 B / 1 来源 / 10000 pps，高负载为 1200 B / 8 来源 / 总 80000 pps。small-load 为 64 B / 8 来源 / 总 80000 pps；http2-load 直连 HTTPS/2，http1-low 经两层 Nginx HTTPS/1.1，reverse-load 经两层 Nginx 反向 WSS。发送器以至多 16 包的小批次调度，以实际发包数为准。

表中绝对值取各轮中位数，变化取逐轮配对比例中位数，二者可能不同。全部不利结果保留。

## 最终程序的 UDP 对照（42 次常规 + 8 次小包）

'''
    text += table(final) + '\n小包 10 秒复核：\n\n' + table(small)
    text += '\n### HTTP/2 与 Nginx 延长复核（各 8 次）\n\n5 秒试验中 HTTP/2 吞吐的配对中位变化约 -27.4%，Nginx 高负载 p95 约 +23.9%。为核实不利结果，分别追加四轮、每次 10 秒的配对。短测仍保留在前表；长测也不覆盖短测。各轮的过载排队波动较大，不把某组有利结果当作稳定提速承诺。\n\n'
    text += table(h2_long) + '\n' + table(nginx_long)
    text += '\n### 空闲 RTT\n\n| 场景 | 旧空闲 p95 ms | 新空闲 p95 ms | 配对变化 |\n| --- | ---: | ---: | ---: |\n'
    for scene, rows in [*groups(final), *groups(small)]:
        text += f"| {scene} | {med(rows,'before','idle_p95_ms'):.3f} | {med(rows,'after','idle_p95_ms'):.3f} | {delta(rows,'idle_p95_ms'):+.1f}% |\n"

    text += '\n## 128 个空闲 UDP 会话的 RSS（6 次）\n\n使用 WS 与 13..15 字节报文建立 128 个独立来源会话，保持 socket 打开；每次取五个间隔 200 ms 的 `ps` RSS 样本中位数。每端 4 个 worker，三轮交替版本顺序。RSS 包含进程与传输库的实际常驻内存，不等于缓冲预留量；TLS、大报文、持续负载下会不同。\n\n| 轮次 | 0.4.0 两端 RSS MiB | 0.4.1 两端 RSS MiB | 变化 |\n| --- | ---: | ---: | ---: |\n'
    rows = {(r['round'], r['variant']): statistics.median(x['total_kib'] for x in r['data']['samples']) / 1024 for r in memory['runs']}
    changes = []
    for i in range(3):
        b, a = rows[i, 'before'], rows[i, 'after']
        changes.append(100 * (a/b-1))
        text += f'| {i+1} | {b:.2f} | {a:.2f} | {changes[-1]:+.2f}% |\n'
    text += f'\nRSS 配对变化中位数为 **{statistics.median(changes):+.2f}%**。实际 RSS 降幅远小于缓冲预留字节的降幅，报告没有混用这两个概念。\n'

    text += '\n## 撤回的合并读取候选\n\n先做 24 次固定缓冲读取试验，再做 24 次按需缓冲增量试验，最后用候选进行 48 次扩展对照。后者原始前缀为 `udp041-final`，但它是**发布前被撤回的候选**，不是本包程序；所有记录保持原名以保留审计链。候选版本字符串也为开发中的 0.4.1，实际身份以二进制 SHA-256 区分。\n\n### 候选的扩展测试（48 次）\n\n'
    text += table(candidates['udp041-final'])
    text += '\n小包 5 秒测试的配对 p95 增加约 9.7%，于是追加四轮 10 秒测量（下表），配对 p95 增加约 43.6%，决定撤回合并读取。不能用 HTTP/2 的局部收益掩盖这一退化；最终程序已经重新测量。\n\n'
    text += table(candidates['udp041-small-long'])
    text += '\n### 更早的两个候选试验（各 24 次）\n\n第一组以 0.4.0 为基线，只加入固定缓冲合并读取：\n\n' + table(candidates['udp-reader-v1'])
    text += '\n第二组以第一组读取候选为基线，加入按需缓冲；这里的 before 不是 0.4.0：\n\n' + table(candidates['udp-adaptive-v2'])
    text += '\n两个候选阶段另有各六次 RSS 测量；保留在 `udp-adaptive-memory-v2-*` 与 `udp041-memory-*`。最终版 RSS 使用上面独立的 `udp041-retained-memory-*` 数据。\n'

    def tcp_table(prefix):
        m = json.loads((DATA / f'{prefix}-manifest.json').read_text())
        assert len(m['runs']) == 12
        for r in m['runs']:
            assert sha(DATA / r['csv']) == r['sha256'] and sha(DATA / r['log']) == r['log_sha256']
            with (DATA / r['csv']).open() as f:
                rr = {x['workload']: x for x in csv.DictReader(f)}
            r['data'] = {'duplex': float(rr['duplex']['mbps']), 'loaded_mbps': float(rr['mixed']['mbps']), 'p95': float(rr['mixed']['p95_ms'])}
        t = '| 链路 | 旧双向 Mbps | 新双向 Mbps | 配对变化 | 旧满载 p95 ms | 新满载 p95 ms | p95 变化 |\n| --- | ---: | ---: | ---: | ---: | ---: | ---: |\n'
        for scene, rr in groups(m):
            t += f"| {scene} | {med(rr,'before','duplex'):.2f} | {med(rr,'after','duplex'):.2f} | {delta(rr,'duplex'):+.1f}% | {med(rr,'before','p95'):.3f} | {med(rr,'after','p95'):.3f} | {delta(rr,'p95'):+.1f}% |\n"
        return m, t
    tcp, t = tcp_table('udp041-retained-tcp')
    assert tcp['binaries']['after']['sha256'] == final['binaries']['after']
    assert tcp['binaries']['before']['sha256'] == final['binaries']['before']
    text += '\n## 最终程序的 TCP 对照（12 次）\n\n真实通用 CLI、默认 Tokio worker 数，三轮配对；每轮包括空闲 RTT、3 秒双向吞吐、3 秒八路下载加小包探针。\n\n' + t
    _, t = tcp_table('udp041-tcp')
    text += '\n撤回候选也做过 12 次 TCP 对照，单独保留如下，不把它作为最终程序的验证：\n\n' + t

    native = (ROOT / 'target/tests-0.4.1.txt').read_text()
    linux = (ROOT / 'target/linux-amd64-verification.txt').read_text()
    assert sum(map(int, re.findall(r'test result: ok\. (\d+) passed;', native))) == 79
    assert sum(map(int, re.findall(r'test result: ok\. (\d+) passed;', linux))) == 49
    assert final['binaries']['after'] in native
    assert (ROOT / 'target/udp-interop-0.4.1.txt').read_text().count('PASS:') == 12
    text += '''
## 验证与限制

- 最终程序原生 79 项测试通过，包括三个真实 Nginx 测试；fmt 与 Clippy `-D warnings` 通过。候选独有的四项解析器测试随解析器撤回，其 83 项记录另保留为 `udp041-buffered-reader-tests.log`，没有计入最终 79 项。
- Linux amd64 静态 musl 程序在 ARM 主机上的 Docker amd64 模拟环境通过 49 项测试，覆盖 IPv6、真实 65507 字节 UDP、65508 字节整包拒绝；另验证 CLI、配置、启动及 SIGTERM。
- 0.4.0 / 0.4.1 UDP 完成 12 个角色、正反向、WSS/HTTPS1/HTTPS2 混合版本组合。nbfeyy 三个 TCP 映射、路径和半关闭经本地代理验证；纯 TCP 与 0.3.4 的两个角色组合也通过。
- 过载下仍存在明显丢包和长尾，底层 WS/HTTP 使用 TCP，队头阻塞仍在。不能把有丢包的峰值吞吐解释成可持续业务带宽，也不保证所有场景延迟改善。未测原生 Linux 性能、真实公网或生产 Ingress。

## 复现与证据

性能测试使用冻结的 0.4.0 `udp_perf` 驱动，以相同口径运行两个版本。当前源码示例仅增加服务端程序覆盖选项，用于混合版本测试。基线从 0.4.0 正式包解出并保存至 `target/udp-0.4.0-baseline/`；候选源码和全部 JSON/CSV/log 在 `benchmarks/pilots/`，基线与候选二进制哈希在 manifest 中。

```sh
python3 benchmarks/run_udp_comparison.py --prefix NEW-PREFIX --extended --duration-ms 5000 --scenarios direct-low direct-load nginx-low nginx-load http2-load http1-low reverse-load
python3 benchmarks/run_udp_comparison.py --prefix NEW-SMALL-PREFIX --extended --scenarios small-load --rounds 4 --duration-ms 10000
python3 benchmarks/run_udp_memory.py --prefix NEW-MEMORY-PREFIX
python3 benchmarks/run_fairness_pilot.py --before target/udp-0.4.0-baseline --prefix NEW-TCP-PREFIX
python3 benchmarks/summarize_udp_optimization.py
```

保留本轮基线、候选源码、最终程序和原始数据时，最后一个命令校验哈希并再生此报告。历史 0.4.0 报告和归档保持原样。
'''
    for prefix in [*candidate_prefixes, 'udp041-tcp', 'udp041-retained-main', 'udp041-retained-small', 'udp041-retained-h2long', 'udp041-retained-nginxlong', 'udp041-retained-memory', 'udp041-retained-tcp']:
        p = DATA / f'{prefix}-manifest.json'
        text += f'\n- `{p.name}` SHA-256: `{sha(p)}`。\n'
    text += f"\n0.4.0 macOS 基线 SHA-256: `{final['binaries']['before']}`。\n\n0.4.1 最终 macOS 程序 SHA-256: `{final['binaries']['after']}`。\n"
    (ROOT / 'benchmarks/RELEASE_0.4.1.md').write_text(text)
    print('PASS: all 212 performance/RSS measurements and hashes checked; release report generated')


if __name__ == '__main__':
    main()
