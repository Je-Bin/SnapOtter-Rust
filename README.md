# snapotter-rs

Portage Rust de [SnapOtter](https://github.com/snapotter-hq/SnapOtter), la
boite a outils de fichiers auto-hebergee (320 outils : images, PDF, video,
audio, documents, archives), avec IA locale.

**Mesures sur le LXC-Labo : 602,5 Mio de RAM et 8,28 Go d'image pour l'amont,
9,2 Mio et 726 Mo pour le port Rust.**
L'amont fait tourner Node + PostgreSQL 17 + Redis 8 + un sidecar Python, soit
**412 Mio de RAM** pour un conteneur de 8,28 Go. Ce port remplace le tout par
un binaire Rust : SQLite, file de jobs in-process, memes binaires systeme.

## Etat du portage

| Lot | Contenu | Etat |
|---|---|---|
| 0 — Socle | Cargo, axum, SQLite (schema de production), config alignee sur l'amont, scrypt, sessions, roles | **livre** |
| 1 — Contrat | /api/auth/*, /api/v1/health, /api/v1/tools (catalogue 303 outils, aligne sur l'instance en service), /api/v1/tools/{section}/{outil}, /api/v1/download/*, /api/v1/jobs/* | **livre** |
| 2 — Moteur d'outils | Cadre d'execution, validation des reglages, format de sortie, progression, file de jobs | **livre** |
| 3 — Outils image | resize, convert, crop, rotate (angles, miroirs), grayscale, compress + DSL de validation zod-compatible | **en cours** (5/303) |
| 4 — Outils data / fichiers | base64, convert-case, csv-json, yaml-json, merge-csvs | **livre** (5/303) |
| 5 — Outils PDF | merge-pdf, split-pdf, rotate-pdf, extract-pages, remove-pages, protect-pdf, unlock-pdf, repair-pdf, linearize-pdf (qpdf) + apercu Ghostscript | **livre** (9/303) |
| 5 — Outils documents / archives / donnees | LibreOffice, pandoc, zip | a faire |
| 6 — Surface applicative | fichiers, batch, pipelines, partages, planning, admin, MCP, i18n | a faire |
| 7 — Front | service du build amont (piste A) ou reecriture Rust (piste B) | **cadrage a trancher** |
| 8 — Surface applicative | fichiers, batch, pipelines, partages, planning, admin, MCP, i18n | a faire |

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

## Documentation

- `SPEC.md` — specification du portage (contrat, schema, strategie).
- `tools/extract-registry.mts` — regenere `src/tools/registry.json` a
  partir du depot amont (`npx tsx tools/extract-registry.mts <chemin>`).

## Licence

AGPL-3.0, comme l'amont. Derive de snapotter-hq/SnapOtter (AGPL-3.0) ;
la licence de l'amont s'applique a toute modification. Voir `LICENSE` et
`NOTICE`.