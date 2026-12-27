# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Prepare an isolated unsigned DevEco project. No signing files or built modules."""

import argparse
import json
from pathlib import Path
import shutil
import tempfile

REPO = Path(__file__).resolve().parents[2]
SOURCE = REPO / "apps/harmony"
BUNDLE = "org.ztransfer.harmony.lab"
MAIN = "entry/src/main"
ALLOW = (
    "hvigorfile.ts",
    "hvigor/hvigor-config.json5",
    "oh-package.json5",
    "entry/build-profile.json5",
    "entry/hvigorfile.ts",
    "entry/oh-package.json5",
    "entry/oh-package-lock.json5",
    f"{MAIN}/cpp/types/libztransfer_napi/index.d.ts",
    f"{MAIN}/cpp/types/libztransfer_napi/oh-package.json5",
    f"{MAIN}/module.json5",
)
TREES = {
    "AppScope/resources": {".json", ".png", ".svg"},
    f"{MAIN}/ets": {".ets", ".ts"},
    f"{MAIN}/resources": {".json", ".png", ".svg"},
}


def plain(path):
    if not path.is_file() or path.is_symlink() or path.resolve() != path.absolute():
        raise ValueError(f"Expected regular file at {path.relative_to(REPO)}")
    return path


def load(relative):
    return json.loads(plain(SOURCE / relative).read_text("utf-8-sig"))


def save(path, data):
    path.parent.mkdir(exist_ok=True, parents=True)
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def prepare(simulate_hotspot=False):
    app = load("AppScope/app.json5")
    if app["app"]["bundleName"] != BUNDLE.removesuffix(".lab"):
        raise ValueError("Unexpected production bundle identifier")
    app["app"]["bundleName"] = BUNDLE
    # Never copy local signing configuration to the test build directory.
    source = load("build-profile.json5")
    default = next(p for p in source["app"]["products"] if p["name"] == "default")
    product = {k: default[k] for k in ("name", "runtimeOS", "compatibleSdkVersion", "targetSdkVersion") if k in default}
    profile = {
        "app": {"signingConfigs": [], "products": [product], "buildModeSet": [{"name": "debug"}]},
        "modules": [{"name": "entry", "srcPath": "./entry",
                     "targets": [{"name": "default", "applyToProducts": ["default"]}]}],
    }
    artifacts = REPO / "test-artifacts"
    artifacts.mkdir(exist_ok=True)
    if artifacts.resolve() != artifacts.absolute():
        raise ValueError("Refusing to use a linked test-artifacts directory")
    dest = Path(tempfile.mkdtemp(prefix="emulator-", dir=artifacts))
    save(dest / "AppScope/app.json5", app)
    save(dest / "build-profile.json5", profile)
    for rel in ALLOW:
        (dest / rel).parent.mkdir(exist_ok=True, parents=True)
        shutil.copyfile(plain(SOURCE / rel), dest / rel)
    for tree, extensions in TREES.items():
        for path in (SOURCE / tree).rglob("*"):
            if path.suffix.lower() in extensions and "oh_modules" not in path.parts:
                out = dest / path.relative_to(SOURCE)
                out.parent.mkdir(exist_ok=True, parents=True)
                shutil.copyfile(plain(path), out)
    for rel in ("AppScope/resources/base/element/string.json", f"{MAIN}/resources/base/element/string.json"):
        labels = load(rel)
        for key in labels["string"]:
            if key["name"] in ("app_name", "EntryAbility_label"):
                key["value"] = "ZTransfer Lab"
        save(dest / rel, labels)
    if simulate_hotspot:
        # Only an unsigned .lab copy gets this deterministic, non-RF driver.
        import runpy
        fixture = runpy.run_path(str(plain(Path(__file__).with_name("radio_fixture.py"))))
        fixture["install_driver"](dest)
    return dest


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--simulate-hotspot", action="store_true")
    print(prepare(parser.parse_args().simulate_hotspot).name)
