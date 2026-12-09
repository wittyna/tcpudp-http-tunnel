# nbfeyy 通用运行包

可将 `auth_key` 替换为 `auth_key_file: secrets/tunnel.key`；两项必须恰好设置一个。路径相对 YAML 文件目录，密钥文件只允许末尾一个换行。`--check` 会读取密钥和 TLS 材料，但不绑定端口或连接远端。密钥文件更新也需要手动 reload。基础模板省略默认参数，完整参数见 `config/full.yml`。

每个操作系统/CPU 架构只有一个包，包内只有一个可执行文件，同时支持服务端和客户端。提供 Linux amd64 / ARM64、macOS ARM64 和 Windows amd64。两端可以使用不同系统，只需各自选择匹配架构的包。通用包首次使用本部署示例时，将 `deploy/nbfeyy/server.yml` 和 `deploy/nbfeyy/client.yml` 复制到 `config/`。

先执行 `./tcpudp-http-tunnel --generate-key`，将同一个生成的密钥填入两端配置中的 `auth_key`。示例占位密钥不能直接使用；已有部署保留原密钥与配置。不要在正在提供服务的机器上覆盖已安装的配置。

```sh
# 服务端：运行同一个程序，选择 server 配置
./tcpudp-http-tunnel --config config/server.yml --check
./tcpudp-http-tunnel --config config/server.yml

# 客户端：在客户端机器上运行同一个程序，选择 client 配置
./tcpudp-http-tunnel --config config/client.yml --check
./tcpudp-http-tunnel --config config/client.yml
```

YAML 的 `instances` 下，每个命名实例通过 `mode: server` 或 `mode: client` 决定角色。同一文件可以加入多个客户端和服务端，最多 64 个实例，单次启动同时运行全部实例。每个实例独立设置密钥、`tunnel_protocol`、监听端口和路由；`config/multi.yml` 演示 2 个服务端与 2 个客户端。入口已设为 `https://nbfeyy.scibooks.net:3001/helloworld`，默认优先 WSS，再回退 HTTP/2、HTTP/1.1。

| 客户端本地监听 | 服务端目标 |
| --- | --- |
| `127.0.0.1:10022` | `127.0.0.1:22` |
| `127.0.0.1:13000` | `127.0.0.1:3000` |
| `127.0.0.1:13306` | `127.0.0.1:3306` |

Linux 服务端的安装、systemd 和 Nginx 配置见包内 `deploy/nbfeyy/DEPLOY.md`；Linux/macOS 客户端启动与访问示例见包内 `deploy/nbfeyy/CLIENT.md`。

运行期间保存配置不会自动生效。Unix 下发送 `kill -HUP <PID>`，或执行包内 systemd 单元的 `sudo systemctl reload tcpudp-http-tunnel`，命令触发 YAML、认证密钥文件和证书的重新加载。无效配置、证书错误或新端口冲突保留原配置；修复后必须再次执行命令，同内容也可重试。变化实例的 TCP/UDP 会话会结束，未变化实例继续工作。仅修改证书文件也需要命令触发；结果以日志为准。完整示例见 `config/multi.yml`，配置统一使用 YAML。

程序只编译一次即可同时承担各角色。源码统一构建与打包入口：

```sh
python3 scripts/build_release.py --platform linux-amd64 macos-arm64
# 完成相应平台与配置验证后，一次生成两种架构的通用包。
python3 scripts/package.py --platform linux-amd64 macos-arm64 --profile nbfeyy
```

Linux 交叉构建需安装 cargo-zigbuild 和 Zig，macOS 构建在对应主机上运行；Linux ARM64 也可在 ARM64 Linux 上使用 `--platform native` 构建。`BUILD-INFO.txt` 记录本包架构和二进制校验值。重启程序会断开已有 TCP 会话。

UDP 业务转发的配置见 `deploy/UDP.md`。现有三个 TCP 映射保持不变；按需要在两端追加匹配的 UDP 规则，隧道入口和 Nginx 配置不变。两端均使用当前版本和 YAML 配置。
