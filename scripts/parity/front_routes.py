#!/usr/bin/env python3
"""Compare les reponses des routes que consomme le front embarque.

Le front est celui de l amont, servi en repli : il appelle donc les memes
routes que l amont. Toute divergence de schema (ou de statut) casse le
client ; ce controle les joue sur les deux instances.

Usage :
    SNAP_UPSTREAM_URL=... SNAP_RUST_URL=... \
    SNAP_UPSTREAM_USERNAME=... SNAP_UPSTREAM_PASSWORD=... \
    SNAP_RUST_USERNAME=... SNAP_RUST_PASSWORD=... \
    python3 scripts/parity/front_routes.py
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
SAMPLE = os.environ.get("SNAP_PARITY_SAMPLE", "/tmp/snaptest/photo.jpg")

GET_ROUTES = [
    "/api/v1/config/analytics",
    "/api/v1/config/auth",
    "/api/v1/config/locale",
    "/api/v1/meme-templates",
    "/api/v1/tools/popular",
]

# Ces deux routes listent les donnees de l instance : on compare la forme
# de la reponse, pas son contenu (chaque instance a ses fichiers et ses
# pipelines).
SHAPE_ROUTES = [
    "/api/v1/files",
    "/api/v1/pipeline/list",
]

POST_ROUTES = [
    ("/api/v1/tools/image/edit-metadata/inspect", {}),
    ("/api/v1/tools/image/strip-metadata/inspect", {}),
    ("/api/v1/tools/image/image-enhancement/analyze", {}),
    ("/api/v1/tools/image/gif-tools/info", {}),
    ("/api/v1/preview", {}),
    ("/api/v1/preview/generate", {}),
    ("/api/v1/files/upload", {}),
    ("/api/v1/tools/image/color-palette", {}),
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


def get(base, token, path):
    request = urllib.request.Request(
        base + path, headers={"Authorization": "Bearer " + token}
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()
    except Exception as error:
        return 0, str(error).encode()


def post_file(base, token, path, fields):
    boundary = "----snapparity"
    body = b""
    for name, value in fields.items():
        body += (
            '--%s\r\nContent-Disposition: form-data; name="%s"\r\n\r\n%s\r\n'
            % (boundary, name, value)
        ).encode()
    body += (
        '--%s\r\nContent-Disposition: form-data; name="file"; filename="sample.jpg"\r\n'
        "Content-Type: image/jpeg\r\n\r\n" % boundary
    ).encode()
    body += open(SAMPLE, "rb").read() + b"\r\n"
    body += ("--%s--\r\n" % boundary).encode()
    request = urllib.request.Request(
        base + path,
        data=body,
        method="POST",
        headers={
            "Authorization": "Bearer " + token,
            "Content-Type": "multipart/form-data; boundary=" + boundary,
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=90) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()
    except Exception as error:
        return 0, str(error).encode()


def shape(body):
    try:
        payload = json.loads(body)
    except Exception:
        return None
    if not isinstance(payload, dict):
        return type(payload).__name__
    out = {}
    for key, value in payload.items():
        if isinstance(value, dict):
            out[key] = sorted(value.keys())
        elif isinstance(value, list):
            out[key] = "liste:%d" % len(value)
        else:
            out[key] = type(value).__name__
    return out


def list_shape(body):
    # La forme d une liste : ses cles, et la forme de son premier element.
    # Le nombre d elements depend de l instance (fichiers, pipelines), on
    # ne compare donc pas leur contenu.
    try:
        payload = json.loads(body)
    except Exception:
        return None
    if not isinstance(payload, dict):
        return None
    out = {}
    for key, value in payload.items():
        if isinstance(value, list):
            premier = value[0] if value else None
            if not value:
                out[key] = "liste vide"
            elif isinstance(premier, dict):
                out[key] = sorted(premier.keys())
            else:
                out[key] = type(premier).__name__
        else:
            out[key] = type(value).__name__
    return out


def compatible(first, second):
    # Une liste vide ne dit rien de la forme de ses elements : les deux
    # reponses restent compatibles.
    if not isinstance(first, dict) or not isinstance(second, dict):
        return first == second
    for key in set(first) | set(second):
        left, right = first.get(key), second.get(key)
        if left == right:
            continue
        if "liste vide" in (left, right):
            continue
        return False
    return True


def main():
    up_token = login(UP, UP_USER, UP_PASSWORD)
    # Le meme role des deux cotes : un compte ordinaire, comme en amont.
    rs_token = C.parity_login(RS, UP_USER, UP_PASSWORD)
    ecarts = 0
    total = 0
    for path in GET_ROUTES:
        total += 1
        up_status, up_body = get(UP, up_token, path)
        rs_status, rs_body = get(RS, rs_token, path)
        up_shape, rs_shape = shape(up_body), shape(rs_body)
        if up_status == rs_status and up_shape == rs_shape:
            print("[OK]    %-46s %s" % (path, up_status))
            continue
        ecarts += 1
        print("[ECART] %-46s amont=%s port=%s" % (path, up_status, rs_status))
        if isinstance(up_shape, dict) and isinstance(rs_shape, dict):
            for key in sorted(set(up_shape) | set(rs_shape)):
                if up_shape.get(key) != rs_shape.get(key):
                    print("         %s : amont=%r port=%r" % (key, up_shape.get(key), rs_shape.get(key)))
    for path in SHAPE_ROUTES:
        total += 1
        up_status, up_body = get(UP, up_token, path)
        rs_status, rs_body = get(RS, rs_token, path)
        up_shape, rs_shape = list_shape(up_body), list_shape(rs_body)
        if up_status == rs_status and compatible(up_shape, rs_shape):
            print("[OK]    %-46s %s" % (path, up_status))
            continue
        ecarts += 1
        print("[ECART] %-46s amont=%s port=%s" % (path, up_status, rs_status))
        if isinstance(up_shape, dict) and isinstance(rs_shape, dict):
            for key in sorted(set(up_shape) | set(rs_shape)):
                if up_shape.get(key) == rs_shape.get(key):
                    continue
                # Une liste vide ne dit rien de la forme de ses elements.
                if "liste vide" in (up_shape.get(key), rs_shape.get(key)):
                    continue
                print("         %s : amont=%r port=%r" % (key, up_shape.get(key), rs_shape.get(key)))
    for path, fields in POST_ROUTES:
        total += 1
        up_status, up_body = post_file(UP, up_token, path, fields)
        rs_status, rs_body = post_file(RS, rs_token, path, fields)
        up_shape, rs_shape = shape(up_body), shape(rs_body)
        if up_status == rs_status and up_shape == rs_shape:
            print("[OK]    %-46s %s" % (path, up_status))
            continue
        ecarts += 1
        print("[ECART] %-46s amont=%s port=%s" % (path, up_status, rs_status))
        if isinstance(up_shape, dict) and isinstance(rs_shape, dict):
            for key in sorted(set(up_shape) | set(rs_shape)):
                if up_shape.get(key) != rs_shape.get(key):
                    print("         %s : amont=%r port=%r" % (key, up_shape.get(key), rs_shape.get(key)))
    print()
    print("routes du front : %d cas, %d ecart(s)" % (total, ecarts))
    return 1 if ecarts else 0


if __name__ == "__main__":
    sys.exit(main())
