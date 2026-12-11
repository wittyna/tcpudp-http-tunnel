# WebTransport 性能实测

后续写流公平性优化与交错 A/B 结果见 [本轮补充报告](WEBTRANSPORT-FAIRNESS.md)；本文保留发布前的历史测量与原始数值。

2026-12-11，macOS / Apple M1 Max。本轮优化降低了 WebTransport 在 TCP 混合负载下的排队延迟和内存占用；本机大流量吞吐仍明显低于 WSS、HTTP/2。UDP 在无模拟损伤的本机测试中表现良好，在模拟延迟、随机丢包与持续负载叠加时仍出现严重排队和丢包，不能据此承诺生产环境的吞吐或高可用性。

原始数据、运行日志和命令记录见 [结果目录](../benchmarks/results/webtransport-20261211/README.md)。以下数值均为**各次运行指标的中位数**，不是合并所有请求后重新计算的分位数。

## 测试环境与口径

- Apple M1 Max，macOS 27.0.1 arm64，Rust 1.95.0；每个隧道进程使用 4 个 Tokio 工作线程，采样时没有其他构建或测试任务。详见 [environment.json](../benchmarks/results/webtransport-20261211/environment.json)。
- 两端和回显服务位于同一台机器，使用 loopback。代码为基于 `dcaa00290fa14f1a65af5cd284b185693503c937` 的开发中工作区；各阶段结果不代表同一个已冻结的发布二进制。
- TCP 对照使用 TLS。CSV 的 `mode=https2` 表示测试夹具采用 HTTPS 配置；实际隧道协议以 `tunnel_protocol` 列为准，WebTransport 实际通过 HTTP/3 / QUIC 传输。
- 吞吐量为业务数据的十进制 Mbps，双向吞吐为两个方向之和。CPU 为两个隧道进程消耗的 CPU 秒数除以墙钟秒数，不包含压测进程；RSS 为两个隧道进程在工作负载结束后的合计快照，**不是峰值内存**。
- TCP 的 `duration_ms` 是写入循环检查的负载时长。一次阻塞的 64 KiB 写入可以跨过截止时间，随后还要排空已写数据；CSV 的 `seconds` 包括同步起点之后的传输与排空时间。吞吐使用这个实际时长计算。混合负载的 RTT 请求仅在标称负载窗口内发起，没有覆盖整个排空阶段。
- UDP 的 `delivered_mbps` 只统计负载窗口内收到的回包；`received` 和 `loss_pct` 还包含额外接收窗口，窗口结束后仍未收到的报文计为缺失。RTT 样本包含额外窗口内收到的回包。发送率是所有来源的合计值。
- 模拟损伤使用[用户态 UDP 中继](../examples/support/udp_link.rs)：每方向增加延迟、限制 UDP 载荷带宽、以固定种子的伪随机序列独立丢包，队列上限 4096 个包，IPv4 载荷 MTU 为 1472 字节。队列溢出、MTU 丢弃和操作系统 socket 丢包没有分别计数，配置的 `1%` **不是最终有效丢包率**。这是本机模拟，不是真实 WAN 或内核网络仿真。
- WSS / HTTP/2 的可选链路模拟使用 TCP 字节中继，与 WebTransport 的 UDP 包中继模型不同；不能把两种模型下的受损链路结果当作等价网络对照。本报告的协议横向比较只使用无模拟损伤的 loopback 数据。

## TCP：优化结果与协议对照

每组运行 3 次，每次标称负载 2 秒，批量传输使用 32 个并发连接。空闲 RTT 和慢读者场景各采集 80 个样本。`mixed32` 同时运行 32 条下载连接和一条 64 字节回显连接。

| 指标 | 初始 WebTransport | 最终 WebTransport | WSS 基线 | HTTP/2 基线 |
|---|---:|---:|---:|---:|
| 64 B 空闲 RTT P50，ms | 0.247 | 0.135 | 0.254 | 0.262 |
| 64 B 空闲 RTT P95，ms | 0.325 | 0.362 | 0.336 | 0.315 |
| 16 KiB 空闲 RTT P95，ms | 0.548 | 0.566 | 0.167 | 0.272 |
| 单连接上传，Mbps | 1062.739 | 1066.838 | 12291.230 | 14199.074 |
| 单连接下载，Mbps | 1014.304 | 999.378 | 11898.140 | 11914.165 |
| 单连接双向合计，Mbps | 1252.534 | 1284.461 | 12512.115 | 12940.125 |
| 32 连接下载，Mbps | 1084.766 | 1145.086 | 10392.983 | 10559.301 |
| mixed32 下载，Mbps | 1081.743 | 1130.324 | 10149.466 | 10447.282 |
| mixed32 RTT P50，ms | 162.991 | 14.600 | 123.063 | 10.373 |
| mixed32 RTT P95，ms | 586.615 | 99.678 | 219.111 | 11.437 |
| mixed32 RSS，MiB | 118.28 | 52.19 | 55.55 | 100.95 |
| mixed32 CPU，核 | 2.612 | 2.474 | 2.227 | 3.889 |
| 慢读者存在时另一连接 RTT P95，ms | 0.644 | 0.625 | 0.658 | 0.490 |

原始 CSV：[初始 WT](../benchmarks/results/webtransport-20261211/tcp-webtransport.csv)、[最终 WT](../benchmarks/results/webtransport-20261211/tcp-reviewed.csv)、[WSS](../benchmarks/results/webtransport-20261211/tcp-websocket.csv)、[HTTP/2](../benchmarks/results/webtransport-20261211/tcp-http2.csv)。WSS / HTTP/2 是本轮工作中较早保存的基线，没有在每次 WT 调整后重跑。

最终 WT 的 mixed32 P95 中位数较初始下降约 83%，RSS 快照下降约 56%。最终三次 P95 分别为 99.678、97.170、123.786 ms，样本数为 63、72、58；初始只有 9、16、10 个样本，P95 波动较大。因此这些数据支持“观察到的排队与内存占用改善”，不构成稳定尾延迟保证。单连接下载的 RSS 从 57.27 MiB 降至 28.52 MiB，32 连接下载从 114.95 MiB 降至 47.78 MiB。

WT 在此主机上的单向吞吐约 1.0–1.15 Gbps，WSS / HTTP/2 约 10–14 Gbps。这个差距是当前实现和测试环境的实测结果，不是 WebTransport 协议的统一带宽上限，也不能宣称 WT 总体性能优于现有模式。慢读者测试只验证一条停止读取的连接存在时另一条回显连接仍可通信，不是完整的过载可用性测试。

### 更高并发与受损链路

| 场景 | 运行次数 / 标称负载时长 | 下载吞吐，Mbps | 实际时长，s | 混合负载 RTT | RSS，MiB |
|---|---|---:|---:|---|---:|
| 128 连接下载 | 3 / 2 s | 1073.857 | 5.297 | — | 57.50 |
| mixed128 | 3 / 2 s | 1078.124 | 5.268 | P50 110.267 ms；P95 中位数 379.681 ms | 65.22 |
| +200 ms RTT、100 Mbps，单连接下载 | 2 / 3 s | 49.317 | 3.790 | — | 34.86 |
| +200 ms RTT、100 Mbps，mixed8 | 2 / 3 s | 88.237 | 6.408 | P50 中位数 302.897 ms；两次 P95 588.211 / 1126.878 ms | 66.01 |
| +40 ms RTT、100 Mbps、每方向 1% 随机丢包，单连接下载 | 1 / 1.5 s | 2.962 | 12.568 | — | 25.92 |
| 同上，mixed4 | 1 / 1.5 s | 2.941 | 36.897 | 4 个样本，P50 285.132 ms；观测 P95 / 最大值 1157.092 ms | 27.61 |

原始数据：[128 并发](../benchmarks/results/webtransport-20261211/tcp-reviewed-128.csv)、[200 ms RTT](../benchmarks/results/webtransport-20261211/tcp-reviewed-rtt200.csv)、[随机丢包](../benchmarks/results/webtransport-20261211/tcp-review-loss1.csv)。全部命令及退出状态见 [reviewed-commands.json](../benchmarks/results/webtransport-20261211/reviewed-commands.json)。

mixed128 三次 RTT 样本数为 17、11、24，P95 分别为 379.681、511.248、212.667 ms；200 ms RTT 的两次 mixed8 只有 10、8 个样本。少量样本的 P95 只能作为观察值。128 条活跃批量连接已实测，不代表验证了成千上万连接、长期运行或多节点故障切换。

随机丢包测试虽完成传输，但排空耗时显著增加：单连接传输 4,653,056 字节，mixed4 传输 13,565,952 字节。不能把较短的标称负载窗口误当作总耗时，也不能据此认为有损网络性能问题已解决。

## UDP：报文大小、发送节奏与丢包

WebTransport 对适合当前协商大小的 UDP 报文使用 QUIC Datagram；超过大小限制的报文通过可靠流转发。可靠流只保证隧道内这一段的有序可靠传输，本地 UDP socket、队列以及业务接收端仍可能丢包。

第一轮矩阵使用 8 个来源、3 秒负载，每组 3 次；每批最多 16 个报文，额外接收窗口 350 ms。所有记录的重复报文数均为 0。

| 场景 | 报文大小 | 合计发送率，pps | 窗口内回包吞吐，Mbps | 窗口结束仍未收到，% | 空闲 RTT P50，ms | 负载 RTT P95，ms |
|---|---:|---:|---:|---:|---:|---:|
| 直接 UDP | 1024 B | 20000 | 163.927 | 0 | 0.142 | 2.538 |
| WT | 1024 B | 20000 | 163.870 | 0 | 0.177 | 4.399 |
| WSS | 1024 B | 20000 | 163.668 | 0 | 0.156 | 4.690 |
| HTTP/2 + TLS | 1024 B | 20000 | 163.630 | 0 | 0.177 | 4.591 |
| WT，由服务端发起转发 | 1024 B | 20000 | 163.753 | 0 | 0.173 | 4.200 |
| WT，大报文可靠流回退 | 8192 B | 1000 | 63.657 | 5.143 | 0.168 | 24.511 |
| WT，+40 ms RTT、100 Mbps、每方向 1% 随机丢包 | 1024 B | 2000 | 2.021 | 85.721 | 46.117 | 783.074 |

命令与全部文件名见 [udp-commands.json](../benchmarks/results/webtransport-20261211/udp-commands.json)。代表性原始记录：[直接 UDP](../benchmarks/results/webtransport-20261211/udp-direct-0.json)、[WT](../benchmarks/results/webtransport-20261211/udp-webtransport-0.json)、[WSS](../benchmarks/results/webtransport-20261211/udp-wss-0.json)、[HTTP/2](../benchmarks/results/webtransport-20261211/udp-https2-0.json)、[反向 WT](../benchmarks/results/webtransport-20261211/udp-wt-reverse-0.json)、[大报文](../benchmarks/results/webtransport-20261211/udp-wt-large-0.json)、[受损链路](../benchmarks/results/webtransport-20261211/udp-wt-wan40-loss1-0.json)。同一前缀的 `-1.json`、`-2.json` 是另两次运行。

前五组每次发送并收到 60,032 个报文。批量发送使实际发送数略高于 `rate × duration`。大报文组每次发送 3,072 个，未收到比例为 3.353%–5.306%；受损链路组每次发送 6,016 个，未收到比例为 85.605%–88.447%。不能用空闲时的 RTT 代替持续负载结果，也不能把这些缺失全部归因于配置的随机丢包。

### 逐包发送复测

为观察发送突发和接收窗口的影响，第二轮改为每批 1 个报文、额外接收 2000 ms；其他条件为 8 个来源、3 秒负载，每组 2 次，重复报文数均为 0。**批量大小和接收窗口同时变化，不能把所有改善都归因于逐包发送。**

| 场景 | 报文大小 | 合计发送率，pps | 窗口内回包吞吐，Mbps | 窗口结束仍未收到，% | 负载 RTT P95，ms |
|---|---:|---:|---:|---:|---:|
| 直接 UDP | 8192 B | 1000 | 65.536 | 0 | 0.943 |
| WT，大报文可靠流回退 | 8192 B | 1000 | 65.536 | 0 | 3.911 |
| WT，+40 ms RTT、100 Mbps、每方向 1% 随机丢包 | 1024 B | 200 | 1.576 | 2.500 | 141.527 |
| 同上，提高发送率 | 1024 B | 2000 | 2.145 | 78.725 | 1938.416 |

命令及 8 项成功退出记录见 [udp-paced-v2-commands.json](../benchmarks/results/webtransport-20261211/udp-paced-v2-commands.json)。原始记录：[直接 UDP](../benchmarks/results/webtransport-20261211/udp-paced-v2-large-direct-0.json)、[大报文 WT](../benchmarks/results/webtransport-20261211/udp-paced-v2-large-webtransport-0.json)、[200 pps](../benchmarks/results/webtransport-20261211/udp-paced-v2-loss1-rate200-0.json)、[2000 pps](../benchmarks/results/webtransport-20261211/udp-paced-v2-loss1-rate2000-0.json)；各组另一次结果为同前缀的 `-1.json`。

直接 UDP 与 WT 的两次大报文测试均在负载窗口内收齐 3000 个报文。WT 的 P99 中位数为 25.507 ms，直接 UDP 为 2.111 ms。受损链路在 200 pps 时，每次发送 600 个、收到 585 个，其中 577 个在负载窗口内；2000 pps 时，每次发送 6000 个，只收到 1280 / 1273 个，其中 834 / 737 个在负载窗口内。

逐包发送与更长接收窗口没有解决高负载下的拥塞问题。当前结果更适合支持“低发送率时可用，需按应用容忍度控制 UDP 发送率”的结论，不支持“任意网络下 UDP 都能无损高速转发”。

## 结果文件分类

最终 TCP 判断使用 `tcp-reviewed`、`tcp-reviewed-128`、`tcp-reviewed-rtt200`、`tcp-review-loss1`。初始 `tcp-webtransport` 与 WSS / HTTP/2 用于比较。所有中间与失败数据也保留，避免只展示最佳结果：

- `tcp-adaptive`、`tcp-final`、`tcp-priority`、`tcp-bdp` 是调整过程中的中间实验，文件名中的 `final` 不表示最终验收结果。
- `tcp-wan40` 是较早的无配置丢包模拟补充数据；`wan` 只是历史文件名，不是真实广域网测试。
- `tcp-quic-rtt40` 遇到旧版压测工具问题；`tcp-wan40-loss1` 达到当时的 180 秒场景超时。这两组不能作为完整性能样本。
- 首轮 `udp-paced-*` 的 WT 场景在就绪阶段遇到 connection refused，没有形成有效负载样本；原始日志及 [失败命令记录](../benchmarks/results/webtransport-20261211/udp-paced-commands.json) 保留。有效复测使用 `udp-paced-v2-*`。

## 复现

在仓库根目录运行，使用空输出目录，避免 TCP CSV 追加到旧结果。下列为 Unix shell 示例；真实命令参数以结果目录中的命令记录为准。

```sh
cargo build --release --locked --bin tcpudp-http-tunnel --example perf --example udp_perf
results_dir="$(mktemp -d)"

# 最终 TCP 基线。WSS / HTTP/2 对照分别替换 tunnel-protocol。
target/release/examples/perf --tunnel-protocol webtransport --modes https2 \
  --workers 4 --workloads latency,upload,download,duplex,parallel,mixed,slowreader \
  --parallel 32 --duration-ms 2000 --repeats 3 --samples 80 \
  --label tcp-reviewed --output "$results_dir/tcp-reviewed.csv"

target/release/examples/perf --tunnel-protocol webtransport --modes https2 \
  --workers 4 --workloads parallel,mixed --parallel 128 --duration-ms 2000 \
  --repeats 3 --label tcp-reviewed-128 --output "$results_dir/tcp-reviewed-128.csv"

target/release/examples/perf --tunnel-protocol webtransport --modes https2 \
  --workers 4 --rtt-ms 200 --bandwidth-mbps 100 --workloads download,mixed \
  --parallel 8 --duration-ms 3000 --repeats 2 --label tcp-reviewed-rtt200 \
  --output "$results_dir/tcp-reviewed-rtt200.csv"

target/release/examples/perf --tunnel-protocol webtransport --modes https2 \
  --workers 4 --rtt-ms 40 --bandwidth-mbps 100 --quic-loss-ppm 10000 \
  --workloads download,mixed --parallel 4 --duration-ms 1500 --repeats 1 \
  --label tcp-review-loss1 --output "$results_dir/tcp-review-loss1.csv"

# 原始 UDP 基线，每次使用独立 JSON 文件。
for run in 0 1 2; do
  target/release/examples/udp_perf --mode webtransport --parallel 8 \
    --duration-ms 3000 --size 1024 --rate 20000 --batch-size 16 --drain-ms 350 \
    --output "$results_dir/udp-webtransport-$run.json"
done

# 逐包大报文与有损链路复测。
for run in 0 1; do
  for mode in direct webtransport; do
    target/release/examples/udp_perf --mode "$mode" --parallel 8 \
      --duration-ms 3000 --size 8192 --rate 1000 --batch-size 1 --drain-ms 2000 \
      --output "$results_dir/udp-paced-v2-large-$mode-$run.json"
  done
  for rate in 200 2000; do
    target/release/examples/udp_perf --mode webtransport --parallel 8 \
      --duration-ms 3000 --size 1024 --rate "$rate" --batch-size 1 --drain-ms 2000 \
      --rtt-ms 40 --bandwidth-mbps 100 --quic-loss-ppm 10000 \
      --output "$results_dir/udp-paced-v2-loss1-rate$rate-$run.json"
  done
done
```

WebTransport 需要 TLS 和端到端 UDP 可达；普通 Nginx HTTP 反向代理不会因为启用 HTTP/3 就自动支持 WebTransport 代理。此报告没有测量生产入口，也没有把本机测试当作 Linux / Windows 吞吐验证或四平台发布 CI 通过的证明。
