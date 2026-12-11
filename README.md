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

[快速上手](#快速上手) · [配置说明](#配置约定) · [性能实测](#性能与测试) · [部署与文档](#按需阅读)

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

**测试环境：** 2026-12-11，Apple M1 Max / macOS arm64，release 构建，每端 4 个工作线程。

**测试通道：** WebTransport（HTTP/3 / QUIC + TLS），本机直连，无 Nginx。结果来自优化后的源码，尚未包含在 v0.7.0 下载包中；默认 `auto` 优先 WS/WSS，不能套用下表数值。

**延迟 · 越低越好**

| TCP 业务场景 | 往返 P95（ms） |
| --- | ---: |
| 空闲，64 B 回显 | 0.227 |
| 空闲，16 KiB 回显 | 0.615 |
| 32 路混合负载 | **6.770** |
| 另一连接停止读取时，独立连接回显 | 0.338 |

**吞吐量 · 越高越好**

| TCP 业务场景 | 吞吐量（Mbps） |
| --- | ---: |
| 单连接下载 | 927.9 |
| 单连接全双工，双向合计 | 1220.5 |
| 32 路混合负载，下载合计 | 1065.4 |

**资源占用 · 两端进程合计**

| TCP 业务场景 | CPU（核） | 内存 RSS（MiB） |
| --- | ---: | ---: |
| 32 路混合负载 | 2.65 | 49.6 |

32 路混合负载 = 32 条持续下载连接 + 1 条 64 B 回显连接。以上为 3 次运行各自指标的中位数，持续负载每次标称 5 秒。P95 表示约 95% 的已测请求不超过该耗时；RSS 是负载后快照，非峰值。

<details>
<summary>TCP 建连与测量口径</summary>

控制会话已预先建立；就绪时间指业务连接可用，不是进程启动时间。各运行 3 轮。

| 连接阶段 | 就绪 P50（ms） | 就绪 P95（ms） | 每轮样本数 |
| --- | ---: | ---: | ---: |
| 首条业务连接 | 1.730 | — | 1 |
| 后续业务连接 | 1.669 | 1.815 | 10 |

空闲及慢读者场景每轮各 200 个样本。32 路混合负载的 RTT P50 / P99 分别为 3.657 / 8.494 ms；三轮 P95 为 6.460 / 6.770 / 7.790 ms，吞吐范围为 974.3–1081.1 Mbps。

回显逐个等待回复，并非固定请求率压测。吞吐按业务字节计算，包含排空时间；回显只在标称负载窗口内发起。短时测量存在波动。

</details>

<details>
<summary>高并发、反向转发与受限网络</summary>

均为 TCP 经 WebTransport，每场景只测 1 次。混合负载包含指定数量的下载连接及 1 条 64 B 回显连接；反向表示业务应用连接服务端监听端口，访问客户端目标。

| 场景 | 下载吞吐量（Mbps） | 回显 P95（ms） |
| --- | ---: | ---: |
| 128 路混合负载 | 923.0 | 45.288 |
| 反向 32 路混合负载 | 966.6 | 7.329 |
| 模拟 +200 ms RTT / 100 Mbps，单连接下载 | 49.8 | — |
| 同一限速模型，8 路混合负载 | 89.9 | 575.910 |

128 路及受限网络场景标称负载 3 秒，反向场景 5 秒。三项混合负载的回显样本分别为 170、1156、9 个；受限 8 路场景实际传输及排空耗时为 6.412 秒。限速和延迟由本机用户态 UDP 中继模拟，并非真实 WAN，少量样本仅供参考。

</details>

<details>
<summary>UDP 原生数据报与大报文</summary>

UDP 是转发前的业务协议，通道仍为 WebTransport。各场景有 8 个来源：1024 B 报文以合计 20000 包/秒走 QUIC Datagram；8192 B 报文以合计 1000 包/秒回退可靠流。

| 场景 | 回包吞吐量（Mbps） | RTT P95（ms） | 缺失率（%） |
| --- | ---: | ---: | ---: |
| 1024 B 原生数据报 | 163.4 | 4.535 | 0 |
| 8192 B 大报文，单次短测 | 65.5 | 31.824 | 0 |
| 8192 B 大报文，三轮复测 | 65.5 | 2.349 | 0 |

前两项各测 1 次、负载 2 秒；三轮复测每次负载 3 秒。1024 B 每批最多 16 包、额外接收 350 ms；8192 B 每批 1 包、额外接收 2 秒。

吞吐只计负载窗口内回包，缺失率及 RTT 还计入额外接收窗口。所有运行无重复包，三轮大报文复测每轮收齐 3000 包，P95 为 7.710 / 2.145 / 2.349 ms。单次短测出现过 31.824 ms，复测中位数不是稳定延迟保证；隧道内可靠也不代表端到端 UDP 不丢包。

</details>

<details>
<summary>功能验证与测试范围</summary>

**148 项通过 · 0 失败 · 3 项忽略。** 优化后本机 release 回归、Clippy（警告视为错误）、格式检查和 release 构建通过。

| 验证范围 | 结果 |
| --- | --- |
| WS/WSS、HTTP/HTTPS × HTTP/1.1 / HTTP/2、WebTransport | 双向 TCP、并发、多端口、二进制传输与半关闭通过 |
| TCP / UDP 混合 | 报文边界、多来源、反向转发、协议不匹配拒绝及重连通过 |
| 配置、认证与手动重载 | 密钥和证书轮换、错误配置保留旧服务、保存不自动生效及未变更实例连接保留通过 |
| WT 写流调度 | 取消后重试不丢失或重复字节，单线程大流与小流共同前进通过 |
| 真实 Nginx | 3 项测试忽略，本轮未验证代理场景 |

WS/WSS、HTTP/2、HTTP/1.1 本轮只做功能回归，没有重测性能。随机丢包性能、Linux / Windows 性能、真实 WAN、Ingress、生产入口及长期稳定性也未在本轮测量。

[原始测量记录](benchmarks/results/webtransport-fairness-20261211/README.md) · [功能测试日志](benchmarks/results/webtransport-fairness-20261211/validation-1.log)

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
| 查看性能实测 | [场景汇总](#性能与测试) · [原始记录](benchmarks/results/webtransport-fairness-20261211/README.md) |
| 自行编译 | [源码构建](docs/BUILDING.md) |
| 经过反向代理 | [多层 Nginx](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| 使用 `/helloworld` 入口访问 22 / 3000 / 3306 | [部署示例](deploy/nbfeyy/DEPLOY.md) |

Nginx 每层需传递 WebSocket Upgrade 头并关闭请求与响应缓冲；代理空闲超时应大于心跳周期，模板采用 **15 秒心跳 / 60 秒超时**。
