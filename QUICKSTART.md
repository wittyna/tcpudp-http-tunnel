# 单包启动（0.6.1）

本包按操作系统和 CPU 架构发布，包含一个 `tcpudp-http-tunnel` 可执行文件和 Rust 源码。同一程序的一个进程可以同时运行多个客户端和服务端实例。

1. 执行 `./tcpudp-http-tunnel --generate-key`，把生成的同一个密钥填入互相通信的两端 YAML 配置。也可用 `auth_key_file` 指向相对 YAML 的密钥文件，此时删除 `auth_key`；两项必须恰好设置一个。示例占位密钥会被拒绝。
2. 修改 `config/server.yml`、`config/client.yml` 中的 URL、监听端口和目标地址。
3. 服务端运行 `./tcpudp-http-tunnel --config config/server.yml`。
4. 客户端运行同一个程序：`./tcpudp-http-tunnel --config config/client.yml`。

可先加 `--check` 检查配置、密钥文件和 TLS 材料，不会绑定端口或连接远端。要在同一进程同时运行多个角色，将各实例加入同一文件的 `instances` 映射，再启动一次程序；最多 64 个实例，每个实例独立配置密钥、`tunnel_protocol` 和端口。`config/multi.yml` 演示一个进程运行 2 个服务端与 2 个客户端。`forwards[].target` 对应另一端 `targets` 的名称，TCP/UDP 都支持双向转发；完整参数见 `config/full.yml`。

运行期间保存 YAML 不会自动生效。Unix 下执行 `kill -HUP <PID>`，或使用包内 systemd 服务时执行 `sudo systemctl reload tcpudp-http-tunnel`，命令触发配置、认证密钥文件与证书的重新加载。无效配置、证书错误或新端口占用会拒绝本次更新并继续使用原配置；修复后需再次执行命令，同内容也可重试。只有变化实例重启，其 TCP/UDP 会话会断开；未变化实例继续工作。只替换证书文件也需要命令触发。查看日志确认结果。配置统一使用 YAML。

默认 `tunnel_protocol: auto` 优先 WS/WSS，然后回退 HTTP/2、HTTP/1.1。Nginx 每层传递 Upgrade/Connection 头并关闭请求/响应缓冲；默认心跳 15 秒，示例代理超时 60 秒。跨不可信网络使用 HTTPS。

日志出现 `authenticated ... routes ready` 后即可连接业务端口。更多说明见 [README.md](README.md)，UDP 规则见 [UDP 配置说明](deploy/UDP.md)，本版验证见 [发布记录](benchmarks/RELEASE_0.6.1.md)。
