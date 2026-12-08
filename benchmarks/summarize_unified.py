"""Validate complete v0.2 measurements and generate UNIFIED_REPORT.md."""
import csv
import statistics
from pathlib import Path
ROOT = Path(__file__).resolve().parent
EXPECTED = {
    'lan': (['http1', 'http2', 'https1', 'https2'], True),
    'nginx-lan': (['http1', 'http2', 'https1', 'https2'], True),
    'nginx-wan': (['http1', 'http2', 'https1', 'https2'], False),
    'reverse-lan': (['http2', 'https2'], True),
    'reverse-nginx-wan': (['http2', 'https2'], False),
}
rows = {}
for profile, (modes, slow) in EXPECTED.items():
    data = list(csv.DictReader((ROOT / 'results' / f'unified-final-{profile}.csv').open()))
    metrics = ['cold_ready', 'warm_ready', 'rtt_64b', 'rtt_16k', 'upload', 'download', 'duplex', 'mixed'] + (['slowreader'] if slow else [])
    keys = [(r['mode'], int(r['repeat']), r['workload']) for r in data]
    expected = {(mode, repeat, metric) for mode in modes for repeat in range(3) for metric in metrics}
    assert len(keys) == len(set(keys)) and set(keys) == expected, f'incomplete or duplicate results: {profile}'
    rows[profile] = data

def metric(profile, mode, workload, field):
    values = [float(r[field]) for r in rows[profile] if r['mode'] == mode and r['workload'] == workload]
    return statistics.median(values)

def table(profile):
    lines = ['| 协议 | 上传 Mbps | 下载 Mbps | 全双工合计 Mbps | 空闲 64B p95 ms | 建立 p50 ms | 8 下载满载小包 p95 ms |',
             '| --- | ---: | ---: | ---: | ---: | ---: | ---: |']
    for mode in EXPECTED[profile][0]:
        values = [metric(profile, mode, w, f) for w, f in [('upload','mbps'), ('download','mbps'), ('duplex','mbps'), ('rtt_64b','p95_ms'), ('warm_ready','p50_ms'), ('mixed','p95_ms')]]
        lines.append(f'| {mode} | ' + ' | '.join(f'{v:.2f}' for v in values) + ' |')
    return '\n'.join(lines)

text = '''# v0.2 统一程序：多端口、反向转发、认证和心跳实测

日期：2026-12-04。环境：macOS / Apple M1 Max，10 核、32 GiB，Rust 1.95.0；本地编译 Nginx 1.28.0，每层代理 1 个 worker。更完整环境见 [ENVIRONMENT.md](ENVIRONMENT.md)。

所有最终结果使用 release 的同一个 `tcp-http-tunnel` 程序，通过两个 TOML 文件启动，包含双向 HMAC 认证、控制连接、5 字节数据帧头、心跳和正反向转发。最终源码还把路由消息与认证响应一起发送，减少一次握手往返；超时按读写实际进展重置，避免误杀持续前进的慢速流。压测串行运行，没有在测量期间编译或运行另一个压测任务。

- 每组 3 次，表内是每次测量指标的中位数；p95 是“每次 p95 的中位数”，不是合并样本的 p95。
- 本机持续负载 1 秒；模拟 WAN 持续负载 1.5 秒。空闲 RTT 每次本机 100 样本、WAN 15 样本。
- 建立耗时含新数据隧道认证、路由和目标测试协议的就绪响应；控制会话预先建立，因此不等于进程启动耗时。冷/热数据隧道的原始指标均保留在 CSV。
- 上传/下载以应用有效载荷计；全双工为两个方向合计。反向模式的上传指从“连接服务端业务监听的应用”向客户端目标发送。
- 默认 64 KiB 复制缓冲、16 MiB stream / 32 MiB connection 窗口，上传/下载各一个 H2 连接池；Nginx 关闭双向缓冲、`client_body_buffer_size 8m`、`http2_chunk_size 64k`。
- 1 Gbps / 40 ms 是应用层有界队列、延迟和整形模型，不模拟 TCP 拥塞控制、丢包、真实链路握手或真实 Internet。模型的全局排队信号量可能人为放大慢读连接的跨连接阻塞，因此 WAN 未运行 slowreader；本机直接和真实 Nginx slowreader 均运行，不能把它们解释为 WAN 慢读已通过。

## 正向：本机直接连接

''' + table('lan') + '\n\n## 正向：本机两层 Nginx\n\n' + table('nginx-lan') + '\n\n## 正向：两层 Nginx + 模拟 40 ms / 1 Gbps\n\n' + table('nginx-wan') + '\n\n## 反向：本机直接连接\n\n' + table('reverse-lan') + '\n\n## 反向：两层 Nginx + 模拟 40 ms / 1 Gbps\n\n' + table('reverse-nginx-wan')
text += '\n\n## 建立延迟优化对照\n\n先测量未合并路由请求的候选版 `unified-*.csv`，再测最终版 `unified-final-*.csv`。下表比较相同 40 ms / 1 Gbps、两层代理场景；稳态数据和首次建立分别统计，不用吞吐掩盖握手成本。\n\n| 方向 | 协议 | 优化前建立 p50 ms | 优化后建立 p50 ms | 减少 ms |\n| --- | --- | ---: | ---: | ---: |\n'
for profile, direction in [('nginx-wan','正向'), ('reverse-nginx-wan','反向')]:
    before = list(csv.DictReader((ROOT / 'results' / f'unified-{profile}.csv').open()))
    for mode in ['http2','https2']:
        old = statistics.median(float(r['p50_ms']) for r in before if r['mode']==mode and r['workload']=='warm_ready')
        new = metric(profile, mode, 'warm_ready', 'p50_ms')
        text += f'| {direction} | {mode} | {old:.2f} | {new:.2f} | {old-new:.2f} |\n'
text += '''
数据发送复用含帧头的缓冲，取消每个数据帧额外的分配和整帧复制；对应短预实验保留在 `pilots/unified-before.csv` / `pilots/unified-after.csv`。这些只有 2 次重复、800 ms 负载，观察到的吞吐变化较小，不将其作为显著提速证据。最终表格均已在读写进度超时和握手优化后重新测量。

## 慢读与满载延迟

| 场景 | 协议 | 另一连接停止读取时，探针 p95 ms | 整组最大采样 RSS MiB |
| --- | --- | ---: | ---: |
'''
for profile in ['lan','nginx-lan','reverse-lan']:
    for mode in EXPECTED[profile][0]:
        rss = max(int(r['rss_kib']) for r in rows[profile] if r['mode']==mode) / 1024
        text += f"| {profile} | {mode} | {metric(profile,mode,'slowreader','p95_ms'):.3f} | {rss:.1f} |\n"
text += '''
RSS 为测量时客户端、服务端及存在时两层 Nginx 的合计采样，不是进程峰值或理论内存上限，不包含驱动测试的进程。每连接队列有界，H2 窗口、活跃连接数和代理接收窗口仍会增加内存预算。

默认大窗口下，满载小包延迟明显高于空闲延迟。新增认证和帧并未把模拟千兆单流吞吐压到明显低于链路上限；本机多 Gbps 结果明显受代理链路影响；尚未逐项 profile 各组件的 CPU 热点。H2 正向全双工在此短时 WAN 测量中约 1.63 Gbps，低于双向链路理论合计 2 Gbps；这些数据同时计入停止发送后的排队排空时间，不能仅凭单向结果宣称所有负载均没有带宽瓶颈。需要更低的满载延迟时，应减小接收窗口、限制总速率或隔离带宽；减小窗口会牺牲高 RTT 下单流吞吐。旧版窗口实验的具体数字见旧报告，不能直接套用为新版测量结果。

## 超时、恢复与验证

`tests/runtime.rs` 的真实 Nginx 用例将两层 `proxy_read_timeout` / `proxy_send_timeout` / `client_body_timeout` / `send_timeout` 都设为 **2 秒**，应用心跳设为 **1 秒**：

1. 正向、反向 TCP 同时闲置 **7 秒**，再交换字节，验证没有心跳字节泄露进业务流。
2. 双方向 TCP 发送 FIN 后，目标等待 **7 秒** 再回复，仍可读到完整数据。
3. 在重启前检查两层代理日志，没有 `timed out`。
4. 杀死外层代理，确认旧连接结束；相同端口重启代理后，新正向/反向连接恢复。
5. 检查控制和数据请求使用同一 `X-Tunnel-Client` 标识。
6. HTTP / HTTPS × HTTP/1.1 / HTTP/2 四种入口组合全部执行。

另有密钥错误不访问目标、防重放、伪服务端拒绝、未知路由、重复客户端不抢占、连接限额及释放、服务器重启、双向半关闭、静默对端超时和分片进度重置超时测试。最终 **45 个普通测试 + 2 个真实 Nginx 测试通过**，Clippy `-D warnings`、fmt 和 release 构建通过。

控制连接自动重建只恢复后续 TCP 连接，不重放数据、不恢复旧 TCP 会话。应用心跳不能绕过代理的绝对连接寿命或强制重载期限。Ingress YAML 未在 Kubernetes 集群实际部署。

## 复现与原始数据

```sh
cargo build --release --locked --bin tcp-http-tunnel --example perf
python3 benchmarks/run_unified_suite.py /absolute/path/to/nginx unified-final
python3 benchmarks/summarize_unified.py
```

脚本拒绝覆盖现有结果；需要复测时给第三个参数不同的前缀，或先把已有结果移到独立目录。汇总脚本默认读取 `unified-final-*`，逐组检查模式、负载、重复次数的完整性和重复键。

- `results/unified-final-{lan,nginx-lan,nginx-wan,reverse-lan,reverse-nginx-wan}.csv`：最终版完整 **414 条测量**。
- 同名 `.log`：运行输出；候选版 `unified-*` 数据保留作对照。
- [最终 Nginx 闲置与重启日志](results/unified-final-nginx-idle.log)。
- [原有路径传输 Nginx 回归日志](results/unified-legacy-nginx-regression.log)。
- [旧版 CONNECT/单目标报告](REPORT.md)、[旧版路径报告](PATH_REPORT.md)。
'''
assert sum(len(data) for data in rows.values()) == 414
(ROOT / 'UNIFIED_REPORT.md').write_text(text)
print('Validated 414 final measurements; wrote benchmarks/UNIFIED_REPORT.md')
