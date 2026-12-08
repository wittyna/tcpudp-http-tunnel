# 0.3.0：WSS 与 HTTP/2 对照

测量日期：2026-12-07。环境：macOS ARM64 / Apple M1 Max，Rust 1.95.0，真实 Nginx 1.28.0，每层 1 个 worker。全部使用最终 release 统一程序，包含认证、心跳、命名路由和内部数据帧。测量串行执行，期间没有编译或其他测试任务。

两组都经过两层 Nginx 和 TLS，客户端 URL 带路径及查询参数。`ws` 组强制 WSS，使用 HTTP/1.1 Upgrade；`http` 组关闭 WS，使用 HTTPS HTTP/2 配对 POST。CSV 中的 `mode=https2` 表示入口具备 TLS 和 HTTP/2 能力，**不表示 WSS 使用 HTTP/2**。Nginx 上游均为 HTTP/1.1。

- 每组 3 次重复，每种持续负载 1.5 秒。空闲延迟每次本机 100 个样本、模拟 WAN 20 个样本；新数据隧道建立每次 10 个样本。
- 表内数值为各次指标的中位数，p95 是三次 p95 的中位数，不是合并样本的 p95。短时满载测试的探针样本较少，见下表样本数，不代表长期分位数。
- 单向吞吐以 TCP 应用有效字节计，全双工为双向合计；计时含负载停止后的排空。建立耗时含新数据隧道的握手、认证、路由和目标就绪响应，控制会话已先建立。
- 模拟 WAN 是应用层有界队列、每方向 1 Gbps 整形和 40 ms RTT 模型，不模拟丢包、TCP 拥塞控制或真实公网握手。没有在生产域名或原生 Linux amd64 硬件上测量性能。

## 吞吐与空闲延迟

| 场景 | 传输 | 上传 Mbps | 下载 Mbps | 双向合计 Mbps | 64B RTT p95 ms | 建立 p50 ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 本机两层 Nginx | WSS | 7976.83 | 7862.84 | 7231.50 | 0.42 | 2.34 |
| 本机两层 Nginx | HTTPS H2 | 8631.30 | 6739.19 | 8621.17 | 0.41 | 2.49 |
| 两层 Nginx + 40ms / 1Gbps 模型 | WSS | 972.15 | 974.13 | 1870.56 | 50.70 | 185.14 |
| 两层 Nginx + 40ms / 1Gbps 模型 | HTTPS H2 | 971.30 | 970.09 | 1631.53 | 52.43 | 186.18 |

## 满载延迟与内存

`mixed` 同时进行 8 路下载和一条 64B 往返探针。`slowreader` 让另一个下载连接停止读取，再测探针。本机运行 slowreader；WAN 模型的全局排队信号量会人为放大阻塞，因此不将其用于 WAN 慢读结论。RSS 为客户端、服务端和两层 Nginx 的合计采样，不是峰值或内存上限，也不包括压测驱动进程。

| 场景 | 传输 | 满载探针 p95 ms | 每次满载样本数 | 慢读探针 p95 ms | 本组合最大采样 RSS MiB |
| --- | --- | ---: | --- | ---: | ---: |
| lan | WSS | 195.50 | 11/10/11 | 0.645 | 44.3 |
| lan | HTTPS H2 | 108.49 | 21/20/19 | 0.578 | 91.0 |
| wan40 | WSS | 151.76 | 16/16/16 | 未测 | 44.6 |
| wan40 | HTTPS H2 | 181.01 | 11/11/10 | 未测 | 60.8 |

这些结果不支持“WS 在所有负载下更快”的结论。默认优先 WS 是传输选择策略；可以用 `transport = "http"` 保留 HTTP/2 连接复用。WSS 每条数据隧道使用独立双向连接及 TLS 握手，HTTP/2 使用现有连接上的 streams；两者的建立成本和满载行为不同。本机饱和吞吐由应用、TLS、代理和系统共同限制；满载小包延迟显著高于空闲，不能保证各业务完全隔离。

实现沿用 64 KiB 复制缓冲、TCP_NODELAY、有界背压和应用心跳，WS 写入分块不超过 64 KiB、接收帧/消息不超过 128 KiB，避免无界缓存。HTTP 回退继续使用原有 H2 窗口和分离上传/下载连接池。对低延迟业务，应在实际链路上限制总速率、控制并发或隔离带宽；本报告没有逐项 CPU profile，也没有证明所有网络场景均不存在瓶颈。

## 功能和 Linux 交付验证

- fmt、Clippy `-D warnings`、55 个普通测试及 2 个真实 Nginx 测试通过，共 57 项。
- WS/WSS、显式 URL、自动优先、HTTP/2 和 HTTP/1.1 回退、多端口、双向二进制、TCP 半关闭、认证失败、限流、Ping/Pong、超大消息及无效 Upgrade 拒绝均有覆盖。
- 两层真实 Nginx：2 秒代理空闲超时、1 秒应用心跳、7 秒业务空闲；双向 FIN 后延迟回复，以及代理重启后的新连接恢复。覆盖 WS/WSS 与入口 H2 开关；WS Upgrade 始终为 H1。
- 专用配置 `/helloworld → /tunnel` 在本地可信测试证书下完成 WSS GET/101、剥离 Upgrade 后 H2 POST/200 和 H1 POST/200 三种场景；三路各传输 256 KiB，目标用 echo fixture 替代。没有访问生产服务器。
- Linux amd64 静态 musl 程序在 Docker amd64 模拟环境通过 19 个 lib 和 9 个 runtime 测试、配置校验及连续三次 SIGTERM 停止。检查并拒绝 ELF 动态解释器或共享库依赖。没有实际 systemd 开机验证。
- 本轮发现并修复正常关闭时的竞态：取消信号和后台任务同时就绪，原先可能误报 `listener worker stopped unexpectedly`。回归测试先复现失败，修复后通过，并保留真正异常退出的错误报告。

## 复现

```sh
cargo build --release --locked --bin tcp-http-tunnel --example perf
python3 benchmarks/run_ws_suite.py /absolute/path/to/nginx
python3 benchmarks/summarize_ws.py
python3 scripts/verify_linux_amd64.py
python3 scripts/verify_nbfeyy_profile.py
```

Linux 验证需先交叉构建该 target 的程序和测试，并准备 Docker 镜像；命令见部署文档。基准拒绝覆盖现有文件，复测需同时给运行和汇总脚本指定相同的新 `--prefix`。原始 CSV/log 保存于 `benchmarks/results/`；本次表格共 102 条指标记录。旧 0.2.0 报告不作为这次 WSS 的测量数据。

最终二进制 SHA-256：

- macOS ARM64: `826985afa3843faf973456a6dcaab245b141c80634d0c0abd2ac00890b983d9c`

- Linux amd64: `4f81ee93f48724cb01f78e3d2f342d23cd77a31166026163b3c979e22f72001c`
