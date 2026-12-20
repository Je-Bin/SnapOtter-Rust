#!/usr/bin/env python3
"""Boucle OIDC complete du port Rust, contre un faux fournisseur d'identite.

Le faux fournisseur repond a la decouverte, a l'autorisation et a l'echange
du code, et renvoie un jeton d'identite porteur des memes demandes qu'un
Authentik. Le test marche le flux comme un navigateur le ferait :

  page -> /api/auth/oidc/login -> fournisseur -> /api/auth/oidc/callback -> page

et verifie le compte cree, la session posee et le comportement « pas de
session, on renvoie vers le fournisseur ».

Usage :  python3 scripts/parity/oidc_flow.py
Sortie : [OK] / [ECART] par cas, code 0 quand tout passe.
"""

from __future__ import annotations

import http.cookiejar
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

APP_PORT = int(os.environ.get("OIDP_APP_PORT", "8097"))
IDP_PORT = int(os.environ.get("OIDP_IDP_PORT", "8098"))
APP_URL = f"http://127.0.0.1:{APP_PORT}"
IDP_URL = f"http://127.0.0.1:{IDP_PORT}"

DEFAULT_CLAIMS = {
    "sub": "authentik|abc123",
    "preferred_username": "Benjamin Scheggia",
    "email": "benjamin@jebin.ch",
    "email_verified": True,
    "name": "Benjamin Scheggia",
}

CODES: dict[str, dict] = {}


def b64url(raw: bytes) -> str:
    import base64

    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


class FakeIdP(BaseHTTPRequestHandler):
    """Fournisseur d'identite minimal, conforme a la decouverte OIDC."""

    def log_message(self, *_args) -> None:  # silence
        pass

    def _json(self, payload: dict, status: int = 200) -> None:
        body = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:  # noqa: N802
        parts = urllib.parse.urlsplit(self.path)
        query = urllib.parse.parse_qs(parts.query)
        if parts.path == "/.well-known/openid-configuration":
            self._json(
                {
                    "issuer": IDP_URL + "/",
                    "authorization_endpoint": IDP_URL + "/authorize",
                    "token_endpoint": IDP_URL + "/token",
                    "userinfo_endpoint": IDP_URL + "/userinfo",
                    "jwks_uri": IDP_URL + "/jwks",
                }
            )
            return
        if parts.path == "/authorize":
            redirect_uri = query.get("redirect_uri", [""])[0]
            state = query.get("state", [""])[0]
            challenge = query.get("code_challenge", [""])[0]
            method = query.get("code_challenge_method", [""])[0]
            code = "code-" + b64url(os.urandom(9))
            CODES[code] = {
                "redirect_uri": redirect_uri,
                "challenge": challenge,
                "method": method,
            }
            target = f"{redirect_uri}?code={code}&state={urllib.parse.quote(state)}"
            self.send_response(302)
            self.send_header("Location", target)
            self.end_headers()
            return
        self._json({"error": "not_found"}, 404)

    def do_POST(self) -> None:  # noqa: N802
        parts = urllib.parse.urlsplit(self.path)
        length = int(self.headers.get("Content-Length", "0"))
        body = urllib.parse.parse_qs(self.rfile.read(length).decode())
        if parts.path != "/token":
            self._json({"error": "not_found"}, 404)
            return
        code = body.get("code", [""])[0]
        record = CODES.pop(code, None)
        if record is None:
            self._json({"error": "invalid_grant"}, 400)
            return
        claims = dict(json.loads(os.environ.get("OIDP_CLAIMS", json.dumps(DEFAULT_CLAIMS))))
        header = b64url(json.dumps({"alg": "none", "typ": "JWT"}).encode())
        payload = b64url(json.dumps(claims).encode())
        self._json(
            {
                "access_token": "at-" + code,
                "token_type": "Bearer",
                "expires_in": 3600,
                "id_token": f"{header}.{payload}.",
            }
        )


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Ne suit pas les redirections : chaque etape est inspectee."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def opener(jar: http.cookiejar.CookieJar):
    return urllib.request.build_opener(
        NoRedirect(), urllib.request.HTTPCookieProcessor(jar)
    )


def resolve(url: str) -> str:
    """Une redirection relative est ramenee a l'application."""
    return APP_URL + url if url.startswith("/") else url


def fetch(client, url: str):
    """Retourne (code, entetes, corps) sans suivre les redirections."""
    url = resolve(url)
    try:
        response = client.open(url, timeout=10)
        body = response.read()
        return response.status, response.headers, body
    except urllib.error.HTTPError as error:
        return error.code, error.headers, error.read()


RESULTS: list[tuple[bool, str]] = []


def check(ok: bool, label: str, detail: str = "") -> None:
    RESULTS.append((ok, label))
    print(f"[{'OK' if ok else 'ECART'}] {label}{(' — ' + detail) if detail and not ok else ''}")


def wait_port(port: int, timeout: float = 30.0) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=1):
                return True
        except OSError:
            time.sleep(0.2)
    return False


def main() -> int:
    repo = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    binary = os.environ.get("SNAP_RS_BINARY") or os.path.join(repo, "target", "debug", "snapotter-rs")
    if not os.path.isfile(binary):
        release = os.path.join(repo, "target", "release", "snapotter-rs")
        binary = release if os.path.isfile(release) else binary
    if not os.path.isfile(binary):
        print("binaire introuvable : compilez d'abord (cargo build)", file=sys.stderr)
        return 2

    idp = ThreadingHTTPServer(("127.0.0.1", IDP_PORT), FakeIdP)
    threading.Thread(target=idp.serve_forever, daemon=True).start()

    data_dir = tempfile.mkdtemp(prefix="snapotter-oidp-")
    env = dict(os.environ)
    env.update(
        {
            "HOST": "127.0.0.1",
            "PORT": str(APP_PORT),
            "DATA_DIR": data_dir,
            "DATABASE_PATH": os.path.join(data_dir, "snapotter.db"),
            "FILES_STORAGE_PATH": os.path.join(data_dir, "files"),
            "WORKSPACE_DIR": os.path.join(data_dir, "workspace"),
            "WEB_DIST_DIR": os.path.join(repo, "web"),
            "EXTERNAL_URL": APP_URL,
            "COOKIE_SECRET": "test-cookie-secret-oidp",
            "DEFAULT_USERNAME": "admin",
            "DEFAULT_PASSWORD": "Test-Oidp-9f3a2c",
            "SKIP_MUST_CHANGE_PASSWORD": "true",
            "OIDC_ENABLED": "true",
            "OIDC_ISSUER_URL": IDP_URL + "/",
            "OIDC_CLIENT_ID": "client-de-test",
            "OIDC_CLIENT_SECRET": "secret-de-test",
            "OIDC_SCOPES": "openid profile email",
            "OIDC_USERNAME_CLAIM": "preferred_username",
            "OIDC_AUTO_CREATE_USERS": "true",
            "OIDC_AUTO_LINK_USERS": "true",
            "OIDC_DEFAULT_ROLE": "user",
            "OIDC_FORCE_LOGIN": "true",
            "LOG_LEVEL": "info",
        }
    )
    server = subprocess.Popen([binary], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)
    try:
        if not wait_port(APP_PORT):
            print("le serveur n'a pas demarre", file=sys.stderr)
            return 2

        # 1. Sans session, la page renvoie vers le fournisseur.
        jar = http.cookiejar.CookieJar()
        client = opener(jar)
        status, headers, _ = fetch(client, f"{APP_URL}/")
        location = headers.get("Location", "")
        check(
            status == 302 and "/api/auth/oidc/login" in location,
            "sans session, la page renvoie vers le fournisseur",
            f"{status} {location}",
        )
        check("return_to=" in location, "le chemin demande est conserve")

        # 2. La connexion construit l'URL d'autorisation attendue.
        status, headers, _ = fetch(client, location)
        authorize = headers.get("Location", "")
        query = urllib.parse.parse_qs(urllib.parse.urlsplit(authorize).query)
        check(
            status == 302 and authorize.startswith(IDP_URL + "/authorize"),
            "la connexion redirige vers le fournisseur",
            f"{status} {authorize}",
        )
        check(
            query.get("redirect_uri", [""])[0] == f"{APP_URL}/api/auth/oidc/callback",
            "l'URL de rappel reprend l'URL externe",
            str(query.get("redirect_uri")),
        )
        check(
            query.get("code_challenge_method", [""])[0] == "S256"
            and bool(query.get("code_challenge", [""])[0]),
            "la connexion utilise PKCE S256",
        )
        check(
            query.get("client_id", [""])[0] == "client-de-test"
            and query.get("scope", [""])[0] == "openid profile email",
            "la connexion demande le bon client et les bonnes portees",
        )

        # 3. Le fournisseur renvoie le code, le rappel ouvre la session.
        status, headers, _ = fetch(client, authorize)
        callback = headers.get("Location", "")
        check(status == 302 and "/api/auth/oidc/callback" in callback, "le fournisseur renvoie le code")
        status, headers, _ = fetch(client, callback)
        set_cookie = headers.get("Set-Cookie", "")
        check(
            status == 302 and headers.get("Location", "").endswith("/"),
            "le rappel ouvre la session et renvoie a l'application",
            f"{status} {headers.get('Location')}",
        )
        check("snapotter-session=" in set_cookie, "le rappel pose le cookie de session")
        check(
            any(cookie.name == "snapotter-session" for cookie in jar),
            "le navigateur conserve le cookie de session",
        )

        # 4. La session donne acces au compte, cree depuis l'identite.
        status, _, body = fetch(client, f"{APP_URL}/")
        check(status == 200, "la page s'ouvre avec la session", str(status))
        status, _, body = fetch(client, f"{APP_URL}/api/auth/me")
        payload = json.loads(body) if status == 200 else {}
        check(status == 200, "le compte est lisible", str(status))
        check(
            payload.get("username") == "benjamin_scheggia",
            "le nom d'utilisateur suit les regles de l'amont",
            str(payload.get("username")),
        )
        check(
            payload.get("role") == "user",
            "le role par defaut est applique",
            str(payload.get("role")),
        )

        # 5. Un second navigateur sans session repart vers le fournisseur.
        other = opener(http.cookiejar.CookieJar())
        status, headers, _ = fetch(other, f"{APP_URL}/")
        check(
            status == 302 and "/api/auth/oidc/login" in headers.get("Location", ""),
            "un autre navigateur est renvoye vers le fournisseur",
        )

        # 6. Une seconde connexion de la meme identite ne cree pas de compte.
        status, headers, _ = fetch(client, f"{APP_URL}/api/auth/oidc/login")
        authorize = headers.get("Location", "")
        status, headers, _ = fetch(client, authorize)
        callback = headers.get("Location", "")
        fetch(client, callback)
        status, _, body = fetch(client, f"{APP_URL}/api/auth/me")
        payload = json.loads(body) if status == 200 else {}
        check(
            payload.get("username") == "benjamin_scheggia",
            "la seconde connexion retrouve le meme compte",
            str(payload.get("username")),
        )

        # 7. Une autre identite au meme nom recoit un suffixe, comme l'amont.
        other_claims = dict(DEFAULT_CLAIMS)
        other_claims["sub"] = "authentik|def456"
        other_claims["email"] = "autre@jebin.ch"
        os.environ["OIDP_CLAIMS"] = json.dumps(other_claims)
        third = opener(http.cookiejar.CookieJar())
        status, headers, _ = fetch(third, f"{APP_URL}/")
        status, headers, _ = fetch(third, headers.get("Location", ""))
        status, headers, _ = fetch(third, headers.get("Location", ""))
        status, headers, _ = fetch(third, headers.get("Location", ""))
        status, _, body = fetch(third, f"{APP_URL}/api/auth/me")
        payload = json.loads(body) if status == 200 else {}
        check(
            payload.get("username") == "benjamin_scheggia_2",
            "un nom deja pris recoit le suffixe de l'amont",
            str(payload.get("username")),
        )
    finally:
        server.terminate()
        try:
            server.wait(timeout=10)
        except subprocess.TimeoutExpired:
            server.kill()
        idp.shutdown()
        shutil.rmtree(data_dir, ignore_errors=True)

    failures = [label for ok, label in RESULTS if not ok]
    print(f"\n{len(RESULTS) - len(failures)}/{len(RESULTS)} cas OK, {len(failures)} ecart")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
