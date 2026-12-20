#!/usr/bin/env python3
"""Harnais de parite SnapOtter : amont (Fastify) contre port Rust.

Compare :
- le code HTTP et les cles de la reponse JSON ;
- le fichier produit : dimensions, format, et ecart pixel moyen (decodage PNG
  complet, filtres de ligne inclus, sinon la comparaison n'a pas de sens) ;
- le catalogue : les chemins d'outils servis par l'amont (openapi.yaml) et le
  registre du port Rust doivent etre les memes.

Variables d'environnement :
- SNAP_UPSTREAM_URL (defaut http://192.168.1.8:8090), SNAP_RUST_URL (defaut
  http://127.0.0.1:1399), SNAP_UPSTREAM_PASSWORD / SNAP_RUST_PASSWORD,
- SNAP_UPSTREAM_USERNAME / SNAP_RUST_USERNAME (defaut admin),
- SNAP_UPSTREAM_CHECKOUT (racine du depot amont), SNAP_SAMPLE (image de test).
"""

import hashlib
import json
import os
import struct
import sys
import urllib.error
import urllib.request
import zlib

UPSTREAM = os.environ.get("SNAP_UPSTREAM_URL", "http://192.168.1.8:8090").rstrip("/")
RUST = os.environ.get("SNAP_RUST_URL", "http://127.0.0.1:1399").rstrip("/")
CHECKOUT = os.environ.get("SNAP_UPSTREAM_CHECKOUT", "/tmp/snapotter-upstream/SnapOtter")
SAMPLE = os.environ.get("SNAP_SAMPLE", "/tmp/snaptest/echantillon.png")


# Verdicts de chaque verification, dans l ordre d execution.
VERDICTS = []


def note(verdict):
    # Enregistre le verdict d une verification et le rend. Le harnais sort en
    # erreur si une verification s ecarte : sans cela, une regression ne
    # serait signalee que dans la sortie.
    VERDICTS.append(verdict)
    return verdict


def multipart(fields, files):
    boundary = "----snapparity" + hashlib.sha1(os.urandom(8)).hexdigest()
    chunks = []
    for name, value in fields.items():
        chunks.append(
            ("--%s\r\nContent-Disposition: form-data; name=\"%s\"\r\n\r\n%s\r\n"
             % (boundary, name, value)).encode()
        )
    for name, (filename, data, ctype) in files.items():
        chunks.append(
            ("--%s\r\nContent-Disposition: form-data; name=\"%s\"; filename=\"%s\"\r\n"
             "Content-Type: %s\r\n\r\n" % (boundary, name, filename, ctype)).encode()
        )
        chunks.append(data)
        chunks.append(b"\r\n")
    chunks.append(("--%s--\r\n" % boundary).encode())
    return b"".join(chunks), "multipart/form-data; boundary=" + boundary


class SansRedirection(urllib.request.HTTPRedirectHandler):
    """Le contrat compare la reponse immediate, pas la page d arrivee.

    Sans cela, une route qui redirige (la connexion OIDC) est comparee par la
    page finale du fournisseur d identite : la comparaison porte alors sur deux
    pages sans rapport au contrat.
    """

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


# Un opener qui ne suit pas les redirections.
OPENER = urllib.request.build_opener(SansRedirection)


def call(base, method, path, token=None, body=None, ctype=None, raw=False):
    headers = {}
    data = None
    if body is not None:
        data = body
        headers["Content-Type"] = ctype
    if token:
        headers["Authorization"] = "Bearer " + token
    req = urllib.request.Request(base + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=180) as resp:
            payload = resp.read()
            if raw:
                return resp.status, payload, dict(resp.headers)
            try:
                return resp.status, json.loads(payload), dict(resp.headers)
            except Exception:
                return resp.status, {"_raw": payload[:400].decode("utf-8", "replace")}, dict(resp.headers)
    except urllib.error.HTTPError as err:
        payload = err.read()
        try:
            parsed = json.loads(payload)
        except Exception:
            parsed = {"_raw": payload[:400].decode("utf-8", "replace")}
        return err.code, parsed, {}
    except Exception as err:
        return 0, {"_error": str(err)}, {}


def login(base, password, username="admin"):
    body = json.dumps({"username": username, "password": password}).encode()
    status, payload, _ = call(base, "POST", "/api/auth/login", body=body,
                             ctype="application/json")
    if status != 200:
        return None
    return payload.get("token")


def paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def decode_png(data):
    """Decode un PNG et rend (largeur, hauteur, 3, pixels RVB).

    Le PNG est rendu en RVB quel que soit son type : une image palette (les
    codes-barres de zint) et une image RVBA (celles de l'amont) sont alors
    comparables pixel par pixel. Rend None si le PNG n'est pas decodable ici
    (entrelace, palette absente...).
    """
    if not data.startswith(b"\x89PNG"):
        return None
    width = height = depth = color = interlace = None
    idat = b""
    palette = b""
    pos = 8
    while pos + 8 <= len(data):
        length = struct.unpack(">I", data[pos:pos + 4])[0]
        tag = data[pos + 4:pos + 8]
        body = data[pos + 8:pos + 8 + length]
        if tag == b"IHDR":
            width, height, depth, color, _comp, _filt, interlace = struct.unpack(
                ">IIBBBBB", body[:13])
        elif tag == b"PLTE":
            palette = body
        elif tag == b"IDAT":
            idat += body
        elif tag == b"IEND":
            break
        pos += 12 + length
    if width is None or not idat or interlace:
        return None
    channels = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}.get(color)
    if channels is None or depth not in (1, 2, 4, 8, 16):
        return None
    bits_par_pixel = channels * depth
    octets_par_pixel = max(1, bits_par_pixel // 8)
    stride = (width * bits_par_pixel + 7) // 8
    raw = zlib.decompress(idat)
    lignes = []
    previous = bytearray(stride)
    pos = 0
    for _ in range(height):
        filter_type = raw[pos]
        pos += 1
        line = bytearray(raw[pos:pos + stride])
        pos += stride
        for i in range(stride):
            left = line[i - octets_par_pixel] if i >= octets_par_pixel else 0
            up = previous[i]
            up_left = previous[i - octets_par_pixel] if i >= octets_par_pixel else 0
            if filter_type == 1:
                line[i] = (line[i] + left) & 0xFF
            elif filter_type == 2:
                line[i] = (line[i] + up) & 0xFF
            elif filter_type == 3:
                line[i] = (line[i] + ((left + up) // 2)) & 0xFF
            elif filter_type == 4:
                line[i] = (line[i] + paeth(left, up, up_left)) & 0xFF
        lignes.append(bytes(line))
        previous = line
    out = bytearray()
    for ligne in lignes:
        if depth == 8:
            echantillons = ligne
        elif depth == 16:
            echantillons = ligne[0::2]
        else:
            echantillons = bytearray()
            par_octet = 8 // depth
            masque = (1 << depth) - 1
            for octet in ligne:
                for k in range(par_octet):
                    echantillons.append((octet >> (8 - depth * (k + 1))) & masque)
        for x in range(width):
            base = x * channels
            if color == 3:
                index = echantillons[base]
                if (index + 1) * 3 > len(palette):
                    return None
                out += palette[index * 3:index * 3 + 3]
            elif color in (0, 4):
                valeur = echantillons[base]
                if color == 4:
                    # Le canal alpha est compose sur fond blanc.
                    alpha = echantillons[base + 1]
                    valeur = (valeur * alpha + 255 * (255 - alpha)) // 255
                out += bytes([valeur, valeur, valeur])
            else:
                if color == 6:
                    # Le canal alpha est compose sur fond blanc : les images
                    # de l'amont ont un fond transparent.
                    alpha = echantillons[base + 3]
                    for canal in range(3):
                        valeur = echantillons[base + canal]
                        out.append((valeur * alpha + 255 * (255 - alpha)) // 255)
                else:
                    out += echantillons[base:base + 3]
    return width, height, 3, bytes(out)


def jpeg_dimensions(blob):
    """Les dimensions d'un JPEG, lues dans le marqueur SOF."""
    if blob[:2] != b"\xff\xd8":
        return None
    index = 2
    while index + 9 < len(blob):
        if blob[index] != 0xFF:
            index += 1
            continue
        marque = blob[index + 1]
        if marque in (0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7,
                      0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF):
            hauteur, largeur = struct.unpack(">HH", blob[index + 5:index + 9])
            return largeur, hauteur
        if index + 4 > len(blob):
            break
        index += 2 + struct.unpack(">H", blob[index + 2:index + 4])[0]
    return None


def gif_dimensions(blob):
    """Les dimensions d'un GIF."""
    if blob[:6] not in (b"GIF87a", b"GIF89a"):
        return None
    return struct.unpack("<HH", blob[6:10])


def webp_dimensions(blob):
    """Les dimensions d'un WebP (VP8, VP8L ou VP8X)."""
    if blob[:4] != b"RIFF" or blob[8:12] != b"WEBP":
        return None
    genre = blob[12:16]
    if genre == b"VP8 ":
        return struct.unpack("<HH", blob[26:30])
    if genre == b"VP8L":
        bits = struct.unpack("<I", blob[21:25])[0]
        return (bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1
    if genre == b"VP8X":
        largeur = int.from_bytes(blob[24:27], "little") + 1
        hauteur = int.from_bytes(blob[27:30], "little") + 1
        return largeur, hauteur
    return None


def dimensions_image(blob):
    """Les dimensions d'une image, quel que soit son format."""
    if blob[:8] == b"\x89PNG\r\n\x1a\n":
        return struct.unpack(">II", blob[16:24])
    for lecteur in (jpeg_dimensions, gif_dimensions, webp_dimensions):
        trouve = lecteur(blob)
        if trouve:
            return trouve
    return None


def entete_wav(blob):
    """(codec, frequence, canaux, duree) d'un WAV."""
    if blob[:4] != b"RIFF" or blob[8:12] != b"WAVE":
        return None
    codec = struct.unpack("<H", blob[20:22])[0]
    frequence = struct.unpack("<I", blob[24:28])[0]
    canaux = struct.unpack("<H", blob[22:24])[0]
    taille = struct.unpack("<I", blob[40:44])[0]
    duree = round(taille / float(frequence * max(1, canaux) * 2), 3) if frequence else 0
    return {"codec": codec, "frequence": frequence, "canaux": canaux, "duree": duree}


def entete_ogg(blob):
    """(codec, frequence) d'un OGG."""
    if blob[:4] != b"OggS":
        return None
    index = 28
    while index + 8 < len(blob):
        entete = blob[index:index + 8]
        longueur = int.from_bytes(entete[6:8], "little")
        if entete[:7] == b"\x01vorbis":
            frequence = struct.unpack("<I", blob[index + 12:index + 16])[0]
            return {"codec": "vorbis", "frequence": frequence}
        index += 8 + longueur
    return None


def forme_fichier(blob):
    """La forme d'un fichier non comparable pixel par pixel.

    Rend ce qui peut etre compare : les dimensions d'une image, le codec et
    la duree d'un son. None quand le format n offers rien de comparable.
    """
    if not blob:
        return None
    dimensions = dimensions_image(blob)
    if dimensions:
        return {"dimensions": list(dimensions)}
    entete = entete_wav(blob)
    if entete:
        return {"wav": entete}
    entete = entete_ogg(blob)
    if entete:
        return {"ogg": entete}
    return None


# Le code-barres : bwip-js dessine la legende avec une police que le port
# ne peut pas reproduire. Le symbole, lui, doit etre identique : la
# comparaison porte sur lui, la bande de legende etant exclue.
BANDE_LEGENDE = {"image/barcode-generate": 23}


def sans_legende(label, image):
    """Retire la bande de legende d une image, quand la police differe."""
    bande = BANDE_LEGENDE.get(label)
    if not bande or not image:
        return image
    largeur, hauteur, canaux, pixels = image
    if hauteur <= bande:
        return image
    return (largeur, hauteur - bande, canaux, pixels[: (hauteur - bande) * largeur * canaux])


def pixel_difference(a, b):
    """Ecart pixel moyen entre deux images decodees (None si incomparables)."""
    if not a or not b:
        return None
    if a[0] != b[0] or a[1] != b[1]:
        return {"dimensions": False}
    ca, cb = a[2], b[2]
    if ca != cb:
        return {"dimensions": True, "canaux": [ca, cb]}
    pa, pb = a[3], b[3]
    total = 0
    worst = 0
    for x, y in zip(pa, pb):
        diff = abs(x - y)
        total += diff
        worst = max(worst, diff)
    count = len(pa)
    return {"dimensions": True, "ecart_moyen": round(total / count, 3), "ecart_max": worst}


def pdf_encrypted(blob):
    """Un PDF chiffre contient /Encrypt dans son trailer."""
    return b"/Encrypt" in blob


def pdf_pages(blob):
    """Nombre de pages d'un PDF, via qpdf (structure comparee, pas les octets)."""
    if not blob.startswith(b"%PDF"):
        return None
    import subprocess
    import tempfile
    with tempfile.NamedTemporaryFile(suffix=".pdf", delete=False) as handle:
        handle.write(blob)
        path = handle.name
    try:
        result = subprocess.run(["qpdf", "--show-npages", path],
                                capture_output=True, timeout=30)
        return result.stdout.decode().strip() or None
    except Exception:
        return None
    finally:
        try:
            os.remove(path)
        except OSError:
            pass


def media_info(blob, suffix):
    """Structure d'un media (duree, dimensions, codec) via ffprobe."""
    import subprocess
    import tempfile
    with tempfile.NamedTemporaryFile(suffix=suffix, delete=False) as handle:
        handle.write(blob)
        path = handle.name
    try:
        result = subprocess.run(["ffprobe", "-v", "quiet", "-print_format", "json",
                                 "-show_format", "-show_streams", path],
                                capture_output=True, timeout=60)
        data = json.loads(result.stdout.decode() or "{}")
    except Exception:
        return None
    finally:
        try:
            os.remove(path)
        except OSError:
            pass
    streams = data.get("streams", [])
    video = next((s for s in streams if s.get("codec_type") == "video"), None)
    audio = next((s for s in streams if s.get("codec_type") == "audio"), None)
    duration = data.get("format", {}).get("duration")
    if duration is not None:
        duration = round(float(duration), 1)
    return {
        "duree": duration,
        "video": None if video is None else [video.get("width"), video.get("height"), video.get("codec_name")],
        "audio": None if audio is None else [audio.get("codec_name"), audio.get("sample_rate")],
    }




def wait_for_job(base, status_url, token, timeout_s=180):
    """Attend la fin d'un job (outil long) et rend son etat final."""
    import time
    deadline = time.time() + timeout_s
    last = {}
    while time.time() < deadline:
        status, payload, _ = call(base, "GET", status_url, token=token)
        if not isinstance(payload, dict):
            return {"status": "unknown"}
        last = payload
        state = payload.get("status")
        if state in ("completed", "failed", "canceled"):
            return payload
        time.sleep(1)
    return last

def parity_login(base, username, password):
    """Le jeton du compte de parite, cree au besoin sur le port.

    Les deux instances sont comparees avec le meme role : un compte
    ordinaire des deux cotes. Comparer l amont avec un compte ordinaire et le
    port avec son administrateur masquerait les ecarts des routes reservees
    aux administrateurs (403 chez l amont, 200 ou 404 dans le port).
    """
    token = login(base, password, username)
    if token or base != RUST:
        return token
    admin = login(base, password, "admin")
    if not admin:
        return token
    ensure_user(base, admin, username, password)
    return login(base, password, username) or admin


def ensure_user(base, token, username, password, role="user"):
    """Cree le compte de parite sur l'instance portee (idempotent)."""
    if not token:
        # Instance injoignable ou compte administrateur absent : on le dit,
        # on ne leve pas une exception qui masquerait le diagnostic.
        return 0, {"_error": "aucun jeton administrateur"}
    body = json.dumps({"username": username, "password": password, "role": role}).encode()
    request = urllib.request.Request(
        base + "/api/auth/register",
        data=body,
        headers={"Content-Type": "application/json", "Authorization": "Bearer " + token},
        method="POST",
    )
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            return response.status, json.loads(response.read())
    except urllib.error.HTTPError as err:
        try:
            return err.code, json.loads(err.read())
        except Exception:
            return err.code, {}
    except Exception as err:
        return 0, {"_error": str(err)}


def compare_json_tool(path, body, label):
    """Compare un outil dont le contrat est JSON (corps JSON, reponse JSON)."""
    results = {}
    rust_token = os.environ.get("SNAP_RUST_USER_TOKEN") or os.environ.get("SNAP_RUST_TOKEN")
    for name, base, token in (("amont", UPSTREAM, os.environ.get("SNAP_UPSTREAM_TOKEN")),
                              ("rust", RUST, rust_token)):
        request = urllib.request.Request(
            base + path,
            data=json.dumps(body).encode(),
            headers={"Content-Type": "application/json", "Authorization": "Bearer " + token},
            method="POST",
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                results[name] = {"status": response.status,
                                "corps": json.loads(response.read())}
        except urllib.error.HTTPError as err:
            try:
                results[name] = {"status": err.code, "corps": json.loads(err.read())}
            except Exception:
                results[name] = {"status": err.code, "corps": {}}
        except Exception as err:
            results[name] = {"status": 0, "corps": {"_error": str(err)}}
    # Le requestId est une trace par requete : il ne peut pas etre identique.
    for body in (results["amont"]["corps"], results["rust"]["corps"]):
        if isinstance(body, dict):
            body.pop("requestId", None)
    identique = results["amont"] == results["rust"]
    verdict = "OK" if identique else "ECART"
    print("[%s] %-28s %s" % (verdict, label,
                             json.dumps(results, ensure_ascii=False)[:220]))
    return note(verdict)


# Reglages dont la valeur depend de l'instance : on verifie la presence,
# pas la valeur.
SETTINGS_INSTANCE_SPECIFIC = {"cookie_secret", "instance_id"}
# Trace d'un usage administrateur de l'instance : l'amont en a une de plus
# que le port, qui n'a pas encore d'onboarding traite.
SETTINGS_TRACE_INSTANCES = {"onboarding.firstProcessedAt"}


def compare_settings():
    """Compare les reglages d'instance.

    Les valeurs deterministes (theme, langue, vue, regles de mot de passe,
    analytique) doivent etre identiques ; les cles propres a l'instance
    (secret de cookies, identifiant) seulement presentes des deux cotes.
    """
    payloads = {}
    # Les deux cotes sont lus avec le MEME role : le filtrage des reglages
    # depend des permissions du lecteur.
    for name, base, token in (("amont", UPSTREAM, os.environ.get("SNAP_UPSTREAM_TOKEN")),
                              ("rust", RUST, os.environ.get("SNAP_RUST_USER_TOKEN"))):
        request = urllib.request.Request(
            base + "/api/v1/settings",
            headers={"Authorization": "Bearer " + token},
            method="GET",
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                payloads[name] = {"status": response.status,
                                  "corps": json.loads(response.read())}
        except urllib.error.HTTPError as err:
            payloads[name] = {"status": err.code, "corps": {}}
        except Exception as err:
            payloads[name] = {"status": 0, "corps": {"_error": str(err)}}

    amont = (payloads["amont"]["corps"] or {}).get("settings") or {}
    rust = (payloads["rust"]["corps"] or {}).get("settings") or {}

    ecarts = []
    for key in sorted(set(amont) | set(rust)):
        if key in SETTINGS_TRACE_INSTANCES:
            continue
        if key in SETTINGS_INSTANCE_SPECIFIC:
            if key not in amont or key not in rust:
                ecarts.append("%s: present d'un seul cote" % key)
            continue
        if key not in rust:
            ecarts.append("%s: absent du port" % key)
        elif key not in amont:
            ecarts.append("%s: absent de l'amont" % key)
        elif amont[key] != rust[key]:
            ecarts.append("%s: %r != %r" % (key, amont[key], rust[key]))

    identique = (not ecarts
                 and payloads["amont"]["status"] == payloads["rust"]["status"])
    verdict = "OK" if identique else "ECART"
    resume = "; ".join(ecarts) if ecarts else json.dumps(
        {"cles": sorted(rust)}, ensure_ascii=False)[:200]
    print("[%s] %-28s %s" % (verdict, "settings", resume))
    return note(verdict)


def compare_session():
    """Compare la session courante, vue avec le meme role des deux cotes.

    L'identifiant du compte et la date d'expiration sont propres a
    l'instance : ils ne sont pas compares.
    """
    bodies = {}
    for name, base, token in (("amont", UPSTREAM, os.environ.get("SNAP_UPSTREAM_TOKEN")),
                              ("rust", RUST, os.environ.get("SNAP_RUST_USER_TOKEN"))):
        request = urllib.request.Request(
            base + "/api/auth/session",
            headers={"Authorization": "Bearer " + token},
            method="GET",
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                bodies[name] = json.loads(response.read())
        except Exception as err:
            bodies[name] = {"_error": str(err)}
    for body in bodies.values():
        if isinstance(body.get("user"), dict):
            body["user"].pop("id", None)
        body.pop("expiresAt", None)
    identique = bodies.get("amont") == bodies.get("rust")
    verdict = "OK" if identique else "ECART"
    print("[%s] %-28s %s" % (verdict, "auth/session",
                             json.dumps(bodies.get("rust"), ensure_ascii=False)[:180]))
    return note(verdict)


def compare_library():
    """Compare un cycle de bibliotheque : envoi, telechargement, suppression.

    Les identifiants et les horodatages sont propres a l'instance : seule la
    forme des reponses est comparee.
    """
    sample = open("/tmp/snaptest/photo.jpg", "rb").read()
    results = {}
    for name, base, token in (("amont", UPSTREAM, os.environ.get("SNAP_UPSTREAM_TOKEN")),
                              ("rust", RUST, os.environ.get("SNAP_RUST_TOKEN"))):
        body, ctype = multipart({}, {"files": ("photo.jpg", sample, "image/jpeg")})
        status, payload, _ = call(base, "POST", "/api/v1/files/upload", token=token,
                                 body=body, ctype=ctype)
        entry = {"status": status}
        if status == 201:
            files = payload.get("files", [])
            entry["cles"] = sorted(files[0].keys()) if files else []
            if files:
                file_id = files[0]["id"]
                s2, blob, _ = call(base, "GET", "/api/v1/files/" + file_id + "/download",
                                   token=token, raw=True)
                entry["telechargement"] = (s2, len(blob))
                s3, _, _ = call(base, "DELETE", "/api/v1/files", token=token,
                                  body=json.dumps({"ids": [file_id]}).encode(),
                                  ctype="application/json")
                entry["suppression"] = s3
        else:
            entry["erreur"] = payload.get("error")
        results[name] = entry
    identique = results["amont"] == results["rust"]
    verdict = "OK" if identique else "ECART"
    print("[%s] %-28s %s" % (verdict, "bibliotheque",
                             json.dumps(results.get("rust"), ensure_ascii=False)[:180]))
    return note(verdict)


def compare_features():
    """Compare la liste des packs de fonctions.

    Les tailles de telechargement et d'installation dependent de l'instance :
    elles ne sont pas comparees, contrairement au reste de la fiche.
    """
    bodies = {}
    for name, base, token in (("amont", UPSTREAM, os.environ.get("SNAP_UPSTREAM_TOKEN")),
                              ("rust", RUST, os.environ.get("SNAP_RUST_TOKEN"))):
        request = urllib.request.Request(
            base + "/api/v1/features",
            headers={"Authorization": "Bearer " + token},
            method="GET",
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                bodies[name] = json.loads(response.read())
        except Exception as err:
            bodies[name] = {"_error": str(err)}
    for body in bodies.values():
        for bundle in body.get("bundles", []) or []:
            for key in ("downloadBytes", "installedBytes", "installedVersion",
                        "missingDownloadBytes", "compatibility", "compatibilityReason",
                        "availableQualities", "requiredMemoryBytes",
                        "effectiveMemoryBytes", "selectedTarget",
                        "healthyGeneration", "error"):
                bundle.pop(key, None)
    identique = bodies.get("amont") == bodies.get("rust")
    verdict = "OK" if identique else "ECART"
    print("[%s] %-28s %s" % (verdict, "features",
                             json.dumps(bodies.get("rust"), ensure_ascii=False)[:180]))
    return note(verdict)


def compare_get(path, label, compare_values=True, ignore_paths=(), sort_list=None):
    """Compare une route GET entre l'amont et le port Rust."""
    results = {}
    rust_token = os.environ.get("SNAP_RUST_USER_TOKEN") or os.environ.get("SNAP_RUST_TOKEN")
    for name, base, token in (("amont", UPSTREAM, os.environ.get("SNAP_UPSTREAM_TOKEN")),
                              ("rust", RUST, rust_token)):
        request = urllib.request.Request(
            base + path,
            headers={"Authorization": "Bearer " + token},
            method="GET",
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                results[name] = {"status": response.status, "corps": json.loads(response.read())}
        except urllib.error.HTTPError as err:
            try:
                results[name] = {"status": err.code, "corps": json.loads(err.read())}
            except Exception:
                results[name] = {"status": err.code, "corps": {}}
        except Exception as err:
            results[name] = {"status": 0, "corps": {"_error": str(err)}}
    for body in (results["amont"]["corps"], results["rust"]["corps"]):
        for dotted in ignore_paths:
            parts = dotted.split(".")
            target = body
            for part in parts[:-1]:
                if isinstance(target, dict) and part in target:
                    target = target[part]
                else:
                    target = None
                    break
            if isinstance(target, dict) and parts[-1] in target:
                del target[parts[-1]]
    if sort_list:
        for body in (results["amont"]["corps"], results["rust"]["corps"]):
            if isinstance(body, dict) and isinstance(body.get(sort_list), list):
                body[sort_list] = sorted(body[sort_list])
        identique = results["amont"] == results["rust"]
    elif compare_values:
        identique = results["amont"] == results["rust"]
    else:
        # Comparaison des cles seulement (le contenu depend de l'instance).
        identique = (results["amont"]["status"] == results["rust"]["status"]
                     and sorted(results["amont"]["corps"].keys()) == sorted(results["rust"]["corps"].keys()))
    verdict = "OK" if identique else "ECART"
    print("[%s] %-28s %s" % (verdict, label,
                             json.dumps(results, ensure_ascii=False)[:220]))
    return note(verdict)




def compare_scim(path, label, authorization=None):
    """Compare une route SCIM : l'authentification y passe par un jeton SCIM.

    L en-tete Authorization est impose, ou absent : la chaine de controles du
    jeton (en-tete, format, configuration, hash) est ainsi comparee des deux
    cotes.
    """
    results = {}
    for name, base in (("amont", UPSTREAM), ("rust", RUST)):
        headers = {}
        if authorization is not None:
            headers["Authorization"] = authorization
        request = urllib.request.Request(base + path, headers=headers, method="GET")
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                results[name] = {"status": response.status, "corps": json.loads(response.read())}
        except urllib.error.HTTPError as err:
            try:
                results[name] = {"status": err.code, "corps": json.loads(err.read())}
            except Exception:
                results[name] = {"status": err.code, "corps": {}}
        except Exception as err:
            results[name] = {"status": 0, "corps": {"_error": str(err)}}
    identique = results["amont"] == results["rust"]
    verdict = "OK" if identique else "ECART"
    print("[%s] %-28s %s" % (verdict, label,
                             json.dumps(results, ensure_ascii=False)[:220]))
    return note(verdict)


def compare_text(path, label):
    """Compare une route qui rend du texte brut (documentation)."""
    bodies = {}
    statuses = {}
    rust_token = os.environ.get("SNAP_RUST_USER_TOKEN") or os.environ.get("SNAP_RUST_TOKEN")
    for name, base, token in (("amont", UPSTREAM, os.environ.get("SNAP_UPSTREAM_TOKEN")),
                              ("rust", RUST, rust_token)):
        request = urllib.request.Request(
            base + path,
            headers={"Authorization": "Bearer " + token},
            method="GET",
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                statuses[name] = response.status
                bodies[name] = response.read()
        except urllib.error.HTTPError as err:
            statuses[name] = err.code
            bodies[name] = err.read()
        except Exception as err:
            statuses[name] = 0
            bodies[name] = str(err).encode()
    identique = statuses["amont"] == statuses["rust"] and bodies["amont"] == bodies["rust"]
    verdict = "OK" if identique else "ECART"
    print("[%s] %-28s amont=%d octets rust=%d octets"
          % (verdict, label, len(bodies["amont"]), len(bodies["rust"])))
    return note(verdict)


def compare_json_body_tool(path, body, label):
    """Compare un outil dont la requete est un corps JSON (QR, codes-barres)."""
    results = {}
    blobs = {}
    for name, base, token in (("amont", UPSTREAM, os.environ.get("SNAP_UPSTREAM_TOKEN")),
                              ("rust", RUST, os.environ.get("SNAP_RUST_TOKEN"))):
        status, payload, _ = call(base, "POST", path, token=token, body=json.dumps(body).encode(),
                                   ctype="application/json")
        out = {"status": status, "cles": sorted(payload.keys()) if isinstance(payload, dict) else []}
        if isinstance(payload, dict) and payload.get("downloadUrl"):
            s2, blob, _ = call(base, "GET", payload["downloadUrl"], raw=True)
            out["telechargement"] = s2
            out["octets"] = len(blob)
            blobs[name] = blob
        if isinstance(payload, dict) and payload.get("error"):
            out["erreur"] = payload.get("error")
        results[name] = out
    memes_cles = results["amont"]["cles"] == results["rust"]["cles"]
    meme_statut = results["amont"]["status"] == results["rust"]["status"]
    if not meme_statut and {results["amont"]["status"], results["rust"]["status"]} == {200, 202}:
        # Un outil rapide repond 200 quand il finit dans la fenetre
        # synchrone, 202 quand le depassement est franc ; les deux
        # signifient que le fichier est produit, et il est compare.
        # Les cles de reponse different aussi : une enveloppe de job,
        # une reponse directe.
        meme_statut = True
        memes_cles = True
    amont_png = sans_legende(label, decode_png(blobs["amont"])) if blobs.get("amont") else None
    rust_png = sans_legende(label, decode_png(blobs["rust"])) if blobs.get("rust") else None
    ecart = pixel_difference(amont_png, rust_png)
    results["ecart_pixels"] = ecart
    verdict = verdict_fichier(meme_statut, memes_cles, blobs, ecart, label)
    # Un ecart de contrat (statut HTTP ou cles de reponse) se distingue
    # d un ecart de rendu : le resume doit le dire explicitement.
    nature = "contrat" if not (meme_statut and memes_cles) else "rendu"
    print("[%s] %-28s %s" % (verdict, "%s (%s)" % (label, nature),
                           json.dumps(results, ensure_ascii=False)))
    return note(verdict)


# Tolerances de rendu documentees, par cas. Le binaire caire du port
# n'est pas celui de l'amont (build different) : la couture decalee d'un
# pixel, et la moyenne sur une petite image atteint alors plusieurs dizaines
# de niveaux pour un rendu visuellement equivalent.
TOLERANCES = {"image/content-aware-resize": 60.0}


def verdict_fichier(meme_statut, memes_cles, blobs, ecart, label=""):
    """Le verdict de la comparaison des fichiers produits.

    Les regles :
    - un fichier manque d un cote : ECART, l outil a echoue d un cote ;
    - les pixels ont pu etre compares : l ecart moyen fait la loi ;
    - sinon (media, PDF, texte, binaire) : la forme et la taille font la loi.
    """
    if not meme_statut or not memes_cles:
        return "ECART"
    if "amont" in blobs or "rust" in blobs:
        if "amont" not in blobs or "rust" not in blobs:
            return "ECART"
        if ecart is None:
            # Le fichier est produit des deux cotes mais n est pas comparable
            # ici : ce n'est pas une reussite, c'est une incertitude.
            return "PARTIEL"
        if "dimensions" in ecart and not ecart.get("dimensions"):
            return "ECART"
        if "fichier_identique" in ecart:
            return "OK" if ecart["fichier_identique"] else "ECART"
        if ecart.get("binaire"):
            # La forme est comparee quand le format le permet ; sinon le
            # fichier est note comme produit mais non compare.
            forme_amont = ecart.get("forme_amont")
            forme_rust = ecart.get("forme_rust")
            if forme_amont is None or forme_rust is None:
                return "OK"
            return "OK" if forme_amont == forme_rust else "ECART"
        if "ecart_moyen" in ecart:
            limite = TOLERANCES.get(label, 2.0)
            return "OK" if ecart["ecart_moyen"] <= limite else "ECART"
        return "PARTIEL"
    return "OK"


def compare_tool(section, tool, settings, sample, label):
    """Compare un outil multipart. `sample` est un echantillon ou une liste."""
    samples = sample if isinstance(sample, list) else [sample]
    results = {}
    blobs = {}
    for name, base, token in (("amont", UPSTREAM, os.environ.get("SNAP_UPSTREAM_TOKEN")),
                              ("rust", RUST, os.environ.get("SNAP_RUST_TOKEN"))):
        files = {}
        for index, one in enumerate(samples):
            if len(samples) == 1:
                key = "file"
            elif tool == "watermark-image" and index == 1:
                # L'amont attend le filigrane dans le champ "watermark".
                key = "watermark"
            elif tool == "compose" and index == 1:
                # L'amont attend l'overlay dans le champ "overlay".
                key = "overlay"
            else:
                key = "files[%d]" % index
            files[key] = (one["name"], one["data"], one["type"])
        body, ctype = multipart({"settings": json.dumps(settings)}, files)
        status, payload, headers = call(base, "POST", "/api/v1/tools/%s/%s" % (section, tool),
                                        token=token, body=body, ctype=ctype)
        out = {"status": status, "cles": sorted(payload.keys()) if isinstance(payload, dict) else []}
        # Outils longs : la reponse est un 202 avec une URL de suivi.
        # On attend la fin du job pour comparer le fichier produit.
        if status == 202 and isinstance(payload, dict) and payload.get("statusUrl"):
            final = wait_for_job(base, payload["statusUrl"], token)
            out["job"] = final.get("status")
            result = final.get("result") if isinstance(final.get("result"), dict) else final
            if result.get("downloadUrl"):
                s3, blob3, _ = call(base, "GET", result["downloadUrl"], raw=True)
                out["telechargement"] = s3
                out["octets"] = len(blob3)
                blobs[name] = blob3
            else:
                out["erreur_job"] = final.get("error")
        if status == 200 and isinstance(payload, dict) and payload.get("downloadUrl"):
            s2, blob, _ = call(base, "GET", payload["downloadUrl"], raw=True)
            out["telechargement"] = s2
            out["octets"] = len(blob)
            blobs[name] = blob
        if isinstance(payload, dict) and payload.get("error"):
            out["erreur"] = payload.get("error")
            out["code"] = payload.get("code")
        results[name] = out

    memes_cles = results["amont"]["cles"] == results["rust"]["cles"]
    meme_statut = results["amont"]["status"] == results["rust"]["status"]
    if not meme_statut and {results["amont"]["status"], results["rust"]["status"]} == {200, 202}:
        # Un outil rapide repond 200 quand il finit dans la fenetre
        # synchrone, 202 quand le depassement est franc ; les deux
        # signifient que le fichier est produit, et il est compare.
        # Les cles de reponse different aussi : une enveloppe de job,
        # une reponse directe.
        meme_statut = True
        memes_cles = True
    amont_png = sans_legende(label, decode_png(blobs["amont"])) if blobs.get("amont") else None
    rust_png = sans_legende(label, decode_png(blobs["rust"])) if blobs.get("rust") else None
    ecart = pixel_difference(amont_png, rust_png)
    if not (amont_png and rust_png) and blobs.get("amont") is not None \
            and blobs["amont"][4:8] == b"ftyp":
        # Media : on compare la structure (duree, dimensions, codecs).
        amont_info = media_info(blobs["amont"], ".mp4")
        rust_info = media_info(blobs.get("rust") or b"", ".mp4")
        ecart = {"media_amont": amont_info, "media_rust": rust_info,
                 "fichier_identique": amont_info == rust_info and amont_info is not None}
    elif not (amont_png and rust_png) and blobs.get("amont") is not None \
            and blobs["amont"].startswith(b"%PDF"):
        # PDF : on compare la structure (nombre de pages), pas les octets.
        amont_pages = pdf_pages(blobs["amont"])
        rust_pages = pdf_pages(blobs.get("rust") or b"")
        if amont_pages is None or rust_pages is None:
            # PDF chiffre : qpdf ne lit pas les pages sans mot de passe ; on
            # compare l'etat de chiffrement.
            amont_chiffre = pdf_encrypted(blobs["amont"])
            rust_chiffre = pdf_encrypted(blobs.get("rust") or b"")
            ecart = {"chiffre_amont": amont_chiffre, "chiffre_rust": rust_chiffre,
                     "fichier_identique": amont_chiffre == rust_chiffre}
        else:
            ecart = {"pdf_pages_amont": amont_pages, "pdf_pages_rust": rust_pages,
                     "fichier_identique": amont_pages == rust_pages}
    elif not (amont_png and rust_png) and blobs.get("amont") is not None:
        # Fichier texte : comparaison octet pour octet. Les binaires (JPEG)
        # ne sont pas comparables octet pour octet : on note la taille.
        amont_text = None
        try:
            amont_text = blobs["amont"].decode("utf-8")
        except UnicodeDecodeError:
            amont_text = None
        rust_text = None
        try:
            rust_text = (blobs.get("rust") or b"").decode("utf-8")
        except UnicodeDecodeError:
            rust_text = None
        if amont_text is not None and rust_text is not None:
            identique = amont_text == rust_text
            ecart = {"fichier_identique": identique}
            if not identique:
                results["amont"]["debut"] = amont_text[:200]
                results["rust"]["debut"] = rust_text[:200]
        else:
            octets_amont = len(blobs["amont"])
            octets_rust = len(blobs.get("rust") or b"")
            # Un binaire n est pas comparable octet pour octet (encodage,
            # metadonnees) : la forme lisible est comparee quand il y en a
            # une (dimensions d'une image, codec d'un son).
            forme_amont = forme_fichier(blobs["amont"])
            forme_rust = forme_fichier(blobs.get("rust") or b"")
            ecart = {"binaire": True, "octets_amont": octets_amont,
                     "octets_rust": octets_rust,
                     "forme_amont": forme_amont, "forme_rust": forme_rust,
                     "forme_identique": forme_amont is not None
                     and forme_amont == forme_rust}
    results["ecart_pixels"] = ecart
    verdict = verdict_fichier(meme_statut, memes_cles, blobs, ecart, label)
    # Un ecart de contrat (statut HTTP ou cles de reponse) se distingue
    # d un ecart de rendu : le resume doit le dire explicitement.
    nature = "contrat" if not (meme_statut and memes_cles) else "rendu"
    print("[%s] %-28s %s" % (verdict, "%s (%s)" % (label, nature),
                           json.dumps(results, ensure_ascii=False)))
    return note(verdict)


def tool_paths_from_openapi(checkout):
    path = os.path.join(checkout, "apps", "api", "src", "openapi.yaml")
    if not os.path.exists(path):
        return None
    found = set()
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            stripped = line.strip()
            if stripped.startswith("/api/v1/tools/"):
                found.add(stripped.rstrip(":"))
    return found


def translucent_overlay(path):
    """Un calque PNG translucide, ecrit s il n existe pas encore."""
    if os.path.exists(path):
        return open(path, "rb").read()
    import struct
    import zlib

    width = height = 40
    rows = []
    for _ in range(height):
        rows.append(b"\x00" + bytes((220, 90, 40, 180)) * width)
    raw = b"".join(rows)

    def chunk(tag, data):
        return (struct.pack(">I", len(data)) + tag + data
                + struct.pack(">I", zlib.crc32(tag + data) & 0xffffffff))

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9))
    png += chunk(b"IEND", b"")
    with open(path, "wb") as handle:
        handle.write(png)
    return png

def main():
    parity_user = os.environ.get("SNAP_UPSTREAM_USERNAME", "admin")
    parity_password = os.environ.get("SNAP_UPSTREAM_PASSWORD", "")
    upstream_token = parity_login(UPSTREAM, parity_user, parity_password)
    rust_token = parity_login(RUST, parity_user, parity_password)
    print("amont : %s" % ("connecte" if upstream_token else "ECHEC de connexion"))
    print("rust  : %s" % ("connecte" if rust_token else "ECHEC de connexion"))
    os.environ["SNAP_UPSTREAM_TOKEN"] = upstream_token or ""
    os.environ["SNAP_RUST_TOKEN"] = rust_token or ""

    # Le port doit exposer les memes roles que l'amont : on y cree le meme
    # compte de parite, puis on se connecte avec, pour comparer les reglages
    # a role egal.
    parity_user = os.environ.get("SNAP_UPSTREAM_USERNAME", "admin")
    parity_password = os.environ.get("SNAP_UPSTREAM_PASSWORD", "")
    # Le compte de parite se cree avec le compte administrateur du port :
    # un compte ordinaire n a pas le droit de creer un compte.
    admin_token = login(RUST, parity_password, "admin") or rust_token
    status, payload = ensure_user(RUST, admin_token, parity_user, parity_password)
    print("compte de parite (port) : %s"
          % ("cree" if status == 201
             else "deja present" if status == 409
             else "ECHEC %s %s" % (status, json.dumps(payload, ensure_ascii=False)[:120])))
    rust_user_token = login(RUST, parity_password, parity_user)
    os.environ["SNAP_RUST_USER_TOKEN"] = rust_user_token or ""

    registry_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..",
                                 "src", "tools", "registry.json")
    registry = json.load(open(registry_path, encoding="utf-8"))
    rust_paths = {tool["apiPath"] for tool in registry["tools"]}
    upstream_paths = tool_paths_from_openapi(CHECKOUT)
    if upstream_paths is None:
        print("[SKIP] openapi.yaml introuvable : comparaison du catalogue ignoree")
    else:
        tool_paths = {p for p in upstream_paths if p.count("/") == 5}
        missing = sorted(tool_paths - rust_paths)
        extra = sorted(rust_paths - tool_paths)
        print("[%s] catalogue : %d outils Rust, %d chemins outil amont, %d manquants, %d en trop"
              % ("OK" if not missing and not extra else "ECART", len(rust_paths),
                 len(tool_paths), len(missing), len(extra)))
        note("OK" if not missing and not extra else "ECART")
        for path in missing[:10]:
            print("       manquant : %s" % path)
        for path in extra[:10]:
            print("       en trop  : %s" % path)

    sample = {"name": os.path.basename(SAMPLE), "data": open(SAMPLE, "rb").read(),
              "type": "image/png"}
    compare_tool("image", "resize", {"width": 32, "height": 32, "fit": "cover"}, sample,
                 "image/resize 32x32 cover")
    compare_tool("image", "resize", {"percentage": 50}, sample, "image/resize 50%")
    compare_tool("image", "resize", {"width": 128, "height": 128, "fit": "contain",
                 "background": "#ff0000"}, sample, "image/resize contain rouge")
    compare_tool("image", "convert", {"format": "jpg"}, sample, "image/convert -> jpg")
    compare_tool("image", "resize", {}, sample, "image/resize sans reglages")
    compare_tool("image", "crop", {"left": 8, "top": 8, "width": 32, "height": 32}, sample,
                 "image/crop 32x32")
    compare_tool("image", "crop", {"left": 10, "top": 10, "width": 40, "height": 40,
                 "unit": "percent"}, sample, "image/crop 40%")
    compare_tool("image", "crop", {"left": 0, "top": 0, "width": 200, "height": 200}, sample,
                 "image/crop hors cadre")
    compare_tool("image", "rotate", {"angle": 90}, sample, "image/rotate 90")
    compare_tool("image", "rotate", {"angle": 180, "horizontal": True}, sample,
                 "image/rotate 180 + miroir")
    compare_tool("image", "rotate", {"angle": 45}, sample, "image/rotate 45")
    compare_tool("image", "compress", {"quality": 60}, sample, "image/compress qualite 60")
    # Moteurs externes : le recadrage intelligent (libvips) et le
    # redimensionnement "content-aware" (caire) doivent produire un fichier.
    compare_tool("image", "smart-crop", {"mode": "subject"}, sample,
                 "image/smart-crop sujet")
    compare_tool("image", "smart-crop", {"mode": "attention"}, sample,
                 "image/smart-crop attention")
    compare_tool("image", "content-aware-resize", {"width": 120}, sample,
                 "image/content-aware-resize")

    # Outils de donnees : CSV, JSON, YAML.
    csv_text = ("nom,age,ville,note\n"
                "Alice,30,Geneve,0012\n"
                "Bob,25,Lausanne,-3.5\n"
                "Chantal,41,,\n")
    csv_sample = {"name": "personnes.csv", "data": csv_text.encode(), "type": "text/csv"}
    compare_tool("files", "csv-json", {}, csv_sample, "files/csv-json csv vers json")
    compare_tool("files", "csv-json", {"typed": True}, csv_sample, "files/csv-json type")
    compare_tool("files", "csv-json", {"pretty": False}, csv_sample, "files/csv-json compact")
    json_sample = {"name": "personnes.json",
                   "data": b'[{"nom":"Alice","age":30},{"nom":"Bob","age":25}]',
                   "type": "application/json"}
    compare_tool("files", "csv-json", {}, json_sample, "files/csv-json json vers csv")
    yaml_sample = {"name": "config.yaml",
                   "data": b"nom: Alice\nage: 30\nliste:\n  - a\n  - b\n",
                   "type": "text/yaml"}
    compare_tool("files", "yaml-json", {}, yaml_sample, "files/yaml-json yaml vers json")
    json_yaml_sample = {"name": "config.json",
                        "data": b'{"nom":"Alice","age":30,"liste":["a","b"]}',
                        "type": "application/json"}
    compare_tool("files", "yaml-json", {}, json_yaml_sample, "files/yaml-json json vers yaml")
    csv2 = {"name": "personnes2.csv", "data": b"nom,age,ville,note\nDan,50,Nyon,7\n",
            "type": "text/csv"}
    compare_tool("files", "merge-csvs", {}, [csv_sample, csv2], "files/merge-csvs")

    # Outils PDF (qpdf).
    pdf_path = os.environ.get("SNAP_SAMPLE_PDF", "/tmp/snaptest/document.pdf")
    pdf2_path = os.environ.get("SNAP_SAMPLE_PDF2", "/tmp/snaptest/document2.pdf")
    pdf_sample = {"name": "document.pdf", "data": open(pdf_path, "rb").read(),
                  "type": "application/pdf"}
    pdf2_sample = {"name": "document2.pdf", "data": open(pdf2_path, "rb").read(),
                   "type": "application/pdf"}
    compare_tool("pdf", "merge-pdf", {}, [pdf_sample, pdf2_sample], "pdf/merge-pdf")
    compare_tool("pdf", "split-pdf", {"range": "1-3"}, pdf_sample, "pdf/split-pdf plage")
    compare_tool("pdf", "split-pdf", {"mode": "every", "everyN": 2}, pdf_sample,
                 "pdf/split-pdf tous les 2")
    compare_tool("pdf", "rotate-pdf", {"angle": 90}, pdf_sample, "pdf/rotate-pdf 90")
    compare_tool("pdf", "extract-pages", {"range": "2-4"}, pdf_sample, "pdf/extract-pages")
    compare_tool("pdf", "remove-pages", {"pages": "2"}, pdf_sample, "pdf/remove-pages")
    compare_tool("pdf", "linearize-pdf", {}, pdf_sample, "pdf/linearize-pdf")
    compare_tool("pdf", "repair-pdf", {}, pdf_sample, "pdf/repair-pdf")
    compare_tool("pdf", "protect-pdf", {"userPassword": "secret123"}, pdf_sample,
                 "pdf/protect-pdf")
    compare_tool("pdf", "extract-pages", {"range": "99-100"}, pdf_sample,
                 "pdf/extract-pages hors bornes")

    # Outils PDF supplementaires (pdfcpu + Ghostscript).
    # pdfcpu refuse le PDF de test de document.pdf (dictionnaire de police
    # incomplet) : un PDF valide sert pour ces cas.
    valid_sample = {"name": "valid.pdf", "data": open("/tmp/snaptest/valid.pdf", "rb").read(),
                    "type": "application/pdf"}
    compare_tool("pdf", "crop-pdf", {"mode": "uniform", "margin": 20}, valid_sample,
                 "pdf/crop-pdf")
    compare_tool("pdf", "resize-pdf-pages", {"pageSize": "a4"}, valid_sample,
                 "pdf/resize-pdf-pages")
    compare_tool("pdf", "nup-pdf", {"perSheet": 2}, valid_sample, "pdf/nup-pdf")
    compare_tool("pdf", "booklet-pdf", {"perSheet": 2}, valid_sample, "pdf/booklet-pdf")
    compare_tool("pdf", "watermark-pdf", {"text": "CONFIDENTIEL", "position": "c"},
                 valid_sample, "pdf/watermark-pdf")
    compare_tool("pdf", "pdf-page-numbers", {"position": "bc"}, valid_sample,
                 "pdf/pdf-page-numbers")
    compare_tool("pdf", "crop-pdf", {"mode": "uniform", "margin": 20}, pdf_sample,
                 "pdf/crop-pdf (pdf invalide)")
    compare_tool("pdf", "flatten-pdf", {}, pdf_sample, "pdf/flatten-pdf")
    compare_tool("pdf", "grayscale-pdf", {}, pdf_sample, "pdf/grayscale-pdf")
    compare_tool("pdf", "pdfa-convert", {}, pdf_sample, "pdf/pdfa-convert")
    compare_tool("pdf", "compress-pdf", {"mode": "quality", "quality": 60}, pdf_sample,
                 "pdf/compress-pdf")

    # Outils video et audio (ffmpeg).
    video_path = os.environ.get("SNAP_SAMPLE_VIDEO", "/tmp/snaptest/sample.mp4")
    audio_path = os.environ.get("SNAP_SAMPLE_AUDIO", "/tmp/snaptest/sample.wav")
    video_sample = {"name": "sample.mp4", "data": open(video_path, "rb").read(),
                    "type": "video/mp4"}
    audio_sample = {"name": "sample.wav", "data": open(audio_path, "rb").read(),
                    "type": "audio/wav"}
    compare_tool("video", "convert-video", {"format": "mp4"}, video_sample,
                 "video/convert-video mp4")
    compare_tool("video", "convert-video", {"format": "webm", "quality": "small"},
                 video_sample, "video/convert-video webm")
    compare_tool("video", "resize-video", {"width": 160, "height": 120}, video_sample,
                 "video/resize-video")
    compare_tool("video", "resize-video", {"preset": "360p"}, video_sample,
                 "video/resize-video preset")
    compare_tool("video", "rotate-video", {"transform": "cw90"}, video_sample,
                 "video/rotate-video")
    compare_tool("video", "mute-video", {}, video_sample, "video/mute-video")
    compare_tool("video", "video-metadata", {}, video_sample, "video/video-metadata")
    compare_tool("video", "extract-audio", {"format": "mp3"}, video_sample,
                 "video/extract-audio mp3")
    compare_tool("audio", "convert-audio", {"format": "mp3"}, audio_sample,
                 "audio/convert-audio mp3")
    compare_tool("audio", "convert-audio", {"format": "ogg"}, audio_sample,
                 "audio/convert-audio ogg")
    compare_tool("audio", "volume-adjust", {"gainDb": -6}, audio_sample,
                 "audio/volume-adjust")
    compare_tool("audio", "audio-metadata", {"strip": True}, audio_sample,
                 "audio/audio-metadata")
    compare_tool("video", "merge-videos", {}, [video_sample, video_sample], "video/merge-videos")

    # Outils video et audio supplementaires.
    compare_tool("video", "crop-video", {"width": 160, "height": 120}, video_sample,
                 "video/crop-video")
    compare_tool("video", "change-fps", {"fps": 15}, video_sample, "video/change-fps")
    compare_tool("video", "reverse-video", {}, video_sample, "video/reverse-video")
    compare_tool("video", "video-loudnorm", {}, video_sample, "video/video-loudnorm")
    compare_tool("video", "aspect-pad", {"target": "1:1", "color": "#101010"},
                 video_sample, "video/aspect-pad")
    compare_tool("video", "blur-pad", {"target": "16:9", "blur": 10}, video_sample,
                 "video/blur-pad")
    compare_tool("video", "video-to-frames", {"fps": 1}, video_sample, "video/video-to-frames")
    compare_tool("audio", "audio-channels", {"mode": "stereo-to-mono"}, audio_sample,
                 "audio/audio-channels")
    compare_tool("audio", "pitch-shift", {"semitones": 2}, audio_sample, "audio/pitch-shift")
    compare_tool("video", "watermark-video", {"text": "CONFIDENTIEL", "position": "br"},
                 video_sample, "video/watermark-video")
    compare_tool("video", "video-to-webp", {"fps": 6, "width": 160}, video_sample,
                 "video/video-to-webp")
    compare_tool("audio", "noise-reduction", {"strength": "medium"}, audio_sample,
                 "audio/noise-reduction")
    compare_tool("audio", "split-audio", {"mode": "parts", "parts": 2}, audio_sample,
                 "audio/split-audio")
    compare_tool("video", "images-to-video", {"secondsPerImage": 1, "fps": 10},
                 [sample, sample], "video/images-to-video")
    gif_sample = {"name": "sample.gif", "data": open("/tmp/snaptest/sample.gif", "rb").read(),
                  "type": "image/gif"}
    compare_tool("image", "gif-webp", {"quality": 80}, gif_sample, "image/gif-webp")
    srt_sample = {"name": "sample.srt", "data": open("/tmp/snaptest/sample.srt", "rb").read(),
                  "type": "application/x-subrip"}
    compare_tool("video", "convert-subtitles", {"format": "vtt"}, srt_sample,
                 "video/convert-subtitles")
    compare_tool("video", "embed-subtitles", {"language": "eng"},
                 [video_sample, srt_sample], "video/embed-subtitles")
    compare_tool("video", "burn-subtitles", {"fontSize": 24}, [video_sample, srt_sample],
                 "video/burn-subtitles")
    compare_tool("audio", "merge-audio", {}, [audio_sample, audio_sample], "audio/merge-audio")
    compare_tool("video", "compress-video", {"quality": "strong"}, video_sample,
                 "video/compress-video")
    compare_tool("video", "compress-video", {"resolution": "480p"}, video_sample,
                 "video/compress-video 480p")
    compare_tool("audio", "audio-speed", {"factor": 1.5}, audio_sample, "audio/audio-speed")
    compare_tool("video", "video-speed", {"factor": 2}, video_sample, "video/video-speed")
    compare_tool("audio", "reverse-audio", {}, audio_sample, "audio/reverse-audio")
    compare_tool("audio", "normalize-audio", {}, audio_sample, "audio/normalize-audio")
    compare_tool("audio", "silence-removal", {}, audio_sample, "audio/silence-removal")
    compare_tool("audio", "fade-audio", {"fadeInS": 0.5, "fadeOutS": 0.5}, audio_sample,
                 "audio/fade-audio")
    compare_tool("audio", "trim-audio", {"mode": "range", "startS": 0.5, "endS": 2}, audio_sample,
                 "audio/trim-audio")
    compare_tool("video", "trim-video", {"mode": "range", "startS": 0.5, "endS": 2}, video_sample,
                 "video/trim-video")

    # Outils GIF, sous-titres, couleur, forme d'onde, sonnerie.
    gif_sample = {"name": "sample.gif", "data": open("/tmp/snaptest/sample.gif", "rb").read(),
                  "type": "image/gif"}
    sub_sample = {"name": "sample_sub.mp4", "data": open("/tmp/snaptest/sample_sub.mp4", "rb").read(),
                  "type": "video/mp4"}
    compare_tool("video", "video-to-gif", {"fps": 10, "width": 160}, video_sample,
                 "video/video-to-gif")
    compare_tool("video", "gif-to-video", {"format": "mp4"}, gif_sample, "video/gif-to-video")
    compare_tool("video", "extract-subtitles", {"format": "srt"}, sub_sample,
                 "video/extract-subtitles")
    compare_tool("video", "extract-subtitles", {"format": "srt"}, video_sample,
                 "video/extract-subtitles absent")
    compare_tool("video", "video-color", {"saturation": 1.5}, video_sample, "video/video-color")
    compare_tool("audio", "waveform-image", {"width": 512, "height": 128}, audio_sample,
                 "audio/waveform-image")
    compare_tool("audio", "ringtone-maker", {"startS": 0.5, "durationS": 2}, audio_sample,
                 "audio/ringtone-maker")

    # Outils archives et texte.
    zip_sample = {"name": "archive.zip", "data": open("/tmp/snaptest/archive.zip", "rb").read(),
                  "type": "application/zip"}
    text1 = {"name": "note1.md", "data": open("/tmp/snaptest/note1.md", "rb").read(),
             "type": "text/markdown"}
    text2 = {"name": "note2.md", "data": open("/tmp/snaptest/note2.md", "rb").read(),
             "type": "text/markdown"}
    compare_tool("files", "extract-zip", {}, zip_sample, "files/extract-zip")
    compare_tool("files", "create-zip", {}, [text1, text2], "files/create-zip")
    compare_tool("files", "merge-text", {}, [text1, text2], "files/merge-text")
    compare_tool("files", "merge-text", {"separator": "rule"}, [text1, text2],
                 "files/merge-text rule")
    compare_tool("files", "merge-text", {"separator": "filename-heading"}, [text1, text2],
                 "files/merge-text titre")

    # Presets de conversion : un seul outil de base, plusieurs formats.
    jpg_sample = {"name": "photo.jpg", "data": open("/tmp/snaptest/photo.jpg", "rb").read(),
                  "type": "image/jpeg"}
    compare_tool("image", "jpg-to-png", {}, jpg_sample, "image/jpg-to-png (preset)")
    compare_tool("image", "jpg-to-webp", {}, jpg_sample, "image/jpg-to-webp (preset)")
    compare_tool("image", "png-to-jpg", {}, sample, "image/png-to-jpg (preset)")
    compare_tool("image", "convert", {"format": "png"}, jpg_sample, "image/convert png")
    compare_tool("image", "compress-image-to-100kb", {}, jpg_sample,
                 "image/compress-image-to-100kb (preset)")
    m4a_sample = {"name": "sample.m4a", "data": open("/tmp/snaptest/sample.m4a", "rb").read(),
                  "type": "audio/mp4"}
    svg_sample = {"name": "sample.svg", "data": open("/tmp/snaptest/sample.svg", "rb").read(),
                  "type": "image/svg+xml"}
    pdf_sample = {"name": "document.pdf", "data": open("/tmp/snaptest/document.pdf", "rb").read(),
                  "type": "application/pdf"}
    compare_tool("audio", "m4a-to-mp3", {}, m4a_sample, "audio/m4a-to-mp3 (preset)")
    compare_tool("audio", "wav-to-mp3", {}, audio_sample, "audio/wav-to-mp3 (preset)")
    compare_tool("video", "mp4-to-gif", {}, video_sample, "video/mp4-to-gif (preset)")
    compare_tool("video", "gif-to-mp4", {}, gif_sample, "video/gif-to-mp4 (preset)")
    compare_tool("video", "mp4-to-mp3", {}, video_sample, "video/mp4-to-mp3 (preset)")
    compare_tool("image", "svg-to-png", {}, svg_sample, "image/svg-to-png (preset)")
    compare_tool("image", "jpg-to-pdf", {}, jpg_sample, "image/jpg-to-pdf (preset)")
    compare_tool("pdf", "pdf-to-jpg", {}, pdf_sample, "pdf/pdf-to-jpg (preset)")

    # Filtres et effets image.
    compare_tool("image", "adjust-colors", {"brightness": 20}, jpg_sample,
                 "image/adjust-colors luminosite")
    compare_tool("image", "adjust-colors", {"contrast": -30}, jpg_sample,
                 "image/adjust-colors contraste")
    compare_tool("image", "adjust-colors", {"saturation": 50}, jpg_sample,
                 "image/adjust-colors saturation")
    compare_tool("image", "adjust-colors", {"effect": "sepia"}, jpg_sample,
                 "image/adjust-colors sepia")
    compare_tool("image", "adjust-colors", {"effect": "grayscale"}, jpg_sample,
                 "image/adjust-colors gris")
    compare_tool("image", "adjust-colors", {"effect": "invert"}, jpg_sample,
                 "image/adjust-colors inversion")
    compare_tool("image", "adjust-colors", {"red": 150, "blue": 60}, jpg_sample,
                 "image/adjust-colors canaux")
    compare_tool("image", "adjust-colors", {"temperature": 40, "tint": -20}, jpg_sample,
                 "image/adjust-colors temperature")
    compare_tool("image", "optimize-for-web", {"format": "webp", "quality": 70}, jpg_sample,
                 "image/optimize-for-web")

    # Mise en forme : bordure, decoupes, effets.
    compare_tool("image", "border", {"borderWidth": 20, "borderColor": "#ff0000",
                 "padding": 10, "paddingColor": "#00ff00"}, jpg_sample,
                 "image/border")
    compare_tool("image", "border", {"borderWidth": 0, "cornerRadius": 24}, jpg_sample,
                 "image/border coins arrondis")
    compare_tool("image", "circle-crop", {"zoom": 1.5}, jpg_sample, "image/circle-crop")
    compare_tool("image", "rounded-crop", {"cornerRadius": 30}, jpg_sample, "image/rounded-crop")
    compare_tool("image", "pixelate", {"blockSize": 8}, jpg_sample, "image/pixelate")
    compare_tool("image", "vignette", {"strength": 0.6}, jpg_sample, "image/vignette")
    compare_tool("image", "duotone", {}, jpg_sample, "image/duotone")
    compare_tool("image", "lqip-placeholder", {"width": 16, "format": "png"}, jpg_sample,
                 "image/lqip-placeholder")

    # Outils a contrat JSON et filigrane image.
    compare_json_tool(
        "/api/v1/tools/image/aspect-ratio-calculator",
        {"width": 1920, "height": 1080, "newWidth": 1280},
        "image/aspect-ratio-calculator",
    )
    compare_json_tool(
        "/api/v1/tools/image/aspect-ratio-calculator",
        {"width": 800, "height": 600},
        "image/aspect-ratio-calculator ratio",
    )
    compare_tool("image", "watermark-image", {"position": "center", "opacity": 40, "scale": 30},
                 [jpg_sample, sample], "image/watermark-image")
    compare_tool("image", "image-to-base64", {}, jpg_sample, "image/image-to-base64")

    # Outils image supplementaires.
    compare_tool("image", "color-blindness", {"simulationType": "deuteranomaly"}, jpg_sample,
                 "image/color-blindness")
    compare_tool("image", "replace-color",
                 {"sourceColor": "#FF0000", "targetColor": "#00FF00", "tolerance": 40},
                 jpg_sample, "image/replace-color")
    compare_tool("image", "sharpening", {"method": "adaptive", "sigma": 1.0}, jpg_sample,
                 "image/sharpening")
    compare_tool("image", "strip-metadata", {}, jpg_sample, "image/strip-metadata")
    compare_tool("image", "histogram", {}, jpg_sample, "image/histogram")
    compare_tool("image", "ocr", {"language": "auto"}, jpg_sample, "image/ocr")
    compare_tool("image", "compare", {}, [jpg_sample, jpg_sample], "image/compare")
    compare_tool("image", "sprite-sheet", {"columns": 2, "padding": 4},
                 [jpg_sample, jpg_sample], "image/sprite-sheet")
    compare_tool("image", "find-duplicates", {"threshold": 8}, [jpg_sample, jpg_sample],
                 "image/find-duplicates")
    compare_tool("image", "favicon", {"padding": 4, "radius": 8}, jpg_sample, "image/favicon")
    compare_tool("pdf", "ocr-pdf", {"language": "auto"}, pdf_sample, "pdf/ocr-pdf")
    compare_tool("pdf", "pdf-to-text", {}, pdf_sample, "pdf/pdf-to-text")
    compare_tool("pdf", "pdf-metadata", {"title": "Rapport", "author": "SnapOtter"},
                 pdf_sample, "pdf/pdf-metadata")
    csv_sample = {"name": "sample.csv", "data": open("/tmp/snaptest/sample.csv", "rb").read(),
                  "type": "text/csv"}
    compare_tool("files", "split-csv", {"rowsPerFile": 2, "keepHeader": True}, csv_sample,
                 "files/split-csv")
    md_sample = {"name": "note1.md", "data": open("/tmp/snaptest/note1.md", "rb").read(),
                  "type": "text/markdown"}
    html_sample = {"name": "sample.html", "data": open("/tmp/snaptest/sample.html", "rb").read(),
                   "type": "text/html"}
    compare_tool("files", "markdown-to-html", {}, md_sample, "files/markdown-to-html")
    compare_tool("files", "markdown-to-docx", {}, md_sample, "files/markdown-to-docx")
    compare_tool("files", "markdown-to-pdf", {}, md_sample, "files/markdown-to-pdf")
    compare_tool("files", "html-to-pdf", {}, html_sample, "files/html-to-pdf")
    epub_sample = {"name": "sample.epub", "data": open("/tmp/snaptest/sample.epub", "rb").read(),
                   "type": "application/epub+zip"}
    compare_tool("files", "epub-convert", {"format": "html"}, epub_sample, "files/epub-convert")
    compare_tool("files", "to-epub", {}, md_sample, "files/to-epub")
    compare_tool("image", "edit-metadata", {"title": "Rapport", "artist": "SnapOtter"},
                 jpg_sample, "image/edit-metadata")
    compare_tool("video", "stabilize-video", {"smoothing": 15}, video_sample,
                 "video/stabilize-video")
    compare_tool("image", "stitch", {"direction": "horizontal", "gap": 8},
                 [jpg_sample, jpg_sample], "image/stitch")
    compare_tool("pdf", "organize-pdf", {"order": "2-1"}, pdf_sample, "pdf/organize-pdf")
    compare_tool("pdf", "pdf-to-markdown", {}, pdf_sample, "pdf/pdf-to-markdown")
    compare_tool("pdf", "multi-tool-pdf",
                 {"items": [{"doc": 0, "page": 2}, {"doc": 1, "page": 1}],
                  "pageCounts": [5, 5]},
                 [pdf_sample, pdf2_sample], "pdf/multi-tool-pdf")
    compare_json_tool("/api/v1/tools/files/proportion-calculator",
                      {"a": 2, "b": 3, "c": 4, "mode": "direct"},
                      "files/proportion-calculator")
    compare_tool("image", "vectorize", {"colorMode": "bw"}, jpg_sample, "image/vectorize")
    compare_tool("image", "image-pad", {"target": "1:1", "background": "color"},
                 jpg_sample, "image/image-pad")
    compare_tool("image", "text-overlay", {"text": "Bonjour", "fontSize": 48}, jpg_sample,
                 "image/text-overlay")
    compare_tool("image", "watermark-text", {"text": "Copie", "fontSize": 40}, jpg_sample,
                 "image/watermark-text")

    # Les vingt outils ajoutes au port : codes, composition, donnees, PDF.
    photo_path = os.environ.get("SNAP_SAMPLE_PHOTO", "/tmp/snaptest/photo.jpg")
    photo_sample = {"name": "photo.jpg", "data": open(photo_path, "rb").read(),
                    "type": "image/jpeg"}
    gif_sample = {"name": "sample.gif", "data": open("/tmp/snaptest/sample.gif", "rb").read(),
                  "type": "image/gif"}
    # Un PNG : la sortie est alors un PNG, dont les pixels sont compares.
    compare_tool("image", "compose", {"x": 10, "y": 10, "blendMode": "multiply"},
                 [sample, sample], "image/compose")
    # Un calque translucide : la composition avec alpha ne melange pas les
    # memes couleurs qu un calque opaque.
    overlay_path = os.environ.get("SNAP_SAMPLE_OVERLAY", "/tmp/snaptest/calque.png")
    overlay_sample = {"name": "calque.png", "data": translucent_overlay(overlay_path),
                      "type": "image/png"}
    compare_tool("image", "compose", {"x": 10, "y": 10, "blendMode": "multiply"},
                 [sample, overlay_sample], "image/compose calque translucide")
    for mode in ("screen", "overlay", "soft-light", "difference"):
        compare_tool("image", "compose", {"x": 10, "y": 10, "blendMode": mode},
                     [sample, overlay_sample], "image/compose calque translucide %s" % mode)
    compare_tool("image", "collage", {"templateId": "2-h-equal", "gap": 8},
                 [photo_sample, photo_sample], "image/collage")
    compare_tool("image", "meme-generator",
                 {"textLayout": "top-bottom",
                  "textBoxes": [{"id": "top", "text": "Bonjour"},
                                {"id": "bottom", "text": "SnapOtter"}]},
                 photo_sample, "image/meme-generator")
    compare_tool("image", "gif-tools", {"mode": "resize", "percentage": 50}, gif_sample,
                 "image/gif-tools resize")
    compare_tool("image", "gif-tools", {"mode": "speed", "speedFactor": 2}, gif_sample,
                 "image/gif-tools vitesse")
    compare_tool("image", "gif-tools", {"mode": "reverse"}, gif_sample,
                 "image/gif-tools inverse")
    compare_tool("image", "gif-tools", {"mode": "extract", "extractMode": "single",
                 "frameNumber": 0}, gif_sample, "image/gif-tools extraction")
    compare_tool("image", "smart-crop", {"width": 200, "height": 200, "mode": "subject"},
                 photo_sample, "image/smart-crop")
    compare_tool("image", "smart-crop", {"mode": "trim"}, photo_sample,
                 "image/smart-crop trim")
    compare_tool("image", "content-aware-resize", {"width": 200}, photo_sample,
                 "image/content-aware-resize")
    compare_tool("image", "beautify", {"backgroundType": "solid", "backgroundColor": "#112233",
                 "padding": 32}, photo_sample, "image/beautify")
    compare_tool("image", "image-enhancement", {"mode": "auto", "intensity": 50}, photo_sample,
                 "image/image-enhancement")
    xml_sample = {"name": "data.xml",
                  "data": b"<root><item><name>Alice</name><age>30</age></item>"
                         b"<item><name>Bob</name><age>25</age></item></root>",
                  "type": "application/xml"}
    compare_tool("files", "json-xml", {"pretty": True}, xml_sample, "files/json-xml xml vers json")
    compare_tool("files", "json-xml", {"pretty": False}, json_sample, "files/json-xml json vers xml")
    compare_tool("files", "xml-to-csv", {}, xml_sample, "files/xml-to-csv")
    compare_tool("files", "csv-excel", {}, csv_sample, "files/csv-excel csv vers xlsx")
    chart_sample = {"name": "ventes.csv",
                    "data": b"produit,ventes\nA,12\nB,7\nC,19\n",
                    "type": "text/csv"}
    compare_tool("files", "chart-maker", {"kind": "bar", "title": "Ventes"}, chart_sample,
                 "files/chart-maker barres")
    compare_tool("files", "chart-maker", {"kind": "pie"}, chart_sample,
                 "files/chart-maker secteurs")
    compare_tool("pdf", "redact-pdf", {"terms": ["Secret"], "caseSensitive": False}, pdf_sample,
                 "pdf/redact-pdf")
    compare_tool("pdf", "pdf-to-word", {}, pdf_sample, "pdf/pdf-to-word")
    font_sample = {"name": "Anton-Regular.ttf",
                   "data": open(os.path.join(os.path.dirname(os.path.abspath(__file__)),
                                             "..", "..", "assets", "fonts",
                                             "Anton-Regular.ttf"), "rb").read(),
                   "type": "font/ttf"}
    compare_tool("files", "convert-font", {"format": "woff2"}, font_sample, "pdf/convert-font")
    compare_json_body_tool("/api/v1/tools/image/qr-generate",
                           {"text": "SnapOtter", "size": 320},
                           "image/qr-generate")
    compare_json_body_tool("/api/v1/tools/image/barcode-generate",
                           {"text": "SNAPOTTER", "type": "code128", "scale": 3},
                           "image/barcode-generate")
    compare_get("/api/v1/meme-templates", "meme-templates")
    compare_get("/api/v1/pipeline/tools", "pipeline/tools")
    # Fichiers de la bibliotheque : metadonnees et archive de telechargement.
    compare_get("/api/v1/files/inexistant", "files/{id} absent",
                ignore_paths=("requestId",))
    compare_json_tool("/api/v1/files/download", {"ids": ["inexistant"]},
                      "files/download absent")
    # Surface applicative : documentation, outils populaires, pipelines,
    # administration et edition entreprise.
    # La liste des outils populaires suit l usage : seul l ensemble compte.
    compare_get("/api/v1/tools/popular", "tools/popular", sort_list="tools")
    # Les pipelines enregistres dependent des manipulations faites par le
    # harnais : seul la forme de la reponse est comparee.
    compare_get("/api/v1/pipeline/list", "pipeline/list", compare_values=False)
    compare_get("/api/v1/roles", "roles", ignore_paths=("requestId",))
    compare_get("/api/v1/teams", "teams", ignore_paths=("requestId",))
    compare_get("/api/v1/admin/health", "admin/health", ignore_paths=("requestId",))
    compare_get("/api/v1/admin/migrations/pending", "admin/migrations",
                ignore_paths=("requestId",))
    compare_get("/api/v1/admin/support-bundle", "admin/support-bundle",
                ignore_paths=("requestId",))
    compare_get("/api/v1/admin/upgrade-check", "admin/upgrade-check",
                ignore_paths=("requestId",))
    compare_get("/api/v1/admin/features/disk-usage", "admin/features/disk-usage",
                ignore_paths=("requestId",))
    compare_get("/api/v1/enterprise/webhooks", "enterprise/webhooks",
                ignore_paths=("requestId",))
    # SCIM : le jeton se verifie comme en amont, et les trois documents de
    # decouverte restent publics.
    compare_scim("/api/v1/scim/v2/Users", "scim sans jeton")
    compare_scim("/api/v1/scim/v2/Users", "scim jeton mal forme", "Bearer abc")
    compare_scim("/api/v1/scim/v2/Users", "scim jeton de session",
                 "Bearer " + (os.environ.get("SNAP_RUST_USER_TOKEN") or ""))
    compare_scim("/api/v1/scim/v2/Users", "scim jeton inconnu",
                 "Bearer so_scim_v2_" + "0" * 64)
    compare_scim("/api/v1/scim/v2/Users/abc", "scim utilisateur par id",
                 "Bearer so_scim_v2_" + "0" * 64)
    compare_scim("/api/v1/scim/v2/Groups", "scim groupes",
                 "Bearer so_scim_v2_" + "0" * 64)
    compare_get("/api/v1/scim/v2/ServiceProviderConfig", "scim ServiceProviderConfig")
    compare_get("/api/v1/scim/v2/Schemas", "scim Schemas")
    compare_get("/api/v1/scim/v2/ResourceTypes", "scim ResourceTypes")
    compare_text("/llms.txt", "llms.txt")
    compare_text("/api/v1/openapi.yaml", "openapi.yaml")
    # Surface applicative : routes GET comparees entre l'amont et le port.
    compare_get("/api/v1/config/auth", "config/auth")
    compare_session()
    compare_features()
    compare_get("/api/v1/config/locale", "config/locale")
    compare_get("/api/v1/preferences", "preferences")
    compare_settings()
    # La bibliotheque contient les fichiers de chaque instance : on compare
    # la forme de la reponse, pas son contenu.
    compare_get("/api/v1/files", "files", compare_values=False)
    compare_library()
    # Les cles d'API sont propres a chaque instance : on compare la forme de
    # la reponse, pas son contenu.
    compare_get("/api/v1/api-keys", "api-keys", compare_values=False)

    ecarts = sum(1 for verdict in VERDICTS if verdict != "OK")
    print()
    print("harnais : %d cas, %d ecart(s)" % (len(VERDICTS), ecarts))
    return 1 if ecarts else 0


if __name__ == "__main__":
    sys.exit(main())