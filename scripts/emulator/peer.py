# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Exercise the same local commands as the GUI, with a bounded reply time."""

from dataclasses import dataclass
import json
from pathlib import Path
from queue import Empty, Queue
import re
import secrets
import subprocess
import threading
import time

from .control import named, require


@dataclass(frozen=True)
class Checkpoint:
    receipt_id: str
    committed: int
    old_port: int


class Peer:
    def __init__(self, binary: Path, workspace: Path):
        self.root = workspace
        self.nickname = "ZT-" + secrets.token_hex(5)
        self.process = subprocess.Popen([str(binary)], cwd=workspace, stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                        text=True, encoding="utf-8")
        self.replies = Queue()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        try:
            for line in self.process.stdout:
                self.replies.put(line)
        finally:
            self.replies.put(None)

    def command(self, cmd, payload=None):
        body = payload if isinstance(payload, str) else json.dumps(payload or {})
        self.process.stdin.write(json.dumps([cmd, body]) + "\n")
        self.process.stdin.flush()
        try:
            reply = self.replies.get(timeout=12)
        except Empty:
            raise TimeoutError("No peer response to " + cmd) from None
        require(reply, "Windows peer exited during " + cmd)
        value = json.loads(reply)
        require(value["ok"], "Windows peer rejected " + cmd)
        return value["data"]

    def __enter__(self):
        return self

    def __exit__(self, *_):
        try:
            self.process.stdin.close()
            self.process.wait(timeout=8)
        finally:
            if self.process.poll() is None:
                self.process.kill()
                self.process.wait(timeout=5)
            self.process.stdout.close()

    def pair(self, device, hotspot=None):
        self.command("init_node", {
            "data_dir": str(self.root / "identity"), "receive_dir": str(self.root / "inbox"),
            "nickname": self.nickname, "discovery_port": 0,
        })
        self.command("set_visibility", "invisible")
        if hotspot:
            from .hotspot import read_offer
            offer = self.command("emulator_hotspot", hotspot)
            uri = read_offer(offer["qr_svg"])
            require(self.command("get_state")["active_qr_session"] == offer["session_id"],
                    "Test peer did not install the displayed invitation")
            device.enter_offer(uri, hotspot)
            return self._link(offer)
        offer = self.command("generate_qr_pairing", {"ttl_secs": 90, "trust_long_term": False})
        # DevEco maps the emulator host alias to the Windows loopback.
        # All other fields, including the certificate pin, remain untouched.
        uri, count = re.subn(r"&a=[^&]*", "&a=10.0.2.2", offer["qr_uri"])
        require(count == 1, "QR endpoint not present")
        device.enter_offer(uri)
        return self._link(offer)

    def _link(self, offer):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            peers = self.command("get_state")["connected_peers"]
            if len(peers) == 1:
                require(peers[0]["reverse"], "No authenticated return connection")
                return peers[0], offer["fingerprint_short"]
            time.sleep(.2)
        raise TimeoutError("Pairing timed out")

    def send(self, device, path, link, fingerprint, on_accepted=None, *, album_bytes=None):
        require(path.is_dir() == (album_bytes is not None), "Unexpected type of lab source")
        expected_bytes = album_bytes if album_bytes is not None else path.stat().st_size
        job = self.command("start_send_paths", {
            "port": link["port"], "host": link["host"], "target_nickname": "DevEco",
            "trusted_fp": link["peer_fingerprint"], "paths": [str(path)], "trust_long_term": False,
        })["batch_id"]
        last = None
        accepted = None
        changed = time.monotonic()
        end = changed + 240
        while time.monotonic() < end:
            transfers = self.command("get_state")["transfers"]
            task = next((v for v in transfers if v["transfer_id"] == job), None)
            require(task, "Outgoing job disappeared")
            status, committed = task["status"], task["committed_bytes"]
            if (status, committed) != last:
                changed = time.monotonic()
                last = (status, committed)
            if status == "completed":
                require(accepted and committed == expected_bytes, "Expected one consent and the full size")
                return time.monotonic() - accepted
            if status == "awaiting_accept" and accepted is None:
                controls = device.layout()
                btn = named(controls, "确认接收")
                if btn:
                    labels = [x.get("text", "") for x in controls]
                    require(any(path.name in t for t in labels) and "保存到应用内" in labels,
                            "Unexpected incoming file or destination")
                    require(any(self.nickname in t and fingerprint[:10] in t for t in labels),
                            "Incoming peer does not match the test process")
                    accepted = time.monotonic()
                    device.click(btn)
                    if on_accepted:
                        on_accepted(device)
            require(status not in {"failed", "rejected", "cancelled", "source_changed"}
                    and not status.startswith("paused"), "Transfer stopped in " + status)
            if time.monotonic() - changed > 35:
                raise TimeoutError("No progress in " + status + " for 35s")
            time.sleep(.05)
        raise TimeoutError("Transfer exceeded 240s")

    def receive(self, path, link, *, interrupt_at=None, resume=None):
        """Optionally stop only this test peer when a durable threshold is reached."""
        require(not (interrupt_at and resume), "Cannot interrupt twice")
        total = path.stat().st_size
        end = time.monotonic() + 240
        last = None
        changed = time.monotonic()
        accepted = time.monotonic() if resume else None
        while time.monotonic() < end:
            snap = self.command("get_state")
            requests = snap["pending_incoming_transfers"]
            require(not (resume and requests), "Re-pairing created a second approval request")
            if requests and accepted is None:
                require(len(requests) == 1, "Unexpected extra request")
                offer = requests[0]
                require(offer["relative_path"] == path.name and offer["size_bytes"] == path.stat().st_size
                        and offer["peer_fingerprint"] == link["peer_fingerprint"],
                        "Incoming transfer does not match this lab job")
                accepted = time.monotonic()
                self.command("decide_incoming_transfer", {"request_id": offer["request_id"], "accept": True})
            receipts = [v for v in snap["transfers"] if v["direction"] == "receive"]
            require(len(receipts) <= 1, "Duplicate receipt")
            for task in receipts:
                require(task["title"] == path.name and task["total_bytes"] == total, "Unexpected receipt")
                status, committed = task["status"], task["committed_bytes"]
                if resume:
                    require(task["transfer_id"] == resume.receipt_id and committed >= resume.committed,
                            "Receiver lost its durable progress or changed job")
                if interrupt_at and committed * 100 >= total * interrupt_at:
                    require(accepted and 0 < committed < total, "Missed interruption window. Use a larger file.")
                    self.process.terminate()
                    self.process.wait(timeout=8)
                    return Checkpoint(task["transfer_id"], committed, snap["listen_port"])
                if status == "completed":
                    require(accepted and committed == total, "Missing acceptance or partial completion")
                    target = self.root / "inbox" / path.name
                    require(target.is_file() and target.resolve() == target and target.samefile(task["final_path"]),
                            "Unexpected receipt location")
                    return time.monotonic() - accepted, target
                point = status, task["committed_bytes"]
                if point != last:
                    changed, last = time.monotonic(), point
                require(status not in {"rejected", "cancelled", "source_changed", "save_failed", "failed"}
                        and (not status.startswith("paused") or (resume and status == "paused_cancelled"
                             and committed == resume.committed)), "Return stopped in " + status)
            if time.monotonic() - changed > 35:
                raise TimeoutError("Return transfer made no progress for 35s")
            time.sleep(.02 if interrupt_at else .05)
        raise TimeoutError("Return exceeded 240 seconds")
