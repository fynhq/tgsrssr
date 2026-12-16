# tgsrssr

> **T**elegram's **R**SS **R**ust — un bot Telegram de diffusion d’abonnements RSS

Pousse périodiquement les nouvelles entrées des flux RSS/Atom vers des canaux/groupes Telegram, avec une **récupération native pour Weibo, X (Twitter) et les canaux Telegram**. Inclut les albums multimédias enrichis, le filtrage de contenu, la recherche inversée de messages, l’envoi reprenable et les nouvelles tentatives persistantes.

[English](../README.md) | [中文](README.zh.md) | [Русский](README.ru.md) | [Español](README.es.md) | [日本語](README.ja.md) | [한국어](README.ko.md) | **Français** | [Português](README.pt.md) | [Deutsch](README.de.md) | [العربية](README.ar.md)

## Démonstration

Canaux d’exemple : [People's Daily](https://t.me/peoplesdailyzh) (Weibo), [Elon Musk](https://t.me/elonmuskxtot) (X), [Hack News](https://t.me/hackernewsyc) (RSS).

## Pourquoi tgsrssr

- **Récupération native des plateformes** : Weibo (texte long complet, complétion multi-images, vidéo HD, sondages → TG Poll), X (images originales via GraphQL et vidéo au débit maximal), canaux Telegram publics.
- **Aucune perte de message** : un envoi en échec retombe sur du texte brut, puis entre dans un outbox persistant (temporisation de 1 min → 2 h, abandon après 72 h).
- **Pipeline multimédia enrichi** : albums mixtes photo/vidéo, gestion des GIF/documents, médias surdimensionnés → documents, dédoublonnage par file_id, téléchargements en flux.
- **Amélioration des messages enrichis** : les textes dépassant la limite d’un seul message (environ 4 094 caractères visibles), les publications avec média de plus de 1 024 caractères, ou plus de 10 photos/vidéos (y compris les documents image) sont regroupés en un seul message enrichi, avec repli sur le découpage/album en cas d’échec. Nécessite Android/iOS 12.8+, Desktop 6.9.2+, macOS 12.9+ et les builds Web K du 2026-07-03 ou plus récents ; les clients plus anciens affichent un message d’incompatibilité.
- **Multi-utilisateurs + niveaux d’administration** : un administrateur + une liste blanche ; la propriété d’un canal revient à son inviteur ; cookies de plateforme partagés.
- **Déploiement léger** : un seul binaire Rust + SQLite, démarrage Docker en une commande ; environ 35 MB de mémoire résidente et un CPU quasi nul ; 10 langues d’interface : English, 中文, Русский, Español, 日本語, 한국어, Français, Português, Deutsch, العربية.

## Démarrage rapide

### Prérequis

- Docker + Docker Compose (Linux recommandé ; `network_mode: host` n’est disponible que sous Linux)
- Un token de bot Telegram ([TG@BotFather](https://t.me/BotFather))
- Des identifiants API Telegram : api_id / api_hash ([my.telegram.org](https://my.telegram.org))
- Votre ID utilisateur Telegram ([TG@userinfobot](https://t.me/userinfobot))

### Docker (recommandé)

```bash
cp compose.example.yaml compose.yaml
# Modifiez compose.yaml : renseignez BOT_TOKEN, TG_API_ID, TG_API_HASH et ADMIN_USER_IDS (un seul ID administrateur positif)
docker compose pull
docker compose up -d
docker logs -f tgsrssr
```

Construire depuis les sources : commentez `image`, décommentez `build: .`, puis exécutez `docker compose up -d --build` (environ 5-10 minutes au premier lancement).

### Binaire statique

Téléchargez une archive tar.gz Linux depuis [Releases](../../../releases) (x86_64 / aarch64, statique musl ; le nom de l’archive contient `-musl`) ainsi que `SHA256SUMS`, vérifiez-la, puis extrayez et exécutez :

```bash
sha256sum -c --ignore-missing SHA256SUMS
tar xzf tgsrssr-vX.Y.Z-<arch>-musl.tar.gz
BOT_TOKEN=xxx TG_API_ID=12345 TG_API_HASH=xxx ADMIN_USER_IDS=123 ./tgsrssr
```

> ffmpeg doit être installé séparément (miniatures et durée des vidéos).

### Première utilisation

1. Envoyez `/start` au bot en discussion privée
2. Ajoutez le bot à votre canal ou groupe (les canaux doivent avoir l’autorisation de publier)
3. Envoyez `/sub <ID du canal ou @username> <URL RSS>` **en discussion privée**

Toutes les commandes sont réservées aux discussions privées ; les groupes/canaux ne sont que des cibles de diffusion.

## Commandes

| Commande | Description |
|---|---|
| `/start` | Présentation et informations de version (identique à `/about`) |
| `/set [canal]` | Panneau de gestion du canal |
| `/list <canal>` | Afficher la liste des abonnements du canal |
| `/sub <canal> <url...>` | Ajouter des abonnements (plusieurs à la fois) |
| `/test <canal> <URL du flux> [index de l’entrée]` | Diffuser immédiatement une entrée d’un flux (0 = la plus récente) |
| `/find <lien de message TG>` | Recherche inversée d’une entrée RSS à partir d’un message TG ; les messages de canal transférés fonctionnent aussi |
| `/cookies` | Gestion des cookies de connexion aux plateformes (administrateur uniquement) |
| `/loget <date>` | Obtenir le fichier journal d’une date donnée (administrateur uniquement) |
| `/about` | À propos (informations de version) |

Seuls l’administrateur et la liste blanche `ALLOWED_USER_IDS` peuvent utiliser le bot ; l’administrateur peut changer la langue de l’interface depuis la liste des canaux ; `/cookies` et `/loget` sont réservés à l’administrateur, et les cookies de plateforme configurés par l’administrateur sont partagés par tous les utilisateurs.
**Toutes les commandes et tous les panneaux inline sont réservés aux discussions privées** : les commandes saisies dans les groupes/canaux sont ignorées sans réponse, et le transfert d’un message de canal pour `/find` doit aussi se faire en discussion privée. `/sub`, `/test` et `/list` doivent nommer explicitement le canal (`@username` ou ID numérique).

**Limites** : pour les non-administrateurs, `/sub` et `/test` partagent une limite de 10 par minute (les administrateurs en sont exemptés) ; un `/sub` accepte au maximum 10 URL dédoublonnées ; chaque canal est limité par défaut à 99 abonnements, et chaque utilisateur non-administrateur à 300 au total et 20 sources de plateforme (paramétrable, 0 = illimité). Les commandes hors limite sont rejetées en bloc.

## Sources prises en charge

Tout flux RSS 2.0 / Atom (avec requêtes conditionnelles ETag / Last-Modified), plus ces sources natives :

| Plateforme | URL d’abonnement | Exigences et capacités |
|---|---|---|
| Weibo | `https://weibo.com/u/<uid>` | Cookie de connexion requis ; texte long complet, complétion multi-images (>9), vidéo HD, conversion des emojis, sondages → TG Poll épinglé, blocs de citation, couvertures d’articles/lives |
| X / Twitter | `https://x.com/<screen_name>` | Cookie `auth_token` requis ; tweets longs complets, images originales, vidéo au débit maximal, liens automatiques @/#/$, retweets/citations en blocs de citation |
| Telegram | `https://t.me/<channel>` | Canaux publics uniquement, sans connexion ; hyperliens conservés, réponses en blocs de citation |

RSSHub local : la protection SSRF refuse par défaut les adresses privées/boucle locale ; ajoutez le `host:port` exact dans `RSS_TRUSTED_PRIVATE_HOSTS` (par ex. `rsshub:1200`). Cette liste blanche ne s’applique qu’aux administrateurs/utilisateurs de confiance (portée par défaut `admin`) et n’est pas une liste blanche générale pour réseaux privés ; `RSS_NO_PROXY` n’affecte que le routage. Les médias d’une entrée n’héritent de la liste blanche que s’ils sont de même origine que le flux abonné (scheme+host+port) ; un flux public ne peut pas s’en servir pour atteindre le réseau interne.

## Panneau de gestion des canaux (/set)

- Listes de canaux/sources paginées (10 par page) avec le nombre d’abonnements ; sources les plus récentes en premier ; sources en pause marquées ⏸.
- Paramètres du canal : intervalle (30 min par défaut), mode de contenu, affichage de la source, média en dessous (n’affecte que la légende des photos/vidéos/animations), aperçu des liens ; surcharges par source, effacées lorsqu’on choisit la valeur du canal (marqueurs ✏️/🔗).
- Actions sur une source : pause/reprise, renommage, filtre de contenu (liste noire/blanche par source ; mots-clés séparés par des virgules ou points-virgules demi-chasse/pleine chasse, comparés aux titres sans tenir compte de la casse) ; la page du canal peut réactiver toutes les sources en pause d’un seul coup.
- Gestion des désabonnements : le désabonnement groupé s’exécute immédiatement après confirmation et envoie un avis texte du résultat ; la liste des canaux permet de changer la langue de l’interface.

## Diffusion et médias

- **Modes de contenu** : `title_link` / `title_summary` (résumé de 140 caractères, ne télécharge que la première image/vidéo) / `title_content` / `title_only` / `content_only` / `media_only` ; **affichage de la source** : `source` / `author` / `none`.
- Les textes longs sont découpés selon la longueur visible (corps 4096 / légende multimédia 1024 unités de code UTF-16) ; les parties suivantes répondent à la première ; un échec d’analyse HTML retombe sur du texte brut.
- Photos et vidéos peuvent partager un même album (10 maximum par album, 30 par entrée) ; les GIF sont envoyés séparément. Les images surdimensionnées/allongées et les formats non pris en charge par sendPhoto (AVIF, SVG, HEIC, TIFF, etc.) sont envoyés en documents pour préserver l’original (WebP/BMP sont envoyés en photos lorsque leurs dimensions le permettent) ; les médias envoyés en documents sont regroupés.
- Les téléchargements en flux évitent les OOM ; dédoublonnage par hash de contenu + file_id ; les vidéos incluent miniature et durée ; proxy relais d’images en option ; les vidéos surdimensionnées retombent en texte avec un avis (`NOTIFY_OVERSIZED_MEDIA=false` désactive les avis de médias surdimensionnés).

## Fiabilité et planification

- Une source est désactivée automatiquement après des échecs de récupération consécutifs (20 par défaut), avec notification ; la tâche d’auto-réparation vérifie toutes les 5 minutes : les désactivations dues à la récupération reprennent après un refroidissement de 3 heures, celles dues à l’envoi/outbox plein après 15 minutes dès que Telegram est joignable.
- Nouvelles tentatives via outbox persistant : temporisation exponentielle de 1 min → 2 h, abandon après 72 h ; reprise au niveau des segments/opérations.
- Surveillance de l’état des plateformes : deux cycles consécutifs où toutes les sources échouent notifient l’administrateur, et le rétablissement notifie à nouveau ; les limites de débit d’une plateforme (Weibo 403/429, X 429) déclenchent un refroidissement global de la plateforme (Weibo 15 min / X 10 min) qui ignore les sources de cette plateforme jusqu’à expiration ; les téléchargements de médias réessaient sur 5xx (intervalle de 5 s) mais pas sur 4xx ; les entrées en échec disposent de 3 cycles de récupération au maximum, cycle de dégradation inclus (les cycles 1–2 reportent, le cycle 3 passe en mode dégradé en cas d’échec).
- Tâches planifiées : récupération (5 min par défaut, selon l’intervalle de la source), nouvelles tentatives de l’outbox, auto-réparation et balayage des opérations en attente (5 min chacune), nettoyage (toutes les heures).
- Notifications : propriétaire du canal (source désactivée, échec multimédia/vidéo surdimensionnée, mise en file/abandon à 72 h) et administrateur (expiration de cookie, erreurs/rétablissement de plateforme) ; retirer le bot d’un canal le désactive en douceur et conserve ses données, de sorte qu’un nouvel ajout restaure le propriétaire d’origine et ses abonnements.

## Référence de configuration (environnement compose.yaml)

| Variable | Description | Défaut |
|---|---|---|
| `BOT_TOKEN` | Token BotFather (**obligatoire**) | - |
| `TG_API_ID` | api_id d’application obtenu sur my.telegram.org (**obligatoire**, entier positif) | - |
| `TG_API_HASH` | api_hash d’application obtenu sur my.telegram.org (**obligatoire**) | - |
| `TG_SESSION_PATH` | Chemin du fichier de session MTProto (écrit à la première connexion ; c’est un identifiant de connexion — gardez-le privé, ne le committez jamais) | data/tgsrssr.session |
| `ADMIN_USER_IDS` | Administrateur, **obligatoire, exactement un** ID utilisateur positif ; peut utiliser /cookies et /loget, reçoit les alertes de plateforme | - |
| `ALLOWED_USER_IDS` | IDs utilisateurs en liste blanche, séparés par des virgules (facultatif ; l’administrateur est implicitement autorisé) | empty |
| `BOT_PROXY` | Proxy Telegram (MTProto) : `http://`, `socks5://`, `socks5h://` ou un lien `t.me/proxy` ; vide = direct | empty |
| `RSS_PROXY` | Proxy pour les récupérations RSS/plateformes et les téléchargements de médias (par ex. `socks5h://127.0.0.1:1080` ; inclut t.me) | empty |
| `RSS_NO_PROXY` | Domaines contournant le proxy (séparés par des virgules) | empty |
| `RSS_TRUSTED_PRIVATE_HOSTS` | Liste blanche de sources privées de confiance, `host:port` exact ; administrateurs/utilisateurs de confiance uniquement, pas une liste blanche générale | empty |
| `RSS_TRUSTED_PRIVATE_SCOPE` | `admin` = administrateur uniquement ; `allowed` = administrateur + liste blanche | admin |
| `MAX_MEDIA_DOWNLOAD_MB` | Limite de téléchargement multimédia par fichier (MB, tous types de médias ; plafond de transport 2GB) | 100 |
| `NOTIFY_OVERSIZED_MEDIA` | Notifier le propriétaire du canal lorsqu’un média dépasse la limite par fichier et n’est pas diffusé (vidéos et images/fichiers surdimensionnés) ; `false` se contente de journaliser | true |
| `MAX_SUBSCRIPTIONS_PER_CHAT` | Abonnements par canal (0 = illimité) | 99 |
| `DB_PATH` | Chemin SQLite | data/rss_bot.db |
| `MEDIA_DIR` | Répertoire des médias | media |
| `LOG_DIR` | Répertoire des journaux | logs |
| `RUST_LOG` | Niveau de journalisation (tracing EnvFilter) | info |

Les proxys sont contrôlés uniquement par `RSS_PROXY`/`BOT_PROXY` : `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` et `NO_PROXY` sont ignorés ; `BOT_PROXY` ne couvre que la sortie Telegram (MTProto). Voir [compose.example.yaml](../compose.example.yaml) pour l’ensemble des réglages disponibles (proxy, médias, quotas, journalisation, etc.).

## MTProto, limites et session

Le bot communique directement avec Telegram via MTProto. Les envois et téléchargements du bot sont plafonnés à 2GB par fichier (`MAX_VIDEO_FILE_BYTES`). Les pièces jointes des messages enrichis sont envoyées depuis le disque comme les médias standard ; tous les types de médias restent soumis à `MAX_MEDIA_DOWNLOAD_MB` (100 par défaut) et à un plafond de 200MB de médias par entrée ; les téléchargements sont validés par les octets magiques/l’en-tête du conteneur, de sorte que les pages d’erreur HTML et les manifestes HLS ne sont jamais envoyés comme médias.

Au premier démarrage, le bot se connecte avec `BOT_TOKEN` plus `TG_API_ID`/`TG_API_HASH` et écrit `TG_SESSION_PATH` (par défaut `data/tgsrssr.session`). Ce fichier est l’identifiant de connexion : ne le committez ni ne le partagez jamais ; le supprimer déclenche une nouvelle connexion au démarrage suivant.

## Développeurs

- Rust 1.96+ ; `cargo build --release --locked` ; le schéma se trouve dans [`migrations/`](../migrations/).
- La CI construit les images amd64/arm64 lors du push d’un tag et publie les binaires statiques Linux musl avec un `SHA256SUMS` combiné ; le déploiement Docker est recommandé sous Linux, tandis que Docker Desktop sous macOS/Windows nécessite un réseau bridge.

## Remerciements

Références et sources de données : [RSSHub](https://github.com/DIYgod/RSSHub), [RSS-to-Telegram-Bot](https://github.com/Rongronggg9/RSS-to-Telegram-Bot), [yt-dlp](https://github.com/yt-dlp/yt-dlp), [TwitterInternalAPIDocument](https://github.com/fa0311/TwitterInternalAPIDocument), [CPython](https://github.com/python/cpython). Dépendances d’exécution : [vaegram](https://github.com/rjriajul/vaegram), [feed-rs](https://github.com/feed-rs/feed-rs), [reqwest](https://github.com/seanmonstar/reqwest), [SQLx](https://github.com/launchbadge/sqlx), [SQLite](https://www.sqlite.org/), [Tokio](https://github.com/tokio-rs/tokio), [Serde](https://github.com/serde-rs/serde), [tracing](https://github.com/tokio-rs/tracing). Déploiement et outils : [FFmpeg](https://ffmpeg.org/), [cross](https://github.com/cross-rs/cross). Voir [Cargo.toml](../Cargo.toml) pour les autres dépendances.

## Licence

Publié sous licence MIT. Voir [LICENSE](../LICENSE).
