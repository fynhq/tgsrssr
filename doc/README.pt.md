# tgsrssr

> **T**elegram's **R**SS **R**ust — um bot de assinaturas RSS para envio no Telegram

Envia periodicamente novas entradas de feeds RSS/Atom para canais/grupos do Telegram, com **busca nativa para Weibo, X (Twitter) e canais do Telegram**. Inclui álbuns de mídia rica, filtragem de conteúdo, busca reversa de mensagens, envio retomável e novas tentativas persistentes.

[English](../README.md) | [中文](README.zh.md) | [Русский](README.ru.md) | [Español](README.es.md) | [日本語](README.ja.md) | [한국어](README.ko.md) | [Français](README.fr.md) | **Português** | [Deutsch](README.de.md) | [العربية](README.ar.md)

## Demonstração

Canais de exemplo: [People's Daily](https://t.me/peoplesdailyzh) (Weibo), [Elon Musk](https://t.me/elonmuskxtot) (X), [Hack News](https://t.me/hackernewsyc) (RSS).

## Por que tgsrssr

- **Busca nativa de plataformas**: Weibo (texto longo completo, complemento de múltiplas imagens, vídeo HD, enquetes → TG Poll), X (imagens originais e vídeo de maior bitrate via GraphQL), canais públicos do Telegram.
- **Sem perda de mensagens**: envios com falha caem para texto simples e depois entram em um outbox persistente (backoff de 1 min → 2 h, abandonado após 72 h).
- **Pipeline de mídia rica**: álbuns mistos de fotos/vídeos, tratamento de GIF/documentos, mídia acima do limite → documentos, deduplicação por file_id, downloads em streaming.
- **Aprimoramento de mensagens ricas**: texto acima do limite de uma única mensagem (cerca de 4.094 caracteres visíveis), publicações com mídia acima de 1.024 caracteres ou mais de 10 fotos/vídeos (incluindo documentos de imagem) são combinados em uma única mensagem rica, com fallback para o caminho de divisão/álbum em caso de falha. Requer Android/iOS 12.8+, Desktop 6.9.2+, macOS 12.9+ e builds K do Web a partir de 2026-07-03; clientes mais antigos exibem uma mensagem de não suporte.
- **Multiusuário com níveis de administração**: um administrador + lista de permissões; posse do canal definida pelo convidador; cookies de plataforma compartilhados.
- **Implantação leve**: único binário Rust + SQLite, inicialização do Docker com um comando; cerca de 35 MB de memória residente e CPU quase zero; 10 idiomas de interface: English, 中文, Русский, Español, 日本語, 한국어, Français, Português, Deutsch, العربية.

## Início rápido

### Pré-requisitos

- Docker + Docker Compose (Linux recomendado; `network_mode: host` é exclusivo para Linux)
- Um token de bot do Telegram ([TG@BotFather](https://t.me/BotFather))
- Credenciais da API do Telegram: api_id / api_hash ([my.telegram.org](https://my.telegram.org))
- Seu ID de usuário do Telegram ([TG@userinfobot](https://t.me/userinfobot))

### Docker (recomendado)

```bash
cp compose.example.yaml compose.yaml
# Edite compose.yaml: defina BOT_TOKEN, TG_API_ID, TG_API_HASH e ADMIN_USER_IDS (exatamente um ID de administrador positivo)
docker compose pull
docker compose up -d
docker logs -f tgsrssr
```

Compilar do código-fonte: comente `image`, descomente `build: .` e execute `docker compose up -d --build` (~5-10 minutos na primeira execução).

### Binário estático

Baixe um tar.gz Linux em [Releases](../../../releases) (x86_64 / aarch64, estático musl; o nome do arquivo inclui `-musl`) junto com `SHA256SUMS`, verifique e depois extraia e execute:

```bash
sha256sum -c --ignore-missing SHA256SUMS
tar xzf tgsrssr-vX.Y.Z-<arch>-musl.tar.gz
BOT_TOKEN=xxx TG_API_ID=12345 TG_API_HASH=xxx ADMIN_USER_IDS=123 ./tgsrssr
```

> O ffmpeg deve ser instalado separadamente (miniaturas/duração de vídeo).

### Primeiro uso

1. Envie `/start` ao bot em um chat privado
2. Adicione o bot ao seu canal ou grupo (canais precisam de permissão para publicar)
3. Envie `/sub <ID do canal ou @username> <RSS URL>` **em um chat privado**

Todos os comandos são exclusivos para chat privado; grupos/canais são apenas destinos de envio.

## Comandos

| Comando | Descrição |
|---|---|
| `/start` | Introdução e informações de versão (igual a `/about`) |
| `/set [channel]` | Painel de gerenciamento de canais |
| `/list <channel>` | Ver a lista de assinaturas do canal |
| `/sub <channel> <url...>` | Adicionar assinaturas (várias de uma vez) |
| `/test <channel> <feed URL> [entry index]` | Enviar imediatamente uma entrada de um feed (0 = mais recente) |
| `/find <TG message link>` | Busca reversa de uma entrada RSS a partir de uma mensagem do TG; mensagens de canal encaminhadas também funcionam |
| `/cookies` | Gerenciamento de cookies de login das plataformas (somente administrador) |
| `/loget <date>` | Obter o arquivo de log de uma data específica (somente administrador) |
| `/about` | Sobre (informações de versão) |

Somente o administrador e a lista de permissões `ALLOWED_USER_IDS` podem usar o bot; o administrador pode trocar o idioma da interface na lista de canais; `/cookies` e `/loget` são exclusivos do administrador, e os cookies de plataforma configurados pelo administrador são compartilhados por todos os usuários.
**Todos os comandos e painéis inline são exclusivos para chat privado**: comandos digitados em grupos/canais são silenciosamente ignorados, e o encaminhamento de uma mensagem de canal para `/find` também deve ser feito em um chat privado. `/sub`, `/test` e `/list` devem informar o canal explicitamente (`@username` ou ID numérico).

**Limites**: `/sub` e `/test` de não administradores compartilham um limite de 10 por minuto (administradores isentos); um `/sub` aceita no máximo 10 URLs deduplicadas; cada canal tem por padrão no máximo 99 assinaturas, e usuários não administradores têm por padrão no máximo 300 no total e 20 fontes de plataforma (configurável, 0 = ilimitado). Comandos acima do limite são rejeitados por inteiro.

## Fontes suportadas

Qualquer feed RSS 2.0 / Atom (com requisições condicionais ETag / Last-Modified), além destas fontes nativas:

| Plataforma | URL de assinatura | Requisitos e recursos |
|---|---|---|
| Weibo | `https://weibo.com/u/<uid>` | Cookie de login obrigatório; texto longo completo, complemento de múltiplas imagens (>9), vídeo HD, conversão de emojis, enquetes → TG Poll fixada, blocos de citação, capas de artigos/lives |
| X / Twitter | `https://x.com/<screen_name>` | Cookie `auth_token` obrigatório; tweets longos completos, imagens originais, vídeo de maior bitrate, @/#/$ com links automáticos, retweets/citações como blocos de citação |
| Telegram | `https://t.me/<channel>` | Somente canais públicos, sem login; hiperlinks preservados, respostas como blocos de citação |

RSSHub local: a proteção SSRF rejeita endereços privados/loopback por padrão; adicione o `host:port` exato a `RSS_TRUSTED_PRIVATE_HOSTS` (por exemplo, `rsshub:1200`). Essa lista de permissões se aplica apenas ao administrador/usuários confiáveis (escopo padrão `admin`) e não é uma lista de permissões genérica de rede privada; `RSS_NO_PROXY` afeta apenas o roteamento. A mídia das entradas herda a lista de permissões somente quando está na mesma origem do feed assinado (scheme+host+port); um feed público não pode usá-la para alcançar a rede interna.

## Painel de gerenciamento de canais (/set)

- Listas paginadas de canais/fontes (10 por página) com contagem de assinaturas; fontes mais recentes primeiro; fontes pausadas marcadas com ⏸.
- Configurações do canal: intervalo (padrão 30 min), modo de conteúdo, exibição da fonte, mídia abaixo (afeta apenas legendas de foto/vídeo/animação), prévia de link; substituições por fonte, limpas ao escolher o valor do canal (marcadores ✏️/🔗).
- Ações da fonte: pausar/retomar, renomear, filtro de conteúdo (lista negra/lista branca por fonte; palavras-chave separadas por vírgulas ou ponto e vírgula de meia largura/largura total, comparadas com os títulos, sem diferenciar maiúsculas de minúsculas); a página do canal pode retomar todas as fontes pausadas de uma vez.
- Gerenciamento de cancelamento de assinaturas: o cancelamento em massa é executado imediatamente após a confirmação e envia um aviso de texto com o resultado; a lista de canais tem um seletor de idioma.

## Envio e mídia

- **Modos de conteúdo**: `title_link` / `title_summary` (resumo de 140 caracteres, baixa apenas a primeira imagem/vídeo) / `title_content` / `title_only` / `content_only` / `media_only`; **exibição da fonte**: `source` / `author` / `none`.
- Textos longos são divididos por comprimento visível (corpo 4096 / legenda de mídia 1024 unidades de código UTF-16); as partes seguintes respondem à primeira; falhas de análise de HTML caem para texto simples.
- Fotos e vídeos podem compartilhar um álbum (máx. 10 por álbum, 30 por entrada); GIFs são enviados separadamente. Imagens acima do limite/longas e formatos não suportados por sendPhoto (AVIF, SVG, HEIC, TIFF etc.) são enviados como documentos para preservar o original (WebP/BMP são enviados como fotos quando as dimensões permitem); mídias enviadas como documento são agrupadas.
- Downloads em streaming evitam OOM; deduplicação por hash de conteúdo + file_id; vídeos incluem miniaturas e duração; proxy de retransmissão de imagens opcional; vídeos acima do limite caem para texto com um aviso (`NOTIFY_OVERSIZED_MEDIA=false` silencia avisos de mídia acima do limite).

## Confiabilidade e agendamento

- Uma fonte é desativada automaticamente após falhas consecutivas de busca (padrão 20) com um aviso; o job de autocorreção verifica a cada 5 minutos: desativações por busca são retomadas após um período de espera de 3 horas, enquanto desativações por envio/outbox cheio são retomadas após 15 minutos quando o Telegram está acessível.
- Nova tentativa persistente via outbox: backoff exponencial de 1 min → 2 h, abandonado após 72 h; retomada no nível de segmento/op.
- Monitoramento de integridade das plataformas: duas rodadas consecutivas de falha de todas as fontes notificam o administrador, e a recuperação notifica novamente; limites de taxa da plataforma (Weibo 403/429, X 429) disparam um período de espera para toda a plataforma (Weibo 15 min / X 10 min) que ignora as fontes dessa plataforma até expirar; downloads de mídia repetem em 5xx (intervalo de 5 s) mas não em 4xx; entradas com falha têm até 3 rodadas de busca, incluindo a rodada de degradação (rodadas 1–2 adiam, rodada 3 degrada em caso de falha).
- Jobs agendados: busca (padrão 5 min, intervalo por fonte), nova tentativa do outbox, autocorreção e varredura de operações pendentes (5 min cada), limpeza (por hora).
- Notificações: proprietário do canal (fonte desativada, falha de mídia/vídeo acima do limite, enfileiramento/abandono após 72h) e administrador (expiração de cookie, erros/recuperação de plataforma); remover o bot de um canal o desativa suavemente e mantém seus dados, então adicioná-lo novamente restaura o proprietário e as assinaturas originais.

## Referência de configuração (ambiente do compose.yaml)

| Variável | Descrição | Padrão |
|---|---|---|
| `BOT_TOKEN` | Token do BotFather (**obrigatório**) | - |
| `TG_API_ID` | api_id da aplicação obtido em my.telegram.org (**obrigatório**, inteiro positivo) | - |
| `TG_API_HASH` | api_hash da aplicação obtido em my.telegram.org (**obrigatório**) | - |
| `TG_SESSION_PATH` | Caminho do arquivo de sessão MTProto (gravado no primeiro login; credencial de login — mantenha em segredo, nunca faça commit) | data/tgsrssr.session |
| `ADMIN_USER_IDS` | Administrador, **obrigatório, exatamente um** ID de usuário positivo; pode usar /cookies e /loget, recebe alertas de plataforma | - |
| `ALLOWED_USER_IDS` | IDs de usuário na lista de permissões, separados por vírgula (opcional; administrador permitido implicitamente) | empty |
| `BOT_PROXY` | Proxy do Telegram (MTProto): `http://`, `socks5://`, `socks5h://` ou um link `t.me/proxy`; vazio = direto | empty |
| `RSS_PROXY` | Proxy para buscas de RSS/plataformas e downloads de mídia (por exemplo, `socks5h://127.0.0.1:1080`; inclui t.me) | empty |
| `RSS_NO_PROXY` | Domínios que ignoram o proxy (separados por vírgula) | empty |
| `RSS_TRUSTED_PRIVATE_HOSTS` | Lista de permissões de fontes privadas confiáveis, `host:port` exato; somente administrador/usuários confiáveis, não é uma lista genérica | empty |
| `RSS_TRUSTED_PRIVATE_SCOPE` | `admin` = somente administrador; `allowed` = administrador + lista de permissões | admin |
| `MAX_MEDIA_DOWNLOAD_MB` | Limite de download de mídia por arquivo (MB, todos os tipos de mídia; limite de transporte 2GB) | 100 |
| `NOTIFY_OVERSIZED_MEDIA` | Notificar o proprietário do canal quando a mídia excede o limite por arquivo e não é enviada (vídeos e imagens/arquivos acima do limite); `false` apenas registra em log | true |
| `MAX_SUBSCRIPTIONS_PER_CHAT` | Assinaturas por canal (0 = ilimitado) | 99 |
| `DB_PATH` | Caminho do SQLite | data/rss_bot.db |
| `MEDIA_DIR` | Diretório de mídia | media |
| `LOG_DIR` | Diretório de logs | logs |
| `RUST_LOG` | Nível de log (EnvFilter do tracing) | info |

Os proxies são controlados somente por `RSS_PROXY`/`BOT_PROXY`: `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` e `NO_PROXY` são ignorados; `BOT_PROXY` cobre apenas a saída do Telegram (MTProto). Veja [compose.example.yaml](../compose.example.yaml) para o conjunto completo de opções ajustáveis (proxy, mídia, cotas, logs etc.).

## MTProto, limites e sessão

O bot se comunica diretamente com o Telegram via MTProto. Uploads e downloads do bot são limitados a 2GB por arquivo (`MAX_VIDEO_FILE_BYTES`). Anexos de mensagens ricas são enviados do disco como mídia padrão; todos os tipos de mídia continuam sujeitos a `MAX_MEDIA_DOWNLOAD_MB` (padrão 100) e a um limite de 200MB de mídia por entrada; os downloads são validados por magic bytes/cabeçalho de contêiner, de modo que páginas de erro HTML e listas HLS nunca são enviadas como mídia.

Na primeira inicialização, o bot faz login com `BOT_TOKEN` mais `TG_API_ID`/`TG_API_HASH` e grava `TG_SESSION_PATH` (padrão `data/tgsrssr.session`). Esse arquivo é a credencial de login: nunca faça commit nem compartilhe; apagá-lo dispara um novo login na próxima inicialização.

## Desenvolvedores

- Rust 1.96+; `cargo build --release --locked`; o esquema fica em [`migrations/`](../migrations/).
- A CI gera imagens amd64/arm64 no push de tags e envia binários estáticos Linux musl com um `SHA256SUMS` combinado; a implantação com Docker é recomendada no Linux, enquanto o Docker Desktop no macOS/Windows exige rede em bridge.

## Agradecimentos

Referências e fontes de dados: [RSSHub](https://github.com/DIYgod/RSSHub), [RSS-to-Telegram-Bot](https://github.com/Rongronggg9/RSS-to-Telegram-Bot), [yt-dlp](https://github.com/yt-dlp/yt-dlp), [TwitterInternalAPIDocument](https://github.com/fa0311/TwitterInternalAPIDocument), [CPython](https://github.com/python/cpython). Dependências de execução: [vaegram](https://github.com/rjriajul/vaegram), [feed-rs](https://github.com/feed-rs/feed-rs), [reqwest](https://github.com/seanmonstar/reqwest), [SQLx](https://github.com/launchbadge/sqlx), [SQLite](https://www.sqlite.org/), [Tokio](https://github.com/tokio-rs/tokio), [Serde](https://github.com/serde-rs/serde), [tracing](https://github.com/tokio-rs/tracing). Implantação e ferramentas: [FFmpeg](https://ffmpeg.org/), [cross](https://github.com/cross-rs/cross). Veja [Cargo.toml](../Cargo.toml) para as demais dependências.

## Licença

Publicado sob a licença MIT. Veja [LICENSE](../LICENSE).
