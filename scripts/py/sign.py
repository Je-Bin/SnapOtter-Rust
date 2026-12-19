#!/usr/bin/env python3
"""Pose de signatures sur un PDF (PyMuPDF, comme l'amont).

Lit un objet JSON sur stdin :
  {"input": "...", "output": "...", "signatures": ["..."],
   "placements": [{"sig": 0, "page": 0, "x": 0.1, "y": 0.8, "w": 0.2, "h": 0.1}]}
Ecrit un objet JSON sur stdout :
  {"ok": true, "placed": 2}
"""

import json
import sys

import pymupdf


def main():
    payload = json.loads(sys.stdin.read() or "{}")
    src = payload["input"]
    dst = payload["output"]
    signatures = payload.get("signatures") or []
    placements = payload.get("placements") or []

    doc = pymupdf.open(src)
    placed = 0
    try:
        for placement in placements:
            index = int(placement.get("sig", 0))
            if index < 0 or index >= len(signatures):
                continue
            page_number = int(placement.get("page", 0))
            if page_number < 0 or page_number >= doc.page_count:
                continue
            page = doc.load_page(page_number)
            rect = page.rect
            x = rect.x0 + float(placement.get("x", 0)) * rect.width
            y = rect.y0 + float(placement.get("y", 0)) * rect.height
            w = float(placement.get("w", 0)) * rect.width
            h = float(placement.get("h", 0)) * rect.height
            if w <= 0 or h <= 0:
                continue
            page.insert_image(
                pymupdf.Rect(x, y, x + w, y + h),
                filename=signatures[index],
                overlay=True,
            )
            placed += 1
        doc.save(dst, garbage=3, deflate=True)
    finally:
        doc.close()

    print(json.dumps({"ok": True, "placed": placed}))


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:  # noqa: BLE001
        print(json.dumps({"error": str(exc)}))
        sys.exit(1)
