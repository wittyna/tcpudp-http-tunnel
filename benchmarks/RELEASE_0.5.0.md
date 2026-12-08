# 0.5.0：YAML、多实例服务和配置热加载

日期：2026-12-08（Asia/Shanghai）。一个平台只编译、打包一个 `tcp-http-tunnel`，单个进程同时运行多个独立的服务端和客户端。应用侧 TCP/UDP、正反向转发、认证、WS 优先及 HTTP/2 / HTTP/1.1 回退继续保留。客户端的 `/helloworld` 入口与 22、3000、3306 三个目标已放入 YAML 部署模板。

## 配置与加载

仅接受 `.yml` / `.yaml`；移除旧 TOML 运行配置依赖、旧分角色命令入口、旧版本专用互通验证及相关部署承诺。Cargo 的项目清单仍是 Rust 标准的 `Cargo.toml`，不是启动配置。`instances` 用名字标识实例，最多 64 个；每个实例独立配置角色、密钥、监听、路由、超时和连接预算。完整示例见 `config/multi.yml`。

默认每秒检查配置内容，连续两次读到稳定新内容后应用；支持编辑器原子替换。SIGHUP 或 `systemctl reload tcp-http-tunnel` 可立即触发。先校验全部配置和证书、准备所有新监听，再切换变化实例；失败时保留当前配置。相同地址通过复用监听 socket 进行交接，避免先停止后绑定造成的失败窗口。未变化实例保持运行，纯注释、映射/路由顺序、轮询间隔变化不会重启实例。

运行异常仅重启相应实例，退避 1–60 秒；重启使用已接受的 TLS/CA 内存配置，磁盘上加载失败的证书不会被意外启用。文件缺失、无效 YAML、端口冲突、证书错误不会清空服务；只有显式 `instances: {}` 才停用全部实例。

## 连接与操作边界

- 变化或删除实例的 TCP 连接、UDP 会话会结束；对端和依赖这些实例的隧道也可能断开。控制连接自动重连，业务 TCP 连接由应用重建，不承诺会话无损迁移。
- 只更新证书/私钥/CA 文件需发送 SIGHUP；配置文件改动也会触发证书内容比较。
- 同端口从通配地址改到重叠具体地址可能无法预绑定，此时拒绝更新并保留旧配置；可先删除该实例、等待应用，再添加新地址，或停服后修改。
- 加载失败后同内容不持续自动重试；修复内容或解除端口占用后发送 SIGHUP。成功加载表示本机资源准备成功，不代表远端认证或业务目标已可用。
- `--check` 只检查结构、参数和监听声明冲突；实际启动/重载才加载证书并绑定端口。systemd reload 发送信号后返回，结果以日志为准。

## 验证

| 环境 | 检查 | 结果 |
| --- | --- | --- |
| macOS ARM64 | 40 库测试、11 runtime、9 真实进程服务测试、27 HTTP 传输、7 UDP、3 真实 Nginx | 97 通过 |
| macOS ARM64 release | 优化后程序的同进程多实例、重载、证书轮换、退出 | 9 通过 |
| Linux amd64 静态 musl | Docker amd64 模拟环境，非 root、只读文件系统、隔离回环网络 | 94 通过；CLI、密钥、配置及三次 SIGTERM 正常 |
| 本机 nbfeyy 模板 | `/helloworld → /tunnel`，WSS / H2 回退 / H1 回退，三个目标各 256 KiB 双向/半关闭传输 | 全部通过 |
| 静态检查 | fmt、Clippy `-D warnings`，Python 与 shell 脚本检查 | 通过 |

没有登录或修改线上服务器；没有在原生 amd64 硬件测量性能，也没有启动真实 systemd 或 Kubernetes 集群。

本轮围绕配置和生命周期可靠性，没有重复历史性能实验或宣称吞吐提升。TCP/UDP 转发算法保持不变；新增工作发生在配置检查、实例启停和故障监督。示例性能驱动已迁移为 YAML，旧测量和候选记录保留原样，只代表其对应版本。

构建：`python3 scripts/build_release.py --platform macos-arm64 linux-amd64 --tests`。Linux 验证：`python3 scripts/verify_linux_amd64.py`。本机代理验证：`python3 scripts/verify_nbfeyy_profile.py`。打包后由 `scripts/verify_nbfeyy_packages.py` 解包验证单一程序同时承担两个角色和热加载。

macOS ARM64 二进制 SHA-256：`cb5456bb90d5a0c33befeda2d63c2d5327c7d7cf75f0ec27a3933f085645275e`。

Linux amd64 二进制 SHA-256：`3f96a0b15c03c57f5332d375db5872b0d324ebf96ad92f138568a10d7f53e01a`。
