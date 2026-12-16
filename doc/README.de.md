# tgsrssr

> **T**elegram's **R**SS **R**ust — ein RSS-Abonnement-Push-Bot für Telegram

Überträgt regelmäßig neue Einträge aus RSS/Atom-Feeds in Telegram-Kanäle/-Gruppen, mit **nativem Abruf für Weibo, X (Twitter) und Telegram-Kanäle**. Enthält Rich-Media-Alben, Inhaltsfilterung, Nachrichten-Rückwärtssuche, wiederaufnehmbaren Versand und persistente Wiederholungen.

[English](../README.md) | [中文](README.zh.md) | [Русский](README.ru.md) | [Español](README.es.md) | [日本語](README.ja.md) | [한국어](README.ko.md) | [Français](README.fr.md) | [Português](README.pt.md) | **Deutsch** | [العربية](README.ar.md)

## Beispiele

Beispielkanäle: [People's Daily](https://t.me/peoplesdailyzh) (Weibo), [Elon Musk](https://t.me/elonmuskxtot) (X), [Hack News](https://t.me/hackernewsyc) (RSS).

## Warum tgsrssr

- **Nativer Plattformabruf**: Weibo (vollständiger Langtext, Vervollständigung mehrerer Bilder, HD-Video, Umfragen → TG-Poll), X (GraphQL-Originalbilder und Videos mit höchster Bitrate), öffentliche Telegram-Kanäle.
- **Kein Nachrichtenverlust**: Fehlgeschlagene Sendungen fallen auf reinen Text zurück und landen dann in einer persistenten Outbox (1 Min → 2 Std Backoff, nach 72 Std aufgegeben).
- **Rich-Media-Pipeline**: gemischte Foto-/Video-Alben, GIF-/Dokument-Behandlung, zu große Medien → Dokumente, file_id-Deduplizierung, Streaming-Downloads.
- **Rich-Message-Erweiterung**: Texte über dem Einzelnachrichten-Limit (ca. 4.094 sichtbare Zeichen), Medienbeiträge mit mehr als 1.024 Zeichen oder mehr als 10 Fotos/Videos (einschließlich Bilddokumenten) werden zu einer Rich Message kombiniert; bei Fehlschlag wird auf den Split-/Album-Pfad zurückgegriffen. Erfordert Android/iOS 12.8+, Desktop 6.9.2+, macOS 12.9+ sowie Web-K-Builds ab 2026-07-03; ältere Clients zeigen eine Meldung über nicht unterstützte Inhalte an.
- **Mehrbenutzer + Admin-Stufen**: ein Admin + Whitelist; Kanal-Eigentum nach Einladendem; gemeinsame Plattform-Cookies.
- **Leichte Bereitstellung**: eine einzelne Rust-Binary + SQLite, Docker-Start mit einem Befehl; ca. 35 MB Arbeitsspeicher und nahezu keine CPU-Last; 10 UI-Sprachen: English, 中文, Русский, Español, 日本語, 한국어, Français, Português, Deutsch, العربية.

## Schnellstart

### Voraussetzungen

- Docker + Docker Compose (Linux empfohlen; `network_mode: host` ist nur unter Linux verfügbar)
- Ein Telegram-Bot-Token ([TG@BotFather](https://t.me/BotFather))
- Telegram-API-Zugangsdaten: api_id / api_hash ([my.telegram.org](https://my.telegram.org))
- Deine Telegram-Benutzer-ID ([TG@userinfobot](https://t.me/userinfobot))

### Docker (empfohlen)

```bash
cp compose.example.yaml compose.yaml
# compose.yaml bearbeiten: BOT_TOKEN, TG_API_ID, TG_API_HASH und ADMIN_USER_IDS setzen (genau eine positive Admin-ID)
docker compose pull
docker compose up -d
docker logs -f tgsrssr
```

Aus dem Quellcode bauen: `image` auskommentieren, `build: .` einkommentieren und dann `docker compose up -d --build` ausführen (beim ersten Mal ca. 5-10 Minuten).

### Statische Binary

Ein Linux-tar.gz von [Releases](../../../releases) herunterladen (x86_64 / aarch64, musl statisch; der Archivname enthält `-musl`) sowie `SHA256SUMS`, verifizieren, dann entpacken und starten:

```bash
sha256sum -c --ignore-missing SHA256SUMS
tar xzf tgsrssr-vX.Y.Z-<arch>-musl.tar.gz
BOT_TOKEN=xxx TG_API_ID=12345 TG_API_HASH=xxx ADMIN_USER_IDS=123 ./tgsrssr
```

> ffmpeg muss separat installiert werden (Video-Thumbnails/-Dauer).

### Erste Schritte

1. Sende `/start` in einem privaten Chat an den Bot
2. Füge den Bot zu deinem Kanal oder deiner Gruppe hinzu (Kanäle benötigen die Berechtigung zum Posten)
3. Sende `/sub <Kanal-ID oder @username> <RSS-URL>` **in einem privaten Chat**

Alle Befehle sind nur im privaten Chat verfügbar; Gruppen/Kanäle sind ausschließlich Push-Ziele.

## Befehle

| Befehl | Beschreibung |
|---|---|
| `/start` | Einführung und Versionsinfo (wie `/about`) |
| `/set [channel]` | Kanalverwaltungs-Panel |
| `/list <channel>` | Abonnementliste des Kanals anzeigen |
| `/sub <channel> <url...>` | Abonnements hinzufügen (mehrere auf einmal) |
| `/test <channel> <feed URL> [entry index]` | Einen Eintrag eines Feeds sofort pushen (0 = neuester) |
| `/find <TG message link>` | RSS-Eintrag zu einer TG-Nachricht zurückverfolgen; weitergeleitete Kanalnachrichten funktionieren ebenfalls |
| `/cookies` | Plattform-Login-Cookie-Verwaltung (nur Admin) |
| `/loget <date>` | Logdatei für ein bestimmtes Datum abrufen (nur Admin) |
| `/about` | Über (Versionsinfo) |

Nur der Admin und die Whitelist `ALLOWED_USER_IDS` können den Bot nutzen; der Admin kann die UI-Sprache in der Kanalliste wechseln; `/cookies` und `/loget` sind nur für den Admin verfügbar, und vom Admin konfigurierte Plattform-Cookies werden von allen Nutzern geteilt.
**Alle Befehle und Inline-Panels sind nur im privaten Chat verfügbar**: In Gruppen/Kanälen eingegebene Befehle werden stillschweigend ignoriert, und auch das Weiterleiten einer Kanalnachricht für `/find` muss in einem privaten Chat erfolgen. `/sub`, `/test` und `/list` müssen den Kanal explizit angeben (`@username` oder numerische ID).

**Limits**: Nicht-Admin-`/sub` und `/test` teilen sich ein Limit von 10 pro Minute (Admins sind ausgenommen); ein `/sub` akzeptiert höchstens 10 deduplizierte URLs; jeder Kanal hat standardmäßig höchstens 99 Abonnements, Nicht-Admin-Nutzer standardmäßig höchstens 300 insgesamt und 20 Plattformquellen (konfigurierbar, 0 = unbegrenzt). Befehle über dem Limit werden als Ganzes abgelehnt.

## Unterstützte Quellen

Jeder RSS-2.0-/Atom-Feed (mit ETag-/Last-Modified-Bedingungsanfragen) sowie diese nativen Quellen:

| Plattform | Abonnement-URL | Anforderungen und Funktionen |
|---|---|---|
| Weibo | `https://weibo.com/u/<uid>` | Login-Cookie erforderlich; vollständiger Langtext, Vervollständigung mehrerer Bilder (>9), HD-Video, Emoji-Umwandlung, Umfragen → angehefteter TG-Poll, Blockzitate, Artikel-/Live-Cover |
| X / Twitter | `https://x.com/<screen_name>` | `auth_token`-Cookie erforderlich; vollständige lange Tweets, Originalbilder, Video mit höchster Bitrate, @/#/$ automatisch verlinkt, Retweets/Zitate als Blockzitate |
| Telegram | `https://t.me/<channel>` | Nur öffentliche Kanäle, keine Anmeldung; Hyperlinks bleiben erhalten, Antworten als Blockzitate |

Lokales RSSHub: Der SSRF-Schutz lehnt private/loopback-Adressen standardmäßig ab; füge den exakten `host:port` zu `RSS_TRUSTED_PRIVATE_HOSTS` hinzu (z. B. `rsshub:1200`). Diese Allowlist gilt nur für den Admin/vertrauenswürdige Nutzer (Scope ist standardmäßig `admin`) und ist keine allgemeine Allowlist für private Netze; `RSS_NO_PROXY` beeinflusst nur das Routing. Medien von Einträgen erben die Allowlist nur, wenn sie same-origin mit dem abonnierten Feed sind (Schema+Host+Port); ein öffentlicher Feed kann sie nicht nutzen, um das interne Netz zu erreichen.

## Kanalverwaltung (/set)

- Seitenweise Kanal-/Quellenlisten (10 pro Seite) mit Abonnementzahlen; neueste Quellen zuerst; pausierte Quellen mit ⏸ markiert.
- Kanaleinstellungen: Intervall (Standard 30 Min), Inhaltsmodus, Quellenanzeige, Medien unterhalb (betrifft nur Foto-/Video-/Animations-Captions), Linkvorschau; quellenspezifische Überschreibungen, gelöscht durch Wahl des Kanalwerts (✏️/🔗-Marker).
- Quellenaktionen: Pausieren/Fortsetzen, Umbenennen, Inhaltsfilter (quellenspezifische Blacklist/Whitelist; Stichwörter durch Halb-/Vollbreiten-Komma oder Semikolon getrennt, Abgleich mit Titeln, Groß-/Kleinschreibung ignorierend); die Kanalseite kann alle pausierten Quellen auf einmal fortsetzen.
- Abonnementverwaltung: Die Sammel-Abbestellung läuft nach der Bestätigung sofort und sendet einen Text-Hinweis mit dem Ergebnis; die Kanalliste hat einen Sprachschalter.

## Push & Medien

- **Inhaltsmodi**: `title_link` / `title_summary` (140-Zeichen-Zusammenfassung, lädt nur das erste Bild/Video herunter) / `title_content` / `title_only` / `content_only` / `media_only`; **Quellenanzeige**: `source` / `author` / `none`.
- Langtext wird nach sichtbarer Länge aufgeteilt (Text 4096 / Medien-Caption 1024 UTF-16-Codeeinheiten); spätere Teile antworten auf den ersten; HTML-Parse-Fehler fallen auf reinen Text zurück.
- Fotos und Videos können sich ein Album teilen (max. 10 pro Album, 30 pro Eintrag); GIFs werden separat gesendet. Zu große/zu lange Bilder und von sendPhoto nicht unterstützte Formate (AVIF, SVG, HEIC, TIFF usw.) werden als Dokumente gesendet, um das Original zu erhalten (WebP/BMP werden als Fotos gesendet, wenn die Abmessungen es erlauben); Dokument-Medien werden gruppiert.
- Streaming-Downloads vermeiden OOM; Inhalts-Hash + file_id-Deduplizierung; Videos enthalten Thumbnails und Dauer; optionaler Bild-Relay-Proxy; zu große Videos fallen mit Hinweis auf Text zurück (`NOTIFY_OVERSIZED_MEDIA=false` schaltet Hinweise auf zu große Medien stumm).

## Zuverlässigkeit & Planung

- Eine Quelle wird nach aufeinanderfolgenden Abruffehlen (Standard 20) mit Hinweis automatisch deaktiviert; der Selbstheilungs-Job prüft alle 5 Minuten: Abruf-Deaktivierungen werden nach 3 Stunden Abkühlzeit fortgesetzt, Sende-/Outbox-voll-Deaktivierungen nach 15 Minuten, sobald Telegram erreichbar ist.
- Persistente Outbox-Wiederholung: 1 Min → 2 Std exponentielles Backoff, nach 72 Std aufgegeben; Wiederaufnahme auf Segment-/Op-Ebene.
- Plattform-Gesundheitsüberwachung: Zwei aufeinanderfolgende Runden mit Fehlern aller Quellen benachrichtigen den Admin, und die Erholung benachrichtigt erneut; Plattform-Ratenlimits (Weibo 403/429, X 429) lösen eine plattformweite Abkühlphase aus (Weibo 15 Min / X 10 Min), die die Quellen dieser Plattform bis zum Ablauf überspringt; Medien-Downloads wiederholen bei 5xx (5-s-Intervall), aber nicht bei 4xx; fehlgeschlagene Einträge erhalten bis zu 3 Abrufrunden inklusive Degradierungsrunde (Runden 1–2 stellen zurück, Runde 3 degradiert bei Fehlschlag).
- Geplante Jobs: Abruf (Standard 5 Min, quellenspezifisches Intervall), Outbox-Wiederholung, Selbstheilung und Pending-Op-Sweep (je 5 Min), Bereinigung (stündlich).
- Benachrichtigungen: Kanal-Eigentümer (Quelle deaktiviert, Medienfehler/zu großes Video, eingereiht/nach 72h aufgegeben) und Admin (Cookie-Ablauf, Plattformfehler/-erholung); wird der Bot aus einem Kanal entfernt, wird der Kanal soft-deaktiviert und seine Daten bleiben erhalten, sodass erneutes Hinzufügen den ursprünglichen Eigentümer und die Abonnements wiederherstellt.

## Konfigurationsreferenz (compose.yaml-Umgebung)

| Variable | Beschreibung | Standard |
|---|---|---|
| `BOT_TOKEN` | BotFather-Token (**erforderlich**) | - |
| `TG_API_ID` | api_id der Anwendung von my.telegram.org (**erforderlich**, positive Ganzzahl) | - |
| `TG_API_HASH` | api_hash der Anwendung von my.telegram.org (**erforderlich**) | - |
| `TG_SESSION_PATH` | Pfad der MTProto-Session-Datei (wird beim ersten Login geschrieben; ein Login-Anmeldedatum — geheim halten, niemals committen) | data/tgsrssr.session |
| `ADMIN_USER_IDS` | Admin, **erforderlich, genau eine positive** Benutzer-ID; kann /cookies und /loget nutzen, erhält Plattform-Alarme | - |
| `ALLOWED_USER_IDS` | Whitelist-Benutzer-IDs, kommagetrennt (optional; Admin ist implizit erlaubt) | empty |
| `BOT_PROXY` | Telegram-(MTProto-)Proxy: `http://`, `socks5://`, `socks5h://` oder ein `t.me/proxy`-Link; leer = direkt | empty |
| `RSS_PROXY` | Proxy für RSS-/Plattformabrufe und Medien-Downloads (z. B. `socks5h://127.0.0.1:1080`; schließt t.me ein) | empty |
| `RSS_NO_PROXY` | Domains, die den Proxy umgehen (kommagetrennt) | empty |
| `RSS_TRUSTED_PRIVATE_HOSTS` | Allowlist vertrauenswürdiger privater Quellen, exaktes `host:port`; nur Admin/vertrauenswürdige Nutzer, keine allgemeine Allowlist | empty |
| `RSS_TRUSTED_PRIVATE_SCOPE` | `admin` = nur Admin; `allowed` = Admin + Whitelist | admin |
| `MAX_MEDIA_DOWNLOAD_MB` | Download-Limit pro Mediendatei (MB, alle Medientypen; Transportlimit ist 2GB) | 100 |
| `NOTIFY_OVERSIZED_MEDIA` | Kanal-Eigentümer benachrichtigen, wenn Medien das Pro-Datei-Limit überschreiten und nicht gepusht werden (zu große Videos sowie Bilder/Dateien); `false` protokolliert nur | true |
| `MAX_SUBSCRIPTIONS_PER_CHAT` | Abonnements pro Kanal (0 = unbegrenzt) | 99 |
| `DB_PATH` | SQLite-Pfad | data/rss_bot.db |
| `MEDIA_DIR` | Medienverzeichnis | media |
| `LOG_DIR` | Logverzeichnis | logs |
| `RUST_LOG` | Log-Level (tracing EnvFilter) | info |

Proxys werden ausschließlich über `RSS_PROXY`/`BOT_PROXY` gesteuert: `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` und `NO_PROXY` werden ignoriert; `BOT_PROXY` deckt nur den Telegram-(MTProto-)Ausgang ab. Die vollständige Liste der Einstellmöglichkeiten (Proxy, Medien, Kontingente, Logging usw.) steht in [compose.example.yaml](../compose.example.yaml).

## MTProto, Limits und Session

Der Bot kommuniziert direkt über MTProto mit Telegram. Bot-Uploads und -Downloads sind auf 2GB pro Datei begrenzt (`MAX_VIDEO_FILE_BYTES`). Rich-Message-Anhänge werden wie Standardmedien von der Festplatte hochgeladen; alle Medientypen werden weiterhin durch `MAX_MEDIA_DOWNLOAD_MB` (Standard 100) und eine Obergrenze von 200MB pro Eintrag begrenzt; Downloads werden anhand von Magic Bytes/Container-Header validiert, sodass HTML-Fehlerseiten und HLS-Manifeste niemals als Medien gesendet werden.

Beim ersten Start meldet sich der Bot mit `BOT_TOKEN` plus `TG_API_ID`/`TG_API_HASH` an und schreibt `TG_SESSION_PATH` (Standard `data/tgsrssr.session`). Diese Datei ist das Login-Anmeldedatum: niemals committen oder teilen; ihr Löschen löst beim nächsten Start einen neuen Login aus.

## Entwicklung

- Rust 1.96+; `cargo build --release --locked`; das Schema liegt in [`migrations/`](../migrations/).
- CI baut beim Tag-Push amd64/arm64-Images und lädt Linux-musl-Statik-Binaries mit einer kombinierten `SHA256SUMS` hoch; Docker-Deployment wird unter Linux empfohlen, während macOS/Windows Docker Desktop Bridge-Netzwerk erfordert.

## Danksagungen

Referenzen und Datenquellen: [RSSHub](https://github.com/DIYgod/RSSHub), [RSS-to-Telegram-Bot](https://github.com/Rongronggg9/RSS-to-Telegram-Bot), [yt-dlp](https://github.com/yt-dlp/yt-dlp), [TwitterInternalAPIDocument](https://github.com/fa0311/TwitterInternalAPIDocument), [CPython](https://github.com/python/cpython). Laufzeitabhängigkeiten: [vaegram](https://github.com/rjriajul/vaegram), [feed-rs](https://github.com/feed-rs/feed-rs), [reqwest](https://github.com/seanmonstar/reqwest), [SQLx](https://github.com/launchbadge/sqlx), [SQLite](https://www.sqlite.org/), [Tokio](https://github.com/tokio-rs/tokio), [Serde](https://github.com/serde-rs/serde), [tracing](https://github.com/tokio-rs/tracing). Deployment und Tooling: [FFmpeg](https://ffmpeg.org/), [cross](https://github.com/cross-rs/cross). Siehe [Cargo.toml](../Cargo.toml) für die übrigen Abhängigkeiten.

## Lizenz

Veröffentlicht unter der MIT-Lizenz. Siehe [LICENSE](../LICENSE).
