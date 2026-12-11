# `/helloworld` 入口快速部署

每个平台的运行包解压后只有一个可执行文件，可作为客户端、服务端或混合运行。配置与 Nginx / systemd 模板保留在仓库，按需获取：

- **Linux 服务端**：按 [部署步骤](DEPLOY.md) 下载服务器配置、安装 systemd、配置 Nginx。
- **Linux / macOS 客户端**：按 [客户端步骤](CLIENT.md) 下载配置并填入服务端使用的密钥。
- **Windows 客户端**：参照 [PowerShell 指南](../WINDOWS-AMD64.md)，配置使用这里的 [client.yml](client.yml)。

客户端入口为 `https://nbfeyy.scibooks.net:3001/helloworld`，默认优先 WSS，再探测 WebTransport，UDP 不可达或探测超时后回退 HTTP/2、HTTP/1.1。本模板使用 Nginx TCP/HTTP 通路；WebTransport 的 UDP/TLS 要求见 [部署说明](../WEBTRANSPORT.md)。

| 客户端本地监听 | 服务端目标 |
| --- | --- |
| `127.0.0.1:10022` | `127.0.0.1:22` |
| `127.0.0.1:13000` | `127.0.0.1:3000` |
| `127.0.0.1:13306` | `127.0.0.1:3306` |

获取并编辑配置后，在可执行文件所在目录运行：

```sh
# 服务端机器
./tcpudp-http-tunnel --config config/server.yml --check
./tcpudp-http-tunnel --config config/server.yml

# 客户端机器
./tcpudp-http-tunnel --config config/client.yml --check
./tcpudp-http-tunnel --config config/client.yml
```

同一进程需要多个角色时，将实例合并到同一个 YAML 的 `instances` 中，参考 [混合配置](../../config/multi.yml)。两端都可配置 `forwards` 和 `targets`；认证密钥必须相同。

保存配置不会自动生效。Linux / macOS 执行 `kill -HUP <PID>`，systemd 部署使用 `sudo systemctl reload tcpudp-http-tunnel`；Windows 在程序控制台按 **Ctrl+Break**。加载失败保留旧服务，成功后仅变化实例重启，其旧连接会断开。

[完整配置](../../config/full.yml) · [UDP 转发](../UDP.md) · [自行编译](../../docs/BUILDING.md)
