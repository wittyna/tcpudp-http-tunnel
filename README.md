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

## 按需阅读

| 需要做什么 | 文档 / 示例 |
| --- | --- |
| 分别配置两端 | [服务端](config/server.yml) · [客户端](config/client.yml) |
| 配置多实例或调整参数 | [混合运行](config/multi.yml) · [完整配置（含 TLS）](config/full.yml) |
| 启用 WebTransport | [部署与限制](deploy/WEBTRANSPORT.md) · [服务端](config/webtransport-server.yml) · [客户端](config/webtransport-client.yml) |
| 转发 UDP | [UDP 配置与限制](deploy/UDP.md) |
| Linux 常驻运行 | [部署与 systemd](deploy/LINUX.md) |
| Windows 运行 | [PowerShell 启动与重载](deploy/WINDOWS-AMD64.md) |
| 查看性能实测 | [WebTransport 性能与限制](docs/WEBTRANSPORT-PERFORMANCE.md) |
| 自行编译 | [源码构建](docs/BUILDING.md) |
| 经过反向代理 | [多层 Nginx](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| 使用 `/helloworld` 入口访问 22 / 3000 / 3306 | [部署示例](deploy/nbfeyy/DEPLOY.md) |

Nginx 每层需传递 WebSocket Upgrade 头并关闭请求与响应缓冲；代理空闲超时应大于心跳周期，模板采用 **15 秒心跳 / 60 秒超时**。
