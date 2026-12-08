# 0.6.1：项目命名为 tcpudp-http-tunnel

日期：2026-12-08（Asia/Shanghai）。项目、Cargo 包、可执行文件和 systemd 服务统一命名为 `tcpudp-http-tunnel`。一个包仍只有一个程序，支持多个客户端和服务端实例同时运行。

## 名称与部署

- 命令：`tcpudp-http-tunnel --config config.yml`。
- systemd 服务：`tcpudp-http-tunnel.service`。
- Linux 程序：`/opt/tcpudp-http-tunnel/tcpudp-http-tunnel`。
- Linux 配置：`/etc/tcpudp-http-tunnel/config.yml`。
- Cargo 库：`tcpudp_http_tunnel`，日志过滤可使用 `RUST_LOG=tcpudp_http_tunnel=info`。

构建、打包、验证及当前性能测量脚本同步使用新名称。旧版本报告、性能数据及原压缩包保留原名。发布包按 Linux amd64 与 macOS arm64 区分，每个包均支持客户端、服务端和混合运行。

## 功能与配置

本次调整名称和部署路径，转发行为及 YAML 配置结构与 0.6.0 相同：双方均可配置 `forwards` 和 `targets`，支持 TCP/UDP，默认优先 WS/WSS，再回退 HTTP/2、HTTP/1.1；认证文件和 TLS 资源参与快照校验，配置只通过 SIGHUP 或 `systemctl reload tcpudp-http-tunnel` 应用。

WS 子协议、流式 HTTP 的 MIME 类型和认证签名标签是固定的线协议标识，不随程序名称变化。没有新增配置别名或迁移入口。

nbfeyy 模板继续使用客户端入口 `https://nbfeyy.scibooks.net:3001/helloworld`，经 Nginx 改写到 `/tunnel`，转发到服务端的 22、3000、3306 三个 TCP 目标。

## 验证记录

已完成的验证：

- macOS arm64 完整 debug 回归：122 通过、0 失败、0 忽略，包含 3 项真实 Nginx 测试。
- macOS arm64 release：服务重载 12 项、UDP 8 项全部通过。
- Linux amd64 release：119 通过、0 失败；1 项 Nginx 忽略、1 项 Nginx 筛除，相关场景已在本机验证。隔离容器中另验证了新程序版本、密钥生成、配置检查和连续 3 次启动及正常停止。
- release 版 Nginx 入口：6 个场景全部通过，涵盖 WSS、HTTP/2 与 HTTP/1.1 回退，以及强制协议；每场景验证三条转发和 TCP 半关闭。
- 8 份 YAML 模板通过 release `--check`；`--version` 与 `--help` 显示新名称。
- Rust 格式检查、所有目标的 Clippy（警告视为错误）及 32 个 Python 脚本语法检查通过。

最终二进制 SHA-256：

```text
linux-amd64  71529af99dd9c314535f4220168aacfe40ee57fe37ae418f922f686da9a9b902
macos-arm64  ec4a6ae24d855c32f99539538f7496488846b799861a8eb03129a12e5c09ee40
```

包内附 `NATIVE-VERIFICATION.txt`、`SERVICE-VERIFICATION.txt`、`UDP-VERIFICATION.txt` 和 `PROFILE-VERIFICATION.txt`；Linux 包另附 `LINUX-VERIFICATION.txt`。归档校验值见相邻 `.sha256`，解包后的双向 TCP/UDP 与手动重载结果单独保存于 `target/package-0.6.1-verification.txt`。

Linux amd64 使用 Docker amd64 模拟环境，不代表原生硬件性能，未验证实际 systemd 或 Kubernetes 部署。本次没有修改转发算法，不宣称吞吐或延迟提升。
