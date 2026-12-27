# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Narrow UI controls for ZTransfer Lab on a local DevEco x86_64 emulator."""

import json
import re
import secrets
import subprocess
import time

from .prepare import BUNDLE


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def center(node):
    points = re.fullmatch(r"\[(\d+),(\d+)]\[(\d+),(\d+)]", node.get("bounds", ""))
    require(points, "Unexpected control bounds")
    left, top, right, bottom = map(int, points.groups())
    require(left < right and top < bottom, "Control is outside the visible area")
    return f"{(left + right) // 2} {(top + bottom) // 2}"


def flatten(tree):
    yield tree["attributes"]
    for child in tree["children"]:
        yield from flatten(child)


def named(nodes, label, kind="Button"):
    matches = [n for n in nodes if n.get("type") == kind and n.get("text") == label]
    require(len(matches) <= 1, "Ambiguous lab control")
    return matches[0] if matches else None


class Emulator:
    def __init__(self, hdc, target):
        require(re.fullmatch(r"127\.0\.0\.1:[1-9]\d{0,4}", target)
                and int(target.split(":")[1]) <= 65535, "Use a local DevEco target")
        self.prefix = [str(hdc), "-t", target]
        self.temp = "/data/local/tmp/zt-lab-" + secrets.token_hex(12) + ".json"
        self.check()

    def command(self, *args, timeout=12):
        try:
            p = subprocess.run([*self.prefix, *args], stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE, timeout=timeout, check=False)
        except subprocess.TimeoutExpired:
            # Never forward hdc's complete command or stdout to the console.
            raise TimeoutError("hdc did not respond in time") from None
        require(p.returncode == 0, "hdc operation failed")
        return p.stdout.decode("utf-8", "replace").strip()

    def check(self):
        require(self.shell("param get const.product.model") == "emulator"
                and self.shell("uname -m") == "x86_64", "Expected the local x86_64 emulator")

    def shell(self, cmd):
        return self.command("shell", cmd)

    def stop_private(self):
        self.check()
        if not self.shell("pidof " + BUNDLE):
            return
        self.shell("aa force-stop " + BUNDLE)
        end = time.monotonic() + 6
        while time.monotonic() < end:
            if not self.shell("pidof " + BUNDLE):
                return
            time.sleep(.15)
        raise TimeoutError("Previous lab process did not exit")

    def install(self, hap):
        self.stop_private()
        text = self.command("install", "-r", str(hap), timeout=90).lower()
        require("success" in text and "fail" not in text and "error" not in text, "Lab install failed")
        # A replacement can outlive hdc's success reply. Do not race the first
        # launch or force-stop an absent process. Launch failures still fail.
        time.sleep(2.5)

    def layout(self):
        msg = self.shell(f"uitest dumpLayout -b {BUNDLE} -p {self.temp}")
        if "saved" not in msg:
            return []
        try:
            tree = json.loads(self.shell("cat " + self.temp))
            return list(flatten(tree))
        except (json.JSONDecodeError, TypeError, KeyError):
            raise RuntimeError("Unreadable lab UI tree") from None
        finally:
            self.shell("rm -f " + self.temp)

    def wait_for(self, label, kind="Button", seconds=12):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            node = named(self.layout(), label, kind)
            if node and str(node.get("enabled", "true")).lower() == "true":
                return node
            time.sleep(.2)
        raise TimeoutError("Lab control unavailable " + label)

    def click(self, node):
        require(node and str(node.get("enabled", "true")).lower() == "true", "Inactive control")
        self.shell("uitest uiInput click " + center(node))
        time.sleep(.25)

    def open_private(self):
        self.stop_private()
        require("success" in self.shell(f"aa start -b {BUNDLE} -a EntryAbility"), "Cannot start lab")
        self.wait_for("粘贴口令")
        # The footer is below the fold on phones with a populated history.
        # Assert the selected value in Settings and in the consent card.
        self.click(self.wait_for("设置", "Text"))
        self.click(self.wait_for("隐藏"))
        self.click(self.wait_for("应用内"))
        self.wait_for("应用内的文件可从记录另存。卸载或清除应用数据会删除这些文件。", "Text")
        self.click(self.wait_for("互传", "Text"))
        self.wait_for("本机已隐藏", "Text")

    def enter_offer(self, uri, hotspot=None):
        if hotspot:
            match = re.fullmatch(
                r"ztransfer://hotspot/v1\?h=(pc|phone)&s=(DIRECT-[A-HJ-NP-Z2-9]{2}-ZTransfer-[A-HJ-NP-Z2-9]{6})"
                r"&k=[A-HJ-NP-Z2-9]{20}&f=[a-f\d]{64}&t=[a-f\d]{64}&p=\d{1,5}&e=\d{10}", uri, re.ASCII)
            require(match and match[1] == hotspot, "Hotspot QR role or syntax mismatch")
        else:
            require(re.fullmatch(r"ztransfer://qr/v1\?[\w%&=.,:-]+", uri, re.ASCII), "Unexpected QR format")
        self.click(self.wait_for("粘贴口令"))
        fields = [n for n in self.layout() if n["type"] == "TextInput"]
        require(len(fields) == 1, "Expected one QR input")
        # On loaded emulators long QR text may take ~18s to type. This
        # call is not idempotent. Give it a separate deadline, never retry.
        self.command("shell", f"uitest uiInput inputText {center(fields[0])} '{uri}'", timeout=35)
        time.sleep(.45)
        controls = self.layout()
        require(named(controls, uri, "TextInput"), "Could not paste the lab offer")
        self.click(named(controls, "连接并发送" if hotspot == "phone" else "确认连接"))
        if hotspot:
            title = "由手机开启临时热点？" if hotspot == "phone" else "加入电脑临时热点？"
            self.wait_for(title, "Text")
            controls = self.layout()
            require(any(match[2] in n.get("text", "") for n in controls), "Different network than our ephemeral offer")
            action = "开启并发送" if hotspot == "phone" else "确认加入"
            self.click(named(controls, action, "Text"))

    def end_hotspot(self):
        self.click(self.wait_for("结束热点"))
        self.wait_for("结束热点直传？", "Text")
        self.click(self.wait_for("结束", "Text"))
        self.wait_for("粘贴口令")
        deadline = time.monotonic() + 7
        while time.monotonic() < deadline:
            controls = self.layout()
            if controls and not any(n.get("text", "").startswith("DIRECT-") for n in controls):
                return
            time.sleep(.2)
        raise TimeoutError("Temporary connection not released")

    def digest(self, name):
        require(re.fullmatch(r"ztlab-[a-f0-9]{16}\.bin", name), "Unexpected fixture path")
        path = "data/storage/el2/base/haps/entry/files/ZTransferReceived/" + name
        output = self.command("shell", "-b", BUNDLE, "sha256sum " + path, timeout=90)
        result = re.fullmatch(r"([a-f0-9]{64})\s+" + re.escape(path), output)
        require(result, "Cannot independently hash the lab receipt")
        return result[1]

    def stage_receipt(self, name):
        require(re.fullmatch(r"ztlab-[a-f0-9]{16}\.bin", name), "Unexpected receipt")
        self.click(self.wait_for("记录", "Text"))
        title = self.wait_for(name, "Text")
        y = int(center(title).split()[1])
        height = list(map(int, re.findall(r"\d+", title["bounds"])))
        controls = self.layout()
        actions = sorted(
            (int(center(x).split()[1]), x) for x in controls
            if x.get("text") == "加入发送" and x["type"] == "Button"
            and 0 < int(center(x).split()[1]) - y < 6 * (height[3] - height[1])
        )
        require(actions, "No action for the received test file")
        self.click(actions[0][1])
        self.wait_for("清空")
        controls = self.layout()
        labels = [x.get("text", "") for x in controls]
        require(any(t.strip() == "1 项" for t in labels) and name in labels, "Expected a single selected fixture")

    def send_receipt(self, name, nickname):
        self.stage_receipt(name)
        controls = self.layout()
        labels = [x.get("text", "") for x in controls]
        # Other devices can be visible nearby. Match the random test name
        # and the disconnect/send pair on that exact connected row.
        peer = named(controls, nickname, "Text")
        require(peer and any(t.startswith("已连接") for t in labels), "Expected the same lab device")
        bounds = list(map(int, re.findall(r"\d+", peer["bounds"])))
        peer_y = int(center(peer).split()[1])
        row = [n for n in controls if n["type"] == "Button" and n.get("text") in ("发送","断开")
               and abs(int(center(n).split()[1])-peer_y) < (bounds[3]-bounds[1])]
        require(len(row) == 2 and named(row, "断开"), "Not the connected lab row")
        self.click(named(row, "发送"))
