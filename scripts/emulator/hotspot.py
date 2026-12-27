# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Simulate only Wi-Fi and the VM lease. Decode actual single-use SVGs in memory."""

import hashlib
from pathlib import Path
import re

from .control import require
from .peer import Peer


def read_offer(svg):
    import cv2
    import numpy as np
    # Avoid contending with the emulator for all host cores during QR decoding.
    cv2.setNumThreads(1)
    width = int(re.search(r'viewBox="0 0 (\d+)', svg)[1])
    require(21 <= width <= 185, "Invalid rendered QR dimensions")
    cells = np.full((width, width), 255, dtype=np.uint8)
    for x, y in re.findall(r'M(\d+),(\d+)h1v1h-1z', svg):
        cells[int(y), int(x)] = 0
    for scale in (6, 4, 8, 3, 10):
        raw, _, _ = cv2.QRCodeDetector().detectAndDecode(
            cv2.resize(cells, (width*scale, width*scale), interpolation=cv2.INTER_NEAREST))
        if raw.startswith("ztransfer://hotspot/v1?"):
            return raw
    raise RuntimeError("Cannot independently decode a hotspot QR")


def exercise(device, binary: Path, path: Path, expected: str):
    print("Simulated Wi-Fi + lease. Actual QR, TLS, UI consent, storage and file bytes.", flush=True)
    with Peer(binary, path.parent) as sender:
        link, fingerprint = sender.pair(device, "pc")
        print("Computer-host invitation accepted", flush=True)
        elapsed = sender.send(device, path, link, fingerprint)
        require(device.digest(path.name) == expected, "Phone SHA-256 does not match")
        print(f"PC to phone {path.name} {path.stat().st_size} bytes {elapsed:.3f}s {expected}", flush=True)
        device.end_hotspot()
    # Fresh computer identity and invitation. Selecting the previous receipt
    # before scanning tests the explicit phone-host-and-send action.
    device.stage_receipt(path.name)
    receiver_home = path.parent / "receiver"
    receiver_home.mkdir()
    with Peer(binary, receiver_home) as receiver:
        link, _ = receiver.pair(device, "phone")
        print("Phone-host invitation accepted", flush=True)
        elapsed, result = receiver.receive(path, link)
        digest = hashlib.sha256()
        with result.open("rb") as f:
            for data in iter(lambda: f.read(1024 * 1024), b""):
                digest.update(data)
        require(digest.hexdigest() == expected, "Returned SHA-256 does not match")
        print(f"Phone to PC {elapsed:.3f}s {expected}", flush=True)
        device.end_hotspot()
    print("Hotspot workflow verified. RF association is simulated. Private test receipt retained.")
