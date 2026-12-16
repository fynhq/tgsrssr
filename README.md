# tgsrssr

> **T**elegram's **R**SS **R**ust — an RSS subscription Telegram push bot

Periodically pushes new entries from RSS/Atom feeds to Telegram channels/groups, with **native fetching for Weibo, X (Twitter), and Telegram channels**. Includes rich media albums, content filtering, message reverse lookup, resumable sending, and persistent retries.

**English** | [中文](doc/README.zh.md) | [Русский](doc/README.ru.md) | [Español](doc/README.es.md) | [日本語](doc/README.ja.md) | [한국어](doc/README.ko.md) | [Français](doc/README.fr.md) | [Português](doc/README.pt.md) | [Deutsch](doc/README.de.md) | [العربية](doc/README.ar.md)

## Showcase

Example channels: [People's Daily](https://t.me/peoplesdailyzh) (Weibo), [Elon Musk](https://t.me/elonmuskxtot) (X), [Hack News](https://t.me/hackernewsyc) (RSS).

## Why tgsrssr

- **Native platform fetching**: Weibo (full long-form text, multi-image completion, HD video, polls → TG Poll), X (GraphQL original images and highest-bitrate video), public Telegram channels.
- **No message loss**: failed sends fall back to plain text, then enter a persistent outbox (1 min → 2 h backoff, abandoned after 72 h).
- **Rich media pipeline**: mixed photo/video albums, GIF/document handling, oversized media → documents, file_id dedup, streaming downloads.
- **Rich-message enhancement**: text over the single-message limit (about 4,094 visible chars), media posts over 1,024 characters, or more than 10 photos/videos (including image documents) are combined into one rich message, falling back to the split/album path on failure. Requires Android/iOS 12.8+, Desktop 6.9.2+, macOS 12.9+, and Web K builds from 2026-07-03 or later; older clients show an unsupported message.
- **Multi-user + admin tiers**: one admin + whitelist; channel ownership by inviter; shared platform cookies.
- **Lightweight deployment**: single Rust binary + SQLite, one-command Docker startup; about 35 MB resident memory and near-zero CPU; 10 UI languages: English, 中文, Русский, Español, 日本語, 한국어, Français, Português, Deutsch, العربية.

## Quick Start

### Prerequisites

- Docker + Docker Compose (Linux recommended; `network_mode: host` is Linux-only)
- A Telegram Bot Token ([TG@BotFather](https://t.me/BotFather))
- Telegram API credentials: api_id / api_hash ([my.telegram.org](https://my.telegram.org))
- Your Telegram user ID ([TG@userinfobot](https://t.me/userinfobot))

### Docker (recommended)

```bash
cp compose.example.yaml compose.yaml
# Edit compose.yaml: set BOT_TOKEN, TG_API_ID, TG_API_HASH and ADMIN_USER_IDS (exactly one positive admin ID)
docker compose pull
docker compose up -d
docker logs -f tgsrssr
```

Build from source: comment out `image`, uncomment `build: .`, then run `docker compose up -d --build` (~5-10 minutes on first run).

### Static binary

Download a Linux tar.gz from [Releases](../../releases) (x86_64 / aarch64, musl static; the archive name includes `-musl`) plus `SHA256SUMS`, verify, then extract and run:

```bash
sha256sum -c --ignore-missing SHA256SUMS
tar xzf tgsrssr-vX.Y.Z-<arch>-musl.tar.gz
BOT_TOKEN=xxx TG_API_ID=12345 TG_API_HASH=xxx ADMIN_USER_IDS=123 ./tgsrssr
```

> ffmpeg must be installed separately (video thumbnails/duration).

### First use

1. Send `/start` to the bot in a private chat
2. Add the bot to your channel or group (channels need permission to post)
3. Send `/sub <channel ID or @username> <RSS URL>` **in a private chat**

All commands are private-chat only; groups/channels are push targets.

## Commands

| Command | Description |
|---|---|
| `/start` | Intro and version info (same as `/about`) |
| `/set [channel]` | Channel management panel |
| `/list <channel>` | View channel subscription list |
| `/sub <channel> <url...>` | Add subscriptions (multiple at once) |
| `/test <channel> <feed URL> [entry index]` | Immediately push one entry from a feed (0 = latest) |
| `/find <TG message link>` | Reverse-lookup an RSS entry from a TG message; forwarded channel messages also work |
| `/cookies` | Platform login cookie management (admin only) |
| `/loget <date>` | Get the log file for a specific date (admin only) |
| `/about` | About (version info) |

Only the admin and `ALLOWED_USER_IDS` whitelist can use the bot; the admin can switch the UI language from the channel list; `/cookies` and `/loget` are admin-only, and platform cookies configured by the admin are shared by all users.
**All commands and inline panels are private-chat only**: commands typed in groups/channels are silently ignored, and forwarding a channel message for `/find` must also happen in a private chat. `/sub`, `/test`, and `/list` must name the channel explicitly (`@username` or numeric ID).

**Limits**: non-admin `/sub` and `/test` share a 10-per-minute limit (admins are exempt); one `/sub` accepts at most 10 deduplicated URLs; each channel defaults to at most 99 subscriptions, and non-admin users default to at most 300 total and 20 platform sources (configurable, 0 = unlimited). Over-limit commands are rejected as a whole.

## Supported Sources

Any RSS 2.0 / Atom feed (with ETag / Last-Modified conditional requests), plus these native sources:

| Platform | Subscribe URL | Requirements and capabilities |
|---|---|---|
| Weibo | `https://weibo.com/u/<uid>` | Login cookie required; full long-form text, multi-image completion (>9), HD video, emoji conversion, polls → pinned TG Poll, blockquotes, article/live covers |
| X / Twitter | `https://x.com/<screen_name>` | `auth_token` cookie required; full long tweets, original images, highest-bitrate video, auto-linked @/#/$, retweets/quotes as blockquotes |
| Telegram | `https://t.me/<channel>` | Public channels only, no login; hyperlinks preserved, replies as blockquotes |

Local RSSHub: SSRF protection rejects private/loopback addresses by default; add the exact `host:port` to `RSS_TRUSTED_PRIVATE_HOSTS` (e.g. `rsshub:1200`). This allowlist applies only to the admin/trusted users (scope defaults to `admin`) and is not a general private-network allowlist; `RSS_NO_PROXY` only affects routing. Entry media inherits the allowlist only when it is same-origin with the subscribed feed (scheme+host+port); a public feed cannot use it to reach the internal network.

## Channel Management Panel (/set)

- Paginated channel/source lists (10 per page) with subscription counts; newest sources first; paused sources marked ⏸.
- Channel settings: interval (default 30 min), content mode, source display, media below (affects photo/video/animation captions only), link preview; per-source overrides, cleared by choosing the channel value (✏️/🔗 markers).
- Source actions: pause/resume, rename, content filter (per-source blacklist/whitelist; keywords separated by half-width/full-width commas or semicolons, matched against titles, case-insensitive); the channel page can resume all paused sources at once.
- Unsubscribe management: bulk unsubscribe runs immediately after confirmation and sends a text result notice; the channel list has a language switch.

## Push & Media

- **Content modes**: `title_link` / `title_summary` (140-char summary, downloads only the first image/video) / `title_content` / `title_only` / `content_only` / `media_only`; **source display**: `source` / `author` / `none`.
- Long text is split by visible length (body 4096 / media caption 1024 UTF-16 code units); later parts reply to the first; HTML parse failures fall back to plain text.
- Photos and videos can share one album (max 10 per album, 30 per entry); GIFs are sent separately. Oversized/long images and formats not supported by sendPhoto (AVIF, SVG, HEIC, TIFF, etc.) are sent as documents to preserve the original (WebP/BMP are sent as photos when dimensions allow); document media is grouped.
- Streaming downloads avoid OOM; content hash + file_id dedup; videos include thumbnails and duration; optional image relay proxy; oversized videos fall back to text with a notice (`NOTIFY_OVERSIZED_MEDIA=false` mutes oversized-media notices).

## Reliability & Scheduling

- A source is auto-disabled after consecutive fetch failures (default 20) with a notice; the self-heal job checks every 5 minutes: fetch disables resume after a 3-hour cooldown, while send/outbox-full disables resume after 15 minutes once Telegram is reachable.
- Persistent outbox retry: 1 min → 2 h exponential backoff, abandoned after 72 h; segment/op-level resumption.
- Platform health monitoring: two consecutive all-source failure rounds notify the admin, and recovery notifies again; platform rate limits (Weibo 403/429, X 429) trigger a platform-wide cooldown (Weibo 15 min / X 10 min) that skips that platform's sources until it expires; media downloads retry on 5xx (5 s interval) but not 4xx; failed entries get up to 3 fetch rounds including the degrade round (rounds 1–2 defer, round 3 degrades on failure).
- Scheduled jobs: fetch (default 5 min, per-source interval), outbox retry, self-heal, and pending-op sweep (5 min each), cleanup (hourly).
- Notifications: channel owner (source disabled, media failure/oversized video, queued/72h abandoned) and admin (cookie expiry, platform errors/recovery); removing the bot from a channel soft-disables it and keeps its data, so re-adding restores the original owner and subscriptions.

## Configuration Reference (compose.yaml environment)

| Variable | Description | Default |
|---|---|---|
| `BOT_TOKEN` | BotFather token (**required**) | - |
| `TG_API_ID` | Application api_id from my.telegram.org (**required**, positive integer) | - |
| `TG_API_HASH` | Application api_hash from my.telegram.org (**required**) | - |
| `TG_SESSION_PATH` | MTProto session file path (written on first login; a login credential — keep private, never commit) | data/tgsrssr.session |
| `ADMIN_USER_IDS` | Admin, **required, exactly one positive** user ID; can use /cookies and /loget, receives platform alerts | - |
| `ALLOWED_USER_IDS` | Whitelisted user IDs, comma-separated (optional; admin is implicitly allowed) | empty |
| `BOT_PROXY` | Telegram (MTProto) proxy: `http://`, `socks5://`, `socks5h://`, or a `t.me/proxy` link; empty = direct | empty |
| `RSS_PROXY` | Proxy for RSS/platform fetches and media downloads (e.g. `socks5h://127.0.0.1:1080`; includes t.me) | empty |
| `RSS_NO_PROXY` | Domains bypassing the proxy (comma-separated) | empty |
| `RSS_TRUSTED_PRIVATE_HOSTS` | Trusted private-source allowlist, exact `host:port`; admin/trusted users only, not a general allowlist | empty |
| `RSS_TRUSTED_PRIVATE_SCOPE` | `admin` = admin only; `allowed` = admin + whitelist | admin |
| `MAX_MEDIA_DOWNLOAD_MB` | Per-file media download limit (MB, all media types; transport cap is 2GB) | 100 |
| `NOTIFY_OVERSIZED_MEDIA` | Notify the channel owner when media exceeds the per-file limit and is not pushed (oversized videos and images/files); `false` logs only | true |
| `MAX_SUBSCRIPTIONS_PER_CHAT` | Subscriptions per channel (0 = unlimited) | 99 |
| `DB_PATH` | SQLite path | data/rss_bot.db |
| `MEDIA_DIR` | Media directory | media |
| `LOG_DIR` | Log directory | logs |
| `RUST_LOG` | Log level (tracing EnvFilter) | info |

Proxies are controlled only by `RSS_PROXY`/`BOT_PROXY`: `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, and `NO_PROXY` are ignored; `BOT_PROXY` covers Telegram (MTProto) egress only. See [compose.example.yaml](compose.example.yaml) for the full set of tunables (proxy, media, quotas, logging, etc.).

## MTProto, Limits, and Session

The bot talks to Telegram directly over MTProto. Bot uploads and downloads are capped at 2GB per file (`MAX_VIDEO_FILE_BYTES`). Rich-message attachments upload from disk like standard media; all media types are still gated by `MAX_MEDIA_DOWNLOAD_MB` (default 100) and a 200MB per-entry media cap; downloads are validated by magic bytes/container header, so HTML error pages and HLS manifests are never sent as media.

On first start the bot logs in with `BOT_TOKEN` plus `TG_API_ID`/`TG_API_HASH` and writes `TG_SESSION_PATH` (default `data/tgsrssr.session`). That file is the login credential: never commit or share it; deleting it triggers a fresh login on the next start.

## Developers

- Rust 1.96+; `cargo build --release --locked`; schema lives in [`migrations/`](migrations/).
- CI builds amd64/arm64 images on tag push and uploads Linux musl static binaries with a combined `SHA256SUMS`; Docker deployment is recommended on Linux, while macOS/Windows Docker Desktop requires bridge networking.

## Acknowledgements

References and data sources: [RSSHub](https://github.com/DIYgod/RSSHub), [RSS-to-Telegram-Bot](https://github.com/Rongronggg9/RSS-to-Telegram-Bot), [yt-dlp](https://github.com/yt-dlp/yt-dlp), [TwitterInternalAPIDocument](https://github.com/fa0311/TwitterInternalAPIDocument), [CPython](https://github.com/python/cpython). Runtime dependencies: [vaegram](https://github.com/rjriajul/vaegram), [feed-rs](https://github.com/feed-rs/feed-rs), [reqwest](https://github.com/seanmonstar/reqwest), [SQLx](https://github.com/launchbadge/sqlx), [SQLite](https://www.sqlite.org/), [Tokio](https://github.com/tokio-rs/tokio), [Serde](https://github.com/serde-rs/serde), [tracing](https://github.com/tokio-rs/tracing). Deployment and tooling: [FFmpeg](https://ffmpeg.org/), [cross](https://github.com/cross-rs/cross). See [Cargo.toml](Cargo.toml) for the remaining dependencies.

## License

Released under the MIT license. See [LICENSE](LICENSE).
