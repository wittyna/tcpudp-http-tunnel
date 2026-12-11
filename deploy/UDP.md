# UDP 业务转发

UDP 与 TCP 都是应用侧的业务协议。一个通用程序可同时运行多条 TCP 和 UDP 规则，服务端和客户端均可监听 UDP，并将回复发回原始来源。

| 隧道模式 | UDP 报文如何传输 | 网络要求 |
| --- | --- | --- |
| WS/WSS、HTTP/2、HTTP/1.1 | 可靠流内按完整报文转发 | 现有 HTTP/HTTPS 代理即可，无需 UDP/stream 代理 |
| WebTransport | 小报文使用 QUIC Datagram，超出连接数据报限制的大报文使用可靠流 | TLS 与 UDP 通路，见 [WebTransport 部署](WEBTRANSPORT.md) |

## 在现有配置中增加一条规则

例如把客户端本地 `127.0.0.1:15353/UDP` 转发到服务端的 `127.0.0.1:53/UDP`。此示例要求服务端该地址已有 UDP DNS 服务；目标端口请按实际服务修改。

在客户端 `config/client.yml` 对应实例的 `forwards` 列表中追加一项；保留原有 TCP 条目：

```yaml
instances:
  client:
    # mode、auth_key、server 等仍保留原配置
    forwards:
      # 原有 TCP 条目继续保留
      - protocol: udp
        listen: "127.0.0.1:15353"
        target: server-dns
```

在服务端 `config/server.yml` 对应实例的 `targets` 映射中增加一个名称：

```yaml
instances:
  server:
    # mode、auth_key、listen、path 等仍保留原配置
    targets:
      # 原有 TCP 条目继续保留
      server-dns:
        address: "127.0.0.1:53"
        protocol: udp
```

以上片段用于说明嵌套位置，不是完整配置；不要重复创建已有的 `instances`、实例名、`forwards` 或 `targets` 键。继续使用相同 `auth_key` 和 `server: "https://nbfeyy.scibooks.net:3001/helloworld"`，检查配置后保存到正在运行的程序所用 YAML 文件。保存不会自动生效；执行 `kill -HUP <PID>` 或 `sudo systemctl reload tcpudp-http-tunnel` 后重读并应用。改变实例的旧 TCP/UDP 会话会断开，未变化实例继续运行，重新认证后可使用新增 UDP 规则。加载失败保留旧配置，修复后需再次执行命令。

```sh
./tcpudp-http-tunnel --config config/server.yml --check
# 在客户端机器：
./tcpudp-http-tunnel --config config/client.yml --check
# 本地已有 dig 时，用 UDP 查询：
dig @127.0.0.1 -p 15353 example.com
```

已有 `22 / 3000 / 3306` 的 TCP 规则可以保留。未指定规则内的 `protocol` 时默认为 `tcp`。实例层的 `tunnel_protocol` 选择隧道协议（auto / websocket / webtransport / http2 / http1），规则内的 `protocol: udp` 选择被转发的业务协议。两端路由名称和业务协议都必须匹配。TCP 和 UDP 可使用同一个监听地址/端口号；同一协议内不能重复绑定。目标名称在每个实例内必须唯一。

反向转发只需把 `forwards` 放到服务端实例，把对应的 `targets` 放到客户端实例；仍由客户端建立出站隧道。独立完整示例见 `config/udp-server.yml` 和 `config/udp-client.yml`。

## 会话、资源和超时

每个监听端口按来源 IP + 来源端口区分 UDP 会话。每个来源使用独立的数据隧道及远端 UDP socket，在会话存续期间复用认证和目标 socket；多个来源不会收到彼此的回复。目标 socket 仅接收配置目标的回复。允许空报文和多次回复；报文边界不合并，不向业务端注入心跳。

在对应实例中设置，与 `mode`、`auth_key` 处于同一缩进层级：

```yaml
    udp_idle_timeout: 60s      # 1s..24h，整秒；只有业务收发刷新，心跳不延长会话
    udp_queue_capacity: 32     # 1..1024，每来源待发送报文上限，满时丢弃新到报文
    max_connections: 1024      # 此实例本端 TCP 连接与 UDP 会话共用的总上限
```

来源队列满、连接数满、控制通道未就绪或报文过大时会丢弃报文；监听程序每 30 秒汇总已丢弃数量到日志。每个队列只缓存完整报文，预留队列槽位成功后才复制数据。内存仍随会话数、队列容量、报文大小增加，操作系统 socket 缓冲另计。HTTP 模式的物理连接与 stream 限额同样适用于 UDP 数据隧道。WebTransport 复用 QUIC 会话，按来源的接收队列有界；队列满或对应来源已释放时丢弃数据报，不阻塞其他来源。

UDP 会话默认 60 秒无业务收发后回收；下一条报文会重新建立隧道。两端可以设置不同空闲时间，实际由先回收的一端结束。若目标长时间不回包但仍需保持源端口，增大两端空闲时间或让业务定期发送数据。Nginx 保活沿用原双向心跳；它不会让闲置 UDP 会话永不释放。

UDP 没有 TCP 半关闭；断线或空闲回收时丢弃在途与已排队报文，恢复后建立新会话，不重放旧报文。远端目标看到的是隧道进程的 IP 和分配的 UDP 源端口，不能看到应用原始来源地址；新会话的源端口可能变化。UDP `connect()` 成功只代表 socket 配置成功，不能证明目标服务已运行。

## 报文长度与传输限制

隧道支持单播 UDP payload `0..65507` 字节。接收使用 65536 字节缓冲，超过支持上限的报文会整包丢弃，不截断转发；伪造的超长隧道帧在分配报文内存前被拒绝。实际允许长度还受源端、目标端操作系统及网络 MTU 限制。macOS 默认 UDP 单报文限制可能小于协议上限；Linux 验证另测完整 65507 字节。大 UDP 报文在实际网络中可能分片。

WS/WSS、HTTP/2 和 HTTP/1.1 基于 TCP，底层丢包重传时后续 UDP 报文也可能等待。WebTransport 的原生数据报不重传，允许丢失和乱序；实际数据报阈值由连接能力决定，不能把业务报文上限当作 QUIC 单包上限。较大报文通过独立可靠流传输，因此也可能与后发的小报文发生乱序。

队列丢包、socket 缓冲丢包和原生数据报网络丢包无法由隧道恢复，应用需自行决定是否重试。当前支持固定目标的单播请求/回复，不提供广播、多播或透明保留原始 IP。

两端使用当前版本与 YAML 配置。发布包只按平台架构区分，同一包内的 `tcpudp-http-tunnel` 可在一个进程同时运行多个客户端、服务端实例。


## 缓冲与性能

监听来源的上传缓冲和隧道下载报文缓冲均从 8 KiB 起步，随实际报文和就绪批次需要增长。目标 UDP socket 仍保留完整接收空间，以检测超长报文。每个报文仍逐帧校验，完整后才交付；来源队列容量与最多 16 包的就绪批次上限不变。

缓冲在单个会话存续期间不反复缩容，容器分配可能留有余量。操作系统、TLS、QUIC、WebSocket 库和队列仍有各自开销，不能把缓冲预留量直接当作进程 RSS。原生数据报避免等待重传，但过载时可能增加丢包；比较性能应同时看实际交付率、丢包率和延迟，测试命令见 [构建说明](../docs/BUILDING.md)。
