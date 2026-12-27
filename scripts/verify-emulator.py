# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Run an isolated end-to-end check. Requires Python 3.10+ and DevEco Studio."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import random
import re
import secrets
import tempfile
import zipfile

from emulator.control import Emulator, require
from emulator.peer import Peer
from emulator.prepare import BUNDLE, REPO


def verify_hap(project, simulated=False):
    base = REPO / "test-artifacts"
    require(base == base.resolve() and project.parent == base and
            re.fullmatch(r"emulator-[a-z0-9_-]+", project.name), "Expected a build-emulator.ps1 project")
    hap = project / "entry/build/default/outputs/default/entry-default-unsigned.hap"
    require(hap.resolve() == hap, "Unexpected link in lab build")
    with zipfile.ZipFile(hap) as z:
        require(z.namelist().count("module.json") == 1, "Missing lab manifest")
        info = json.loads(z.read("module.json"))["app"]
        require(info["bundleName"] == BUNDLE and info["debug"] is True, "Not a lab debug package")
        require("libs/x86_64/libztransfer_napi.so" in z.namelist(), "Lab library not found")
        fixture = b"ZT-LAB-RADIO-V1" in z.read("ets/modules.abc")
        require(fixture == simulated and (project / "simulated-radio.txt").is_file() == simulated,
                "The radio fixture flag does not match this lab package")
    return hap


def fixture(path, mib):
    rng = random.Random(20261226)
    digest = hashlib.sha256()
    with path.open("xb") as f:
        for _ in range(mib):
            block = rng.randbytes(1024 * 1024)
            digest.update(block)
            f.write(block)
    return digest.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, help="DevEco loopback serial, e.g. 127.0.0.1:5555")
    parser.add_argument("--project", type=Path, required=True, help="Path printed by build-emulator.ps1")
    parser.add_argument("--hdc", type=Path, help="Absolute SDK path to hdc.exe")
    parser.add_argument("--mib", type=int, default=16, help="Size of one test file, 1 to 1024 MiB")
    parser.add_argument("--round-trip", action="store_true", help="Send back the exact receipt and verify it")
    parser.add_argument("--simulate-hotspot", action="store_true",
                        help="Both directions with simulated radio, lab build only. Needs OpenCV and NumPy.")
    parser.add_argument("--resume-return-at", type=int, choices=(10, 50, 95),
                        help="Round trip with a receiver crash, app restart, re-pair and resume. Needs >=256 MiB.")
    parser.add_argument("--repeat-install", type=int, choices=range(1, 6), default=1,
                        help="Repeat the lab upgrade and cold launch before pairing")
    parser.add_argument("--check-screen", action="store_true",
                        help="Check opt-in, active and idle screen status in the lab UI (>=512 MiB)")
    parser.add_argument("--album-files", type=int, metavar="N",
                        help="Send a folder with 2..80 generated files of --mib MiB each (1..8)")
    args = parser.parse_args()
    if args.album_files is not None:
        require(2 <= args.album_files <= 80 and 1 <= args.mib <= 8, "Use 2..80 files of 1..8 MiB")
        require(not (args.round_trip or args.simulate_hotspot or args.check_screen or args.resume_return_at),
                "Use --album-files alone with a normal lab build")
    if args.check_screen:
        require(args.mib >= 512 and not args.simulate_hotspot, "Use >=512 MiB and an ordinary lab HAP")
        from emulator import display
    if args.resume_return_at:
        require(args.mib >= 256, "Use >=256 MiB for a measurable interruption window")
        args.round_trip = True
    if args.simulate_hotspot:
        import cv2
        import numpy
        require(cv2.__version__ and numpy.__version__, "Missing QR decoder")
        require(not args.round_trip, "The hotspot exercise already includes a round trip")
    sdk = os.environ.get("DEVECO_SDK_HOME")
    require(args.hdc or sdk, "Set DEVECO_SDK_HOME or supply --hdc")
    tool = args.hdc or Path(sdk) / "default/openharmony/toolchains/hdc.exe"
    require(tool.is_absolute() and tool.is_file(), "Missing hdc executable")
    require(1 <= args.mib <= 1024, "Invalid specimen size")
    hap = verify_hap(args.project.resolve(), args.simulate_hotspot)
    binary = REPO / "core/target/release/examples/stdio_peer.exe"
    require(binary.is_file(), "Build the Windows test peer first")
    device = Emulator(tool, args.target)
    free_kib = int(device.shell("df -k /data").splitlines()[-1].split()[3])
    require(free_kib > max(450, args.mib * (args.album_files or 1) + 280) * 1024, "Insufficient space on the emulator")
    print("Checking unsigned lab HAP", hashlib.sha256(hap.read_bytes()).hexdigest(), flush=True)
    for attempt in range(args.repeat_install):
        device.install(hap)
        device.open_private()
        print("Private lab ready", attempt + 1, "of", args.repeat_install, flush=True)
    if args.check_screen:
        display.enable(device)
    with tempfile.TemporaryDirectory(dir=REPO / "test-artifacts", prefix="peer-") as temp:
        if args.album_files:
            from emulator.album import exercise
            exercise(device, binary, Path(temp), args.album_files, args.mib)
            return
        path = Path(temp) / ("ztlab-" + secrets.token_hex(8) + ".bin")
        expected = fixture(path, args.mib)
        if args.simulate_hotspot:
            from emulator.hotspot import exercise
            exercise(device, binary, path, expected)
            return
        with Peer(binary, Path(temp)) as peer:
            link, fingerprint = peer.pair(device)
            print("Paired on the authenticated return connection", flush=True)
            elapsed = peer.send(device, path, link, fingerprint, display.held if args.check_screen else None)
            if args.check_screen:
                display.released(device)
                print("Keep-screen UI was off by default, active during receipt and idle afterwards", flush=True)
            require(device.digest(path.name) == expected, "Device SHA-256 does not match")
            print(json.dumps({"file": path.name, "bytes": path.stat().st_size,
                              "after_accept_s": round(elapsed, 3), "sha256": expected}), flush=True)
            if args.round_trip:
                device.send_receipt(path.name, peer.nickname)
                if args.resume_return_at:
                    from emulator.recovery import restart_return
                    returned = restart_return(device, binary, path, peer, link, args.resume_return_at)
                    require(device.digest(path.name) == expected, "Source changed during restart")
                else:
                    sent, returned = peer.receive(path, link)
                    print(json.dumps({"return_after_accept_s": round(sent, 3)}))
                digest = hashlib.sha256()
                with returned.open("rb") as data:
                    for block in iter(lambda: data.read(1024 * 1024), b""):
                        digest.update(block)
                require(digest.hexdigest() == expected, "Windows SHA-256 does not match")
                print(json.dumps({"return_sha256": expected}))
    print("Lab verified. The test receipt remains in its private inbox.")


if __name__ == "__main__":
    main()
