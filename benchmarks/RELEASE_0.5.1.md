# 0.5.1：统一隧道协议配置

日期：2026-12-08（Asia/Shanghai）。实例层原有的 `transport` 和 `protocol` 合并为 `tunnel_protocol`，删除旧字段，不提供兼容别名。业务规则中的 `listeners[].protocol` / `targets[].protocol` 继续选择 `tcp` 或 `udp`。

## 配置

| 值 | 客户端行为 | 服务端接受的隧道 |
| --- | --- | --- |
| `auto`（默认） | 优先 WebSocket，不支持时选择 HTTP/2、HTTP/1.1 | 三种均接受 |
| `websocket` | 强制 WS/WSS | WebSocket |
| `http2` | 强制 HTTP/2 | HTTP/2 |
| `http1` | 强制 HTTP/1.1 | HTTP/1.1 |

显式模式不跨模式回退。`http://` / `https://` 决定是否启用 TLS；显式 `ws://` / `wss://` 地址只使用 WebSocket，包括 `tunnel_protocol: auto` 的情况。WS 使用 HTTP/1.1 Upgrade。经 Nginx 时客户端到入口和代理到后端的协议独立：入口使用 HTTP/2、最后一跳使用 HTTP/1.1 时，客户端可设 `http2`，后端应设 `auto` 或 `http1`。

`instances` 可同时包含多个服务端和多个客户端，单进程最多 64 个实例。`config/multi.yml` 展示两个服务端、两个客户端，包含两组独立密钥、独立监听地址以及 TCP/UDP 规则。每个服务端实例接入一个活跃的认证客户端；不同服务端实例使用不同的 HTTP 监听地址。

修改 `tunnel_protocol` 与其他实例配置一样支持热加载。先准备并校验全部变更，再切换变化实例；错误配置保留旧服务。未变化实例保留任务和连接，但依赖已变化对端的连接仍会断开。变化实例的 TCP/UDP 会话结束，控制连接自动重连。默认保存配置约 1–2 秒后生效，也可发送 SIGHUP。

## 验证范围

| 环境 | 验证 | 结果 |
| --- | --- | --- |
| macOS ARM64 | 42 库、13 runtime、10 service、27 HTTP 传输、8 UDP、1 Nginx | 101 项通过（含 3 项真实 Nginx） |
| macOS ARM64 release | 同进程多实例、同端口协议热加载、失败保留旧配置、证书轮换及退出 | 10 项通过 |
| Linux amd64 Docker 模拟环境 | 42 库、12 runtime、10 service、27 HTTP 传输、7 UDP | 98 项通过，另通过 CLI/配置/退出烟测 |
| 本机 nbfeyy Nginx 模板 | 自动模式 3 场景、强制模式 3 场景 | 6 组通过 |
| 静态检查 | fmt、Clippy `-D warnings`、Python 与 shell 语法 | 通过 |

本轮验证覆盖 YAML 字段、默认值、非法值、旧字段拒绝、单进程四实例并行、正反向 TCP/UDP、同端口协议切换热加载、坏配置保留旧服务，以及未变化实例的长连接保持。原有 HTTP/HTTPS、WS/WSS、认证、流量限制、半关闭、重连、UDP 数据报边界和空闲回收测试继续运行。

强制协议负向矩阵还检查 HTTP/2 或 WebSocket 连接仅支持 HTTP/1.1 的服务端，覆盖明文和 TLS。每组观察三次真实握手尝试，确认未回退、未连接目标；保留原服务端及端口，将客户端改为 `auto` 后成功转发，排除服务端不可用造成的假通过。

本机 nbfeyy 部署模板通过六组真实 Nginx 场景：自动 WSS、自动 H2 回退、自动 H1 回退、强制 WebSocket、强制 HTTP/2、强制 HTTP/1.1。每组验证 `/helloworld → /tunnel`、三个目标端口、每端口 256 KiB 双向二进制和半关闭回复。目标替换为本机临时 echo 服务，没有访问生产域名或修改远端服务器。

性能驱动同步到新字段，并完成 TCP 直连/代理/自动/WS 与 UDP 各协议及代理反向转发的短运行校验。本次仅简化配置接口，没有修改转发算法，也没有把这些短运行当作性能结论。历史吞吐与延迟结果保持原样，只代表对应版本。

Linux 使用静态 musl amd64 程序，在 macOS ARM64 上通过 Docker amd64 模拟环境验证，使用非 root、只读文件系统和隔离回环网络；不代表原生 amd64 硬件性能或真实 systemd/Kubernetes 启动验证。每个平台只编译、打包一个通用程序，同时支持多个服务端和客户端。

详细日志随包提供：`NATIVE-VERIFICATION.txt`、`SERVICE-VERIFICATION.txt`、`UDP-VERIFICATION.txt`、`PROFILE-VERIFICATION.txt`，Linux 另有 `LINUX-VERIFICATION.txt`。构建与验证入口为 `scripts/build_release.py`、`scripts/verify_linux_amd64.py`、`scripts/verify_nbfeyy_profile.py`；打包后通过 `scripts/verify_nbfeyy_packages.py` 解包校验。

macOS ARM64 二进制 SHA-256：`6659a421cd69421821b6f46e393939ca1ec9cf911fa4d845f14fd80a41a6fd0e`。

Linux amd64 二进制 SHA-256：`de2640cfe67c57f2c2a70b8d20523559c2997afd3169c3a122446b3184bd4b8e`。
