# 启动指南

从 [Releases](https://github.com/wittyna/tcpudp-http-tunnel/releases/latest) 下载运行包，解压后只有一个可执行文件。它可在一个进程中同时运行多个客户端和服务端实例；配置需要自行创建，不附带源码或模板。

| 平台 | 可执行文件 |
| --- | --- |
| Linux amd64 | `tcpudp-http-tunnel` |
| Linux arm64 / aarch64 | `tcpudp-http-tunnel` |
| macOS arm64 | `tcpudp-http-tunnel` |
| Windows amd64 | `tcpudp-http-tunnel.exe` |

## 1. 生成密钥并编辑配置

在解压目录执行：

```sh
# Linux / macOS
./tcpudp-http-tunnel --generate-key
```

```powershell
# Windows PowerShell
.\tcpudp-http-tunnel.exe --generate-key
```

在解压目录新建 `config` 文件夹，将仓库中的 [server.yml](config/server.yml) 和 [client.yml](config/client.yml) 分别保存为 `config/server.yml`、`config/client.yml`。把输出的同一个密钥填入两端配置的 `auth_key`，修改地址与端口。也可使用 `auth_key_file`；两项必须恰好设置一个，文件路径相对 YAML 目录。示例占位密钥不能直接使用。单机体验也可直接复制 [README 中的完整配置](README.md#快速上手)。

## 2. 检查并运行

以下为客户端命令。运行服务端时，将 `client.yml` 替换为 `server.yml`：

```sh
# Linux / macOS
./tcpudp-http-tunnel --config config/client.yml --check
./tcpudp-http-tunnel --config config/client.yml
```

```powershell
# Windows PowerShell
.\tcpudp-http-tunnel.exe --config config\client.yml --check
.\tcpudp-http-tunnel.exe --config config\client.yml
```

`--check` 校验配置、密钥和 TLS 文件，不绑定端口、不连接远端。日志出现 `authenticated ... routes ready` 后即可使用业务端口。

两端都能配置 `forwards` 和 `targets`；`forwards[].target` 引用对端目标名称。要在一个进程运行多个角色，将各实例合并到同一文件的 `instances` 中，参考 [混合运行](config/multi.yml)。默认优先 WS / WSS，再回退 HTTP/2、HTTP/1.1；公网使用 HTTPS。

## 3. 修改配置

保存文件不会自动生效。Linux / macOS 使用 `kill -HUP <PID>`，已安装 systemd 服务时也可执行 `sudo systemctl reload tcpudp-http-tunnel`；Windows 在程序所在控制台按 **Ctrl+Break**。密钥或证书更新也需触发重载。

加载失败保留旧服务；成功后仅重启变化实例，其已有 TCP / UDP 会话会断开。结果以日志为准。按 **Ctrl+C** 停止程序。

更多说明：[完整配置](config/full.yml) · [Linux 部署](deploy/LINUX.md) · [Windows 使用](deploy/WINDOWS-AMD64.md) · [UDP 转发](deploy/UDP.md) · [项目首页](README.md)。
