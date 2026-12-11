# tcpudp-http-tunnel

**简体中文** · [English](README.en.md) · [日本語](README.ja.md) · [Español](README.es.md)

**把 TCP / UDP 服务放进 HTTP 隧道。**

用 Rust 编写，一个可执行文件同时运行多个客户端与服务端实例。两端都能监听端口、访问对端服务。

[**下载运行包**](https://github.com/wittyna/tcpudp-http-tunnel/releases/latest)：Linux amd64 / arm64 · macOS arm64 · Windows amd64。每个包均支持客户端、服务端与混合运行。

<p align="center">
  <a href="docs/assets/tunnel-overview.svg">
    <img src="docs/assets/tunnel-overview.svg" width="100%" alt="双向转发架构：客户端主动建立隧道，双方通过 WebSocket、WebTransport、HTTP/2 或 HTTP/1.1 访问对端的 TCP/UDP 服务。">
  </a>
</p>

| 能力 | 支持 |
| --- | --- |
| 双向转发 | 多端口 TCP / UDP；TCP 全双工与半关闭，UDP 保留报文边界与回复 |
| 自动选协议 | **WS / WSS** → WebTransport（HTTPS）→ HTTP/2 → HTTP/1.1 |
| 代理与认证 | HTTPS、共享密钥认证、Nginx / Ingress、多层路径改写 |
| 单进程管理 | YAML 配置、多角色实例、心跳重连、命令热加载 |

## 快速上手

**1. 下载、解压并生成密钥**

从 [Releases](https://github.com/wittyna/tcpudp-http-tunnel/releases/latest) 下载对应平台的压缩包。解压后只有 `tcpudp-http-tunnel`（Windows 为 `.exe`），无需安装 Rust。配置文件由你创建，示例保留在本仓库。

以下命令在解压目录执行，适用于 **Linux / macOS**；Windows 使用 [PowerShell 启动步骤](deploy/WINDOWS-AMD64.md)。

```sh
(umask 077; ./tcpudp-http-tunnel --generate-key > tunnel.key)
```

<details>
<summary>Windows（PowerShell）</summary>

```powershell
.\tcpudp-http-tunnel.exe --generate-key | Set-Content -Encoding ascii .\tunnel.key
```

</details>

**2. 创建 `config.yml`**

下面在本机用一个进程启动两个实例，将 `127.0.0.1:10022` 转发到本机已有的 SSH 服务 `127.0.0.1:22`：

```yaml
instances:
  server:
    mode: server
    listen: "127.0.0.1:8080"
    auth_key_file: tunnel.key
    targets:
      ssh:
        address: "127.0.0.1:22"

  client:
    mode: client
    server: "http://127.0.0.1:8080/tunnel"
    auth_key_file: tunnel.key
    forwards:
      - listen: "127.0.0.1:10022"
        target: ssh
```

**3. 检查并启动**

```sh
./tcpudp-http-tunnel --config config.yml --check
./tcpudp-http-tunnel --config config.yml
```

<details>
<summary>Windows（PowerShell）</summary>

```powershell
.\tcpudp-http-tunnel.exe --config config.yml --check
.\tcpudp-http-tunnel.exe --config config.yml
```

</details>

看到 `authenticated ... routes ready` 后，另开终端连接：

```sh
ssh -p 10022 your-user@127.0.0.1
```

两台机器部署时，将两个实例分别放入各自的配置文件，使用同一密钥，调整服务端监听地址和客户端 URL。公网使用 **HTTPS**，可由 Nginx 终止 TLS。两端使用同一个程序。

## 配置约定

- **`mode`** 只决定谁建立隧道：`client` 主动连接，`server` 接受连接。
- **`forwards`** 在本端监听，`target` 引用**对端** `targets` 的名称；**`targets`** 声明本端允许对方访问的服务。两种角色都能同时配置两者。
- **TCP 默认，UDP 显式指定**：在对应的 `forwards` 和 `targets` 条目都加 `protocol: udp`。WebTransport 可原生传输 UDP 数据报，其他模式通过可靠流承载。
- **`instances` 可添加多个实例**，混合运行两种角色。每个服务端实例接受一个活跃客户端；多个客户端使用多个服务端实例。
- **密钥二选一**：`auth_key_file` 或 `auth_key`。文件路径相对 YAML 所在目录；两端的密钥必须相同。

`tunnel_protocol` 默认为 `auto`，也可设为 `websocket`、`webtransport`、`http2` 或 `http1` 固定协议。客户端 URL 支持路径；经过代理改写后，需匹配服务端 `path`（默认 `/tunnel`）。

使用 **WebTransport** 时，两端指定 `tunnel_protocol: webtransport`，客户端使用 `https://`，服务端直接配置 TLS 并开放对应 UDP 端口。普通 Nginx HTTP 反代不能直接转发它；参见 [WebTransport 部署](deploy/WEBTRANSPORT.md)。默认 `auto` 仍优先 WebSocket；WebTransport 探测超时可回退，明确拒绝或认证/TLS 错误会停止回退。

## 更新配置

保存文件后，**手动触发**重载。Linux / macOS 使用：

```sh
kill -HUP <PID>
# 已安装 systemd 服务时，也可以使用：
sudo systemctl reload tcpudp-http-tunnel
```

Windows 在运行程序的控制台按 **Ctrl+Break** 重载，按 **Ctrl+C** 退出。

加载失败保留旧服务；成功后仅重启发生变化的实例，其已有连接会断开。密钥和证书更新同样需要重载，结果以日志为准。网络中断后客户端会重连，已有 TCP 连接需要业务应用重新建立。

## 性能与测试

**2026-12-11 · Apple M1 Max / macOS arm64 · release 构建。** 本轮两端和目标都在本机，每个隧道进程 4 个工作线程。下表是 **TCP 业务经 WebTransport（HTTP/3 / QUIC，含 TLS）** 的三轮交错对照，没有经过 Nginx；`mixed32` 表示 **32 条持续下载连接 + 1 条 64 B 回显连接**。

**版本范围：**基线为 `v0.7.0`（`37fd919`），优化后为当前源码中的 `active16` 实现（尚未发布）；已发布的 `v0.7.0` 下载包尚不包含这项优化。`auto` 仍优先 WS/WSS，以下结果不能视作默认模式的性能。

| 场景 / 指标 | 优化前 | 优化后 |
| --- | ---: | ---: |
| 空闲 64 B 往返 P95 | 0.367 ms | 0.227 ms |
| 单连接下载 | 920.321 Mbps | 927.850 Mbps |
| 单连接全双工，两方向合计 | 1220.543 Mbps | 1220.543 Mbps |
| mixed32 下载吞吐 | 1065.913 Mbps | 1065.363 Mbps |
| mixed32 小包往返 P95 | 100.831 ms | **6.770 ms** |
| mixed32 CPU / RSS | 2.530 核 / 53744 KiB | 2.648 核 / 50800 KiB |

**如何读数：**P95 表示该次测试中约 95% 的已测请求耗时不超过此值；多轮汇总取每轮指标的中位数。Mbps 是业务数据速率；CPU、RSS 合计两端进程，RSS 为负载后的快照，非峰值。回显逐个等待回复，并非固定请求率压测；吞吐计算包含排空时间，小包探针仅在标称负载窗口发起。

<details>
<summary>TCP：建连、空闲、满载、慢读者及协议对照</summary>

本轮 WT 每组 3 次，下载、全双工及 mixed32 每次标称 5 秒；空闲及慢读者各 200 个样本，热连接就绪各 10 个、冷连接就绪各 1 个。就绪指业务连接可用，不是进程启动时间；控制会话已预先建立。

| 本轮 WT 场景 | 优化前 | 优化后 |
| --- | ---: | ---: |
| 冷连接就绪，耗时 | 2.271 ms | 1.730 ms |
| 热连接就绪，P50 / P95 | 1.751 / 1.989 ms | 1.669 / 1.815 ms |
| 空闲 16 KiB RTT P95 | 0.692 ms | 0.615 ms |
| 另一连接停止读取时，小包 RTT P95 | 0.294 ms | 0.338 ms |
| mixed32 RTT P50 / P99 | 24.285 / 180.998 ms | 3.657 / 8.494 ms |

mixed32 P95 中位数下降 **93.3%**，CPU 增加 **4.7%**。吞吐中位数接近，但第三轮下降 **7.6%**；慢读者场景 P95 增加 0.044 ms，单连接下载 RSS 增加 4.1%。全部轮次和资源数据见[本轮报告](docs/WEBTRANSPORT-FAIRNESS.md)及[原始结果](benchmarks/results/webtransport-fairness-20261211/README.md)。

**协议对照来自同日 v0.7.0 发布前的开发工作区，均含 TLS、直连 loopback；不包含本轮公平调度优化，也不是统一发布包实测。** 每组 3 次、持续负载每次标称 2 秒，空闲和慢读者各 80 个样本。WSS / HTTP/2 未随本轮 WT 改动重测，不能与上表拼成同一轮排名。

| TCP 业务场景 | WebTransport | WSS | HTTP/2 + TLS |
| --- | ---: | ---: | ---: |
| 空闲 64 B RTT P95，ms | 0.362 | 0.336 | 0.315 |
| 空闲 16 KiB RTT P95，ms | 0.566 | 0.167 | 0.272 |
| 单连接上传，Mbps | 1066.838 | 12291.230 | 14199.074 |
| 单连接下载，Mbps | 999.378 | 11898.140 | 11914.165 |
| 单连接全双工合计，Mbps | 1284.461 | 12512.115 | 12940.125 |
| 32 连接下载，Mbps | 1145.086 | 10392.983 | 10559.301 |
| mixed32 下载，Mbps | 1130.324 | 10149.466 | 10447.282 |
| mixed32 RTT P95，ms | 99.678 | 219.111 | 11.437 |
| mixed32 CPU，核 | 2.474 | 2.227 | 3.889 |
| mixed32 RSS，MiB | 52.19 | 55.55 | 100.95 |
| 慢读者存在时，小包 RTT P95，ms | 0.625 | 0.658 | 0.490 |

WT 在此主机上的大流量吞吐明显低于 WSS / HTTP/2；这不是协议的统一带宽上限。原始 CSV、样本数及复现命令见[协议对照报告](docs/WEBTRANSPORT-PERFORMANCE.md)。

</details>

<details>
<summary>高并发、反向转发、限速、高延迟和随机丢包</summary>

下表均为 **TCP 经 WT**，本轮每组每版本只运行 **1 次**。`mixedN` 为 N 条下载加 1 条 64 B 回显连接；反向表示业务应用连接服务端的监听端口，访问客户端目标。128 并发和限速场景标称 3 秒，反向场景 5 秒。

| 场景 | 吞吐 Mbps：优化前 → 后 | 小包 RTT P95 ms：优化前 → 后 |
| --- | ---: | ---: |
| mixed128 | 938.334 → 922.992 | 282.555 → 45.288 |
| 反向 mixed32 | 970.506 → 966.625 | 108.679 → 7.329 |
| 模拟 +200 ms RTT / 100 Mbps，单连接下载 | 52.162 → 49.832 | — |
| 同一限速模型，mixed8 | 90.478 → 89.943 | 680.101 → 575.910 |

四组吞吐均有下降。mixed128 小包样本数为 24 → 170，限速 mixed8 仅 8 → 9，反向 mixed32 为 141 → 1156；少量样本的 P95 只能作为观察值。限速 mixed8 的实际传输与排空耗时为 7.359 → 6.412 秒。详见[本轮报告](docs/WEBTRANSPORT-FAIRNESS.md)。

较早批次另测了 **128 连接纯下载**，3 次、标称负载 2 秒，吞吐中位数为 **1073.857 Mbps**，实际传输与排空耗时中位数 **5.297 秒**；这项没有本轮优化后的对照。

**随机丢包为较早批次，本轮未重测。** WT 的用户态 UDP 中继模拟 +40 ms RTT / 100 Mbps / 每方向 1% 随机丢包，每组 1 次，标称负载 1.5 秒：

| TCP 经 WT 的场景 | 下载 Mbps | 实际传输与排空耗时 | 小包 RTT P95 |
| --- | ---: | ---: | ---: |
| 单连接下载 | 2.962 | 12.568 s | — |
| mixed4 | 2.941 | 36.897 s | 1157.092 ms，仅 4 个样本 |

这些模拟不是真实 WAN；队列和本机 socket 还可能丢包，配置的 1% 不是最终有效丢包率。优化未证明解决了有损网络问题。完整数据见[受损链路报告](docs/WEBTRANSPORT-PERFORMANCE.md)。

</details>

<details>
<summary>UDP：协议对照、大报文、发送节奏和丢包</summary>

这里的 **UDP 是转发前的业务协议**。WT 对适合协商大小的报文使用 QUIC Datagram，超大报文回退可靠流；WSS / HTTP/2 用可靠流承载。隧道内可靠不等于端到端 UDP 不丢包。

**同日较早矩阵：**来自 v0.7.0 发布前开发工作区，并非统一发布包实测。8 个来源、3 秒负载、每组 3 次，每批最多 16 包，额外接收 350 ms。pps 为所有来源的合计发送率；吞吐只计负载窗口内的回包，缺失率还计入额外接收窗口，RTT 包含该窗口收到的回复。所有运行均无重复包。

| 场景 | 报文 B / pps | 回包 Mbps | 缺失率 | 负载 RTT P95，ms |
| --- | ---: | ---: | ---: | ---: |
| 直接 UDP | 1024 / 20000 | 163.927 | 0% | 2.538 |
| WT | 1024 / 20000 | 163.870 | 0% | 4.399 |
| WSS | 1024 / 20000 | 163.668 | 0% | 4.690 |
| HTTP/2 + TLS | 1024 / 20000 | 163.630 | 0% | 4.591 |
| 反向 WT | 1024 / 20000 | 163.753 | 0% | 4.200 |
| WT，大报文可靠流回退 | 8192 / 1000 | 63.657 | 5.143% | 24.511 |
| WT，+40 ms RTT / 100 Mbps / 每方向 1% 随机丢包 | 1024 / 2000 | 2.021 | 85.721% | 783.074 |

**逐包发送复测：**仍为 8 来源、3 秒负载，改为每批 1 包、额外接收 2 秒，每组 2 次。两项条件同时变化，改善不能只归因于逐包发送。

| 场景 | 报文 B / pps | 回包 Mbps | 缺失率 | 负载 RTT P95，ms |
| --- | ---: | ---: | ---: | ---: |
| 直接 UDP | 8192 / 1000 | 65.536 | 0% | 0.943 |
| WT，大报文可靠流回退 | 8192 / 1000 | 65.536 | 0% | 3.911 |
| WT，同一丢包模型 | 1024 / 200 | 1.576 | 2.500% | 141.527 |
| WT，同一丢包模型 | 1024 / 2000 | 2.145 | 78.725% | 1938.416 |

高发送率下仍有严重排队和丢包。以上属于优化前测量，详见[UDP 报告与原始记录](docs/WEBTRANSPORT-PERFORMANCE.md)。

**本轮优化补测：**1024 B / 20000 pps 的单次检查中，缺失率为 2.576% → 0%；8192 B / 1000 pps 单次检查两边均收齐，但 P95 为 2.815 → 31.824 ms。随后针对大报文做三轮交错复测，每轮 3 秒、8 来源、每批 1 包、额外接收 2 秒：

| 8192 B / 1000 pps，本机 WT | 优化前 | 优化后 |
| --- | ---: | ---: |
| 三次 RTT P95，ms | 6.489 / 74.468 / 1.846 | 7.710 / 2.145 / 2.349 |
| RTT P95 中位数，ms | 6.489 | 2.349 |
| 回包吞吐，每次 | 65.536 Mbps | 65.536 Mbps |
| 三轮合计收到 / 发送 | 9000 / 9000 | 9000 / 9000 |

六次均无重复包。复测没有重现一致的退步，但不能据此承诺 UDP 延迟稳定提升；首轮异常和全部复测均保留在[本轮报告](docs/WEBTRANSPORT-FAIRNESS.md)。

</details>

<details>
<summary>HTTP/1.1 与多层 Nginx：既有测量，非本轮复测</summary>

这些是 **旧版本的独立测量**，仅说明已测过的部署场景，不能作为当前版本的性能排名。均为 Apple M1 Max / macOS、每组 3 次取中位数；两层真实 Nginx 各使用 1 个 worker。40 ms / 1 Gbps 是用户态整形模型，不模拟真实 TCP 拥塞控制或丢包。

| 测量版本 / 日期 | TCP 业务通道及路径 | 上传 Mbps | 下载 Mbps | 空闲 64 B RTT P95，ms |
| --- | --- | ---: | ---: | ---: |
| v0.2 / 12-04 | HTTP/1.1，直连 | 13627.45 | 7998.05 | 0.40 |
| v0.2 / 12-04 | HTTP/1.1 + TLS，直连 | 9436.16 | 10981.20 | 0.41 |
| v0.2 / 12-04 | HTTP/1.1，两层 Nginx | 6268.89 | 4620.11 | 0.48 |
| v0.2 / 12-04 | HTTP/1.1 + TLS，两层 Nginx | 6119.60 | 4900.61 | 0.47 |
| v0.2 / 12-04 | HTTP/1.1 + TLS，两层 Nginx + 40 ms / 1 Gbps | 971.00 | 973.11 | 52.50 |
| v0.3.0 / 12-07 | WSS，两层 Nginx | 7976.83 | 7862.84 | 0.42 |
| v0.3.0 / 12-07 | HTTP/2 + TLS，两层 Nginx | 8631.30 | 6739.19 | 0.41 |
| v0.3.0 / 12-07 | WSS，两层 Nginx + 40 ms / 1 Gbps | 972.15 | 974.13 | 50.70 |
| v0.3.0 / 12-07 | HTTP/2 + TLS，两层 Nginx + 40 ms / 1 Gbps | 971.30 | 970.09 | 52.43 |

日期均为 2026 年。入口协议与 Nginx 上游协议不同：这里 WSS 用 HTTP/1.1 Upgrade，HTTP/2 入口转为 HTTP/1.1 上游。上述普通 HTTP 反代没有测试 WT。完整时长、满载延迟、反向转发及原始数据见[HTTP/1.1 / HTTP/2 报告](benchmarks/UNIFIED_REPORT.md)和[WSS / HTTP/2 代理报告](benchmarks/WS_REPORT.md)。

</details>

<details>
<summary>功能回归、代理覆盖和测试边界</summary>

本轮优化后的本机 release 回归：**148 项通过、0 失败、3 项忽略**；Clippy（警告视为错误）、格式检查和 release 构建通过。[完整日志](benchmarks/results/webtransport-fairness-20261211/validation-1.log) / [命令记录](benchmarks/results/webtransport-fairness-20261211/validation-commands.json)。

| 场景 | 验证结果 |
| --- | --- |
| WS/WSS、HTTP/HTTPS × HTTP/1.1 / HTTP/2、WT | 双向 TCP、并发、多端口、二进制传输与半关闭通过 |
| UDP / TCP 混合 | 报文边界、多来源、反向转发、协议不匹配拒绝及重连通过 |
| 配置与认证 | YAML 校验、密钥和证书轮换、错误配置保留旧服务通过 |
| 手动重载 | 保存不自动生效；SIGHUP 后仅变更实例重启；未变更实例连接保留 |
| WT 写流调度 | 取消后重试不丢失或重复字节、单线程大流与小流共同前进通过 |
| 真实 Nginx 路径改写、空闲超时与重启、UDP 两层代理 | 本轮 3 项忽略，没有据此宣称通过；已有验证见下方报告 |

既有 Nginx 测试覆盖两层路径改写、**2 秒代理超时 / 1 秒心跳 / 7 秒业务空闲**、半关闭后的延迟回复和代理重启后新连接恢复，见[代理验证](benchmarks/WS_REPORT.md)。`/helloworld` 本地部署夹具的 WSS、H2、H1 自动回退及强制模式共 6 场景通过，见[入口验证](benchmarks/RELEASE_0.6.1.md)；这不等于访问过线上地址。

本轮没有测量 Linux / Windows 性能、真实 WAN、Kubernetes Ingress、生产入口、长期稳定性或万级并发；未重新执行随机丢包性能矩阵及跨平台发布验证。上述性能数值不能当作生产 SLA。

</details>

## 按需阅读

| 需要做什么 | 文档 / 示例 |
| --- | --- |
| 分别配置两端 | [服务端](config/server.yml) · [客户端](config/client.yml) |
| 配置多实例或调整参数 | [混合运行](config/multi.yml) · [完整配置（含 TLS）](config/full.yml) |
| 启用 WebTransport | [部署与限制](deploy/WEBTRANSPORT.md) · [服务端](config/webtransport-server.yml) · [客户端](config/webtransport-client.yml) |
| 转发 UDP | [UDP 配置与限制](deploy/UDP.md) |
| Linux 常驻运行 | [部署与 systemd](deploy/LINUX.md) |
| Windows 运行 | [PowerShell 启动与重载](deploy/WINDOWS-AMD64.md) |
| 查看性能实测 | [场景汇总](#性能与测试) · [WT 优化对照](docs/WEBTRANSPORT-FAIRNESS.md) · [协议与受损链路](docs/WEBTRANSPORT-PERFORMANCE.md) |
| 自行编译 | [源码构建](docs/BUILDING.md) |
| 经过反向代理 | [多层 Nginx](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| 使用 `/helloworld` 入口访问 22 / 3000 / 3306 | [部署示例](deploy/nbfeyy/DEPLOY.md) |

Nginx 每层需传递 WebSocket Upgrade 头并关闭请求与响应缓冲；代理空闲超时应大于心跳周期，模板采用 **15 秒心跳 / 60 秒超时**。
