#!/usr/bin/env python3
"""Capture d'ecran d'une page HTML ou d'une URL (Chromium, comme l'amont).

Lit un objet JSON sur stdin :
  {"url": "...", "html": "...", "out": "...", "format": "png",
   "quality": 90, "fullPage": false, "width": 1280, "height": 720,
   "isMobile": false}
Ecrit un objet JSON sur stdout : {"ok": true}
"""

import json
import sys


def main():
    payload = json.loads(sys.stdin.read() or "{}")
    out = payload["out"]
    fmt = payload.get("format", "png")
    quality = int(payload.get("quality", 90))
    full_page = bool(payload.get("fullPage", False))
    width = int(payload.get("width", 1280))
    height = int(payload.get("height", 720))
    is_mobile = bool(payload.get("isMobile", False))
    url = payload.get("url")
    html = payload.get("html")

    from playwright.sync_api import sync_playwright

    with sync_playwright() as play:
        browser = play.chromium.launch(
            executable_path="/usr/bin/chromium",
            args=[
                "--no-sandbox",
                "--disable-gpu",
                "--disable-dev-shm-usage",
                "--disable-background-networking",
            ],
        )
        try:
            page = browser.new_page(
                viewport={"width": width, "height": height},
                is_mobile=is_mobile,
                service_workers="block",
            )
            if url:
                page.goto(url, wait_until="load", timeout=30000)
            else:
                page.set_content(html or "", wait_until="load", timeout=30000)
            try:
                page.wait_for_load_state("networkidle", timeout=5000)
            except Exception:
                pass
            options = {"path": out, "full_page": full_page}
            if fmt != "png":
                options["type"] = fmt
                options["quality"] = quality
            page.screenshot(**options)
        finally:
            browser.close()
    print(json.dumps({"ok": True}))


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:  # noqa: BLE001
        print(json.dumps({"error": str(exc)}))
        sys.exit(1)
