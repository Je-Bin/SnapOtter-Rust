#!/usr/bin/env python3
"""Lecture des codes-barres d'une image (ZXing C++, comme l'amont).

Lit un objet JSON sur stdin : {"path": "..."}
Ecrit un objet JSON sur stdout :
  {"results": [{"format": "Code128", "text": "...", "position": {...}}]}
"""

import json
import sys

import numpy as np
import zxingcpp
from PIL import Image


def main():
    payload = json.loads(sys.stdin.read() or "{}")
    src = payload["path"]

    with Image.open(src) as handle:
        image = handle.convert("RGB")
        array = np.array(image)
        height, width = array.shape[0], array.shape[1]
        view = zxingcpp.ImageView(
            array, width, height, zxingcpp.ImageFormat.RGB
        )
        barcodes = zxingcpp.read_barcodes(view)

    results = []
    for barcode in barcodes:
        position = barcode.position
        results.append(
            {
                "format": str(barcode.format),
                "text": barcode.text,
                "position": {
                    "topLeft": {"x": position.top_left.x, "y": position.top_left.y},
                    "topRight": {"x": position.top_right.x, "y": position.top_right.y},
                    "bottomLeft": {"x": position.bottom_left.x, "y": position.bottom_left.y},
                    "bottomRight": {"x": position.bottom_right.x, "y": position.bottom_right.y},
                },
            }
        )
    print(json.dumps({"results": results}))


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:  # noqa: BLE001
        print(json.dumps({"error": str(exc)}))
        sys.exit(1)
