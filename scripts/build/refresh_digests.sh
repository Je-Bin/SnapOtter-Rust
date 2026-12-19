#!/usr/bin/env bash
# Met a jour les empreintes des artefacts telecharges par l image.
#
# L artefact ffmpeg est republie quand la branche 8.1 est reconstruite :
# son empreinte change, et la construction echoue alors sur la verification.
# Ce script telecharge l artefact, calcule son empreinte, et met a jour les
# deux Dockerfile.
#
# Usage : scripts/build/refresh_digests.sh
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
VERSION=8.1
ASSET="ffmpeg-n${VERSION}-latest-linux64-gpl-${VERSION}.tar.xz"
URL="https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/${ASSET}"

TMP="$(mktemp -d)"
trap 'rm -rf "${TMP}"' EXIT

echo "--- telechargement de ${ASSET} ---"
curl -fsSL -o "${TMP}/ffmpeg.tar.xz" "${URL}"
DIGEST="$(shasum -a 256 "${TMP}/ffmpeg.tar.xz" | cut -d' ' -f1)"
echo "--- empreinte : ${DIGEST} ---"

for file in "${REPO}/Dockerfile" "${REPO}/Dockerfile.prebuilt"; do
    python3 - "${file}" "${DIGEST}" <<'PY'
import re
import sys

path, digest = sys.argv[1], sys.argv[2]
with open(path, encoding='utf-8') as handle:
    text = handle.read()
updated = re.sub(r'ARG FFMPEG_SHA256=[0-9a-f]+', 'ARG FFMPEG_SHA256=' + digest, text)
with open(path, 'w', encoding='utf-8') as handle:
    handle.write(updated)
print(path + ' : empreinte a jour')
PY
done
