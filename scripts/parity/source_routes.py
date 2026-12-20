#!/usr/bin/env python3
"""Compare les routes que l'amont enregistre reellement, source lue.

L'openapi.yaml ne declare pas toutes les routes enregistrees par l'amont :
ce controle relit ses sources (Fastify), en extrait les enregistrements
litteraux, puis appelle chaque couple (methode, chemin) sur les deux
instances, avec le meme compte des deux cotes. Une route que l'amont sert et
que le port ne sert pas apparait alors ici.

Variables d'environnement :
- SNAP_UPSTREAM_URL, SNAP_RUST_URL, SNAP_UPSTREAM_USERNAME,
  SNAP_UPSTREAM_PASSWORD, SNAP_UPSTREAM_CHECKOUT (racine de l'amont).
"""

import json
import os
import re
import sys
import urllib.error
import urllib.request

UP = os.environ.get("SNAP_UPSTREAM_URL", "http://192.168.1.8:8090").rstrip("/")
RS = os.environ.get("SNAP_RUST_URL", "http://192.168.1.8:8092").rstrip("/")
USER = os.environ.get("SNAP_UPSTREAM_USERNAME", "ia_parity")
PASSWORD = os.environ.get("SNAP_UPSTREAM_PASSWORD", "")
CHECKOUT = os.environ.get("SNAP_UPSTREAM_CHECKOUT", "/tmp/snapotter-deployed")

# Les valeurs concretes des variables de chemin.
VALEURS = {
    ":id": "00000000-0000-0000-0000-000000000000",
    ":jobId": "00000000-0000-0000-0000-000000000000",
    ":index": "0",
    ":key": "cle",
    ":filename": "exemple.png",
    ":bundleId": "ocr",
    ":toolId": "resize",
    ":code": "code",
    ":provider": "oidc",
    ":userId": "00000000-0000-0000-0000-000000000000",
    ":groupId": "00000000-0000-0000-0000-000000000000",
    ":shareId": "00000000-0000-0000-0000-000000000000",
    ":sessionId": "00000000-0000-0000-0000-000000000000",
    ":name": "nom",
    ":token": "jeton",
    ":format": "png",
    ":section": "image",
    ":batchId": "00000000-0000-0000-0000-000000000000",
}


def login(base):
    """Le jeton du compte de parite, ou None si l instance est injoignable."""
    data = json.dumps({"username": USER, "password": PASSWORD}).encode()
    request = urllib.request.Request(
        base + "/api/auth/login", data=data,
        headers={"Content-Type": "application/json"}, method="POST")
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return json.loads(response.read()).get("token", "")
    except Exception as error:
        print("[ECART] %s est injoignable : %s" % (base, error))
        return None


def statut(base, token, methode, chemin):
    request = urllib.request.Request(
        base + chemin, method=methode,
        headers={"Authorization": "Bearer " + token} if token else {})
    try:
        # L opener sans redirection compare la reponse immediate.
        with C.OPENER.open(request, timeout=30) as response:
            return response.status
    except urllib.error.HTTPError as error:
        return error.code
    except Exception as error:  # pragma: no cover - reseau indisponible
        return "ERR:" + str(error)[:30]


def routes_amont():
    """Les enregistrements litteraux de routes de l'amont."""
    trouves = set()
    racine = os.path.join(CHECKOUT, "apps", "api", "src")
    for dossier, _, fichiers in os.walk(racine):
        for nom in fichiers:
            if not nom.endswith(".ts"):
                continue
            texte = open(os.path.join(dossier, nom), encoding="utf-8", errors="replace").read()
            for trouve in re.finditer(
                    r'app\.(get|post|put|patch|delete)\s*\(\s*"([^"]+)"', texte):
                trouves.add((trouve.group(1).upper(), trouve.group(2)))
            for trouve in re.finditer(
                    r'method:\s*"(GET|POST|PUT|PATCH|DELETE)"[^}]*?url:\s*"([^"]+)"', texte, re.S):
                trouves.add((trouve.group(1).upper(), trouve.group(2)))
    return trouves


def main():
    up_token = login(UP)
    rs_token = login(RS)
    if not up_token or not rs_token:
        print()
        print("routes de l amont (source) : 0 cas, 1 ecart(s)")
        return 1
    paires = sorted(routes_amont())
    ecarts = 0
    for methode, chemin in paires:
        reel = chemin
        for clef, valeur in VALEURS.items():
            reel = reel.replace(clef, valeur)
        amont = statut(UP, up_token, methode, reel)
        port = statut(RS, rs_token, methode, reel)
        if amont == port:
            print("[OK]    %-6s %-52s %s" % (methode, reel, amont))
        else:
            ecarts += 1
            print("[ECART] %-6s %-52s amont=%s port=%s" % (methode, reel, amont, port))
    print()
    print("routes de l amont (source) : %d cas, %d ecart(s)" % (len(paires), ecarts))
    return 1 if ecarts else 0


if __name__ == "__main__":
    sys.exit(main())
