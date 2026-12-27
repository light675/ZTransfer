# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Pause a real two-process upload. Check the first new receipt and every byte after resume."""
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

MIB = 1024**2
CHUNK = 8*MIB


def fixture(source, mib):
    rng = random.Random(666)
    sha = hashlib.sha256()
    with source.open("xb") as stream:
        for _ in range(mib):
            block = rng.randbytes(MIB)
            stream.write(block)
            sha.update(block)
    return sha.hexdigest()


def row(peer, job):
    return next((t for t in peer.command("get_home_state")["transfers"] if t["transfer_id"] == job), None)


def pause(sender, receiver, job, stop_at):
    asked = stopped = False
    until = time.monotonic() + 180
    while time.monotonic() < until:
        task = row(sender, job)
        require(task, "Missing upload")
        status = task["status"]
        if not asked and status == "awaiting_accept":
            requests = receiver.command("get_state")["pending_incoming_transfers"]
            if requests:
                require(len(requests) == 1, "Unexpected consent count")
                receiver.command("decide_incoming_transfer", {"request_id": requests[0]["request_id"], "accept": True})
                asked = True
        require(status in {"queued", "preparing", "connecting", "awaiting_accept", "in_progress", "paused"},
                "Could not interrupt as planned. Status " + status)
        if task["committed_bytes"] >= stop_at and not stopped:
            sender.command("pause_transfer", job)
            stopped = True
        if status == "paused":
            require(asked and stopped, "Unexpected pause")
            break
        time.sleep(.004)
    else:
        raise TimeoutError("Pause did not finish")
    until = time.monotonic() + 8
    while time.monotonic() < until:
        saved = row(receiver, job)
        if saved and saved["status"].startswith("paused"):
            return task["committed_bytes"], saved["committed_bytes"]
        time.sleep(.01)
    raise TimeoutError("Receiver did not acknowledge the pause")


def resume(sender, receiver, job, durable, total):
    start = time.perf_counter()
    sender.command("resume_transfer", job)
    first = None
    while time.perf_counter() - start < 180:
        task = row(sender, job)
        status = task["status"]
        cursor = task["committed_bytes"]
        require(status not in {"failed", "source_changed", "cancelled", "rejected"} and not status.startswith("paused"),
                "Resume failed in " + status)
        now = time.perf_counter()
        if first is None and cursor > durable:
            first = now
        if status == "completed":
            require(first and cursor == total, "Inconsistent completed length")
            require(task["resumed_bytes"] == durable, "Did not reuse exact receiver progress")
            require(task["payload_bytes"] == total - durable, "Unexpected payload or retransmission")
            require(not receiver.command("get_state")["pending_incoming_transfers"], "Second acceptance requested")
            return dict(first_new_ms=round((first-start)*1000, 2), resume_ms=round((now-start)*1000, 2),
                        payload=task["payload_bytes"])
        time.sleep(.004)
    raise TimeoutError("Resume did not finish")


def measure(binary, root, source, expected, fraction, reverse, restart):
    a, b = root/"a", root/"b"
    a.mkdir()
    b.mkdir()
    total = source.stat().st_size
    with Peer(binary, a) as sender, Peer(binary, b) as receiver:
        boot(sender)
        boot(receiver)
        peer = link(sender, receiver, reverse)
        job = start_path(sender, receiver, source, peer)
        cursor, durable = pause(sender, receiver, job, total*fraction//100)
        require(0 < durable < total, "Expected a partial file")
        if not restart:
            result = resume(sender, receiver, job, durable, total)
    if restart:
        with Peer(binary, a) as sender, Peer(binary, b) as receiver:
            boot(sender)
            boot(receiver)
            link(sender, receiver, reverse)
            result = resume(sender, receiver, job, durable, total)
    files = [p for p in (b/"inbox").rglob("*") if p.is_file()]
    require(files == [b/"inbox"/source.name], "Unexpected extra file")
    sha = hashlib.sha256()
    with files[0].open("rb") as stream:
        for block in iter(lambda: stream.read(MIB), b""):
            sha.update(block)
    require(sha.hexdigest() == expected, "Transferred contents differ")
    return dict(sender_bytes=cursor, durable=durable, size=total, sha256=expected, **result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("peer", type=Path)
    parser.add_argument("--compare-with", type=Path)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--mib", type=int, default=512)
    parser.add_argument("--percent", type=int, default=65)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--reverse", action="store_true")
    parser.add_argument("--restart", action="store_true")
    args = parser.parse_args()
    variants = [("current", args.peer.resolve())]
    if args.compare_with:
        variants.insert(0, ("reference", args.compare_with.resolve()))
    if args.rounds < 1 or not all(peer.is_file() for _, peer in variants):
        parser.error("Check binary path(s) and number of runs")
    if not 1 <= args.percent <= 99 or args.mib < 128 or args.mib*MIB*(100-args.percent)//100 < 5*CHUNK:
        parser.error("Allow at least 128 MiB total and 40 MiB remaining at pause")
    args.work.mkdir(parents=True, exist_ok=True)
    if shutil.disk_usage(args.work).free < (args.mib*2+256)*MIB:
        parser.error("Insufficient space for isolated fixtures")
    with tempfile.TemporaryDirectory(dir=args.work) as d:
        source = Path(d).resolve()/"resume.bin"
        expected = fixture(source, args.mib)
        trials = {k: [] for k, _ in variants}
        for i in range(args.rounds):
            for label, peer in (variants if i%2 == 0 else reversed(variants)):
                with tempfile.TemporaryDirectory(dir=d) as unit:
                    result = measure(peer, Path(unit).resolve(), source, expected, args.percent, args.reverse, args.restart)
                    print(json.dumps(dict(round=i+1, variant=label, reverse=args.reverse, restart=args.restart,
                                          percent=args.percent, **result)), flush=True)
                    trials[label].append(result)
        for label, rows in trials.items():
            medians = {k: statistics.median(v[k] for v in rows) for k in ("durable", "first_new_ms", "resume_ms")}
            print(json.dumps(dict(variant=label, median=medians)), flush=True)


if __name__ == "__main__":
    main()
