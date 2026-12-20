# snapotter-rs

Portage Rust de [SnapOtter](https://github.com/snapotter-hq/SnapOtter), la
boite a outils de fichiers auto-hebergee (303 outils : images, PDF, video,
audio, documents, archives), avec IA locale.

**Mesures sur le LXC-Labo, conteneurs lances cote a cote : 851 a 1024 Mio de
RAM (au pic du harnais de verification) et 8,28 Go d image pour l amont,
12,6 a 16,1 Mio de RSS (19 a 183 Mio sur `docker stats`, le pic venant des
sous-processus des outils) et 2,86 Go pour le port Rust.**
L amont fait tourner Node + PostgreSQL 17 + Redis 8 + un sidecar Python ;
ce port remplace le tout par un binaire Rust : SQLite, file de jobs
in-process, memes binaires systeme. L image du port est plus grosse
qu elle ne l etait (elle embarque LibreOffice, Chromium et un
environnement Python avec PyMuPDF, pdf2docx, fontTools et Playwright),
mais la memoire reste le critere : les moteurs ne demarrent que sur
l outil demande.

## Etat du portage

| Lot | Contenu | Etat |
|---|---|---|
| 0 — Socle | Cargo, axum, SQLite (schema de production), config alignee sur l'amont, scrypt, sessions, roles | **livre** |
| 1 — Contrat | /api/auth/*, /api/v1/health, /api/v1/tools/{section}/{outil}, /api/v1/download/*, /api/v1/jobs/* | **livre** |
| 2 — Moteur d'outils | Cadre d'execution, DSL de validation zod-compatible, sorties multiples, file de jobs in-process | **livre** |
| 3 — Outils image | resize, convert, crop, rotate, grayscale, compress, adjust-colors (12 reglages), optimize-for-web, border, circle-crop, rounded-crop, pixelate, vignette, duotone, lqip-placeholder, color-blindness, replace-color, sharpening, strip-metadata, info, color-palette, histogram, image-pad, optimize-svg, vectorize, text-overlay, watermark-text, split, compare, bulk-rename, sprite-sheet, find-duplicates, favicon | **livre** (31/303) |
| 4 — Outils data / fichiers | base64, convert-case, csv-json, yaml-json, merge-csvs, create-zip, extract-zip, merge-text | **livre** (8/303) |
| 5 — Outils PDF | merge-pdf, split-pdf, rotate-pdf, extract-pages, remove-pages, protect-pdf, unlock-pdf, repair-pdf, linearize-pdf, pdf-to-image, image-to-pdf (qpdf + Ghostscript + apercus) | **livre** (11/303) |
| 5 bis — Outils PDF (pdfcpu) | crop-pdf, resize-pdf-pages, nup-pdf, booklet-pdf, watermark-pdf, pdf-page-numbers, flatten-pdf, grayscale-pdf, pdfa-convert, compress-pdf, organize-pdf, multi-tool-pdf, pdf-to-markdown (pdfcpu v0.13.0 + Ghostscript + qpdf) | **livre** (13/303) |
| 5 ter — OCR | ocr, ocr-pdf (Tesseract, modeles de langues et detection de script) | **livre** (2/303) |
| 5 quater — Donnees et metadonnees | split-csv, pdf-to-text, pdf-metadata, proportion-calculator | **livre** (4/303) |
| 5 quinquies — Documents | word-to-pdf, excel-to-pdf, powerpoint-to-pdf, html-to-pdf, markdown-to-html, markdown-to-docx, markdown-to-pdf, convert-document, convert-spreadsheet, convert-presentation, to-epub, epub-convert (LibreOffice + pandoc 3.10) | **livre** (12/303) |
| 5 sexies — Divers | edit-metadata (EXIF), stabilize-video (vidstab), stitch (couture) | **livre** (3/303) |
| 6 — Outils video / audio | convert, resize, rotate, mute, merge, compress, vitesse, decoupe, fondu, silences, normalisation, GIF, sous-titres, forme d'onde, sonnerie, metadonnees | **livre** (26/303) |
| 6 bis — Outils video / audio (ffmpeg) | crop-video, change-fps, reverse-video, video-loudnorm, aspect-pad, blur-pad, audio-channels, pitch-shift, replace-audio, video-to-frames, watermark-video, video-to-webp, video-to-avif, noise-reduction, split-audio, images-to-video, gif-webp, convert-subtitles, embed-subtitles, burn-subtitles | **livre** (20/303) |
| 7 — Presets de conversion | 112 outils derives des outils de base (jpg-to-png, m4a-to-mp3, mp4-to-gif, compress-image-to-100kb...) | **livre** (112/303) |
| 8 — Harnais de parite | comparaison automatique amont/Rust : codes HTTP, cles de reponse, fichiers produits (pixels, structure, octets). **225 cas, 225 identiques** (fichier produit compris, pixels compares) ; plus 54 cas de contrat HTTP (ordre 401 / 404 / 415 / 501 / 400-406), 6 cas d en-tetes, 15 routes consommees par le front embarque (memes schemas, hors les donnees propres a chaque instance) , les 443 couples (methode, chemin) annonces par l openapi.yaml amont (memes codes de reponse) , 39 cas de vivacite des routes d administration (le port doit rester vivant), 181 cas sur les routes reelles de l amont (ses sources sont relues), un controle statique des verrous et 17 cas de boucle OIDC complete (page, PKCE, rappel, session, compte cree, nom d utilisateur) contre un faux fournisseur d identite | **livre** |
| 9 — Image et deploiement | Dockerfile multi-etapes, binaire musl statique (12 Mo), compose de deploiement, pdfcpu embarque | **livre** |
| 9 bis — Front | le build statique amont est **versionne dans le depot** (`web/`) et servi en repli (repli SPA, meme balise base) ; l'API seule reste servie s'il est absent | **livre** |
| 10 — Packs de fonctions IA | les 17 outils qui exigent un modele non installe repondent 501 FEATURE_NOT_INSTALLED, comme l'amont | **livre** |
| 11 — Surface applicative | OIDC, session, config/auth, config/locale, preferences, reglages (politique fermee), comptes, packs IA, cles d'API | **livre** (partiel) |
| 11 bis — Bibliotheque de fichiers | envoi, resultat enregistre, telechargement, vignette, suppression par lot | **livre** |
| 12 — Outils restants | compose, collage, meme-generator, gif-tools, smart-crop, content-aware-resize, image-enhancement, beautify, qr-generate, barcode-generate, barcode-read, html-to-image, json-xml, xml-to-csv, csv-excel, chart-maker, redact-pdf, sign-pdf, pdf-to-word, convert-font | **livre** (286/303 repondent ; les 17 autres exigent un pack IA absent et repondent 501, comme l amont) |
| 13 — Surface applicative (suite) | modeles de memes, pipelines (outils, liste, enregistrement, execution, lot), roles, equipes, audit, metriques, administration, avis, captures d URL, documentation de l API (OpenAPI, llms.txt), metadonnees et archive de la bibliotheque | **livre** (l instance en service ne sert ni partages, ni planning, ni MCP) |
| 14 — Front | le build statique amont est servi en repli SPA (piste A) | **livre** |
| 15 — Publication GitHub | depot public AGPL-3.0 avec attribution | **livre** (github.com/Je-Bin/SnapOtter-Rust) |

## Surface de securite

Comme l'amont, le port pose sur **toutes** les reponses les en-tetes de
securite (CSP, HSTS, `X-Frame-Options`, `X-Content-Type-Options`,
`X-XSS-Protection`, `Referrer-Policy`, `Permissions-Policy`) et un
identifiant `x-request-id` repris dans le corps des erreurs. Comme l amont, seules les routes qui declarent une limite en portent les
en-tetes `x-ratelimit-limit`, `x-ratelimit-remaining` et
`x-ratelimit-reset` : les routes d outil (`RATE_LIMIT_PER_MIN`, 1000 par
defaut, 0 pour illimite), les routes de fichiers et de pipelines (60 par
minute), la recherche d URL (200 par heure) et la connexion
(`LOGIN_ATTEMPT_LIMIT`, 30).

L'authentification precede le routage, comme en amont : toute route
`/api/*` qui n'est pas publique (`/api/v1/health`, `/api/v1/config/`,
`/api/auth/`, `/api/v1/download/`, `/api/v1/jobs/`, `/api/docs`,
`/api/v1/openapi.*`, `/api/v1/scim/`...) repond **401** avant meme
d'exister : aucune route n'est annoncee a un appelant non authentifie.

## Demarrage

```bash
cargo build --release
DATA_DIR=/data PORT=1349 DEFAULT_USERNAME=admin DEFAULT_PASSWORD=... \
  ./target/release/snapotter-rs
```

Les variables d'environnement sont celles de l'amont (`DATA_DIR`, `PORT`,
`AUTH_ENABLED`, `DEFAULT_USERNAME`, `DEFAULT_PASSWORD`,
`SESSION_DURATION_HOURS`, `CONCURRENT_JOBS`, `MAX_UPLOAD_SIZE_MB`,
`DEFAULT_LOCALE`, `BASE_PATH`, ...) : un basculement de conteneur ne
change rien au compose.

Une variable s'y ajoute : `OIDC_FORCE_LOGIN=true` (eteint par defaut)
renvoie le visiteur vers le fournisseur d'identite des qu'aucune session
n'est ouverte, sans ecran de connexion intermediaire. Le compte du
fournisseur devient alors le seul compte de l'application ; la page
`/login` reste ouverte pour le formulaire local.

## Deploiement de reference

L'instance en service du port tourne dans un LXC Proxmox dedie
(`LXC-SnapOtter`, Debian 13, Docker) ; le vhost `tools.jebin.ch` est
protege par l'outpost Authentik et pointe vers le conteneur.

```bash
# image et donnees
docker load < snapotter-rs-1.0.0.tar
mkdir -p /srv/snapotter-data

# conteneur : les donnees de l application sont dans /srv, hors du
# repertoire Docker, pour etre sauvegardees telles quelles
docker run -d --name snapotter-rs-prod --restart unless-stopped \
  -p 192.168.1.26:1349:1349 \
  -v /srv/snapotter-data:/data \
  --env-file /etc/snapotter/prod.env \
  snapotter-rs:1.0.0
```

Le fichier d'environnement reprend les reglages de l'amont, avec
`EXTERNAL_URL=https://tools.jebin.ch` (l'URL de rappel OIDC declaree chez
le fournisseur) et `OIDC_FORCE_LOGIN=true` (le visiteur est renvoye vers
le fournisseur d'identite, sans second ecran de connexion).

La sauvegarde est un job `vzdump` quotidien vers PBS : les donnees de
l'application sont sauvegardees, l'image Docker est exclue car elle se
reconstruit depuis le depot.

## Verification

```bash
# l'instance de reference (amont) et le port Rust lances cote a cote
SNAP_UPSTREAM_URL=http://192.168.1.8:8090 \
SNAP_RUST_URL=http://192.168.1.8:8092 \
SNAP_UPSTREAM_USERNAME=... SNAP_UPSTREAM_PASSWORD=... \
SNAP_RUST_USERNAME=... SNAP_RUST_PASSWORD=... \
  python3 scripts/parity/compare.py
```

## Migration d une instance en service

Le port lit une base SQLite ; l amont range ses donnees dans un
PostgreSQL embarque au conteneur. Le script de migration exporte les
tables de l amont, les importe dans la base du port et recopie les
fichiers :

```bash
# export des tables de l amont
python3 scripts/migrate/instance.py dump --host <hote> --container snapotter --out /tmp/snapotter-dump.json
# import dans la base du port
python3 scripts/migrate/instance.py import --dump /tmp/snapotter-dump.json --db /data/snapotter.db
# fichiers
python3 scripts/migrate/instance.py files --host <hote> --container snapotter --out /data/files
```

Les empreintes de mots de passe sont conservees telles quelles : le
hachage scrypt de l amont et celui du port sont compatibles, un compte
migre se connecte avec son mot de passe d origine.

## Ecarts de rendu

Le harnais compare les fichiers produits pixel par pixel. Tout est identique,
sauf quatre cas qui restent sous son seuil de tolerance (2,0), mesures et
detailles dans `SPEC.md` : l arrondi du melange de `compose` (0,0, un
niveau), `beautify` (0,001), l anticrenelage des decoupes (0,0 avec 2 niveaux
d ecart au plus) et l echantillonnage du collage (0,337). Les 225 cas du
harnais, les 54 du contrat, les 6 des en-tetes, les 15 du front, les 443 de la
surface de routes, les 39 de vivacite et les 181 des routes reelles de
l amont sont sans ecart.
## Documentation

- `SPEC.md` — specification du portage (contrat, schema, strategie, ecarts).
- `tools/extract-registry.mts` — regenere `src/tools/registry.json` a
  partir de la source de l'amont.
- `scripts/parity/compare.py` — harnais de parite amont / port Rust.
- `scripts/parity/contract_matrix.py` — controle du contrat HTTP (ordre
  authentification / 404 / 415 / 501 / 400-406) sur 54 cas mesures.
- `scripts/parity/headers.py` — controle des en-tetes HTTP (securite, debit)
  sur 6 cas mesures.
- `scripts/parity/front_routes.py` — controle des schemas de reponse des
  routes que consomme le front embarque.
- `scripts/parity/routes.py` — controle de la surface de routes : les 443
  couples (methode, chemin) annonces par l openapi.yaml amont sont appeles sur
  les deux instances et leurs codes de reponse compares.
- `scripts/parity/admin_liveness.py` — controle de vivacite des routes
  d administration, joue sur le port (le compte administrateur de l amont n est
  pas accessible) : chaque route doit repondre et l instance doit rester
  vivante.
- `scripts/parity/lock_scan.py` — controle statique des verrous : aucune
  fonction ne doit reprendre le verrou de la base qu elle detient deja.
- `scripts/parity/source_routes.py` — controle des routes reelles de l amont :
  ses sources sont relues et chaque enregistrement de route est appele sur
  les deux instances (181 cas).
- `scripts/verify.sh` — les huit controles d un coup (harnais, contrat,
  en-tetes, schemas du front, surface de routes, vivacite de l
  administration, reprise du verrou, routes reelles de l amont). Il sort en
  erreur des qu un cas s ecarte.
- `scripts/build/image.sh` — construction reproductible de l'image (le front
  est versionne, rien n'est extrait du conteneur amont).

## Licence

AGPL-3.0, comme l'amont. Derive de snapotter-hq/SnapOtter (AGPL-3.0) ;
la licence de l'amont s'applique a toute modification. Voir `LICENSE` et
`NOTICE`.