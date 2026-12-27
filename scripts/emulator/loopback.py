# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Connect two throwaway instances without using any physical interface."""
import time

from .peer import require


def boot(peer):
    peer.command("init_node", {
        "data_dir": str(peer.root / "identity"), "receive_dir": str(peer.root / "inbox"),
        "nickname": peer.nickname, "discovery_port": 0,
    })
    peer.command("set_visibility", "invisible")


def link(sender, receiver, reverse):
    initiator, responder = (receiver, sender) if reverse else (sender, receiver)
    offer = responder.command("generate_qr_pairing", {"ttl_secs": 60})
    require(offer["addrs"] == ["127.0.0.1"], "Local benchmark expects a loopback-only peer")
    initiator.command("connect_via_qr", {"qr_uri": offer["qr_uri"]})
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        peers = sender.command("get_state")["connected_peers"]
        if len(peers) == 1 and bool(peers[0]["reverse"]) == reverse:
            return peers[0]
        time.sleep(.02)
    raise TimeoutError("No authenticated local connection")


def start_path(sender, receiver, source, peer):
    return sender.command("start_send_paths", {
        "port": peer["port"], "host": peer["host"], "target_nickname": receiver.nickname,
        "trusted_fp": peer["peer_fingerprint"], "paths": [str(source)], "trust_long_term": False,
    })["batch_id"]
