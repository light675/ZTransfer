# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Two independent peers on loopback. Time full folder sends and verify every output."""
import argparse
import hashlib
import json
from pathlib import Path
import random
import shutil
import statistics
import tempfile
import time

from emulator.loopback import boot, link, start_path
from emulator.peer import Peer, require

KIB = 1024
MIB = KIB * KIB


def fixture(root, files, size, mode):
    rng = random.Random(20261227)
    root.mkdir()
    (root / "empty" / "nested").mkdir(parents=True)
    expected = {}
    for index in range(files):
        path = root / f"d{index % 16:02d}" / f"part-{index:06d}.bin"
        path.parent.mkdir(exist_ok=True)
        repeated = mode == "text" or (mode == "mixed" and index % 2 == 0)
        block = rng.randbytes(min(128, size) if repeated else size)
        content = block * (size // len(block)) if block else b""
        path.write_bytes(content)
        expected[path.relative_to(root).as_posix()] = hashlib.sha256(content).digest()
    return expected


def measure(binary, root, source, expected, size, reverse):
    a, b = root / "a", root / "b"
    a.mkdir()
    b.mkdir()
    with Peer(binary, a) as sender, Peer(binary, b) as receiver:
        boot(sender)
        boot(receiver)
        peer = link(sender, receiver, reverse)
        start = time.perf_counter()
        job = start_path(sender, receiver, source, peer)
        accepted = None
        confirmed = (0, 0)
        last = None
        changed = start
        while time.perf_counter() - start < 600:
            snapshot = sender.command("get_home_state")
            task = next((v for v in snapshot["transfers"] if v["transfer_id"] == job), None)
            require(task, "No outgoing task")
            state = task["status"]
            new = task["committed_bytes"], task["files_done"]
            require(confirmed[0] <= new[0] <= len(expected)*size and confirmed[1] <= new[1] <= len(expected),
                    "Regressing or invalid progress")
            confirmed = new
            cursor = (state, task["committed_bytes"], task["files_done"])
            now = time.perf_counter()
            if cursor != last:
                changed = now
                last = cursor
            if state == "awaiting_accept" and accepted is None:
                asks = receiver.command("get_state")["pending_incoming_transfers"]
                if asks:
                    require(len(asks) == 1, "Unexpected consent count")
                    accepted = time.perf_counter()
                    receiver.command("decide_incoming_transfer", {"request_id": asks[0]["request_id"], "accept": True})
            if state == "completed":
                require(accepted is not None, "Missing consent")
                require(task["committed_bytes"] == len(expected)*size, "Unexpected byte count")
                require(task["files_done"] == len(expected), "Unexpected file count")
                end = now
                break
            require(state not in {"failed", "cancelled", "rejected", "source_changed"}
                    and not state.startswith("paused"), "Local send ended in " + state)
            if now - changed > 60:
                raise TimeoutError("No folder progress in " + state)
            time.sleep(.01)
        else:
            raise TimeoutError("Folder job exceeded 600 seconds")
    target = b / "inbox" / source.name
    require((target / "empty" / "nested").is_dir(), "Empty directory missing")
    actual = {p.relative_to(target).as_posix(): hashlib.sha256(p.read_bytes()).digest()
              for p in target.rglob("*") if p.is_file()}
    require(expected == actual, "Directory tree, file count or content mismatch")
    require(not any(p.is_file() and not p.is_relative_to(target) for p in (b/"inbox").rglob("*")),
            "Unexpected extra file in the inbox")
    return dict(verified=len(actual), total_ms=round(1000*(end-start), 2),
                consent_ms=round(1000*(accepted-start), 2), data_ms=round(1000*(end-accepted), 2),
                files_per_second=round(len(actual)/(end-start), 2), payload=task.get("payload_bytes"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("peer", type=Path)
    parser.add_argument("--compare-with", type=Path)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--files", type=int, default=501)
    parser.add_argument("--kib", type=int, default=8)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--mode", choices=("binary", "mixed", "text"), default="mixed")
    parser.add_argument("--direction", choices=("direct", "reverse", "both"), default="both")
    args = parser.parse_args()
    if not 0 < args.files <= 50_000 or not 0 <= args.kib <= 32768 or args.rounds <= 0:
        parser.error("Use 1..50000 files, 0..32768 KiB and a positive number of rounds")
    args.work.mkdir(parents=True, exist_ok=True)
    size = args.kib*KIB
    if shutil.disk_usage(args.work).free < 512*MIB + args.files*(3*size + 24*KIB):
        parser.error("Not enough space for fixtures, staging and received files")
    builds = [("current", args.peer.resolve(strict=True))]
    if args.compare_with:
        builds.insert(0, ("reference", args.compare_with.resolve(strict=True)))
    directions = ("direct", "reverse") if args.direction == "both" else (args.direction,)
    print(json.dumps({"peers": {k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in builds},
                      "files": args.files, "bytes": size*args.files, "mode": args.mode}), flush=True)
    with tempfile.TemporaryDirectory(prefix="zt-folder-", dir=args.work) as tmp:
        base = Path(tmp).resolve()
        source = base / "sample"
        expected = fixture(source, args.files, size, args.mode)
        for direction in directions:
            rows = {name: [] for name, _ in builds}
            for i in range(args.rounds):
                for name, binary in builds[::1 if i % 2 == 0 else -1]:
                    with tempfile.TemporaryDirectory(dir=base) as wd:
                        result = measure(binary, Path(wd), source, expected, size, direction == "reverse")
                    print(json.dumps(dict(direction=direction, build=name, round=i+1, **result)), flush=True)
                    rows[name].append(result)
            for name, records in rows.items():
                print(json.dumps(dict(direction=direction, build=name, rounds=len(records),
                    median_ms=statistics.median(r["total_ms"] for r in records),
                    median_data_ms=statistics.median(r["data_ms"] for r in records),
                    verified=sum(r["verified"] for r in records))), flush=True)


if __name__ == "__main__":
    main()
