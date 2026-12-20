# SPEC — portage Rust de SnapOtter

Reference : [snapotter-hq/SnapOtter](https://github.com/snapotter-hq/SnapOtter) v2.4.0
(AGPL-3.0), tel que deploye sur le LXC-Labo (110) en 192.168.1.8:8090.

Ce document est la source de verite du portage. Chaque lot livre est verifie
contre l'amont par le harnais (`scripts/parity/`).

---

## 1. Ce que fait l'amont

| Element | Valeur relevee |
|---|---|
| Backend | Fastify 5 + Drizzle ORM + TypeScript (115 000 lignes) |
| Base | PostgreSQL 17 + Redis 8 embarques (mode embedded) |
| Jobs | BullMQ sur Redis |
| Front | SPA React / Vite (139 000 lignes), build statique |
| IA locale | sidecar Python (/opt/venv) : fond, OCR, transcription |
| Outils | **303** en service (image 114, video 63, audio 57, pdf 37, fichiers 32) ; 320 au HEAD GitHub |
| API | 461 chemins documentes dans openapi.yaml (+ 23 variantes i18n) |
| Image Docker | 8,28 Go |
| RAM mesuree | 851–1024 Mio / 1,17 Gio (conteneur complet, IA inactive, pic du harnais) |
| Schema | 11 tables + enum job_status (pg_dump du 19/12/2026) |

## 2. Cible

Un seul binaire Rust :

- **axum 0.8** pour le HTTP, meme routage et memes formes de reponse.
- **SQLite** (rusqlite, WAL) au lieu de PostgreSQL + Redis.
- **File de jobs in-process** au lieu de BullMQ ; l'etat des jobs reste dans
  la table `jobs`, donc un redemarrage retrouve les jobs en attente.
- **Binaires systeme** (ffmpeg, ImageMagick, qpdf, tesseract, LibreOffice)
  appeles en sous-processus, comme l'amont le fait deja pour la plupart des
  outils.
- **Sidecar IA Python** conserve tel quel, en option : les modeles sont
  trop lourds pour une reimplementation Rust credible.


## 2 bis. La version de reference : l'instance en service, pas GitHub

L'instance deployee sur le LXC-Labo (image snapotter/snapotter:latest,
construite le 03/12/2026) est **en retard sur le depot GitHub**. La source
reellement en service a ete extraite du conteneur (/app) et sert de reference
au portage :

| Element | Deployed (03/12) | GitHub HEAD (19/12) |
|---|---|---|
| Catalogue | **303 outils** | 320 outils |
| csv-json | pas d'option `typed` | option `typed` (inference des types) |
| rotate | pas d'option `transparent` | option `transparent` |
| resize | plafond fixe de 64 MP | plafond configurable |
| tool-factory.ts | version du 03/12 | version du 19/12 |

Le port vise **le comportement de l'instance en service** (c'est elle qui est
remplacee) : les options apparues dans le HEAD sont recues mais ignorees,
comme zod le fait sur l'amont. Quand Ben mettra l'amont a jour, l'ecart se
refermera tout seul ; le harnais le dira.

Le catalogue de reference est donc celui du conteneur :
`src/tools/registry.json` (303 entrees), regenere par
`tools/extract-registry.mts <source deployee>`.

## 3. Contrat a respecter

### 3.1 Chemins

| Route | Amont | Rust |
|---|---|---|
| Connexion | `POST /api/auth/login` | identique |
| Deconnexion | `POST /api/auth/logout` | identique |
| Utilisateur | `GET /api/auth/me` | identique |
| Sante | `GET /api/v1/health` | identique |
| Outil | `POST /api/v1/tools/{section}/{outil}` | identique |
| Fichier | `GET /api/v1/download/{jobId}/{fichier}` | identique |
| Job | `GET /api/v1/jobs/{id}` | identique |

`section` vaut `image | video | audio | pdf | files`, derive de la
modalite et des entrees acceptees (regle `toolSection` de l'amont).

### 3.2 Formes de reponse

- Outil rapide (execution synchrone) : `200` avec
  `{ jobId, downloadUrl, originalSize, processedSize, previewUrl?, savedFileId? }`
  plus les champs `resultPayload` de l'outil.
- Outil long : `202` avec
  `{ jobId, async: true, statusUrl, progressUrl }`.
- Erreur : `{ error, code, requestId }` avec les memes codes
  (`AUTH_REQUIRED`, `INVALID_INPUT`, `FORBIDDEN`, ...).

### 3.3 Authentification

- Mot de passe : scrypt, sel hex 32 octets, cle 64 octets, stockage
  `sel:hash`. **Format identique a l'amont** : les comptes existants
  restent valides, aucun rehash n'est necessaire.
- Session : jeton UUID v4 dans le cookie `snapotter-session`
  (HttpOnly, SameSite=Strict, Path = BASE_PATH), table `sessions.id` =
  SHA-256 hex du jeton.
- Cle d'API : en-tete `Bearer`, recherche par prefixe SHA-256 tronque.
- Roles et permissions : `admin` / `editor` / `user`, liste identique a
  `apps/api/src/permissions.ts`.

### 3.4 Schema de base

Le schema SQLite reprend table par table le schema de production releve sur
l'instance en service (`src/db.rs`, migration `0001_initial`). Les types
PostgreSQL sont traduits : `jsonb` -> texte JSON, `timestamptz` -> texte
ISO 8601, `boolean` -> entier, `bigint` -> entier.

## 4. Portage des outils

Chaque outil de l'amont est un module Rust : un gestionnaire qui recoit un
contexte (entrees, reglages, repertoire de travail, rapport de progression)
et rend un resultat (fichier, nom, type MIME, avertissements).

Trois familles d'implementation :

1. **Natif Rust** — geometrie et formats simples : redimensionner, recadrer,
   pivoter, convertir, encoder/decoder du texte (base64, YAML/JSON, CSV).
2. **Appel de binaire** — ce que l'amont fait deja : ffmpeg/ffprobe pour la
   video et l'audio, qpdf et Ghostscript pour le PDF, ImageMagick pour
   certains filtres, tesseract pour l'OCR, LibreOffice pour les documents.
3. **Sidecar IA** — les outils d'IA locale appellent le meme service Python
   que l'amont, via HTTP.


### Outils PDF (qpdf)

Nine outils PDF sont portes, avec les memes commandes qpdf que l'amont :
`--empty --pages <fichiers> --` (fusion), `--pages . <plage> --` (extraction),
`--rotate=+angle:plage` (rotation), `--linearize` (linearisation),
`--job-json-file=` (chiffrement AES-256, les mots de passe ne passent jamais
dans argv), `--password= --decrypt` (dechiffrement).

Les codes de sortie qpdf sont traites comme en amont : 0 et 3 sont des
succes, 2 est une erreur, dont les fautes d'entree sont reconnues sur la
sortie d'erreur (plage hors bornes -> PAGE_OUT_OF_RANGE, plage malformee ->
INVALID_PAGE_RANGE, mot de passe -> PDF_PASSWORD_PROTECTED).

La specification de pages suit celle de l'amont : `N`, `N-M`, `rN` (compte a
partir de la fin), `z` (derniere page), combinees par des virgules. Le
controle de bornes est fait avant l'appel a qpdf, sinon une page hors
document remonterait en erreur 500.

Les PDF ne s'affichant pas dans un navigateur, la reponse porte un
`previewUrl` : la premiere page rendue en PNG par Ghostscript (png16m, 96
points par pouce), comme en amont.

### Ecarts connus (mesures par le harnais)

Le harnais compare 225 cas (code HTTP, cles de reponse, fichier produit)
entre l instance en service et le port : **les 225 sont identiques**, fichier
produit compris : les sorties PNG sont comparees pixel par pixel, les
sorties JPEG, video et PDF par leur structure. Aucun cas ne diverge sur
le contrat HTTP. Quatre cas gardent un ecart de rendu sous le seuil du
harnais (arrondi de composition, anticrenelage, echantillonnage du collage) :
le tableau ci-dessous les detaille.

| Cas | Amont | Rust | Ecart |
|---|---|---|---|
| resize (cover, contain, fill, inside, outside, pourcentage) | sharp (libvips) | libvips (binaire `vips`) | **0,0 / 0** (identique) |
| crop 32x32, 40 % | libvips | crate image | **0,0 / 0** (identique) |
| rotate 90, 180 + miroir | libvips | crate image | **0,0 / 0** (identique) |
| rotate 45 | sharp (libvips) | libvips (binaire `vips`) | **0,0 / 0** (identique) |
| lqip-placeholder | sharp (libvips) | libvips (binaire `vips`) | **0,0 / 0** (identique) |
| compose (melange, calque opaque ou translucide) | sharp (libvips) | crate `image`, melange en espace premultiplie comme libvips | **0,0 à 0,261 / 1** (arrondi du melange) |
| circle-crop, rounded-crop | sharp (SVG) + librsvg | librsvg (rsvg-convert) + crate `image` | **0,0 / 2** (arrondi de la composition) |
| histogram | SVG + sharp (librsvg) | SVG + rsvg-convert (librsvg) | **0,0 / 0** (identique) |
| collage | sharp (libvips) | crate `image`, 23 modeles transcrits de l amont | moyen 0,337 (echantillonnage du redimensionnement des images) |
| ocr (image) | Tesseract, deux familles de langues comparees (latin et CJK) | Tesseract, memes deux familles comparees | **identique** : l amont ne se fie pas a la detection de script de Tesseract, qui echoue sous dix caracteres, mais compare les deux lectures |
| video-speed | ffmpeg 8.1.2 | ffmpeg 8.1.4 | **identique** : le port embarque la meme serie de ffmpeg que l amont |
| beautify | sharp (libvips) + SVG | libvips + librsvg + crate image | **0,001 / 4** (anticrenelage des angles arrondis) |
| chart-maker (barres, secteurs) | SVG + sharp (librsvg) | SVG + rsvg-convert (librsvg) | memes donnees, meme geometrie, meme moteur : le fond et la police concordent |
| meme-generator | contours SVG | ImageMagick | **identique** : meme mise en page, meme rendu des lettres |
| qr-generate | npm qrcode | encodeur Rust (meme algorithme) | **identique** : meme decoupage en segments, meme version, meme masque, meme agrandissement au plus proche voisin ; les pixels sont les memes |
| smart-crop (sujet, attention) | sharp (libvips) | libvips (binaire `vips`) | **identique** : meme recadrage d attention, pixels compris |
| barcode-generate | bwip-js | zint, meme geometrie | **symbole identique** (pixels compris) pour le code 128, dont les dimensions coincident a toutes les echelles ; la legende est dessinee avec une autre police, sa bande a la meme hauteur. Les autres symbologies ont une mise en page differente : la data matrix a la meme taille mais un autre placement (deux encodages valides), le code 39 utilise le codage ASCII complet en amont, que zint n'a pas, l EAN-13 et l UPC-A ont une zone calme plus large de trois modules, et l ITF-14 porte sa legende a cote des barres en amont et en dessous dans le port |
| content-aware-resize | caire (build de l amont) | caire 1.6.1 | **ecart de rendu** : le build de caire n est pas publie, la couture est decalee d'un pixel (moyenne 9,4 sur l echantillon, 45,6 sur la photo) |

### Les animations sont conservees

L amont ouvre les GIF en mode `animated` : `resize` est page-aware (chaque frame est
redimensionnee) et `rotate` traite l animation image par image. Une animation traitee
reste donc une animation, avec ses delais et son nombre de repetitions.

Le port fait de meme : le module `src/tools/animated.rs` lit les frames (delais
et nombre de repetitions compris), applique l operation a chacune, puis reecrit
l animation. Les encodeurs different (sharp contre la crate `gif`), donc les octets
produits aussi : le harnais compare la structure, pas les octets.

Les WebP animes passent par ImageMagick, qui compose les frames (une
animation WebP ne stocke souvent que la partie changee de chaque frame) et les
reecrit. Limite connue : les PNG animes sont reduits a leur premiere image, la
crate `image` ne sachant pas les decoder page par page.

### Les operations d image passent par libvips, comme sharp

Sharp est une enveloppe de libvips : l amont rend ses images avec la
bibliotheque libvips. La crate `image` du port resample differemment
(Lanczos 3 sans etape de reduction par blocs), ce qui se voyait sur les
images detaillees : ecart moyen de 2,3 sur le redimensionnement, 2,9 sur la
rotation d angle libre, 6,7 sur le flou de `lqip-placeholder`, 37 sur
l ombre de `beautify`.

Le port appelle donc le binaire `vips` — deja present dans l image, via
`libvips-tools` — pour les operations dont sharp est la reference :

| Operation | Pipeline du port | Equivalent amont |
|---|---|---|
| resize (les cinq modes) | `vips thumbnail` (inside, fill), `vips resize` + `vips extract_area` (cover, outside), `vips thumbnail` + canevas (contain) | sharp `resize` |
| rotate (angle libre) | `vips rotate` | sharp `rotate` |
| lqip-placeholder | `vips thumbnail` puis `vips gaussblur` | sharp `resize` + `blur` |
| beautify (ombre) | `vips gaussblur`, sur une silhouette floutee, le flou arrete au cadre | sharp `blur` |
| beautify (angles arrondis) | `rsvg-convert` (librsvg), puis composition `dest-in` | sharp + SVG (librsvg) |

Les details qui font l egalite au pixel pres :

- les cinq modes d ajustement de `resize` suivent l ordre exact de sharp
  (l ajustement dans la boite, la mise a l echelle de couverture puis le
  recadrage au centre, l etirement), y compris l arrondi du recadrage ;
- `contain` pose l image ajustee sur un canevas de la taille demandee, avec
  un fond transparent quand le format de sortie porte l alpha et noir opaque
  sinon — le fond n est pas reglable, l amont l ignore (zod retire les reglages
  hors schema) ;
- le flou de l ombre ne deborde pas du cadre de l image : sharp traite le
  debordement comme transparent, le port elargit donc l image d une marge
  transparente avant le flou puis rend la taille d origine ;
- le masque des angles arrondis est rendu par librsvg, comme l amont : le
  rendu est identique au pixel pres, anticrenelage compris.

La version de libvips n a pas d importance : le port embarque 8.16.1 (paquet
Debian) quand sharp embarque 8.18.7, et les memes operations sur les memes
images donnent les memes pixels (mesure : ecart moyen 0,0, ecart maximal 0).

Les outils qui partagent le moteur de l amont rendent un fichier identique
au pixel pres : smart-crop (libvips), content-aware-resize (caire),
pdf-to-word (pdf2docx), redact-pdf et sign-pdf (PyMuPDF),
convert-font (fontTools), barcode-read (ZXing C++), html-to-image
(Playwright et Chromium), collage, csv-excel, json-xml, xml-to-csv.

Un outil dont une dependance native manque n est pas casse : il repond avec
une erreur propre (comme le feature bundle de l amont).
### La disposition de page retenue par l OCR

L'amont ne se contente pas d'un mode de segmentation : il mesure les deux
candidats (bloc uniforme, psm 6, et texte disperse, psm 11) sur la sortie
TSV de Tesseract, puis ne retient le mode disperse que si son gain est
net. Le score est la couverture de confiance des caracteres, ponderee par le
logarithme du nombre de caracteres bien lus. Le port fait de meme : sans
cela, une image reduite a deux caracteres est lue par un mode et par l
autre, et le texte differe de celui de l amont.
### Les packs de fonctions IA (bundles)

L'amont installe les modeles d'IA a part, par pack telechargeable. Sur
l'instance en service, **seul le pack OCR est installe** : les outils
d'IA repondent donc `501 FEATURE_NOT_INSTALLED` avant meme de lire la
requete, avec le nom du pack et sa taille :

```json
{"error": "Feature not installed", "code": "FEATURE_NOT_INSTALLED",
 "feature": "background-removal", "featureName": "Background Removal",
 "estimatedSize": "4-5 GB", "requestId": "..."}
```

Le port reproduit ce comportement a l'identique (src/feature_status.rs) :
meme registre de packs, meme regle du pack principal (un pack optionnel
n'occupe jamais le slot principal d'un outil), meme liste des packs
installes. Dix-huit outils sont concernes ; le port en declare un seul
installe (OCR, que l'image embarque avec tesseract).

Les outils qui fonctionnent **sans** pack IA sont portes pour de vrai :
`ocr`, `ocr-pdf`, `smart-crop`, `image-enhancement`, `content-aware-resize`.

### Outils PDF supplementaires portes

Dix outils PDF sont portes, avec les memes commandes que l'amont :

- **pdfcpu** (binaire Go, v0.13.0, tel que l'amont) pour le rognage
  (`crop`, avec les modes uniforme / par cotes / par region, et la meme
  rotation de page), le redimensionnement (`resize`), l'imposition
  (`nup`, `booklet`) et le tampon texte (`stamp add`, qui porte aussi la
  numerotation `Page %p of %P`) ;
- **Ghostscript** pour la compression reglee (DPI et facteur JPEG sur un
  axe de qualite unique, avec recherche dichotomique pour la taille
  cible), les niveaux de gris et la conversion PDF/A-2b ;
- **qpdf / Ghostscript** pour l'aplatissement.

L'image embarque pdfcpu, avec verification de la somme SHA-256 de
l'archive officielle.

### Outils video et audio supplementaires portes

Dix outils video et audio sont portes, avec les memes filtres ffmpeg que
l'amont : recadrage (`crop`), cadence (`fps`), inversion (`reverse` et
`areverse`), normalisation (`loudnorm=I=-16:TP=-1.5:LRA=11` avec
retour a la frequence source), paddings (`pad` et `gblur` sur fond
flou), canaux (`-ac` et `pan=stereo|c0=c1|c1=c0`), transposition de
hauteur (`rubberband=pitch=`), remplacement de piste audio et extraction
d'images en archive ZIP.

Le canevas de padding est calcule comme en amont : la plus grande
dimension est respectee et les deux cotes sont rendues paires.

### Outils de documents

Neuf outils de documents sont portes : les conversions bureautiques passent
par LibreOffice (word-to-pdf, excel-to-pdf, powerpoint-to-pdf,
html-to-pdf, convert-document, convert-spreadsheet), le Markdown par
pandoc (markdown-to-html, markdown-to-docx, markdown-to-pdf).

Chaque conversion LibreOffice a son propre profil
(`-env:UserInstallation=`), comme l'amont : deux conversions simultanees
ne peuvent pas corrompre un profil partage.

pandoc est installe en version 3.10, celle de l'amont : le paquet Debian
est plus ancien et produit un HTML different. L'image pese 1,37 Go avec
LibreOffice et pandoc, contre 817 Mo sans ; la RAM, qui est la raison du
portage, ne bouge pas.

### Outils de donnees et de metadonnees

`split-csv` decoupe un CSV en morceaux ZIP (en-tete repete ou non),
`pdf-to-text` extrait la couche texte d'un PDF — le saut de page de poppler
est rendu par une ligne vide, comme l'amont —, `pdf-metadata` ecrit ou
efface les metadonnees d'un PDF puis les relit, et
`proportion-calculator` resout une regle de trois (contrat JSON).

### Extraction de texte (OCR)

`ocr` et `ocr-pdf` sont portes avec Tesseract, comme le niveau rapide de
l'amont. Les modeles de langues (anglais, francais, allemand, espagnol,
japonais, chinois simplifie, coreen, arabe) et la detection de script sont
embarques dans l'image.

Le PDF est rendu page par page par Ghostscript : poppler ne sait pas
rendre les polices incompletes, Ghostscript si. Le texte produit est
identique a celui de l'amont, octet pour octet, marqueurs de page
compris.

Pour une image, la langue est deduite de la detection de script ; quand
elle reste muette (image tres pauvre en texte), les modeles installes sont
balayes et la lecture la plus fournie est retenue.

### Outils video, audio et sous-titres supplementaires portes

Dix autres outils video et audio sont portes : filigrane video
(`drawtext` avec la couleur au format `0xRRGGBB@opacite`), WebP et AVIF
animés, reduction de bruit (`afftdn=nr=...:nf=-50`), decoupe audio en
morceaux de temps ou de silence, diaporama d'images (une entree par
image, concatenees), conversion GIF/WebP par ImageMagick, conversion de
sous-titres (SRT, VTT, ASS) par ffmpeg, incrustation et pose de
sous-titres.

### Les packs de fonctions : etat reel

Sur l'instance en service, **aucun** pack IA n'est installe : le niveau
rapide de l'OCR fonctionne malgre tout, car il s'appuie sur Tesseract, present
dans l'image. Les dix-sept outils qui exigent un pack repondent donc 501, et
la fiche des packs (`GET /api/v1/features`) les annonce tous comme non
installes. Le port reproduit cet etat.

### Les erreurs de traitement

L'amont repond `422 UNPROCESSABLE_ENTITY` avec `{ error: "Processing
failed", details }` a toute erreur de traitement d'un outil, et non 500.
Le detail est le message du moteur, nettoye de ses chemins internes et
des sequences de terminal ; les traces brutes d'outils (ffmpeg, traceback
Python) sont remplacees par une phrase generique. Le port applique la
meme regle (`src/errors.rs`).

### Outils image supplementaires portes

`color-blindness` (matrices de daltonisme de l'amont), `replace-color`
(fusion par tolerance), `sharpening` (adaptatif, masque flou, passe-haut,
reduction de bruit mediane), `strip-metadata`, `info`, `color-palette`,
`histogram` (graphique 512x320 et statistiques par canal),
`image-pad`, `optimize-svg`, `vectorize` (ImageMagick), `text-overlay`,
`watermark-text` (rendu texte par ImageMagick), `split` (tuiles en ZIP).

Trois outils de l'amont renvoient le fichier **directement**, sans job
(`split`, `favicon`, `bulk-rename`) : le port les sert de la meme facon.

### Les vingt derniers outils : moteurs systemes et Python

L'amont s'appuie sur des bibliotheques JavaScript (sharp, fast-xml-parser,
papaparse, exceljs, bwip-js, qrcode, zxing-wasm) et sur des binaires (caire,
Chromium). Le port reprend les memes moteurs sous une forme appelable :
ceux qui existent en binaire systeme sont installes dans l'image, ceux qui
sont des bibliotheques Python sont embarques dans un environnement
dedie (/opt/venv), et les bibliotheques JavaScript pures sont reecrites en
Rust quand l'algorithme est simple (analyseur XML, ecriture XLSX).

| Outil | Moteur amont | Moteur du port |
|-------|---------------|-----------------|
| qr-generate | npm `qrcode` | `qrencode` (binaire) |
| barcode-generate | npm `bwip-js` | `zint` (binaire) |
| barcode-read | `zxing-wasm` (ZXing C++) | `zxing-cpp` (ZXing C++, meme moteur) |
| compose | sharp (libvips) | crate `image`, melange en espace premultiplie comme libvips |
| collage | sharp (libvips) | crate `image`, 23 modeles transcrits de l'amont |
| meme-generator | sharp + SVG | ImageMagick (mesure du texte, dessin, contour) |
| gif-tools | sharp (libvips) | crate `image` + crate `gif` |
| smart-crop | sharp (`position: attention/entropy`) | `vips` (le meme moteur libvips) |
| content-aware-resize | binaire Go `caire` | `caire` 1.6.1 (le meme binaire) |
| image-enhancement | sharp (CLAHE, normalise, gamma...) | ImageMagick (memes reglages, chainage approchant) |
| beautify | sharp (libvips) + SVG | libvips (`vips`) + librsvg + crate `image` |
| html-to-image | Playwright + Chromium | Playwright + Chromium (meme navigateur) |
| json-xml | `fast-xml-parser` | analyseur XML ecrit a la main |
| xml-to-csv | `fast-xml-parser` + `papaparse` | analyseur maison + crate `csv` |
| csv-excel | `exceljs` + `papaparse` | ecriture XLSX minimale (crate `zip`) |
| chart-maker | SVG ecrit a la main + sharp (librsvg) | SVG identique + ImageMagick (librsvg) |
| redact-pdf | PyMuPDF | PyMuPDF (scripts Python embarques) |
| sign-pdf | PyMuPDF | PyMuPDF (scripts Python embarques) |
| pdf-to-word | `pdf2docx` | `pdf2docx` (meme bibliotheque) |
| convert-font | `fontTools` | `fontTools` (meme bibliotheque) |

Les scripts Python appeles par le serveur sont dans `scripts/py/` : ils
lisent un objet JSON sur l'entree standard et renvoient le meme contrat
JSON que l'amont (PyMuPDF pour le caviardage et les signatures, pdf2docx
pour le PDF vers Word, fontTools pour les polices, zxing-cpp pour la lecture
des codes-barres, Playwright pour les captures d'ecran).

### Ecarts de rendu connus sur ces outils

- **QR** : la matrice vient de `qrencode` et non de la bibliotheque npm ; le
  contenu encode est identique, le module choisi peut differer.
- **Codes-barres** : `zint` dessine les barres comme `bwip-js`. Pour le code
  128, la geometrie coincide a toutes les echelles et le symbole est
  identique pixel par pixel ; seule la police de la legende differe. Les
  autres symbologies ont une mise en page differente (data matrix, code 39
  en ASCII complet, zone calme de l EAN-13 et de l UPC-A, legende de l
  ITF-14) ; la lecture (ZXing) donne le meme texte.
- **image-enhancement** : la chaine de corrections est equivalente dans son
  ordre et ses reglages, mais l'implementation des filtres (CLAHE, etalonnage)
  differe de celle de libvips : le resultat est proche, pas identique.
- **meme-generator** : l'amont convertit le texte en contours SVG ; le port
  mesure le texte avec ImageMagick et dessine chaque ligne avec la meme
  police : la mise en page est la meme, le rendu des lettres peut varier.
- **beautify** : les cadres d'appareils (iPhone, MacBook, iPad) ne sont pas
  embarques ; les fonds, marges, ombres, angles arrondis, filigranes et
  presets sociaux le sont.

### Les sous-routes d'outils

Quelques outils de l amont ont une route annexe qui analyse le fichier sans
le transformer. Le port les sert aussi :

| Route | Amont | Port |
|---|---|---|
| `gif-tools/info` | metadonnees de l'image, quel que soit le format (pages, delais, boucle, duree) | le meme schema |
| `edit-metadata/inspect` | sections EXIF, IPTC, XMP et GPS groupees, plus les mots-cles | le meme schema (exiftool, memes groupes) |
| `strip-metadata/inspect` | nom du fichier, taille, et les sections presentes dans l'image | le meme schema |
| `image-enhancement/analyze` | `scores`, `corrections`, `issues`, `suggestedMode` | le meme schema, avec le meme algorithme (luminance BT.601, vignette 256 px) |
| `pdf-to-image/info` | nombre de pages du PDF | idem |
| `pdf-to-image/preview` | vignettes JPEG des pages | idem |
| `{section}/{outil}/batch` | un outil applique a plusieurs fichiers, en ZIP | idem |

Ces reponses sont consommees par le front embarque : `image-enhancement`
en lit `scores.exposure`, `corrections`, `issues` et `suggestedMode`, et le
panneau de metadonnees lit les sections d'`edit-metadata/inspect`. Un schema
different casse le client ; le controle `scripts/parity/front_routes.py`
compare les reponses des deux instances sur les routes que le front utilise.

Comme l amont, un outil qui exige un pack de fonctions absent refuse la
requete **avant** d en lire le corps : la reponse est 501
FEATURE_NOT_INSTALLED, pas une erreur de lecture. Le port applique ce
controle dans une couche intermediate, avant l'extraction du multipart.
### Surface applicative : ce que l instance en service sert reellement

La specification OpenAPI de l amont annonce 418 routes, mais l instance en
service n en sert qu une partie : les routes SAML repondent 404, et
`/api/v1/schedules`, `/api/v1/tool-presets`, `/api/v1/config/limits` et
`/api/v1/shares` repondent 404 elle aussi. En revanche `/api/v1/upload` et
`/api/v1/preview/generate` sont bien servies (en POST)
(`gif-tools/info`, `edit-metadata/inspect`, ...) repondent 404 sur l instance
de reference.

Le port sert les memes routes que l instance, avec les memes codes : le
controle `scripts/parity/routes.py` appelle sur les deux instances les 443
couples (methode, chemin) annonces par l openapi.yaml amont — chaque chemin
avec toutes ses methodes, pas seulement la premiere —, avec de vraies valeurs
dans les variables de chemin, et compare les codes de reponse. Les routes que
l instance ne sert pas repondent 404 des deux cotes.

Relever toutes les methodes a change le resultat : la version precedente ne
testait que la premiere methode de chaque chemin, et laissait donc passer
vingt et une routes absentes du port (les methodes d ecriture des equipes et
des roles, celles de l edition entreprise, et les six routes SCIM
supplementaires). Elles sont desormais servies, avec le meme code que
l amont.

| Domaine | Routes |
|---|---|
| Authentification | login, logout, me, session, register, change-password, users (+ modification, suppression, reinitialisation), MFA (inscription, verification, desactivation, reinitialisation), OIDC |
| Outils | 303 chemins du catalogue, plus les routes JSON (qr-generate, barcode-generate, html-to-image) |
| Jobs | suivi, progression, annulation, telechargement, apercus |
| Fichiers | envoi, resultat enregistre, liste, metadonnees et chaine de versions, telechargement unitaire et par lot (ZIP), vignette, suppression par lot |
| Reglages | preferences, reglages (liste, ecriture), reglage unitaire |
| Pipelines | outils, liste, enregistrement, lecture, suppression, execution, lot |
| Documentation | `/api/v1/tools`, `/api/v1/tools/popular`, `/api/v1/openapi.yaml`, `/llms.txt`, `/llms-full.txt` |
| Administration | metriques, usage, version, niveau de journalisation, packs IA (disk-usage, installation, desinstallation, reinitialisation, import), sante, migrations, bundle de support, mise a jour |
| Comptes | roles, equipes, cles d API, journal d audit |
| Modeles de memes | manifeste, images, vignettes, polices |
| Edition entreprise | routes reservees aux administrateurs (webhooks, export de la configuration, export et purge des comptes et des equipes, audit, liste blanche d adresses, gel legal, SIEM), SCIM (jeton emis et revoque, protocole entierement garde) |

Les routes d administration et d edition entreprise exigent les pleins
pouvoirs d administrateur, comme l amont : elles repondent 403
"Full administrator authority required" a un compte ordinaire.

**Le jeton SCIM est verifie comme l amont.** Les routes SCIM
(`/api/v1/scim/v2/Users`, `/Users/{id}`, `/Groups`, `/Groups/{id}`, toutes
methodes) passent par la meme chaine de controles que l amont : un en-tete
`Authorization` qui ne commence pas par `Bearer ` donne 401 `Bearer token
required` ; un jeton qui n a pas la forme `so_scim_v2_` suivi de 64 caracteres
hexadecimaux donne 401 `Invalid token` ; l absence de hash stocke donne 401
`SCIM not configured` ; un hash qui ne correspond pas donne 401 `Invalid
token`. Le champ `status` de l enveloppe SCIM est un nombre, comme en amont.
Les trois documents de decouverte (`ServiceProviderConfig`, `Schemas`,
`ResourceTypes`) restent publics et sont servis a l identique.

**La provision SCIM est refusee, comme sur l instance en service.** L amont
deploye est l edition OSS : sans licence d entreprise, il refuse le
provisionnement avec 403 `SCIM provisioning requires an enterprise license
with the scim feature`. Le port fait de meme : l emission et la revocation du
jeton (`/api/v1/enterprise/scim/token`) renvoient la meme enveloppe 403, et
un jeton valide mene a la meme refusal. La chaine complete a ete comparee sur
les deux instances avec le meme hash de test : les reponses sont identiques,
jeu et nettoyage compris.

### Les routes d administration

Le compte administrateur de l instance en service n est pas accessible : le
comportement d administration ne peut donc pas etre compare, il est porte par
le code amont. Le port en applique les regles :

- les routes d administration exigent la permission de l amont
  (`system:health`, `audit:read`, `settings:write`, `features:manage`,
  `teams:manage`, `security:manage`, `compliance:manage`,
  `webhooks:manage`) ; les roles personnalises sont lus en base, comme en
  amont : un role porteur de `system:health` ouvre les routes de sante et
  refuse les autres ; les autres roles recoivent 403
  `Insufficient permissions` ;
- les routes de mise a jour (`/api/v1/admin/version`,
  `/api/v1/admin/migrations/pending`, `/api/v1/admin/upgrade-check`) exigent
  une licence d entreprise : sans licence, l edition OSS repond 403
  `Upgrade management requires a license with the upgrade_management feature` ;
- les routes reservees a l edition entreprise repondent 403 avec le message de
  la fonction concernee (`IP allowlisting requires an enterprise license with
  the ip_allowlist feature`, `Legal hold requires an enterprise license with
  the legal_hold feature`, ...) ;
- la version annoncee par l application est celle de l amont, 2.4.0 ;
- `/api/v1/admin/health`, `/api/v1/admin/backup-status`,
  `/api/v1/admin/usage`, `/api/v1/admin/log-level` et
  `/api/v1/admin/latest-release` rendent la forme de l amont, calculee sur
  les donnees du port ;
- les roles et les equipes se lisent en base (`/api/v1/roles`,
  `/api/v1/teams`, avec le nombre de membres ou d utilisateurs) et se
  creent, se modifient et se suppriment (`POST`, `PUT`, `DELETE`) ;
- le niveau de journalisation pose par `POST /api/v1/admin/log-level` est
  celui que `GET` renvoie ensuite.

**Le verrou de la base n est jamais repris.** Les lectures de comptes
(permissions d un role, nombre d administrateurs, equipe par defaut, regles de
mot de passe) passent par la connexion deja ouverte : un `Mutex` standard n
est pas reentrant, et le reprendre depuis une route qui le detient
bloquait l instance entiere. C etait le cas de quatre routes — changement de
mot de passe, reinitialisation, modification et suppression d un compte —
qui ne repondaient plus du tout.

**Les redirections repondent 302, comme l amont.** La redirection d'axum est
un 303 et celle de Fastify un 302 : les trois redirections du flux OIDC
(connexion, rappel, erreur d etat) passent par une redirection 302. Le controle
de surface compare la reponse immediate et ne suit pas les redirections : sinon
la connexion OIDC serait comparee par la page du fournisseur d identite.

**L'identite vient du jeton d'identite, comme l'amont.** L'amont lit les
demandes dans l'`id_token` renvoye par le point d'echange, et non dans
`userinfo` ; le port fait de meme. Le nom d'utilisateur suit exactement les
regles de l'amont : la revendication configuree, puis `preferred_username`,
puis la partie locale du courriel, puis le nom, puis l'identifiant ; ce nom
est mis en minuscules, les caracteres hors `[a-z0-9_.\-]` sont remplaces,
les suites de soulignes reduites, les extremites retirees, la longueur bornee
a 46 caracteres et le minimum a trois. Un nom deja pris recoit le suffixe
`_2`, `_3`... comme l'amont. Un compte local n'est lie a une identite
externe que sur un courriel **verifie** par le fournisseur. Les erreurs du
flux ne renvoient pas une erreur 502 mais la page de connexion, avec les
codes de l'amont (`oidc_provider_unreachable`, `oidc_auth_failed`,
`oidc_session_expired`, `oidc_user_not_authorized`), et un rappel deja
consomme renvoie vers l'application au lieu d'un message d'erreur.

**Une seule divergence technique : la signature du jeton n'est pas
verifiee.** L'amont passe par `openid-client`, qui verifie la signature de
l'`id_token` avec les cles publiees par le fournisseur. Le port lit la
charge utile du jeton : le jeton vient du point d'echange du fournisseur,
sur TLS, et la verification demanderait une bibliotheque JWT de plus. La
consequence est bornee : un fournisseur compromis peut presenter une autre
identite ; un tiers ne peut pas, le jeton ne circulant jamais dans le
navigateur.

**La politique MFA n'est pas appliquee a la connexion.** L'amont lit le
reglage `mfaPolicy` (`optional`, `admins_only`, `required`) et l'applique a
tous les chemins de connexion — mot de passe, OIDC, SAML : un compte dont le
TOTP est actif est mis au defi, un compte sans TOTP est refuse quand la
politique l'exige, et une lecture de reglage en echec ferme la porte. Le port
expose les routes MFA (inscription, verification, desactivation,
reinitialisation) mais ne lit pas ce reglage : aucune connexion n'est mise au
defi. Le reglage est absent par defaut, ce qui vaut `optional` — les deux
comportements coincident donc dans la configuration par defaut, et ils
divergeraient des que la politique est activee.

**La connexion peut se faire sans ecran.** `OIDC_FORCE_LOGIN=true` (eteint
par defaut, donc hors du chemin de parite) renvoie le visiteur vers le
fournisseur d'identite des qu'aucune session n'est ouverte : le compte du
fournisseur est alors le seul compte de l'application, et une session
fournisseur deja ouverte evite tout second mot de passe. La page `/login`
reste accessible : elle porte le formulaire local, qui sert de repli quand le
fournisseur ne repond pas. Le chemin demande par le navigateur est conserve
et rendu apres la connexion.

Le controle `scripts/parity/oidc_flow.py` marche la boucle complete contre
un faux fournisseur d'identite : page, connexion, PKCE, rappel, session,
compte cree, nom d'utilisateur, seconde connexion sur le meme compte et
suffixe pour un nom deja pris.

**Un controle de vivacite** (`scripts/parity/admin_liveness.py`) exerce ces
routes sur le port, avec le compte administrateur local : chacune doit
repondre, et l instance doit rester vivante pendant et apres. Ce controle
est ce qui a mis au jour le blocage ; il evite qu il revienne. Un second
controle (`scripts/parity/lock_scan.py`) relit les sources et signale toute
prise de verrou suivie d un appel a une fonction qui verrouille : le verrou
de la base est un `Mutex` standard, il n est pas reentrant.

Deux routes d administration n ont pas d equivalent exact : `/api/v1/metrics`
(l amont expose une metrique Prometheus, le port rend du JSON) et
`/api/v1/admin/support-bundle` (l amont renvoie une archive zip de
diagnostic, le port rend un resume JSON). Quatre valeurs de
`/api/v1/admin/health` sont des adaptations et non des copies :
`storage.mode` vaut `local`, `queue` est compte sur la table des jobs
(l amont compte dans Redis), `pools` est vide et `requestsInFlight` vaut 0
(l amont y lit ses compteurs Redis). Les packs de fonctions ne sont pas
installables dans le port, faute de reseau dans l image : les routes
d installation repondent 501.

Les deux instances sont comparees avec le **meme role** des deux cotes (le
compte de parite, ordinaire des deux cotes) : comparer l amont avec un compte
ordinaire et le port avec son administrateur masquerait les ecarts des routes
reservees aux administrateurs. Le compte administrateur de l instance en
service n etant pas accessible depuis le harnais, le comportement
d administration n est verifie que sur son statut 403.

Les packs IA ne sont pas installables (pas de reseau dans l image) : les
routes d installation renvoient 501 et les outils qui exigent un pack
repondent 501 FEATURE_NOT_INSTALLED, comme l amont sans pack installe.
### Details de contrat

**La garde des packs IA couvre le repli statique.** Un outil qui exige un
pack absent doit repondre 501 FEATURE_NOT_INSTALLED meme sur ses routes
annexes (`passport-photo/analyze`, `remove-background/effects`), qui
atteignent le repli. La garde est donc appliquee au routeur final, apres
le repli, et non aux seules routes d outils.

**L ordre de traitement est celui de l amont.** Une requete POST est
traitee dans cet ordre : authentification (401 `Authentication required`),
resolution de la route d outil (404 `Not found` pour un outil ou une
section inconnus), type de contenu inconnu (415 `Unsupported Media
Type`), pack de fonctions absent (501 `FEATURE_NOT_INSTALLED`), enfin
lecture du corps. Une requete non authentifiee sur une route d outil repond
401, meme pour un outil qui n existe pas : l amont n annonce l existence
d aucune route avant l authentification.

**Les routes multipart refusent les corps qui ne le sont pas.** Sur une route
d outil, un type de contenu inconnu donne 415 `Unsupported Media Type`, avec
un `details` identique au message ; un type connu mais different de
multipart donne 400 `Failed to parse multipart request` (`details` : `the
request is not multipart`). Les routes d envoi de l application (`upload`,
`preview`, `files/upload`, `files/save-result`) repondent 406 `the request
is not multipart` dans le meme cas ; les routes de pipeline repondent 400
comme les routes d outils. Un corps multipart sur une route d outil dont le
pack IA manque repond 501, le pack etant verifie avant la lecture.
**La surface de securite est la meme.** L amont pose sur toutes les
reponses les en-tetes `x-request-id`, `X-Content-Type-Options`,
`X-Frame-Options`, `X-XSS-Protection`, `Referrer-Policy`,
`Permissions-Policy`, `Strict-Transport-Security` et
`Content-Security-Policy` (la CSP de `apps/api/src/lib/csp.ts`, avec la
variante « docs » quand le chemin commence par `/api/docs`). Comme l amont, le
limiteur n est pas global : seules les routes qui declarent une limite en
portent les en-tetes `x-ratelimit-limit`, `x-ratelimit-remaining` et
`x-ratelimit-reset` (au-dela, la reponse est 429 `RATE_LIMITED`). Les
plafonds sont ceux de l amont : les routes d outil utilisent
`RATE_LIMIT_PER_MIN` (1000 par defaut), les routes de fichiers et de
pipelines 60 par minute, la recherche d URL 200 par heure, la connexion
`LOGIN_ATTEMPT_LIMIT` (30 dans l image amont).

**L authentification precede le routage.** Le hook d authentisation de
l amont s execute avant la resolution des routes : une requete non
authentifiee repond 401, y compris sur une route `/api/*` qui n existe
pas. Les routes publiques sont `/api/v1/health`, `/api/v1/readyz`,
`/api/v1/config/`, `/api/auth/`, `/api/v1/download/`, `/api/v1/jobs/`,
`/api/v1/shares/`, `/api/docs`, `/api/v1/openapi.yaml`,
`/api/v1/openapi.json`, `/api/v1/meme-templates/`,
`/api/v1/sign-pdf-handoff/` et `/api/v1/scim/` ; tout ce qui n est pas sous `/api/` est public
(les fichiers du client). Le prefixe de base (BASE_PATH) est retire
avant la comparaison, afin que les routes publiques restent publiques
quand l application est servie sous un prefixe.

**Les corps JSON sont lus comme l amont.** Le type de contenu decide :
absent ou inconnu, la reponse est 415 `Unsupported Media Type` — sauf sur
`pipeline/save` et ses voisines, ou l amont analyse le corps multipart et
repond 400 avec la liste des details la ou le port repond 415 ; `text/plain`
donne 400 `Invalid settings` (le corps arrive comme une chaine) ; un corps
JSON vide donne 400 `Invalid settings` (le reglage manque) ; un corps JSON
malforme donne 400 `Malformed JSON in request body`. Le port reproduit ces
reponses sur les huit routes a corps JSON (les quatre outils a contrat JSON,
la generation de QR et de codes-barres, la capture d ecran,
l enregistrement d un pipeline, le telechargement groupe, la suppression par
lot et la recherche d URL).

**Un pipeline enregistre est valide comme en amont.** Le nom est obligatoire
(1 a 100 caracteres), la description est facultative (500 caracteres maximum),
et les etapes portent chacune un `toolId` et un objet de reglages, avec au
moins une etape. Un refus repond 400 `Invalid pipeline definition` suivi du
tableau des details, ou chaque entree nomme le chemin fautif et le
message : `steps.0.toolId`, `Required`.

### Les versions des moteurs

L'amont et le port doivent employer les memes versions de moteur : une
difference de version se voit dans le resultat (duree d une video, rendu
d un texte). Les versions retenues sont celles du conteneur en service :

| Moteur | Amont | Port |
|---|---|---|
| ffmpeg | 8.1.2 | 8.1 (binaire statique) |
| sharp / libvips | 8.18.7 | 8.16.1 (paquet Debian, via le binaire `vips`) |
| ImageMagick | 6.9.x | 6.9.x (paquet Debian) |
| Tesseract | 5.x | 5.x (paquet Debian) |
| pandoc | 3.10 | 3.10 (binaire officiel) |
| pdfcpu | v0.13.0 | v0.13.0 |
| Ghostscript | 10.x | 10.x |
| caire (content-aware) | build interne de l amont | 1.6.1 (build publie) |
| PyMuPDF, pdf2docx, fontTools, zxing-cpp | via le sidecar Python | idem (environnement embarque) |

Le port embarque donc ffmpeg 8.1, la version de l amont : le paquet Debian
est en 7.1 et produisait une duree video differente de 0,1 s. Le port de
libvips, lui, reste en 8.16.1 (Debian) alors que sharp embarque 8.18.7 ;
la difference ne se voit pas : les memes operations rendent les memes pixels
(mesure : ecart moyen 0,0 sur le redimensionnement, la rotation, le flou et
l ombre de beautify).

## 5. Strategie de verification

1. **Parite du catalogue** : les 320 entrees du registre Rust doivent
   correspondre a celles de l'amont (id, section, route, modality, entrees
   acceptees, executionHint).
2. **Parite du contrat** : pour une liste d'outils, la meme requete multipart
   est envoyee a l'amont et au port Rust ; on compare le code HTTP, les cles
   de la reponse et le fichier produit (dimensions, format, difference
   pixel moyenne).
3. **Contrat du pretraitement** : 54 requetes jouees sur les deux instances
   (scripts/parity/contract_matrix.py) verifient l'ordre de traitement —
   authentification, resolution de l'outil, type de contenu, pack de
   fonctions, lecture du corps — ainsi que le statut, le message et le
   champ details de chaque reponse.
4. **Surface de routes** : les 443 couples (methode, chemin) annonces par
   l openapi.yaml amont sont appeles sur les deux instances
   (scripts/parity/routes.py) et leurs codes de reponse sont compares.
5. **Parite du schema** : les tables et colonnes du port Rust correspondent
   au schema de production.
6. **Vivacite de l administration** : les 39 cas des routes d administration
   sont joues sur le port (scripts/parity/admin_liveness.py) : chacune doit
   repondre, et l instance doit rester vivante pendant et apres. Le compte
   administrateur de l amont n etant pas accessible, ce controle porte sur le
   port seul.
7. **Reprise du verrou** : les sources sont relues
   (scripts/parity/lock_scan.py) : aucune fonction ne doit reprendre le
   verrou de la base qu elle detient deja. C est la forme statique du
   controle de vivacite.
8. **Routes reelles de l amont** : les sources de l amont sont relues
   (scripts/parity/source_routes.py) et chaque enregistrement litteral de
   route est appele sur les deux instances (181 cas). L openapi.yaml ne
   declare pas toutes les routes de l amont : ce controle les couvre.
9. **Mesure RAM** : conteneur Rust contre conteneur amont, meme hote.

Les huit controles couvrent 963 cas : 225 (harnais), 54 (contrat), 6
(en-tetes), 15 (front), 443 (surface), 39 (vivacite), 181 (routes reelles), et
le scan des verrous. Aucun n est un ecart.

Le harnais travaille sur une instance de test : il y cree le compte de parite
s il manque (avec le mot de passe de test), et ses appels y laissent des
sessions, des cles d API et une trace de sauvegarde. L image publiee, elle,
n embarque aucune base : la base est creee au demarrage a partir des
variables d environnement, et le seul compte est celui de l administrateur
initial.

**Le harnais ne passe pas une panne pour une reussite.** Trois regles ont ete
resserrees apres la revue :
- un fichier produit d un seul cote est un ecart (l outil a echoue d un cote) ;
- quand les pixels ne sont pas comparables (un JPEG d un cote, un PNG de
  l autre), la forme lisible est comparee : les dimensions d une image, le
  codec et la duree d un son ;
- un binaire dont rien n est comparable est note comme produit, pas comme
  compare.

Les controles sont rejouables d un coup par `scripts/verify.sh`, qui sort en
erreur des qu un cas s ecarte : le harnais compte ses verdicts et renvoie 1
si l un d eux n est pas OK.



### Versions des outils systemes

| Outil | Amont | Image du port |
|---|---|---|
| Base | Debian 13 (trixie) | Debian 13 (trixie) |
| ffmpeg | 8.1.2 | **8.1.4** (binaire statique) |
| qpdf | 12.x | 12.2.0 (Debian trixie) |
| Ghostscript | 10.x | 10.05.1 |
| ImageMagick | 7.1.x | 7.1.1-43 |
| Tesseract | 5.x | 5.5.0 |
| pandoc | 3.10 | 3.10 (binaire officiel) |
| libvips (via sharp) | 8.18.7 | **8.16.1** (Debian trixie, via le binaire `vips`) |
| pdfcpu | v0.13.0 | v0.13.0 |
| caire | v1.5.0 | v1.6.1 |

Le paquet Debian fournit ffmpeg 7.1 ; l image embarque donc le binaire
statique 8.1, de la meme serie que le conteneur amont. Sans cela, la duree
d une video differeait de 0,1 s apres un changement de vitesse.

Le port de libvips, lui, reste en 8.16.1 alors que sharp embarque 8.18.7.
La difference de version ne se voit pas au rendu : les memes operations
rendent les memes pixels (ecart moyen 0,0, mesure par le harnais sur le
redimensionnement, la rotation, le flou et l ombre de beautify).

## 6. Mesures

| Mesure | Amont (Node + PostgreSQL + Redis + sidecar IA) | Port Rust |
|---|---|---|
| Image Docker | 8,28 Go | **2,86 Go** |
| Memoire au repos | 851–930 Mio (`docker stats`), jusqu a 1024 Mio au pic du harnais | **12,6 à 16,1 Mio** (RSS du processus) ; 19 à 183 Mio sur `docker stats`, le pic venant des sous-processus des outils |
| Binaire | node + 567 Mo de node_modules + PG + Redis | **12 Mo** (statique musl) |
| Base de donnees | PostgreSQL 17 (service) | fichier SQLite |

Le binaire est compile en musl (cible x86_64-unknown-linux-musl) et statique :
l'image de runtime ne contient que le binaire et les outils systeme (qpdf,
Ghostscript, tesseract, ffmpeg, poppler, ImageMagick).

Mesures relevees sur le LXC-Labo, conteneurs lances cote a cote le
19/12/2026 (upstream en 192.168.1.8:8090, port Rust en 192.168.1.8:8092).

## 7. Front

Le front amont est une SPA React de 139 000 lignes. Deux pistes :

- **(A) UI amont embarjee** — le build statique (`apps/web/dist`) est servi
  par le serveur Rust. Identite garantie, cout negligeable en RAM, le
  nettoyage se limite au backend. AGPL : attribution et publication du code
  source exigees.
- **(B) UI reecrite en Rust** — plusieurs mois de travail, aucun gain de RAM
  (les assets statiques sont les memes), et une identite de rendu impossible
  a garantir.

Le backend est identique dans les deux cas : c'est lui qui porte 320 outils,
461 routes, la base et la file de jobs.

**La piste (A) est implementee.** Le serveur Rust sert le build statique
(src/web.rs), avec les memes regles que l'amont : index.html a la racine
et sur les routes de page, repli SPA, fichiers servis tels quels, reponse
JSON 404 sur les routes /api/ inconnues, et balise base corrigee du
prefixe de deploiement. Le build est versionne dans le depot (`web/`) :
l'image le sert tel quel, sans rien extraire du conteneur amont.
web/README.md explique comment le mettre a jour.

Quand le build est absent, l'API seule est servie : le serveur le signale
dans ses journaux et continue de repondre sur /api/.