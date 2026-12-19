#!/usr/bin/env python3
"""Caviardage de termes dans un PDF (PyMuPDF, comme l'amont).

Lit un objet JSON sur stdin :
  {"path": "...", "out": "...", "terms": ["..."], "caseSensitive": false}
Ecrit un objet JSON sur stdout :
  {"found": 3, "verified": true}
"""

import json
import sys

import pymupdf


def matches_case(page, rect, term):
    """Le rectangle contient-il exactement le terme, casse comprise ?"""
    words = page.get_text("words")
    picked = []
    for word in words:
        wx0, wy0, wx1, wy1 = word[0], word[1], word[2], word[3]
        cx = (wx0 + wx1) / 2.0
        cy = (wy0 + wy1) / 2.0
        if rect.x0 <= cx <= rect.x1 and rect.y0 <= cy <= rect.y1:
            picked.append(word[4])
    if not picked:
        return False
    return term in ("".join(picked), " ".join(picked))


def main():
    payload = json.loads(sys.stdin.read() or "{}")
    src = payload["path"]
    dst = payload["out"]
    terms = payload.get("terms") or []
    case_sensitive = bool(payload.get("caseSensitive"))

    doc = pymupdf.open(src)
    found = 0
    try:
        for page in doc:
            for term in terms:
                for rect in page.search_for(term):
                    if case_sensitive and not matches_case(page, rect, term):
                        continue
                    page.add_redact_annot(rect, fill=(0, 0, 0))
                    found += 1
            if page.first_annot is not None:
                page.apply_redactions()
        doc.save(dst, garbage=4, deflate=True)
    finally:
        doc.close()

    verified = True
    check = pymupdf.open(dst)
    try:
        text = "".join(page.get_text() for page in check)
    finally:
        check.close()
    for term in terms:
        haystack = text if case_sensitive else text.lower()
        needle = term if case_sensitive else term.lower()
        if needle and needle in haystack:
            verified = False
            break

    print(json.dumps({"found": found, "verified": verified}))


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:  # noqa: BLE001 - le message remonte au port
        print(json.dumps({"error": str(exc)}))
        sys.exit(1)
