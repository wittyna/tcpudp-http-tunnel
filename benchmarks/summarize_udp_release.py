"""Verify measurement hashes/sample counts and regenerate the UDP release report."""
import csv,hashlib,json,statistics
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1];DATA=ROOT/'benchmarks/pilots'
def sha(p):return hashlib.sha256(p.read_bytes()).hexdigest()
def median(rows,key):return statistics.median(r[key]for r in rows)
def checked(prefix,expected):
 path=DATA/f'{prefix}-manifest.json';m=json.loads(path.read_text());assert len(m['runs'])==expected
 for r in m['runs']:
  assert sha(DATA/r['result'])==r['sha256'];assert sha(DATA/r['log'])==r['log_sha256']
  r['data']=json.loads((DATA/r['result']).read_text());d=r['data']
  assert d['duplicates']==0 and 0<=d['received']<=d['sent'] and d['sent']>0
  assert abs(d['loss_pct']-100*(d['sent']-d['received'])/d['sent'])<1e-8
 return m

def tcp_report():
    short=json.loads((DATA/'udp-tcp-regression-manifest.json').read_text())
    long=json.loads((DATA/'udp-tcp-long-manifest.json').read_text())
    assert len(short['runs'])==12 and len(long['runs'])==8
    for manifest in (short,long):
        for r in manifest['runs']:
            assert sha(DATA/r['csv'])==r['sha256'] and sha(DATA/r['log'])==r['log_sha256']
            with (DATA/r['csv']).open() as handle:
                r['data']={row['workload']:row for row in csv.DictReader(handle)}
    text="""## 原有 TCP 的性能对照

原有 TCP relay 算法保持不变，仍单独检查新增 UDP 后的整个程序。0.3.4 / 0.4.0 各三轮配对；每轮包含空闲延迟、3 秒双向吞吐和 3 秒八路下载加小包探针。以下变化是配对比例的中位数。

| 链路 | 旧版双向 Mbps | 新版双向 Mbps | 双向变化 | 旧版满载 p95 ms | 新版满载 p95 ms | p95 变化 | 满载吞吐变化 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
"""
    for scene in ['direct-wss','nginx-wss']:
        rows={(r['round'],r['variant']):r['data']for r in short['runs']if r['scenario']==scene}
        med=lambda variant,w,k:statistics.median(float(rows[i,variant][w][k])for i in range(3))
        change=lambda w,k:statistics.median(100*(float(rows[i,'after'][w][k])/float(rows[i,'before'][w][k])-1)for i in range(3))
        text+=f"| {scene} | {med('before','duplex','mbps'):.2f} | {med('after','duplex','mbps'):.2f} | {change('duplex','mbps'):+.1f}% | {med('before','mixed','p95_ms'):.3f} | {med('after','mixed','p95_ms'):.3f} | {change('mixed','p95_ms'):+.1f}% | {change('mixed','mbps'):+.1f}% |\n"
    text+="""
短测的直连双向吞吐有约 6.5% 的不利变化，因此追加每次 10 秒、四轮共八次的专门对照，顺序同样交替。保持原默认 Tokio worker 数，测试期间不运行其他本任务负载。

| 轮次 | 0.3.4 双向 Mbps | 0.4.0 双向 Mbps | 变化 |
| --- | ---: | ---: | ---: |
"""
    rows={(r['round'],r['variant']):float(r['data']['duplex']['mbps'])for r in long['runs']}
    changes=[]
    for i in range(4):
        before,after=rows[i,'before'],rows[i,'after'];change=(after/before-1)*100;changes.append(change)
        text+=f"| {i+1} | {before:.2f} | {after:.2f} | {change:+.2f}% |\n"
    text+=f"\n延长测试的配对变化中位数为 {statistics.median(changes):+.2f}%，没有重现短测约 6.5% 的降幅；保留两组数据，不宣称 TCP 提速，也不据此保证所有硬件上无退化。此次不再改动已有 TCP 热路径。\n\n"
    return text

def main():
 pilot=checked('udp-batch-v1',24);final=checked('udp-0.4.0',51)
 assert sha(ROOT/'target/release/tcp-http-tunnel')==final['binary_sha256']
 for name,digest in final['sources'].items():assert sha(ROOT/name)==digest
 text='''# 0.4.0：UDP 业务转发与实测优化

日期：2026-12-08（Asia/Shanghai）。同一程序和同一架构的通用包同时支持客户端、服务端，以及混用的 TCP/UDP 规则。UDP 是转发前的业务协议；隧道仍优先 WS/WSS，再使用 HTTP/2、HTTP/1.1。

## 功能与兼容

- 每条监听/目标规则可设置 `protocol = "udp"`，省略时仍为 TCP。支持多端口、正反向、IPv4/IPv6、空报文、多个回复，以及同一端口号分别监听 TCP 和 UDP。
- 每个监听端口按 UDP 来源区分会话。认证和目标 socket 在会话内复用；回复回到对应来源，不在不同来源之间串包。
- 固定命名路由及协议检查；继续使用双向 PSK 认证和原 TLS 校验。UDP 不开启额外的公网传输入口，沿用 Nginx 的 HTTP 路径及心跳设置。
- 每来源默认 32 个待发送报文，先取得队列槽位再复制。队列满时丢弃新报文。TCP 与 UDP 共用 `max_connections`，默认 60 秒无业务收发回收 UDP 会话，心跳不延长其寿命。
- 保留报文边界，payload 上限 65507 字节，超长报文整包拒绝，断线不重放。实际长度仍受操作系统和链路限制。UDP 配置说明及例子见 `deploy/UDP.md`。
- 纯 TCP 规则与 0.3.4 保持互通。使用 UDP 时两端都需升级至 0.4.0。用户已有入口 `/helloworld` 与三个 TCP 映射保持不变。

## 优化方法

保留每来源一个隧道，避免逐包握手；上传使用可复用缓冲，下载复用报文内存。对已经就绪的报文一次最多合并 16 个帧、约 128 KiB 写入，每个报文仍有独立的 5 字节帧头。没有等待凑批的定时器，单包立即 flush。每批有明确上限，避免持续占用任务。写入超时按实际进度刷新，UDP 业务空闲时间与代理心跳分开。

合并写入以增加每个活跃会话约 64 KiB 的发送暂存空间为代价；这不包含待发送队列、接收缓冲和传输库开销。它减少 WS/HTTP 小写入次数，并不消除每个业务 UDP 报文的 socket 收发开销。

### 24 次配对试验

对比 UDP 首版逐包 flush 与合并写入候选；首版为本轮开发中的基线，不是已发布 0.3.4 的 UDP 功能。每种场景三轮，顺序 before→after、after→before、before→after。payload 1200 字节，低负载 1 来源/总 10000 pps，高负载 8 来源/总 80000 pps。每轮发送 2 秒，另留 350 ms 收尾。

以下“完成回包 Mbps”按完整 2.35 秒窗口计算（原始 JSON 的旧字段按 2 秒归一化，汇总时已修正）。变化使用每轮配对比例的中位数，绝对值取各组三轮中位数；二者方向可能不同。空闲 RTT 是单独的 64 字节顺序请求，不是高负载测量。

| 场景 | 初版完成回包 Mbps | 合并后 Mbps | 配对回包率变化 | 初版丢包 % | 合并后丢包 % | 初版负载 p95 ms | 合并后 p95 ms | 配对负载 p95 变化 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
'''
 for scene in ['direct-low','direct-load','nginx-low','nginx-load']:
  group=[r for r in pilot['runs']if r['scenario']==scene]
  b=[r['data']for r in group if r['variant']=='before'];a=[r['data']for r in group if r['variant']=='after'];assert len(b)==len(a)==3
  pairs={(r['round'],r['variant']):r['data']for r in group}
  change=lambda key:statistics.median(100*(pairs[i,'after'][key]/pairs[i,'before'][key]-1)for i in range(3))
  text+=f"| {scene} | {median(b,'delivered_mbps')*2/2.35:.2f} | {median(a,'delivered_mbps')*2/2.35:.2f} | {change('delivered_mbps'):+.1f}% | {median(b,'loss_pct'):.3f} | {median(a,'loss_pct'):.3f} | {median(b,'loaded_p95_ms'):.3f} | {median(a,'loaded_p95_ms'):.3f} | {change('loaded_p95_ms'):+.1f}% |\n"
 text+='''
该优化在高负载下提高完成回包率、降低丢包，因此保留。它不保证所有延迟指标同时改善：两层 Nginx 高负载的配对 p95 反而增加约 2.2%；该场景空闲 p95 配对增加约 2.1%。原始不利结果均保留。正式版本在候选基础上完成 Map entry 检查、按写入进度计时和配置/边界回归，以下再单独测量正式二进制。

## 正式二进制的 51 次测量

macOS ARM64 / Apple M1 Max，Rust 1.95.0。两端均使用真正的 release CLI 子进程，每端固定 4 个 Tokio worker；UDP 发送器与 echo 目标由同一基准进程驱动。Nginx 场景有两层本地 Nginx 1.28.0、TLS 和 `/helloworld → /internal → /tunnel` 改写。各场景三次，第二轮倒序；无同时编译、回归测试或其他本任务压测。它是本机回环测量，不是原生 Linux 性能，也没有模拟广域网丢包/拥塞控制。

每轮测量前确认路由并完成预热；64 字节空闲请求采样 200 次。吞吐测试发送 2 秒，按序号验证内容、去重并记录回复。**窗口内 Mbps 只计算这 2 秒内实际收到的报文**；之后 350 ms 内的回复只用于最终丢包率与负载 RTT，不计入吞吐。各行取三次中位数，不能据此作长期零丢包保证。setup 字段包含进程启动与探测重试，不作为网络建连延迟。

| 场景 | payload / 来源 / 总发送 pps | 窗口内回包 Mbps | 最终丢包 % | 空闲 p50 ms | 空闲 p95 ms | 负载 p95 ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
'''
 for scene in dict.fromkeys(r['scenario']for r in final['runs']):
  rows=[r['data']for r in final['runs']if r['scenario']==scene];assert len(rows)==3
  for d in rows:
   assert 0<=d['received_in_window']<=d['received']
   assert abs(d['delivered_pps']-d['received_in_window']/(d['duration_ms']/1000))<1e-8
  d=rows[0]
  text+=f"| {scene} | {d['size']} B / {d['parallel']} / {d['offered_rate']} | {median(rows,'delivered_mbps'):.2f} | {median(rows,'loss_pct'):.3f} | {median(rows,'idle_p50_ms'):.3f} | {median(rows,'idle_p95_ms'):.3f} | {median(rows,'loaded_p95_ms'):.3f} |\n"
 text+='''
`direct-*` 是不经过隧道的原生 UDP 对照。其余 `ws/wss/http*` 是直接连接隧道进程，`nginx-*` 经过两层代理，`reverse-*` 使用服务端监听并转发到客户端目标。负载工具以最多 16 包的小批次调度发送，实际发包数以 JSON 为准。没有发现重复包或内容/边界损坏。

高负载输入超过本机实现的处理能力时，操作系统 socket 缓冲、来源队列和代理/传输排队会共同形成限制；仅凭这些数据不能把全部丢包归因于某一层。不能把有明显丢包的峰值回包率当成可持续业务带宽。WSS/HTTP 仍基于 TCP，底层重传会让后续 UDP 报文等待；本实现不承诺原生 UDP/QUIC 的无序低延迟行为。

## 验证与交付

- 本机 79 项回归通过：31 库测试、11 runtime、27 原库兼容测试、7 UDP 集成测试，以及 3 项显式启用的真实 Nginx 测试；fmt 与 Clippy 无警告。
- UDP 集成覆盖六种传输、正反向、多来源隔离、空报文、多回复、TCP/UDP 同端口、IPv6、认证/路由/协议拒绝、业务丢包、重连不重放、限额释放及心跳不阻止空闲回收。内部测试确认来源队列满时不阻塞其他来源。
- Linux amd64 静态 musl 程序在 Docker amd64 模拟环境验证：31 库测试、7 UDP、11 runtime，以及 CLI/四份配置/三次启动与 SIGTERM。Linux 的真实 UDP socket 测到 65507 字节，65508 字节被完整丢弃后仍可继续转发。
- Linux 初次运行时，隔离容器默认关闭 IPv6，IPv6 测试失败；在该临时容器启用 IPv6 回环后完整通过。失败日志保存为 `pilots/udp-linux-initial-ipv6-disabled.log`，没有跳过该测试。
- 本机 Nginx 验证包含 2 秒代理超时、1 秒心跳、5 秒 UDP 业务空闲后继续双向转发；现有 TCP 的半关闭/代理重启测试继续通过。未在真实 Kubernetes Ingress 集群运行。
- 0.4.0/0.4.0、0.4.0 服务端/0.3.4 客户端、0.3.4 服务端/0.4.0 客户端的现有三个 TCP 路由，在 WSS/H2/H1 下完成互通。没有连接或修改用户生产服务。
- 每个平台一个通用包、一个可执行文件。包内包含两角色配置、UDP 示例、源码、原始测量与验证记录；解包后再次校验二进制 SHA、架构和同一程序双角色启动认证。详细结果在各包 `*-VERIFICATION.txt` 及构建目录的包校验记录。

### 复现

```sh
cargo test --locked --all-targets
NGINX_BIN=/absolute/path/to/nginx cargo test --locked --test udp udp_nginx -- --ignored --nocapture
python3 scripts/build_release.py --platform macos-arm64 linux-amd64 --tests
python3 scripts/verify_linux_amd64.py
cargo build --locked --release --example udp_perf
python3 benchmarks/run_udp_suite.py --prefix new-unique-prefix
```

配对试验工具 `run_udp_pilot.py` 使用 `target/udp-unbatched-baseline/tcp-http-tunnel` 与正式构建目录；候选源码 `pilots/udp-unbatched-candidate.rs`、`pilots/udp-batched-candidate.rs` 和首版测量驱动 `pilots/udp-perf-batch-pilot.rs` 保留。重新试验应从相应候选构建，使用新前缀，不覆盖旧记录。最终测量驱动为 `examples/udp_perf.rs`。
'''
 text=text.replace('## 验证与交付', tcp_report()+'## 验证与交付')
 for prefix in ['udp-batch-v1','udp-0.4.0','udp-tcp-regression','udp-tcp-long']:
  p=DATA/f'{prefix}-manifest.json';text+=f"\n- `{p.name}` SHA-256: `{sha(p)}`。\n"
 (ROOT/'benchmarks/RELEASE_0.4.0.md').write_text(text)
 print('PASS: 75 UDP and 20 TCP runs checked; report generated; final sources and binary match')
if __name__=='__main__':main()
