# snapotter-rs

Portage Rust de [SnapOtter](https://github.com/snapotter-hq/SnapOtter), la
boite a outils de fichiers auto-hebergee (303 outils : images, PDF, video,
audio, documents, archives), avec IA locale.

**Mesures sur le LXC-Labo, conteneurs lances cote a cote : 750 a 800 Mio de
RAM et 8,28 Go d'image pour l'amont, 3 a 9 Mio et 780 Mo pour le port Rust.**
L'amont fait tourner Node + PostgreSQL 17 + Redis 8 + un sidecar Python ;
ce port remplace le tout par un binaire Rust : SQLite, file de jobs
in-process, memes binaires systeme.

## Etat du portage

| Lot | Contenu | Etat |
|---|---|---|
| 0 — Socle | Cargo, axum, SQLite (schema de production), config alignee sur l'amont, scrypt, sessions, roles | **livre** |
| 1 — Contrat | /api/auth/*, /api/v1/health, /api/v1/tools (catalogue 303 outils), /api/v1/tools/{section}/{outil}, /api/v1/download/*, /api/v1/jobs/* | **livre** |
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
| 8 — Harnais de parite | comparaison automatique amont/Rust : codes HTTP, cles de reponse, fichiers produits (pixels, structure, octets). **169 cas, 164 OK** | **livre** |
| 9 — Image et deploiement | Dockerfile multi-etapes, binaire musl statique (12 Mo), compose de deploiement, pdfcpu embarque | **livre** |
| 9 bis — Front | le build statique amont est servi en repli (repli SPA, meme balise base) ; l'API seule reste servie s'il est absent | **livre** |
| 10 — Packs de fonctions IA | les 18 outils qui exigent un modele non installe repondent 501 FEATURE_NOT_INSTALLED, comme l'amont | **livre** |
| 11 — Surface applicative | OIDC, session, config/auth, config/locale, preferences, reglages (politique fermee), comptes, packs IA, cles d'API | **livre** (partiel) |
| 11 bis — Bibliotheque de fichiers | envoi, resultat enregistre, telechargement, vignette, suppression par lot | **livre** |
| 12 — Outils restants | collages, QR, OCR, LibreOffice, pandoc, documents, texte sur image avance | a faire (~49) |
| 13 — Surface applicative (suite) | batch, pipelines, partages, planning, admin, MCP, i18n | a faire |
| 14 — Front | service du build amont (piste A) ou reecriture Rust (piste B) | **cadrage a trancher** |
| 15 — Publication GitHub | depot public AGPL-3.0 avec attribution | a faire |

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

## Verification

```bash
# l'instance de reference (amont) et le port Rust lances cote a cote
SNAP_UPSTREAM_URL=http://192.168.1.8:8090 \
SNAP_RUST_URL=http://192.168.1.8:8092 \
SNAP_UPSTREAM_USERNAME=... SNAP_UPSTREAM_PASSWORD=... \
SNAP_RUST_USERNAME=... SNAP_RUST_PASSWORD=... \
  python3 scripts/parity/compare.py
```

## Documentation

- `SPEC.md` — specification du portage (contrat, schema, strategie, ecarts).
- `tools/extract-registry.mts` — regenere `src/tools/registry.json` a
  partir de la source de l'amont.
- `scripts/parity/compare.py` — harnais de parite amont / port Rust.

## Licence

AGPL-3.0, comme l'amont. Derive de snapotter-hq/SnapOtter (AGPL-3.0) ;
la licence de l'amont s'applique a toute modification. Voir `LICENSE` et
`NOTICE`.