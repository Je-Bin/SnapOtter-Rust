#!/usr/bin/env python3
"""Compare la surface de routes des deux instances.

Chaque chemin annonce par l openapi.yaml de l amont est appele sur les deux
instances, avec de vraies valeurs dans les variables de chemin : le code de
reponse doit etre le meme.

La comparaison se fait avec le meme role des deux cotes (le compte de
parite) : sinon les routes reservees aux administrateurs repondraient 403
chez l amont et 200 dans le port, et la difference passerait inapercue.

La route qui revoque la session (logout) est laissee de cote : elle
invaliderait le jeton employe pour la suite du balayage, et toutes les
routes suivantes repondraient 401 des deux cotes.

Variables d'environnement :
- SNAP_UPSTREAM_URL (defaut http://192.168.1.8:8090), SNAP_RUST_URL (defaut
  http://127.0.0.1:1399), SNAP_UPSTREAM_PASSWORD / SNAP_RUST_PASSWORD,
- SNAP_UPSTREAM_USERNAME / SNAP_RUST_USERNAME (defaut admin).
"""

import os
import re
import sys
import urllib.error
import urllib.request

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, os.path.join(REPO, "scripts", "parity"))
import compare as C

UPSTREAM = os.environ.get("SNAP_UPSTREAM_URL", "http://192.168.1.8:8090").rstrip("/")
RUST = os.environ.get("SNAP_RUST_URL", "http://127.0.0.1:1399").rstrip("/")

# Valeurs concretees pour les variables de chemin.
VALEURS = {
    "{filename}": "absolute-cinema.jpg",
    "{id}": "00000000-0000-0000-0000-000000000000",
    "{jobId}": "00000000-0000-0000-0000-000000000000",
    "{toolId}": "resize",
    "{section}": "image",
    "{batchId}": "00000000-0000-0000-0000-000000000000",
    "{key}": "cle",
    "{name}": "nom",
    "{shareId}": "00000000-0000-0000-0000-000000000000",
    "{token}": "jeton",
    "{format}": "png",
    "{sessionId}": "00000000-0000-0000-0000-000000000000",
    "{code}": "code",
    "{provider}": "oidc",
    "{teamId}": "00000000-0000-0000-0000-000000000000",
    "{userId}": "00000000-0000-0000-0000-000000000000",
    "{groupId}": "00000000-0000-0000-0000-000000000000",
}

# Routes qui revoquent la session : le balayage les perdrait.
IGNORE = {("POST", "/api/auth/logout")}


def routes_of(base, token):
    """Les chemins et les methodes annonces par l openapi.yaml.

    Un chemin porte souvent plusieurs methodes : elles sont toutes relevees.
    Ne retenir que la premiere methode laisserait passer des routes absentes
    du port - les methodes d ecriture des equipes, des roles et de SCIM, par
    exemple.
    """
    status, body, _ = C.call(base, "GET", "/api/v1/openapi.yaml", token=token, raw=True)
    if status != 200:
        return []
    lines = body.decode("utf-8", "replace").split("\n")
    found = []
    current = None
    for line in lines:
        # Un chemin est une cle a deux espaces qui commence par une barre.
        chemin = re.match(r'^  "?(/[^"\s]+)"?:\s*$', line)
        if chemin:
            current = chemin.group(1)
            continue
        # Une methode est une cle a quatre espaces.
        methode = re.match(r"^    (get|post|put|patch|delete):\s*$", line)
        if methode and current:
            found.append((methode.group(1).upper(), current))
            continue
        # Une section de premier niveau ferme le chemin courant.
        if line and not line[0].isspace():
            current = None
    return found


def status_of(base, token, method, path):
    """Le code de reponse de la requete."""
    try:
        request = urllib.request.Request(
            base + path,
            method=method,
            headers={"Authorization": "Bearer " + token} if token else {},
        )
        # L opener sans redirection compare la reponse immediate.
        with C.OPENER.open(request, timeout=30) as response:
            return response.status
    except urllib.error.HTTPError as error:
        return error.code
    except Exception as error:  # pragma: no cover - reseau indisponible
        return "ERR:" + str(error)[:40]


def parity_token(base, token, username, password):
    """Le jeton du compte de parite, cree dans le port s il n existe pas."""
    if base != RUST or not username:
        return token
    # Le compte de parite est cree avec le compte administrateur.
    admin = C.login(base, password, "admin") or token
    status, _ = C.ensure_user(base, admin, username, password)
    if status in (200, 201, 409):
        return C.login(base, password, username) or token
    return token


def main():
    username = os.environ.get("SNAP_UPSTREAM_USERNAME", "admin")
    password = os.environ.get("SNAP_UPSTREAM_PASSWORD", "")
    up_token = C.login(UPSTREAM, password, username)
    rust_token = C.login(RUST, password, username)
    # Le meme role des deux cotes : le compte de parite est cree dans le port.
    rust_token = parity_token(RUST, rust_token, username, password)
    routes = routes_of(UPSTREAM, up_token)
    print("routes annonces : %d" % len(routes))
    ecarts = 0
    for method, path in routes:
        if (method, path) in IGNORE:
            print("[OK]    %-6s %-56s ignore (revoque la session)" % (method, path))
            continue
        real = path
        for key, value in VALEURS.items():
            real = real.replace(key, value)
        up = status_of(UPSTREAM, up_token, method, real)
        rust = status_of(RUST, rust_token, method, real)
        if up == rust:
            print("[OK]    %-6s %-56s %s" % (method, real, up))
        else:
            ecarts += 1
            print("[ECART] %-6s %-56s amont=%s port=%s" % (method, real, up, rust))
    print()
    print("routes : %d cas, %d ecart(s)" % (len(routes), ecarts))
    return 1 if ecarts else 0


if __name__ == "__main__":
    sys.exit(main())
