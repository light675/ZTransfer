# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Read the qr_interop example's synthetic SVGs using an independent OpenCV QR decoder."""
import argparse
from pathlib import Path
import re
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("example", type=Path, help="Compiled ztransfer-core qr_interop example")
args = parser.parse_args()
if not args.example.is_file():
    parser.error("Build the qr_interop example before running this decoder check")
try:
    import cv2
    import numpy as np
except ImportError:
    parser.error("Select a Python interpreter with OpenCV and NumPy installed")

rows = subprocess.check_output([str(args.example.resolve())], text=True, encoding='utf-8', timeout=30).splitlines()
failed = []
for index, line in enumerate(rows):
    expected, svg = line.split('\t')
    width = int(re.search(r'viewBox="0 0 (\d+)', svg)[1])
    pixels = np.full((width, width), 255, dtype=np.uint8)
    for x, y in re.findall(r'M(\d+),(\d+)h1v1h-1z', svg):
        pixels[int(y), int(x)] = 0
    decoded = False
    for scale in (6, 4, 8, 3, 10):
        image = cv2.resize(pixels, (width*scale, width*scale), interpolation=cv2.INTER_NEAREST)
        raw, corners, _ = cv2.QRCodeDetector().detectAndDecode(image)
        if raw == expected:
            decoded = True
            break
    if not decoded:
        failed.append((index, (width-25)//4, len(expected)))
print(f'OpenCV {cv2.__version__} independent QR round trips: {len(rows)-len(failed)}/{len(rows)}')
if failed:
    print('Undecodable cases (index, version, payload length):', failed)
if len(rows) != 30 or failed:
    raise SystemExit(1)
