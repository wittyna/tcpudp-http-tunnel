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

[Quick start](#quick-start) · [Configuration](#configuration) · [Performance](#performance-and-tests) · [Deployment and documentation](#more-documentation)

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

**Test environment:** 2026-12-11, Apple M1 Max / macOS arm64, release builds, 4 worker threads at each end.

**Tunnel protocol:** WebTransport (HTTP/3 / QUIC + TLS), directly over loopback, without Nginx. These results come from the optimized source code and are not yet included in v0.7.0 downloads. The default `auto` mode prefers WS/WSS, so the figures below do not apply to that mode.

**Latency · lower is better**

| TCP traffic scenario | Round-trip P95 (ms) |
| --- | ---: |
| Idle, 64 B echo | 0.227 |
| Idle, 16 KiB echo | 0.615 |
| mixed load with 32 downloads | **6.770** |
| Echo on an independent connection while another stops reading | 0.338 |

**Throughput · higher is better**

| TCP traffic scenario | Throughput (Mbps) |
| --- | ---: |
| Single-connection download | 927.9 |
| Single-connection full duplex, both directions combined | 1220.5 |
| mixed load with 32 downloads, aggregate downloads | 1065.4 |

**Resource usage · both tunnel processes combined**

| TCP traffic scenario | CPU (cores) | Memory RSS (MiB) |
| --- | ---: | ---: |
| mixed load with 32 downloads | 2.65 | 49.6 |

The mixed load consists of 32 continuous download connections plus 1 connection echoing 64 B messages. Values above are medians of each run's metrics across 3 runs, with a nominal 5-second sustained load window per run. P95 means that approximately 95% of measured requests took no longer than that value. RSS is a snapshot after the load, not peak memory.

<details>
<summary>TCP connection setup and measurement details</summary>

The control session was established in advance. Readiness measures when an application connection becomes usable, not process startup time. Each scenario ran 3 times.

| Connection stage | Readiness P50 (ms) | Readiness P95 (ms) | Samples per run |
| --- | ---: | ---: | ---: |
| First application connection | 1.730 | — | 1 |
| Subsequent application connections | 1.669 | 1.815 | 10 |

Idle and slow-reader scenarios each collected 200 samples per run. For the mixed load with 32 downloads, RTT P50 / P99 were 3.657 / 8.494 ms; the three P95 values were 6.460 / 6.770 / 7.790 ms, and throughput ranged from 974.3–1081.1 Mbps.

Echo requests wait for each reply before sending the next request; this is not a fixed-request-rate load test. Throughput measures application payload bytes and includes drain time. Echo requests start only during the nominal load window. Short measurements are subject to variation.

</details>

<details>
<summary>Concurrency, reverse forwarding, and constrained networks</summary>

All scenarios use TCP over WebTransport, with only 1 run per scenario. Mixed loads include the specified number of download connections plus 1 connection echoing 64 B messages. Reverse forwarding means an application connects to the server's listening port to access a target on the client.

| Scenario | Download throughput (Mbps) | Echo P95 (ms) |
| --- | ---: | ---: |
| mixed load with 128 downloads | 923.0 | 45.288 |
| Reverse mixed load with 32 downloads | 966.6 | 7.329 |
| Simulated +200 ms RTT / 100 Mbps, single-connection download | 49.8 | — |
| Same bandwidth-limited model, mixed load with 8 downloads | 89.9 | 575.910 |

The 128-connection and constrained network scenarios had nominal 3-second load windows; the reverse scenario used 5 seconds. The three mixed-load scenarios collected 170, 1156, and 9 echo samples, respectively. Actual transfer and drain time for the constrained scenario with 8 downloads was 6.412 seconds. Bandwidth limits and latency were simulated by a local user-space UDP relay, not a real WAN; results with few samples are only indicative.

</details>

<details>
<summary>UDP native datagrams and large messages</summary>

UDP is the application protocol before forwarding; the tunnel still uses WebTransport. Each scenario has 8 sources. The 1024 B messages use QUIC Datagram at an aggregate 20000 packets per second; the 8192 B messages fall back to reliable streams at an aggregate 1000 packets per second.

| Scenario | Reply throughput (Mbps) | RTT P95 (ms) | Missing packets (%) |
| --- | ---: | ---: | ---: |
| 1024 B native datagrams | 163.4 | 4.535 | 0 |
| 8192 B large messages, single short run | 65.5 | 31.824 | 0 |
| 8192 B large messages, three-run retest | 65.5 | 2.349 | 0 |

Each of the first two scenarios ran once with a 2-second load window; each retest used a 3-second load window. The 1024 B scenario used batches of up to 16 packets and an extra 350 ms receive window. The 8192 B scenarios used 1 packet per batch and an extra 2-second receive window.

Throughput counts replies received during the load window only; missing-packet rates and RTT also include the extra receive window. No run recorded duplicates. Each large-message retest received all 3000 packets, with P95 values of 7.710 / 2.145 / 2.349 ms. The single short run reached 31.824 ms, so the retest median is not a stable latency guarantee. Reliability inside the tunnel does not guarantee loss-free UDP delivery from end to end.

</details>

<details>
<summary>Functional verification and test scope</summary>

**148 passed · 0 failed · 3 ignored.** Local release-mode regression tests after optimization, Clippy with warnings treated as errors, formatting checks, and the release build passed.

| Coverage | Result |
| --- | --- |
| WS/WSS, HTTP/HTTPS × HTTP/1.1 / HTTP/2, WebTransport | Bidirectional TCP, concurrency, multiple ports, binary transfer, and half-close passed |
| Mixed TCP / UDP | Datagram boundaries, multiple sources, reverse forwarding, protocol-mismatch rejection, and reconnection passed |
| Configuration, authentication, and manual reload | Key and certificate rotation, retaining the running service after invalid configuration, saving without automatic reload, and preserving connections in unchanged instances passed |
| WT write scheduling | Retries after cancellation preserve all bytes without duplication; large and small streams both progress on a single thread |
| Real Nginx | 3 tests ignored; proxy scenarios were not verified in this round |

WS/WSS, HTTP/2, and HTTP/1.1 received functional regression coverage only; their performance was not retested. Random-loss performance, Linux / Windows performance, real WANs, Ingress, the production entry point, and long-term stability were also outside this round's measurements.

[Raw measurement records](benchmarks/results/webtransport-fairness-20261211/README.md) · [Functional test log](benchmarks/results/webtransport-fairness-20261211/validation-1.log)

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
| Review performance measurements | [Scenario summary](#performance-and-tests) · [Raw records](benchmarks/results/webtransport-fairness-20261211/README.md) |
| Build from source | [Build instructions](docs/BUILDING.md) |
| Use reverse proxies | [Multiple Nginx layers](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| Access ports 22 / 3000 / 3306 through `/helloworld` | [Deployment example](deploy/nbfeyy/DEPLOY.md) |

Every Nginx layer must forward WebSocket Upgrade headers and disable request and response buffering. Proxy idle timeouts must exceed the heartbeat interval; the templates use a **15-second heartbeat / 60-second timeout**.
