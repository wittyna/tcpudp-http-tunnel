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

[Quick start](#quick-start) · [Configuration](#configuration) · [Comparison](#comparison) · [Performance](#performance-and-tests) · [Deployment and documentation](#more-documentation)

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

### SOCKS5 dynamic proxy

SOCKS5 is for cases where the destination is chosen at connection time: for example, reaching SSH, database, or HTTP services in a private network through the tunnel, or reaching many different `host:port` destinations. The application uses one local SOCKS5 port instead of a separate `forwards` entry for every destination.

| Setting | Meaning |
| --- | --- |
| `socks5.listen` | Starts the local SOCKS5 entry point used by applications. Optional. |
| `socks5.allow` | Allowlist of local destinations that the peer may reach. Optional. |

Both ends must contain a `socks5` section so the capability is enabled during control registration. One end may configure only `listen`, while the other configures only `allow`. After an application sends a request, the tunnel endpoint that owns the destination opens the final `host:port`. `allow: ["*"]` permits every destination and can create an open proxy; use an explicit allowlist in production.

For a one-process local test, change the `server` URL to `http://127.0.0.1:8080/tunnel`. For a public deployment, keep HTTPS and let Nginx forward to the server listener.

**Complete two-end configuration** (also available as [`config/socks5.yml`](config/socks5.yml)). When deploying on two machines, keep the corresponding instance on each machine. When one process manages both sides, keep both instances below.

```yaml
instances:
  server:
    mode: server
    listen: "0.0.0.0:8080"
    path: "/tunnel"
    tunnel_protocol: auto
    auth_key_file: secrets/tunnel.key
    socks5:
      # Server-side applications can reach client.allow through this port.
      listen: "127.0.0.1:2080"
      # The peer may reach these services on the server machine.
      allow:
        - "127.0.0.1:22"
        - "127.0.0.1:3000"
        - "127.0.0.1:3306"

  client:
    mode: client
    server: "https://tunnel.example.com/tunnel"  # Nginx terminates TLS and forwards to server:8080
    tunnel_protocol: auto
    auth_key_file: secrets/tunnel.key
    socks5:
      # Client-side applications use this SOCKS5 entry point.
      listen: "127.0.0.1:1080"
      # The peer may reach this service on the client machine.
      allow:
        - "127.0.0.1:9000"
```

Usage examples:

```sh
# Reach a server-side service through the client-side SOCKS5 port
curl --proxy socks5h://127.0.0.1:1080 http://internal.example
ssh -o 'ProxyCommand=nc -x 127.0.0.1:1080 %h %p' user@127.0.0.1

# Let a server-side application reach a client-side target
curl --proxy socks5h://127.0.0.1:2080 http://127.0.0.1:9000
```

Choosing between fixed `forwards` and SOCKS5:

| Scenario | Recommendation |
| --- | --- |
| A few fixed services such as 22, 3000, and 3306 | Use `forwards`; the rules are explicit and applications connect to fixed local ports. |
| Many destinations, changing destinations, or applications that already support SOCKS5 | Use SOCKS5 and maintain the `allow` list. |
| The application cannot use SOCKS5 and only needs a few fixed services | Use `forwards`. |

The comparison row “SOCKS5 proxy” means this dynamic `host:port` proxy capability. It does not automatically expose every destination and is different from fixed port forwarding.

## Reload configuration

After saving changes, **trigger reload manually**. On Linux / macOS:

```sh
kill -HUP <PID>
# If installed as a systemd service:
sudo systemctl reload tcpudp-http-tunnel
```

On Windows, press **Ctrl+Break** in the program's console to reload, or **Ctrl+C** to exit.

A failed reload keeps the previous service configuration. A successful reload restarts only changed instances and disconnects their existing sessions. Key and certificate changes also require reload; check the logs for the result. After a network interruption, the client reconnects, but applications must reestablish existing TCP connections.

## Comparison

Checked against official documentation and source on **2026-12-11**. ✓ means supported; — means not provided or not documented. Protocol rows describe the **tunnel transport**; TCP / UDP describes the application traffic being forwarded.

| Capability | **This project** | [Chisel](https://github.com/jpillora/chisel) | [wstunnel](https://github.com/erebe/wstunnel) | [GOST](https://gost.run/en/) | [frp](https://github.com/fatedier/frp) | [rathole](https://github.com/rathole-org/rathole) |
| --- | --- | --- | --- | --- | --- | --- |
| TCP / UDP forwarding | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| Local / reverse port forwarding | ✓ / ✓ | ✓ / ✓ | ✓ / ✓ | ✓ / ✓ | Reverse / visitor | Reverse |
| WS / WSS transport | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| Plain HTTP/1.1 transport (without WS) | ✓ | — | — | ✓ PHT | — | — |
| HTTP/2 transport | ✓ | — | ✓ | ✓ | — | — |
| WebTransport (HTTP/3) | ✓ | — | ✓ | ✓ | — | — |
| Same executable for both ends | ✓ | ✓ | ✓ | ✓ | Separate `frpc` / `frps` | ✓ |
| Client and server roles in one process | ✓ Multiple instances | — | — | ✓ services / chains | — | — |
| Connection authentication | Shared key | SSH user auth / fingerprint | mTLS / path restrictions | User auth / plugins | Token / OIDC | Per-service token |
| Configuration interface | YAML | CLI + JSON auth file | CLI + YAML restrictions | CLI / YAML / JSON | TOML / YAML / JSON | TOML |
| Dynamic configuration / reload | Manual, per instance | Auth file auto-reload | Restrictions / certificates auto-reload | Web API | `frpc` proxy reload | Service config auto-reload |
| SOCKS5 proxy (dynamic targets) | ✓ | ✓ | ✓ | ✓ | Built-in plugin | — |
| Bandwidth limits | — | — | — | ✓ | ✓ | — |
| Management API / Prometheus | — / — | — / — | — / — | ✓ / ✓ | ✓ / ✓ | — / — |

This project focuses on **symmetric named-target configuration, multiple instances in one process, and multiple HTTP transports**. GOST and frp offer broader proxy and operations features; wstunnel also supports WebTransport.

<details>
<summary>Scope and official references</summary>

- Local / reverse describes where an application listener runs, independently of TCP's bidirectional traffic. An frp visitor provides private service access and is not equivalent to this project's symmetric `forwards` / `targets` model.
- Sharing an executable across both ends does not mean both roles run in one process. GOST combines services / chains to accept connections and initiate forwarding.
- Plain HTTP/1.1 means tunnel data carried in ordinary HTTP requests; website proxying and CONNECT are excluded. GOST PHT uses GET / POST. Native QUIC is not WebTransport: frp supports QUIC but is not marked as supporting WebTransport.
- Reload cells describe the documented scope, not uninterrupted updates to every setting. Changed instances in this project lose their existing sessions. This is a feature comparison; competing tools have not been benchmarked in the same environment.

Official references: [Chisel features and authentication](https://github.com/jpillora/chisel#readme) · [wstunnel transports and restrictions](https://github.com/erebe/wstunnel#readme) · [GOST PHT](https://gost.run/en/tutorials/protocols/pht/) / [WebTransport](https://gost.run/en/tutorials/protocols/http3/) / [dynamic configuration](https://gost.run/en/tutorials/api/config/) / [service model](https://gost.run/en/concepts/service/) · [frp configuration](https://gofrp.org/en/docs/features/common/configure/) / [transport](https://gofrp.org/en/docs/reference/client-configures/) / [reload and plugins](https://github.com/fatedier/frp#readme) · [rathole features](https://github.com/rathole-org/rathole#readme) / [transport configuration](https://github.com/rathole-org/rathole/blob/main/src/config.rs) / [run modes](https://github.com/rathole-org/rathole/blob/main/src/lib.rs).

</details>

## Performance and tests

**Environment:** 2026-12-11, Apple M1 Max / macOS arm64, release build, four workers per tunnel process. Local direct connections; three serial rounds per channel, each sustained load lasting 3 seconds. Cells show medians of per-run metrics.

**Channels:** WS/WSS, HTTP/1.1, HTTP/2 and their TLS variants, plus WebTransport (HTTP/3 / QUIC + TLS). All use the same executable built from the optimized source; these results do not describe the published v0.7.0 archives. Default `auto` prefers WS/WSS.

**TCP latency · lower is better**

| Channel | Idle 64 B P95 (ms) | Idle 16 KiB P95 (ms) | Mixed32 P95 (ms) | Stalled reader P95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Direct reference (no tunnel) | 0.161 | 0.106 | 43.991 | 0.173 |
| WS | 0.390 | 0.189 | 155.215 | 0.459 |
| WSS | 0.352 | 0.186 | 149.966 | 0.427 |
| HTTP/1.1 | 0.369 | 0.168 | 161.462 | 0.364 |
| HTTP/1.1 + TLS | 0.360 | 0.217 | 161.801 | 0.375 |
| HTTP/2 | 0.346 | 0.199 | 12.396 | 0.448 |
| HTTP/2 + TLS | 0.394 | 0.218 | 11.325 | 0.454 |
| WebTransport | 0.380 | 0.522 | 6.395 | 0.481 |

**TCP throughput · higher is better**

| Channel | Upload (Mbps) | Download (Mbps) | Duplex total (Mbps) | Mixed32 (Mbps) |
| --- | ---: | ---: | ---: | ---: |
| Direct reference (no tunnel) | 51753.2 | 43032.1 | 53129.6 | 27768.4 |
| WS | 18305.8 | 13208.1 | 17724.4 | 10033.1 |
| WSS | 11908.2 | 11824.3 | 12344.2 | 10190.5 |
| HTTP/1.1 | 14760.2 | 11199.8 | 13567.1 | 9376.0 |
| HTTP/1.1 + TLS | 9841.4 | 11878.9 | 15235.1 | 9609.9 |
| HTTP/2 | 15449.0 | 9488.8 | 9198.6 | 10466.3 |
| HTTP/2 + TLS | 14001.8 | 11645.5 | 12726.3 | 10260.0 |
| WebTransport | 996.0 | 1005.9 | 1279.3 | 1122.9 |

**Resources · mixed32, both tunnel processes combined**

| Channel | CPU (cores) | RSS (MiB) |
| --- | ---: | ---: |
| WS | 1.46 | 46.5 |
| WSS | 2.28 | 52.5 |
| HTTP/1.1 | 1.80 | 113.3 |
| HTTP/1.1 + TLS | 2.44 | 122.0 |
| HTTP/2 | 3.10 | 116.5 |
| HTTP/2 + TLS | 3.98 | 96.0 |
| WebTransport | 2.58 | 53.1 |

Mixed32 means 32 unlimited download streams plus one 64-byte echo stream. Achieved throughput differs by channel: **this is not a latency ranking at equal traffic rates**. Stalled-reader latency is measured on a separate connection while another stops reading. P95 covers about 95% of measured replies; RSS is a post-load snapshot, not peak memory.

This matrix ran 86 benchmark invocations: 85 succeeded and one timed out. See the reverse/Nginx details below for the failed case.

<details>
<summary>Connection readiness, samples, and methodology</summary>

The control session is already established. Readiness measures a usable business connection, not process startup or a new control-session handshake. Each run has one first-connection sample, ten warm-connection samples, and 200 samples per idle/stalled-reader workload.

| Channel | First ready (ms) | Warm ready P95 (ms) |
| --- | ---: | ---: |
| Direct reference (no tunnel) | 0.575 | 0.291 |
| WS | 2.392 | 1.820 |
| WSS | 4.856 | 3.225 |
| HTTP/1.1 | 3.260 | 1.988 |
| HTTP/1.1 + TLS | 7.246 | 4.943 |
| HTTP/2 | 2.476 | 1.894 |
| HTTP/2 + TLS | 2.848 | 1.926 |
| WebTransport | 2.614 | 1.748 |

| Channel | Mixed samples min | Mixed samples max | Mixed P95 min (ms) | Mixed P95 max (ms) |
| --- | ---: | ---: | ---: | ---: |
| Direct reference (no tunnel) | 75 | 117 | 39.435 | 46.583 |
| WS | 25 | 26 | 145.610 | 215.106 |
| WSS | 25 | 28 | 139.617 | 216.855 |
| HTTP/1.1 | 21 | 29 | 154.749 | 320.196 |
| HTTP/1.1 + TLS | 23 | 24 | 154.037 | 229.849 |
| HTTP/2 | 265 | 279 | 11.982 | 12.655 |
| HTTP/2 + TLS | 291 | 296 | 11.184 | 11.478 |
| WebTransport | 772 | 827 | 6.199 | 6.667 |

Echo probes wait for each reply. Reported P95 is the median of per-run P95s, not a pooled percentile. Throughput counts business bytes in decimal Mbps, including drain time; duplex sums both directions. CPU excludes the generator and target. The direct reference has no tunnel processes, so resource usage is omitted.

</details>

<details>
<summary>Reverse forwarding and two Nginx hops</summary>

Each load lasts 3 seconds. Reverse and UDP proxy cases have one run each; TCP HTTP/2 proxy cases, with and without TLS, have three runs each, and other TCP proxy cases have one. Reverse means an application connects to a server-side listener and reaches a client-side target. Both Nginx 1.28.0 hops rewrite paths. HTTP/2 applies only between the client and outer proxy; upstream hops use HTTP/1.1. TLS terminates at the outer proxy. Ordinary HTTP proxying cannot carry WebTransport; its proxy cells show “—”.

**TCP latency · lower is better**

| Channel | Reverse mixed P95 (ms) | Nginx mixed P95 (ms) |
| --- | ---: | ---: |
| WS | 154.719 | 367.844 |
| WSS | 158.036 | 295.046 |
| HTTP/1.1 | 160.036 | 410.484 |
| HTTP/1.1 + TLS | 233.639 | 247.442 |
| HTTP/2 | 17.686 | 18093.854 |
| HTTP/2 + TLS | 26.245 | — |
| WebTransport | 6.983 | — |

**TCP throughput · higher is better**

| Channel | Reverse download (Mbps) | Reverse mixed (Mbps) | Nginx download (Mbps) | Nginx mixed (Mbps) |
| --- | ---: | ---: | ---: | ---: |
| WS | 13050.7 | 10115.9 | 6871.0 | 6064.0 |
| WSS | 11225.0 | 9809.6 | 8071.3 | 5903.7 |
| HTTP/1.1 | 13656.4 | 8758.3 | 6312.4 | 5520.0 |
| HTTP/1.1 + TLS | 9822.3 | 9103.4 | 7106.4 | 5920.6 |
| HTTP/2 | 9038.3 | 12297.9 | 6884.1 | 220.1 |
| HTTP/2 + TLS | 11383.2 | 10844.5 | 7550.4 | — |
| WebTransport | 1071.3 | 1001.7 | — | — |

HTTP/2 proxy saturation produced multi-second stalls and only three echoes per completed mixed workload. One of three HTTP/2 + TLS runs failed to drain within 30 seconds, so its mixed aggregate is “—”; both successful runs and the failure log are retained. P95 from so few samples is not statistically stable.

| Channel | Reverse echo samples | Nginx samples min | Nginx samples max |
| --- | ---: | ---: | ---: |
| WS | 26 | 16 | 16 |
| WSS | 25 | 17 | 17 |
| HTTP/1.1 | 22 | 16 | 16 |
| HTTP/1.1 + TLS | 22 | 17 | 17 |
| HTTP/2 | 221 | 3 | 3 |
| HTTP/2 + TLS | 170 | — | — |
| WebTransport | 729 | — | — |

</details>

<details>
<summary>UDP across channels, reverse forwarding, and large packets</summary>

UDP is the application protocol being forwarded. Eight sources and 3 seconds of load per case. Regular packets: 1024 B, total offered 20000 packets/s, batches up to 16, 350 ms extra receive time. Large packets: 8192 B, total 1000 packets/s, batch size 1, 2 seconds extra receive time. Regular local values are three-run medians; all other cases have one run. The direct reference has no reverse/proxy cases, shown as “—”.

WebTransport uses QUIC datagrams for small packets and reliable streams for large packets; other channels use reliable streams. Delivered throughput counts only load-window replies; RTT and missing rates also include the extra receive window. **The fixed offered rate does not measure maximum UDP bandwidth.** Reliable streams do not guarantee loss-free end-to-end UDP.

**UDP latency · lower is better**

| Channel | 1024 B P95 (ms) | 8192 B P95 (ms) | Reverse P95 (ms) | Nginx P95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Direct reference (no tunnel) | 2.386 | 1.288 | — | — |
| WS | 4.791 | 4.694 | 4.761 | 7.277 |
| WSS | 4.733 | 4.851 | 4.775 | 6.511 |
| HTTP/1.1 | 4.836 | 5.171 | 4.801 | 7.113 |
| HTTP/1.1 + TLS | 4.851 | 6.157 | 4.741 | 3.075 |
| HTTP/2 | 4.679 | 6.241 | 4.609 | 7.156 |
| HTTP/2 + TLS | 4.573 | 5.617 | 5.499 | 6.569 |
| WebTransport | 4.341 | 4.307 | 4.336 | — |

**UDP throughput · higher is better**

| Channel | 1024 B delivered (Mbps) | 8192 B delivered (Mbps) | Reverse delivered (Mbps) | Nginx delivered (Mbps) |
| --- | ---: | ---: | ---: | ---: |
| Direct reference (no tunnel) | 163.9 | 65.5 | — | — |
| WS | 163.6 | 65.5 | 163.9 | 163.9 |
| WSS | 163.6 | 65.4 | 163.7 | 163.9 |
| HTTP/1.1 | 163.9 | 65.5 | 163.9 | 163.9 |
| HTTP/1.1 + TLS | 163.9 | 65.5 | 163.6 | 163.9 |
| HTTP/2 | 163.6 | 65.5 | 163.9 | 163.9 |
| HTTP/2 + TLS | 163.7 | 65.5 | 163.8 | 163.9 |
| WebTransport | 163.9 | 65.5 | 163.9 | — |

**Missing packets · maximum across the three primary rounds; outliers retained**

| Channel | 1024 B missing (%) | 8192 B missing (%) | Reverse missing (%) | Nginx missing (%) |
| --- | ---: | ---: | ---: | ---: |
| Direct reference (no tunnel) | 0.000 | 0.000 | — | — |
| WS | 0.000 | 0.000 | 0.035 | 0.000 |
| WSS | 0.000 | 0.000 | 0.000 | 0.027 |
| HTTP/1.1 | 0.000 | 0.000 | 0.000 | 0.000 |
| HTTP/1.1 + TLS | 0.000 | 0.000 | 0.000 | 0.000 |
| HTTP/2 | 0.030 | 0.000 | 0.000 | 0.000 |
| HTTP/2 + TLS | 0.000 | 0.000 | 0.020 | 0.000 |
| WebTransport | 0.000 | 0.000 | 0.000 | — |

</details>

<details>
<summary>Verification scope and full records</summary>

The existing local release regression had **148 passed, 0 failed**, with Clippy, formatting, and build checks passing. This round additionally ran all three real-Nginx tests for path rewriting, TLS, half-close, idle heartbeats, and proxy restart; all passed.

Linux / Windows performance, real WAN, Ingress, the production endpoint, random loss, and long-duration stability were not measured in this matrix. Higher-concurrency and constrained-network WebTransport results remain in a separate report, outside this uniform comparison.

[Full scenarios and raw evidence](benchmarks/results/channel-matrix-20261211/README.md) · [Nginx functional test log](benchmarks/results/channel-matrix-20261211/nginx-validation.log) · [WebTransport concurrency / constrained-network supplement](docs/WEBTRANSPORT-FAIRNESS.md)

</details>

## More documentation

The detailed guides and configuration comments below are currently in **Simplified Chinese**.

| Task | Guide / example |
| --- | --- |
| Configure each end | [Server](config/server.yml) · [Client](config/client.yml) |
| Run multiple instances or tune settings | [Mixed operation](config/multi.yml) · [Full configuration, including TLS](config/full.yml) |
| Enable WebTransport | [Deployment and limits](deploy/WEBTRANSPORT.md) · [Server](config/webtransport-server.yml) · [Client](config/webtransport-client.yml) |
| Use a SOCKS5 dynamic proxy | [SOCKS5 example](config/socks5.yml) |
| Forward UDP | [UDP configuration and limits](deploy/UDP.md) |
| Run persistently on Linux | [Deployment and systemd](deploy/LINUX.md) |
| Run on Windows | [PowerShell startup and reload](deploy/WINDOWS-AMD64.md) |
| Review performance measurements | [Scenario summary](#performance-and-tests) · [Raw records](benchmarks/results/channel-matrix-20261211/README.md) |
| Build from source | [Build instructions](docs/BUILDING.md) |
| Use reverse proxies | [Multiple Nginx layers](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| Access ports 22 / 3000 / 3306 through `/helloworld` | [Deployment example](deploy/nbfeyy/DEPLOY.md) |

Every Nginx layer must forward WebSocket Upgrade headers and disable request and response buffering. Proxy idle timeouts must exceed the heartbeat interval; the templates use a **15-second heartbeat / 60-second timeout**.
