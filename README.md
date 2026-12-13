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

[快速上手](#快速上手) · [配置说明](#配置约定) · [竞品对比](#竞品对比) · [性能实测](#性能与测试) · [部署与文档](#按需阅读)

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

### SOCKS5 动态代理

SOCKS5 适合“目标地址在使用时才决定”的场景：例如本地电脑通过隧道访问远端内网中的 SSH、数据库、HTTP 服务，或者需要访问很多不同的 `host:port`。应用只连接一个本地 SOCKS5 端口，不需要为每个目标再写一条 `forwards`。

| 配置 | 作用 |
| --- | --- |
| `socks5.listen` | 在本端开启 SOCKS5 入口，应用连接这个地址。可选。 |
| `socks5.allow` | 声明本端允许对端访问的目标白名单。可选。 |

两端都要有 `socks5` 字段，才能在控制连接中启用 SOCKS5 能力；一端可以只配置 `listen`，另一端只配置 `allow`。应用发起请求后，由目标所在端连接最终的 `host:port`。`allow: ["*"]` 会允许任意目标，可能形成开放代理，生产环境应使用明确的白名单。

单进程在同一台机器上测试时，把 `server` URL 改为 `http://127.0.0.1:8080/tunnel`；公网部署则保留 HTTPS，并让 Nginx 转发到服务端监听端口。

**完整双端配置**（可保存为 [`config/socks5.yml`](config/socks5.yml)）。如果部署在两台机器上，每台机器保留对应的一个实例；如果由一个进程管理两端，可以保留下面两个实例。

```yaml
instances:
  server:
    mode: server
    listen: "0.0.0.0:8080"
    path: "/tunnel"
    tunnel_protocol: auto
    auth_key_file: secrets/tunnel.key
    socks5:
      # 服务器本机应用可通过它访问 client.allow 中的目标。
      listen: "127.0.0.1:2080"
      # 允许对端访问服务器本机的 SSH、应用和 MySQL。
      allow:
        - "127.0.0.1:22"
        - "127.0.0.1:3000"
        - "127.0.0.1:3306"

  client:
    mode: client
    server: "https://tunnel.example.com/tunnel"  # Nginx 终止 TLS，并转发到 server:8080
    tunnel_protocol: auto
    auth_key_file: secrets/tunnel.key
    socks5:
      # 客户端本机应用使用这个 SOCKS5 入口。
      listen: "127.0.0.1:1080"
      # 允许对端访问客户端本机的应用。
      allow:
        - "127.0.0.1:9000"
```

使用示例：

```sh
# 通过 client 侧 SOCKS5 访问 server 侧 SSH
curl --proxy socks5h://127.0.0.1:1080 http://internal.example
ssh -o 'ProxyCommand=nc -x 127.0.0.1:1080 %h %p' user@127.0.0.1

# 如果要让 server 侧应用访问 client 侧目标，使用 127.0.0.1:2080
curl --proxy socks5h://127.0.0.1:2080 http://127.0.0.1:9000
```

固定 `forwards` 与 SOCKS5 的选择：

| 场景 | 建议 |
| --- | --- |
| 只暴露固定的 22、3000、3306 等端口 | 使用 `forwards`，规则更明确，应用直接连接本地转发端口 |
| 目标很多、目标地址经常变化，或应用本身支持 SOCKS5 | 使用 SOCKS5，只维护 `allow` 白名单 |
| 应用不支持 SOCKS5，且只需要少数固定服务 | 使用 `forwards` |

对比表中的“SOCKS5 代理”指上面的动态 `host:port` 代理能力，不代表自动开放所有目标，也不等同于固定端口转发。

## 更新配置

保存文件后，**手动触发**重载。Linux / macOS 使用：

```sh
kill -HUP <PID>
# 已安装 systemd 服务时，也可以使用：
sudo systemctl reload tcpudp-http-tunnel
```

Windows 在运行程序的控制台按 **Ctrl+Break** 重载，按 **Ctrl+C** 退出。

加载失败保留旧服务；成功后仅重启发生变化的实例，其已有连接会断开。密钥和证书更新同样需要重载，结果以日志为准。网络中断后客户端会重连，已有 TCP 连接需要业务应用重新建立。

## 竞品对比

按 **2026-12-11** 各项目官方文档与源码核对。✓ 表示支持；— 表示未提供或未见官方支持。协议行指**隧道的数据通道**，TCP / UDP 指被转发的业务协议。

| 能力 | **本项目** | [Chisel](https://github.com/jpillora/chisel) | [wstunnel](https://github.com/erebe/wstunnel) | [GOST](https://gost.run/en/) | [frp](https://github.com/fatedier/frp) | [rathole](https://github.com/rathole-org/rathole) |
| --- | --- | --- | --- | --- | --- | --- |
| TCP / UDP 转发 | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| 正向 / 反向端口转发 | ✓ / ✓ | ✓ / ✓ | ✓ / ✓ | ✓ / ✓ | 反向 / visitor | 反向 |
| WS / WSS 数据通道 | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| 普通 HTTP/1.1 数据通道（非 WS） | ✓ | — | — | ✓ PHT | — | — |
| HTTP/2 数据通道 | ✓ | — | ✓ | ✓ | — | — |
| WebTransport（HTTP/3） | ✓ | — | ✓ | ✓ | — | — |
| 同一可执行文件用于两端 | ✓ | ✓ | ✓ | ✓ | `frpc` / `frps` 分开 | ✓ |
| 单进程混合客户端与服务端 | ✓ 多实例 | — | — | ✓ services / chains | — | — |
| 连接认证 | 共享密钥 | SSH 用户认证 / 指纹 | mTLS / 路径限制 | 用户认证 / 插件 | Token / OIDC | 服务级 Token |
| 配置入口 | YAML | CLI + JSON 认证文件 | CLI + YAML 限制规则 | CLI / YAML / JSON | TOML / YAML / JSON | TOML |
| 动态配置 / 热加载 | 手动，实例级 | 认证文件自动更新 | 限制规则 / 证书自动更新 | Web API | `frpc` 代理规则重载 | 服务配置自动更新 |
| SOCKS5 代理（动态目标） | ✓ | ✓ | ✓ | ✓ | 内置插件 | — |
| 带宽限速 | — | — | — | ✓ | ✓ | — |
| 管理 API / Prometheus | — / — | — / — | — / — | ✓ / ✓ | ✓ / ✓ | — / — |

本项目侧重**两端对称的命名目标配置、单进程多实例管理，以及多种 HTTP 通道**。GOST 和 frp 提供更丰富的代理与运维能力；wstunnel 的传输协议覆盖也包含 WebTransport。

<details>
<summary>对比口径与官方资料</summary>

- 正向 / 反向指业务监听的位置，与 TCP 的双向收发无关。frp 的 visitor 提供私有服务访问，不能等同于本项目两端对称的 `forwards` / `targets`。
- 同一个可执行文件可用于两端，不代表一个进程能同时运行两种角色。GOST 通过 services / chains 组合接受连接与主动转发。
- 非 WS 的 HTTP/1.1 指普通 HTTP 请求承载隧道数据；不把 HTTP 网站代理或 CONNECT 计入该行。GOST 的 PHT 使用 GET / POST。原生 QUIC 也不等于 WebTransport；frp 支持 QUIC，但未列为支持 WebTransport。
- 热加载仅列出已说明的范围，不表示所有参数均可无中断更新。本项目变更实例的现有会话会断开。此表为能力对比，尚未做竞品在相同环境下的性能实测。

官方资料：[Chisel 功能与认证](https://github.com/jpillora/chisel#readme) · [wstunnel 协议与限制配置](https://github.com/erebe/wstunnel#readme) · [GOST PHT](https://gost.run/en/tutorials/protocols/pht/) / [WebTransport](https://gost.run/en/tutorials/protocols/http3/) / [动态配置](https://gost.run/en/tutorials/api/config/) / [服务模型](https://gost.run/en/concepts/service/) · [frp 配置](https://gofrp.org/en/docs/features/common/configure/) / [传输](https://gofrp.org/en/docs/reference/client-configures/) / [重载与插件](https://github.com/fatedier/frp#readme) · [rathole 功能](https://github.com/rathole-org/rathole#readme) / [传输配置](https://github.com/rathole-org/rathole/blob/main/src/config.rs) / [运行模式](https://github.com/rathole-org/rathole/blob/main/src/lib.rs)。

</details>

## 性能与测试

**测试环境：** 2026-12-11，Apple M1 Max / macOS arm64，release 构建，每端 4 个工作线程。本机直连，各通道串行测试 3 轮，每次持续负载 3 秒；下表为每轮指标的中位数。

**通道覆盖：** WS/WSS、HTTP/1.1、HTTP/2 及各自 TLS 模式、WebTransport（HTTP/3 / QUIC + TLS）。全部使用同一份优化后源码编译的程序；这些结果尚未对应到 v0.7.0 下载包。默认 `auto` 优先 WS/WSS。

**TCP 延迟 · 越低越好**

| 通道 | 空闲 64 B P95（ms） | 空闲 16 KiB P95（ms） | 混合 32 路 P95（ms） | 慢读者隔离 P95（ms） |
| --- | ---: | ---: | ---: | ---: |
| 直连参考（无隧道） | 0.161 | 0.106 | 43.991 | 0.173 |
| WS | 0.390 | 0.189 | 155.215 | 0.459 |
| WSS | 0.352 | 0.186 | 149.966 | 0.427 |
| HTTP/1.1 | 0.369 | 0.168 | 161.462 | 0.364 |
| HTTP/1.1 + TLS | 0.360 | 0.217 | 161.801 | 0.375 |
| HTTP/2 | 0.346 | 0.199 | 12.396 | 0.448 |
| HTTP/2 + TLS | 0.394 | 0.218 | 11.325 | 0.454 |
| WebTransport | 0.380 | 0.522 | 6.395 | 0.481 |

**TCP 吞吐量 · 越高越好**

| 通道 | 上传（Mbps） | 下载（Mbps） | 全双工合计（Mbps） | 混合 32 路（Mbps） |
| --- | ---: | ---: | ---: | ---: |
| 直连参考（无隧道） | 51753.2 | 43032.1 | 53129.6 | 27768.4 |
| WS | 18305.8 | 13208.1 | 17724.4 | 10033.1 |
| WSS | 11908.2 | 11824.3 | 12344.2 | 10190.5 |
| HTTP/1.1 | 14760.2 | 11199.8 | 13567.1 | 9376.0 |
| HTTP/1.1 + TLS | 9841.4 | 11878.9 | 15235.1 | 9609.9 |
| HTTP/2 | 15449.0 | 9488.8 | 9198.6 | 10466.3 |
| HTTP/2 + TLS | 14001.8 | 11645.5 | 12726.3 | 10260.0 |
| WebTransport | 996.0 | 1005.9 | 1279.3 | 1122.9 |

**资源占用 · 32 路混合负载，两端进程合计**

| 通道 | CPU（核） | RSS（MiB） |
| --- | ---: | ---: |
| WS | 1.46 | 46.5 |
| WSS | 2.28 | 52.5 |
| HTTP/1.1 | 1.80 | 113.3 |
| HTTP/1.1 + TLS | 2.44 | 122.0 |
| HTTP/2 | 3.10 | 116.5 |
| HTTP/2 + TLS | 3.98 | 96.0 |
| WebTransport | 2.58 | 53.1 |

混合 32 路 = 32 条不限速下载连接 + 1 条 64 B 回显连接，各通道达到的吞吐不同，**不是相同流量下的延迟排名**。慢读者隔离指另一连接停止读取时，独立连接的回显延迟。P95 约覆盖 95% 的已测请求；RSS 是负载后快照，非峰值。

本轮共 86 次性能测试：85 次完成，1 次超时；超时场景见下方「反向转发与双层 Nginx」。

<details>
<summary>建连、样本数与测量口径</summary>

控制会话预先建立；就绪时间指业务连接可用，不是进程启动或控制会话握手。首条连接每轮 1 个样本，后续连接每轮 10 个样本；空闲和慢读者场景每轮各 200 个样本。

| 通道 | 首条就绪（ms） | 后续就绪 P95（ms） |
| --- | ---: | ---: |
| 直连参考（无隧道） | 0.575 | 0.291 |
| WS | 2.392 | 1.820 |
| WSS | 4.856 | 3.225 |
| HTTP/1.1 | 3.260 | 1.988 |
| HTTP/1.1 + TLS | 7.246 | 4.943 |
| HTTP/2 | 2.476 | 1.894 |
| HTTP/2 + TLS | 2.848 | 1.926 |
| WebTransport | 2.614 | 1.748 |

| 通道 | 混合样本数最少 | 混合样本数最多 | 混合 P95 最低（ms） | 混合 P95 最高（ms） |
| --- | ---: | ---: | ---: | ---: |
| 直连参考（无隧道） | 75 | 117 | 39.435 | 46.583 |
| WS | 25 | 26 | 145.610 | 215.106 |
| WSS | 25 | 28 | 139.617 | 216.855 |
| HTTP/1.1 | 21 | 29 | 154.749 | 320.196 |
| HTTP/1.1 + TLS | 23 | 24 | 154.037 | 229.849 |
| HTTP/2 | 265 | 279 | 11.982 | 12.655 |
| HTTP/2 + TLS | 291 | 296 | 11.184 | 11.478 |
| WebTransport | 772 | 827 | 6.199 | 6.667 |

回显逐个等待回复，P95 取各轮 P95 的中位数，不合并样本计算。吞吐按业务字节、十进制 Mbps 计，包含排空时间；全双工合计两个方向。CPU 不含压测器和业务目标。直连参考没有隧道进程，不列资源占用。

</details>

<details>
<summary>反向转发与双层 Nginx</summary>

负载均为 3 秒。反向场景及 UDP 代理场景各测 1 次；TCP 代理的 HTTP/2 及 TLS 模式各测 3 次，其余各 1 次。反向表示连接服务端监听端口，访问客户端目标。双层 Nginx 1.28.0 均执行路径改写；HTTP/2 仅为客户端至外层代理的一段，代理上游使用 HTTP/1.1，TLS 在外层终止。普通 HTTP 代理不适用 WebTransport，表中以「—」表示。

**TCP 延迟 · 越低越好**

| 通道 | 反向混合 P95（ms） | Nginx 混合 P95（ms） |
| --- | ---: | ---: |
| WS | 154.719 | 367.844 |
| WSS | 158.036 | 295.046 |
| HTTP/1.1 | 160.036 | 410.484 |
| HTTP/1.1 + TLS | 233.639 | 247.442 |
| HTTP/2 | 17.686 | 18093.854 |
| HTTP/2 + TLS | 26.245 | — |
| WebTransport | 6.983 | — |

**TCP 吞吐量 · 越高越好**

| 通道 | 反向下载（Mbps） | 反向混合（Mbps） | Nginx 下载（Mbps） | Nginx 混合（Mbps） |
| --- | ---: | ---: | ---: | ---: |
| WS | 13050.7 | 10115.9 | 6871.0 | 6064.0 |
| WSS | 11225.0 | 9809.6 | 8071.3 | 5903.7 |
| HTTP/1.1 | 13656.4 | 8758.3 | 6312.4 | 5520.0 |
| HTTP/1.1 + TLS | 9822.3 | 9103.4 | 7106.4 | 5920.6 |
| HTTP/2 | 9038.3 | 12297.9 | 6884.1 | 220.1 |
| HTTP/2 + TLS | 11383.2 | 10844.5 | 7550.4 | — |
| WebTransport | 1071.3 | 1001.7 | — | — |

HTTP/2 代理满载时出现数秒级停顿，每个完成的混合负载只采到 3 个回显样本。HTTP/2 + TLS 的 3 轮中有 1 轮在 30 秒内未排空而失败，混合结果以「—」标记；另外两轮与失败日志均保留。少量样本的 P95 不能视为稳定分位数。

| 通道 | 反向回显样本数 | Nginx 样本数最少 | Nginx 样本数最多 |
| --- | ---: | ---: | ---: |
| WS | 26 | 16 | 16 |
| WSS | 25 | 17 | 17 |
| HTTP/1.1 | 22 | 16 | 16 |
| HTTP/1.1 + TLS | 22 | 17 | 17 |
| HTTP/2 | 221 | 3 | 3 |
| HTTP/2 + TLS | 170 | — | — |
| WebTransport | 729 | — | — |

</details>

<details>
<summary>UDP：各通道、反向转发与大报文</summary>

UDP 是转发前的业务协议。每场景 8 个来源，负载 3 秒。常规 1024 B 报文合计发送 20000 包/秒，每批最多 16 包，额外接收 350 ms；大报文 8192 B 合计 1000 包/秒，每批 1 包，额外接收 2 秒。常规无代理场景为 3 轮中位数，其余各 1 次；直连参考没有反向或代理场景，以「—」表示。

WebTransport 对小报文使用 QUIC Datagram，大报文回退可靠流；其他通道经可靠流转发。回包吞吐只计负载窗口，RTT 和缺失率包括额外接收窗口。**固定发送率未测出最大 UDP 带宽**；使用可靠流也不保证端到端 UDP 无丢包。

**UDP 延迟 · 越低越好**

| 通道 | 1024 B P95（ms） | 8192 B P95（ms） | 反向 P95（ms） | Nginx P95（ms） |
| --- | ---: | ---: | ---: | ---: |
| 直连参考（无隧道） | 2.386 | 1.288 | — | — |
| WS | 4.791 | 4.694 | 4.761 | 7.277 |
| WSS | 4.733 | 4.851 | 4.775 | 6.511 |
| HTTP/1.1 | 4.836 | 5.171 | 4.801 | 7.113 |
| HTTP/1.1 + TLS | 4.851 | 6.157 | 4.741 | 3.075 |
| HTTP/2 | 4.679 | 6.241 | 4.609 | 7.156 |
| HTTP/2 + TLS | 4.573 | 5.617 | 5.499 | 6.569 |
| WebTransport | 4.341 | 4.307 | 4.336 | — |

**UDP 吞吐量 · 越高越好**

| 通道 | 1024 B 回包（Mbps） | 8192 B 回包（Mbps） | 反向回包（Mbps） | Nginx 回包（Mbps） |
| --- | ---: | ---: | ---: | ---: |
| 直连参考（无隧道） | 163.9 | 65.5 | — | — |
| WS | 163.6 | 65.5 | 163.9 | 163.9 |
| WSS | 163.6 | 65.4 | 163.7 | 163.9 |
| HTTP/1.1 | 163.9 | 65.5 | 163.9 | 163.9 |
| HTTP/1.1 + TLS | 163.9 | 65.5 | 163.6 | 163.9 |
| HTTP/2 | 163.6 | 65.5 | 163.9 | 163.9 |
| HTTP/2 + TLS | 163.7 | 65.5 | 163.8 | 163.9 |
| WebTransport | 163.9 | 65.5 | 163.9 | — |

**缺失率 · 取三轮中的最大值，保留异常情况**

| 通道 | 1024 B 缺失（%） | 8192 B 缺失（%） | 反向缺失（%） | Nginx 缺失（%） |
| --- | ---: | ---: | ---: | ---: |
| 直连参考（无隧道） | 0.000 | 0.000 | — | — |
| WS | 0.000 | 0.000 | 0.035 | 0.000 |
| WSS | 0.000 | 0.000 | 0.000 | 0.027 |
| HTTP/1.1 | 0.000 | 0.000 | 0.000 | 0.000 |
| HTTP/1.1 + TLS | 0.000 | 0.000 | 0.000 | 0.000 |
| HTTP/2 | 0.030 | 0.000 | 0.000 | 0.000 |
| HTTP/2 + TLS | 0.000 | 0.000 | 0.020 | 0.000 |
| WebTransport | 0.000 | 0.000 | 0.000 | — |

</details>

<details>
<summary>验证范围与完整记录</summary>

已有本机 release 回归 **148 项通过、0 失败**，Clippy、格式检查和构建通过。本轮另执行 3 项真实 Nginx 测试，覆盖路径改写、TLS、半关闭、空闲心跳和代理重启，全部通过。

本轮没有测 Linux / Windows 性能、真实 WAN、Ingress、生产入口、随机丢包或长期稳定性。更高并发及受限网络的 WebTransport 补充结果见独立记录，不混入上述统一条件的对比。

[完整分场景结果与原始记录](benchmarks/results/channel-matrix-20261211/README.md) · [Nginx 功能测试日志](benchmarks/results/channel-matrix-20261211/nginx-validation.log) · [WebTransport 高并发 / 受限网络补充](docs/WEBTRANSPORT-FAIRNESS.md)

</details>

## 按需阅读

| 需要做什么 | 文档 / 示例 |
| --- | --- |
| 分别配置两端 | [服务端](config/server.yml) · [客户端](config/client.yml) |
| 配置多实例或调整参数 | [混合运行](config/multi.yml) · [完整配置（含 TLS）](config/full.yml) |
| 启用 WebTransport | [部署与限制](deploy/WEBTRANSPORT.md) · [服务端](config/webtransport-server.yml) · [客户端](config/webtransport-client.yml) |
| 使用 SOCKS5 动态代理 | [SOCKS5 示例](config/socks5.yml) |
| 转发 UDP | [UDP 配置与限制](deploy/UDP.md) |
| Linux 常驻运行 | [部署与 systemd](deploy/LINUX.md) |
| Windows 运行 | [PowerShell 启动与重载](deploy/WINDOWS-AMD64.md) |
| 查看性能实测 | [场景汇总](#性能与测试) · [原始记录](benchmarks/results/channel-matrix-20261211/README.md) |
| 自行编译 | [源码构建](docs/BUILDING.md) |
| 经过反向代理 | [多层 Nginx](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| 使用 `/helloworld` 入口访问 22 / 3000 / 3306 | [部署示例](deploy/nbfeyy/DEPLOY.md) |

Nginx 每层需传递 WebSocket Upgrade 头并关闭请求与响应缓冲；代理空闲超时应大于心跳周期，模板采用 **15 秒心跳 / 60 秒超时**。
