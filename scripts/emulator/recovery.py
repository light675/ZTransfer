# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Crash our local receiver, restart Lab and explicitly resume a single receipt."""

from dataclasses import replace
import json
import re
import time

from .control import require
from .peer import Peer
from .prepare import BUNDLE


def sender_job(device, name):
    # The emulator tools can read the lab database. Never use this on a
    # phone or fall back to another bundle. Never include the descriptor.
    require(re.fullmatch(r"ztlab-[0-9a-f]{16}[.]bin", name), "Unexpected lab filename")
    args = ",".join(str(ord(ch)) for ch in name)
    db = f"/data/app/el2/100/base/{BUNDLE}/haps/entry/files/ztransfer_data/state.db"
    rows = device.shell(f"sqlite3 -readonly {db} 'select view_json from outbound_jobs "
                        f"where instr(view_json,char({args})) > 0'").splitlines()
    require(len(rows) == 1, "Expected one outgoing job in the Lab database. Needs DevEco sqlite3.")
    row = json.loads(rows[0])
    require(row["direction"] == "upload" and row["title"] == name, "Unexpected outgoing job")
    return row


def confirm_metrics(device, name, upload, offset, size):
    deadline = time.monotonic() + 10
    while True:
        job = sender_job(device, name)
        require(job["transfer_id"] == upload, "Sender created another task")
        if job["status"] == "completed":
            break
        require(time.monotonic() < deadline, "Sender did not record completion")
        time.sleep(.25)
    require(job["resumed_bytes"] == offset and job["payload_bytes"] == size - offset
            and job["committed_bytes"] == size and job["compression_saved_bytes"] == 0,
            "Wrong reused bytes or unexpected extra PUT data for random fixture")
    return job["payload_bytes"]


def restart_return(device, binary, path, peer, link, at):
    mark = peer.receive(path, link, interrupt_at=at)
    print(f"Stopped the test receiver at {mark.committed} bytes (threshold {at}%)", flush=True)
    device.open_private()
    upload = sender_job(device, path.name)["transfer_id"]
    device.click(device.wait_for("记录", "Text"))
    device.click(device.wait_for("重新连接"))
    device.wait_for("重新连接原电脑", "Text")
    require(any(n.get("text") == path.name for n in device.layout()), "Wrong outgoing job selected")
    with Peer(binary, path.parent) as new:
        new.nickname = peer.nickname
        paired, _ = new.pair(device)
        require(paired["peer_fingerprint"] == link["peer_fingerprint"], "Sender identity changed")
        button = device.wait_for("继续原任务")
        snap = new.command("get_state")
        require(snap["listen_port"] != mark.old_port, "Test needs a fresh listener port")
        receipts = [v for v in snap["transfers"] if v["direction"] == "receive"]
        require(len(receipts) == 1 and not snap["pending_incoming_transfers"], "Unexpected approval or receipt")
        receipt = receipts[0]
        offset = receipt["committed_bytes"]
        require(receipt["title"] == path.name and receipt["transfer_id"] == mark.receipt_id
                and receipt["status"] in {"paused_cancelled", "waiting_data"}
                and mark.committed <= offset < path.stat().st_size, "Wrong pre-resume state: " + receipt["status"])
        start = time.monotonic()
        device.click(button)
        _, result = new.receive(path, paired, resume=replace(mark, committed=offset))
        elapsed = time.monotonic() - start
        sent = confirm_metrics(device, path.name, upload, offset, path.stat().st_size)
        print(json.dumps({"threshold_pct": at, "before_crash_bytes": mark.committed, "port_changed": True,
                          "reused_bytes": offset, "payload_bytes": sent, "after_resume_s": round(elapsed, 3)}),
              flush=True)
        return result
