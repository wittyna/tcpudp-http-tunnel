# nbfeyy 客户端启动（Linux / macOS）

可将 `auth_key` 替换为 `auth_key_file: secrets/tunnel.key`；两项必须恰好设置一个。路径相对 YAML 文件目录，密钥文件只允许末尾一个换行。`--check` 会读取密钥和 TLS 材料，但不绑定端口或连接远端。密钥文件更新也需要手动 reload。基础模板省略默认参数，完整参数见 `config/full.yml`。

使用适合本机操作系统/架构的运行包。压缩包只有可执行文件，在新的解压目录中获取客户端模板：

```sh
mkdir -p config
curl -fL https://raw.githubusercontent.com/wittyna/tcpudp-http-tunnel/v0.7.0/deploy/nbfeyy/client.yml -o config/client.yml
```

将 `config/client.yml` 中的认证密钥设置成与服务器一致，然后执行下面的启动命令。已有部署继续使用自己的配置。Windows 的命令语法见 [PowerShell 指南](../WINDOWS-AMD64.md)，模板使用本页的 nbfeyy 客户端模板。

每个平台的通用包同时支持服务端和客户端；Linux amd64 包可直接用于 Linux 客户端，无需另外编译或下载客户端专用程序。

```sh
./tcpudp-http-tunnel --config config/client.yml --check
./tcpudp-http-tunnel --config config/client.yml
```

入口已设为 `https://nbfeyy.scibooks.net:3001/helloworld`，`tunnel_protocol: auto` 默认优先 WSS，代理不支持升级时会先探测 WebTransport，UDP 不可达或探测超时后再回退 HTTP/2、HTTP/1.1；普通 Nginx HTTP 部署不提供 WebTransport UDP 通路，具体要求见 [部署说明](../WEBTRANSPORT.md)。`tunnel_protocol: websocket` 强制使用 WSS，`tunnel_protocol: http2` 或 `tunnel_protocol: http1` 分别强制 HTTP/2 或 HTTP/1.1，均不尝试 WS，也不切换到另一种 HTTP 版本。不要在路径末尾额外添加 `/`。

| 本地端口 | 服务器目标 |
| --- | --- |
| `127.0.0.1:10022` | `127.0.0.1:22` |
| `127.0.0.1:13000` | `127.0.0.1:3000` |
| `127.0.0.1:13306` | `127.0.0.1:3306` |

通信两端均使用本版程序和 YAML 配置；每一层 Nginx 需配置 WS 升级转发。Linux 服务端部署见 `deploy/nbfeyy/DEPLOY.md`。替换二进制时先停止原进程，避免监听端口被占用。日志 `using WebSocket` 表示已选中 WS，随后应出现认证成功日志。

服务端 3000 如果提供 HTTP，可用浏览器访问 `http://127.0.0.1:13000`；SSH 连接 `ssh -p 10022 用户名@127.0.0.1`；数据库客户端使用主机 `127.0.0.1`、端口 `13306`，并填写数据库自己的账号密码。

保存 YAML 不会自动生效；每次修改后执行 `kill -HUP <PID>`，使用 systemd 服务时也可执行 `sudo systemctl reload tcpudp-http-tunnel`。命令触发重新读取配置、认证密钥文件与证书。只有变化实例重启，其旧 TCP 连接与 UDP 会话会结束，未变化实例继续运行。配置错误、TLS 错误或新端口占用时保留旧配置，查看日志确认结果。仅更换 CA 文件也需发送 SIGHUP。修正配置或解决端口/证书问题后必须再次执行命令，相同内容也会重新尝试，不会自动重试。

同一进程可同时连接多台服务端，还可承担服务端角色：把各实例放到同一个 YAML 的 `instances` 映射下，只执行一次启动命令。监听端口须避免冲突；每对实例的密钥与路由分别匹配。参考 `config/multi.yml`。不同实例名称只用于本地管理，无需与对端一致。

UDP 规则见 `deploy/UDP.md`。现有三个 TCP 映射保持不变；按需要在两端相应实例中追加匹配 UDP 规则，隧道入口和 Nginx 配置不变。两端均使用当前版本和 YAML 配置。配置只接受 YAML。
