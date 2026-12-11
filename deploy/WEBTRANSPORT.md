# WebTransport 部署

WebTransport 使用 HTTP/3 + QUIC，在加密连接中承载多条独立的可靠流和数据报。TCP 业务仍可靠、有序，支持双向传输与半关闭；UDP 小报文可直接使用 QUIC Datagram。两端仍使用同一个程序、相同的认证密钥，以及原有 `forwards` / `targets` 规则。

## 选择连接方式

| 配置 | 行为 |
| --- | --- |
| `tunnel_protocol: auto` | 客户端优先 WS/WSS，再尝试 WebTransport（仅 `https://`），之后回退 HTTP/2、HTTP/1.1 |
| `tunnel_protocol: webtransport` | 只使用 WebTransport；无法连接时重试，不切换其他协议 |
| `tunnel_protocol: websocket` / `http2` / `http1` | 固定使用对应的现有协议 |

`auto` 在 UDP 不可达或 WebTransport 探测超时时继续回退；远端明确拒绝 WebTransport 连接、TLS 校验失败、认证失败或路径被拒绝时停止回退。当前所用 WebTransport 库不能可靠区分“不支持 WebTransport”的明确拒绝与认证/TLS 拒绝，因此即使该入口仍能提供 HTTP/2，也不会在收到明确拒绝后继续切换。遇到只支持普通 HTTP/3 的入口，可明确设置 `websocket`、`http2` 或 `http1`，或者部署支持 WebTransport 的通路。

UDP 不可达的探测结果缓存 60 秒，后续连接使用可用协议，冷却结束后可再次探测。客户端使用 `ws://` / `wss://` URL 时只使用 WebSocket。希望优先使用 WebTransport 时，两端直接指定 `webtransport`。

WebTransport 需要客户端到服务端的 **UDP 通路**、有效的 TLS 证书和 `https://` URL。证书需覆盖 URL 中的域名；私有 CA 通过客户端 `tls.ca_cert` 指定。TLS 加密之外，仍会校验共享密钥，不需要另配 WebTransport 密钥。

服务端监听方式：

| 服务端配置 | 隧道监听 |
| --- | --- |
| `webtransport` + `tls.cert` / `tls.key` | 只监听指定地址的 UDP 端口 |
| `auto` + `tls.cert` / `tls.key` | 同一地址、同一端口号同时监听 TCP 与 UDP |
| 无 TLS 的 `auto` 或其他固定协议 | 仅 TCP |

TLS `auto` 启动和重载时需要 TCP、UDP 端口均可绑定；UDP 端口被占用也会导致加载失败。`--check` 检查配置、密钥和 TLS 材料，不绑定端口、不探测远端是否可达。

## 最小部署

使用 [服务端示例](../config/webtransport-server.yml) 与 [客户端示例](../config/webtransport-client.yml)。服务端已有 `127.0.0.1:22/TCP` SSH 和 `127.0.0.1:53/UDP` DNS 时，示例分别提供客户端 `10022/TCP` 与 `15353/UDP` 入口。不需要 DNS 转发时，移除两端 `server-dns` 规则即可。

1. 执行 `./tcpudp-http-tunnel --generate-key`，将输出保存为两端配置目录中的 `tunnel.key`；限制文件读取权限。
2. 将证书链和私钥放入服务端配置目录下的 `certs/`。客户端 URL 改成证书覆盖的域名，DNS 指向服务端。
3. 在主机防火墙、安全组和路由器放行 **4433/UDP**。如果服务端使用 TLS `auto`，还需放行 **4433/TCP** 才能使用其他协议。
4. 在各自机器执行配置检查并启动：

```sh
# 服务端
./tcpudp-http-tunnel --config config/webtransport-server.yml --check
./tcpudp-http-tunnel --config config/webtransport-server.yml

# 客户端
./tcpudp-http-tunnel --config config/webtransport-client.yml --check
./tcpudp-http-tunnel --config config/webtransport-client.yml
```

认证完成后测试业务：

```sh
ssh -p 10022 your-user@127.0.0.1
dig @127.0.0.1 -p 15353 example.com
```

服务端也可以添加 `forwards`，客户端添加对应 `targets`，从服务端发起 TCP 或 UDP 业务连接。`mode` 只决定谁主动建立隧道。多个实例可放进一个 YAML，由一个进程或 systemd 服务管理。

## Nginx、Ingress 与路径

普通 Nginx HTTP `proxy_pass`、WebSocket Upgrade 配置及“开启 HTTP/3”都不能据此认定支持 WebTransport 反向代理。使用 WebTransport 需要以下方式之一：

- UDP 直接到达本程序，由本程序终止 TLS 和 HTTP/3。
- 四层 UDP 转发，保持同一 QUIC 连接的后端亲和，由本程序终止 TLS 和 HTTP/3。
- 明确支持 WebTransport 会话、双向流和数据报的代理，按其文档配置并验证。

UDP 透传不会改写 URL 路径；客户端 URL 的路径需匹配本程序的 `path`。负载均衡或 NAT 的 UDP 空闲超时应大于 `heartbeat_interval`，并留出网络抖动余量。

已有 `https://nbfeyy.scibooks.net:3001/helloworld` 的多层 Nginx 部署及服务端 `22 / 3000 / 3306` 三个目标继续使用 [原部署模板](nbfeyy/DEPLOY.md)。默认 `auto` 优先 WSS，不要求为现有 HTTP 反代开放 UDP。若要让同一域名和端口使用 WebTransport，还需把 **3001/UDP** 引到本程序、为其配置域名证书，并让最终 `path` 为 `/helloworld`；TCP 侧已有的 `/helloworld` → `/tunnel` 改写不会应用到 UDP 通路。也可为 WebTransport 单独配置端口和实例。

## 并发、UDP 与恢复

客户端复用 QUIC 会话，每条 TCP 连接和每个 UDP 来源会话使用独立双向流。单条流的丢包重传不会阻塞其他流的数据交付，但它们仍共享带宽和连接级拥塞控制。一个慢读连接也仍消耗连接窗口和内存；增加并发数不会自动增加带宽。

UDP 报文在路径允许的数据报大小内使用原生 QUIC Datagram，允许丢失和乱序；超过限制时，完整报文通过该会话的可靠流传输，不截断。阈值由连接实际能力决定，不是固定的 1200 字节。混合传输大小不同的报文时也可能发生乱序。端到端报文上限及源地址限制见 [UDP 说明](UDP.md)。

- `max_connections` 限制业务连接/UDP 会话；`udp_queue_capacity` 限制每来源队列。队列拥塞时丢包，避免一个来源阻塞其他来源。
- `max_http_connections` 是服务端 HTTP 物理连接和 WebTransport QUIC 会话共享的总上限；业务流也共用实例的 `max_connections` 限额。它不代表可同时接入这么多个活跃客户端：每个服务端实例仍只接受一个活跃客户端。
- `heartbeat_interval`、`peer_timeout` 和 `reconnect` 继续用于保活、故障检测和重连。QUIC 已加密，关闭 0-RTT；不需要额外 OpenSSL 服务。
- `h2_connections` 和 `tuning.h2_*` 仅用于 HTTP/2，不调节 WebTransport。QUIC 使用有界流窗口、连接窗口和数据报缓冲。

断线后客户端重新建立隧道，已有 TCP 连接需要业务应用重连，UDP 在途报文不重放。保存配置或证书不会自动生效；Linux/macOS 使用 SIGHUP 或 `systemctl reload`，Windows 使用 Ctrl+Break。失败保留旧实例；成功仅重启变化实例并断开其旧会话。

性能取决于 RTT、丢包、CPU、报文大小和并发负载。WebTransport 的价值包括独立流与原生数据报，不保证在无丢包的本机或局域网中吞吐量总高于 WSS/HTTP/2。实测与限制见 [WebTransport 性能报告](../docs/WEBTRANSPORT-PERFORMANCE.md)，复现方法见 [构建与性能测试](../docs/BUILDING.md)。
