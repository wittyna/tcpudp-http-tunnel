# Linux 通用运行包

可将 `auth_key` 替换为 `auth_key_file: secrets/tunnel.key`；两项必须恰好设置一个。路径相对 YAML 文件目录，密钥文件只允许末尾一个换行。`--check` 会读取密钥和 TLS 材料，但不绑定端口或连接远端。密钥文件更新也需要手动 reload。基础模板省略默认参数，完整参数见 `config/full.yml`。

按 `uname -m` 选择压缩包：`x86_64` 使用 `linux-amd64.tar.gz`，`aarch64` / `arm64` 使用 `linux-arm64.tar.gz`。ARM64 包适用于 64 位 ARM Linux。

本包中的 `tcpudp-http-tunnel` 是对应 CPU 架构的 musl 静态链接程序，不需要安装 Rust、glibc 或 OpenSSL。客户端和服务端使用同一包、同一可执行文件，每个 YAML 实例通过 `mode` 区分角色，一个进程可同时运行多个服务端与客户端。

压缩包只有可执行文件。配置模板与 systemd 单元从仓库按需获取；以下示例展示全新目录中的服务端安装，已有部署继续使用自己的配置。

## 直接启动

在解压目录执行：

```sh
chmod +x tcpudp-http-tunnel
./tcpudp-http-tunnel --version
./tcpudp-http-tunnel --generate-key
mkdir -p config
curl -fL https://raw.githubusercontent.com/wittyna/tcpudp-http-tunnel/v0.7.0/config/server.yml -o config/server.yml
curl -fL https://raw.githubusercontent.com/wittyna/tcpudp-http-tunnel/v0.7.0/config/client.yml -o config/client.yml
```

将生成的密钥填入 `config/server.yml` 的 `auth_key`，客户端配置同一个密钥。不要保留示例占位符。编辑 `listen`、`targets`、`forwards`，使 `forwards[].target` 与另一端 `targets` 名称和业务协议对应。建议配置文件权限设为 `600`。

```sh
chmod 600 config/server.yml
./tcpudp-http-tunnel --config config/server.yml --check
./tcpudp-http-tunnel --config config/server.yml
```

运行客户端时将命令中的 `server.yml` 改成 `client.yml`，并先调整客户端 URL。`--check` 校验配置并读取密钥文件及 TLS 材料，不绑定端口、不连接远端；实际启动还会检查端口能否绑定。上述服务端模板监听 `0.0.0.0:8080/tunnel`，反向 TCP 监听为 `127.0.0.1:19000` 和 `127.0.0.1:19001`，按实际需要调整或移除。

## systemd 常驻运行（可选）

以下命令使用 root 权限，在解压目录执行。先按上文编辑好配置。示例适用于提供 `useradd` 和 systemd 的发行版；已有同名服务用户时跳过创建。

```sh
curl -fL https://raw.githubusercontent.com/wittyna/tcpudp-http-tunnel/v0.7.0/deploy/tcpudp-http-tunnel.service -o tcpudp-http-tunnel.service
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin tcpudp-http-tunnel
sudo install -d -m 755 /opt/tcpudp-http-tunnel
sudo install -d -o root -g tcpudp-http-tunnel -m 750 /etc/tcpudp-http-tunnel
sudo install -m 755 tcpudp-http-tunnel /opt/tcpudp-http-tunnel/tcpudp-http-tunnel
sudo install -o root -g tcpudp-http-tunnel -m 640 config/server.yml /etc/tcpudp-http-tunnel/config.yml
# 选择 auth_key_file: secrets/tunnel.key 时，还需安装已准备好的密钥文件：
# sudo install -d -o root -g tcpudp-http-tunnel -m 750 /etc/tcpudp-http-tunnel/secrets
# sudo install -o root -g tcpudp-http-tunnel -m 640 config/secrets/tunnel.key /etc/tcpudp-http-tunnel/secrets/tunnel.key
sudo install -m 644 tcpudp-http-tunnel.service /etc/systemd/system/tcpudp-http-tunnel.service
sudo -u tcpudp-http-tunnel /opt/tcpudp-http-tunnel/tcpudp-http-tunnel --config /etc/tcpudp-http-tunnel/config.yml --check
sudo systemctl daemon-reload
sudo systemctl enable --now tcpudp-http-tunnel
sudo systemctl status tcpudp-http-tunnel
sudo journalctl -u tcpudp-http-tunnel -f
```

保存 YAML 不会自动生效。执行 `sudo systemctl reload tcpudp-http-tunnel`，或直接运行时执行 `kill -HUP <PID>`，每次命令重读配置、认证密钥文件及证书。错误配置、证书或新端口绑定失败会保留旧配置；修复后必须再次执行命令，同内容也可重试。只有变化实例的连接会断开，未变化实例继续运行。只更换证书文件也需执行 reload；命令不等待应用完成，结果以日志为准。替换二进制程序仍需停止服务、安装后启动。停止执行 `sudo systemctl stop tcpudp-http-tunnel`。示例以普通用户运行，监听端口请使用 1024 及以上；公网 443 可交给 Nginx。直接启用 TLS 时，证书路径相对于 `/etc/tcpudp-http-tunnel/config.yml`，证书及私钥需允许服务用户读取；不要放到 `/root` 或用户家目录中，因为服务启用了 `ProtectHome`。

## Nginx / Ingress

客户端的 `server` 可以带路径及查询参数，例如 `https://example.com/edge/tcp`。每层代理可改写路径，最终请求路径需匹配服务端的 `path`，默认为 `/tunnel`。

每层传递 WS Upgrade/Connection 头，并关闭 HTTP 回退的请求和响应缓冲，并将读写超时设得大于心跳周期，参见 `deploy/nginx-chain.conf` 和 `deploy/ingress-nginx.yaml`。示例心跳 15 秒、代理超时 60 秒；心跳是隧道帧，不会进入业务 TCP 数据。代理强制关闭连接后客户端会重连，原有 TCP 会话仍会断开。多个后端实例需按 `X-Tunnel-Client` 保持同后端亲和。跨不可信网络使用 HTTPS。

完整参数见 [`config/full.yml`](../config/full.yml)，路由关系见 [README.md](../README.md)。这些文档与模板位于仓库，构建和验证记录保留在 GitHub Actions。

同一程序还支持 UDP 业务转发。配置见 `deploy/UDP.md`；已有 TCP 规则省略业务 `protocol` 时继续按 TCP 工作。

使用 WebTransport 时，本程序直接处理 TLS 和 QUIC，需要开放对应 UDP 端口；普通 Nginx HTTP 反代无法直接承载它。TLS `auto` 服务端会在同一端口号同时绑定 TCP 与 UDP，显式 `webtransport` 仅绑定 UDP。配置示例和代理要求见 [WebTransport 部署](WEBTRANSPORT.md)。

同一进程多角色示例见 `config/multi.yml`，将需要的实例合并到 `/etc/tcpudp-http-tunnel/config.yml` 的 `instances` 后，只运行这一个 systemd 服务。systemd 的配置路径需与实际 YAML 文件一致。

热加载时相同监听地址可复用。若新旧监听地址是相互覆盖的通配地址/具体 IP，无法在旧监听运行时预先绑定，则保留旧配置；先移除该实例并执行 reload，确认应用后再以新地址添加并再次 reload，或停止服务后修改并启动。失败后不会自动重试，解决外部占用或证书问题后请再次执行 reload，即使 YAML 内容没有变化。运行实例意外退出后，仅失败实例按 1–60 秒退避重启。
