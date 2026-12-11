# Current channel matrix — 2026-12-11

Measured from source commit `09fe45c` (including the WebTransport fairness change). All channels use the same freshly built release executable. These source results are not performance claims for the published v0.7.0 archives.

Apple M1 Max, macOS arm64, 32 GiB RAM; four workers per tunnel process. No artificial delay, bandwidth cap or packet loss. All workloads run serially, rotating the channel order between the three primary rounds. Each sustained load window is 3 seconds. All invocations, including unsuccessful ones if any, are retained.

Executed 86 benchmark invocations: 85 succeeded, 1 failed. Binaries remained unchanged.

Incomplete aggregates are shown as `—`. Completed earlier workloads from a failed invocation and all individual runs remain in the raw evidence and JSON summary. An average of successful runs is not substituted for an incomplete case. Failures, if any, are listed with logs below.

## Reading the results

- Each primary cell is the median of three per-run metrics. P95 is the median of per-run P95s, not a percentile calculated from pooled samples. TCP-over-HTTP/2 proxy cases also have three runs, including two additional checks after the first matrix and Nginx functional tests. Other supplementary reverse, proxy and large-UDP cases have one run each. All samples and slow outliers are retained.
- TCP mixed load means 32 saturated download streams plus one sequential 64-byte echo stream. Each channel reaches its own achievable throughput; this is not a comparison at a fixed common offered bandwidth. Idle and stalled-reader echo workloads take 200 samples per run; mixed sample counts depend on response time.
- TCP throughput is decimal Mbps of business bytes, including drain time; duplex sums both directions. Echo probes start only within the nominal load window. Resource figures sum both tunnel processes and, in proxy cases, both Nginx processes. CPU excludes the benchmark generator and target. RSS is a post-workload snapshot, not peak memory.
- First/warm readiness is business connection readiness after control-session setup, not process startup. First readiness has one sample per run; warm readiness has ten. No readiness percentile is inferred from a single first-connection sample.
- UDP uses eight sources: 1024-byte packets at a total offered 20000 packets/s, batches up to 16, with 350 ms extra receive time. Large packets are 8192 bytes at 1000 packets/s, batch size 1, with 2 seconds extra receive time. Idle UDP probes use 64 bytes, with 200 measured samples after 20 warmups. Delivered throughput counts only load-window replies; received/missing and RTT include the extra receive window. Offered rate is not a capacity measurement.
- WS and HTTP/1.1 / HTTP/2 without TLS are plaintext. WSS and the +TLS variants are encrypted; WebTransport always uses HTTP/3 / QUIC with TLS. WebTransport uses native QUIC datagrams for small UDP messages and reliable streams for oversized messages. Other channels carry UDP messages on reliable streams.
- Proxy cases use two local Nginx 1.28.0 hops with URI rewriting. The client-facing HTTP/2 leg becomes HTTP/1.1 on Nginx upstream hops; TLS terminates at the outer proxy. WebTransport is excluded because this HTTP proxy fixture cannot carry it.
- Saturated HTTP/2 proxy runs exhibited multi-second stalls with only a few echo samples. Their reported P95 describes those sparse observations; it is not a statistically stable percentile. See the sample counts and individual runs, rather than treating this as a normal-latency guarantee. CPU is averaged over the full elapsed transfer/drain interval, including stalls.
- Reverse means an application connects to the server-side listener and reaches a client-side target. Direct TCP/UDP is a harness reference without tunnel processes; its resource counters are therefore omitted.
- Short loopback tests do not establish real WAN, Linux/Windows, Ingress, production-endpoint or long-duration performance. No random-loss or constrained-network measurements were added in this matrix. Earlier optimized WebTransport-only supplementary measurements remain in the linked report.

## TCP: local

Latency (lower is better):

| Channel | Idle 64 B P95 (ms) | Idle 16 KiB P95 (ms) | Mixed32 P95 (ms) | Stalled reader P95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Direct (no tunnel) | 0.161 | 0.106 | 43.991 | 0.173 |
| WS | 0.390 | 0.189 | 155.215 | 0.459 |
| WSS | 0.352 | 0.186 | 149.966 | 0.427 |
| HTTP/1.1 | 0.369 | 0.168 | 161.462 | 0.364 |
| HTTP/1.1 + TLS | 0.360 | 0.217 | 161.801 | 0.375 |
| HTTP/2 | 0.346 | 0.199 | 12.396 | 0.448 |
| HTTP/2 + TLS | 0.394 | 0.218 | 11.325 | 0.454 |
| WebTransport | 0.380 | 0.522 | 6.395 | 0.481 |

Throughput (higher is better):

| Channel | upload (Mbps) | download (Mbps) | duplex (Mbps) | mixed (Mbps) |
| --- | ---: | ---: | ---: | ---: |
| Direct (no tunnel) | 51753.2 | 43032.1 | 53129.6 | 27768.4 |
| WS | 18305.8 | 13208.1 | 17724.4 | 10033.1 |
| WSS | 11908.2 | 11824.3 | 12344.2 | 10190.5 |
| HTTP/1.1 | 14760.2 | 11199.8 | 13567.1 | 9376.0 |
| HTTP/1.1 + TLS | 9841.4 | 11878.9 | 15235.1 | 9609.9 |
| HTTP/2 | 15449.0 | 9488.8 | 9198.6 | 10466.3 |
| HTTP/2 + TLS | 14001.8 | 11645.5 | 12726.3 | 10260.0 |
| WebTransport | 996.0 | 1005.9 | 1279.3 | 1122.9 |

Resources during mixed32:

| Channel | CPU (cores) | RSS (MiB) |
| --- | ---: | ---: |
| WS | 1.46 | 46.5 |
| WSS | 2.28 | 52.5 |
| HTTP/1.1 | 1.80 | 113.3 |
| HTTP/1.1 + TLS | 2.44 | 122.0 |
| HTTP/2 | 3.10 | 116.5 |
| HTTP/2 + TLS | 3.98 | 96.0 |
| WebTransport | 2.58 | 53.1 |

| Channel | First ready (ms) | Warm ready P95 (ms) | Mixed samples min | Mixed samples max | Mixed P95 min (ms) | Mixed P95 max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Direct (no tunnel) | 0.575 | 0.291 | 75 | 117 | 39.435 | 46.583 |
| WS | 2.392 | 1.820 | 25 | 26 | 145.610 | 215.106 |
| WSS | 4.856 | 3.225 | 25 | 28 | 139.617 | 216.855 |
| HTTP/1.1 | 3.260 | 1.988 | 21 | 29 | 154.749 | 320.196 |
| HTTP/1.1 + TLS | 7.246 | 4.943 | 23 | 24 | 154.037 | 229.849 |
| HTTP/2 | 2.476 | 1.894 | 265 | 279 | 11.982 | 12.655 |
| HTTP/2 + TLS | 2.848 | 1.926 | 291 | 296 | 11.184 | 11.478 |
| WebTransport | 2.614 | 1.748 | 772 | 827 | 6.199 | 6.667 |

## TCP: reverse

Latency (lower is better):

| Channel | Idle 64 B P95 (ms) | Idle 16 KiB P95 (ms) | Mixed32 P95 (ms) |
| --- | ---: | ---: | ---: |
| WS | 0.331 | 0.175 | 154.719 |
| WSS | 0.428 | 0.179 | 158.036 |
| HTTP/1.1 | 0.360 | 0.187 | 160.036 |
| HTTP/1.1 + TLS | 0.340 | 0.216 | 233.639 |
| HTTP/2 | 0.411 | 0.228 | 17.686 |
| HTTP/2 + TLS | 0.367 | 0.226 | 26.245 |
| WebTransport | 0.382 | 0.506 | 6.983 |

Throughput (higher is better):

| Channel | download (Mbps) | mixed (Mbps) |
| --- | ---: | ---: |
| WS | 13050.7 | 10115.9 |
| WSS | 11225.0 | 9809.6 |
| HTTP/1.1 | 13656.4 | 8758.3 |
| HTTP/1.1 + TLS | 9822.3 | 9103.4 |
| HTTP/2 | 9038.3 | 12297.9 |
| HTTP/2 + TLS | 11383.2 | 10844.5 |
| WebTransport | 1071.3 | 1001.7 |

Resources during mixed32:

| Channel | CPU (cores) | RSS (MiB) |
| --- | ---: | ---: |
| WS | 1.42 | 46.8 |
| WSS | 2.27 | 53.4 |
| HTTP/1.1 | 1.90 | 93.7 |
| HTTP/1.1 + TLS | 2.59 | 117.8 |
| HTTP/2 | 2.67 | 143.7 |
| HTTP/2 + TLS | 3.28 | 114.1 |
| WebTransport | 2.41 | 34.4 |

| Channel | First ready (ms) | Warm ready P95 (ms) | Mixed samples min | Mixed samples max | Mixed P95 min (ms) | Mixed P95 max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| WS | 2.738 | 1.780 | 26 | 26 | 154.719 | 154.719 |
| WSS | 4.544 | 3.257 | 25 | 25 | 158.036 | 158.036 |
| HTTP/1.1 | 2.698 | 2.071 | 22 | 22 | 160.036 | 160.036 |
| HTTP/1.1 + TLS | 7.199 | 4.949 | 22 | 22 | 233.639 | 233.639 |
| HTTP/2 | 3.077 | 2.053 | 221 | 221 | 17.686 | 17.686 |
| HTTP/2 + TLS | 2.936 | 1.944 | 170 | 170 | 26.245 | 26.245 |
| WebTransport | 2.443 | 1.685 | 729 | 729 | 6.983 | 6.983 |

## TCP: nginx

Latency (lower is better):

| Channel | Idle 64 B P95 (ms) | Idle 16 KiB P95 (ms) | Mixed32 P95 (ms) |
| --- | ---: | ---: | ---: |
| WS | 0.566 | 0.269 | 367.844 |
| WSS | 0.518 | 0.300 | 295.046 |
| HTTP/1.1 | 0.544 | 0.333 | 410.484 |
| HTTP/1.1 + TLS | 0.374 | 0.456 | 247.442 |
| HTTP/2 | 0.545 | 0.296 | 18093.854 |
| HTTP/2 + TLS | 0.528 | 0.298 | — |

Throughput (higher is better):

| Channel | download (Mbps) | mixed (Mbps) |
| --- | ---: | ---: |
| WS | 6871.0 | 6064.0 |
| WSS | 8071.3 | 5903.7 |
| HTTP/1.1 | 6312.4 | 5520.0 |
| HTTP/1.1 + TLS | 7106.4 | 5920.6 |
| HTTP/2 | 6884.1 | 220.1 |
| HTTP/2 + TLS | 7550.4 | — |

Resources during mixed32:

| Channel | CPU (cores) | RSS (MiB) |
| --- | ---: | ---: |
| WS | 1.66 | 64.2 |
| WSS | 2.08 | 71.5 |
| HTTP/1.1 | 1.94 | 136.8 |
| HTTP/1.1 + TLS | 2.36 | 138.3 |
| HTTP/2 | 0.09 | 97.1 |
| HTTP/2 + TLS | — | — |

| Channel | First ready (ms) | Warm ready P95 (ms) | Mixed samples min | Mixed samples max | Mixed P95 min (ms) | Mixed P95 max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| WS | 3.215 | 2.242 | 16 | 16 | 367.844 | 367.844 |
| WSS | 3.085 | 2.526 | 17 | 17 | 295.046 | 295.046 |
| HTTP/1.1 | 3.725 | 2.732 | 16 | 16 | 410.484 | 410.484 |
| HTTP/1.1 + TLS | 3.437 | 3.741 | 17 | 17 | 247.442 | 247.442 |
| HTTP/2 | 3.473 | 2.389 | 3 | 3 | 8470.404 | 18171.718 |
| HTTP/2 + TLS | 3.733 | 2.504 | — | — | — | — |

## UDP: local, 1024 B

Latency:

| Channel | Idle P95 (ms) | Loaded P95 (ms) |
| --- | ---: | ---: |
| Direct (no tunnel) | 0.144 | 2.386 |
| WS | 0.321 | 4.791 |
| WSS | 0.379 | 4.733 |
| HTTP/1.1 | 0.363 | 4.836 |
| HTTP/1.1 + TLS | 0.330 | 4.851 |
| HTTP/2 | 0.353 | 4.679 |
| HTTP/2 + TLS | 0.345 | 4.573 |
| WebTransport | 0.376 | 4.341 |

Throughput:

| Channel | Delivered (Mbps) | Delivered (packets/s) |
| --- | ---: | ---: |
| Direct (no tunnel) | 163.9 | 20010.7 |
| WS | 163.6 | 19968.0 |
| WSS | 163.6 | 19974.0 |
| HTTP/1.1 | 163.9 | 20010.7 |
| HTTP/1.1 + TLS | 163.9 | 20010.7 |
| HTTP/2 | 163.6 | 19974.3 |
| HTTP/2 + TLS | 163.7 | 19978.3 |
| WebTransport | 163.9 | 20003.3 |

Delivery:

| Channel | Missing min (%) | Missing max (%) | Idle missing max (%) | Duplicates max |
| --- | ---: | ---: | ---: | ---: |
| Direct (no tunnel) | 0.000 | 0.000 | 0.000 | 0 |
| WS | 0.000 | 0.000 | 0.000 | 0 |
| WSS | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/1.1 | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/1.1 + TLS | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/2 | 0.000 | 0.030 | 0.000 | 0 |
| HTTP/2 + TLS | 0.000 | 0.000 | 0.000 | 0 |
| WebTransport | 0.000 | 0.000 | 0.000 | 0 |

## UDP: large, 8192 B

Latency:

| Channel | Idle P95 (ms) | Loaded P95 (ms) |
| --- | ---: | ---: |
| Direct (no tunnel) | 0.167 | 1.288 |
| WS | 0.347 | 4.694 |
| WSS | 0.359 | 4.851 |
| HTTP/1.1 | 0.382 | 5.171 |
| HTTP/1.1 + TLS | 0.376 | 6.157 |
| HTTP/2 | 0.392 | 6.241 |
| HTTP/2 + TLS | 0.347 | 5.617 |
| WebTransport | 0.396 | 4.307 |

Throughput:

| Channel | Delivered (Mbps) | Delivered (packets/s) |
| --- | ---: | ---: |
| Direct (no tunnel) | 65.5 | 1000.0 |
| WS | 65.5 | 1000.0 |
| WSS | 65.4 | 997.3 |
| HTTP/1.1 | 65.5 | 1000.0 |
| HTTP/1.1 + TLS | 65.5 | 1000.0 |
| HTTP/2 | 65.5 | 1000.0 |
| HTTP/2 + TLS | 65.5 | 1000.0 |
| WebTransport | 65.5 | 1000.0 |

Delivery:

| Channel | Missing min (%) | Missing max (%) | Idle missing max (%) | Duplicates max |
| --- | ---: | ---: | ---: | ---: |
| Direct (no tunnel) | 0.000 | 0.000 | 0.000 | 0 |
| WS | 0.000 | 0.000 | 0.000 | 0 |
| WSS | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/1.1 | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/1.1 + TLS | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/2 | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/2 + TLS | 0.000 | 0.000 | 0.000 | 0 |
| WebTransport | 0.000 | 0.000 | 0.000 | 0 |

## UDP: reverse, 1024 B

Latency:

| Channel | Idle P95 (ms) | Loaded P95 (ms) |
| --- | ---: | ---: |
| WS | 0.344 | 4.761 |
| WSS | 0.397 | 4.775 |
| HTTP/1.1 | 0.344 | 4.801 |
| HTTP/1.1 + TLS | 0.346 | 4.741 |
| HTTP/2 | 0.444 | 4.609 |
| HTTP/2 + TLS | 0.358 | 5.499 |
| WebTransport | 0.380 | 4.336 |

Throughput:

| Channel | Delivered (Mbps) | Delivered (packets/s) |
| --- | ---: | ---: |
| WS | 163.9 | 20003.7 |
| WSS | 163.7 | 19979.0 |
| HTTP/1.1 | 163.9 | 20010.7 |
| HTTP/1.1 + TLS | 163.6 | 19968.0 |
| HTTP/2 | 163.9 | 20010.7 |
| HTTP/2 + TLS | 163.8 | 19995.0 |
| WebTransport | 163.9 | 20006.3 |

Delivery:

| Channel | Missing min (%) | Missing max (%) | Idle missing max (%) | Duplicates max |
| --- | ---: | ---: | ---: | ---: |
| WS | 0.035 | 0.035 | 0.000 | 0 |
| WSS | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/1.1 | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/1.1 + TLS | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/2 | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/2 + TLS | 0.020 | 0.020 | 0.000 | 0 |
| WebTransport | 0.000 | 0.000 | 0.000 | 0 |

## UDP: nginx, 1024 B

Latency:

| Channel | Idle P95 (ms) | Loaded P95 (ms) |
| --- | ---: | ---: |
| WS | 0.535 | 7.277 |
| WSS | 0.544 | 6.511 |
| HTTP/1.1 | 0.485 | 7.113 |
| HTTP/1.1 + TLS | 0.371 | 3.075 |
| HTTP/2 | 0.520 | 7.156 |
| HTTP/2 + TLS | 0.512 | 6.569 |

Throughput:

| Channel | Delivered (Mbps) | Delivered (packets/s) |
| --- | ---: | ---: |
| WS | 163.9 | 20009.3 |
| WSS | 163.9 | 20005.3 |
| HTTP/1.1 | 163.9 | 20010.7 |
| HTTP/1.1 + TLS | 163.9 | 20010.7 |
| HTTP/2 | 163.9 | 20010.7 |
| HTTP/2 + TLS | 163.9 | 20003.7 |

Delivery:

| Channel | Missing min (%) | Missing max (%) | Idle missing max (%) | Duplicates max |
| --- | ---: | ---: | ---: | ---: |
| WS | 0.000 | 0.000 | 0.000 | 0 |
| WSS | 0.027 | 0.027 | 0.000 | 0 |
| HTTP/1.1 | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/1.1 + TLS | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/2 | 0.000 | 0.000 | 0.000 | 0 |
| HTTP/2 + TLS | 0.000 | 0.000 | 0.000 | 0 |

## Functional validation

All three real-Nginx regression tests passed after the initial matrix: path rewriting/TLS/half-close, idle heartbeats/proxy restart, and UDP HTTP fallback. These are additional to the previously recorded release regression; no runtime source changes were made for this measurement task.

[Nginx validation log](nginx-validation.log) · [Validation command and status](nginx-validation.json)

## Evidence and reproduction

[Commands and exit statuses](commands.jsonl) · [Build, environment and hashes](environment.json) · [Completion](completion.json) · [All runs and numeric summary](summary.json)

Failed invocation: [tcp-nginx-https2-r2.log](tcp-nginx-https2-r2.log), exit 1.

Each command has a matching `.log` and `.csv` / `.json`. Tunnel client/server logs share its prefix. Filenames contain the round number; the CSV `repeat` column is zero because each invocation runs once. Temporary keys are benchmark fixtures only. Nginx fixture configs and proxy logs live in temporary directories and are not retained.

```sh
cargo build --release --locked --bin tcpudp-http-tunnel --example perf --example udp_perf
python3 benchmarks/run_channel_matrix.py --output /tmp/new-channel-matrix --nginx /path/to/nginx
python3 benchmarks/summarize_channel_matrix.py /tmp/new-channel-matrix
```

The output directory must not exist. Omit `--nginx` to skip proxy cases. The resource sampler and environment capture target macOS; port those before using this script on another operating system.

[Prior optimized WebTransport supplementary evidence](../webtransport-fairness-20261211/README.md)
