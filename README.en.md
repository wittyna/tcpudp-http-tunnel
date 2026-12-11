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
| Review performance measurements | [WebTransport performance and limits](docs/WEBTRANSPORT-PERFORMANCE.md) |
| Build from source | [Build instructions](docs/BUILDING.md) |
| Use reverse proxies | [Multiple Nginx layers](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| Access ports 22 / 3000 / 3306 through `/helloworld` | [Deployment example](deploy/nbfeyy/DEPLOY.md) |

Every Nginx layer must forward WebSocket Upgrade headers and disable request and response buffering. Proxy idle timeouts must exceed the heartbeat interval; the templates use a **15-second heartbeat / 60-second timeout**.
