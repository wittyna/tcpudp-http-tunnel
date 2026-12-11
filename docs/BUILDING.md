# 从源码构建

直接使用时下载 [运行包](https://github.com/wittyna/tcpudp-http-tunnel/releases/latest) 即可。以下步骤用于开发与自行编译，需要 Rust 工具链；CI 使用 Rust 1.95.0。

在仓库根目录执行：

```sh
cargo build --release --locked
./target/release/tcpudp-http-tunnel --version
```

Windows 的编译产物为 `target\release\tcpudp-http-tunnel.exe`。可将可执行文件复制到任意工作目录，再按 [README](../README.md) 创建配置并启动。

WebTransport 默认编入同一个程序，基于 wtransport / Quinn / rustls；不需要安装 OpenSSL 运行库，也不需要单独编译客户端或服务端。实际连接需配置 TLS 和 UDP 通路，见 [部署说明](../deploy/WEBTRANSPORT.md)。

## 构建发布包

需要 Python 3.11 及以上。在对应平台的原生主机执行：

```sh
python3 scripts/build_release.py --platform native --tests
# 使用对应平台的产物路径完成验证，例如 macOS：
python3 scripts/verify_release_package.py --platform native --binary target/release/tcpudp-http-tunnel
python3 scripts/package.py --platform native
```

Linux 原生构建需要 `musl-tools` 及对应 Rust musl target；产物位于 `target/x86_64-unknown-linux-musl/release/` 或 `target/aarch64-unknown-linux-musl/release/`。Windows 在 PowerShell 中使用 `python`，产物名称带 `.exe`。Linux 交叉构建使用 cargo-zigbuild 和 Zig。

压缩包只收录这一个可执行文件。配置、文档、源码和验证脚本留在仓库，校验文件及验证记录用于 CI，不上传为 Release 附件。完整构建、测试、解包与发布流程见 [release.yml](../.github/workflows/release.yml)。

## 本地性能测试

先编译，随后逐项运行测试，避免编译或其他压测争用 CPU。以下命令自行启动本地服务和测试隧道，不访问生产入口：

```sh
cargo build --release --locked --bin tcpudp-http-tunnel --example perf --example udp_perf

# TCP 延迟、单流、并发、双向与混合负载
target/release/examples/perf --tunnel-protocol webtransport --modes https2 --output /tmp/tunnel-wt-tcp.csv
target/release/examples/perf --tunnel-protocol websocket --modes https2 --output /tmp/tunnel-wss-tcp.csv
target/release/examples/perf --tunnel-protocol http2 --modes https2 --output /tmp/tunnel-h2-tcp.csv

# UDP 回包率、丢包与延迟；使用相同大小、速率和来源数比较
target/release/examples/udp_perf --mode webtransport --size 512 --rate 20000 --parallel 8 --output /tmp/tunnel-wt-udp.json
target/release/examples/udp_perf --mode wss --size 512 --rate 20000 --parallel 8 --output /tmp/tunnel-wss-udp.json
target/release/examples/udp_perf --mode https2 --size 512 --rate 20000 --parallel 8 --output /tmp/tunnel-h2-udp.json
```

TCP 工具中的 `https2` 是测试环境名称；显式 `--tunnel-protocol webtransport` 会使用 WebTransport。加 `--reverse` 可测反向规则；UDP 可增加 `--size` 验证大报文可靠流回退。更多参数见各工具 `--help`。需要重复测试时使用新输出路径。

以上命令测量本机回环基线，不能代表公网表现。网络模拟需要区分 TCP 字节流与 QUIC UDP 数据包：两种模型的延迟、限速、丢包位置和排队行为不同，不能直接用它们比较跨协议的 WAN 性能。使用工具的网络模拟参数时，请同时记录模拟条件、实际交付吞吐与丢包率。WebTransport 不能套用普通 Nginx HTTP 代理模式。
