# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Isolated Windows WebView UI fixtures. No network listeners or user profile."""
from pathlib import Path
from tempfile import TemporaryDirectory
import argparse
import html
import json
import os
import re
import shutil
import subprocess

DESKTOP = Path(__file__).resolve().parents[1]
ROOT = DESKTOP.parents[1]
BROWSER = Path(os.environ.get("ProgramFiles(x86)", "C:/Program Files (x86)")) / "Microsoft/Edge/Application/msedge.exe"
QR_TOOL = ROOT / "core/target/debug/examples/qr_interop.exe"


def build_fixture(folder, qr_tool=QR_TOOL):
    assert BROWSER.is_file(), "Microsoft Edge not found"
    assert qr_tool.is_file(), "Build ztransfer-core --example qr_interop first"
    svg = subprocess.check_output([qr_tool], timeout=12).decode("utf8").splitlines()[15].split("\t", 1)[1]
    site = folder / "ui"
    shutil.copytree(DESKTOP / "ui", site)
    script = Path(__file__).with_name("browser-fixture.js").read_text("utf8")
    (site / "fixture.js").write_text("globalThis.fixtureSvg=" + json.dumps(svg) + ";\n" + script, "utf8")
    index = site / "index.html"
    page = index.read_text("utf8").replace('<script src="format.js"', '<script src="fixture.js" defer></script>\n  <script src="format.js"')
    index.write_text(page, "utf8")
    return index


def render(root, page, scene, width, height, out=None):
    args = [
        BROWSER, "--headless=new", "--disable-gpu", "--disable-extensions", "--no-first-run",
        "--disable-background-networking", "--no-default-browser-check", "--hide-scrollbars",
        "--force-device-scale-factor=1", "--virtual-time-budget=650",
        "--user-data-dir=" + str(root / "profile"),
        f"--window-size={width},{height}", "--dump-dom"
    ]
    if scene in ("dark", "hotrestore"):
        args.append("--force-dark-mode")
    if out:
        args.append(f"--screenshot={out / (scene + '.png')}")
    result = subprocess.run(
        [*args, page.as_uri() + "?" + scene], capture_output=True, timeout=24, check=False,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    dom = result.stdout.decode("utf8", "replace")
    match = re.search(r'data-test-result="([^"]+)"', dom)
    state = html.unescape(match.group(1)) if match else "no result"
    print(scene, width, height, state, result.returncode, flush=True)
    if not match:
        print(result.stderr.decode("utf8", "replace")[-260:])
    return result.returncode == 0 and state == "passed"


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path)
    p.add_argument("--qr-tool", type=Path, default=QR_TOOL)
    p.add_argument("scenes", nargs="*", default=["home", "busy", "empty", "small", "dark", "history", "pin", "decision", "settings", "flow", "zoom", "discard", "network", "hotmenu", "hotpc", "hotphone", "hotend", "hotfail", "hotrestore", "hotgate", "hotdeny", "hotaccept", "hotjoined", "hotlost", "hotmissing", "hotexpired", "reading", "rejoin", "lanonly", "autojoin", "autowait", "autoclose", "autostop", "automanual", "autopause", "autobusy", "autodenied", "autoambiguous"])
    args = p.parse_args()
    if args.output:
        args.output.mkdir(exist_ok=True,parents=True)
    with TemporaryDirectory(prefix="ztransfer-ui-",ignore_cleanup_errors=True) as tmp:
        root = Path(tmp)
        page = build_fixture(root, args.qr_tool)
        results = []
        for scene in args.scenes:
            if not re.fullmatch("[a-z]+", scene):
                raise ValueError("invalid fixture name")
            size = {"autowait":(780,560),"autodenied":(780,560),"small":(780,560), "hotpc":(780,560), "hotphone":(810,580), "hotexpired":(780,560), "hotjoined":(810,580), "history":(850,690), "busy":(960,760), "empty":(1040,740)}.get(scene,(1040,740))
            results.append(render(root,page,scene,*size,args.output))
    return 0 if all(results) else 1


if __name__=="__main__":
    raise SystemExit(main())
