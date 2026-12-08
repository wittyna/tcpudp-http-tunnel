# 0.6.0：统一 YAML 配置与认证资源校验

日期：2026-12-08（Asia/Shanghai）。本版统一当前 YAML 配置结构、字段命名和单位，增加独立认证密钥文件，并完善启动、手动热加载和发布包验证。一个程序、一个服务仍可同时运行多个服务端和客户端实例。

## 当前配置

`instances` 按名称组织实例，`mode` 决定由客户端主动建立隧道、由服务端接受隧道。两端均支持 `forwards: [{listen, target, protocol}]` 和 `targets: {名称: {address, protocol}}`；每条转发引用另一端的目标名称，业务协议为 TCP 或 UDP，默认 TCP。

`tunnel_protocol` 统一选择隧道协议：`auto`、`websocket`、`http2` 或 `http1`。默认优先 WS/WSS，代理不支持升级时回退 HTTP/2、HTTP/1.1；TLS 由连接 URL 和服务端 TLS 配置决定。Nginx 入口与上游是不同连接，客户端强制 HTTP/2 时，使用 HTTP/1.1 上游的后端实例仍需接受 HTTP/1.1。

超时和间隔使用明确的单位，例如 `connect_timeout: 10s`、`heartbeat_interval: 15s`、`peer_timeout: 90s`、`udp_idle_timeout: 60s`。只接受正整数加 `ms/s/m/h`；连接、心跳、对端超时与 UDP 空闲时间必须为整秒，客户端 `reconnect.min_interval` 和 `reconnect.max_interval` 支持毫秒。

服务端专用字段为 `listen`、`path`、`max_http_connections`，客户端专用字段为 `server`、`reconnect`、`h2_connections`。服务端 TLS 使用 `tls.cert` 与 `tls.key`，客户端私有 CA 使用 `tls.ca_cert`；不需要时省略整个 TLS 组。配置校验拒绝未知字段、跨角色字段、重复目标、错误单位或不完整配置。

基础模板省略默认参数，`config/full.yml` 显示完整参数及双方 TCP/UDP 示例。当前 nbfeyy 模板保留入口 `https://nbfeyy.scibooks.net:3001/helloworld` 和服务器 22、3000、3306 三个 TCP 目标。

## 认证文件与手动热加载

每个实例必须在 `auth_key` 和 `auth_key_file` 中选择一个。文件路径相对 YAML 所在目录；内容须为有效 UTF-8，解析后的密钥为 32–1024 字节，原始文件最多 1026 字节。只去除一个尾部 LF 或 CRLF，不清理其他空白，额外换行会被拒绝。

`--check` 读取认证密钥文件、证书、私钥和 CA，并构造 TLS 配置，不绑定端口、不连接远端。启动与重载使用资源字节快照，使实际使用的密钥和 TLS 内容与指纹一致；提交前发现资源变化时拒绝更新。

保存配置或资源文件不会自动应用。每次 SIGHUP / `systemctl reload tcp-http-tunnel` 重新读取文件，校验全部实例并准备所需监听，成功后更新变化实例；失败保留当前服务，修复后需要再次发送命令。配置语义和资源原始字节相同则不重启；密钥文件 LF 改为 CRLF 也属于字节变化。变化实例现有 TCP 连接和 UDP 会话会结束，客户端会重新建立控制连接。

## 模板与发布包

通用包继续同时包含服务端和客户端功能，仅按操作系统和 CPU 架构区分。配置和部署目录使用明确文件白名单，模板中的内联密钥必须为占位值；包输入拒绝符号链接和仓库外文件。配置白名单包含新增的 `config/full.yml`，不收录用户自行添加的密钥、证书或额外 YAML。

包验证检查归档内容和模板映射，再使用包内同一个程序运行双角色烟测：真实正反向 TCP/UDP、TCP 二进制与半关闭、空 UDP 报文、相对密钥文件路径、保存后保持旧配置、SIGHUP 应用更新、密钥文件轮换，以及错误 YAML 被拒绝后原转发仍可用。

## 验证范围与结果

本版验证覆盖配置与资源校验、手动热加载、TCP/UDP 正反向转发、HTTP/HTTPS、WS/WSS、认证、半关闭、重连，以及真实本机 Nginx 的自动模式与强制模式。Nginx 场景使用临时端口、测试证书和 echo 目标，不访问生产域名或服务器。Linux amd64 在 Docker amd64 模拟环境运行，不代表原生 amd64 性能，也不替代真实 systemd 或 Kubernetes 部署验证。

实际验证结果：

| 验证 | 结果 |
| --- | --- |
| macOS arm64 完整回归（debug，包含 ignored 项） | 122 通过，0 失败，0 忽略；含 3 项真实 Nginx 测试 |
| macOS arm64 release 服务 / UDP 回归 | 12 / 8 通过；UDP 包含真实双层 Nginx |
| Linux amd64 release 隔离回归 | 119 通过，0 失败；1 项 Nginx 忽略、1 项 Nginx 筛除，在本机单独验证 |
| release 版 nbfeyy Nginx 入口 | 6 场景通过：WSS、HTTP/2 回退、HTTP/1.1 回退、3 种强制协议；每场景验证三条转发及 TCP 半关闭 |
| release 配置检查 | 8 份 YAML 模板全部通过 `--check`（临时替换占位密钥） |
| 静态检查 | `cargo fmt --all -- --check`、`cargo clippy --locked --all-targets -- -D warnings` 和 Python 脚本语法检查通过 |

Linux 回归使用非特权用户、只读容器、临时目录和隔离网络；验证了静态 ELF64 x86-64、版本、密钥生成、占位密钥拒绝，以及连续 3 次启动和正常停止。Linux 无原生硬件吞吐测量，也未执行 systemd 启动或 Kubernetes 部署。

最终二进制 SHA-256：

```text
linux-amd64  2ff31500d7965ec778097c891c4526524b1d64fb28db029ad9c73b57577f94a5
macos-arm64  ab8cf669ca2574ea7b3d380aa3c121dc5d2dd7fa308084b35ca3130f7a719796
```

包内附 `NATIVE-VERIFICATION.txt`、`SERVICE-VERIFICATION.txt`、`UDP-VERIFICATION.txt` 和 `PROFILE-VERIFICATION.txt`；Linux 包另附 `LINUX-VERIFICATION.txt`。压缩包校验值由相邻 `.sha256` 文件提供，最终解包执行记录单独保存在 `target/package-0.6.0-verification.txt`，避免归档自引用。

本次改动以配置清晰度与加载正确性为目标，不据此宣称吞吐或延迟提升；旧性能报告保留各自版本和测量条件。
