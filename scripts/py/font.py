#!/usr/bin/env python3
"""Conversion d'une police entre TTF, OTF, WOFF et WOFF2 (fontTools).

Lit un objet JSON sur stdin : {"path": "...", "out": "...", "format": "woff2"}
Ecrit un objet JSON sur stdout : {"ok": true}
"""

import json
import sys

from fontTools.ttLib import TTFont


def main():
    payload = json.loads(sys.stdin.read() or "{}")
    src = payload["path"]
    dst = payload["out"]
    fmt = payload.get("format", "ttf")

    font = TTFont(src)
    try:
        if fmt == "woff":
            font.flavor = "woff"
        elif fmt == "woff2":
            font.flavor = "woff2"
        else:
            font.flavor = None
        font.save(dst)
    finally:
        font.close()
    print(json.dumps({"ok": True}))


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:  # noqa: BLE001
        print(json.dumps({"error": str(exc)}))
        sys.exit(1)
