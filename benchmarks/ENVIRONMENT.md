# 测试环境与产物摘要

日期：2026-12-04（Asia/Shanghai）

macOS-27.0.1-arm64-arm-64bit-Mach-O

```text
rustc 1.95.0 (59807616e 2026-04-14)
```

```text
cargo 1.95.0 (f2d3ce0bd 2026-03-21)
```

```text
Apple M1 Max
10
34359738368
```

```text
nginx version: nginx/1.28.0
built by clang 21.0.0 (clang-2100.4.1.1)
built with OpenSSL 3.6.2 7 Apr 2026
TLS SNI support enabled
configure arguments: --prefix=/Users/baixiyang/Desktop/bk/4.0/tcp-http-tunnel/benchmarks/tools/nginx-local --with-http_ssl_module --with-http_v2_module --without-http_rewrite_module --without-http_gzip_module --with-cc-opt=-I/opt/homebrew/opt/openssl/include --with-ld-opt=-L/opt/homebrew/opt/openssl/lib
```

## SHA-256

以下为最终源文件和 release 二进制。生成器与基线数据版本分别说明在 REPORT.md。

```text
005eeb21fcf64b22d786994f7a98b6212fdd8be0335d5e02dde911bc4f749564  Cargo.toml
ea92380760bbbe28ed45b37280027324f29b4afb895c146645d8e687379aade7  Cargo.lock
17250bea755bfb66f5b5231058456f0968f1f63a280c2d268a5b95bc18cd05d3  src/bin/client.rs
b94784b3a0804538d89e6606c01a86ece3af085bd8bcf420bb299c61b0b12c2c  src/bin/server.rs
ccf7f6cdea0c7fd59844d8c4bf401dc423e72d6ddbb8f2867a71c73456df1d29  src/client.rs
36421c471dceecee9db474773e5b5068ef0c57e6e9dfb5de8d64f749fe7af777  src/lib.rs
10ea818ea4923216534491feef53930b93b9c905c7e3382eac6c9a1de27028d0  src/server.rs
3f35d564d837356186369369f801d0860df1f6d0e5d7c825f3a741f0e188a50d  src/stream.rs
565ed9ed95642b1b71fdf9080d382f9fff2cc412b4db4fb4c8204a422521aa08  src/tls.rs
6a0c4a9a1c46b0a5a981844299a7b80cc348db2b252dff2d64fb7c507c5af4f0  src/tuning.rs
9a04f38e734207d54b16b6a1db85c18f66f073ecb9ba0b4b81894aafbc3ec9b6  examples/perf.rs
ef3b418001e1f05b801b6faca8ec58a80f1d0916c2b9323b4961aaa9d1f30cd2  tests/support/nginx.rs
7507ba53f2709bcee1f6e5869ecc06fd440488b7a4b36df8d9cb85f95eac982f  target/release/tunnel-client
56a4d805ccc2d83e51472b7600c620f382a8b8d742a7376b53480564ee4bcb8f  target/release/tunnel-server
```
