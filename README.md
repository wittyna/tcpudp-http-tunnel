# tcpudp-http-tunnel：TCP / UDP over HTTP 隧道（Rust）

一个可执行文件 `tcpudp-http-tunnel`，一个进程可同时运行多个服务端和客户端实例。通信两端均使用本版程序和 YAML 配置。每个 `instances` 条目的 `mode` 只决定隧道连接由谁建立：`client` 主动连接，`server` 监听并接受连接。两端都支持 `forwards` 和 `targets`，都可以通过本端监听端口发起业务连接，访问另一端目标。每条 TCP 连接均支持全双工、二进制、背压和半关闭；运行中修改配置后通过命令手动热加载。

默认 Cargo 构建只生成这一个程序，发布包仅按操作系统/CPU 架构区分。Linux amd64 包同时可用于 Linux 服务端和 Linux 客户端；macOS ARM64 包也同时支持两个角色。每个包均包含 `config/server.yml`、`config/client.yml`、完整参数示例 `config/full.yml`、源码和两种角色的启动说明。

```text
应用 TCP/UDP → 客户端对应监听 → WS(S)/HTTP(S) 隧道 → 服务端对应目标
应用 TCP/UDP → 服务端对应监听 → 客户端建立的 WS(S)/HTTP(S) 隧道 → 客户端对应目标
```

客户端主动建立出站连接，服务端无需访问客户端的公网地址。默认优先 WebSocket（WS/WSS），代理不支持升级时回退到 HTTP/2、HTTP/1.1。支持 HTTPS ALPN、私有 CA、URL 路径及多层 Nginx 改写。WS 每条隧道使用一个双向连接，HTTP 回退使用配对 POST 流。配置模式不依赖 CONNECT。

每个实例只用 `tunnel_protocol` 选择隧道协议，默认 `auto`：

| `tunnel_protocol` | 客户端行为 | 服务端接受方式 |
| --- | --- | --- |
| `auto` | 优先 WebSocket，不支持时回退 HTTP/2、HTTP/1.1 | WebSocket、HTTP/2、HTTP/1.1 |
| `websocket` | 只使用 WS/WSS，不回退 HTTP | 只接受 WebSocket 隧道 |
| `http2` | 只使用 HTTP/2，不尝试 WS 或 HTTP/1.1 | 只接受 HTTP/2 隧道 |
| `http1` | 只使用 HTTP/1.1，不尝试 WS 或 HTTP/2 | 只接受 HTTP/1.1 隧道 |

例如 `tunnel_protocol: http2` 即可强制 HTTP/2，不需要第二个参数。`server` URL 的 `http://` / `https://` 决定是否使用 TLS：同样的 `websocket` 模式分别得到 WS / WSS。显式 `ws://` / `wss://` URL 要求 WebSocket，`auto` 在这些 URL 下也只使用 WS；不能与 `http2` / `http1` 同用。WS 使用 RFC 6455 HTTP/1.1 Upgrade 和固定的 `tcp-http-tunnel.v1` 子协议标识，不使用 HTTP/2 extended CONNECT。该标识属于线协议，不随程序名称变化。

业务规则中的 `forwards[].protocol`、`targets.<名称>.protocol` 仍只表示 TCP / UDP。HTTP 模式经 Nginx 时，客户端的选择约束客户端到入口这一跳；最后一层 Nginx 若使用 HTTP/1.1 上游，即使入口选择 HTTP/2，后端隧道实例仍应配置 `auto` 或 `http1`，不能设为 `http2`。WebSocket 模式则要求后端为 `auto` 或 `websocket`，并由每层代理传递 Upgrade。

自动探测最多使用 `min(2 秒, connect_timeout / 2)`，给 HTTP 回退、认证和路由预留剩余时间；默认 10 秒总超时仍最多探测 2 秒。`websocket` 强制模式可使用完整建连超时。短超时或高延迟网络下，自动模式可能较早选择 HTTP；需要等待较慢的 WS 握手时可增大总超时或使用强制 WS。

不支持 WS 后缓存 HTTP 选择 60 秒。首次发现时共享一次探测；缓存到期后仅一条新连接复查 WS，其余并发连接继续走 HTTP。复查成功后，新连接优先 WS，已有 HTTP 流继续传输。401/403、容量拒绝、证书错误及无效升级证明不会被当成“不支持 WS”。升级成功后，应用认证或转发失败也不会重放到另一种传输。

## 编译和启动

统一跨平台构建与打包入口：

```sh
python3 scripts/build_release.py --platform linux-amd64 macos-arm64
# 完成平台验证后，通过同一入口打包；保留已发布归档，不覆盖旧包。
python3 scripts/package.py --platform linux-amd64 macos-arm64 --profile nbfeyy
```

Linux 静态交叉构建依赖 cargo-zigbuild 与 Zig，macOS ARM64 构建在对应主机上执行。也可以只编译本机通用程序：

```sh
cargo build --release --locked --bin tcpudp-http-tunnel
./target/release/tcpudp-http-tunnel --generate-key
```

把生成的同一密钥填入 [`config/server.yml`](config/server.yml) 和 [`config/client.yml`](config/client.yml) 的 `auth_key`，再修改监听地址与目标地址。示例中的占位密钥不能直接启动。

```sh
# 服务端机器
./target/release/tcpudp-http-tunnel --config config/server.yml --check
./target/release/tcpudp-http-tunnel --config config/server.yml

# 客户端机器（与服务端使用同一个可执行文件）
./target/release/tcpudp-http-tunnel --config config/client.yml --check
./target/release/tcpudp-http-tunnel --config config/client.yml
```

`--check` 检查 YAML、参数、认证密钥文件及 TLS 证书/私钥/CA，并构造 TLS 配置；不绑定端口、不连接远端。实际启动仍可能因端口占用或远端不可达而失败。所有文件相对路径以 YAML 所在目录为基准。未知字段、重复目标名、不合理超时、无密钥或不完整 TLS 配置会报错；解析错误不回显含密钥的配置行。

示例端口映射如下：`forwards` 是本端监听规则列表，`targets` 是允许对端访问的目标名称映射。两者均可在服务端或客户端实例配置：

| 发起连接的位置 | 监听地址 | target 名称 | 目标所在机器及地址 |
| --- | --- | --- | --- |
| 客户端侧 | `127.0.0.1:10022` | server-ssh | 服务端 `127.0.0.1:22` |
| 客户端侧 | `127.0.0.1:18000` | server-web | 服务端 `127.0.0.1:8000` |
| 服务端侧 | `127.0.0.1:19000` | client-service | 客户端 `127.0.0.1:9000` |
| 服务端侧 | `127.0.0.1:19001` | client-ssh | 客户端 `127.0.0.1:22` |

每个 `forwards[].target` 引用**另一端** `targets` 的一个名称，两端的业务 `protocol` 必须匹配。目标地址仅由目标所在端的配置决定；多个监听端口可以引用同一个目标名称。业务监听默认示例绑定回环地址，需要其他机器访问时改成具体网卡 IP 或 `0.0.0.0`。进程先绑定配置的监听端口，认证控制会话就绪后才提供转发；未连接期间收到的新连接立即关闭。

## 同一进程运行多个角色和热加载

主配置使用 `.yml` 或 `.yaml`。`instances` 是名称到实例配置的映射；每个实例独立设置角色、认证、转发目标及可选参数。基础样例省略默认项，完整字段见 [`config/full.yml`](config/full.yml)。例如：

```yaml
instances:
  incoming:
    mode: server
    auth_key: "REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES"
    listen: "127.0.0.1:18080"
    path: /tunnel
    targets:
      server-ssh:
        address: "127.0.0.1:22"
  outgoing:
    mode: client
    auth_key: "REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES"
    server: "https://nbfeyy.scibooks.net:3001/helloworld"
    forwards:
      - listen: "127.0.0.1:10022"
        target: server-ssh
```

填写密钥后使用一条命令启动：`./tcpudp-http-tunnel --config config.yml`。每个实例独立配置 `auth_key`、`tunnel_protocol`、监听和路由；每一对通信端的密钥必须相同。不限于一端一个角色：完整示例 [`config/multi.yml`](config/multi.yml) 在一个进程启动 **2 个服务端 + 2 个客户端**，A 组自动选择隧道协议，B 组强制 HTTP/2，两组可使用独立密钥。同一文件最多 64 个实例，名称须为 1..64 个 ASCII 字母、数字、下划线或连字符，监听地址不能冲突；TCP 与 UDP 可以共用数字端口。不同服务端实例需要不同的 HTTP 监听地址，不能仅用 `path` 区分同一监听端口。

**保存配置文件不会自动生效**。程序不轮询或监视配置文件；修改后在 Unix 系统执行 `kill -HUP <PID>`，或在使用包内 systemd 单元时执行 `sudo systemctl reload tcpudp-http-tunnel`。每次命令触发一次重新读取 YAML、认证密钥文件、证书、私钥和 CA，校验通过后应用变更。无需重启整个服务。

新配置先校验全部实例并读取认证密钥、证书和 CA，再准备变更实例的 TLS 及监听端口，成功后才应用。如果配置不完整、证书有误或新端口被其他程序占用，本次更新拒绝，当前配置继续运行；查看日志确认最终应用结果。文件暂时不存在也不会停止现有实例。仅修改注释、字段顺序或路由条目顺序，不会重启实例。更新失败后保留旧服务，修正配置或解决证书/端口问题后，必须再次发送 SIGHUP / `systemctl reload`；即使 YAML 内容相同，命令也会重新尝试，不会自动重试。命令只发送触发信号，不等待本次应用完成，成功与否以日志为准。

监听地址完全相同时会复用已绑定 socket，准备成功后交接给变更实例。如果把通配监听改为与旧地址重叠的具体 IP，或切换会相互覆盖的 IPv4/IPv6 通配地址，旧监听仍在运行时可能无法预先绑定新地址，本次更新会被拒绝并保留旧实例。此时先从 YAML 删除受影响实例，执行热加载命令并等待日志确认应用，再以新地址添加并再次执行热加载命令；也可以停止整个服务后修改地址并重新启动。

只有新增、删除、实际配置变化的实例受影响；未变化实例不会被重启；如果它连接的对端实例发生变化，相关隧道仍会断开。**变化实例的现有 TCP 连接与 UDP 会话会结束**，客户端控制连接会自动重连，业务 TCP 应用需要重新建连，UDP 在途数据不会重放。改变密钥或路由时，需要协调另一端配置使其匹配。`--check` 和成功热加载都不代表远端已经可达或认证成功，应同时检查 `authenticated ... routes ready` 日志。

实例在运行中意外退出时，监督器只重启失败实例，连续失败采用 1–60 秒退避。其他实例继续运行；这与客户端控制连接自身的 `reconnect.min_interval` / `reconnect.max_interval` 重连机制独立。初次启动的配置或资源准备失败会直接报错退出，不进入这一重试流程。

只修改认证密钥文件、证书、私钥或 CA 文件时，同样需要发送 SIGHUP / `systemctl reload`。配置语义相同且这些文件的原始字节未变化时，不重启相应实例；例如密钥文件末尾从 LF 改成 CRLF，虽然解析出的密钥相同，文件字节变化仍会触发该实例更新。显式写入 `instances: {}` 并执行热加载命令，可停止所有实例并保持进程运行；之后编辑配置重新添加实例，再次执行热加载命令即可。空文件或缺少 `instances` 不等于停用全部实例。

仅接受 `.yml` / `.yaml` 配置，也支持无 `instances` 包装的单实例 YAML。使用多实例 YAML 模板，同一个 systemd 服务即可同时承担多个角色。

## UDP 业务转发

UDP 配置方式：在对应实例的 `forwards` 与 `targets` 条目内设置 `protocol: udp`。省略时默认为 TCP，两类规则可同时使用；实例层的 `tunnel_protocol` 选择 WS/HTTP 隧道协议。隧道继续优先 WS/WSS，然后 HTTP/2、HTTP/1.1。

每个 UDP 来源独立复用会话和目标 socket，保留空报文与报文边界，支持回复和反向转发；队列有界、满时丢弃新报文，默认 60 秒无业务报文后释放。详细配置、源端口行为与限制见 [`deploy/UDP.md`](deploy/UDP.md)。现有 nbfeyy 的三个 TCP 映射不变，按需要追加 UDP 规则。

## 认证和 HTTPS

每个实例必须在 `auth_key` 和 `auth_key_file` 中选择一个，不能同时设置或同时省略。双方使用相同的随机密钥，长度为 32–1024 字节；`--generate-key` 生成 32 个随机字节的十六进制表示。每条控制/数据隧道都有随机 nonce、角色隔离的 HMAC-SHA256 双向验证，防止旧认证响应重放。HTTP 层还有由密钥派生的访问令牌；不在网络上传输原始配置密钥，不将密钥写入日志。

密钥文件按 UTF-8 文本读取。以解压目录中的 `config/server.yml` 为例，在解压目录执行：

```sh
mkdir -p config/secrets
umask 077
./tcpudp-http-tunnel --generate-key > config/secrets/tunnel.key
```

YAML 中以 `auth_key_file: secrets/tunnel.key` 替代 `auth_key`，路径相对 YAML 所在目录；另一端配置同一份密钥。程序只去除文件末尾一个 LF 或 CRLF，不清理其他空白，拒绝额外换行；原始文件最多 1026 字节。修改密钥文件后仍需执行手动 reload，并协调两端使密钥匹配。发布包只包含明确列出的配置模板，不收录本地密钥文件。

认证不等于加密。跨不可信网络使用 **HTTPS**：HTTP 明文不能保护业务数据或阻止链路篡改；HTTPS 会校验证书链及域名，不提供跳过验证开关。TLS 可以在 Nginx 终止，也可以直接配置服务端的 `tls.cert` / `tls.key`。私有 CA 在客户端配置 `tls.ca_cert`。HTTPS 不会自动降级为 HTTP。

每个服务端实例接受一个活跃的认证客户端，多端口共享该会话；第二个客户端会被拒绝，不会抢占已有会话。需要多个独立客户端时，在同一进程配置多个服务端实例，分别分配密钥与 HTTP 监听端口；Nginx 可按不同路径转发到相应端口。实例之间的认证会话、路由和连接限额相互隔离，实例名称不需要与另一端一致。

## 路径、多层 Nginx 和超时

`server: "https://example.com/edge/tcp?route=example"` 可直接使用。路径和查询参数被完整保留，服务端 `path` 必须匹配最后一层改写后的路径。尾部 `/` 参与匹配；查询参数不改变目标路由。使用根路径时，客户端 URL 和服务端 `path: /` 对齐。

服务端保留 `GET /healthz` 健康检查，成功返回 HTTP 200 和 `ok`，不要求隧道认证。该结果只表示 HTTP 服务能够响应，不代表对端已认证或业务目标可用；`path` 不能设置为 `/healthz`。

两层示例见 [`deploy/nginx-chain.conf`](deploy/nginx-chain.conf)：

```text
客户端 → :8082/edge/tcp → Nginx :8081/relay → 服务端 :8080/tunnel
```

每层都必须保留 `Authorization` 和 `X-Tunnel-*` 请求头，为 WS 显式传递 Upgrade，并关闭 HTTP 回退的请求/响应缓冲。HTTP 回退使用配对 POST 的请求体和响应体传输两个方向。先在 Nginx 的 `http {}` 中定义：

```nginx
map $http_upgrade $tcpudp_tunnel_upgrade { default upgrade; '' ''; }
```

再在每层的转发配置中使用：

```nginx
proxy_http_version 1.1;
proxy_set_header Upgrade $http_upgrade;
proxy_set_header Connection $tcpudp_tunnel_upgrade;
proxy_request_buffering off;
proxy_buffering off;
proxy_cache off;
proxy_next_upstream off;
client_max_body_size 0;
client_body_buffer_size 8m;
proxy_connect_timeout 10s;
proxy_read_timeout 60s;
proxy_send_timeout 60s;
client_body_timeout 60s;
send_timeout 60s;
```

新版应用帧提供默认 **15 秒双向心跳**，通过 WS 二进制消息或 HTTP body 传输；收到后剥离，不会向业务 TCP 注入字节。半关闭只发送内部 FIN，另一方向仍能接收数据，心跳持续到双方结束。HTTP/2 PING 只负责传输层保活，不能替代这些 body 心跳。

| 情况 | 处理方式 |
| --- | --- |
| 业务长期空闲 | 两端发送心跳；每一层代理的空闲超时建议至少为心跳周期的 3 倍，如 15 秒心跳 / 60 秒代理超时 |
| `upstream timed out ... reading upstream` | 核对每一层 `proxy_read_timeout`、响应缓冲以及服务端是否仍可发送心跳 |
| 等待客户端上传体超时 | 核对 `client_body_timeout` 与 `proxy_request_buffering off`；上传体必须持续流式转发 |
| 连接建立/鉴权/目标连接超时 | `connect_timeout` 限制各阶段，完整客户端隧道建立也有总期限；检查路径改写、DNS、端口和密钥，单纯增大读取超时无法修复这些错误 |
| 网络丢失、代理重启或进程重启 | 控制连接重试，指数退避并加少量随机抖动，默认 250 ms 到 10 秒；恢复后两端新 TCP 连接可继续工作 |
| 对端不再发送心跳/数据 | 默认 90 秒内检测；控制会话失效时结束所属 TCP 会话 |
| TCP 接收方长期不读或链路一直写不出去 | 有界缓冲形成背压，持续达到 `peer_timeout` 后关闭该连接；需要容忍更长暂停时增大该值 |
| 代理/云负载均衡有连接最大寿命、重载强制结束期限 | 心跳无法绕过硬性期限；依靠重连恢复后续连接 |

**现有 TCP 连接不能跨断线无损恢复**，业务应用需要重新连接；程序不会重放已经发送的字节。关闭 TCP 连接的一端可能先看到 EOF 或连接错误。Ctrl-C / SIGTERM 会退出并回收任务。需要查看单条隧道的建立/关闭原因时，可用 `RUST_LOG=debug` 启动。

已通过真实两层 Nginx 的 2 秒超时、1 秒心跳、7 秒业务空闲测试，并验证代理重启后的双向恢复。0.3.3 覆盖 WS/WSS 与入口 HTTP/2 开关的组合，WS 升级均走 HTTP/1.1；HTTP 回退另有协议矩阵和真实 Nginx 路径测试。该测试针对本地 Nginx；未在真实 Kubernetes 集群执行 Ingress YAML。

社区 ingress-nginx 示例见 [`deploy/ingress-nginx.yaml`](deploy/ingress-nginx.yaml)。新版所有 WS Upgrade GET 和 HTTP POST 请求携带相同的 `X-Tunnel-Client` 路由标识，控制通道和所有数据通道必须落在同一实例；HTTP 配对 POST 还携带相同的随机 `X-Tunnel-Session`。多副本入口应按 **`$http_x_tunnel_client`** 做一致性哈希。该标识不是认证凭据。副本变更仍可能移动哈希、结束旧会话；反向业务端口也必须导向该客户端所在的实例，不能任意轮询所有 Pod。只需要一对客户端/服务端时，单副本部署最直接。

## 配置参数和性能取舍

时长必须写成带单位的字符串，如 `250ms`、`10s`、`5m`、`1h`；仅接受正整数加 `ms/s/m/h`，不接受裸数字、小数、组合时长或空白。连接、心跳、对端超时及 UDP 空闲时间必须精确到整秒；只有 `reconnect` 的两个间隔支持毫秒精度，具体取值还需通过各参数的范围校验。

`listen`、`path`、`max_http_connections` 仅用于服务端；`server`、`reconnect`、`h2_connections` 仅用于客户端。服务端 TLS 使用 `tls: {cert: ..., key: ...}`，客户端私有 CA 使用 `tls: {ca_cert: ...}`；不用 TLS 时省略整个 `tls`，不能设置空映射或混入另一角色的字段。`forwards`、`targets`、认证、隧道协议、通用超时及资源限制均可在两端配置。

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `tunnel_protocol` | auto | auto / websocket / http2 / http1；auto 优先 WS，再按 HTTP/2、HTTP/1.1 协商；HTTPS 用 ALPN |
| `connect_timeout` | 10s | TCP、TLS、鉴权和建立阶段的超时 |
| `heartbeat_interval` | 15s | 双向内部心跳周期，双方应使用匹配值 |
| `peer_timeout` | 90s | 接收心跳/数据或写入停滞的期限；至少为双方心跳周期的 3 倍 |
| `reconnect.min_interval` / `reconnect.max_interval` | 250ms / 10s | 客户端控制连接重连退避范围 |
| `max_connections` | 1024 | 本端正反向 TCP 连接与 UDP 会话总预算；控制连接另占一个隧道 |
| `max_http_connections` | 4096 | 服务端 HTTP 物理连接上限，最大 400000；`auto` / `http1` 最低 4，`websocket` / `http2` 最低 2；HTTP H1 每条隧道使用两条连接，WS 使用一条 |
| `udp_idle_timeout` | 60s | UDP 业务空闲回收，心跳不延长；1..86400 秒 |
| `udp_queue_capacity` | 32 | 每来源待发送 UDP 报文数；1..1024，满时丢弃新报文 |
| `h2_connections` | 1 | 客户端上传、下载各一个 H2 池，每池的连接数 |
| `tuning.buffer_size` | 65536 | 本地复制缓冲，数据帧 payload 最大 64 KiB |
| `tuning.h2_stream_window` | 16777216 | 单 HTTP/2 stream 接收窗口 |
| `tuning.h2_connection_window` | 33554432 | 单 HTTP/2 connection 接收窗口 |
| `tuning.h2_max_frame_size` | 65536 | HTTP/2 帧大小 |
| `tuning.h2_adaptive_window` | false | 自适应接收窗口 |

WS 二进制消息和帧接收上限为 128 KiB，发送分块不超过 64 KiB + 5 字节（底层字节流分块），写入缓冲有界；文本帧被拒绝。WS 控制 Ping/Pong 不进入业务 TCP。只有双方内部 FIN 均完成后才关闭 WS，因而保留 TCP 半关闭语义。

每个业务连接使用独立数据隧道，避免单个应用慢读直接堵塞所有业务。缓冲和任务数有上限；HTTP/2 底层仍共享 TCP、流控和带宽，饱和时不能保证互不影响。数据帧有 5 字节头；控制消息、认证、心跳及 HTTP/TLS 另有开销。建立连接时路由请求与客户端认证响应合并发送，减少一个往返；服务端验证身份后才读取路由，客户端确认服务端身份和路由就绪后才发送业务字节。持续流量不重复鉴权。

Nginx `client_body_buffer_size 8m` 用于改善高延迟 HTTP/2 上传窗口，但会增加活跃上传的内存预算。大 H2 窗口提高高带宽长链路吞吐，同时增加满载小包延迟；窗口应结合带宽 × RTT 和并发数配置。服务端每条 H2 连接允许 256 个 stream，其中控制通道也占配额；大量同时活跃的 TCP 连接可增加 `h2_connections`，并检查入口代理自己的并发 stream 限制。

旧 CONNECT/无帧 POST 版本的测量见 [`benchmarks/REPORT.md`](benchmarks/REPORT.md) 和 [`benchmarks/PATH_REPORT.md`](benchmarks/PATH_REPORT.md)，不能直接当作新版结果。0.2.0 的 HTTP 传输结果与复现命令见 [`benchmarks/UNIFIED_REPORT.md`](benchmarks/UNIFIED_REPORT.md)。

## 验证和历史测量

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
NGINX_BIN=/absolute/path/to/nginx cargo test --locked --test nginx -- --ignored --nocapture
NGINX_BIN=/absolute/path/to/nginx cargo test --locked --test runtime nginx_idle -- --ignored --nocapture
NGINX_BIN=/absolute/path/to/nginx cargo test --locked --test udp udp_nginx -- --ignored --nocapture
```

0.3.3 的超时与缓存复查优化见 [`benchmarks/REFRESH_OPTIMIZATION.md`](benchmarks/REFRESH_OPTIMIZATION.md)。新增测试覆盖短总超时下的 HTTP/HTTPS、H1/H2 回退与认证，以及复查取消和 WS 恢复。

0.6.1 将项目、可执行文件、发布包与部署服务统一命名为 `tcpudp-http-tunnel`，配置结构与转发功能不变；本版变更和验证见 [`benchmarks/RELEASE_0.6.1.md`](benchmarks/RELEASE_0.6.1.md)。

0.6.0 简化转发配置为 `forwards` 与具名 `targets`，时长统一带单位，按角色限制配置字段，并支持 `auth_key_file`；历史记录见 [`benchmarks/RELEASE_0.6.0.md`](benchmarks/RELEASE_0.6.0.md)。

0.5.2 改为仅通过 SIGHUP / `systemctl reload` 手动热加载，删除文件轮询和 `reload_interval_ms`。同时让 TLS 指纹与实际 TLS 配置使用同一份有界文件快照，修复证书轮换时二者可能不一致的竞态；不据此声称吞吐提升。变更和验证记录见 [`benchmarks/RELEASE_0.5.2.md`](benchmarks/RELEASE_0.5.2.md)。

0.5.1 将隧道选择合并为单一 `tunnel_protocol`，历史验证记录见 [`benchmarks/RELEASE_0.5.1.md`](benchmarks/RELEASE_0.5.1.md)。

0.5.0 增加 YAML、多实例与热加载，历史验证记录见 [`benchmarks/RELEASE_0.5.0.md`](benchmarks/RELEASE_0.5.0.md)。配置统一使用 YAML，不提供 TOML 兼容入口。

0.4.1 优化 UDP 按需缓冲；合并读取候选因小包长尾退化已撤回。历史实测见 [`benchmarks/RELEASE_0.4.1.md`](benchmarks/RELEASE_0.4.1.md)。

0.4.0 的 UDP 功能、验证与性能测量见 [`benchmarks/RELEASE_0.4.0.md`](benchmarks/RELEASE_0.4.0.md)。这些历史测量仅代表对应版本。

0.3.4 的通用包构建与 36 次满载优化试验见 [`benchmarks/RELEASE_0.3.4.md`](benchmarks/RELEASE_0.3.4.md)。试验未形成稳定综合收益，已全部撤回；当时正式版本继续使用 0.3.3 的转发实现。

0.3.2 的并发探测优化见 [`benchmarks/PROBE_OPTIMIZATION.md`](benchmarks/PROBE_OPTIMIZATION.md)：自动模式首次发现和 HTTP 缓存到期时只进行一次 WS 探测，确认支持后恢复并行握手。认证错误仍直接失败。

0.3.1 的优化对照见 [`benchmarks/WS_OPTIMIZATION.md`](benchmarks/WS_OPTIMIZATION.md)，服务端 WS 已去掉额外内存管道及转发任务，并合并完整帧和认证写入。0.3.0 的 WS 验证与测量见 [`benchmarks/WS_REPORT.md`](benchmarks/WS_REPORT.md)。0.3.0 的测量结果仅对应该版本。

`src/websocket.rs` 提供有界二进制流适配，`src/service.rs` 负责多实例监督与热加载，`src/runtime.rs` 实现实例启动与命名路由，`src/wire.rs` 实现认证/帧/心跳，`src/config.rs` 实现配置校验，`src/udp.rs` 管理 UDP 来源会话、收发与回收。部署新版只需要分发同一个 `tcpudp-http-tunnel` 二进制和各自的 YAML 文件。
