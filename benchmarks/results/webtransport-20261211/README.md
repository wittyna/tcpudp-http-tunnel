# WebTransport 实测数据 · 2026-12-11

详细结论、统计口径与复现命令见 [性能报告](../../../docs/WEBTRANSPORT-PERFORMANCE.md)。环境见 [environment.json](environment.json)：Apple M1 Max / macOS arm64，本机 loopback，每个隧道进程 4 个 Tokio 工作线程。

| 数据 | 用途 |
|---|---|
| [tcp-reviewed.csv](tcp-reviewed.csv) | 最终 WT：延迟、单连接、32 并发、混合负载、慢读者，3 次 |
| [tcp-reviewed-128.csv](tcp-reviewed-128.csv) | 最终 WT：128 并发，3 次 |
| [tcp-reviewed-rtt200.csv](tcp-reviewed-rtt200.csv) | 最终 WT：模拟 +200 ms RTT / 100 Mbps，2 次 |
| [tcp-review-loss1.csv](tcp-review-loss1.csv) | 最终 WT：模拟 +40 ms RTT / 100 Mbps / 每方向 1% 随机丢包，1 次 |
| [tcp-webtransport.csv](tcp-webtransport.csv)、[tcp-websocket.csv](tcp-websocket.csv)、[tcp-http2.csv](tcp-http2.csv) | 较早的 WT、WSS、HTTP/2 基线，各 3 次 |
| [reviewed-commands.json](reviewed-commands.json) | 最终 TCP 的完整命令、退出码与耗时 |
| [udp-commands.json](udp-commands.json) | UDP 原始矩阵：7 组，每组 3 次，每批 16 包 / 额外接收 350 ms |
| [udp-paced-v2-commands.json](udp-paced-v2-commands.json) | UDP 逐包复测：4 组，每组 2 次，每批 1 包 / 额外接收 2000 ms |

UDP 命令记录中的 `--output` 指向每次运行的 JSON。每个前缀另有 `.log`；隧道端点日志为 `.client.log` / `.server.log`。TCP CSV 中的 `https2` 是 HTTPS 夹具标签，实际协议见 `tunnel_protocol` 列。

最终 WT mixed32 RTT P95 的逐次中位数为 99.678 ms，RSS 快照 52.19 MiB，下载 1130.324 Mbps；本机大流量吞吐仍低于 WSS / HTTP/2。逐包 8192 B UDP 在 1000 pps 下两次均收齐；模拟受损链路在 200 pps 下仍未收到 2.5%，2000 pps 下仍未收到约 78.7%，负载 RTT P95 约 1.94 秒。负面结果同样保留。

`tcp-adaptive`、`tcp-final`、`tcp-priority`、`tcp-bdp` 是中间实验；`tcp-wan40` 是较早的本机模拟补充数据。`tcp-quic-rtt40` 遇到旧版压测工具问题，`tcp-wan40-loss1` 达到旧的 180 秒场景超时，均不是完整样本。[udp-paced-commands.json](udp-paced-commands.json) 记录首轮逐包测试，其中 WT 场景在就绪阶段失败；应使用 `udp-paced-v2` 的有效负载结果。

这些结果不代表真实 WAN、峰值内存、长期稳定性或四平台发布验证。吞吐按实际传输与排空时长计算；UDP 吞吐只统计负载窗口内回包，缺失比例还包含额外接收窗口。报告中的汇总是逐次指标的中位数，不是合并样本分位数。
