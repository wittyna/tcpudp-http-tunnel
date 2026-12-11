# tcpudp-http-tunnel

[简体中文](README.md) · **English** · [日本語](README.ja.md) · [Español](README.es.md)

**Forward TCP / UDP services through HTTP tunnels.**

Written in Rust. One executable runs multiple client and server instances in a single process. Both ends can listen on ports and access services on the other end.

[**Download**](https://github.com/wittyna/tcpudp-http-tunnel/releases/latest): Linux amd64 / arm64 · macOS arm64 · Windows amd64. Every package supports client, server, and mixed operation.

<p align="center">
  <a href="docs/assets/tunnel-overview.en.svg">
    <img src="docs/assets/tunnel-overview.en.svg" width="100%" alt="Bidirectional forwarding: the client opens the tunnel; both ends access peer TCP/UDP services over WebSocket, WebTransport, HTTP/2, or HTTP/1.1.">
  </a>
</p>

| Feature | Support |
| --- | --- |
| Bidirectional forwarding | Multiple TCP / UDP ports; TCP full duplex and half-close; UDP datagram boundaries and replies |
| Automatic protocol selection | **WS / WSS** → WebTransport (HTTPS) → HTTP/2 → HTTP/1.1 |
| Proxies and authentication | HTTPS, shared keys, Nginx / Ingress, and path rewriting through multiple proxies |
| Single-process operation | YAML configuration, multiple roles, heartbeats, reconnection, and manual reload |

## Quick start

**1. Download, extract, and generate a key**

Choose your platform on the [Releases page](https://github.com/wittyna/tcpudp-http-tunnel/releases/latest). Each archive contains only `tcpudp-http-tunnel` (`.exe` on Windows). Rust is not required. Create your own configuration; examples are available in this repository.

Run these commands in the extraction directory on **Linux / macOS**. For Windows, expand the PowerShell commands below.

```sh
(umask 077; ./tcpudp-http-tunnel --generate-key > tunnel.key)
```

<details>
<summary>Windows (PowerShell)</summary>

```powershell
.\tcpudp-http-tunnel.exe --generate-key | Set-Content -Encoding ascii .\tunnel.key
```

</details>

**2. Create `config.yml`**

This local example starts two instances in one process and forwards `127.0.0.1:10022` to an existing SSH service at `127.0.0.1:22` on the same machine:

```yaml
instances:
  server:
    mode: server
    listen: "127.0.0.1:8080"
    auth_key_file: tunnel.key
    targets:
      ssh:
        address: "127.0.0.1:22"

  client:
    mode: client
    server: "http://127.0.0.1:8080/tunnel"
    auth_key_file: tunnel.key
    forwards:
      - listen: "127.0.0.1:10022"
        target: ssh
```

**3. Check and start**

```sh
./tcpudp-http-tunnel --config config.yml --check
./tcpudp-http-tunnel --config config.yml
```

<details>
<summary>Windows (PowerShell)</summary>

```powershell
.\tcpudp-http-tunnel.exe --config config.yml --check
.\tcpudp-http-tunnel.exe --config config.yml
```

</details>

Once the log shows `authenticated ... routes ready`, connect from another terminal:

```sh
ssh -p 10022 your-user@127.0.0.1
```

To deploy on two machines, put each instance in its own machine's configuration, use the same key, and adjust the server's listening address and the client's URL. Use **HTTPS** over public networks; Nginx can terminate TLS. Both ends use the same program.

## Configuration

- **`mode`** only determines who opens the tunnel: `client` initiates it, and `server` accepts it.
- **`forwards`** listens locally; its `target` refers to a name in the **peer's** `targets`. **`targets`** declares local services the peer may access. Both roles can configure both fields.
- **TCP is the default; UDP is explicit**: add `protocol: udp` to the matching `forwards` and `targets` entries. WebTransport can carry native UDP datagrams; other modes use reliable streams.
- **`instances` supports multiple instances** of either role in one process. Each server instance accepts one active client; use multiple server instances for multiple clients.
- **Choose one key setting**: `auth_key_file` or `auth_key`. File paths are relative to the YAML file's directory. Both ends must use the same key.

`tunnel_protocol` defaults to `auto`. Set `websocket`, `webtransport`, `http2`, or `http1` to use a fixed protocol. Client URLs may contain a path; after proxy rewriting, it must match the server's `path` (default: `/tunnel`).

To use **WebTransport**, set `tunnel_protocol: webtransport` on both ends, use an `https://` client URL, and configure TLS plus an open UDP port on the server. Ordinary Nginx HTTP proxying cannot forward it directly; see [WebTransport deployment](deploy/WEBTRANSPORT.md). The default `auto` mode still prefers WebSocket. A WebTransport probe timeout permits fallback; explicit rejection or authentication/TLS errors stop it.

## Reload configuration

After saving changes, **trigger reload manually**. On Linux / macOS:

```sh
kill -HUP <PID>
# If installed as a systemd service:
sudo systemctl reload tcpudp-http-tunnel
```

On Windows, press **Ctrl+Break** in the program's console to reload, or **Ctrl+C** to exit.

A failed reload keeps the previous service configuration. A successful reload restarts only changed instances and disconnects their existing sessions. Key and certificate changes also require reload; check the logs for the result. After a network interruption, the client reconnects, but applications must reestablish existing TCP connections.

## Performance and tests

**2026-12-11 · Apple M1 Max / macOS arm64 · release builds.** Both tunnel endpoints and the target ran on the same machine, with 4 worker threads per tunnel process. The table below compares **TCP traffic over WebTransport (HTTP/3 / QUIC, including TLS)** across three interleaved A/B runs, without Nginx. `mixed32` means **32 continuous download connections plus one 64 B echo connection**.

**Version scope:** the baseline is `v0.7.0` (`37fd919`); the optimized version is the `active16` implementation in the current source, not yet released. Published `v0.7.0` downloads do not yet include this optimization. `auto` still prefers WS/WSS, so these results do not describe the performance of the default mode.

| Scenario / metric | Before | After |
| --- | ---: | ---: |
| Idle 64 B round-trip P95 | 0.367 ms | 0.227 ms |
| Single-connection download | 920.321 Mbps | 927.850 Mbps |
| Single-connection full duplex, both directions combined | 1220.543 Mbps | 1220.543 Mbps |
| mixed32 download throughput | 1065.913 Mbps | 1065.363 Mbps |
| mixed32 small-message round-trip P95 | 100.831 ms | **6.770 ms** |
| mixed32 CPU / RSS | 2.530 cores / 53744 KiB | 2.648 cores / 50800 KiB |

**Reading the results:** P95 means that approximately 95% of measured requests in a run took no longer than that value. Summaries across runs use the median of each run's metric. Mbps measures application payload throughput. CPU and RSS are summed across both tunnel processes; RSS is a snapshot after the load, not peak memory. Echo requests wait for each reply before sending the next request; this is not a fixed-request-rate load test. Throughput includes drain time, while small-message probes are initiated only during the nominal load window.

<details>
<summary>TCP: connection setup, idle latency, full load, slow readers, and protocol comparisons</summary>

The current WT comparison uses 3 runs per scenario. Downloads, full-duplex transfers, and mixed32 each have a nominal 5-second load window. Idle and slow-reader tests each collect 200 samples; warm connection readiness collects 10 samples and cold readiness 1 sample per run. Readiness means the application connection is usable, not that the process has started; the control session is already established.

| Current WT scenario | Before | After |
| --- | ---: | ---: |
| Cold connection readiness, elapsed time | 2.271 ms | 1.730 ms |
| Warm connection readiness, P50 / P95 | 1.751 / 1.989 ms | 1.669 / 1.815 ms |
| Idle 16 KiB RTT P95 | 0.692 ms | 0.615 ms |
| Small-message RTT P95 while another connection stops reading | 0.294 ms | 0.338 ms |
| mixed32 RTT P50 / P99 | 24.285 / 180.998 ms | 3.657 / 8.494 ms |

The median mixed32 P95 fell by **93.3%**, while CPU usage increased by **4.7%**. Median throughput was similar, but the third run lost **7.6%**; the slow-reader scenario's P95 increased by 0.044 ms, and single-connection download RSS increased by 4.1%. Every run and its resource measurements are retained in the [current report](docs/WEBTRANSPORT-FAIRNESS.md) and [raw results](benchmarks/results/webtransport-fairness-20261211/README.md).

**The protocol comparison comes from an earlier batch on the same day, using TLS over direct loopback connections, without the current scheduling optimization.** Those measurements used a development working tree before the v0.7.0 release, not a single frozen release package. Each scenario ran 3 times, with a nominal 2-second sustained load window and 80 samples for idle and slow-reader tests. WSS / HTTP/2 were not retested after the current WT changes, so these results must not be combined with the table above into one ranking.

| TCP traffic scenario | WebTransport | WSS | HTTP/2 + TLS |
| --- | ---: | ---: | ---: |
| Idle 64 B RTT P95, ms | 0.362 | 0.336 | 0.315 |
| Idle 16 KiB RTT P95, ms | 0.566 | 0.167 | 0.272 |
| Single-connection upload, Mbps | 1066.838 | 12291.230 | 14199.074 |
| Single-connection download, Mbps | 999.378 | 11898.140 | 11914.165 |
| Single-connection full duplex, combined Mbps | 1284.461 | 12512.115 | 12940.125 |
| 32-connection download, Mbps | 1145.086 | 10392.983 | 10559.301 |
| mixed32 download, Mbps | 1130.324 | 10149.466 | 10447.282 |
| mixed32 RTT P95, ms | 99.678 | 219.111 | 11.437 |
| mixed32 CPU, cores | 2.474 | 2.227 | 3.889 |
| mixed32 RSS, MiB | 52.19 | 55.55 | 100.95 |
| Small-message RTT P95 with a slow reader present, ms | 0.625 | 0.658 | 0.490 |

Bulk throughput on this machine was substantially lower for WT than for WSS / HTTP/2. This is not a universal bandwidth limit of the protocol. The [protocol comparison report](docs/WEBTRANSPORT-PERFORMANCE.md) includes raw CSV files, sample counts, and reproduction commands.

</details>

<details>
<summary>Concurrency, reverse forwarding, bandwidth limits, high latency, and random packet loss</summary>

All results below are for **TCP over WT**, with **1 run per version per scenario** in the current comparison. `mixedN` means N download connections plus one 64 B echo connection. In reverse forwarding, the application connects to the server's listening port and accesses a target on the client. The 128-connection and bandwidth-limited scenarios have nominal 3-second load windows; the reverse scenario uses 5 seconds.

| Scenario | Throughput Mbps: before → after | Small-message RTT P95 ms: before → after |
| --- | ---: | ---: |
| mixed128 | 938.334 → 922.992 | 282.555 → 45.288 |
| Reverse mixed32 | 970.506 → 966.625 | 108.679 → 7.329 |
| Simulated +200 ms RTT / 100 Mbps, single-connection download | 52.162 → 49.832 | — |
| Same bandwidth-limited model, mixed8 | 90.478 → 89.943 | 680.101 → 575.910 |

Throughput fell in all four scenarios. Small-message sample counts were 24 → 170 for mixed128, only 8 → 9 for bandwidth-limited mixed8, and 141 → 1156 for reverse mixed32. P95 values from so few samples are observations only. Actual transfer and drain time for bandwidth-limited mixed8 was 7.359 → 6.412 seconds. See the [current report](docs/WEBTRANSPORT-FAIRNESS.md).

The earlier batch also tested **128 download connections without an echo probe**, with 3 runs and a nominal 2-second load window. Median throughput was **1073.857 Mbps**, and median actual transfer and drain time was **5.297 seconds**. There is no comparison with the current optimized candidate for this scenario.

**Random-loss results come from the earlier batch and were not retested in the current round.** A user-space UDP relay simulated +40 ms RTT / 100 Mbps / 1% random packet loss in each direction for WT. Each scenario ran once, with a nominal 1.5-second load window:

| TCP-over-WT scenario | Download Mbps | Actual transfer and drain time | Small-message RTT P95 |
| --- | ---: | ---: | ---: |
| Single-connection download | 2.962 | 12.568 s | — |
| mixed4 | 2.941 | 36.897 s | 1157.092 ms, only 4 samples |

These simulations are not a real WAN. Queues and local sockets may drop additional packets, so the configured 1% is not the final effective loss rate. The optimization has not been shown to solve performance problems on lossy networks. Full results are in the [impaired-link report](docs/WEBTRANSPORT-PERFORMANCE.md).

</details>

<details>
<summary>UDP: protocol comparisons, large datagrams, send pacing, and packet loss</summary>

Here, **UDP is the application protocol before forwarding**. WT uses QUIC Datagram when a message fits the negotiated limit and falls back to a reliable stream for larger messages. WSS / HTTP/2 carry UDP over reliable streams. Reliability within the tunnel does not guarantee loss-free UDP delivery from end to end.

**Earlier same-day matrix:** these measurements also used the development working tree before v0.7.0, not one frozen release package. Each scenario used 8 sources, a 3-second load window, 3 runs, batches of up to 16 packets, and an additional 350 ms receive window. pps is the aggregate send rate across all sources. Throughput counts replies received during the load window only; the missing-packet rate also includes the extra receive window, and RTT samples include replies received during that window. No run recorded duplicate packets.

| Scenario | Datagram B / pps | Reply throughput Mbps | Missing packets | Loaded RTT P95, ms |
| --- | ---: | ---: | ---: | ---: |
| Direct UDP | 1024 / 20000 | 163.927 | 0% | 2.538 |
| WT | 1024 / 20000 | 163.870 | 0% | 4.399 |
| WSS | 1024 / 20000 | 163.668 | 0% | 4.690 |
| HTTP/2 + TLS | 1024 / 20000 | 163.630 | 0% | 4.591 |
| Reverse WT | 1024 / 20000 | 163.753 | 0% | 4.200 |
| WT, large datagrams over the reliable-stream fallback | 8192 / 1000 | 63.657 | 5.143% | 24.511 |
| WT, +40 ms RTT / 100 Mbps / 1% random loss per direction | 1024 / 2000 | 2.021 | 85.721% | 783.074 |

**One-packet-at-a-time retest:** still 8 sources and a 3-second load window, but with 1 packet per batch and an extra 2-second receive window, repeated twice per scenario. Both conditions changed, so improvements cannot be attributed to pacing alone.

| Scenario | Datagram B / pps | Reply throughput Mbps | Missing packets | Loaded RTT P95, ms |
| --- | ---: | ---: | ---: | ---: |
| Direct UDP | 8192 / 1000 | 65.536 | 0% | 0.943 |
| WT, large datagrams over the reliable-stream fallback | 8192 / 1000 | 65.536 | 0% | 3.911 |
| WT, same loss model | 1024 / 200 | 1.576 | 2.500% | 141.527 |
| WT, same loss model | 1024 / 2000 | 2.145 | 78.725% | 1938.416 |

Severe queueing and packet loss remained at high send rates. These measurements predate the current optimization; see the [UDP report and raw records](docs/WEBTRANSPORT-PERFORMANCE.md).

**Checks after the current optimization:** in a single 1024 B / 20000 pps check, the missing-packet rate was 2.576% → 0%. A single 8192 B / 1000 pps check received every packet on both versions, but P95 was 2.815 → 31.824 ms. Large datagrams were then retested in three interleaved A/B rounds, each lasting 3 seconds with 8 sources, 1 packet per batch, and an extra 2-second receive window:

| 8192 B / 1000 pps, local WT | Before | After |
| --- | ---: | ---: |
| RTT P95 for the three runs, ms | 6.489 / 74.468 / 1.846 | 7.710 / 2.145 / 2.349 |
| Median RTT P95, ms | 6.489 | 2.349 |
| Reply throughput in every run | 65.536 Mbps | 65.536 Mbps |
| Total received / sent across three runs | 9000 / 9000 | 9000 / 9000 |

None of the six runs recorded duplicate packets. The retest did not reproduce a consistent regression, but it does not establish a stable improvement in UDP latency. The initial anomalies and every retest are retained in the [current report](docs/WEBTRANSPORT-FAIRNESS.md).

</details>

<details>
<summary>HTTP/1.1 and multiple Nginx layers: historical measurements, not current retests</summary>

These are **separate measurements of older versions**. They document deployment scenarios that were tested, not a performance ranking for the current version. All used an Apple M1 Max / macOS, with medians from 3 runs per scenario; each of the two real Nginx layers used 1 worker. The 40 ms / 1 Gbps condition is a user-space traffic-shaping model and does not simulate real TCP congestion control or packet loss.

| Measured version / date | TCP tunnel protocol and path | Upload Mbps | Download Mbps | Idle 64 B RTT P95, ms |
| --- | --- | ---: | ---: | ---: |
| v0.2 / 12-04 | HTTP/1.1, direct | 13627.45 | 7998.05 | 0.40 |
| v0.2 / 12-04 | HTTP/1.1 + TLS, direct | 9436.16 | 10981.20 | 0.41 |
| v0.2 / 12-04 | HTTP/1.1, two Nginx layers | 6268.89 | 4620.11 | 0.48 |
| v0.2 / 12-04 | HTTP/1.1 + TLS, two Nginx layers | 6119.60 | 4900.61 | 0.47 |
| v0.2 / 12-04 | HTTP/1.1 + TLS, two Nginx layers + 40 ms / 1 Gbps | 971.00 | 973.11 | 52.50 |
| v0.3.0 / 12-07 | WSS, two Nginx layers | 7976.83 | 7862.84 | 0.42 |
| v0.3.0 / 12-07 | HTTP/2 + TLS, two Nginx layers | 8631.30 | 6739.19 | 0.41 |
| v0.3.0 / 12-07 | WSS, two Nginx layers + 40 ms / 1 Gbps | 972.15 | 974.13 | 50.70 |
| v0.3.0 / 12-07 | HTTP/2 + TLS, two Nginx layers + 40 ms / 1 Gbps | 971.30 | 970.09 | 52.43 |

All dates are in 2026. The incoming protocol differs from Nginx's upstream protocol: WSS uses HTTP/1.1 Upgrade here, while an HTTP/2 connection at the edge becomes HTTP/1.1 upstream. These ordinary HTTP reverse-proxy tests did not include WT. Full durations, loaded latency, reverse-forwarding results, and raw data are in the [HTTP/1.1 / HTTP/2 report](benchmarks/UNIFIED_REPORT.md) and [WSS / HTTP/2 proxy report](benchmarks/WS_REPORT.md).

</details>

<details>
<summary>Functional regression tests, proxy coverage, and test limits</summary>

Local release-mode regression tests after the current optimization: **148 passed, 0 failed, 3 ignored**. Clippy with warnings treated as errors, formatting checks, and the release build also passed. See the [full log](benchmarks/results/webtransport-fairness-20261211/validation-1.log) and [command records](benchmarks/results/webtransport-fairness-20261211/validation-commands.json).

| Scenario | Verification result |
| --- | --- |
| WS/WSS, HTTP/HTTPS × HTTP/1.1 / HTTP/2, WT | Bidirectional TCP, concurrency, multiple ports, binary transfer, and half-close passed |
| Mixed UDP / TCP | Datagram boundaries, multiple sources, reverse forwarding, protocol-mismatch rejection, and reconnection passed |
| Configuration and authentication | YAML validation, key and certificate rotation, and retaining the running service after invalid configuration passed |
| Manual reload | Saving alone does not apply changes; SIGHUP restarts only changed instances and preserves connections in unchanged instances |
| WT write scheduling | Retrying a cancelled write does not lose or duplicate bytes; large and small streams both progress on a single thread |
| Real Nginx path rewriting, idle timeouts and restart, UDP through two proxies | All 3 tests were ignored in this round, not counted as passed; see the earlier reports below |

Earlier Nginx tests cover two layers of path rewriting, **a 2-second proxy timeout / 1-second heartbeat / 7 seconds of application inactivity**, delayed replies after half-close, and new connections recovering after a proxy restart; see [proxy verification](benchmarks/WS_REPORT.md). The local `/helloworld` deployment fixture passed 6 scenarios covering WSS, H2, and H1 with automatic fallback and forced modes; see [entry-point verification](benchmarks/RELEASE_0.6.1.md). This does not mean the live production URL was tested.

The current round did not measure Linux / Windows performance, a real WAN, Kubernetes Ingress, the production entry point, long-term stability, or tens of thousands of concurrent connections. The random-loss performance matrix and cross-platform release verification were not rerun. These performance numbers are not a production SLA.

</details>

## More documentation

The detailed guides and configuration comments below are currently in **Simplified Chinese**.

| Task | Guide / example |
| --- | --- |
| Configure each end | [Server](config/server.yml) · [Client](config/client.yml) |
| Run multiple instances or tune settings | [Mixed operation](config/multi.yml) · [Full configuration, including TLS](config/full.yml) |
| Enable WebTransport | [Deployment and limits](deploy/WEBTRANSPORT.md) · [Server](config/webtransport-server.yml) · [Client](config/webtransport-client.yml) |
| Forward UDP | [UDP configuration and limits](deploy/UDP.md) |
| Run persistently on Linux | [Deployment and systemd](deploy/LINUX.md) |
| Run on Windows | [PowerShell startup and reload](deploy/WINDOWS-AMD64.md) |
| Review performance measurements | [Results in this README](#performance-and-tests) · [Current WT optimization](docs/WEBTRANSPORT-FAIRNESS.md) · [Earlier protocol comparisons](docs/WEBTRANSPORT-PERFORMANCE.md) |
| Build from source | [Build instructions](docs/BUILDING.md) |
| Use reverse proxies | [Multiple Nginx layers](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| Access ports 22 / 3000 / 3306 through `/helloworld` | [Deployment example](deploy/nbfeyy/DEPLOY.md) |

Every Nginx layer must forward WebSocket Upgrade headers and disable request and response buffering. Proxy idle timeouts must exceed the heartbeat interval; the templates use a **15-second heartbeat / 60-second timeout**.
