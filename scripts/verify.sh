#!/usr/bin/env bash
# Verification complete du portage contre l instance en service.
#
# Neuf controles : six joues sur les deux instances, deux sur le port seul, un
# statique sur les sources.
#   - le harnais de parite (225 cas : code HTTP, cles de reponse, fichier
#     produit) ;
#   - le contrat HTTP (54 cas : ordre 401 / 404 / 415 / 501 / 400-406) ;
#   - les en-tetes (6 cas : securite, debit) ;
#   - les schemas des routes que consomme le front embarque (15 cas) ;
#   - la surface de routes (443 couples methode-chemin annonces par
#     l openapi.yaml amont) ;
#   - les routes reelles de l amont (181 cas, ses sources sont relues).
#
# Un controle est joue sur le port seul : la vivacite des routes
# d administration. Le compte administrateur de l amont n est pas accessible,
# ces routes ne peuvent donc pas etre comparees ; elles sont exercees, et
# l instance doit rester vivante.
#
# Un autre controle joue sur le port seul : la boucle OIDC complete, contre
# un faux fournisseur d identite (page, connexion, PKCE, rappel, session,
# compte cree).
#
# Les variables attendues sont celles des scripts de scripts/parity :
#   SNAP_UPSTREAM_URL, SNAP_RUST_URL, SNAP_UPSTREAM_USERNAME,
#   SNAP_UPSTREAM_PASSWORD, SNAP_RUST_USERNAME, SNAP_RUST_PASSWORD,
#   SNAP_UPSTREAM_CHECKOUT.
set -uo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO"

etat=0

echo "=== harnais de parite ==="
python3 scripts/parity/compare.py || etat=1

echo
echo "=== contrat HTTP ==="
python3 scripts/parity/contract_matrix.py || etat=1

echo
echo "=== en-tetes HTTP ==="
python3 scripts/parity/headers.py || etat=1

echo
echo "=== schemas des routes du front ==="
python3 scripts/parity/front_routes.py || etat=1

echo
echo "=== surface de routes ==="
python3 scripts/parity/routes.py || etat=1

echo
echo "=== vivacite des routes d administration (port seul) ==="
python3 scripts/parity/admin_liveness.py || etat=1

echo
echo "=== reprise du verrou de la base (sources) ==="
python3 scripts/parity/lock_scan.py || etat=1

echo
echo "=== routes reelles de l amont (sources) ==="
python3 scripts/parity/source_routes.py || etat=1

echo
echo "=== boucle OIDC complete (faux fournisseur d identite) ==="
if [ -x target/debug/snapotter-rs ] || [ -x target/release/snapotter-rs ]; then
    python3 scripts/parity/oidc_flow.py || etat=1
else
    echo "binaire absent : compilez d abord (cargo build) pour jouer ce controle"
fi

echo
if [ "$etat" -eq 0 ]; then
    echo "tous les controles sont sans ecart"
else
    echo "au moins un controle a signale un ecart"
fi
exit "$etat"
