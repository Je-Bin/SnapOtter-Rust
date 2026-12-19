#!/usr/bin/env python3
"""Compare la surface de routes des deux instances.

Chaque chemin annonce par l openapi.yaml de l amont est appele sur les deux
instances, avec de vraies valeurs dans les variables de chemin : le code de
reponse doit etre le meme.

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


def routes_of(base, token):
    """Les chemins et les methodes annonces par l openapi.yaml."""
    status, body, _ = C.call(base, "GET", "/api/v1/openapi.yaml", token=token, raw=True)
    if status != 200:
        return []
    lines = body.decode("utf-8", "replace").split("\n")
    found = []
    for index, line in enumerate(lines):
        stripped = line.strip()
        if not (stripped.startswith("/") and stripped.endswith(":")):
            continue
        for follow in lines[index + 1:index + 6]:
            method = re.match(r"^\s{2,4}(get|post|put|patch|delete):", follow)
            if method:
                found.append((method.group(1).upper(), stripped[:-1]))
                break
    return found


def status_of(base, token, method, path):
    """Le code de reponse de la requete."""
    try:
        request = urllib.request.Request(
            base + path,
            method=method,
            headers={"Authorization": "Bearer " + token} if token else {},
        )
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status
    except urllib.error.HTTPError as error:
        return error.code
    except Exception as error:  # pragma: no cover - reseau indisponible
        return "ERR:" + str(error)[:40]


def main():
    up_token = C.login(UPSTREAM, os.environ.get("SNAP_UPSTREAM_PASSWORD", ""),
                       os.environ.get("SNAP_UPSTREAM_USERNAME", "admin"))
    rust_token = C.login(RUST, os.environ.get("SNAP_RUST_PASSWORD", ""),
                         os.environ.get("SNAP_RUST_USERNAME", "admin"))
    routes = routes_of(UPSTREAM, up_token)
    print("routes annonces : %d" % len(routes))
    ecarts = 0
    for method, path in routes:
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
