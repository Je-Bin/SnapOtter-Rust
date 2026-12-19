#!/usr/bin/env python3
"""Conversion d'un PDF en document Word (pdf2docx, comme l'amont).

Lit un objet JSON sur stdin : {"path": "...", "out": "..."}
Ecrit un objet JSON sur stdout : {"ok": true}
"""

import json
import sys

from pdf2docx import Converter


def main():
    payload = json.loads(sys.stdin.read() or "{}")
    src = payload["path"]
    dst = payload["out"]
    converter = Converter(src)
    try:
        converter.convert(dst)
    finally:
        converter.close()
    print(json.dumps({"ok": True}))


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:  # noqa: BLE001
        print(json.dumps({"error": str(exc)}))
        sys.exit(1)
