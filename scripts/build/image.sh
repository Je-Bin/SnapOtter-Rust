#!/usr/bin/env bash
# Construction de l'image snapotter-rs, de maniere reproductible.
#
# Tout ce dont l'image a besoin est dans le depot : le code Rust, les
# polices et modeles de memes amont, les scripts Python et le build
# statique du front (web/). Aucune extraction depuis le conteneur amont
# n'est necessaire.
#
# Usage :
#   scripts/build/image.sh                 # construction complete (Dockerfile)
#   scripts/build/image.sh --prebuilt      # binaire deja compile hors conteneur
#   DOCKER_HOST=ssh://machine scripts/build/image.sh
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
IMAGE="${IMAGE:-snapotter-rs:1.0.0}"
MODE="${1:-full}"

cd "$REPO"

echo "--- compilation statique (musl) ---"
export PATH="$HOME/.cargo/bin:$PATH"
if [ "$MODE" = "--prebuilt" ]; then
    if [ ! -f target/x86_64-unknown-linux-musl/release/snapotter-rs ]; then
        echo "binaire absent : cargo zigbuild --release --target x86_64-unknown-linux-musl" >&2
        exit 1
    fi
else
    # Le cache incremental de la cible musl peut perimer : on force la
    # recompilation du crate.
    touch src/main.rs
    cargo zigbuild --release --target x86_64-unknown-linux-musl
fi

echo "--- construction de l'image ---"
if [ "$MODE" = "--prebuilt" ]; then
    docker build -f Dockerfile.prebuilt -t "$IMAGE" .
else
    docker build -f Dockerfile -t "$IMAGE" .
fi

echo "--- taille de l'image ---"
docker images "$IMAGE" --format '{{.Repository}}:{{.Tag}} {{.Size}}'
