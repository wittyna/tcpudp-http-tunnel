"""Validate every optimization pilot and document the unified 0.3.4 release."""
import csv
import hashlib
import json
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parents[1]
PILOTS = ROOT / 'benchmarks/pilots'


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def load(prefix, kind):
    manifest = json.loads((PILOTS / f'{prefix}-manifest.json').read_text())
    if kind == 'pair':
        expected = {(s, v, n) for s in ('direct-wss', 'nginx-wss') for v in ('before', 'after') for n in range(3)}
        keys = [(r['scenario'], r['variant'], r['round']) for r in manifest['runs']]
    else:
        expected = {(c, n) for c in ('baseline', 'tcp16k', 'proxy64k', 'both') for n in range(3)}
        keys = [(r['case'], r['round']) for r in manifest['runs']]
    assert len(keys) == len(set(keys)) and set(keys) == expected
    for run in manifest['runs']:
        path = PILOTS / run['csv']
        assert digest(path) == run['sha256']
        assert digest(PILOTS / run['log']) == run['log_sha256']
        rows = list(csv.DictReader(path.open()))
        assert len(rows) == 6 and {r['workload'] for r in rows} == {
            'cold_ready', 'warm_ready', 'rtt_64b', 'rtt_16k', 'duplex', 'mixed'}
        assert all(r['label'] == path.stem and r['mode'] == 'https2' and r['repeat'] == '0'
                   and r['rtt_ms'] == r['bandwidth_mbps'] == '0' for r in rows)
        run['rows'] = {r['workload']: r for r in rows}
    return manifest


def metrics(runs, selector, workload, metric):
    rows = sorted((r for r in runs if selector(r)), key=lambda r: r['round'])
    assert len(rows) == 3
    return [float(r['rows'][workload][metric]) for r in rows]


def compare(before, after):
    return median(before), median(after), median((a / b - 1) * 100 for b, a in zip(before, after))


def main():
    yield_runs = load('fairness-yield-pilot', 'pair')
    read_runs = load('read-release-pilot', 'pair')
    buffers = load('buffer-size-pilot', 'buffers')
    baseline = ROOT / 'target/optimization-0.3.3-baseline'
    manifest = json.loads((baseline / 'manifest.json').read_text())
    for path in (ROOT / 'src').rglob('*.rs'):
        relative = str(path.relative_to(ROOT))
        assert digest(path) == manifest[relative], f'Unexpected runtime source change: {path}'
    text = '''# 0.3.4：统一通用包与满载优化试验

日期：2026-12-08（Asia/Shanghai）。本次交付重点是统一构建和打包：每个平台一个可执行文件、一个通用包，通过 TOML 的 `mode` 选择服务端或客户端。转发实现与 0.3.3 相同，没有把未形成稳定综合收益的性能试验加入正式版本。

## 已完成的统一交付

- Cargo 关闭二进制自动发现，只声明 `tcp-http-tunnel`。默认 `cargo build --release` 和统一构建脚本均只生成这一个运行程序；旧独立 CLI 源码仅作历史参考。
- `scripts/build_release.py` 按操作系统/架构构建一次通用程序；`scripts/package.py` 使用同一实现生成通用包。旧 `package_linux_server.py` 只保留兼容入口，转到统一打包器。
- Linux amd64 和 macOS ARM64 包具有完全相同的配置、源码、文档及原始测量数据；平台二进制、构建信息和 Linux 验证记录不同。两包均附 server/client 两份可用配置和角色选择说明。
- Linux amd64 程序采用静态 musl 链接。包内同一程序分别启动为服务端、客户端，在隔离的本机环境通过 WS 认证、绑定客户端监听并正常退出。
- 入口保持 `https://nbfeyy.scibooks.net:3001/helloworld`，三个转发保持 `10022→22`、`13000→3000`、`13306→3306`。保留已有认证密钥、TOML 和 Nginx 设置；程序重启会中断已有 TCP。

## 性能试验方法

macOS ARM64 / Apple M1 Max，Rust 1.95.0。以已发布 0.3.3 为基线，分别测试三个候选方向，共 36 次。每种组合三轮，配对试验顺序为旧→候选、候选→旧、旧→候选；四组配置试验按记录中的固定轮序执行。每次包含空闲 RTT、建立时间、3 秒单连接双向吞吐、3 秒八路下载加 64B 往返探针。

direct-wss 直连 TLS 服务端；nginx-wss 使用两层真实 Nginx 1.28.0、TLS 和路径改写。两端均为 auto，代理支持 WS；没有连接生产地址，没有原生 Linux 性能测量。测试期间没有编译或运行功能测试。

表内绝对值取三轮中位数，变化取每轮候选/基线比值的中位数；这两种聚合方式可能给出不同方向。短测样本有限，不作长期统计显著性结论。

## 试验一：每 256 KiB 主动让出执行机会（撤回）

在 wire 转发的两个方向增加 `yield_now()`，希望降低连续就绪读写对其他连接的影响。实测没有达到目标，因此完全撤回。

| 链路 | 基线双向 Mbps | 候选双向 Mbps | 双向变化 | 基线满载 p95 ms | 候选满载 p95 ms | 满载 p95 变化 | 满载吞吐变化 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
'''
    def pair_table(data):
        lines = ''
        for scenario in data['scenarios']:
            selector = lambda v: lambda r: r['scenario'] == scenario and r['variant'] == v
            throughput = compare(*(metrics(data['runs'], selector(v), 'duplex', 'mbps') for v in ('before', 'after')))
            latency = compare(*(metrics(data['runs'], selector(v), 'mixed', 'p95_ms') for v in ('before', 'after')))
            bulk = compare(*(metrics(data['runs'], selector(v), 'mixed', 'mbps') for v in ('before', 'after')))
            lines += (f'| {scenario} | {throughput[0]:.1f} | {throughput[1]:.1f} | {throughput[2]:+.1f}% '
                      f'| {latency[0]:.3f} | {latency[1]:.3f} | {latency[2]:+.1f}% | {bulk[2]:+.1f}% |\n')
        return lines
    text += pair_table(yield_runs)
    text += '''
## 试验二：调整转发与 Nginx 读取块（保持默认值）

使用同一个 0.3.3 二进制，比较默认 64 KiB TCP 转发块、16 KiB 转发块、64 KiB Nginx proxy_buffer_size，以及两项同时调整。Nginx 默认读取块取当前构建的平台页大小；此结果不能直接等同于 Linux 的默认值。所有场景都保持 HTTP 请求和响应缓冲关闭；较大的读取块不会要求填满后才转发。

| 配置 | 双向 Mbps | 相对基线双向变化 | 满载 p95 ms | 相对基线 p95 变化 | 满载吞吐变化 |
| --- | ---: | ---: | ---: | ---: | ---: |
'''
    for case in buffers['cases']:
        results = []
        for workload, metric in (('duplex', 'mbps'), ('mixed', 'p95_ms'), ('mixed', 'mbps')):
            b = metrics(buffers['runs'], lambda r: r['case'] == 'baseline', workload, metric)
            a = metrics(buffers['runs'], lambda r: r['case'] == case, workload, metric)
            results.append(compare(b, a))
        text += f'| {case} | {results[0][1]:.1f} | {results[0][2]:+.1f}% | {results[1][1]:.3f} | {results[1][2]:+.1f}% | {results[2][2]:+.1f}% |\n'
    text += '''
增大代理读取块在部分双向吞吐测试中更快，但没有同时降低满载延迟；缩小 TCP 转发块也没有综合收益。因此不修改部署中的 Nginx 设置或默认转发块大小。新增基准参数 `--buffer-size`、`--nginx-buffer-size` 仅用于今后的显式调优试验。

## 试验三：及时释放已消费的接收帧引用（撤回）

验证发现空 `Bytes` 仍能持有共享分配的引用；这是一块帧存储的生命周期行为，不是无限增长的内存泄漏。尝试在 WS/HTTP 接收数据完全读出后立即释放引用，希望帮助底层复用缓冲。虽然引用释放用例通过，端到端性能和 RSS 采样没有显示稳定综合收益，因此还原实现。失败用例及候选源码保留用于追踪，不作为正式版本新增回归测试。

| 链路 | 基线双向 Mbps | 候选双向 Mbps | 双向变化 | 基线满载 p95 ms | 候选满载 p95 ms | 满载 p95 变化 | 满载吞吐变化 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
'''
    text += pair_table(read_runs)
    text += '''
| 链路 | 基线满载后 RSS MiB | 候选满载后 RSS MiB |
| --- | ---: | ---: |
'''
    for scenario in read_runs['scenarios']:
        vals = [median(metrics(read_runs['runs'], lambda r: r['scenario'] == scenario and r['variant'] == v, 'mixed', 'rss_kib')) / 1024 for v in ('before', 'after')]
        text += f'| {scenario} | {vals[0]:.2f} | {vals[1]:.2f} |\n'
    text += '''
RSS 为两端程序及代理的负载后采样合计，包含分配器保留内存，不是峰值或泄漏判断。正式 0.3.4 的全部 `src/*.rs` 和 `src/bin/*.rs` 与 0.3.3 基线逐文件一致；仅修改构建目标、测试/测量工具、统一打包与文档。

## 验证与复现

正式交付需通过 fmt、Clippy、68 项本机回归（含两项真实 Nginx 测试）、Linux amd64 模拟环境中的 28 项库测试与 11 项 runtime 测试、三次启动退出检查、Nginx 三端口配置与 0.3.3/0.3.4 混合版本验证。压缩包解压后再确认架构、版本、SHA-256，以及同一程序运行两个角色；记录保存在包内及 `target/package-0.3.4-verification.txt`。

这些性能试验没有进入正式程序，因此不把候选结果写成 0.3.4 的加速数据。0.3.3 已有的 WS 回退和并发建连改进继续保留；饱和负载下的排队延迟仍是后续优化重点。原始测量、日志与候选源码随两种平台通用包一起提供。

```sh
python3 scripts/build_release.py --platform macos-arm64 linux-amd64 --tests
python3 scripts/verify_linux_amd64.py
python3 scripts/verify_nbfeyy_profile.py
# 完成混合版本验证与报告后：
python3 scripts/package.py --platform linux-amd64 macos-arm64 --profile nbfeyy
python3 scripts/verify_nbfeyy_packages.py
```

原始试验先使用 0.3.3 基线，逐项应用 `pilots/` 中对应候选修改，再构建候选程序。`run_fairness_pilot.py` 用新前缀保留每次完整结果；配置试验脚本为 `run_buffer_pilot.py`。不要将多个候选同时混入对照，也不要覆盖已有记录。

'''
    for prefix in ('fairness-yield-pilot', 'buffer-size-pilot', 'read-release-pilot'):
        path = PILOTS / f'{prefix}-manifest.json'
        text += f'- 12 次试验清单 `pilots/{path.name}`：SHA-256 `{digest(path)}`。\n'
    (ROOT / 'benchmarks/RELEASE_0.3.4.md').write_text(text)
    print('PASS: 36 pilot runs and source restoration verified; release report written')


if __name__ == '__main__':
    main()
