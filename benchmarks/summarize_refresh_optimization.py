"""Validate the 0.3.2/0.3.3 setup and transfer comparisons and retain prior reports."""
import argparse
import csv
import hashlib
import json
from pathlib import Path
from statistics import median

from summarize_probe_optimization import load_runs

ROOT = Path(__file__).resolve().parents[1]
VERSIONS = {'before': '0.3.2', 'after': '0.3.3'}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def load_refresh(prefix, directory):
    manifest = json.loads((directory / f'{prefix}-manifest.json').read_text())
    scenarios = {'cold-1s': [1000, False], 'cold-2s': [2000, False], 'expired-http2': [10000, True]}
    assert manifest['scenarios'] == scenarios
    expected = {(s, v, i) for s in scenarios for v in VERSIONS for i in range(3)}
    keys = [(r['scenario'], r['variant'], r['round']) for r in manifest['runs']]
    assert len(keys) == len(set(keys)) and set(keys) == expected, 'Incomplete or duplicate refresh runs'
    assert digest(ROOT / 'examples/probe_burst.rs') == manifest['source_sha256'], 'Benchmark source changed'
    groups = {}
    for run in manifest['runs']:
        path = directory / run['csv']
        assert digest(path) == run['sha256'], path
        assert digest(directory / run['log']) == run['log_sha256'], run['log']
        rows = list(csv.DictReader(path.open()))
        assert len(rows) == 1
        row = rows[0]
        budget, warm = scenarios[run['scenario']]
        assert row['version'] == VERSIONS[run['variant']]
        assert row['connections'] == '32' and row['rejection_ms'] == '2500' and row['probe_slots'] == '32'
        assert row['ws_attempts'] == ('2' if warm else '1')
        assert row['warm_cache'] == row['http2'] == str(warm).lower()
        assert row['connect_timeout_ms'] == str(budget)
        assert 0 < float(row['p50_ms']) <= float(row['p95_ms']) <= float(row['max_ms'])
        row['round'] = run['round']
        groups.setdefault((run['scenario'], run['variant']), []).append(row)
    return manifest, groups


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--refresh-prefix', default='refresh-opt-final')
    parser.add_argument('--transfer-prefix', default='ws-refresh-opt-final')
    parser.add_argument('--duplex-prefix', default='refresh-duplex-diagnostic')
    args = parser.parse_args()
    results = ROOT / 'benchmarks/results'
    refresh, setups = load_refresh(args.refresh_prefix, results)
    transfer, groups = load_runs(args.transfer_prefix, results, 3,
        {'cold_ready', 'warm_ready', 'rtt_64b', 'rtt_16k', 'upload', 'download', 'duplex', 'mixed'})
    assert transfer['duration_ms'] == 3000 and transfer['repeats'] == 3
    assert transfer['scenarios'] == {
        'ws-lan': ['auto', False, 0], 'ws-wan40': ['auto', False, 40],
        'ws-reverse-lan': ['auto', True, 0], 'http-lan': ['http', False, 0]}
    for variant, version in VERSIONS.items():
        assert transfer['binaries'][variant]['version'] == f'tcp-http-tunnel {version}'
        # Verify the files used for the measurements when available locally;
        # exported CSVs remain analyzable without keeping the old checkout.
        for path, expected in (
            (Path(transfer['binaries'][variant]['directory']) / 'tcp-http-tunnel', transfer['binaries'][variant]['sha256']),
            (Path(refresh['binaries'][variant]['path']), refresh['binaries'][variant]['sha256']),
        ):
            if path.exists():
                assert digest(path) == expected, f'Binary changed: {path}'

    diagnostic = json.loads((results / f'{args.duplex_prefix}-manifest.json').read_text())
    assert diagnostic['duration_ms'] == 10000 and diagnostic['workload'] == 'duplex'
    assert diagnostic['repeats'] == 3 and diagnostic['scenario'] == 'ws-lan' and diagnostic['transport'] == 'auto'
    assert diagnostic['binaries'] == transfer['binaries']
    expected = {(v, i) for v in VERSIONS for i in range(3)}
    keys = [(r['variant'], r['round']) for r in diagnostic['runs']]
    assert len(keys) == len(set(keys)) and set(keys) == expected, 'Incomplete or duplicate diagnostic runs'
    longer_duplex = {v: [] for v in VERSIONS}
    for run in sorted(diagnostic['runs'], key=lambda r: r['round']):
        path = results / run['csv']
        assert digest(path) == run['sha256']
        assert digest(results / run['log']) == run['log_sha256']
        rows = list(csv.DictReader(path.open()))
        assert len(rows) == 2 and {r['workload'] for r in rows} == {'cold_ready', 'duplex'}
        assert all(r['label'] == path.stem and r['mode'] == 'https2' and r['repeat'] == '0'
                   and r['rtt_ms'] == r['bandwidth_mbps'] == '0' for r in rows)
        row = next(r for r in rows if r['workload'] == 'duplex')
        assert row['connections'] == '1' and int(row['upload_bytes']) > 0 and int(row['download_bytes']) > 0
        longer_duplex[run['variant']].append(float(row['mbps']))

    def values(scenario, variant, workload, metric):
        rows = sorted((r for r in groups[scenario, variant] if r['workload'] == workload), key=lambda r: r['round'])
        assert len(rows) == 3
        if metric == 'cpu_per_gib':
            return [float(r['cpu_cores']) * float(r['seconds']) * 2**30 /
                    (int(r['upload_bytes']) + int(r['download_bytes'])) for r in rows]
        return [float(r[metric]) for r in rows]

    def compare(scenario, workload, metric):
        before = values(scenario, 'before', workload, metric)
        after = values(scenario, 'after', workload, metric)
        return median(before), median(after), median((a / b - 1) * 100 for b, a in zip(before, after))

    text = f'''# 0.3.3：缩短 WS 回退等待，避免缓存复查阻塞并发连接

压测日期：{transfer['date'][:10]}，Asia/Shanghai。对照版本为已交付的 0.3.2；功能及 Linux 验证于 2026-12-07 完成。改动集中在客户端自动模式的建连阶段，未改变数据转发路径、认证协议、配置格式、60 秒 HTTP 缓存时长或用户设置的总建连期限。

## 修复及适用范围

1. 自动 WS 探测预算改为 `min(2 秒, connect_timeout_secs / 2)`。1 秒配置最多探测 0.5 秒，给 HTTP 回退、认证和路由留出剩余时间；默认 10 秒配置仍最多探测 2 秒。强制 `transport = "ws"` 或显式 WS/WSS URL 使用完整建连期限。网络延迟很大时，自动模式可能较早选择 HTTP；需要等待较慢 WS 握手时，可增大总超时或强制 WS。
2. HTTP 缓存到期时，只有一条新连接复查 WS；其他并发连接立即继续 HTTP，可复用 H2 连接池。复查成功后，新连接优先 WS。复查连接自身仍可能等待 2 秒，已有 TCP 会话不会迁移传输。

首次未知能力仍合并探测；确认支持 WS 后，正常握手继续并行。复查取消会释放锁，认证失败、TLS 校验失败或无效升级证明仍报错。预留预算不保证任意网络都能在期限内建立连接，统一程序外层总期限继续生效。

先在 0.3.2 上复现两个失败，再修改实现：1 秒总期限被 WS 探测耗完，首次认证连接无法按时完成；缓存到期时，其他连接在 250 ms 内无法继续使用已知 HTTP 路径。这只证明首次总期限失败，不代表客户端永久无法重连。

## 建连延迟对照

同一份 `examples/probe_burst.rs` 分别链接两版本，32 个任务共享一个 Client，同时连接并验证每条 4 KiB 回显。模拟代理将 WS 回应延迟 2.5 秒，HTTP 正常通过。每个场景固定三轮，顺序为旧→新、新→旧、旧→新；每一轮均校验缓存内连接不会额外探测。

冷启动使用 HTTP/1.1。缓存到期场景先建立 HTTP/2 回退、真实等待 61 秒，再测并发连接；每轮两版本同时空闲预热，实际测量串行。表中各分位数和最大值取三轮中位数，单位 ms。

| 场景 | 旧 p50 | 新 p50 | 旧 p95 | 新 p95 | 旧 max | 新 max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
'''
    names = {'cold-1s': '首次连接，1 秒配置', 'cold-2s': '首次连接，2 秒配置',
             'expired-http2': 'H2 缓存到期，10 秒配置'}
    for scenario in refresh['scenarios']:
        numbers = [median(float(r[metric]) for r in setups[scenario, variant])
                   for metric in ('p50_ms', 'p95_ms', 'max_ms') for variant in VERSIONS]
        text += f'| {names[scenario]} | ' + ' | '.join(f'{n:.3f}' for n in numbers) + ' |\n'
    text += '''
冷启动两版本每轮均只有 1 次 WS 探测；缓存到期两版本每轮均为 2 次（预热 1 次、到期复查 1 次）。缓存到期场景的 p95 排除了最慢一条连接，所以同时列出 max，明确单条复查仍需等待。

这是 macOS 本机模拟代理的 Client API 测量，耗时包括协议选择、连接建立和 4 KiB 回显，**不包括统一程序的 PSK 双向认证、控制注册或总期限包装**。因此旧版本在“1 秒配置”中可以测得超过 1 秒；不能将这些数字直接当作完整客户端认证时间。完整流程另由 runtime 用例验证：1 秒/2 秒总期限 × HTTP/HTTPS × H1/H2 共 8 种组合，在首次总期限内完成认证和路由；随后验证正反向多端口 512 KiB 数据传输与半关闭。

## 正常转发的带宽与延迟回归

macOS ARM64 / Apple M1 Max，Rust 1.95.0，两层真实 Nginx 1.28.0，TLS 及路径改写。WS 场景使用 `transport=auto`，实际 HTTP/1.1 Upgrade；H2 回退场景使用配对 POST。四场景各三轮交替对照，单次持续负载 3 秒；测试期间不编译、不运行功能测试。

WAN 为应用层有界整形模型：RTT 40 ms，每方向 1 Gbps，不模拟 TCP 握手、拥塞控制或丢包。吞吐为应用有效载荷，duplex 为上下行合计；CPU 为两端程序与两层 Nginx 的合计 CPU 秒/GiB，不包含压测驱动。

| 场景 | 负载 | 旧 Mbps | 新 Mbps | 每轮吞吐变化中位数 | 旧 CPU秒/GiB | 新 CPU秒/GiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
'''
    scene_names = {'ws-lan': 'WSS 本机正向', 'ws-wan40': 'WSS WAN 模型',
                   'ws-reverse-lan': 'WSS 本机反向', 'http-lan': 'H2 本机正向'}
    for scenario in transfer['scenarios']:
        for workload in ('upload', 'download', 'duplex'):
            b, a, delta = compare(scenario, workload, 'mbps')
            cb, ca, _ = compare(scenario, workload, 'cpu_per_gib')
            text += f'| {scene_names[scenario]} | {workload} | {b:.1f} | {a:.1f} | {delta:+.1f}% | {cb:.2f} | {ca:.2f} |\n'
    text += '''
| 场景 | 旧空闲 p95 ms | 新空闲 p95 ms | 旧建立 p50 ms | 新建立 p50 ms | 旧满载 p95 ms | 新满载 p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
'''
    for scenario in transfer['scenarios']:
        numbers = []
        for workload, metric in (('rtt_64b', 'p95_ms'), ('warm_ready', 'p50_ms'), ('mixed', 'p95_ms')):
            numbers.extend(compare(scenario, workload, metric)[:2])
        text += f'| {scene_names[scenario]} | ' + ' | '.join(f'{n:.3f}' for n in numbers) + ' |\n'
    text += '''
吞吐变化采用每轮新旧比值的中位数，不是表内两列吞吐中位数的比值，因此方向可能不同。空闲 RTT 每轮本机 150 样本、WAN 20 样本；建立耗时 10 样本。满载为 8 路下载加 64B 往返探针。以下 RSS 是负载后采样合计，非峰值。

| 场景/版本 | 三轮满载样本数 | 慢读 p95 ms | 最大 RSS 采样 MiB |
| --- | --- | ---: | ---: |
'''
    for scenario in transfer['scenarios']:
        for variant, version in VERSIONS.items():
            samples = '/'.join(str(int(n)) for n in values(scenario, variant, 'mixed', 'samples'))
            slow = '未测' if scenario == 'ws-wan40' else f"{median(values(scenario, variant, 'slowreader', 'p95_ms')):.3f}"
            rss = max(float(r['rss_kib']) for r in groups[scenario, variant]) / 1024
            text += f'| {scene_names[scenario]} / {version} | {samples} | {slow} | {rss:.1f} |\n'
    text += '''
WAN 模型共享队列会人为放大停读导致的跨连接阻塞，所以不运行 WAN slowreader。三秒短测会受调度、热状态和排队影响，满载样本也少；此表用于保留回归数据，不能据此承诺普通传输带宽提升或长期尾延迟。满载时仍存在排队，本轮重点是建连阶段，不能消除链路饱和带来的 SSH 延迟。
'''
    b, a = longer_duplex['before'], longer_duplex['after']
    delta = median((new / old - 1) * 100 for old, new in zip(b, a))
    short_delta = compare('ws-lan', 'duplex', 'mbps')[2]
    text += f'''
### 双向吞吐的补充对照

三秒 WSS 正向双向传输的每轮吞吐变化中位数为 {short_delta:+.1f}%。因此追加一组固定三轮交替对照，每次仅测 10 秒 duplex，继续使用相同二进制、两层 Nginx、TLS 和 auto 配置；期间不编译或运行功能测试，完成后不再按结果加测。

- 0.3.2 三轮 Mbps：{' / '.join(f'{x:.1f}' for x in b)}；中位数 {median(b):.1f}。
- 0.3.3 三轮 Mbps：{' / '.join(f'{x:.1f}' for x in a)}；中位数 {median(a):.1f}。
- 每轮新旧吞吐变化中位数：{delta:+.1f}%。

两组数据全部保留，十秒补测不能代替三秒结果，也没有做长期统计显著性检验。本轮不能承诺正常转发更快或排除小幅性能差异；明确收益是缩短 WS 回退和缓存复查期间的并发建连等待。

## 功能、兼容和交付

- `cargo fmt`、Clippy `-D warnings` 通过；28 项 lib、11 项 runtime、27 项 legacy tunnel、2 项真实 Nginx，共 68 项测试通过。覆盖探测恢复并行、取消、关闭、短超时、错误认证，以及 HTTP/HTTPS、WS/WSS、双向多端口、半关闭和代理重启。
- Linux amd64 静态 musl 程序在 Docker amd64 模拟环境通过 28 项 lib、11 项 runtime、配置检查、密钥生成以及三次 CLI 启动/SIGTERM。未测原生 Linux 硬件性能或 systemd 开机。
- 本地 Nginx 验证三种组合：两端 0.3.3、新服务端/0.3.2 客户端、0.3.2 服务端/新客户端。每组验证 `/helloworld → /tunnel`、三路各 256 KiB、双向回显和半关闭、WSS/H2/H1。
- 入口仍为 `https://nbfeyy.scibooks.net:3001/helloworld`；映射仍为 `10022→22`、`13000→3000`、`13306→3306`。更新客户端即可获得本轮改进，0.3.2 服务端兼容。保留已有认证密钥、配置和 Nginx 设置；重启会断开已有 TCP 会话。
- 本轮未访问或修改线上服务器。Linux 服务端和 macOS ARM64 客户端包同步更新；历史归档和报告保留。

## 复现与校验

```sh
cargo build --release --locked --bin tcp-http-tunnel --examples
# 将同一 examples/probe_burst.rs 复制到 0.3.2 源码树并编译该 example。
python3 benchmarks/run_refresh_optimization.py --before /old/target/release/examples/probe_burst --prefix refresh-new-run
python3 benchmarks/run_ws_optimization.py --before /old/target/release --ws-mode auto --prefix transfer-new-run
python3 benchmarks/run_transfer_diagnostic.py --before /old/target/release --workload duplex --prefix duplex-new-run
python3 benchmarks/summarize_refresh_optimization.py --refresh-prefix refresh-new-run --transfer-prefix transfer-new-run --duplex-prefix duplex-new-run
```

每次使用新的结果前缀，固定轮次与顺序，不根据有利结果筛选或覆盖原始记录。全部原始 CSV、日志和清单随客户端源码包提供；两包均附完整本机测试与旧版本失败复现记录，服务端另附 Linux 验证记录。

'''
    for prefix, manifest in ((args.refresh_prefix, refresh), (args.transfer_prefix, transfer), (args.duplex_prefix, diagnostic)):
        path = results / f'{prefix}-manifest.json'
        text += f"- 清单：`results/{path.name}`，{len(manifest['runs'])} 次运行，SHA-256 `{digest(path)}`。\n"
    text += f"- 共享探测基准源码 SHA-256：`{refresh['source_sha256']}`。\n"
    for variant, version in VERSIONS.items():
        text += f"- macOS 主程序 {version}：`{transfer['binaries'][variant]['sha256']}`。\n"
        text += f"- 探测基准 {version}：`{refresh['binaries'][variant]['sha256']}`。\n"
    for relative, packaged in (
        ('target/short-timeout-before.txt', 'BEFORE-SHORT-TIMEOUT.txt'),
        ('target/cache-refresh-before.txt', 'BEFORE-CACHE-REFRESH.txt'),
        ('target/tests-0.3.3.txt', 'NATIVE-VERIFICATION.txt'),
        ('target/linux-amd64-verification.txt', 'LINUX-VERIFICATION.txt'),
        ('target/nbfeyy-profile-verification.txt', 'PROFILE-VERIFICATION.txt'),
        ('target/interop-old-client.txt', 'INTEROP-OLD-CLIENT.txt'),
        ('target/interop-old-server.txt', 'INTEROP-OLD-SERVER.txt'),
    ):
        path = ROOT / relative
        if path.exists():
            text += f'- 包内验证记录 `{packaged}`：`{digest(path)}`。\n'
    output = ROOT / 'benchmarks/REFRESH_OPTIMIZATION.md'
    output.write_text(text)
    print(f'PASS: {len(refresh["runs"])} refresh runs, {len(transfer["runs"])} transfer runs, {len(diagnostic["runs"])} diagnostic runs, '
          f'{sum(map(len, groups.values()))} transfer metrics; report written to {output}')


if __name__ == '__main__':
    main()
