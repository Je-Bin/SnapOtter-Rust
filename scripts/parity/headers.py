#!/usr/bin/env python3
"""Compare les en-tetes HTTP de l'amont en service et du port Rust.

L'amont pose sur toutes les reponses les en-tetes de securite (CSP, HSTS,
X-Frame-Options, X-Content-Type-Options, X-XSS-Protection, Referrer-Policy,
Permissions-Policy) et un identifiant x-request-id, repris dans le corps des
erreurs. Les routes limitees portent en plus les en-tetes de debit
(x-ratelimit-limit, x-ratelimit-remaining, x-ratelimit-reset).

Les en-tetes volatils (identifiant de requete, compte restant, date) sont
ignores ; le reste doit correspondre exactement.

Usage :
    SNAP_UPSTREAM_URL=... SNAP_RUST_URL=... \
    SNAP_UPSTREAM_USERNAME=... SNAP_UPSTREAM_PASSWORD=... \
    SNAP_RUST_USERNAME=... SNAP_RUST_PASSWORD=... \
    python3 scripts/parity/headers.py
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

IGNORES = {
    "date",
    "content-length",
    "x-request-id",
    "x-ratelimit-remaining",
    "x-ratelimit-reset",
    "etag",
    "last-modified",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "content-encoding",
}

CASES = [
    ("sante publique", "/api/v1/health"),
    ("catalogue", "/api/v1/tools"),
    ("outil (401)", "/api/v1/tools/image/adjust-colors"),
    ("racine", "/"),
    ("llms.txt", "/llms.txt"),
    ("openapi", "/api/v1/openapi.yaml"),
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


def headers_of(base, token, path):
    request = urllib.request.Request(
        base + path, headers={"Authorization": "Bearer " + token}
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return {k.lower(): v for k, v in response.headers.items()}
    except urllib.error.HTTPError as error:
        return {k.lower(): v for k, v in error.headers.items()}


def compare(name, upstream, port):
    upstream = {k: v for k, v in upstream.items() if k not in IGNORES}
    port = {k: v for k, v in port.items() if k not in IGNORES}
    manquants = sorted(set(upstream) - set(port))
    en_trop = sorted(set(port) - set(upstream))
    differents = sorted(k for k in set(upstream) & set(port) if upstream[k] != port[k])
    if not (manquants or en_trop or differents):
        print("[OK]    %-28s %d en-tetes" % (name, len(upstream)))
        return 0
    print(
        "[ECART] %-28s manquants=%s en trop=%s differents=%s"
        % (name, manquants, en_trop, differents)
    )
    for key in differents:
        print("         %s : amont=%r port=%r" % (key, upstream[key][:80], port[key][:80]))
    return 1


def main():
    up_token = login(UP, UP_USER, UP_PASSWORD)
    # Le meme role des deux cotes : un compte ordinaire, comme en amont.
    rs_token = C.parity_login(RS, UP_USER, UP_PASSWORD)
    ecarts = 0
    for label, path in CASES:
        ecarts += compare(
            label,
            headers_of(UP, up_token, path),
            headers_of(RS, rs_token, path),
        )
    print()
    print("en-tetes : %d cas, %d ecart(s)" % (len(CASES), ecarts))
    return 1 if ecarts else 0


if __name__ == "__main__":
    sys.exit(main())
