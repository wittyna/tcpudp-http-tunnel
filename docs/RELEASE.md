一个可执行文件，通过 WebSocket、HTTP/3 WebTransport、HTTP/2 或 HTTP/1.1 双向转发 TCP / UDP，支持 SOCKS5 动态 TCP 代理、多个客户端与服务端混合运行、YAML 配置和手动热加载。

| 系统 | 下载文件 |
| --- | --- |
| Linux x86-64 / amd64 | `*-linux-amd64.tar.gz` |
| Linux ARM64 / aarch64 | `*-linux-arm64.tar.gz` |
| macOS Apple Silicon / arm64 | `*-macos-arm64.tar.gz` |
| Windows x86-64 / amd64 | `*-windows-amd64.zip` |

**每个压缩包内只有一个可执行文件**，解压后直接运行，无需安装 Rust。按操作系统及 CPU 架构选择，无需区分客户端包与服务端包。

配置文件自行创建。复制 [README 快速上手](https://github.com/wittyna/tcpudp-http-tunnel/blob/v0.7.0/README.md#快速上手) 中的 YAML，或从仓库获取 [配置模板](https://github.com/wittyna/tcpudp-http-tunnel/tree/v0.7.0/config)。两端使用相同的认证密钥。

```sh
./tcpudp-http-tunnel --config config.yml --check
./tcpudp-http-tunnel --config config.yml
```

Windows 将命令中的程序名改为 `.\tcpudp-http-tunnel.exe`，参见 [PowerShell 使用说明](https://github.com/wittyna/tcpudp-http-tunnel/blob/v0.7.0/deploy/WINDOWS-AMD64.md)。

Linux / macOS 使用 SIGHUP 手动重载；Windows 在程序控制台按 Ctrl+Break 重载、Ctrl+C 退出。保存配置不会自动生效。

发布流程在四个平台分别构建、运行 Rust 测试，并使用解包后的程序分别通过 WebSocket 和 WebTransport 验证双向 TCP / UDP、TCP 半关闭、密钥轮换和配置重载。完整性校验在发布流程内完成，下载区只提供压缩包。
