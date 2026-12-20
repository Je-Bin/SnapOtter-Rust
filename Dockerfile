# syntax=docker/dockerfile:1

# Port Rust de SnapOtter.
#
# Etape 1 : compilation statique (musl) pour x86_64, comme l'amont.
# Etape 2 : runtime Debian slim avec les memes outils systeme que l'amont
#           appelle (qpdf, Ghostscript, tesseract, ffmpeg, poppler,
#           ImageMagick). LibreOffice et pandoc sont dans une etape a part,
#           trop lourds pour l'image de base.

FROM rust:1.99-bookworm AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends musl-tools pkg-config \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src

# Les dependances sont compilees une par une pour que le cache Docker ne
# soit invalide a chaque changement de code.
RUN cargo build --release --target x86_64-unknown-linux-musl \
    && cp target/x86_64-unknown-linux-musl/release/snapotter-rs /out/snapotter-rs


FROM debian:bookworm-slim AS runtime

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        chromium \
        curl \
        fonts-dejavu-core \
        fonts-liberation \
        ghostscript \
        imagemagick \
        libegl1 \
        libvips-tools \
        librsvg2-bin \
        libreoffice-writer \
        libreoffice-calc \
        libreoffice-impress \
        libimage-exiftool-perl \
        libxkbcommon-x11-0 \
        poppler-utils \
        python3 \
        python3-venv \
        qpdf \
        qrencode \
        zbar-tools \
        zint \
        tesseract-ocr \
        tesseract-ocr-fra \
        tesseract-ocr-deu \
        tesseract-ocr-spa \
        tesseract-ocr-osd \
        tesseract-ocr-jpn \
        tesseract-ocr-chi-sim \
        tesseract-ocr-kor \
        tesseract-ocr-ara \
        xz-utils \
    && rm -rf /var/lib/apt/lists/* \
    && fc-cache -f 2>/dev/null || true

# pdfcpu : moteur d'imposition et de rognage des PDF, comme l'amont.
ARG PDFCPU_VERSION=0.13.0
ARG PDFCPU_SHA256=0f03f691c6275fa826e5d99e7aefbc8050180e4bc4a3b919b582137cd7da9bd7
RUN curl -fsSL -o /tmp/pdfcpu.tar.xz \
      "https://github.com/pdfcpu/pdfcpu/releases/download/v${PDFCPU_VERSION}/pdfcpu_${PDFCPU_VERSION}_Linux_x86_64.tar.xz" \
    && echo "${PDFCPU_SHA256}  /tmp/pdfcpu.tar.xz" | sha256sum -c - \
    && tar -xJf /tmp/pdfcpu.tar.xz -C /tmp \
    && install -m 0755 /tmp/pdfcpu_*/pdfcpu /usr/local/bin/pdfcpu \
    && rm -rf /tmp/pdfcpu_* /tmp/pdfcpu.tar.xz

# Moteur Python : les memes bibliotheques que l'amont (PyMuPDF pour le
# caviardage et les signatures, pdf2docx pour le PDF vers Word, fontTools
# pour les polices, zxing-cpp pour la lecture des codes-barres, Playwright
# pour les captures d'ecran).
RUN python3 -m venv /opt/venv \
    && /opt/venv/bin/pip install --no-cache-dir --upgrade pip \
    && /opt/venv/bin/pip install --no-cache-dir \
        pymupdf \
        fonttools \
        brotli \
        pdf2docx \
        zxing-cpp \
        pillow \
        numpy \
        playwright

# Les polices de l'amont (memes) et les modeles de memes.
COPY assets/fonts /usr/share/fonts/truetype/snapotter
COPY assets/meme-templates /usr/local/share/snapotter/meme-templates

# Les scripts Python appeles par le serveur Rust.
COPY scripts/py /usr/local/share/snapotter/py

COPY --from=builder /out/snapotter-rs /usr/local/bin/snapotter-rs


# caire : moteur de redimensionnement "content-aware" (seam carving), celui de
# l'amont.
ARG CAIRE_VERSION=1.6.1
ARG CAIRE_SHA256=bcbede7861c54c100e7af0b107b9b047f6b9d0af4bb130ea6e3668a653e32ff9
RUN curl -fsSL -o /tmp/caire.tar.gz \
      "https://github.com/esimov/caire/releases/download/v${CAIRE_VERSION}/caire-${CAIRE_VERSION}-linux-amd64.tar.gz" \
    && echo "${CAIRE_SHA256}  /tmp/caire.tar.gz" | sha256sum -c - \
    && tar -xzf /tmp/caire.tar.gz -C /tmp \
    && install -m 0755 /tmp/caire-*/caire /usr/local/bin/caire \
    && rm -rf /tmp/caire-* /tmp/caire.tar.gz


# ffmpeg 8.1 : la version du conteneur amont (le paquet Debian est en 7.1 et
# produit une duree video legerement differente).
#
# L artefact vient de la branche 8.1 des builds communautaires : il est
# republie quand cette branche est reconstruite, son empreinte change donc.
# Celle-ci est celle de l artefact courant ; quand la construction echoue
# sur l empreinte, scripts/build/refresh_digests.sh la met a jour.
ARG FFMPEG_VERSION=8.1
ARG FFMPEG_SHA256=4dd231f398ca358149217c64b8e3a0c8c488415f2b8a0dabd53e6e8d3a2f79e8
RUN curl -fsSL -o /tmp/ffmpeg.tar.xz \
      "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/ffmpeg-n${FFMPEG_VERSION}-latest-linux64-gpl-${FFMPEG_VERSION}.tar.xz" \
    && echo "${FFMPEG_SHA256}  /tmp/ffmpeg.tar.xz" | sha256sum -c - \
    && tar -xJf /tmp/ffmpeg.tar.xz -C /tmp \
    && install -m 0755 /tmp/ffmpeg-n*-linux64-gpl-${FFMPEG_VERSION}/bin/ffmpeg /usr/local/bin/ffmpeg \
    && install -m 0755 /tmp/ffmpeg-n*-linux64-gpl-${FFMPEG_VERSION}/bin/ffprobe /usr/local/bin/ffprobe \
    && rm -rf /tmp/ffmpeg-n* /tmp/ffmpeg.tar.xz

# pandoc 3.10, la version de l'amont : le paquet Debian est plus ancien et
# produit un HTML different.
ARG PANDOC_VERSION=3.10
ARG PANDOC_SHA256=e0f8af62d0f267d22baa5bcefe6d5dda3a097ccc60de794b759fe03159923244
RUN curl -fsSL -o /tmp/pandoc.tar.gz \
      "https://github.com/jgm/pandoc/releases/download/${PANDOC_VERSION}/pandoc-${PANDOC_VERSION}-linux-amd64.tar.gz" \
    && echo "${PANDOC_SHA256}  /tmp/pandoc.tar.gz" | sha256sum -c - \
    && tar -xzf /tmp/pandoc.tar.gz -C /tmp \
    && install -m 0755 /tmp/pandoc-${PANDOC_VERSION}/bin/pandoc /usr/local/bin/pandoc \
    && rm -rf /tmp/pandoc-${PANDOC_VERSION} /tmp/pandoc.tar.gz


# Le front statique amont (AGPL, voir NOTICE).
COPY web /usr/local/share/snapotter-web

# L'utilisateur n'est pas root : le conteneur ne fait que lire ses donnees
# et ecrire dans /data.
RUN useradd --system --uid 10001 --home /data --shell /usr/sbin/nologin snapotter \
    && mkdir -p /data /tmp/workspace \
    && chown -R snapotter:snapotter /data /tmp/workspace

USER snapotter
WORKDIR /data

ENV HOST=0.0.0.0 \
    PORT=1349 \
    DATA_DIR=/data \
    AUTH_ENABLED=true \
    DEFAULT_LOCALE=fr \
    DEFAULT_THEME=system \
    LOG_LEVEL=info

EXPOSE 1349

# La sonde reprend celle de l'amont : la racine renvoie 302 vers /login.
HEALTHCHECK --interval=60s --timeout=10s --start-period=20s --retries=5 \
    CMD code=$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:1349/api/v1/health) || code=000; [ "$code" = "200" ] || [ "$code" = "302" ]

ENTRYPOINT ["/usr/local/bin/snapotter-rs"]