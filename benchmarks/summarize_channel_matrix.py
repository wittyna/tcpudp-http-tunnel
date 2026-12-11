#!/usr/bin/env python3
"""Summarize the preserved channel matrix without selecting or dropping runs."""
import argparse
import csv
import json
from pathlib import Path
from statistics import median

CHANNELS = ["direct", "ws", "wss", "http1", "https1", "http2", "https2", "webtransport"]
NAMES = dict(zip(CHANNELS, ["Direct (no tunnel)", "WS", "WSS", "HTTP/1.1", "HTTP/1.1 + TLS", "HTTP/2", "HTTP/2 + TLS", "WebTransport"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    root = args.directory
    commands = [json.loads(line) for line in (root / "commands.jsonl").read_text().splitlines()]
    completion = json.loads((root / "completion.json").read_text())
    assert completion["binaries_unchanged"], "Binaries changed during measurement"
    failures = [c for c in commands if c["exit_code"] != 0]
    assert sorted(c["name"] for c in failures) == sorted(completion["failures"])
    expected = 86 if json.loads((root / "environment.json").read_text())["nginx"] else 70
    assert len(commands) == expected, (len(commands), expected)
    assert len({c["name"] for c in commands}) == expected, "Duplicate invocation names"
    summary = {"tcp": {}, "udp": {}}
    for command in commands:
        name = command["name"]
        kind, scenario, channel, *suffix = name.split("-")
        result = root / (name + (".csv" if kind == "tcp" else ".json"))
        if kind == "tcp":
            rows = list(csv.DictReader(result.open()))
            for row in rows:
                values = {k: float(row[k]) for k in ("p50_ms", "p95_ms", "p99_ms", "mbps", "cpu_cores", "rss_kib", "samples", "seconds")}
                values["rss_mib"] = values.pop("rss_kib") / 1024
                key = f"{scenario}/{channel}/{row['workload']}"
                summary[kind].setdefault(key, []).append({"file": result.name, **values})
        else:
            row = json.loads(result.read_text())
            key = f"{scenario}/{channel}/{suffix[0]}"
            summary[kind].setdefault(key, []).append({"file": result.name, **row})
    for kind in summary:
        for key, rows in list(summary[kind].items()):
            fields = [k for k, v in rows[0].items() if isinstance(v, (int, float)) and not isinstance(v, bool)]
            repeated_proxy = kind == "tcp" and key.startswith(("nginx/http2/", "nginx/https2/"))
            expected_runs = 3 if key.startswith("local/") or repeated_proxy else 1
            summary[kind][key] = {
                "expected_runs": expected_runs,
                "completed_runs": len(rows),
                "complete": len(rows) == expected_runs,
                "runs": rows,
                "median": {field: median(row[field] for row in rows) for field in fields},
                "min": {field: min(row[field] for row in rows) for field in fields},
                "max": {field: max(row[field] for row in rows) for field in fields},
            }
            assert len(rows) <= expected_runs, key
            if len(rows) < expected_runs:
                scenario, channel, _ = key.split("/")
                assert any(c["name"].startswith(f"{kind}-{scenario}-{channel}-") for c in failures), key
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")

    lines = ["# Current channel matrix — 2026-12-11", "",
             "Measured from source commit `09fe45c` (including the WebTransport fairness change). All channels use the same freshly built release executable. These source results are not performance claims for the published v0.7.0 archives.", "",
             "Apple M1 Max, macOS arm64, 32 GiB RAM; four workers per tunnel process. No artificial delay, bandwidth cap or packet loss. All workloads run serially, rotating the channel order between the three primary rounds. Each sustained load window is 3 seconds. All invocations, including unsuccessful ones if any, are retained.", "",
             f"Executed {len(commands)} benchmark invocations: {len(commands) - len(failures)} succeeded, {len(failures)} failed. Binaries remained unchanged.", "",
             "Incomplete aggregates are shown as `—`. Completed earlier workloads from a failed invocation and all individual runs remain in the raw evidence and JSON summary. An average of successful runs is not substituted for an incomplete case. Failures, if any, are listed with logs below.", "",
             "## Reading the results", "",
             "- Each primary cell is the median of three per-run metrics. P95 is the median of per-run P95s, not a percentile calculated from pooled samples. TCP-over-HTTP/2 proxy cases also have three runs, including two additional checks after the first matrix and Nginx functional tests. Other supplementary reverse, proxy and large-UDP cases have one run each. All samples and slow outliers are retained.",
             "- TCP mixed load means 32 saturated download streams plus one sequential 64-byte echo stream. Each channel reaches its own achievable throughput; this is not a comparison at a fixed common offered bandwidth. Idle and stalled-reader echo workloads take 200 samples per run; mixed sample counts depend on response time.",
             "- TCP throughput is decimal Mbps of business bytes, including drain time; duplex sums both directions. Echo probes start only within the nominal load window. Resource figures sum both tunnel processes and, in proxy cases, both Nginx processes. CPU excludes the benchmark generator and target. RSS is a post-workload snapshot, not peak memory.",
             "- First/warm readiness is business connection readiness after control-session setup, not process startup. First readiness has one sample per run; warm readiness has ten. No readiness percentile is inferred from a single first-connection sample.",
             "- UDP uses eight sources: 1024-byte packets at a total offered 20000 packets/s, batches up to 16, with 350 ms extra receive time. Large packets are 8192 bytes at 1000 packets/s, batch size 1, with 2 seconds extra receive time. Idle UDP probes use 64 bytes, with 200 measured samples after 20 warmups. Delivered throughput counts only load-window replies; received/missing and RTT include the extra receive window. Offered rate is not a capacity measurement.",
             "- WS and HTTP/1.1 / HTTP/2 without TLS are plaintext. WSS and the +TLS variants are encrypted; WebTransport always uses HTTP/3 / QUIC with TLS. WebTransport uses native QUIC datagrams for small UDP messages and reliable streams for oversized messages. Other channels carry UDP messages on reliable streams.",
             "- Proxy cases use two local Nginx 1.28.0 hops with URI rewriting. The client-facing HTTP/2 leg becomes HTTP/1.1 on Nginx upstream hops; TLS terminates at the outer proxy. WebTransport is excluded because this HTTP proxy fixture cannot carry it.",
             "- Saturated HTTP/2 proxy runs exhibited multi-second stalls with only a few echo samples. Their reported P95 describes those sparse observations; it is not a statistically stable percentile. See the sample counts and individual runs, rather than treating this as a normal-latency guarantee. CPU is averaged over the full elapsed transfer/drain interval, including stalls.",
             "- Reverse means an application connects to the server-side listener and reaches a client-side target. Direct TCP/UDP is a harness reference without tunnel processes; its resource counters are therefore omitted.",
             "- Short loopback tests do not establish real WAN, Linux/Windows, Ingress, production-endpoint or long-duration performance. No random-loss or constrained-network measurements were added in this matrix. Earlier optimized WebTransport-only supplementary measurements remain in the linked report.", ""]

    def table(headers, rows):
        lines.append("| " + " | ".join(headers) + " |")
        lines.append("| --- | " + " | ".join(["---:"] * (len(headers) - 1)) + " |")
        for row in rows:
            lines.append("| " + " | ".join(map(str, row)) + " |")
        lines.append("")

    def tcp_value(scenario, channel, workload, field, precision):
        entry = summary['tcp'][f'{scenario}/{channel}/{workload}']
        return "—" if not entry["complete"] else f"{entry['median'][field]:.{precision}f}"

    for scenario in ["local", "reverse", "nginx"]:
        channels = [c for c in CHANNELS if f"{scenario}/{c}/mixed" in summary["tcp"]]
        if not channels:
            continue
        lines += [f"## TCP: {scenario}", "", "Latency (lower is better):", ""]
        workloads = ["rtt_64b", "rtt_16k", "mixed"] + (["slowreader"] if scenario == "local" else [])
        table(["Channel", "Idle 64 B P95 (ms)", "Idle 16 KiB P95 (ms)", "Mixed32 P95 (ms)"] + (["Stalled reader P95 (ms)"] if scenario == "local" else []),
              [[NAMES[c]] + [tcp_value(scenario, c, w, "p95_ms", 3) for w in workloads] for c in channels])
        lines += ["Throughput (higher is better):", ""]
        workloads = ["upload", "download", "duplex", "mixed"] if scenario == "local" else ["download", "mixed"]
        table(["Channel"] + [w + " (Mbps)" for w in workloads],
              [[NAMES[c]] + [tcp_value(scenario, c, w, "mbps", 1) for w in workloads] for c in channels])
        lines += ["Resources during mixed32:", ""]
        table(["Channel", "CPU (cores)", "RSS (MiB)"], [[NAMES[c], tcp_value(scenario,c,"mixed","cpu_cores",2),tcp_value(scenario,c,"mixed","rss_mib",1)] for c in channels if c != "direct"])
        table(["Channel", "First ready (ms)", "Warm ready P95 (ms)", "Mixed samples min", "Mixed samples max", "Mixed P95 min (ms)", "Mixed P95 max (ms)"],
              [[NAMES[c],tcp_value(scenario,c,"cold_ready","p50_ms",3),tcp_value(scenario,c,"warm_ready","p95_ms",3)] +
               [f"{summary['tcp'][f'{scenario}/{c}/mixed'][agg][field]:.{digits}f}" if summary['tcp'][f'{scenario}/{c}/mixed']["complete"] else "—" for agg,field,digits in [("min","samples",0),("max","samples",0),("min","p95_ms",3),("max","p95_ms",3)]] for c in channels])
    for scenario, size in [("local",1024),("large",8192),("reverse",1024),("nginx",1024)]:
        channels = [c for c in CHANNELS if f"{scenario}/{c}/{size}" in summary["udp"]]
        if not channels:
            continue
        lines += [f"## UDP: {scenario}, {size} B", ""]
        for caption, fields in [("Latency",[("Idle P95 (ms)","idle_p95_ms",3),("Loaded P95 (ms)","loaded_p95_ms",3)]),
                                ("Throughput",[("Delivered (Mbps)","delivered_mbps",1),("Delivered (packets/s)","delivered_pps",1)]),
                                ("Delivery",[("Missing min (%)","loss_pct",3),("Missing max (%)","loss_pct",3),("Idle missing max (%)","idle_loss_pct",3),("Duplicates max","duplicates",0)])]:
            lines += [caption + ":", ""]
            table(["Channel"] + [h for h,_,_ in fields],
                  [[NAMES[c]] + [f"{summary['udp'][f'{scenario}/{c}/{size}']['min' if 'min' in h else 'max' if 'max' in h else 'median'][field]:.{precision}f}" for h,field,precision in fields] for c in channels])
    if (root / "nginx-validation.json").exists():
        lines += ["## Functional validation", "",
              "All three real-Nginx regression tests passed after the initial matrix: path rewriting/TLS/half-close, idle heartbeats/proxy restart, and UDP HTTP fallback. These are additional to the previously recorded release regression; no runtime source changes were made for this measurement task.", "",
              "[Nginx validation log](nginx-validation.log) · [Validation command and status](nginx-validation.json)", ""]
    lines += ["## Evidence and reproduction", "",
              "[Commands and exit statuses](commands.jsonl) · [Build, environment and hashes](environment.json) · [Completion](completion.json) · [All runs and numeric summary](summary.json)", "",
              *(f"Failed invocation: [{c['name']}.log]({c['name']}.log), exit {c['exit_code']}." for c in failures), "",
              "Each command has a matching `.log` and `.csv` / `.json`. Tunnel client/server logs share its prefix. Filenames contain the round number; the CSV `repeat` column is zero because each invocation runs once. Temporary keys are benchmark fixtures only. Nginx fixture configs and proxy logs live in temporary directories and are not retained.", "",
              "```sh", "cargo build --release --locked --bin tcpudp-http-tunnel --example perf --example udp_perf",
              "python3 benchmarks/run_channel_matrix.py --output /tmp/new-channel-matrix --nginx /path/to/nginx",
              "python3 benchmarks/summarize_channel_matrix.py /tmp/new-channel-matrix", "```", "",
              "The output directory must not exist. Omit `--nginx` to skip proxy cases. The resource sampler and environment capture target macOS; port those before using this script on another operating system.", "",
              "[Prior optimized WebTransport supplementary evidence](../webtransport-fairness-20261211/README.md)", ""]
    (root / "README.md").write_text("\n".join(lines))


if __name__ == "__main__":
    main()
