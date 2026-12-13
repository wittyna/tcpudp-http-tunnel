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

[クイックスタート](#クイックスタート) · [設定のルール](#設定のルール) · [他のツールとの比較](#他のツールとの比較) · [性能とテスト](#性能とテスト) · [詳細ドキュメント](#詳細ドキュメント)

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

### SOCKS5 動的プロキシ

SOCKS5 は接続時に接続先を選ぶ場合に使います。たとえば、トンネル経由でプライベートネットワークの SSH、データベース、HTTP サービスへ接続したり、多数の `host:port` に接続したりできます。アプリケーションは 1 つの SOCKS5 ポートを使うため、接続先ごとに `forwards` を追加する必要がありません。

| 設定 | 意味 |
| --- | --- |
| `socks5.listen` | アプリケーションが接続するローカル SOCKS5 入口。任意。 |
| `socks5.allow` | 相手に接続を許可する、このインスタンス側の接続先リスト。任意。 |

制御接続で SOCKS5 機能を有効にするため、両端に `socks5` セクションが必要です。一方を `listen` のみ、もう一方を `allow` のみとしても構いません。アプリケーションの要求後、接続先を持つ側が最終的な `host:port` へ接続します。`allow: ["*"]` はすべての接続先を許可し、オープンプロキシになる可能性があります。本番では明示的な許可リストを使ってください。

同一マシンで 1 プロセスのテストを行う場合は `server` URL を `http://127.0.0.1:8080/tunnel` に変更します。公開環境では HTTPS のまま、Nginx からサーバーの待受ポートへ転送します。

**両端の完全な設定例**（[`config/socks5.yml`](config/socks5.yml) にもあります）。2 台に配置する場合は各マシンに対応するインスタンスだけを残します。1 プロセスで両端を管理する場合は、次の 2 つのインスタンスを残します。

```yaml
instances:
  server:
    mode: server
    listen: "0.0.0.0:8080"
    path: "/tunnel"
    tunnel_protocol: auto
    auth_key_file: secrets/tunnel.key
    socks5:
      # サーバー側のアプリケーションが client.allow へ接続する入口。
      listen: "127.0.0.1:2080"
      # 相手にサーバー側のサービスへの接続を許可。
      allow:
        - "127.0.0.1:22"
        - "127.0.0.1:3000"
        - "127.0.0.1:3306"

  client:
    mode: client
    server: "https://tunnel.example.com/tunnel"  # Nginx で TLS を終端し server:8080 へ転送
    tunnel_protocol: auto
    auth_key_file: secrets/tunnel.key
    socks5:
      # クライアント側のアプリケーションが使う SOCKS5 入口。
      listen: "127.0.0.1:1080"
      # 相手にクライアント側のサービスへの接続を許可。
      allow:
        - "127.0.0.1:9000"
```

使用例：

```sh
curl --proxy socks5h://127.0.0.1:1080 http://internal.example
ssh -o 'ProxyCommand=nc -x 127.0.0.1:1080 %h %p' user@127.0.0.1
curl --proxy socks5h://127.0.0.1:2080 http://127.0.0.1:9000
```

固定 `forwards` と SOCKS5 の選択：

| 場面 | 推奨 |
| --- | --- |
| 22、3000、3306 など少数の固定サービス | `forwards`。規則が明確で、アプリケーションは固定ポートへ接続します。 |
| 接続先が多い、頻繁に変わる、またはアプリケーションが SOCKS5 に対応 | SOCKS5。`allow` リストだけを管理します。 |
| アプリケーションが SOCKS5 に対応せず、固定サービスが少数 | `forwards`。 |

比較表の「SOCKS5 プロキシ」は、この動的な `host:port` プロキシ機能を指します。すべての接続先を自動公開する機能でも、固定ポート転送でもありません。

## 設定のリロード

保存後に**手動でリロード**してください。Linux / macOS では次を実行します。

```sh
kill -HUP <PID>
# systemd サービスとしてインストールした場合：
sudo systemctl reload tcpudp-http-tunnel
```

Windows では、プログラムを実行しているコンソールで **Ctrl+Break** を押すとリロード、**Ctrl+C** で終了します。

リロードに失敗した場合は従来の設定で稼働を続けます。成功した場合は変更されたインスタンスだけが再起動し、その既存接続は切断されます。鍵や証明書の更新にもリロードが必要です。結果はログで確認してください。ネットワーク切断後はクライアントが再接続しますが、既存の TCP 接続はアプリケーション側で張り直す必要があります。

## 他のツールとの比較

**2026-12-11** 時点の公式ドキュメントとソースで確認しました。✓ は対応、— は未提供または公式な記載なし。プロトコルの行は**トンネルの転送方式**、TCP / UDP は転送対象の通信を指します。

| 機能 | **本プロジェクト** | [Chisel](https://github.com/jpillora/chisel) | [wstunnel](https://github.com/erebe/wstunnel) | [GOST](https://gost.run/en/) | [frp](https://github.com/fatedier/frp) | [rathole](https://github.com/rathole-org/rathole) |
| --- | --- | --- | --- | --- | --- | --- |
| TCP / UDP 転送 | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| ローカル / 逆方向ポート転送 | ✓ / ✓ | ✓ / ✓ | ✓ / ✓ | ✓ / ✓ | 逆方向 / visitor | 逆方向 |
| WS / WSS 転送 | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| 通常の HTTP/1.1 転送（WS なし） | ✓ | — | — | ✓ PHT | — | — |
| HTTP/2 転送 | ✓ | — | ✓ | ✓ | — | — |
| WebTransport（HTTP/3） | ✓ | — | ✓ | ✓ | — | — |
| 両端で同じ実行ファイルを使用 | ✓ | ✓ | ✓ | ✓ | `frpc` / `frps` は別 | ✓ |
| 1 プロセスで両方の役割を実行 | ✓ 複数インスタンス | — | — | ✓ services / chains | — | — |
| 接続認証 | 共有鍵 | SSH ユーザー認証 / 指紋 | mTLS / パス制限 | ユーザー認証 / プラグイン | Token / OIDC | サービス別 Token |
| 設定方法 | YAML | CLI + JSON 認証ファイル | CLI + YAML 制限ルール | CLI / YAML / JSON | TOML / YAML / JSON | TOML |
| 動的設定 / リロード | 手動、インスタンス単位 | 認証ファイル自動更新 | 制限ルール / 証明書自動更新 | Web API | `frpc` 転送ルールの更新 | サービス設定の自動更新 |
| SOCKS5 プロキシ（動的な接続先） | ✓ | ✓ | ✓ | ✓ | 内蔵プラグイン | — |
| 帯域制限 | — | — | — | ✓ | ✓ | — |
| 管理 API / Prometheus | — / — | — / — | — / — | ✓ / ✓ | ✓ / ✓ | — / — |

本プロジェクトは**両端で対称な名前付きターゲット設定、1 プロセスでの複数インスタンス管理、複数の HTTP 転送方式**を重視しています。GOST と frp は幅広いプロキシ・運用機能を備え、wstunnel も WebTransport に対応しています。

<details>
<summary>比較の範囲と公式資料</summary>

- ローカル / 逆方向はアプリケーションの待受位置を指し、TCP の双方向通信とは別です。frp の visitor は非公開サービスへのアクセスを提供し、本プロジェクトの対称な `forwards` / `targets` と同じモデルではありません。
- 同じ実行ファイルを使えることと、1 プロセスで両方の役割を実行できることは別です。GOST は services / chains を組み合わせて接続の受付と転送先への接続を行います。
- 通常の HTTP/1.1 は HTTP リクエストでトンネルデータを運ぶ方式です。Web サイトのプロキシと CONNECT は含めません。GOST の PHT は GET / POST を使います。QUIC と WebTransport も別です。frp は QUIC に対応しますが、WebTransport 対応には数えていません。
- リロード欄は記載のある範囲のみで、すべての設定を無停止で更新できる意味ではありません。本プロジェクトでは変更したインスタンスの既存セッションが切断されます。他ツールと同条件での性能比較は実施していません。

公式資料：[Chisel の機能と認証](https://github.com/jpillora/chisel#readme) · [wstunnel の転送方式と制限](https://github.com/erebe/wstunnel#readme) · [GOST PHT](https://gost.run/en/tutorials/protocols/pht/) / [WebTransport](https://gost.run/en/tutorials/protocols/http3/) / [動的設定](https://gost.run/en/tutorials/api/config/) / [サービスモデル](https://gost.run/en/concepts/service/) · [frp の設定](https://gofrp.org/en/docs/features/common/configure/) / [転送方式](https://gofrp.org/en/docs/reference/client-configures/) / [リロードとプラグイン](https://github.com/fatedier/frp#readme) · [rathole の機能](https://github.com/rathole-org/rathole#readme) / [転送設定](https://github.com/rathole-org/rathole/blob/main/src/config.rs) / [実行モード](https://github.com/rathole-org/rathole/blob/main/src/lib.rs)。

</details>

## 性能とテスト

**測定環境：** 2026-12-11、Apple M1 Max / macOS arm64、release ビルド、各端のワーカー数は 4。同一マシン上で直結し、各トンネルを順番に 3 回測定しました。持続負荷は各回 3 秒、表は各回の指標の中央値です。

**測定したトンネル：** WS/WSS、HTTP/1.1、HTTP/2 と各 TLS 版、WebTransport（HTTP/3 / QUIC + TLS）。すべて最適化後の同じ実行ファイルを使用しました。v0.7.0 の配布パッケージの測定値ではありません。既定の `auto` は WS/WSS を優先します。

**TCP 遅延（低いほど良好）**

| トンネル | 無負荷 64 B P95（ms） | 無負荷 16 KiB P95（ms） | 混合 32 並列 P95（ms） | 読み取り停止時 P95（ms） |
| --- | ---: | ---: | ---: | ---: |
| 直接接続（参考） | 0.161 | 0.106 | 43.991 | 0.173 |
| WS | 0.390 | 0.189 | 155.215 | 0.459 |
| WSS | 0.352 | 0.186 | 149.966 | 0.427 |
| HTTP/1.1 | 0.369 | 0.168 | 161.462 | 0.364 |
| HTTP/1.1 + TLS | 0.360 | 0.217 | 161.801 | 0.375 |
| HTTP/2 | 0.346 | 0.199 | 12.396 | 0.448 |
| HTTP/2 + TLS | 0.394 | 0.218 | 11.325 | 0.454 |
| WebTransport | 0.380 | 0.522 | 6.395 | 0.481 |

**TCP スループット（高いほど良好）**

| トンネル | アップロード（Mbps） | ダウンロード（Mbps） | 全二重合計（Mbps） | 混合 32 並列（Mbps） |
| --- | ---: | ---: | ---: | ---: |
| 直接接続（参考） | 51753.2 | 43032.1 | 53129.6 | 27768.4 |
| WS | 18305.8 | 13208.1 | 17724.4 | 10033.1 |
| WSS | 11908.2 | 11824.3 | 12344.2 | 10190.5 |
| HTTP/1.1 | 14760.2 | 11199.8 | 13567.1 | 9376.0 |
| HTTP/1.1 + TLS | 9841.4 | 11878.9 | 15235.1 | 9609.9 |
| HTTP/2 | 15449.0 | 9488.8 | 9198.6 | 10466.3 |
| HTTP/2 + TLS | 14001.8 | 11645.5 | 12726.3 | 10260.0 |
| WebTransport | 996.0 | 1005.9 | 1279.3 | 1122.9 |

**リソース使用量（32 並列の混合負荷、両端の合計）**

| トンネル | CPU（コア） | RSS（MiB） |
| --- | ---: | ---: |
| WS | 1.46 | 46.5 |
| WSS | 2.28 | 52.5 |
| HTTP/1.1 | 1.80 | 113.3 |
| HTTP/1.1 + TLS | 2.44 | 122.0 |
| HTTP/2 | 3.10 | 116.5 |
| HTTP/2 + TLS | 3.98 | 96.0 |
| WebTransport | 2.58 | 53.1 |

混合 32 並列では、帯域制限のない 32 本のダウンロードと 1 本の 64 B エコーを同時に実行します。各トンネルの転送量が異なるため、**同一通信量での遅延順位ではありません**。読み取り停止時の値は、別の接続が読み取りを停止した状態で独立した接続のエコーを測定したものです。P95 は測定した応答の約 95% が収まる時間です。RSS は負荷後の値で、ピーク値ではありません。

性能測定は計 86 回で、85 回成功、1 回タイムアウトでした。失敗した条件は下の逆方向・Nginx の詳細に記載しています。

<details>
<summary>接続準備時間、サンプル数と測定方法</summary>

制御セッション確立後に、転送用の接続が利用可能になるまでを測定しました。プロセス起動や制御セッションのハンドシェイクは含みません。各回のサンプル数は初回接続 1、後続接続 10、無負荷と読み取り停止時のエコーは各 200 です。

| トンネル | 初回接続（ms） | 後続接続 P95（ms） |
| --- | ---: | ---: |
| 直接接続（参考） | 0.575 | 0.291 |
| WS | 2.392 | 1.820 |
| WSS | 4.856 | 3.225 |
| HTTP/1.1 | 3.260 | 1.988 |
| HTTP/1.1 + TLS | 7.246 | 4.943 |
| HTTP/2 | 2.476 | 1.894 |
| HTTP/2 + TLS | 2.848 | 1.926 |
| WebTransport | 2.614 | 1.748 |

| トンネル | 混合サンプル数 最小 | 混合サンプル数 最大 | 混合 P95 最小（ms） | 混合 P95 最大（ms） |
| --- | ---: | ---: | ---: | ---: |
| 直接接続（参考） | 75 | 117 | 39.435 | 46.583 |
| WS | 25 | 26 | 145.610 | 215.106 |
| WSS | 25 | 28 | 139.617 | 216.855 |
| HTTP/1.1 | 21 | 29 | 154.749 | 320.196 |
| HTTP/1.1 + TLS | 23 | 24 | 154.037 | 229.849 |
| HTTP/2 | 265 | 279 | 11.982 | 12.655 |
| HTTP/2 + TLS | 291 | 296 | 11.184 | 11.478 |
| WebTransport | 772 | 827 | 6.199 | 6.667 |

エコーは応答後に次を送ります。表の P95 は各回の P95 の中央値であり、全サンプルをまとめた百分位ではありません。スループットはアプリケーションのバイト数から十進 Mbps で算出し、残りの転送時間も含めます。全二重は送受信の合計です。CPU は負荷生成器と転送先を含みません。直接接続にはトンネルプロセスがないため、リソース使用量は表示しません。

</details>

<details>
<summary>逆方向転送と 2 段 Nginx</summary>

負荷時間は 3 秒です。逆方向と UDP プロキシ条件は各 1 回、TCP の HTTP/2 プロキシ条件は TLS 有無とも各 3 回、他の TCP プロキシ条件は各 1 回です。逆方向ではサーバー側の待受からクライアント側の転送先に接続します。Nginx 1.28.0 の両段でパスを書き換えます。HTTP/2 はクライアントと外側のプロキシ間のみで、上流側は HTTP/1.1 です。TLS は外側で終端します。通常の HTTP プロキシは WebTransport を転送できないため「—」で示します。

**TCP 遅延（低いほど良好）**

| トンネル | 逆方向 混合 P95（ms） | Nginx 混合 P95（ms） |
| --- | ---: | ---: |
| WS | 154.719 | 367.844 |
| WSS | 158.036 | 295.046 |
| HTTP/1.1 | 160.036 | 410.484 |
| HTTP/1.1 + TLS | 233.639 | 247.442 |
| HTTP/2 | 17.686 | 18093.854 |
| HTTP/2 + TLS | 26.245 | — |
| WebTransport | 6.983 | — |

**TCP スループット（高いほど良好）**

| トンネル | 逆方向 ダウンロード（Mbps） | 逆方向 混合（Mbps） | Nginx ダウンロード（Mbps） | Nginx 混合（Mbps） |
| --- | ---: | ---: | ---: | ---: |
| WS | 13050.7 | 10115.9 | 6871.0 | 6064.0 |
| WSS | 11225.0 | 9809.6 | 8071.3 | 5903.7 |
| HTTP/1.1 | 13656.4 | 8758.3 | 6312.4 | 5520.0 |
| HTTP/1.1 + TLS | 9822.3 | 9103.4 | 7106.4 | 5920.6 |
| HTTP/2 | 9038.3 | 12297.9 | 6884.1 | 220.1 |
| HTTP/2 + TLS | 11383.2 | 10844.5 | 7550.4 | — |
| WebTransport | 1071.3 | 1001.7 | — | — |

HTTP/2 のプロキシ経由の飽和負荷では数秒の停止が発生し、完了した混合負荷のエコーは各回 3 件のみでした。HTTP/2 + TLS は 3 回中 1 回で 30 秒以内にデータを転送し終えられず失敗したため、混合負荷の集計値を「—」とし、成功した 2 回と失敗ログを残しています。少数サンプルの P95 は統計的に安定した値ではありません。

| トンネル | 逆方向サンプル数 | Nginx サンプル最小 | Nginx サンプル最大 |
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
<summary>UDP：各トンネル、逆方向転送と大きなパケット</summary>

UDP は転送対象のプロトコルです。送信元は 8 個、負荷時間は 3 秒です。通常は 1024 B、合計 20000 パケット/秒、1 バッチ最大 16 パケット、追加受信 350 ms。大きなパケットは 8192 B、合計 1000 パケット/秒、1 バッチ 1 パケット、追加受信 2 秒です。通常のプロキシなし条件は 3 回の中央値、その他は各 1 回です。直接接続の参考値には逆方向・プロキシ条件がなく、「—」で示します。

WebTransport は小さなパケットに QUIC Datagram、大きなパケットに信頼性のあるストリームを使用します。他のトンネルはストリームで転送します。スループットは負荷時間内の応答、RTT と未受信率は追加受信時間も含めます。**送信レート固定のため、UDP の最大帯域は測定していません**。信頼性のあるストリームでもエンドツーエンドの UDP 配送は保証されません。

**UDP 遅延（低いほど良好）**

| トンネル | 1024 B P95（ms） | 8192 B P95（ms） | 逆方向 P95（ms） | Nginx P95（ms） |
| --- | ---: | ---: | ---: | ---: |
| 直接接続（参考） | 2.386 | 1.288 | — | — |
| WS | 4.791 | 4.694 | 4.761 | 7.277 |
| WSS | 4.733 | 4.851 | 4.775 | 6.511 |
| HTTP/1.1 | 4.836 | 5.171 | 4.801 | 7.113 |
| HTTP/1.1 + TLS | 4.851 | 6.157 | 4.741 | 3.075 |
| HTTP/2 | 4.679 | 6.241 | 4.609 | 7.156 |
| HTTP/2 + TLS | 4.573 | 5.617 | 5.499 | 6.569 |
| WebTransport | 4.341 | 4.307 | 4.336 | — |

**UDP スループット（高いほど良好）**

| トンネル | 1024 B 応答（Mbps） | 8192 B 応答（Mbps） | 逆方向 応答（Mbps） | Nginx 応答（Mbps） |
| --- | ---: | ---: | ---: | ---: |
| 直接接続（参考） | 163.9 | 65.5 | — | — |
| WS | 163.6 | 65.5 | 163.9 | 163.9 |
| WSS | 163.6 | 65.4 | 163.7 | 163.9 |
| HTTP/1.1 | 163.9 | 65.5 | 163.9 | 163.9 |
| HTTP/1.1 + TLS | 163.9 | 65.5 | 163.6 | 163.9 |
| HTTP/2 | 163.6 | 65.5 | 163.9 | 163.9 |
| HTTP/2 + TLS | 163.7 | 65.5 | 163.8 | 163.9 |
| WebTransport | 163.9 | 65.5 | 163.9 | — |

**未受信率（通常条件は 3 回の最大値、外れ値も保持）**

| トンネル | 1024 B 未受信（%） | 8192 B 未受信（%） | 逆方向 未受信（%） | Nginx 未受信（%） |
| --- | ---: | ---: | ---: | ---: |
| 直接接続（参考） | 0.000 | 0.000 | — | — |
| WS | 0.000 | 0.000 | 0.035 | 0.000 |
| WSS | 0.000 | 0.000 | 0.000 | 0.027 |
| HTTP/1.1 | 0.000 | 0.000 | 0.000 | 0.000 |
| HTTP/1.1 + TLS | 0.000 | 0.000 | 0.000 | 0.000 |
| HTTP/2 | 0.030 | 0.000 | 0.000 | 0.000 |
| HTTP/2 + TLS | 0.000 | 0.000 | 0.020 | 0.000 |
| WebTransport | 0.000 | 0.000 | 0.000 | — |

</details>

<details>
<summary>検証範囲と詳細な記録</summary>

既存のローカル release 回帰テストは **成功 148 件、失敗 0 件** で、Clippy、書式チェック、ビルドも通っています。今回はさらに実際の Nginx を使う 3 件を実行し、パス書き換え、TLS、ハーフクローズ、アイドル時のハートビート、プロキシ再起動がすべて成功しました。

Linux / Windows の性能、実際の WAN、Ingress、本番の接続先、ランダムな損失、長期安定性は本表では測定していません。より高い並列数や帯域制限下の WebTransport の結果は別の記録に掲載し、この共通条件の比較には混ぜていません。

[条件別の全結果と生データ](benchmarks/results/channel-matrix-20261211/README.md) · [Nginx 機能テストログ](benchmarks/results/channel-matrix-20261211/nginx-validation.log) · [WebTransport 高並列・模擬回線の補足](docs/WEBTRANSPORT-FAIRNESS.md)

</details>

## 詳細ドキュメント

以下の詳細ガイドと設定サンプルのコメントは、現在 **簡体字中国語** です。

| 目的 | ドキュメント / サンプル |
| --- | --- |
| 両端を個別に設定 | [サーバー](config/server.yml) · [クライアント](config/client.yml) |
| 複数インスタンスやパラメーターの調整 | [同時実行](config/multi.yml) · [全設定（TLS を含む）](config/full.yml) |
| WebTransport を有効化 | [デプロイと制限](deploy/WEBTRANSPORT.md) · [サーバー](config/webtransport-server.yml) · [クライアント](config/webtransport-client.yml) |
| SOCKS5 動的プロキシを使う | [SOCKS5 の例](config/socks5.yml) |
| UDP を転送 | [UDP の設定と制限](deploy/UDP.md) |
| Linux で常駐実行 | [デプロイと systemd](deploy/LINUX.md) |
| Windows で実行 | [PowerShell での起動とリロード](deploy/WINDOWS-AMD64.md) |
| 性能の測定結果を確認 | [測定条件と結果](#性能とテスト) · [測定の生データ](benchmarks/results/channel-matrix-20261211/README.md) |
| ソースからビルド | [ビルド手順](docs/BUILDING.md) |
| リバースプロキシを使用 | [多段 Nginx](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| `/helloworld` 経由で 22 / 3000 / 3306 にアクセス | [デプロイ例](deploy/nbfeyy/DEPLOY.md) |

Nginx の各段で WebSocket Upgrade ヘッダーを転送し、リクエストとレスポンスのバッファリングを無効にしてください。プロキシのアイドルタイムアウトはハートビート間隔より長く設定します。テンプレートでは **ハートビート 15 秒 / タイムアウト 60 秒** を使用しています。
