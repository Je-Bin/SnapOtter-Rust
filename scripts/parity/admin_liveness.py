#!/usr/bin/env python3
"""Controle de vivacite des routes d administration du port Rust.

Le compte administrateur de l amont n est pas accessible : ces routes ne peuvent
donc pas etre comparees a l identique. Elles sont en revanche exercees sur le
port, avec le compte administrateur local, et l instance doit rester vivante
pendant et apres l exercice.

C est ce controle qui a mis au jour le blocage des routes de comptes : le
verrou de la base etait repris alors qu il etait deja pris par la meme route,
et l instance entiere cessait de repondre (verrou non reentrant).

Variables d'environnement :
- SNAP_RUST_URL (defaut http://192.168.1.8:8092),
- SNAP_RUST_ADMIN_USERNAME (defaut admin),
- SNAP_RUST_ADMIN_PASSWORD (defaut SNAP_RUST_PASSWORD),
- SNAP_RUST_PASSWORD.
"""

import json
import os
import sys
import urllib.error
import urllib.request

RUST = os.environ.get("SNAP_RUST_URL", "http://192.168.1.8:8092").rstrip("/")
ADMIN = os.environ.get("SNAP_RUST_ADMIN_USERNAME", "admin")
PASSWORD = os.environ.get("SNAP_RUST_ADMIN_PASSWORD") or os.environ.get("SNAP_RUST_PASSWORD", "")
# Une route qui ne repond pas est un blocage : le delai reste court pour que
# le controle echoue vite.
DELAI = 10

VERDICTS = []


def note(verdict):
    VERDICTS.append(verdict)
    return verdict


def call(path, method="GET", token=None, body=None, delai=DELAI):
    """La reponse de l'instance, ou None si elle ne repond pas."""
    data = None
    headers = {}
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = "Bearer " + token
    request = urllib.request.Request(RUST + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=delai) as response:
            payload = response.read()
            try:
                return response.status, json.loads(payload)
            except Exception:
                return response.status, {}
    except urllib.error.HTTPError as err:
        try:
            return err.code, json.loads(err.read())
        except Exception:
            return err.code, {}
    except Exception:
        return None, {}


def login(username, password):
    status, payload = call(
        "/api/auth/login",
        method="POST",
        body={"username": username, "password": password},
    )
    if status != 200:
        return None
    return payload.get("token")


def vivant():
    """L instance repond-elle encore ?"""
    status, _ = call("/api/v1/health", delai=5)
    return status == 200


def verifie(label, path, method="GET", token=None, body=None, attendu=None):
    """Joue une route et verifie son code, puis que l instance est vivante."""
    status, payload = call(path, method=method, token=token, body=body)
    if status is None:
        print("[ECART] %-34s pas de reponse (blocage ?)" % label)
        note("ECART")
        return None
    vivant_apres = vivant()
    ok = (attendu is None or status == attendu) and vivant_apres
    print("[%s] %-34s %s%s"
          % ("OK" if ok else "ECART", label, status,
             "" if vivant_apres else "  (instance figee apres la route)"))
    note("OK" if ok else "ECART")
    return payload if ok else None


def main():
    token = login(ADMIN, PASSWORD)
    if not token:
        print("[ECART] connexion administrateur impossible")
        note("ECART")
        print()
        print("vivacite admin : %d cas, %d ecart(s)" % (len(VERDICTS), sum(1 for v in VERDICTS if v != "OK")))
        return 1

    # Un compte de sonde, cree puis supprime : les routes de comptes sont
    # exercees sur lui.
    sonde = "sonde_admin_%d" % (int(os.environ.get("SNAP_SONDE_ID", "0")) or 4242)
    created = verifie("creation du compte de sonde", "/api/auth/register",
                      method="POST", token=token,
                      body={"username": sonde, "password": "Sonde1234!x", "role": "user"},
                      attendu=201)
    sonde_id = created.get("id") if created else None
    sonde_token = login(sonde, "Sonde1234!x") if sonde_id else None

    if sonde_id:
        verifie("changement de role", "/api/auth/users/%s" % sonde_id,
                method="PUT", token=token, body={"role": "editor"}, attendu=200)
        verifie("reinitialisation du mot de passe", "/api/auth/users/%s/reset-password" % sonde_id,
                method="POST", token=token, body={"newPassword": "Sonde5678!y"}, attendu=200)
        # La reinitialisation revoque les sessions du compte : le jeton de
        # sonde n est plus valable, il faut se reconnecter.
        sonde_token = login(sonde, "Sonde5678!y")
        if sonde_token:
            verifie("changement de mot de passe", "/api/auth/change-password",
                    method="POST", token=sonde_token,
                    body={"currentPassword": "Sonde5678!y", "newPassword": "Sonde6789!z"},
                    attendu=200)
        verifie("suppression du compte de sonde", "/api/auth/users/%s" % sonde_id,
                method="DELETE", token=token, attendu=200)

    # Les equipes et les roles.
    equipe = verifie("creation d une equipe", "/api/v1/teams", method="POST", token=token,
                     body={"name": "sonde-equipe-%d" % (len(VERDICTS))}, attendu=201)
    if equipe and equipe.get("id"):
        verifie("renommage de l equipe", "/api/v1/teams/%s" % equipe["id"],
                method="PUT", token=token,
                body={"name": "sonde-equipe-%d-bis" % (len(VERDICTS))}, attendu=200)
        verifie("suppression de l equipe", "/api/v1/teams/%s" % equipe["id"],
                method="DELETE", token=token, attendu=200)
    role = verifie("creation d un role", "/api/v1/roles", method="POST", token=token,
                   body={"name": "sonde-role-%d" % (len(VERDICTS)), "permissions": ["tools:use"]},
                   attendu=201)
    if role and role.get("id"):
        verifie("renommage du role", "/api/v1/roles/%s" % role["id"],
                method="PUT", token=token,
                body={"description": "sonde"}, attendu=200)
        verifie("suppression du role", "/api/v1/roles/%s" % role["id"],
                method="DELETE", token=token, attendu=200)
    verifie("liste des roles", "/api/v1/roles", token=token, attendu=200)
    verifie("liste des equipes", "/api/v1/teams", token=token, attendu=200)

    # Un role personnalise porte une permission : il ouvre les routes de
    # cette permission, comme en amont.
    personnalise = verifie("role personnalise (sante)", "/api/v1/roles", method="POST",
                           token=token,
                           body={"name": "sonde-role-sante-%d" % (len(VERDICTS)),
                                 "permissions": ["system:health"]}, attendu=201)
    if personnalise and personnalise.get("id"):
        nom = "sonde_sante_%d" % (len(VERDICTS))
        compte = verifie("compte a role personnalise", "/api/auth/register", method="POST",
                         token=token,
                         body={"username": nom, "password": "Sonde1234!x",
                               "role": personnalise["name"]}, attendu=201)
        if compte and compte.get("id"):
            jeton = login(nom, "Sonde1234!x")
            if jeton:
                verifie("sante (role personnalise)", "/api/v1/admin/health",
                        token=jeton, attendu=200)
                verifie("usage (role sans audit:read)", "/api/v1/admin/usage",
                        token=jeton, attendu=403)
            verifie("suppression du compte a role", "/api/auth/users/%s" % compte["id"],
                    method="DELETE", token=token, attendu=200)
        verifie("suppression du role personnalise", "/api/v1/roles/%s" % personnalise["id"],
                method="DELETE", token=token, attendu=200)

    # Les reglages, les preferences et l administration.
    verifie("mise a jour des reglages", "/api/v1/settings", method="PUT", token=token,
            body={}, attendu=200)
    verifie("mise a jour des preferences", "/api/v1/preferences", method="PUT", token=token,
            body={"sonde": "vivacite"}, attendu=200)
    verifie("niveau de journalisation", "/api/v1/admin/log-level", method="POST", token=token,
            body={"level": "debug"}, attendu=200)
    niveau = verifie("lecture du niveau de journalisation", "/api/v1/admin/log-level",
                     token=token, attendu=200)
    if niveau and niveau.get("level") != "debug":
        print("[ECART] %-34s niveau lu = %s (debug attendu)" % ("coherence du niveau", niveau.get("level")))
        note("ECART")
    verifie("niveau de journalisation (retour a info)", "/api/v1/admin/log-level",
            method="POST", token=token, body={"level": "info"}, attendu=200)
    verifie("fin de sauvegarde notee", "/api/v1/admin/backup-status", method="POST", token=token,
            body={"type": "sonde"}, attendu=200)
    verifie("etat des sauvegardes", "/api/v1/admin/backup-status", token=token, attendu=200)
    verifie("sante de l instance", "/api/v1/admin/health", token=token, attendu=200)
    verifie("tableau de bord d usage", "/api/v1/admin/usage", token=token, attendu=200)
    verifie("derniere version publiee", "/api/v1/admin/latest-release", token=token, attendu=200)
    verifie("niveau de journalisation (lecture)", "/api/v1/admin/log-level", token=token, attendu=200)
    # La mise a jour exige une licence d entreprise : l edition OSS la refuse.
    verifie("version de l instance", "/api/v1/admin/version", token=token, attendu=403)
    verifie("migrations en attente", "/api/v1/admin/migrations/pending", token=token, attendu=403)
    verifie("verification de mise a jour", "/api/v1/admin/upgrade-check", token=token, attendu=403)

    # L edition entreprise : la licence n est pas accordee, les routes le
    # disent, mais elles doivent repondre.
    verifie("liste blanche d adresses", "/api/v1/enterprise/ip-allowlist", method="PUT",
            token=token, body={}, attendu=403)
    verifie("gel legal", "/api/v1/enterprise/legal-hold", method="PUT", token=token,
            body={}, attendu=403)
    verifie("configuration SIEM", "/api/v1/enterprise/siem/config", method="PUT", token=token,
            body={}, attendu=403)
    verifie("creation d un webhook", "/api/v1/enterprise/webhooks", method="POST", token=token,
            body={}, attendu=403)
    verifie("suppression d un webhook", "/api/v1/enterprise/webhooks/0", method="DELETE",
            token=token, attendu=403)

    # SCIM : le jeton est exige, la reponse doit etre la bonne.
    verifie("SCIM sans jeton", "/api/v1/scim/v2/Users", attendu=401)

    ecarts = sum(1 for verdict in VERDICTS if verdict != "OK")
    print()
    print("vivacite admin : %d cas, %d ecart(s)" % (len(VERDICTS), ecarts))
    return 1 if ecarts else 0


if __name__ == "__main__":
    sys.exit(main())
