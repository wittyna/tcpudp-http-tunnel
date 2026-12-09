# 从源码构建

直接使用时下载 [运行包](https://github.com/wittyna/tcpudp-http-tunnel/releases/latest) 即可。以下步骤用于开发与自行编译，需要 Rust 工具链；CI 使用 Rust 1.95.0。

在仓库根目录执行：

```sh
cargo build --release --locked
./target/release/tcpudp-http-tunnel --version
```

Windows 的编译产物为 `target\release\tcpudp-http-tunnel.exe`。可将可执行文件复制到任意工作目录，再按 [README](../README.md) 创建配置并启动。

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
