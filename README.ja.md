# tcpudp-http-tunnel

[简体中文](README.md) · [English](README.en.md) · **日本語** · [Español](README.es.md)

**TCP / UDP サービスを HTTP トンネル経由で転送。**

Rust 製。1 つの実行ファイルで、複数のクライアントとサーバーのインスタンスを同一プロセス内で動かせます。両端でポートを待ち受け、相手側のサービスにアクセスできます。

[**ダウンロード**](https://github.com/wittyna/tcpudp-http-tunnel/releases/latest)：Linux amd64 / arm64 · macOS arm64 · Windows amd64。どのパッケージもクライアント、サーバー、両方の同時実行に対応しています。

<p align="center">
  <a href="docs/assets/tunnel-overview.ja.svg">
    <img src="docs/assets/tunnel-overview.ja.svg" width="100%" alt="双方向転送：クライアントがトンネルを開始し、両端が WebSocket、WebTransport、HTTP/2、HTTP/1.1 経由で相手側の TCP/UDP サービスにアクセスします。">
  </a>
</p>

| 機能 | 対応内容 |
| --- | --- |
| 双方向転送 | 複数の TCP / UDP ポート。TCP の全二重通信とハーフクローズ、UDP のデータグラム境界と応答を維持 |
| プロトコルの自動選択 | **WS / WSS** → WebTransport（HTTPS）→ HTTP/2 → HTTP/1.1 |
| プロキシと認証 | HTTPS、共有鍵認証、Nginx / Ingress、多段プロキシでのパス書き換え |
| 単一プロセスで管理 | YAML 設定、複数の役割、ハートビート、再接続、手動リロード |

## クイックスタート

**1. ダウンロードして展開し、鍵を生成**

[Releases](https://github.com/wittyna/tcpudp-http-tunnel/releases/latest) から OS と CPU アーキテクチャに合うファイルをダウンロードしてください。圧縮ファイルの中身は `tcpudp-http-tunnel`（Windows は `.exe`）だけです。Rust のインストールは不要です。設定ファイルは自分で作成します。サンプルはこのリポジトリにあります。

以下は展開先のディレクトリで実行する **Linux / macOS** 用のコマンドです。Windows では各項目の PowerShell コマンドを開いてください。

```sh
(umask 077; ./tcpudp-http-tunnel --generate-key > tunnel.key)
```

<details>
<summary>Windows（PowerShell）</summary>

```powershell
.\tcpudp-http-tunnel.exe --generate-key | Set-Content -Encoding ascii .\tunnel.key
```

</details>

**2. `config.yml` を作成**

この例では、同じマシン上の 1 プロセスで 2 つのインスタンスを起動し、`127.0.0.1:10022` を既存の SSH サービス `127.0.0.1:22` に転送します。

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

**3. 設定を検証して起動**

```sh
./tcpudp-http-tunnel --config config.yml --check
./tcpudp-http-tunnel --config config.yml
```

<details>
<summary>Windows（PowerShell）</summary>

```powershell
.\tcpudp-http-tunnel.exe --config config.yml --check
.\tcpudp-http-tunnel.exe --config config.yml
```

</details>

ログに `authenticated ... routes ready` が表示されたら、別のターミナルから接続します。

```sh
ssh -p 10022 your-user@127.0.0.1
```

2 台のマシンに配置する場合は、それぞれの設定ファイルに対応するインスタンスを記述し、同じ鍵を使ってください。サーバーの待ち受けアドレスとクライアントの URL も変更します。パブリックネットワークでは **HTTPS** を使い、必要に応じて Nginx で TLS を終端します。両端で使うプログラムは同じです。

## 設定のルール

- **`mode`** はトンネルを開始する側だけを決めます。`client` が接続し、`server` が受け入れます。
- **`forwards`** は自分側で待ち受けます。`target` には**相手側**の `targets` の名前を指定します。**`targets`** は相手側からのアクセスを許可する自分側のサービスです。どちらの役割でも両方を設定できます。
- **既定は TCP、UDP は明示指定**：対応する `forwards` と `targets` の両方に `protocol: udp` を追加します。WebTransport は UDP データグラムをネイティブに転送でき、他のモードでは信頼性のあるストリームを使います。
- **`instances` には複数のインスタンスを指定可能**で、両方の役割を同時に実行できます。各サーバーインスタンスが受け入れるアクティブなクライアントは 1 つです。複数のクライアントには複数のサーバーインスタンスを用意してください。
- **鍵の指定はどちらか一方**：`auth_key_file` または `auth_key` を指定します。ファイルパスは YAML ファイルのあるディレクトリを基準とし、両端で同じ鍵を使います。

`tunnel_protocol` の既定値は `auto` です。固定する場合は `websocket`、`webtransport`、`http2`、`http1` を指定します。クライアントの URL にはパスを含められます。プロキシで書き換えた後のパスが、サーバーの `path`（既定：`/tunnel`）と一致する必要があります。

**WebTransport** を使う場合は、両端で `tunnel_protocol: webtransport` を指定し、クライアントには `https://` URL を設定します。サーバー側で TLS を設定し、対応する UDP ポートを開放してください。通常の Nginx HTTP リバースプロキシでは直接転送できません。詳しくは [WebTransport のデプロイ](deploy/WEBTRANSPORT.md) を参照してください。既定の `auto` は引き続き WebSocket を優先します。WebTransport の探測がタイムアウトした場合はフォールバックしますが、明示的な拒否や認証・TLS エラーでは停止します。

## 設定のリロード

保存後に**手動でリロード**してください。Linux / macOS では次を実行します。

```sh
kill -HUP <PID>
# systemd サービスとしてインストールした場合：
sudo systemctl reload tcpudp-http-tunnel
```

Windows では、プログラムを実行しているコンソールで **Ctrl+Break** を押すとリロード、**Ctrl+C** で終了します。

リロードに失敗した場合は従来の設定で稼働を続けます。成功した場合は変更されたインスタンスだけが再起動し、その既存接続は切断されます。鍵や証明書の更新にもリロードが必要です。結果はログで確認してください。ネットワーク切断後はクライアントが再接続しますが、既存の TCP 接続はアプリケーション側で張り直す必要があります。

## 詳細ドキュメント

以下の詳細ガイドと設定サンプルのコメントは、現在 **簡体字中国語** です。

| 目的 | ドキュメント / サンプル |
| --- | --- |
| 両端を個別に設定 | [サーバー](config/server.yml) · [クライアント](config/client.yml) |
| 複数インスタンスやパラメーターの調整 | [同時実行](config/multi.yml) · [全設定（TLS を含む）](config/full.yml) |
| WebTransport を有効化 | [デプロイと制限](deploy/WEBTRANSPORT.md) · [サーバー](config/webtransport-server.yml) · [クライアント](config/webtransport-client.yml) |
| UDP を転送 | [UDP の設定と制限](deploy/UDP.md) |
| Linux で常駐実行 | [デプロイと systemd](deploy/LINUX.md) |
| Windows で実行 | [PowerShell での起動とリロード](deploy/WINDOWS-AMD64.md) |
| 性能の測定結果を確認 | [WebTransport の性能と制限](docs/WEBTRANSPORT-PERFORMANCE.md) |
| ソースからビルド | [ビルド手順](docs/BUILDING.md) |
| リバースプロキシを使用 | [多段 Nginx](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| `/helloworld` 経由で 22 / 3000 / 3306 にアクセス | [デプロイ例](deploy/nbfeyy/DEPLOY.md) |

Nginx の各段で WebSocket Upgrade ヘッダーを転送し、リクエストとレスポンスのバッファリングを無効にしてください。プロキシのアイドルタイムアウトはハートビート間隔より長く設定します。テンプレートでは **ハートビート 15 秒 / タイムアウト 60 秒** を使用しています。
