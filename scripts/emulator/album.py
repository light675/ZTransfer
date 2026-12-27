# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Repeatable album test over the real emulator bridge and a confirmed connection."""

import hashlib
import json
from pathlib import Path
import random
import re
import secrets
import shutil

from .control import require
from .peer import Peer
from .prepare import BUNDLE


def exercise(device, binary: Path, base: Path, count: int, mib: int):
    require(2 <= count <= 80 and 1 <= mib <= 8, "Use 2..80 single-chunk files of 1..8 MiB")
    size = mib * 1024 * 1024
    require(shutil.disk_usage(base).free > count*size + 512*1024*1024, "Insufficient host space")
    path = base / ("ztfolder-" + secrets.token_hex(8))
    path.mkdir()
    rng = random.Random(20261226)
    expected = {}
    for i in range(count):
        name = f"d{i//50:03}/f{i:04}.dat"
        target = path / name
        target.parent.mkdir(exist_ok=True)
        payload = rng.randbytes(size)
        target.write_bytes(payload)
        expected[name] = hashlib.sha256(payload).hexdigest()
    del payload
    with Peer(binary, base) as peer:
        link, fingerprint = peer.pair(device)
        seconds = peer.send(device, path, link, fingerprint, album_bytes=count*size)
    require(re.fullmatch(r"ztfolder-[a-f0-9]{16}", path.name), "Unexpected fixture name")
    directory = "data/storage/el2/base/haps/entry/files/ZTransferReceived/" + path.name

    def inside(command):
        return device.command("shell", "-b", BUNDLE, f"test ! -L {directory} && cd {directory} && {command}",
                              timeout=60)

    children = inside("find . -mindepth 1").splitlines()
    allowed = set(expected) | {name.split('/')[0] for name in expected}
    require(set(children) == {"./"+name for name in allowed}, "Unexpected files in delivered album")
    require(not inside("find . -type l"), "Unexpected link in delivered album")
    actual = {}
    for line in inside("sha256sum d*/*.dat").splitlines():
        pair = re.fullmatch(r"([a-f0-9]{64})\s+(d\d{3}/f\d{4}\.dat)", line)
        require(pair and pair[2] not in actual, "Unexpected lab hash result")
        actual[pair[2]] = pair[1]
    require(actual == expected, "Album SHA-256 mismatch")
    print(json.dumps(dict(album=path.name, files=len(actual), bytes=size*count,
                          after_accept_s=round(seconds, 4), files_s=round(count/seconds, 3),
                          sender_sha256=hashlib.sha256(binary.read_bytes()).hexdigest())), flush=True)
    print("Verified all files. The test album remains in the lab inbox.")
