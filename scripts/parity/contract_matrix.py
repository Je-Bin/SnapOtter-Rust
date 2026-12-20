#!/usr/bin/env python3
"""Controle de contrat HTTP entre l'amont en service et le port Rust.

Chaque cas est joue sur les deux instances et compare le statut, le message
`error` et le champ `details` de la reponse. Les regles verifiees :

- une requete POST non authentifiee repond 401, meme sur une route d'outil
  qui n'existe pas (l'amont n'annonce l'existence d'aucune route avant
  l'authentification) ;
- un outil ou une section inconnus repondent 404 ;
- un type de contenu inconnu repond 415, avec un `details` identique au
  message ;
- un pack IA absent repond 501, avant la lecture du corps ;
- un corps qui n'est pas un envoi multipart repond 400 sur les routes
  d'outils et de pipeline, 406 sur les routes d'envoi de l'application.

Usage :
    SNAP_UPSTREAM_URL=... SNAP_RUST_URL=... \
    SNAP_UPSTREAM_USERNAME=... SNAP_UPSTREAM_PASSWORD=... \
    SNAP_RUST_USERNAME=... SNAP_RUST_PASSWORD=... \
    python3 scripts/parity/contract_matrix.py
"""

import json
import os
import sys
import urllib.error
import urllib.request

import compare as C

UP = os.environ.get("SNAP_UPSTREAM_URL", "http://192.168.1.8:8090").rstrip("/")
RS = os.environ.get("SNAP_RUST_URL", "http://192.168.1.8:8092").rstrip("/")
UP_USER = os.environ.get("SNAP_UPSTREAM_USERNAME", "ia_parity")
UP_PASSWORD = os.environ.get("SNAP_UPSTREAM_PASSWORD", "")
RS_USER = os.environ.get("SNAP_RUST_USERNAME", "admin")
RS_PASSWORD = os.environ.get("SNAP_RUST_PASSWORD", UP_PASSWORD)

MULTIPART = "multipart/form-data; boundary=b"
SETTINGS = (
    b'--b\r\nContent-Disposition: form-data; name="settings"\r\n\r\n{}\r\n--b--\r\n'
)

CASES = [
    ("outil connu, json", "POST", "/api/v1/tools/image/adjust-colors", b"{}", "application/json", True),
    ("outil JSON, json", "POST", "/api/v1/tools/image/qr-generate", b"{}", "application/json", True),
    ("outil JSON, texte", "POST", "/api/v1/tools/image/qr-generate", b"x", "text/plain", True),
    ("outil connu, sans corps", "POST", "/api/v1/tools/image/adjust-colors", None, None, True),
    ("outil connu, type inconnu", "POST", "/api/v1/tools/image/adjust-colors", b"{}", "application/x-www-form-urlencoded", True),
    ("outil inconnu, json", "POST", "/api/v1/tools/image/outil-inexistant", b"{}", "application/json", True),
    ("section inconnue, json", "POST", "/api/v1/tools/inconnu/adjust-colors", b"{}", "application/json", True),
    ("chemin court, json", "POST", "/api/v1/tools/qr-generate", b"{}", "application/json", True),
    ("outil inconnu, sans jeton", "POST", "/api/v1/tools/image/outil-inexistant", b"{}", "application/json", False),
    ("outil connu, sans jeton", "POST", "/api/v1/tools/image/adjust-colors", b"{}", "application/json", False),
    ("outil connu, sans jeton 2", "POST", "/api/v1/tools/image/adjust-colors", b"{}", "application/x-www-form-urlencoded", False),
    ("pack IA absent, json", "POST", "/api/v1/tools/image/remove-background", b"{}", "application/json", True),
    ("pack IA absent, type connu", "POST", "/api/v1/tools/image/remove-background", b"{}", "application/x-www-form-urlencoded", True),
    ("pack IA absent, multipart", "POST", "/api/v1/tools/image/remove-background", SETTINGS, MULTIPART, True),
    ("pack IA absent, sans jeton", "POST", "/api/v1/tools/image/remove-background", b"{}", "application/json", False),
    ("pack IA absent, GET", "GET", "/api/v1/tools/image/remove-background", None, None, True),
    ("lot outil inconnu, json", "POST", "/api/v1/tools/image/outil-inexistant/batch", b"{}", "application/json", True),
    ("lot connu, json", "POST", "/api/v1/tools/image/adjust-colors/batch", b"{}", "application/json", True),
    ("lot connu, multipart vide", "POST", "/api/v1/tools/image/adjust-colors/batch", SETTINGS, MULTIPART, True),
    ("envoi /upload, json", "POST", "/api/v1/upload", b"{}", "application/json", True),
    ("envoi /upload, texte", "POST", "/api/v1/upload", b"x", "text/plain", True),
    ("envoi /upload, type inconnu", "POST", "/api/v1/upload", b"{}", "application/x-www-form-urlencoded", True),
    ("envoi /upload, sans corps", "POST", "/api/v1/upload", None, None, True),
    ("envoi /preview, json", "POST", "/api/v1/preview", b"{}", "application/json", True),
    ("envoi /files/upload, json", "POST", "/api/v1/files/upload", b"{}", "application/json", True),
    ("envoi /save-result, json", "POST", "/api/v1/files/save-result", b"{}", "application/json", True),
    ("pipeline execute, json", "POST", "/api/v1/pipeline/execute", b"{}", "application/json", True),
    ("pipeline execute, texte", "POST", "/api/v1/pipeline/execute", b"x", "text/plain", True),
    ("pipeline batch, json", "POST", "/api/v1/pipeline/batch", b"{}", "application/json", True),
    ("sous-route info, json", "POST", "/api/v1/tools/image/gif-tools/info", b"{}", "application/json", True),
    ("sous-route info, vide", "POST", "/api/v1/tools/image/gif-tools/info", SETTINGS, MULTIPART, True),
    ("sous-route preview, vide", "POST", "/api/v1/tools/image/optimize-for-web/preview", SETTINGS, MULTIPART, True),
    ("sous-route svg lot, vide", "POST", "/api/v1/tools/image/svg-to-raster/batch", SETTINGS, MULTIPART, True),
    ("sous-route strip, vide", "POST", "/api/v1/tools/image/strip-metadata/inspect", SETTINGS, MULTIPART, True),
    ("route inconnue, json", "POST", "/api/v1/inexistant", b"{}", "application/json", True),
    ("lot connu, sans jeton", "POST", "/api/v1/tools/image/adjust-colors/batch", b"{}", "application/json", False),
    ("sous-route info, sans jeton", "POST", "/api/v1/tools/image/gif-tools/info", b"{}", "application/json", False),
    ("envoi /upload, sans jeton", "POST", "/api/v1/upload", b"{}", "application/json", False),
    ("pipeline execute, sans jeton", "POST", "/api/v1/pipeline/execute", b"{}", "application/json", False),
    ("outil JSON, sans jeton", "POST", "/api/v1/tools/image/qr-generate", b"{}", "application/json", False),
    # Equipes, roles et edition entreprise : la permission est verifiee avant
    # le corps, comme en amont.
    ("equipe, sans droit", "POST", "/api/v1/teams", b"{}", "application/json", True),
    ("equipe, suppression", "DELETE", "/api/v1/teams/00000000-0000-0000-0000-000000000000", None, None, True),
    ("role, sans droit", "POST", "/api/v1/roles", b"{}", "application/json", True),
    ("role, suppression", "DELETE", "/api/v1/roles/00000000-0000-0000-0000-000000000000", None, None, True),
    ("reglages, sans droit", "PUT", "/api/v1/settings", b"{}", "application/json", True),
    ("preferences", "PUT", "/api/v1/preferences", b"{}", "application/json", True),
    ("niveau de journal", "POST", "/api/v1/admin/log-level", b"{}", "application/json", True),
    ("sauvegarde, sans droit", "POST", "/api/v1/admin/backup-status", b"{}", "application/json", True),
    ("webhook, sans droit", "POST", "/api/v1/enterprise/webhooks", b"{}", "application/json", True),
    ("webhook, suppression", "DELETE", "/api/v1/enterprise/webhooks/0", None, None, True),
    ("liste blanche d adresses", "PUT", "/api/v1/enterprise/ip-allowlist", b"{}", "application/json", True),
    ("gel legal", "PUT", "/api/v1/enterprise/legal-hold", b"{}", "application/json", True),
    ("configuration SIEM", "PUT", "/api/v1/enterprise/siem/config", b"{}", "application/json", True),
]


def login(base, username, password):
    data = json.dumps({"username": username, "password": password}).encode()
    request = urllib.request.Request(
        base + "/api/auth/login",
        data=data,
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.loads(response.read())["token"]


def call(base, token, path, method, payload, ctype):
    headers = {}
    if token:
        headers["Authorization"] = "Bearer " + token
    if ctype:
        headers["Content-Type"] = ctype
    request = urllib.request.Request(
        base + path, data=payload, headers=headers, method=method
    )
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()
    except Exception as error:  # pragma: no cover - reseau indisponible
        return 0, str(error).encode()


def shape(status, body):
    try:
        payload = json.loads(body)
    except Exception:
        return (status, "<non json>", "")
    return (status, payload.get("error", ""), payload.get("details", ""))


def main():
    up_token = login(UP, UP_USER, UP_PASSWORD)
    # Le meme role des deux cotes : un compte ordinaire, comme en amont.
    rs_token = C.parity_login(RS, UP_USER, UP_PASSWORD)
    ecarts = 0
    for label, method, path, payload, ctype, auth in CASES:
        up = shape(*call(UP, up_token if auth else None, path, method, payload, ctype))
        rs = shape(*call(RS, rs_token if auth else None, path, method, payload, ctype))
        if up == rs:
            print("[OK]    %-28s %s" % (label, up))
        else:
            ecarts += 1
            print("[ECART] %-28s amont=%s port=%s" % (label, up, rs))
    # Un jeton invalide n'est pas la meme erreur qu'une requete sans jeton.
    up = shape(*call(UP, "jeton-invalide", "/api/v1/tools/image/adjust-colors",
                     "POST", b"{}", "application/json"))
    rs = shape(*call(RS, "jeton-invalide", "/api/v1/tools/image/adjust-colors",
                     "POST", b"{}", "application/json"))
    if up == rs:
        print("[OK]    %-28s %s" % ("jeton invalide", up))
    else:
        ecarts += 1
        print("[ECART] %-28s amont=%s port=%s" % ("jeton invalide", up, rs))

    print()
    print("contrat : %d cas, %d ecart(s)" % (len(CASES) + 1, ecarts))
    return 1 if ecarts else 0


if __name__ == "__main__":
    sys.exit(main())
