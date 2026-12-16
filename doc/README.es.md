# tgsrssr

> **T**elegram's **R**SS **R**ust — un bot de Telegram para suscripciones RSS

Envía periódicamente las nuevas entradas de fuentes RSS/Atom a canales y grupos de Telegram, con **obtención nativa para Weibo, X (Twitter) y canales de Telegram**. Incluye álbumes de multimedia enriquecido, filtrado de contenido, búsqueda inversa de mensajes, envío reanudable y reintentos persistentes.

[English](../README.md) | [中文](README.zh.md) | [Русский](README.ru.md) | **Español** | [日本語](README.ja.md) | [한국어](README.ko.md) | [Français](README.fr.md) | [Português](README.pt.md) | [Deutsch](README.de.md) | [العربية](README.ar.md)

## Demostración

Canales de ejemplo: [People's Daily](https://t.me/peoplesdailyzh) (Weibo), [Elon Musk](https://t.me/elonmuskxtot) (X), [Hack News](https://t.me/hackernewsyc) (RSS).

## Por qué tgsrssr

- **Obtención nativa de plataformas**: Weibo (texto largo completo, complemento de varias imágenes, vídeo HD, encuestas → encuesta de TG), X (imágenes originales y vídeo de mayor bitrate mediante GraphQL), canales públicos de Telegram.
- **Sin pérdida de mensajes**: los envíos fallidos recurren a texto plano y después pasan a una cola persistente (espera de 1 min → 2 h, abandono tras 72 h).
- **Canalización de multimedia enriquecido**: álbumes mixtos de fotos y vídeos, manejo de GIF y documentos, multimedia sobredimensionado → documentos, deduplicación por file_id, descargas en streaming.
- **Mejora de mensajes enriquecidos**: los textos que superan el límite de un solo mensaje (unos 4.094 caracteres visibles), las publicaciones con multimedia de más de 1.024 caracteres o con más de 10 fotos/vídeos (incluidos los documentos de imagen) se combinan en un único mensaje enriquecido, con alternativa a la ruta de división/álbum si falla. Requiere Android/iOS 12.8+, Desktop 6.9.2+, macOS 12.9+ y compilaciones Web K del 2026-07-03 o posteriores; los clientes más antiguos muestran un mensaje de no admitido.
- **Multiusuario con niveles de administración**: un administrador + lista blanca; propiedad del canal según quien lo invitó; cookies de plataforma compartidas.
- **Despliegue ligero**: un único binario Rust + SQLite, arranque de Docker con un solo comando; unos 35 MB de memoria residente y CPU casi nula; 10 idiomas de interfaz: English, 中文, Русский, Español, 日本語, 한국어, Français, Português, Deutsch, العربية.

## Inicio rápido

### Requisitos previos

- Docker + Docker Compose (se recomienda Linux; `network_mode: host` solo existe en Linux)
- Un token de bot de Telegram ([TG@BotFather](https://t.me/BotFather))
- Credenciales de la API de Telegram: api_id / api_hash ([my.telegram.org](https://my.telegram.org))
- Tu ID de usuario de Telegram ([TG@userinfobot](https://t.me/userinfobot))

### Docker (recomendado)

```bash
cp compose.example.yaml compose.yaml
# Edita compose.yaml: define BOT_TOKEN, TG_API_ID, TG_API_HASH y ADMIN_USER_IDS (exactamente un ID de administrador positivo)
docker compose pull
docker compose up -d
docker logs -f tgsrssr
```

Compilar desde el código fuente: comenta `image`, descomenta `build: .` y ejecuta `docker compose up -d --build` (~5-10 minutos la primera vez).

### Binario estático

Descarga un tar.gz de Linux desde [Releases](../../../releases) (x86_64 / aarch64, musl estático; el nombre del archivo incluye `-musl`) junto con `SHA256SUMS`, verifícalo y luego extrae y ejecuta:

```bash
sha256sum -c --ignore-missing SHA256SUMS
tar xzf tgsrssr-vX.Y.Z-<arch>-musl.tar.gz
BOT_TOKEN=xxx TG_API_ID=12345 TG_API_HASH=xxx ADMIN_USER_IDS=123 ./tgsrssr
```

> ffmpeg debe instalarse por separado (miniaturas y duración de vídeo).

### Primer uso

1. Envía `/start` al bot en un chat privado
2. Añade el bot a tu canal o grupo (los canales necesitan permiso para publicar)
3. Envía `/sub <channel ID or @username> <RSS URL>` **en un chat privado**

Todos los comandos son solo para chat privado; los grupos y canales son destinos de envío.

## Comandos

| Comando | Descripción |
|---|---|
| `/start` | Presentación e información de versión (igual que `/about`) |
| `/set [channel]` | Panel de gestión del canal |
| `/list <channel>` | Ver la lista de suscripciones del canal |
| `/sub <channel> <url...>` | Añadir suscripciones (varias a la vez) |
| `/test <channel> <feed URL> [entry index]` | Enviar de inmediato una entrada de una fuente (0 = la más reciente) |
| `/find <TG message link>` | Búsqueda inversa de una entrada RSS a partir de un mensaje de TG; los mensajes de canal reenviados también funcionan |
| `/cookies` | Gestión de cookies de inicio de sesión de plataformas (solo administrador) |
| `/loget <date>` | Obtener el archivo de registro de una fecha concreta (solo administrador) |
| `/about` | Acerca de (información de versión) |

Solo el administrador y la lista blanca `ALLOWED_USER_IDS` pueden usar el bot; el administrador puede cambiar el idioma de la interfaz desde la lista de canales; `/cookies` y `/loget` son solo para el administrador, y las cookies de plataforma configuradas por el administrador se comparten entre todos los usuarios.
**Todos los comandos y paneles en línea son solo para chat privado**: los comandos escritos en grupos o canales se ignoran en silencio, y reenviar un mensaje de canal para `/find` también debe hacerse en un chat privado. `/sub`, `/test` y `/list` deben indicar el canal explícitamente (`@username` o ID numérico).

**Límites**: `/sub` y `/test` de usuarios no administradores comparten un límite de 10 por minuto (los administradores están exentos); cada `/sub` acepta como máximo 10 URLs deduplicadas; cada canal admite por defecto como máximo 99 suscripciones, y los usuarios no administradores, por defecto, un máximo de 300 en total y 20 fuentes de plataforma (configurable, 0 = sin límite). Los comandos que superan el límite se rechazan por completo.

## Fuentes compatibles

Cualquier fuente RSS 2.0 / Atom (con solicitudes condicionales ETag / Last-Modified) y estas fuentes nativas:

| Plataforma | URL de suscripción | Requisitos y capacidades |
|---|---|---|
| Weibo | `https://weibo.com/u/<uid>` | Requiere cookie de inicio de sesión; texto largo completo, complemento de varias imágenes (>9), vídeo HD, conversión de emoji, encuestas → encuesta de TG fijada, citas en bloque, portadas de artículos y directos |
| X / Twitter | `https://x.com/<screen_name>` | Requiere cookie `auth_token`; tuits largos completos, imágenes originales, vídeo de mayor bitrate, @/#/$ enlazados automáticamente, retuits y citas como citas en bloque |
| Telegram | `https://t.me/<channel>` | Solo canales públicos, sin inicio de sesión; hipervínculos conservados, respuestas como citas en bloque |

RSSHub local: la protección SSRF rechaza por defecto las direcciones privadas y de bucle invertido; añade el `host:port` exacto a `RSS_TRUSTED_PRIVATE_HOSTS` (p. ej., `rsshub:1200`). Esta lista de permitidos se aplica solo al administrador y a los usuarios de confianza (el ámbito predeterminado es `admin`) y no es una lista de permitidos general para redes privadas; `RSS_NO_PROXY` solo afecta al enrutamiento. El multimedia de las entradas hereda la lista de permitidos solo cuando es del mismo origen que la fuente suscrita (esquema+host+puerto); una fuente pública no puede usarla para acceder a la red interna.

## Panel de gestión del canal (/set)

- Listas paginadas de canales y fuentes (10 por página) con el número de suscripciones; las fuentes más recientes primero; las fuentes pausadas se marcan con ⏸.
- Ajustes del canal: intervalo (30 min por defecto), modo de contenido, visualización de fuente, multimedia debajo (afecta solo a los pies de foto, vídeo y animación), vista previa de enlaces; valores específicos por fuente, que se borran al elegir el valor del canal (marcadores ✏️/🔗).
- Acciones de la fuente: pausar/reanudar, renombrar, filtro de contenido (lista negra/lista blanca por fuente; palabras clave separadas por comas o puntos y coma normales o de ancho completo, comparadas con los títulos sin distinguir mayúsculas); la página del canal puede reanudar a la vez todas las fuentes pausadas.
- Gestión de bajas: la baja masiva se ejecuta inmediatamente tras la confirmación y envía un aviso de resultado por texto; la lista de canales incluye un selector de idioma.

## Envío y multimedia

- **Modos de contenido**: `title_link` / `title_summary` (resumen de 140 caracteres, descarga solo la primera imagen o vídeo) / `title_content` / `title_only` / `content_only` / `media_only`; **visualización de fuente**: `source` / `author` / `none`.
- El texto largo se divide por longitud visible (cuerpo 4096 / pie de multimedia 1024 unidades de código UTF-16); las partes siguientes responden a la primera; los errores de análisis HTML recurren a texto plano.
- Las fotos y los vídeos pueden compartir un mismo álbum (máximo 10 por álbum, 30 por entrada); los GIF se envían por separado. Las imágenes sobredimensionadas o demasiado largas y los formatos no admitidos por sendPhoto (AVIF, SVG, HEIC, TIFF, etc.) se envían como documentos para conservar el original (WebP/BMP se envían como fotos cuando las dimensiones lo permiten); los documentos multimedia se agrupan.
- Las descargas en streaming evitan OOM; deduplicación por hash de contenido + file_id; los vídeos incluyen miniatura y duración; proxy de retransmisión de imágenes opcional; los vídeos sobredimensionados recurren a texto con un aviso (`NOTIFY_OVERSIZED_MEDIA=false` silencia los avisos de multimedia sobredimensionado).

## Fiabilidad y programación

- Una fuente se desactiva automáticamente tras fallos de obtención consecutivos (20 por defecto) con un aviso; la tarea de autocorrección comprueba cada 5 minutos: las desactivaciones por fallo de obtención se reanudan tras 3 horas de espera, mientras que las desactivaciones por envío o por cola llena se reanudan tras 15 minutos una vez que Telegram es accesible.
- Reintento persistente en cola: espera exponencial de 1 min → 2 h, abandono tras 72 h; reanudación a nivel de segmento u operación.
- Monitorización de la salud de las plataformas: dos rondas consecutivas con fallos de todas las fuentes notifican al administrador, y la recuperación vuelve a notificar; los límites de tasa de las plataformas (Weibo 403/429, X 429) activan una espera de toda la plataforma (Weibo 15 min / X 10 min) que omite las fuentes de esa plataforma hasta que expira; las descargas de multimedia se reintentan ante 5xx (intervalo de 5 s) pero no ante 4xx; las entradas fallidas tienen hasta 3 rondas de obtención, incluida la ronda degradada (las rondas 1–2 posponen, la ronda 3 degrada si falla).
- Tareas programadas: obtención (5 min por defecto, según el intervalo de cada fuente), reintento de la cola, autocorrección y barrido de operaciones pendientes (5 min cada una), limpieza (cada hora).
- Notificaciones: al propietario del canal (fuente desactivada, fallo de multimedia o vídeo sobredimensionado, en cola o abandonado tras 72 h) y al administrador (caducidad de cookies, errores y recuperación de plataformas); quitar el bot de un canal lo desactiva de forma reversible y conserva sus datos, de modo que volver a añadirlo restaura el propietario original y las suscripciones.

## Referencia de configuración (entorno de compose.yaml)

| Variable | Descripción | Predeterminado |
|---|---|---|
| `BOT_TOKEN` | Token de BotFather (**obligatorio**) | - |
| `TG_API_ID` | api_id de la aplicación en my.telegram.org (**obligatorio**, entero positivo) | - |
| `TG_API_HASH` | api_hash de la aplicación en my.telegram.org (**obligatorio**) | - |
| `TG_SESSION_PATH` | Ruta del archivo de sesión MTProto (se escribe en el primer inicio de sesión; es una credencial de acceso: mantenla privada y nunca la subas al repositorio) | data/tgsrssr.session |
| `ADMIN_USER_IDS` | Administrador, **obligatorio, exactamente un** ID de usuario positivo; puede usar /cookies y /loget y recibe alertas de plataformas | - |
| `ALLOWED_USER_IDS` | IDs de usuario de la lista blanca, separados por comas (opcional; el administrador está permitido implícitamente) | empty |
| `BOT_PROXY` | Proxy de Telegram (MTProto): `http://`, `socks5://`, `socks5h://` o un enlace `t.me/proxy`; vacío = directo | empty |
| `RSS_PROXY` | Proxy para la obtención de RSS y plataformas y para las descargas de multimedia (p. ej., `socks5h://127.0.0.1:1080`; incluye t.me) | empty |
| `RSS_NO_PROXY` | Dominios que omiten el proxy (separados por comas) | empty |
| `RSS_TRUSTED_PRIVATE_HOSTS` | Lista de permitidos de fuentes privadas de confianza, `host:port` exacto; solo administrador y usuarios de confianza, no es una lista de permitidos general | empty |
| `RSS_TRUSTED_PRIVATE_SCOPE` | `admin` = solo administrador; `allowed` = administrador + lista blanca | admin |
| `MAX_MEDIA_DOWNLOAD_MB` | Límite de descarga de multimedia por archivo (MB, todos los tipos de multimedia; el tope de transporte es 2GB) | 100 |
| `NOTIFY_OVERSIZED_MEDIA` | Avisar al propietario del canal cuando el multimedia supera el límite por archivo y no se envía (vídeos e imágenes/archivos sobredimensionados); `false` solo registra en el log | true |
| `MAX_SUBSCRIPTIONS_PER_CHAT` | Suscripciones por canal (0 = sin límite) | 99 |
| `DB_PATH` | Ruta de SQLite | data/rss_bot.db |
| `MEDIA_DIR` | Directorio de multimedia | media |
| `LOG_DIR` | Directorio de registros | logs |
| `RUST_LOG` | Nivel de registro (tracing EnvFilter) | info |

Los proxies se controlan solo con `RSS_PROXY`/`BOT_PROXY`: `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` y `NO_PROXY` se ignoran; `BOT_PROXY` cubre solo la salida de Telegram (MTProto). Consulta [compose.example.yaml](../compose.example.yaml) para ver el conjunto completo de parámetros ajustables (proxy, multimedia, cuotas, registro, etc.).

## MTProto, límites y sesión

El bot se comunica con Telegram directamente mediante MTProto. Las subidas y descargas del bot están limitadas a 2GB por archivo (`MAX_VIDEO_FILE_BYTES`). Los adjuntos de mensajes enriquecidos se suben desde el disco igual que el multimedia estándar; todos los tipos de multimedia siguen sujetos a `MAX_MEDIA_DOWNLOAD_MB` (100 por defecto) y a un tope de 200MB de multimedia por entrada; las descargas se validan mediante bytes mágicos o cabecera de contenedor, por lo que las páginas de error HTML y los manifiestos HLS nunca se envían como multimedia.

En el primer arranque, el bot inicia sesión con `BOT_TOKEN` más `TG_API_ID`/`TG_API_HASH` y escribe `TG_SESSION_PATH` (`data/tgsrssr.session` por defecto). Ese archivo es la credencial de acceso: nunca lo subas al repositorio ni lo compartas; si lo borras, se iniciará una sesión nueva en el siguiente arranque.

## Desarrolladores

- Rust 1.96+; `cargo build --release --locked`; el esquema está en [`migrations/`](../migrations/).
- La CI compila imágenes amd64/arm64 al empujar un tag y sube binarios estáticos musl de Linux con un `SHA256SUMS` combinado; en Linux se recomienda el despliegue con Docker, mientras que Docker Desktop en macOS/Windows requiere redes en modo bridge.

## Agradecimientos

Referencias y fuentes de datos: [RSSHub](https://github.com/DIYgod/RSSHub), [RSS-to-Telegram-Bot](https://github.com/Rongronggg9/RSS-to-Telegram-Bot), [yt-dlp](https://github.com/yt-dlp/yt-dlp), [TwitterInternalAPIDocument](https://github.com/fa0311/TwitterInternalAPIDocument), [CPython](https://github.com/python/cpython). Dependencias en tiempo de ejecución: [vaegram](https://github.com/rjriajul/vaegram), [feed-rs](https://github.com/feed-rs/feed-rs), [reqwest](https://github.com/seanmonstar/reqwest), [SQLx](https://github.com/launchbadge/sqlx), [SQLite](https://www.sqlite.org/), [Tokio](https://github.com/tokio-rs/tokio), [Serde](https://github.com/serde-rs/serde), [tracing](https://github.com/tokio-rs/tracing). Despliegue y herramientas: [FFmpeg](https://ffmpeg.org/), [cross](https://github.com/cross-rs/cross). Consulta [Cargo.toml](../Cargo.toml) para ver el resto de dependencias.

## Licencia

Publicado bajo la licencia MIT. Consulta [LICENSE](../LICENSE).
