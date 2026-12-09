一个可执行文件，支持 TCP / UDP 双向转发、多个客户端与服务端混合运行、YAML 配置和手动热加载。

| 系统 | 下载文件 |
| --- | --- |
| Linux x86-64 / amd64 | `*-linux-amd64.tar.gz` |
| Linux ARM64 / aarch64 | `*-linux-arm64.tar.gz` |
| macOS Apple Silicon / arm64 | `*-macos-arm64.tar.gz` |
| Windows x86-64 / amd64 | `*-windows-amd64.zip` |

每个包都包含程序、配置模板、部署说明和源码。按操作系统及 CPU 架构选择，无需区分客户端包与服务端包；首次启动前配置两端相同的认证密钥。

Linux / macOS 使用 SIGHUP 手动重载；Windows 在程序控制台按 Ctrl+Break 重载、Ctrl+C 退出。保存配置不会自动生效。

发布流程在四个平台分别构建、运行 Rust 测试，并使用解包后的程序验证双向 TCP / UDP、TCP 半关闭、密钥轮换和配置重载。完整性校验在发布流程内完成，下载区只提供压缩包。
