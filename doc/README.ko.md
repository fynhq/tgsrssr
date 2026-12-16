# tgsrssr

> **T**elegram's **R**SS **R**ust — RSS 구독 Telegram 푸시 Bot

RSS/Atom 피드의 새 항목을 Telegram 채널/그룹으로 주기적으로 푸시하며, **웨이보, X (Twitter), Telegram 채널에 대한 네이티브 가져오기**를 지원합니다. 리치 미디어 앨범, 콘텐츠 필터링, 메시지 역조회, 이어보내기, 영구 재시도를 포함합니다.

[English](../README.md) | [中文](README.zh.md) | [Русский](README.ru.md) | [Español](README.es.md) | [日本語](README.ja.md) | **한국어** | [Français](README.fr.md) | [Português](README.pt.md) | [Deutsch](README.de.md) | [العربية](README.ar.md)

## 쇼케이스

예시 채널: [People's Daily](https://t.me/peoplesdailyzh) (웨이보), [Elon Musk](https://t.me/elonmuskxtot) (X), [Hack News](https://t.me/hackernewsyc) (RSS).

## 왜 tgsrssr인가

- **네이티브 플랫폼 가져오기**: 웨이보 (장문 전문, 다중 이미지 채움, HD 동영상, 투표 → TG Poll), X (GraphQL 원본 이미지 및 최고 비트레이트 동영상), 공개 Telegram 채널.
- **메시지 손실 없음**: 전송 실패 시 일반 텍스트로 폴백하고, 그래도 실패하면 영구 outbox에 들어가 재시도합니다 (1분 → 2시간 백오프, 72시간 후 포기).
- **리치 미디어 파이프라인**: 사진/동영상 혼합 앨범, GIF/문서 처리, 용량 초과 미디어 → 문서, file_id 중복 제거, 스트리밍 다운로드.
- **리치 메시지 강화**: 텍스트가 단일 메시지 한도(약 4,094 표시 문자)를 초과하거나, 미디어 게시물이 1,024자를 초과하거나, 사진/동영상(이미지 문서 포함)이 10개를 초과하면 하나의 리치 메시지로 합쳐지며, 실패 시 분할/앨범 방식으로 폴백합니다. Android/iOS 12.8+, Desktop 6.9.2+, macOS 12.9+, 2026-07-03 이후 빌드된 Web K 이상이 필요하며, 구형 클라이언트에는 지원되지 않는 메시지가 표시됩니다.
- **다중 사용자 + 관리자 등급**: 관리자 1명 + 화이트리스트; 채널 소유권은 초대한 사람 기준; 플랫폼 cookie 공유.
- **경량 배포**: Rust 단일 바이너리 + SQLite, Docker 명령 하나로 시작; 상주 메모리 약 35 MB, CPU 거의 0; UI 10개 언어: English, 中文, Русский, Español, 日本語, 한국어, Français, Português, Deutsch, العربية.

## 빠른 시작

### 사전 준비

- Docker + Docker Compose (Linux 권장, `network_mode: host`는 Linux 전용)
- Telegram Bot Token ([TG@BotFather](https://t.me/BotFather))
- Telegram API 자격 증명: api_id / api_hash ([my.telegram.org](https://my.telegram.org))
- 회원님의 Telegram 사용자 ID ([TG@userinfobot](https://t.me/userinfobot))

### Docker (권장)

```bash
cp compose.example.yaml compose.yaml
# compose.yaml 편집: BOT_TOKEN, TG_API_ID, TG_API_HASH, ADMIN_USER_IDS(관리자, 양의 정수 하나만) 설정
docker compose pull
docker compose up -d
docker logs -f tgsrssr
```

소스에서 빌드: `image`를 주석 처리하고 `build: .`의 주석을 해제한 뒤 `docker compose up -d --build`를 실행합니다 (첫 실행 시 약 5-10분).

### 정적 바이너리

[Releases](../../../releases)에서 Linux tar.gz (x86_64 / aarch64, musl 정적, 아카이브 이름에 `-musl` 포함)와 `SHA256SUMS`를 다운로드해 검증한 뒤 압축을 풀고 실행합니다:

```bash
sha256sum -c --ignore-missing SHA256SUMS
tar xzf tgsrssr-vX.Y.Z-<arch>-musl.tar.gz
BOT_TOKEN=xxx TG_API_ID=12345 TG_API_HASH=xxx ADMIN_USER_IDS=123 ./tgsrssr
```

> ffmpeg는 별도로 설치해야 합니다 (동영상 썸네일/길이).

### 첫 사용

1. Bot과의 비공개 채팅에서 `/start` 전송
2. Bot을 채널이나 그룹에 추가 (채널은 게시 권한 필요)
3. **비공개 채팅에서** `/sub <채널 ID 또는 @username> <RSS URL>` 전송

모든 명령은 비공개 채팅 전용이며, 그룹/채널은 푸시 대상으로만 사용됩니다.

## 명령

| 명령 | 설명 |
|---|---|
| `/start` | 소개 및 버전 정보 (`/about`과 동일) |
| `/set [채널]` | 채널 관리 패널 |
| `/list <채널>` | 채널 구독 목록 보기 |
| `/sub <채널> <url...>` | 구독 추가 (한 번에 여러 개 가능) |
| `/test <채널> <피드 URL> [항목 번호]` | 피드에서 항목 하나를 즉시 푸시 (0 = 최신) |
| `/find <TG 메시지 링크>` | TG 메시지로 RSS 항목 역조회; 전달된 채널 메시지도 가능 |
| `/cookies` | 플랫폼 로그인 cookie 관리 (관리자 전용) |
| `/loget <날짜>` | 특정 날짜의 로그 파일 가져오기 (관리자 전용) |
| `/about` | 정보 (버전 정보) |

관리자와 `ALLOWED_USER_IDS` 화이트리스트만 Bot을 사용할 수 있으며, 관리자는 채널 목록에서 UI 언어를 전환할 수 있습니다. `/cookies`와 `/loget`은 관리자 전용이고, 관리자가 설정한 플랫폼 cookie는 모든 사용자가 공유합니다.
**모든 명령과 인라인 패널은 비공개 채팅 전용입니다**: 그룹/채널에서 입력한 명령은 조용히 무시되며, `/find`용 채널 메시지 전달도 비공개 채팅에서 해야 합니다. `/sub`, `/test`, `/list`는 채널을 명시적으로 지정해야 합니다 (`@username` 또는 숫자 ID).

**제한**: 비관리자의 `/sub`와 `/test`는 분당 10회 한도를 공유합니다 (관리자는 예외). `/sub` 한 번당 중복을 제거한 URL 최대 10개, 각 채널은 기본 최대 99개 구독, 비관리자 사용자는 기본 최대 전체 300개 및 플랫폼 소스 20개 (설정 가능, 0 = 무제한). 한도를 초과한 명령은 통째로 거부됩니다.

## 지원 소스

모든 RSS 2.0 / Atom 피드 (ETag / Last-Modified 조건부 요청 지원)와 다음 네이티브 소스:

| 플랫폼 | 구독 URL | 요구 사항 및 기능 |
|---|---|---|
| 웨이보 | `https://weibo.com/u/<uid>` | 로그인 cookie 필요; 장문 전문, 다중 이미지 채움 (>9), HD 동영상, 이모지 변환, 투표 → 고정 TG Poll, 인용 블록, 아티클/라이브 커버 |
| X / Twitter | `https://x.com/<screen_name>` | `auth_token` cookie 필요; 장문 트윗 전문, 원본 이미지, 최고 비트레이트 동영상, @/#/$ 자동 링크, 리트윗/인용을 인용 블록으로 표시 |
| Telegram | `https://t.me/<channel>` | 공개 채널 전용, 로그인 불필요; 하이퍼링크 유지, 답글을 인용 블록으로 표시 |

로컬 RSSHub: SSRF 보호가 기본적으로 사설/루프백 주소를 거부하므로, 정확한 `host:port`를 `RSS_TRUSTED_PRIVATE_HOSTS`에 추가하세요 (예: `rsshub:1200`). 이 허용 목록은 관리자/신뢰 사용자에게만 적용되고(scope 기본값 `admin`), 일반적인 사설 네트워크 허용 목록이 아닙니다. `RSS_NO_PROXY`는 라우팅에만 영향을 줍니다. 항목 미디어는 구독한 피드와 동일 출처(scheme+host+port)일 때만 이 허용 목록을 상속하며, 공개 피드는 이를 이용해 내부 네트워크에 접근할 수 없습니다.

## 채널 관리 패널 (/set)

- 페이지별 채널/소스 목록 (페이지당 10개)과 구독 수; 최신 소스가 먼저 표시되며 일시중지된 소스는 ⏸로 표시됩니다.
- 채널 설정: 간격 (기본 30분), 콘텐츠 모드, 출처 표시, 미디어 아래 배치 (사진/동영상/애니메이션 캡션에만 영향), 링크 미리보기; 소스별 재정의가 가능하며 채널 값을 선택하면 재정의가 해제됩니다 (✏️/🔗 표시).
- 소스 작업: 일시중지/재개, 이름 변경, 콘텐츠 필터 (소스별 블랙리스트/화이트리스트; 키워드는 반각/전각 쉼표 또는 세미콜론으로 구분하며 제목과 대조, 대소문자 무시); 채널 페이지에서 일시중지된 모든 소스를 한 번에 재개할 수 있습니다.
- 구독 취소 관리: 일괄 구독 취소는 확인 후 즉시 실행되고 텍스트 결과 알림을 보냅니다; 채널 목록에 언어 전환 기능이 있습니다.

## 푸시 및 미디어

- **콘텐츠 모드**: `title_link` / `title_summary` (140자 요약, 첫 번째 이미지/동영상만 다운로드) / `title_content` / `title_only` / `content_only` / `media_only`; **출처 표시**: `source` / `author` / `none`.
- 긴 텍스트는 표시 길이(본문 4096 / 미디어 캡션 1024 UTF-16 코드 단위) 기준으로 분할되며, 이후 부분은 첫 메시지에 답글로 전송됩니다; HTML 파싱 실패 시 일반 텍스트로 폴백합니다.
- 사진과 동영상은 하나의 앨범에 함께 담을 수 있습니다 (앨범당 최대 10개, 항목당 최대 30개); GIF는 별도로 전송됩니다. 용량 초과/장문 이미지와 sendPhoto가 지원하지 않는 형식(AVIF, SVG, HEIC, TIFF 등)은 원본을 보존하기 위해 문서로 전송됩니다 (WebP/BMP는 크기가 허용되면 사진으로 전송); 문서 미디어는 그룹으로 묶여 전송됩니다.
- 스트리밍 다운로드로 OOM 방지; 콘텐츠 해시 + file_id 중복 제거; 동영상에 썸네일과 길이 포함; 선택적 이미지 릴레이 프록시; 용량 초과 동영상은 안내와 함께 텍스트로 폴백합니다 (`NOTIFY_OVERSIZED_MEDIA=false`이면 초과 미디어 알림을 끕니다).

## 신뢰성 및 스케줄링

- 소스는 연속 가져오기 실패(기본 20회) 후 알림과 함께 자동 비활성화됩니다; 자가 복구 작업이 5분마다 확인합니다: 가져오기 관련 비활성화는 3시간 쿨다운 후 재개되고, 전송/outbox-full 비활성화는 Telegram에 도달할 수 있게 되면 15분 후 재개됩니다.
- 영구 outbox 재시도: 1분 → 2시간 지수 백오프, 72시간 후 포기; 세그먼트/op 수준 이어보내기.
- 플랫폼 상태 모니터링: 전체 소스 실패가 2라운드 연속되면 관리자에게 알리고 복구 시 다시 알립니다; 플랫폼 속도 제한 (웨이보 403/429, X 429)은 플랫폼 전체 쿨다운(웨이보 15분 / X 10분)을 유발하고 만료될 때까지 해당 플랫폼 소스를 건너뜁니다; 미디어 다운로드는 5xx에서 재시도(5초 간격)하지만 4xx에서는 재시도하지 않습니다; 실패한 항목은 저하 라운드를 포함해 최대 3회의 가져오기 라운드를 거칩니다 (1–2라운드는 연기, 3라운드에서 실패 시 저하 전송).
- 예약 작업: 가져오기 (기본 5분, 소스별 간격), outbox 재시도, 자가 복구, 대기 중 작업 정리 (각 5분), 정리 (매시간).
- 알림: 채널 소유자 (소스 비활성화, 미디어 실패/용량 초과 동영상, 대기열/72시간 포기) 및 관리자 (cookie 만료, 플랫폼 오류/복구); 채널에서 Bot을 제거하면 소프트 비활성화되고 데이터는 유지되므로 다시 추가하면 원래 소유자와 구독이 복원됩니다.

## 설정 참고 (compose.yaml environment)

| 변수 | 설명 | 기본값 |
|---|---|---|
| `BOT_TOKEN` | BotFather 토큰 (**필수**) | - |
| `TG_API_ID` | my.telegram.org에서 발급한 애플리케이션 api_id (**필수**, 양의 정수) | - |
| `TG_API_HASH` | my.telegram.org에서 발급한 애플리케이션 api_hash (**필수**) | - |
| `TG_SESSION_PATH` | MTProto 세션 파일 경로 (첫 로그인 시 기록; 로그인 자격 증명이므로 비공개 유지, 커밋 금지) | data/tgsrssr.session |
| `ADMIN_USER_IDS` | 관리자, **필수, 양의 정수 하나만**; /cookies와 /loget 사용 가능, 플랫폼 경고 수신 | - |
| `ALLOWED_USER_IDS` | 화이트리스트 사용자 ID, 쉼표로 구분 (선택; 관리자는 암묵적으로 허용) | empty |
| `BOT_PROXY` | Telegram (MTProto) 프록시: `http://`, `socks5://`, `socks5h://` 또는 `t.me/proxy` 링크; 비어 있음 = 직접 연결 | empty |
| `RSS_PROXY` | RSS/플랫폼 가져오기 및 미디어 다운로드용 프록시 (예: `socks5h://127.0.0.1:1080`; t.me 포함) | empty |
| `RSS_NO_PROXY` | 프록시를 우회할 도메인 (쉼표로 구분) | empty |
| `RSS_TRUSTED_PRIVATE_HOSTS` | 신뢰할 수 있는 사설 소스 허용 목록, 정확한 `host:port`; 관리자/신뢰 사용자 전용, 일반 허용 목록 아님 | empty |
| `RSS_TRUSTED_PRIVATE_SCOPE` | `admin` = 관리자 전용; `allowed` = 관리자 + 화이트리스트 | admin |
| `MAX_MEDIA_DOWNLOAD_MB` | 파일당 미디어 다운로드 한도 (MB, 모든 미디어 유형; 전송 상한 2GB) | 100 |
| `NOTIFY_OVERSIZED_MEDIA` | 미디어가 파일당 한도를 초과해 푸시되지 않을 때 채널 소유자에게 알림 (용량 초과 동영상 및 이미지/파일); `false`면 로그만 기록 | true |
| `MAX_SUBSCRIPTIONS_PER_CHAT` | 채널당 구독 수 (0 = 무제한) | 99 |
| `DB_PATH` | SQLite 경로 | data/rss_bot.db |
| `MEDIA_DIR` | 미디어 디렉터리 | media |
| `LOG_DIR` | 로그 디렉터리 | logs |
| `RUST_LOG` | 로그 레벨 (tracing EnvFilter) | info |

프록시는 `RSS_PROXY`/`BOT_PROXY`로만 제어됩니다: `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`는 무시되며, `BOT_PROXY`는 Telegram (MTProto) 아웃바운드만 담당합니다. 전체 조정 항목(프록시, 미디어, 할당량, 로깅 등)은 [compose.example.yaml](../compose.example.yaml)을 참고하세요.

## MTProto, 제한 및 세션

Bot은 MTProto로 Telegram과 직접 통신합니다. Bot의 업로드와 다운로드는 파일당 2GB로 제한됩니다 (`MAX_VIDEO_FILE_BYTES`). 리치 메시지 첨부 파일은 일반 미디어처럼 디스크에서 업로드되며, 모든 미디어 유형은 여전히 `MAX_MEDIA_DOWNLOAD_MB` (기본 100)와 항목당 200MB 미디어 한도의 제약을 받습니다. 다운로드는 매직 바이트/컨테이너 헤더로 검증되므로 HTML 오류 페이지나 HLS 매니페스트는 미디어로 전송되지 않습니다.

첫 시작 시 Bot은 `BOT_TOKEN`과 `TG_API_ID`/`TG_API_HASH`로 로그인하고 `TG_SESSION_PATH` (기본 `data/tgsrssr.session`)를 기록합니다. 이 파일은 로그인 자격 증명이므로 절대 커밋하거나 공유하지 마세요. 삭제하면 다음 시작 시 새로 로그인합니다.

## 개발자

- Rust 1.96+; `cargo build --release --locked`; 스키마는 [`migrations/`](../migrations/)에 있습니다.
- CI는 태그 푸시 시 amd64/arm64 이미지를 빌드하고 Linux musl 정적 바이너리와 통합 `SHA256SUMS`를 업로드합니다; Linux에서는 Docker 배포를 권장하며, macOS/Windows Docker Desktop은 브리지 네트워킹이 필요합니다.

## 감사의 말

참고 자료 및 데이터 출처: [RSSHub](https://github.com/DIYgod/RSSHub), [RSS-to-Telegram-Bot](https://github.com/Rongronggg9/RSS-to-Telegram-Bot), [yt-dlp](https://github.com/yt-dlp/yt-dlp), [TwitterInternalAPIDocument](https://github.com/fa0311/TwitterInternalAPIDocument), [CPython](https://github.com/python/cpython). 런타임 의존성: [vaegram](https://github.com/rjriajul/vaegram), [feed-rs](https://github.com/feed-rs/feed-rs), [reqwest](https://github.com/seanmonstar/reqwest), [SQLx](https://github.com/launchbadge/sqlx), [SQLite](https://www.sqlite.org/), [Tokio](https://github.com/tokio-rs/tokio), [Serde](https://github.com/serde-rs/serde), [tracing](https://github.com/tokio-rs/tracing). 배포 및 도구: [FFmpeg](https://ffmpeg.org/), [cross](https://github.com/cross-rs/cross). 나머지 의존성은 [Cargo.toml](../Cargo.toml)을 참고하세요.

## 라이선스

MIT 라이선스로 배포됩니다. [LICENSE](../LICENSE)를 참고하세요.
