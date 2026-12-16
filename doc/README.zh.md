# tgsrssr

> **T**elegram's **R**SS **R**ust — RSS 订阅 Telegram 推送 Bot

把 RSS/Atom 源的新条目定时推送到 Telegram 频道/群组，并对**微博、X (Twitter)、Telegram 频道**提供原生抓取。支持富媒体相册、内容筛选、消息反查、断点续发与持久化重试。

[English](../README.md) | **中文** | [Русский](README.ru.md) | [Español](README.es.md) | [日本語](README.ja.md) | [한국어](README.ko.md) | [Français](README.fr.md) | [Português](README.pt.md) | [Deutsch](README.de.md) | [العربية](README.ar.md)

## 效果展示

示例频道：[People's Daily](https://t.me/peoplesdailyzh)（微博）、[Elon Musk](https://t.me/elonmuskxtot)（X）、[Hack News](https://t.me/hackernewsyc)（RSS）。

## 为什么选 tgsrssr

- **原生平台抓取**：微博（长文全文、多图补全、视频 HD、投票转 Poll）、X（GraphQL 原图与最高码率视频）、Telegram 公开频道。
- **不丢消息**：发送失败先降级纯文本，仍失败进入 outbox 持久化重试（1 分钟→2 小时退避，72 小时放弃）。
- **富媒体管线**：图片/视频混排相册、GIF/文档处理、超限转文档、file_id 去重、流式下载。
- **富消息增强**：文本超单条上限（约 4094 可见字符）、带媒体文本超 1024 字符，或图片/视频（含转出的图片文档）超过 10 个时自动合并为一条富消息，失败回退分段/相册；需 Android/iOS 12.8+、Desktop 6.9.2+、macOS 12.9+、Web K（2026-07-03 后构建），旧客户端提示不支持。
- **多用户与权限分级**：单一管理员 + 白名单；频道归属按邀请者判定，平台 cookie 全局共享。
- **轻量部署**：Rust 单二进制 + SQLite，Docker 一键启动；常驻内存约 35 MB、CPU 接近 0；界面支持 10 种语言（English、中文、Русский、Español、日本語、한국어、Français、Português、Deutsch、العربية）。

## 快速开始

### 前置条件

- Docker + Docker Compose（推荐 Linux；`network_mode: host` 仅 Linux 原生支持）
- Telegram Bot Token（[TG@BotFather](https://t.me/BotFather)）
- Telegram API 凭据：api_id / api_hash（[my.telegram.org](https://my.telegram.org)）
- 你的 Telegram 用户 ID（[TG@userinfobot](https://t.me/userinfobot)）

### Docker（推荐）

```bash
cp compose.example.yaml compose.yaml
# 编辑 compose.yaml，填入 BOT_TOKEN、TG_API_ID、TG_API_HASH 和 ADMIN_USER_IDS（管理员，仅一个正整数）
docker compose pull
docker compose up -d
docker logs -f tgsrssr
```

从源码构建：注释 `image` 行、取消注释 `build: .`，再执行 `docker compose up -d --build`（首次约 5-10 分钟）。

### 静态二进制

从 [Releases](../../../releases) 下载 Linux tar.gz（x86_64 / aarch64，musl 静态，包名含 `-musl`）与 `SHA256SUMS`，校验后解压运行：

```bash
sha256sum -c --ignore-missing SHA256SUMS
tar xzf tgsrssr-vX.Y.Z-<arch>-musl.tar.gz
BOT_TOKEN=xxx TG_API_ID=12345 TG_API_HASH=xxx ADMIN_USER_IDS=123 ./tgsrssr
```

> 需自行安装 ffmpeg（视频缩略图/时长）。

### 首次使用

1. 私聊 Bot 发送 `/start`
2. 把 Bot 加入频道或群组（频道需发消息权限）
3. 在**私聊**中发送 `/sub <频道ID或@用户名> <RSS地址>`

所有命令仅限私聊使用；群组/频道只作为推送目标。

## 命令

| 命令 | 说明 |
|---|---|
| `/start` | 介绍与版本信息（同 `/about`） |
| `/set [频道]` | 频道管理面板 |
| `/list <频道>` | 查看频道订阅列表 |
| `/sub <频道> <url...>` | 添加订阅（可一次多个） |
| `/test <频道> <源地址> [条目序号]` | 立即推送指定源的某一条（0=最新） |
| `/find <TG消息链接>` | 按 TG 消息反查 RSS 条目；也可直接转发频道消息给 bot |
| `/cookies` | 平台登录 cookie 管理（仅管理员） |
| `/loget <日期>` | 获取指定日期的日志文件（仅管理员） |
| `/about` | 关于（版本信息） |

仅管理员与 `ALLOWED_USER_IDS` 白名单可用；管理员可在频道列表切换界面语言；`/cookies`、`/loget` 仅管理员可用，平台 cookie 由管理员配置后所有用户共享。
**所有命令与按钮面板仅限私聊**：群组/频道内的命令被静默忽略，`/find` 的转发消息也需在私聊操作；`/sub`、`/test`、`/list` 必须显式给出频道参数（`@用户名` 或数字 ID）。

**限制**：非管理员 `/sub`、`/test` 合共每分钟最多 10 次（管理员豁免）；单次 `/sub` 最多 10 个去重 URL；每频道默认最多 99 个订阅，非管理员每用户默认最多 300 个、平台源默认最多 20 个（均可配置为 0 = 不限）。超限整条拒绝。

## 支持的内容源

任意 RSS 2.0 / Atom 源（支持 ETag / Last-Modified 条件请求）与以下原生源：

| 平台 | 订阅地址 | 要求与能力 |
|---|---|---|
| 微博 | `https://weibo.com/u/<uid>` | 需登录 cookie；长文全文、多图补全（>9 张）、视频 HD、表情转 emoji、投票转 Poll 置顶、引用块、头条/直播封面 |
| X / Twitter | `https://x.com/<screen_name>` | 需 `auth_token` cookie；长推文全文、原图、最高码率视频，@/#/$ 自动超链，转推/引用以引用块呈现 |
| Telegram | `https://t.me/<channel>` | 仅公开频道、免登录；保留超链接，回复以引用块呈现 |

本地 RSSHub：SSRF 防护默认拒绝私网/回环地址，需在 `RSS_TRUSTED_PRIVATE_HOSTS` 精确配置 `host:port`（如 `rsshub:1200`）；该 allowlist 仅对管理员/受信用户生效（scope 默认 `admin`），不是通用私网白名单，`RSS_NO_PROXY` 只影响路由。条目内媒体仅在与订阅 feed 同源（scheme+host+port）时继承该 allowlist，公网 feed 无法借它访问内网。

## 频道管理面板（/set）

- 频道/源列表分页（每页 10 个），显示订阅数，源最新在前，停用源带 ⏸。
- 频道设置：推送间隔（默认 30 分钟）、内容模式、来源显示、媒体在下（仅影响图片/视频/动图说明位置）、链接预览；源级可逐项覆盖，与频道相同会自动清除覆盖（✏️/🔗）。
- 源操作：暂停/恢复、改名、内容筛选（源级黑/白名单，关键词用半角/全角逗号或分号分隔，匹配标题、不区分大小写）；频道页可一键恢复全部停用源。
- 退订管理：一键退订全部（确认后事务执行并发送结果）；频道列表底部可切换界面语言。

## 推送与媒体

- **内容模式**：`title_link` / `title_summary`（140 字摘要，只下载首个图片/视频）/ `title_content` / `title_only` / `content_only` / `media_only`；**来源显示**：`source` / `author` / `none`。
- 长文按可见长度分段（正文 4096 / 媒体说明 1024 UTF-16 码元），后续分段引用第一条；HTML 解析失败降级纯文本。
- 图片与视频可混排同一相册（每册最多 10 项、单条最多 30 项），GIF 单独发送；超限大图、长图及 sendPhoto 不支持的格式（AVIF/SVG/HEIC/TIFF 等）转文档保留原图（WebP/BMP 尺寸允许时按图片发送），转文档媒体成组发送。
- 流式下载防 OOM，内容哈希 + file_id 去重；视频自动附缩略图与时长；可选图片中转反代；视频超限降级纯文本并通知（`NOTIFY_OVERSIZED_MEDIA=false` 可关闭超限告警）。

## 可靠性与调度

- 连续抓取失败达阈值（默认 20 次）自动停源并通知；自愈任务每 5 分钟检查：抓取类停用冷却 3 小时后恢复，发送/队列满类停用冷却 15 分钟且 Telegram 可达时恢复。
- Outbox 持久化重试：1 分钟→2 小时指数退避，72 小时放弃；支持分段/op 级续发。
- 平台级健康监控：连续 2 轮全部源失败通知管理员，恢复后再次通知；平台限流（微博 403/429、X 429）触发平台级冷却（微博 15 分钟 / X 10 分钟），冷却期内跳过该平台源；媒体下载 5xx 重试（间隔 5 秒）、4xx 不重试，失败随条目跨轮重试至多 3 轮（含降级轮：前 2 轮失败顺延，第 3 轮仍失败即降级发送）。
- 定时任务：抓取（默认 5 分钟，按源间隔）、outbox 重试、自愈与 pending-op sweep（各 5 分钟）、清理（每小时）。
- 通知对象：频道属主（源停用、媒体失败/视频超限、入队/72h 放弃）、管理员（cookie 失效、平台异常与恢复）；Bot 被移出频道时软停用该频道并保留数据，重新添加后恢复（属主不变）。

## 配置参考（compose.yaml environment）

| 变量 | 说明 | 默认 |
|---|---|---|
| `BOT_TOKEN` | BotFather token（**必填**） | - |
| `TG_API_ID` | my.telegram.org 申请的应用 api_id（**必填**，正整数） | - |
| `TG_API_HASH` | my.telegram.org 申请的应用 api_hash（**必填**） | - |
| `TG_SESSION_PATH` | MTProto 会话文件路径（首次启动登录生成；含登录凭据，勿泄露/勿入库） | data/tgsrssr.session |
| `ADMIN_USER_IDS` | 管理员，**必须配置且只允许一个正整数**用户 ID；可用 /cookies、/loget，接收平台告警 | - |
| `ALLOWED_USER_IDS` | 用户白名单 ID，逗号分隔（可选；管理员隐式放行） | 空 |
| `BOT_PROXY` | Telegram（MTProto）代理：`http://`、`socks5://`、`socks5h://` 或 `t.me/proxy` 链接；空 = 直连 | 空 |
| `RSS_PROXY` | RSS/平台抓取与媒体下载代理（如 `socks5h://127.0.0.1:1080`；含 t.me） | 空 |
| `RSS_NO_PROXY` | 不走代理的域名（逗号分隔） | 空 |
| `RSS_TRUSTED_PRIVATE_HOSTS` | 受信私网源 allowlist，精确 `host:port`；仅管理员/受信用户可用，非通用白名单 | 空 |
| `RSS_TRUSTED_PRIVATE_SCOPE` | `admin` = 仅管理员；`allowed` = 管理员 + 白名单 | admin |
| `MAX_MEDIA_DOWNLOAD_MB` | 单文件媒体下载上限（MB，所有媒体类型统一；传输上限 2GB） | 100 |
| `NOTIFY_OVERSIZED_MEDIA` | 媒体超过单文件上限未推送时是否通知频道属主（超限视频及超限图片/文件）；`false` 仅记日志 | true |
| `MAX_SUBSCRIPTIONS_PER_CHAT` | 每频道订阅数上限（0 = 不限） | 99 |
| `DB_PATH` | SQLite 路径 | data/rss_bot.db |
| `MEDIA_DIR` | 媒体目录 | media |
| `LOG_DIR` | 日志目录 | logs |
| `RUST_LOG` | 日志级别（tracing EnvFilter） | info |

代理只由 `RSS_PROXY`/`BOT_PROXY` 控制：程序不读取 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY`、`NO_PROXY`；`BOT_PROXY` 仅覆盖 Telegram（MTProto）出站。完整可调项（代理、媒体、配额、日志等）见 [compose.example.yaml](../compose.example.yaml)。

## MTProto 与媒体上限

Bot 通过 MTProto 直连 Telegram：机器人单文件上传与下载上限均为 2GB（`MAX_VIDEO_FILE_BYTES`）。富消息附件与标准媒体一样从磁盘上传；媒体仍受 `MAX_MEDIA_DOWNLOAD_MB`（默认 100）与单条目 200MB 总量约束；下载按 magic/容器头校验，HTML 错误页与 HLS 清单不会作为媒体发送。

首次启动会用 `BOT_TOKEN` + `TG_API_ID`/`TG_API_HASH` 登录并写入 `TG_SESSION_PATH`（默认 `data/tgsrssr.session`）。该文件等同登录凭据：勿提交、勿公开；删除后下次启动会重新登录生成。

## 开发者

- Rust 1.96+；`cargo build --release --locked`；表结构见 [`migrations/`](../migrations/)。
- CI 在 tag push 时构建 amd64/arm64 镜像，并上传 Linux musl 静态二进制及合并的 `SHA256SUMS`；Docker 部署推荐 Linux，macOS/Windows 需 bridge 网络。

## 致谢

参考与数据来源：[RSSHub](https://github.com/DIYgod/RSSHub)、[RSS-to-Telegram-Bot](https://github.com/Rongronggg9/RSS-to-Telegram-Bot)、[yt-dlp](https://github.com/yt-dlp/yt-dlp)、[TwitterInternalAPIDocument](https://github.com/fa0311/TwitterInternalAPIDocument)、[CPython](https://github.com/python/cpython)。运行时依赖：[vaegram](https://github.com/rjriajul/vaegram)、[feed-rs](https://github.com/feed-rs/feed-rs)、[reqwest](https://github.com/seanmonstar/reqwest)、[SQLx](https://github.com/launchbadge/sqlx)、[SQLite](https://www.sqlite.org/)、[Tokio](https://github.com/tokio-rs/tokio)、[Serde](https://github.com/serde-rs/serde)、[tracing](https://github.com/tokio-rs/tracing)。部署与工具：[FFmpeg](https://ffmpeg.org/)、[cross](https://github.com/cross-rs/cross)。其余依赖见 [Cargo.toml](../Cargo.toml)。

## 许可

基于 MIT 许可发布，见 [LICENSE](../LICENSE)。
