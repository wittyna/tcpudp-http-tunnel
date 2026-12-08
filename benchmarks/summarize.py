"""Regenerate REPORT.md and summary.csv from the retained raw CSV measurements."""
import csv
import statistics
from collections import defaultdict
from pathlib import Path

root = Path(__file__).resolve().parent
groups = defaultdict(list)
for path in sorted((root / 'results').glob('*.csv')):
    for row in csv.DictReader(path.open()):
        groups[(path.stem, row['mode'], row['workload'])].append(row)
fields = ['p50_ms', 'p95_ms', 'p99_ms', 'mbps', 'cpu_cores', 'rss_kib']
summary = {}
with (root / 'summary.csv').open('w') as f:
    out = csv.writer(f)
    out.writerow(['suite', 'mode', 'workload', 'runs'] + fields)
    for key, rows in groups.items():
        summary[key] = {field: statistics.median(float(r[field]) for r in rows) for field in fields}
        out.writerow([*key, len(rows), *[summary[key][field] for field in fields]])

def val(label, profile, mode, workload, field='mbps'):
    return summary[(f'{label}-{profile}', mode, workload)][field]

def table(headers, rows):
    return '\n'.join(['| ' + ' | '.join(headers) + ' |', '| ' + ' | '.join(['---'] * len(headers)) + ' |', *['| ' + ' | '.join(map(str, row)) + ' |' for row in rows]]) + '\n'

parts = ['''# 性能验证与调优报告

测试日期：2026-12-04。环境：macOS ARM64 / Apple M1 Max，10 逻辑核心、32 GiB 内存，Rust 1.95.0。所有测试运行真实 release 客户端和服务端进程；负载生成器及限速器使用 Rust。Token 鉴权开启，HTTPS 校验证书。原始结果在 `results/`，探索性实验在 `pilots/`，汇总数据在 `summary.csv`。

## 方法及适用范围

- `baseline` 是优化前保留的可执行文件；`optimized` 是完成窗口、缓冲区、帧大小和握手优化后的 CONNECT 版本。路径 POST 模式另行列出，不能混用其结果。
- 本机无流量整形、40 ms / 1 Gbps、32 路并发各运行 3 次，表格取三次运行的中位数。延迟 p95 是“每次运行的 p95 再取中位数”，不是合并后的整体 p95。80 ms 边界场景运行 1 次，仅作探索。
- 每次测试轮换协议顺序；每次场景重新启动进程。带宽以接收端实际收完/确认的字节除以总耗时计算，包含队列排空。单向上传、下载分别报告；全双工数值为双向之和，不能与单向容量直接比较。
- `cold_ready` 为新进程首次连接到 TCP 目标返回就绪字节；`warm_ready` 为已协商客户端的新隧道；`rtt_64b` 为已连接后的 64 字节请求/回显。`mixed` 为 8 路下载时额外小请求的 RTT。32 路压力场景单列。
- 链路模拟器在每个方向设置聚合带宽、传播延迟和 **所有连接共享的 8 MiB 队列**。它不模拟 TCP SYN 延迟、丢包、拥塞控制或真实网卡，因此不能把这些数字当成公网保证。定时器使标称 40 ms RTT 实测约 45 ms，80 ms 约 87 ms。
- CPU / RSS 为客户端与服务端进程合计，CPU 以占用核心数表示（1.0 = 一颗核心）。未计入负载生成器、模拟器；RSS 是工作负载结束时采样，不是峰值。
- 本机直连吞吐在两个批次也出现明显变化，说明调度、温度和其他本机活动有影响。微秒级差异、小幅吞吐变化应视为噪声，不能宣称所有场景延迟都改善。

## 找到的瓶颈及保留的优化

原始 HTTP/2 接收窗口只有约 1–2 MiB，40 ms 链路上不足以让单流填满 1 Gbps。保留的默认参数为：复制缓冲区 64 KiB、HTTP/2 stream 窗口 16 MiB、connection 窗口 32 MiB、最大 DATA 帧 64 KiB。双方都应用这些参数；`TCP_NODELAY` 保持启用，数据到达立即转发，不等待缓冲区填满。

HTTPS 已通过 ALPN 确认 h2 后，省去冗余 HTTP 探测；强制 h2 同样跳过探测，明文 auto 保留无副作用的探测用于决定回退。HTTP/1 TLS 配置复用。默认仍为一条共享 HTTP/2 连接，可用 `--h2-connections` 配置独立连接池。

尝试过额外公平调度、256 KiB 复制缓冲、不同工作线程数和 4 条 H2 连接，收益不稳定或使 CPU/混合延迟变差，没有设为默认。自适应窗口短传输启动慢，保留为可选开关。探索记录不与重复测量混为一谈。
''']
for profile, title in [('lan', '本机回环'), ('wan', '模拟 40 ms / 1 Gbps')]:
    rows = []
    for mode in ['direct', 'http1', 'http2', 'https1', 'https2']:
        cells = [mode]
        for w, field in [('upload','mbps'),('download','mbps'),('rtt_64b','p95_ms'),('mixed','p95_ms'),('cold_ready','p50_ms')]:
            cells.append(' → '.join(f'{val(label, profile, mode, w, field):.2f}' for label in ['baseline','optimized']))
        rows.append(cells)
    parts += [f'## {title}\n\n各格为优化前 → 优化后；吞吐 Mbps，延迟 ms。\n', table(['模式','上传 Mbps','下载 Mbps','空闲 64B p95','满载 64B p95','冷连接就绪'], rows)]
parts += ['''## 吞吐与满载延迟的权衡

放大窗口显著解除高延迟链路的带宽瓶颈，也允许更多数据进入发送/接收队列。40 ms / 1 Gbps 下，H2/HTTPS2 的 mixed p95 从约 89 ms 升到约 163–166 ms；基线同时没有填满链路，不能只看延迟而忽略吞吐。纯转发的 H1 在该场景已经接近链路上限。

若优先降低共享链路排队和内存，可在双方尝试 `--h2-stream-window 8388608 --h2-connection-window 8388608`。探索性 40 ms / 1 Gbps 测量约 907–961 Mbps、mixed p95 98–101 ms，尚未进行同等次数的重复验证。窗口需要结合实际带宽 × RTT、并发数调整，过小会再次限速。对有严格延迟目标的业务，应保留带宽余量并在实际网络做排队管理；本项目没有宣称已解决饱和链路的排队问题。

## 其他链路条件
''']
rows=[]
for profile, desc in [('wan80','80 ms / 1 Gbps'),('slow','80 ms / 100 Mbps')]:
    for mode in ['direct','http2','https2']:
        rows.append([desc, mode, *[' → '.join(f'{val(label, profile, mode, w, field):.2f}' for label in ['baseline','optimized']) for w, field in [('upload','mbps'),('download','mbps'),('mixed','p95_ms')]]])
parts.append(table(['场景（单次）','模式','上传 Mbps','下载 Mbps','满载 p95 ms'],rows))
parts.append('## 资源、全双工和 32 路并发\n')
rows=[]
for mode in ['http1','http2','https1','https2']:
    rows.append([mode, *[' → '.join(f'{val(label, "lan", mode, w, field)/scale:.2f}' for label in ['baseline','optimized']) for w,field,scale in [('duplex','mbps',1000),('mixed','cpu_cores',1),('mixed','rss_kib',1024)]]])
parts.append(table(['本机模式','全双工合计 Gbps','8 路下载混合 CPU 核心','对应 RSS MiB'],rows))
rows=[]
for mode in ['http2','https2']:
    rows.append([mode,*[' → '.join(f'{val(label,"concurrency32",mode,w,field)/scale:.2f}' for label in ['baseline','optimized']) for w,field,scale in [('parallel','mbps',1000),('mixed','p95_ms',1),('slowreader','p95_ms',1),('mixed','rss_kib',1024)]]])
parts.append(table(['本机模式','32 路下载合计 Gbps','32 路满载 p95 ms','另一路停止读取时 p95 ms','32 路混合 RSS MiB'],rows))
parts.append('''慢读测试令一条大下载完全停止读取，再测另一条小消息流；测试设置 3 秒超时，全部完成。接收窗口是容量上限，不会一启动就为每条连接预分配全部窗口，但大量慢读流仍可消耗显著内存。生产环境应结合 `--max-tunnels`、`--max-connections` 与窗口配置预算。

## 复现

```bash
cargo build --release --locked --bins --example perf
python3 benchmarks/run_suite.py benchmarks/bin/baseline baseline
python3 benchmarks/run_suite.py target/release optimized
python3 benchmarks/summarize.py
```

`run_suite.py` 为避免覆盖结果会跳过已存在 CSV；重新测试请换标签或先移走旧结果。程序异常中断可能留下部分 CSV，不能视为完整运行。原始 baseline 二进制未纳入源码，可从 `baseline-source.tar.gz` 重建；摘要见 `baseline-sha256.txt`。不要同时运行多组压测或编译，以免争用 CPU。

```bash
# 自定义一个场景，窗口参数需在双方配置
target/release/examples/perf --output benchmarks/custom.csv --label custom \\
  --rtt-ms 40 --bandwidth-mbps 1000 --modes http2,https2 \\
  --duration-ms 3000 --repeats 3 \\
  --client-arg=--h2-stream-window=8388608 \\
  --client-arg=--h2-connection-window=8388608 \\
  --server-arg=--h2-stream-window=8388608 \\
  --server-arg=--h2-connection-window=8388608
```

仍需在实际部署网络验证丢包、长时间稳定性、网卡上限、代理超时与多副本调度；本次没有进行真实跨地域或百万连接容量测试。
''')
(root / 'REPORT.md').write_text('\n'.join(parts))
print('Wrote', root / 'REPORT.md')

# Path/proxy measurements are separate from the pre-path CONNECT comparison.
if all((f'{label}-{profile}', 'https2', 'mixed') in summary for label in ['path','nginx'] for profile in ['lan','wan']):
    path_parts = ['''# 路径模式与两层 Nginx 性能

日期：2026-12-04。与 REPORT.md 相同的机器、release CLI、负载生成器与模拟方法。这里测试最终的双 POST 路径模式；每组 3 次，取中位数。`path` 为直连路径接口；`nginx` 为两个真实 Nginx 1.28.0 进程，路径从 `/edge/tcp?route=benchmark` 改写为 `/relay`、再改写为 `/tunnel`，后两段都使用 HTTP/1.1。HTTPS 在入口终止 TLS。

代理测试每层 Nginx 单进程运行，CPU / RSS 统计包括客户端、服务端和两个 Nginx 进程；直连不包含代理。统计未包含负载生成器及链路模拟器。代理使用普通 proxy_pass，关闭双向缓冲、无上传大小限制，未使用额外 CONNECT 模块。Nginx 使用 `client_body_buffer_size 8m` 与 `http2_chunk_size 64k`。

每个 TCP 隧道使用两个 POST。一条请求上传，一条响应下载；H2 上传与下载分池复用，避免配额死锁。冷启动需要建立两个 H2 会话，配对也增加建立阶段的往返；已建立连接的小包 RTT 应单独比较。
''']
    for profile, title in [('lan','本机回环'),('wan','模拟 40 ms / 1 Gbps')]:
        rows=[]
        for label in ['path','nginx']:
            for mode in ['http1','http2','https1','https2']:
                rows.append([label,mode,*[f'{val(label,profile,mode,w,f):.2f}' for w,f in [('upload','mbps'),('download','mbps'),('rtt_64b','p95_ms'),('mixed','p95_ms'),('cold_ready','p50_ms'),('warm_ready','p50_ms')]]])
        path_parts += [f'## {title}\n',table(['路径','入口协议','上传 Mbps','下载 Mbps','空闲 p95 ms','8 路满载 p95 ms','冷就绪 ms','热就绪 ms'],rows)]
    rows=[]
    for label in ['path','nginx']:
        for mode in ['http1','http2','https1','https2']:
            rows.append([label,mode,*[f'{val(label,"lan",mode,w,f)/scale:.2f}' for w,f,scale in [('duplex','mbps',1000),('mixed','cpu_cores',1),('mixed','rss_kib',1024),('slowreader','p95_ms',1)]]])
    path_parts += ['## 本机资源与隔离\n',table(['路径','协议','全双工合计 Gbps','混合 CPU 核心','混合 RSS MiB','另一路不读时 p95 ms'],rows)]
    rows=[]
    for mode in ['http2','https2']:
        rows.append([mode,*[' → '.join(f'{val(label,"lan",mode,w,field)/scale:.2f}' for label in ['nginx-default','nginx']) for w,field,scale in [('upload','mbps',1),('download','mbps',1),('mixed','p95_ms',1),('mixed','rss_kib',1024)]]])
    path_parts += ['## Nginx 参数调整前后（本机，均三次）\n',table(['协议','上传 Mbps','下载 Mbps','满载 p95 ms','混合 RSS MiB'],rows)]

    path_parts += ['''## 代理瓶颈与模拟器限制

首次采用 Nginx 默认参数的 40 ms / 1 Gbps 探索测试，HTTP/2 上传仅约 11.4 Mbps，下载约 974 Mbps。Nginx 源码中的未缓冲请求体接收窗口受请求体缓冲大小约束；将 `client_body_buffer_size` 设为 8 MiB，并将 `http2_chunk_size` 设为 64 KiB 后重新进行了完整三轮测量，以上为调整后的结果。默认配置的本机三轮结果保存在 `nginx-default-lan.csv`；未完成的 WAN 初测保存在 `pilots/nginx-default-wan-incomplete.*`。

WAN 初测中，HTTPS/1.1 慢读场景超时。检查模拟器发现，全局字节信号量在向某个停止读取的 socket 写入完成前不会释放，这会让一条连接长期占满所有连接共享的队列，并人为阻塞其他连接。该模型不模拟丢包/接收窗口造成的路由器行为，因此不适合判断不同 TCP 连接的慢读隔离。完整 WAN 代理复测不包含此项；慢读隔离结果只引用无模拟器的本机测试（所有协议均通过），不把初测超时隐藏为通过。

## 验证和复现

独立集成测试覆盖 HTTP/HTTPS × H1/H2 × 目标先发/回显，共 8 个场景；每个场景 8 路并发；回显场景每路传输 2 MiB，目标先发场景验证半关闭后仍可上传。验证真实路径改写、查询参数保留、证书校验、自动回退和双向半关闭。另有 192 条同时保持的路径隧道测试，以及配对超时、退出、鉴权、错误路径和配额释放测试。Nginx 测试日志为 `nginx-test.log`。

```bash
cargo build --release --locked --bins --example perf
NGINX_BIN=/absolute/path/nginx cargo test --locked --test nginx -- --ignored --nocapture
python3 benchmarks/run_path_suite.py /absolute/path/nginx
python3 benchmarks/summarize.py
```

测试配置生成器在 `tests/support/nginx.rs`，部署示例在 `deploy/nginx-chain.conf` 与 `deploy/ingress-nginx.yaml`。实际 Kubernetes / Ingress controller 未部署测试；多个 tunnel-server 副本需要按 `X-Tunnel-Session` 保持两条请求的后端一致。代理可能有自己的流控、CPU、超时和带宽上限，单机结果不能替代实际部署环境测试。
''']
    (root / 'PATH_REPORT.md').write_text('\n'.join(path_parts))
    with (root / 'REPORT.md').open('a') as f:
        f.write('\n## 带路径与多层代理\n\n路径模式、两层真实 Nginx 的四种协议吞吐、延迟和资源数据见 [PATH_REPORT.md](PATH_REPORT.md)。这些数据与上面的 CONNECT 结果分开统计。\n')
if ('small-window-slow','https2','mixed') in summary:
    rows=[]
    for mode in ['http2','https2']:
        for suite in ['optimized-slow','small-window-slow']:
            rows.append([suite,mode,*[f'{summary[(suite,mode,w)][field]:.2f}' for w,field in [('upload','mbps'),('download','mbps'),('mixed','p95_ms')]]])
    with (root / 'REPORT.md').open('a') as f:
        f.write('\n## 100 Mbps 链路的小窗口实验\n\n默认大窗口在 80 ms / 100 Mbps 饱和链路上，小请求 p95 达约 1.41 秒，是本次最明显的排队代价。追加在双方设置 1 MiB stream / 2 MiB connection 窗口的 3 次实验，与默认窗口单次结果对比：\n\n')
        f.write(table(['窗口配置','协议','上传 Mbps','下载 Mbps','满载 p95 ms'],rows))
        f.write('\n小窗口也会牺牲单流上传和下载带宽，不能把它当成所有网络的通用最优值。模拟器固定 8 MiB 队列是产生排队的条件之一；建议根据实际链路验证吞吐与尾延迟目标。\n')
