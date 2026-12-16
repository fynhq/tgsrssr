# tgsrssr

> **T**elegram's **R**SS **R**ust — RSS 購読を Telegram に配信する Bot

RSS/Atom フィードの新着エントリを Telegram のチャンネル/グループに定期的に配信します。**Weibo、X (Twitter)、Telegram チャンネルのネイティブ取得**に対応。リッチメディアのアルバム、コンテンツフィルター、メッセージの逆引き、分割再開送信、永続的な再試行を備えています。

[English](../README.md) | [中文](README.zh.md) | [Русский](README.ru.md) | [Español](README.es.md) | **日本語** | [한국어](README.ko.md) | [Français](README.fr.md) | [Português](README.pt.md) | [Deutsch](README.de.md) | [العربية](README.ar.md)

## ショーケース

サンプルチャンネル：[People's Daily](https://t.me/peoplesdailyzh)（Weibo）、[Elon Musk](https://t.me/elonmuskxtot)（X）、[Hack News](https://t.me/hackernewsyc)（RSS）。

## tgsrssr を選ぶ理由

- **プラットフォームのネイティブ取得**：Weibo（長文の全文、多画像の補完、HD 動画、投票 → TG Poll）、X（GraphQL の元画像と最高ビットレートの動画）、公開 Telegram チャンネル。
- **メッセージを失わない**：送信に失敗した場合はプレーンテキストにフォールバックし、それでも失敗すると永続的な outbox に入ります（1 分 → 2 時間のバックオフ、72 時間後に破棄）。
- **リッチメディアパイプライン**：写真/動画の混在アルバム、GIF/ドキュメントの扱い、サイズ超過メディアのドキュメント化、file_id による重複排除、ストリーミングダウンロード。
- **リッチメッセージの拡張**：テキストが 1 メッセージの上限（可視文字数で約 4,094 文字）を超える場合、メディア付き投稿のテキストが 1,024 文字を超える場合、または写真/動画（画像ドキュメントを含む）が 10 件を超える場合は、1 つのリッチメッセージにまとめられます。失敗時は分割/アルバムの経路にフォールバックします。Android/iOS 12.8+、Desktop 6.9.2+、macOS 12.9+、および 2026-07-03 以降にビルドされた Web K が必要です。古いクライアントではサポートされていないメッセージとして表示されます。
- **マルチユーザーと管理者階層**：管理者 1 名 + ホワイトリスト。チャンネルの所有権は招待者にひも付き、プラットフォームの cookie は共有されます。
- **軽量なデプロイ**：Rust 単一バイナリ + SQLite、Docker でワンコマンド起動。常駐メモリは約 35 MB、CPU はほぼゼロ。UI は 10 言語：English、中文、Русский、Español、日本語、한국어、Français、Português、Deutsch、العربية。

## クイックスタート

### 前提条件

- Docker + Docker Compose（Linux を推奨；`network_mode: host` は Linux 専用）
- Telegram Bot Token（[TG@BotFather](https://t.me/BotFather)）
- Telegram API の認証情報：api_id / api_hash（[my.telegram.org](https://my.telegram.org)）
- Telegram のユーザー ID（[TG@userinfobot](https://t.me/userinfobot)）

### Docker（推奨）

```bash
cp compose.example.yaml compose.yaml
# compose.yaml を編集：BOT_TOKEN、TG_API_ID、TG_API_HASH、ADMIN_USER_IDS（正の管理者 ID をちょうど 1 つ）を設定
docker compose pull
docker compose up -d
docker logs -f tgsrssr
```

ソースからビルド：`image` をコメントアウトし、`build: .` のコメントを外してから、`docker compose up -d --build` を実行します（初回は約 5〜10 分）。

### 静的バイナリ

[Releases](../../../releases) から Linux 用 tar.gz（x86_64 / aarch64、musl 静的、アーカイブ名に `-musl` を含む）と `SHA256SUMS` をダウンロードして検証し、展開して実行します：

```bash
sha256sum -c --ignore-missing SHA256SUMS
tar xzf tgsrssr-vX.Y.Z-<arch>-musl.tar.gz
BOT_TOKEN=xxx TG_API_ID=12345 TG_API_HASH=xxx ADMIN_USER_IDS=123 ./tgsrssr
```

> ffmpeg は別途インストールが必要です（動画のサムネイル/長さ）。

### 初回利用

1. Bot にプライベートチャットで `/start` を送信
2. Bot をチャンネルまたはグループに追加（チャンネルには投稿権限が必要）
3. **プライベートチャットで** `/sub <チャンネル ID または @username> <RSS URL>` を送信

すべてのコマンドはプライベートチャット専用です。グループ/チャンネルは配信先としてのみ使用します。

## コマンド

| コマンド | 説明 |
|---|---|
| `/start` | 紹介とバージョン情報（`/about` と同じ） |
| `/set [チャンネル]` | チャンネル管理パネル |
| `/list <チャンネル>` | チャンネルの購読一覧を表示 |
| `/sub <チャンネル> <URL...>` | 購読を追加（複数まとめて可） |
| `/test <チャンネル> <フィード URL> [エントリ番号]` | フィードからエントリを 1 件すぐに配信（0 = 最新） |
| `/find <TG メッセージリンク>` | TG メッセージから RSS エントリを逆引き。転送されたチャンネルメッセージでも可 |
| `/cookies` | プラットフォームのログイン cookie 管理（管理者専用） |
| `/loget <日付>` | 指定日のログファイルを取得（管理者専用） |
| `/about` | この Bot について（バージョン情報） |

Bot を利用できるのは管理者と `ALLOWED_USER_IDS` ホワイトリストのみです。管理者はチャンネル一覧から UI 言語を切り替えられます。`/cookies` と `/loget` は管理者専用で、管理者が設定したプラットフォーム cookie は全ユーザーで共有されます。
**すべてのコマンドとインラインパネルはプライベートチャット専用です**：グループ/チャンネルで入力されたコマンドは黙って無視され、`/find` でチャンネルメッセージを転送する場合もプライベートチャットで行う必要があります。`/sub`、`/test`、`/list` ではチャンネルを明示的に指定してください（`@username` または数値 ID）。

**制限**：非管理者の `/sub` と `/test` は合計で 1 分あたり 10 回まで（管理者は対象外）。1 回の `/sub` では重複を除いて最大 10 件の URL を受け付けます。各チャンネルはデフォルトで最大 99 件の購読、非管理者ユーザーはデフォルトで合計最大 300 件、プラットフォームソースは最大 20 件（設定可能、0 = 無制限）。上限を超えたコマンドは全体が拒否されます。

## 対応ソース

あらゆる RSS 2.0 / Atom フィード（ETag / Last-Modified の条件付きリクエストに対応）に加え、以下のネイティブソースに対応します：

| プラットフォーム | 購読 URL | 要件と機能 |
|---|---|---|
| Weibo | `https://weibo.com/u/<uid>` | ログイン cookie が必要；長文の全文、9 枚超の画像の補完、HD 動画、絵文字の変換、投票 → ピン留め TG Poll、引用ブロック、記事/ライブのカバー |
| X / Twitter | `https://x.com/<screen_name>` | `auth_token` cookie が必要；長いツイートの全文、元画像、最高ビットレートの動画、@/#/$ の自動リンク、リツイート/引用は引用ブロックとして表示 |
| Telegram | `https://t.me/<channel>` | 公開チャンネルのみ、ログイン不要；ハイパーリンクを保持、返信は引用ブロックとして表示 |

ローカル RSSHub：SSRF 保護により、デフォルトでプライベート/ループバックアドレスを拒否します。`RSS_TRUSTED_PRIVATE_HOSTS` に正確な `host:port` を追加してください（例：`rsshub:1200`）。この allowlist は管理者/信頼済みユーザーにのみ適用され（scope のデフォルトは `admin`）、一般的なプライベートネットワーク用の allowlist ではありません。`RSS_NO_PROXY` はルーティングにのみ影響します。エントリのメディアがこの allowlist を継承するのは、購読中のフィードと同一オリジン（scheme+host+port）の場合のみで、公開フィードがこれを使って内部ネットワークに到達することはできません。

## チャンネル管理パネル（/set）

- チャンネル/ソース一覧はページ分割（1 ページ 10 件）で、購読数を表示。ソースは新しい順で、一時停止中のソースには ⏸ が付きます。
- チャンネル設定：間隔（デフォルト 30 分）、コンテンツモード、ソース表示、メディアを下に（写真/動画/アニメーションのキャプションにのみ影響）、リンクプレビュー。ソース単位で上書きでき、チャンネルと同じ値を選ぶと上書きが解除されます（✏️/🔗 マーカー）。
- ソースの操作：一時停止/再開、名前の変更、コンテンツフィルター（ソース単位のブラックリスト/ホワイトリスト。キーワードは半角/全角のカンマまたはセミコロンで区切り、タイトルと照合、大文字と小文字は区別しない）。チャンネルページから一時停止中のソースを一括で再開できます。
- 購読解除の管理：一括購読解除は確認後すぐに実行され、結果をテキストで通知します。チャンネル一覧に言語の切り替えがあります。

## 配信とメディア

- **コンテンツモード**：`title_link` / `title_summary`（140 文字の要約、最初の画像/動画のみダウンロード）/ `title_content` / `title_only` / `content_only` / `media_only`；**ソース表示**：`source` / `author` / `none`。
- 長文は可視長で分割されます（本文 4096 / メディアキャプション 1024 UTF-16 コードユニット）。後続のパートは最初のパートへの返信になります。HTML の解析に失敗した場合はプレーンテキストにフォールバックします。
- 写真と動画は 1 つのアルバムにまとめられます（1 アルバム最大 10 件、1 エントリ最大 30 件）。GIF は個別に送信されます。サイズ超過/長い画像や sendPhoto が対応しない形式（AVIF、SVG、HEIC、TIFF など）は元の画質を保つためドキュメントとして送信されます（WebP/BMP は寸法が許せば写真として送信）。ドキュメント化されたメディアはグループ化されます。
- ストリーミングダウンロードで OOM を防止。コンテンツハッシュ + file_id で重複排除。動画にはサムネイルと長さが付きます。オプションの画像リレープロキシ。サイズ超過の動画は通知付きでテキストにフォールバックします（`NOTIFY_OVERSIZED_MEDIA=false` でサイズ超過メディアの通知を消音）。

## 信頼性とスケジューリング

- ソースは連続取得失敗（デフォルト 20 回）で自動無効化され、通知が送られます。セルフヒールジョブは 5 分ごとに確認します：取得系の無効化は 3 時間のクールダウン後に再開し、送信/outbox 満杯の無効化は Telegram に到達可能になってから 15 分後に再開します。
- 永続的な outbox による再試行：1 分 → 2 時間の指数バックオフ、72 時間後に破棄。セグメント/op 単位での再開に対応。
- プラットフォームのヘルス監視：全ソースの失敗が 2 ラウンド連続すると管理者に通知し、復旧時にも再通知します。プラットフォームのレート制限（Weibo 403/429、X 429）はプラットフォーム全体のクールダウンを引き起こし（Weibo 15 分 / X 10 分）、期限切れまでそのプラットフォームのソースをスキップします。メディアのダウンロードは 5xx で再試行（間隔 5 秒）、4xx では再試行しません。失敗したエントリは縮退ラウンドを含めて最大 3 回の取得ラウンドが与えられます（ラウンド 1〜2 は延期、ラウンド 3 は失敗時に縮退）。
- 定期ジョブ：取得（デフォルト 5 分、ソースごとの間隔）、outbox 再試行、セルフヒール、pending-op スイープ（いずれも 5 分）、クリーンアップ（毎時）。
- 通知：チャンネル所有者（ソースの無効化、メディア失敗/動画サイズ超過、キュー投入/72 時間後の破棄）と管理者（cookie の期限切れ、プラットフォームのエラー/復旧）。Bot をチャンネルから削除するとそのチャンネルはソフト無効化されデータは保持されるため、再追加すると元の所有者と購読が復元されます。

## 設定リファレンス（compose.yaml の環境変数）

| 変数 | 説明 | デフォルト |
|---|---|---|
| `BOT_TOKEN` | BotFather のトークン（**必須**） | - |
| `TG_API_ID` | my.telegram.org で取得したアプリの api_id（**必須**、正の整数） | - |
| `TG_API_HASH` | my.telegram.org で取得したアプリの api_hash（**必須**） | - |
| `TG_SESSION_PATH` | MTProto セッションファイルのパス（初回ログイン時に書き込み。ログイン認証情報のため非公開にし、絶対にコミットしない） | data/tgsrssr.session |
| `ADMIN_USER_IDS` | 管理者。**必須で、正のユーザー ID をちょうど 1 つ**。`/cookies` と `/loget` を使用でき、プラットフォームのアラートを受け取ります | - |
| `ALLOWED_USER_IDS` | ホワイトリストのユーザー ID（カンマ区切り、任意。管理者は暗黙的に許可） | empty |
| `BOT_PROXY` | Telegram（MTProto）プロキシ：`http://`、`socks5://`、`socks5h://`、または `t.me/proxy` リンク。空 = 直接接続 | empty |
| `RSS_PROXY` | RSS/プラットフォームの取得とメディアダウンロード用プロキシ（例：`socks5h://127.0.0.1:1080`、t.me を含む） | empty |
| `RSS_NO_PROXY` | プロキシを迂回するドメイン（カンマ区切り） | empty |
| `RSS_TRUSTED_PRIVATE_HOSTS` | 信頼済みプライベートソースの allowlist（正確な `host:port`）。管理者/信頼済みユーザーのみ対象で、一般的な allowlist ではない | empty |
| `RSS_TRUSTED_PRIVATE_SCOPE` | `admin` = 管理者のみ；`allowed` = 管理者 + ホワイトリスト | admin |
| `MAX_MEDIA_DOWNLOAD_MB` | ファイルあたりのメディアダウンロード上限（MB、すべてのメディア種別。転送上限は 2GB） | 100 |
| `NOTIFY_OVERSIZED_MEDIA` | メディアがファイルあたりの上限を超えて配信されない場合にチャンネル所有者へ通知（サイズ超過の動画および画像/ファイル）。`false` ではログのみ | true |
| `MAX_SUBSCRIPTIONS_PER_CHAT` | チャンネルあたりの購読数（0 = 無制限） | 99 |
| `DB_PATH` | SQLite のパス | data/rss_bot.db |
| `MEDIA_DIR` | メディアディレクトリ | media |
| `LOG_DIR` | ログディレクトリ | logs |
| `RUST_LOG` | ログレベル（tracing の EnvFilter） | info |

プロキシは `RSS_PROXY`/`BOT_PROXY` によってのみ制御されます：`HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY`、`NO_PROXY` は無視されます。`BOT_PROXY` は Telegram（MTProto）のアウトバウンドのみを対象とします。調整可能な項目の完全な一覧（プロキシ、メディア、クォータ、ログなど）は [compose.example.yaml](../compose.example.yaml) を参照してください。

## MTProto、上限、セッション

Bot は MTProto で Telegram と直接通信します。Bot のアップロードとダウンロードは 1 ファイルあたり 2GB が上限です（`MAX_VIDEO_FILE_BYTES`）。リッチメッセージの添付ファイルは標準メディアと同様にディスクからアップロードされます。すべてのメディア種別は引き続き `MAX_MEDIA_DOWNLOAD_MB`（デフォルト 100）と 1 エントリあたり 200MB のメディア上限の対象です。ダウンロードはマジックバイト/コンテナヘッダで検証されるため、HTML のエラーページや HLS マニフェストがメディアとして送信されることはありません。

初回起動時、Bot は `BOT_TOKEN` と `TG_API_ID`/`TG_API_HASH` でログインし、`TG_SESSION_PATH`（デフォルト `data/tgsrssr.session`）を書き込みます。このファイルはログイン認証情報です：絶対にコミットしたり共有したりしないでください。削除すると次の起動時に新規ログインが行われます。

## 開発者

- Rust 1.96+；`cargo build --release --locked`；スキーマは [`migrations/`](../migrations/) にあります。
- CI はタグのプッシュ時に amd64/arm64 イメージをビルドし、Linux musl 静的バイナリと統合された `SHA256SUMS` をアップロードします。Linux では Docker デプロイを推奨しますが、macOS/Windows の Docker Desktop ではブリッジネットワークが必要です。

## 謝辞

参考とデータソース：[RSSHub](https://github.com/DIYgod/RSSHub)、[RSS-to-Telegram-Bot](https://github.com/Rongronggg9/RSS-to-Telegram-Bot)、[yt-dlp](https://github.com/yt-dlp/yt-dlp)、[TwitterInternalAPIDocument](https://github.com/fa0311/TwitterInternalAPIDocument)、[CPython](https://github.com/python/cpython)。実行時依存：[vaegram](https://github.com/rjriajul/vaegram)、[feed-rs](https://github.com/feed-rs/feed-rs)、[reqwest](https://github.com/seanmonstar/reqwest)、[SQLx](https://github.com/launchbadge/sqlx)、[SQLite](https://www.sqlite.org/)、[Tokio](https://github.com/tokio-rs/tokio)、[Serde](https://github.com/serde-rs/serde)、[tracing](https://github.com/tokio-rs/tracing)。デプロイとツール：[FFmpeg](https://ffmpeg.org/)、[cross](https://github.com/cross-rs/cross)。その他の依存は [Cargo.toml](../Cargo.toml) を参照してください。

## ライセンス

MIT ライセンスで公開されています。[LICENSE](../LICENSE) を参照してください。
