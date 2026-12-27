# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Reproducible two-process local benchmark. No user files, no external listener."""
import argparse
import hashlib
import json
import os
import random
import shutil
import secrets
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

MIB = 1 << 20


def windows_stats(process):
    """Fetch lifetime counters for a child we launched, including cached and network I/O."""
    import ctypes as c
    from ctypes import wintypes as w

    class IoCounters(c.Structure):
        _fields_ = [(name, c.c_uint64) for name in
                    ("reads", "writes", "other", "read_bytes", "write_bytes", "other_bytes")]

    class Memory(c.Structure):
        _fields_ = [("cb", w.DWORD), ("faults", w.DWORD)] + [
            (name, c.c_size_t) for name in ("peak", "resident", "peak_paged", "paged",
                                          "peak_nonpaged", "nonpaged", "pagefile", "peak_pagefile")]

    if not hasattr(process, "_handle"):
        raise RuntimeError("Windows counters require CPython and a retained process handle")
    handle = w.HANDLE(int(process._handle))
    kernel = c.WinDLL("kernel32", use_last_error=True)
    io, memory = IoCounters(), Memory()
    memory.cb = c.sizeof(memory)
    if not kernel.GetProcessIoCounters(handle, c.byref(io)):
        raise c.WinError(c.get_last_error())
    if not kernel.K32GetProcessMemoryInfo(handle, c.byref(memory), memory.cb):
        raise c.WinError(c.get_last_error())
    created, exited, system, user = (c.c_uint64() for _ in range(4))
    if not kernel.GetProcessTimes(handle, c.byref(created), c.byref(exited), c.byref(system), c.byref(user)):
        raise c.WinError(c.get_last_error())
    return dict(read_bytes=io.read_bytes, write_bytes=io.write_bytes, peak_working_set=memory.peak,
                cpu_ms=round((system.value + user.value) / 10_000, 2))


def run(cli, *args, metrics=None):
    try:
        with subprocess.Popen([cli, *args], stdout=subprocess.PIPE, stdin=subprocess.DEVNULL) as proc:
            try:
                out, _ = proc.communicate(timeout=1800)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.communicate()
                raise
            if proc.returncode:
                raise RuntimeError(f"Benchmark {args[0]} exited with {proc.returncode}")
            if metrics is not None:
                metrics.update(windows_stats(proc))
            return json.loads(out)
    except subprocess.TimeoutExpired:
        # Keep ephemeral pairing arguments out of failure reports.
        raise RuntimeError(f"Benchmark {args[0]} timed out") from None


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for data in iter(lambda: f.read(MIB), b""):
            h.update(data)
    return h.hexdigest()


def generate(path, mib, mode):
    rng = random.Random(20261226)
    with path.open("xb") as f:
        for _ in range(mib):
            block = rng.randbytes(MIB if mode == "binary" else 4096)
            f.write(block * (MIB // len(block)))
    return digest(path)


def measure(cli, source, expected, directory, mode, direction, chunk, delay, single=False, resources=False):
    identity, db = [directory / "sender", directory / "receiver"], [directory / "a.db", directory / "b.db"]
    fingerprints = [run(cli, "init-identity", "--identity-file", p)["fingerprint"] for p in identity]
    nonce = secrets.token_hex(32)
    for i in (0, 1):
        run(cli, "pair", "--db", db[i], "--local-identity", identity[i],
            "--peer-fingerprint", fingerprints[1-i], "--session-id", "benchmark",
            "--pairing-nonce", nonce)
    ready = directory / "ready"
    dest = directory / "out"
    dest.mkdir()
    server = subprocess.Popen([cli, "serve", "--bind", "127.0.0.1:0", "--db", db[1],
                               "--identity-file", identity[1], "--ready-file", ready,
                               "--receive-dir", dest], stdout=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 10
        while not ready.exists() or not ready.stat().st_size:
            if server.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError("Local server failed to start")
            time.sleep(0.02)
        host = ready.read_text().strip()
        common = ["--server-addr", host, "--db", db[0], "--identity-file", identity[0],
                  "--peer-fingerprint", fingerprints[1]]
        inputs = ["--chunk-size", str(chunk), "--source-file", source, "--relative-path", source.name]
        time.sleep(delay)
        counters = {} if resources else None
        start = time.perf_counter()
        if direction == "upload":
            summary = run(cli, "send", *common, *inputs, *(["--single-stream"] if single else []), metrics=counters)
        else:
            offer_stats = {} if resources else None
            offer = run(cli, "offer", "--db", db[1], "--local-identity", identity[1],
                        "--peer-fingerprint", fingerprints[0], *inputs, metrics=offer_stats)
            summary = run(cli, "pull", *common, "--receive-dir", dest, "--transfer-id", offer["transfer_id"],
                          *(["--single-stream"] if single else []), metrics=counters)
        elapsed = time.perf_counter() - start
        extra = {"client": counters, "server": windows_stats(server)} if resources else {}
        if resources and direction == "pull":
            extra["offer"] = offer_stats
        target = dest / source.name
        if target.stat().st_size != source.stat().st_size or digest(target) != expected or summary["final_sha256"] != expected:
            raise RuntimeError("Digest or size mismatch")
        return dict(mode=mode, direction=direction, bytes=source.stat().st_size,
                    chunk=chunk, elapsed_ms=round(elapsed*1000, 2),
                    MBps=round(source.stat().st_size / elapsed / 1e6, 2),
                    saved=summary["compression_saved_bytes"], sha256=expected, **extra)
    finally:
        server.terminate()
        server.wait(timeout=10)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("cli", type=Path)
    p.add_argument("--work", type=Path, required=True)
    p.add_argument("--mib", type=int, default=128)
    p.add_argument("--chunk-kib", type=int, default=8192)
    p.add_argument("--rounds", type=int, default=3)
    p.add_argument("--modes", nargs="+", choices=("binary", "text"), default=["binary", "text"])
    p.add_argument("--directions", nargs="+", choices=("upload", "pull"), default=["upload", "pull"])
    p.add_argument("--resources", action="store_true",
                   help="CPython/Windows: record process I/O, peak working set (bytes) and CPU (ms)")
    compare = p.add_mutually_exclusive_group()
    compare.add_argument("--compare-streams", action="store_true",
                         help="alternate a one-request window and the default upload or pull window")
    compare.add_argument("--compare-with", type=Path, help="alternate a reference binary and this build")
    args = p.parse_args()
    if args.resources and os.name != "nt":
        p.error("--resources currently uses Windows process counters")
    args.work.mkdir(parents=True, exist_ok=True)
    if args.mib < 1 or args.rounds < 1:
        p.error("Positive size and round count required")
    if not 1 <= args.chunk_kib <= 32 * 1024:
        p.error("chunk size must be between 1 KiB and 32 MiB")
    if shutil.disk_usage(args.work).free < (2 * args.mib + 256) * MIB:
        p.error("not enough room for both the test input and output")
    reference = args.compare_with.resolve() if args.compare_with else None
    if reference and not reference.is_file():
        p.error("reference executable unavailable")
    if not args.cli.is_file():
        p.error("executable unavailable")
    for mode in args.modes:
        with tempfile.TemporaryDirectory(dir=args.work) as wd:
            source = Path(wd) / ("sample.bin" if mode == "binary" else "repeat.txt")
            expected = generate(source, args.mib, mode)
            for direction in args.directions:
                variants = [("current", args.cli.resolve(), False)]
                if reference:
                    variants.insert(0, ("reference", reference, False))
                if args.compare_streams:
                    variants.insert(0, ("single", args.cli.resolve(), True))
                rates = {label: [] for label, _, _ in variants}
                for i in range(args.rounds):
                    # Alternate A/B then B/A on identical input to reduce warm-cache bias.
                    order = variants if i % 2 == 0 else reversed(variants)
                    for label, executable, single in order:
                        with tempfile.TemporaryDirectory(dir=wd) as d:
                            sample = measure(executable, source, expected, Path(d), mode,
                                             direction, args.chunk_kib * 1024, 0.1, single, args.resources)
                            print(json.dumps(dict(round=i+1, variant=label, **sample)), flush=True)
                            rates[label].append(sample["MBps"])
                for label, values in rates.items():
                    print(json.dumps(dict(mode=mode, direction=direction, variant=label,
                                          median_MBps=statistics.median(values))), flush=True)


if __name__ == "__main__":
    main()
