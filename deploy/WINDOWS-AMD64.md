# Windows amd64 通用运行包

下载并解压 `windows-amd64.zip` 包，在解压目录打开 PowerShell。包内只有一个 `tcpudp-http-tunnel.exe`，可运行客户端、服务端，或在一个进程中混合运行多个实例，无需安装 Rust。

## 配置并启动

先生成密钥，把输出的同一个值填入两端 YAML 的 `auth_key`：

```powershell
.\tcpudp-http-tunnel.exe --generate-key
```

配置不包含在压缩包内。在新的解压目录中获取需要的模板，再编辑 URL、监听端口、目标地址和认证密钥（已有部署继续使用自己的配置）：

```powershell
New-Item -ItemType Directory -Force .\config | Out-Null
Invoke-WebRequest https://raw.githubusercontent.com/wittyna/tcpudp-http-tunnel/v0.7.0/config/client.yml -OutFile .\config\client.yml
Invoke-WebRequest https://raw.githubusercontent.com/wittyna/tcpudp-http-tunnel/v0.7.0/config/server.yml -OutFile .\config\server.yml
```

客户端启动命令：

```powershell
.\tcpudp-http-tunnel.exe --config config\client.yml --check
.\tcpudp-http-tunnel.exe --config config\client.yml
```

运行服务端时，把文件名替换为 `config\server.yml`。`--check` 检查配置、密钥与证书，不绑定端口、不连接远端。看到 `authenticated ... routes ready` 后即可连接业务监听端口。

每个 `forwards[].target` 对应另一端 `targets` 的名称。两种角色都能配置监听与目标，TCP / UDP 均支持双向转发。一个进程运行多个角色时，将实例合并到同一份 YAML 的 `instances` 中，参考 [混合配置](../config/multi.yml)。

## 使用密钥文件

也可删除 `auth_key`，改为 `auth_key_file: secrets/tunnel.key`。路径相对 YAML 所在目录。以下命令生成兼容 Windows PowerShell 5.1 与 PowerShell 7 的密钥文件：

```powershell
New-Item -ItemType Directory -Force .\config\secrets | Out-Null
.\tcpudp-http-tunnel.exe --generate-key | Set-Content -Encoding ascii .\config\secrets\tunnel.key
```

另一端使用同一份密钥。密钥为单行 UTF-8 文本；上面生成的十六进制 ASCII 内容同时也是有效 UTF-8。不要使用 Windows PowerShell 5.1 的默认 `>` 重定向生成密钥文件，它会写入 UTF-16。

## 更新配置与停止

保存配置、密钥或证书后，在程序所在控制台按 **Ctrl+Break** 手动重载。加载失败保留旧服务；成功后仅重启变化实例，其已有 TCP / UDP 会话会断开。查看日志确认结果。

按 **Ctrl+C** 停止程序。没有 Break 键，或程序运行环境无法发送控制台事件时，修改配置后停止并重新启动。程序目前提供控制台运行方式，没有原生 Windows 服务安装命令。

## 更多配置

公网连接使用 HTTPS。完整参数见 [config/full.yml](../config/full.yml)，UDP 见 [转发说明](UDP.md)，`/helloworld` 入口与 22 / 3000 / 3306 映射见 [部署示例](nbfeyy/DEPLOY.md)。

WebTransport 使用同一个 `.exe`，需要 TLS 与 UDP 通路；Windows 防火墙也需允许对应 UDP 端口。配置和代理要求见 [WebTransport 部署](WEBTRANSPORT.md)。
