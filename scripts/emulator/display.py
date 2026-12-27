# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Check foreground screen status in the lab UI. Does not change device sleep settings."""

import re
import time

from .control import require


def switch(device):
    end = time.monotonic() + 10
    while time.monotonic() < end:
        controls = device.layout()
        matches = [n for n in controls if n.get("type") == "Toggle" and n.get("id") == "KeepTransferScreen"]
        require(len(matches) <= 1, "Ambiguous keep-screen switch")
        if matches:
            return matches[0]
        # Only scroll inside the lab settings panel. A small window may
        # initially have the diagnostics section below the fold.
        panels = [n for n in controls if n.get("type") == "Scroll"]
        require(len(panels) == 1, "Expected the lab settings page")
        x, y, right, bottom = map(int, re.findall(r"\d+", panels[0]["bounds"]))
        require(right - x >= 100 and bottom - y >= 300, "No scrollable region")
        mid, step = (x + right)//2, (bottom - y)//5
        device.shell(f"uitest uiInput swipe {mid} {bottom-step} {mid} {y+step} 750")
        time.sleep(.5)
    raise TimeoutError("Keep-screen setting not visible")


def enable(device):
    device.click(device.wait_for("设置", "Text"))
    toggle = switch(device)
    require(toggle.get("checked") == "false", "Expected keep-screen to be opt-in after restart")
    device.click(toggle)
    require(switch(device).get("checked") == "true", "Keep-screen setting did not change")
    device.click(device.wait_for("互传", "Text"))
    device.wait_for("粘贴口令")


def held(device):
    device.wait_for("亮屏中", "Text", seconds=5)


def released(device):
    end = time.monotonic() + 6
    while time.monotonic() < end:
        labels = {n.get("text", "") for n in device.layout() if n.get("type") == "Text"}
        if "最近传输" in labels and "亮屏中" not in labels:
            return
        time.sleep(.2)
    raise TimeoutError("Missing idle transfer panel or keep-screen was not released")
