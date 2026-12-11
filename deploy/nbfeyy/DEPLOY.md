# nbfeyy Linux 部署（amd64 / ARM64）

可将 `auth_key` 替换为 `auth_key_file: secrets/tunnel.key`；两项必须恰好设置一个。路径相对 YAML 文件目录，密钥文件只允许末尾一个换行。`--check` 会读取密钥和 TLS 材料，但不绑定端口或连接远端。密钥文件更新也需要手动 reload。基础模板省略默认参数，完整参数见 `config/full.yml`。

一个程序通过 YAML 配置同时运行多个服务端、客户端实例。压缩包只包含程序，生产模板保留在仓库；下方会下载配置、systemd 和 Nginx 模板。客户端入口为 `https://nbfeyy.scibooks.net:3001/helloworld`，客户端单独部署见 [CLIENT.md](CLIENT.md)。示例按 Nginx 与隧道服务端部署在同一台 Linux 主机、Nginx 终止 HTTPS 编写：

```text
本地客户端（WS/WSS 优先，HTTP/2、HTTP/1.1 回退）
  → https://nbfeyy.scibooks.net:3001/helloworld
  → Nginx：TLS 终止，将 /helloworld 改写为 /tunnel
  → http://127.0.0.1:18080/tunnel
  → tcpudp-http-tunnel 服务端
  → 配置中的 TCP 目标
```

WS 模式通过 HTTP/1.1 Upgrade 在每一层建立双向通道；HTTP 回退时客户端到 Nginx 可使用 HTTP/2，Nginx 上游使用 HTTP/1.1。包中程序为对应架构的 Linux 静态可执行文件，不需要安装 Rust 或 OpenSSL。部署步骤适用于提供 systemd、useradd、Nginx 的常见 Linux 发行版。包内不含 HTTPS 证书和真实认证密钥。

## 1. 解压程序并获取模板

用 `uname -m` 确认架构：`x86_64` 选择 `linux-amd64`，`aarch64` / `arm64` 选择 `linux-arm64`。上传对应压缩包。以下为新部署，在空目录操作；已有部署保留自己的配置。以 ARM64 为例，amd64 将文件名中的 `arm64` 替换为 `amd64`：

```sh
tar -xzf tcpudp-http-tunnel-0.7.0-linux-arm64.tar.gz
./tcpudp-http-tunnel --version
./tcpudp-http-tunnel --generate-key
mkdir -p config deploy/nbfeyy
template_base=https://raw.githubusercontent.com/wittyna/tcpudp-http-tunnel/v0.7.0
curl -fL "$template_base/deploy/nbfeyy/server.yml" -o config/server.yml
curl -fL "$template_base/deploy/nbfeyy/client.yml" -o config/client.yml
curl -fL "$template_base/deploy/tcpudp-http-tunnel.service" -o deploy/tcpudp-http-tunnel.service
for template in nginx-upgrade-map.conf nginx-location.conf nginx-server.conf; do
    curl -fL "$template_base/deploy/nbfeyy/$template" -o "deploy/nbfeyy/$template" || exit 1
done
```

## 2. 设置认证和 TCP 端口

将生成的同一个密钥写入 `config/server.yml` 和客户端实际使用的 `config/client.yml` 的 `auth_key`。不要保留 `REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES`，程序会拒绝启动。不要将两端配置的密钥设置成不同值。

服务端入口已设好：

```yaml
instances:
  server:
    mode: server
    auth_key: "这里填写生成的密钥"
    listen: "127.0.0.1:18080"
    path: /tunnel
    tunnel_protocol: auto
    # targets 保留已下载模板中的 22 / 3000 / 3306 三条规则
```

本次配置仅允许客户端访问服务端的 22、3000、3306 三个 TCP 目标，端口映射如下：

| 发起连接的位置 | 连接端口 | 最终目标 |
| --- | --- | --- |
| 本地客户端 | `127.0.0.1:10022` | Linux 服务端 `127.0.0.1:22` |
| 本地客户端 | `127.0.0.1:13000` | Linux 服务端 `127.0.0.1:3000` |
| 本地客户端 | `127.0.0.1:13306` | Linux 服务端 `127.0.0.1:3306` |

服务端 `targets.<名称>.address` 中的 `127.0.0.1` 指 Linux 服务器自己；请确认服务器上的这三个服务确实监听这些地址。客户端 `forwards[].listen` 中的 `127.0.0.1` 指你的本地电脑，只有本机应用能连接。服务端配置没有反向 TCP 监听。

```sh
chmod 600 config/server.yml config/client.yml
./tcpudp-http-tunnel --config config/server.yml --check
```

## 3. 安装为 systemd 服务

在解压目录执行；已有同名服务用户时不会重复创建：

```sh
id -u tcpudp-http-tunnel >/dev/null 2>&1 || sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin tcpudp-http-tunnel
sudo install -d -m 755 /opt/tcpudp-http-tunnel
sudo install -d -o root -g tcpudp-http-tunnel -m 750 /etc/tcpudp-http-tunnel
sudo install -m 755 tcpudp-http-tunnel /opt/tcpudp-http-tunnel/tcpudp-http-tunnel
sudo install -o root -g tcpudp-http-tunnel -m 640 config/server.yml /etc/tcpudp-http-tunnel/config.yml
# 选择 auth_key_file: secrets/tunnel.key 时，还需安装已准备好的密钥文件：
# sudo install -d -o root -g tcpudp-http-tunnel -m 750 /etc/tcpudp-http-tunnel/secrets
# sudo install -o root -g tcpudp-http-tunnel -m 640 config/secrets/tunnel.key /etc/tcpudp-http-tunnel/secrets/tunnel.key
sudo install -m 644 deploy/tcpudp-http-tunnel.service /etc/systemd/system/tcpudp-http-tunnel.service
sudo -u tcpudp-http-tunnel /opt/tcpudp-http-tunnel/tcpudp-http-tunnel --config /etc/tcpudp-http-tunnel/config.yml --check
sudo systemctl daemon-reload
sudo systemctl enable --now tcpudp-http-tunnel
sudo systemctl status tcpudp-http-tunnel --no-pager
```

检查监听和日志：

```sh
sudo ss -lntp | grep ':18080'
sudo journalctl -u tcpudp-http-tunnel -n 100 --no-pager
```

修改安装后的配置用 `sudoedit /etc/tcpudp-http-tunnel/config.yml`。**保存不会自动生效**；随后执行 `sudo systemctl reload tcpudp-http-tunnel`，每次命令重读 YAML、认证密钥文件、证书、私钥和 CA。直接运行程序时用 `kill -HUP <PID>` 触发。读取、参数、TLS 或新端口绑定失败时保留原配置；查看 `journalctl` 确认本次应用结果。只有变化实例的 TCP/UDP 会话会中断，其他实例继续运行。仅替换证书/私钥/CA 文件也需要执行 reload。

更新失败后不会自动重试；修正配置或解决证书/端口问题后，必须再次执行 reload，相同 YAML 内容也会重新尝试。完全相同的监听地址可在热加载时复用；通配地址与具体 IP、IPv4/IPv6 通配地址之间若相互重叠，可能无法在旧监听运行时预绑定。此时先删除受影响实例并执行 reload，确认应用后再添加新地址并再次 reload，或停止服务后修改并启动。

运行中的某个实例意外退出时，仅该实例按 1–60 秒退避重启。其他实例不会被重启；连接到失败实例的隧道仍会中断。`systemctl reload` 发送 SIGHUP，不等待应用完成，成功结果以日志为准。替换程序二进制仍需停止服务、安装新程序、重新启动；`enable --now` 不会重启已运行的进程。

## 4. 配置 Nginx 的 HTTPS 入口

### 已有 nbfeyy.scibooks.net:3001 的 HTTPS server

复用现有证书及 HTTPS 监听。先安装路径片段：

```sh
sudo install -d -m 755 /etc/nginx/snippets /etc/nginx/conf.d
sudo install -m 644 deploy/nbfeyy/nginx-upgrade-map.conf /etc/nginx/conf.d/tcpudp-http-tunnel-map.conf
sudo install -m 644 deploy/nbfeyy/nginx-location.conf /etc/nginx/snippets/tcpudp-http-tunnel-helloworld.conf
```

确认 `nginx.conf` 的 `http {}` 已包含 `/etc/nginx/conf.d/*.conf`，使 map 文件生效；若你的目录布局不同，请在 `http {}` 内 include 该 map 文件。map 不能放进 `server {}`。

在 **`server_name nbfeyy.scibooks.net`、监听 `3001` 的现有 `server {}` 内部** 增加下面一行；若已有同名 location，合并替换该 location，避免重复：

```nginx
include /etc/nginx/snippets/tcpudp-http-tunnel-helloworld.conf;
```

不要把这个 include 放到 `http {}` 外部或其他 location 里面。Nginx 1.25.1 及以上可在 server 中配置 `listen 3001 ssl;` 和 `http2 on;`；较旧版本使用 `listen 3001 ssl http2;`。如果现有入口已经启用 HTTP/2，保留原来的监听配置。

片段核心内容：

```nginx
location = /helloworld {
    proxy_pass http://127.0.0.1:18080/tunnel;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection $tcpudp_tunnel_upgrade;
    proxy_request_buffering off;
    proxy_buffering off;
    # 完整超时、缓冲及请求大小配置请使用上面下载的片段。
}
```

### 尚未配置这个 HTTPS 入口

先准备域名对应的有效证书及完整证书链，然后编辑 `deploy/nbfeyy/nginx-server.conf` 中的证书路径，将其放到 Nginx 已包含的 `conf.d` 目录（通常是 `/etc/nginx/conf.d/`）。它引用上面的 location 片段。不要用样例证书路径直接启动，也不要覆盖已有站点配置。

修改后统一检查并重载：

```sh
sudo nginx -t
sudo systemctl reload nginx
```

让域名解析到入口服务器，并在防火墙/安全组允许客户端访问 TCP 3001。隧道内部端口 18080 仅监听本机，不需要开放到公网。

如果 Nginx 在容器或另一台主机，`127.0.0.1` 指向的是它自己，需要同时将隧道 `listen` 改为可达的内网地址、将 `proxy_pass` 改为相应地址，并限制内部端口的访问来源。存在多层 Nginx / Ingress 时，每一层都要转发 WS 的 Upgrade/Connection 头，并关闭 HTTP 请求和响应缓冲、保留 `Authorization` / `X-Tunnel-*` 请求头，最终转到 `/tunnel`。仓库中的 [Ingress 示例](../ingress-nginx.yaml) 可按集群配置调整。

## 5. 本地客户端连接

本地下载对应操作系统与 CPU 架构的程序，按 [客户端步骤](CLIENT.md) 获取 `config/client.yml`，确认密钥已与服务端一致：

```yaml
instances:
  client:
    mode: client
    auth_key: "和服务端相同的密钥"
    server: "https://nbfeyy.scibooks.net:3001/helloworld"
    tunnel_protocol: auto
    # forwards 保留已下载模板中的 10022 / 13000 / 13306 三条规则
```

```sh
./tcpudp-http-tunnel --config config/client.yml --check
./tcpudp-http-tunnel --config config/client.yml
```

默认 `tunnel_protocol: auto` 优先 WSS，地址无需修改。不支持升级时先探测 WebTransport，UDP 不可达或探测超时后再回退 HTTP；此 Nginx 模板仅配置 TCP/HTTP 通路，启用 WebTransport 另见 [部署说明](../WEBTRANSPORT.md)。如果希望不允许回退，改为 `tunnel_protocol: websocket`，或使用 `wss://nbfeyy.scibooks.net:3001/helloworld`。通信两端都需要使用本版程序和 YAML 配置。

这里的地址没有尾部 `/`；`/helloworld/` 与精确匹配的 `/helloworld` 不同。公有可信证书无需 `tls.ca_cert`；若使用私有 CA，配置其证书文件，程序不会跳过证书校验。看到 `authenticated server connected; forward and reverse routes ready` 后，通过以下本地地址访问服务端：

```sh
ssh -p 10022 用户名@127.0.0.1
# 若服务端 3000 提供的是 HTTP：浏览器打开 http://127.0.0.1:13000
mysql -h 127.0.0.1 -P 13306 -u 数据库用户名 -p
```

MySQL 客户端请使用 `127.0.0.1`，以通过 TCP 连接本地转发端口。隧道密钥用于两端认证，SSH 和数据库仍使用各自的账号密码/密钥。

## 排查

- 服务启动失败：查看 `journalctl`，检查密钥、端口占用及文件权限。
- 客户端证书错误：检查域名、有效期、完整证书链，或正确配置私有 CA。
- 404 / 路径错误：确认客户端 `/helloworld` 最终改写到服务端 `/tunnel`，不存在登录页或跳转。
- 502：确认隧道进程启动且 Nginx 能访问 `127.0.0.1:18080`；如果 Nginx 日志为 `Permission denied`，检查服务器的 SELinux / AppArmor 策略。
- 401 或认证失败：核对两端密钥，确认入口没有覆盖认证头。
- 空闲后超时：使用完整 location 配置；每一跳代理的空闲读写超时应大于 15 秒心跳，示例为 60 秒。代理强制重启/连接寿命限制仍会中断旧 TCP，会话重连后可建立新 TCP 连接。

此入口承载带子协议的认证 WS 通道或配对 POST 流，浏览器打开或普通 `curl GET` 不能验证隧道是否可用。应以客户端认证成功和实际 TCP 转发为准。发布验证记录保留在 GitHub Actions；下载的运行包不包含验证日志。

## 同一服务运行多个实例

要让该 Linux 服务同时作为客户端，在 `/etc/tcpudp-http-tunnel/config.yml` 的 `instances` 下增加独立命名的 `mode: client` 条目；还可增加其他 `mode: server`。每个实例分别配置密钥、路由和监听地址。同一 HTTP 监听端口不能交给两个服务端实例；可以让 Nginx 将不同路径转发到不同内部端口。参考 `config/multi.yml` 和 `README.md` 的热加载说明。

本版使用 YAML 配置。完整参数见 `config/full.yml`。`systemd` 单元默认读取 `/etc/tcpudp-http-tunnel/config.yml`，务必在启动前准备该路径的实际配置。上面下载的 `config/server.yml` 只有服务端实例，`config/client.yml` 只有客户端实例；将两端角色及其他实例合并到同一个文件后，只启动一个服务即可。
