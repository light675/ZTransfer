# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""Verify local debug HAPs or the APP and symbols prepared for cloud signing.

Strip removes symbols and changes the ELF header. Compare every allocated
section (including executable code and read-only strings), not file size.
No device access. Does not read or modify the project's signing config.
"""
import argparse
import hashlib
import io
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import zipfile

ABIS = {"arm64-v8a": 183, "x86_64": 62}
LOCAL_BUNDLE = "org.ztransfer.harmony"
STORE_BUNDLE = "com.light675.ztransfer"
ROOT = Path(__file__).resolve().parents[1]


def require(condition, problem):
    if not condition:
        raise ValueError(problem)


def allocated_sections(data, machine):
    require(len(data) >= 64 and data[:6] == b"\x7fELF\x02\x01", "Not ELF64 little-endian")
    require(struct.unpack_from("<H", data, 18)[0] == machine, "Unexpected ELF processor")
    offset = struct.unpack_from("<Q", data, 40)[0]
    size, count, strings = struct.unpack_from("<HHH", data, 58)
    require(size == 64 and 0 < strings < count <= 4096 and offset + count * size <= len(data),
            "Invalid ELF section directory")
    table = [struct.unpack_from("<IIQQQQIIQQ", data, offset + i * size) for i in range(count)]
    start, length = table[strings][4:6]
    require(start + length <= len(data), "Invalid ELF string table")
    names = data[start:start + length]
    result = {}
    for index, kind, flags, address, pos, length, *_ in table:
        if not flags & 2:  # SHF_ALLOC
            continue
        require(index < len(names), "Bad section name offset")
        name = names[index:names.index(b"\0", index)].decode("ascii")
        require(name and name not in result, "Duplicate or missing allocated section")
        if kind == 8:  # SHT_NOBITS, for example .bss
            digest = None
        else:
            require(pos + length <= len(data), "Truncated allocated section")
            digest = hashlib.sha256(memoryview(data)[pos:pos+length]).digest()
        result[name] = (kind, flags, address, length, digest)
    require(".text" in result and ".rodata" in result, "Native code or data missing")
    return result


def read_member(z, name):
    require(z.namelist().count(name) == 1, "Missing or duplicate " + name)
    require(z.getinfo(name).file_size <= 128 * 1024 * 1024, "Oversized HAP entry")
    return z.read(name)


def verify_release(project, app, abc):
    """Compare independent app, module, native and compiled UI identities."""
    version = app["versionName"]
    for name in ("oh-package.json5", "entry/oh-package.json5",
                 "entry/src/main/cpp/types/libztransfer_napi/oh-package.json5"):
        obj = json.loads((project / name).read_text(encoding="utf-8-sig"))
        require(obj.get("version") == version, "Version mismatch for " + name)
    require(("ZTransfer " + version).encode("ascii") + b"\0" in abc,
            "ArkTS build label did not match AppScope. Rebuild the full application.")
    return f"ZTBridge/{version}/v1".encode("ascii")


def verify_contents(project, hap, *, symbols=None):
    release = symbols is not None
    expected_bundle = STORE_BUNDLE if release else LOCAL_BUNDLE
    config = json.loads((project / "AppScope/app.json5").read_text(encoding="utf-8"))["app"]
    with zipfile.ZipFile(hap) as z:
        manifest = json.loads(read_member(z, "module.json"))
        app = manifest["app"]
        require(config["bundleName"] == STORE_BUNDLE, "AppScope must use the registered bundle")
        require(app["bundleName"] == expected_bundle, "Wrong bundle for this product")
        require(app["debug"] is (not release) and app["buildMode"] == ("release" if release else "debug"),
                "Wrong build mode for this product")
        for field in ("versionCode", "versionName"):
            require(app[field] == config[field], "Version mismatch for " + field)
        abc = read_member(z, "ets/modules.abc")
        fixtures = (b"ZT-LAB-RADIO-V1", b"ztvm-cachecase-", b"ZT-TEST-STALE-DROP-", b"ZT-TEST-SCREEN-DENIED-")
        require(not any(marker in abc for marker in fixtures),
                "Laboratory fixture in production bundle")
        if app["versionCode"] >= 1000800:
            permissions = {item["name"] for item in manifest["module"]["requestPermissions"]}
            require({"ohos.permission.INTERNET", "ohos.permission.GET_WIFI_INFO",
                     "ohos.permission.SET_WIFI_INFO"} <= permissions, "Missing Wi-Fi capability")
            require(b"createGroup" in abc and b"connectToCandidateConfigWithUserAction" in abc,
                    "Expected the system Wi-Fi adapter in the application")
        marker = verify_release(project, app, abc) if app["versionCode"] >= 1000804 else None
        code_digest = hashlib.sha256(abc).digest()
        for abi, machine in ABIS.items():
            name = f"libs/{abi}/libztransfer_napi.so"
            built = (read_member(symbols, f"entry/{abi}/libztransfer_napi.so") if release
                     else (project / "entry" / name).read_bytes())
            packaged = read_member(z, name)
            if marker is not None:
                require(marker in packaged, f"Stale native build for {abi}. Rebuild both Rust ABIs.")
            require(allocated_sections(built, machine) == allocated_sections(packaged, machine),
                    f"{abi} library does not match the build. Rebuild both Rust ABIs before packaging.")
        print(expected_bundle, app["versionName"], "arm64-v8a + x86_64 native code verified")
        return code_digest


def verify_store(project, package):
    """Check the AppGallery envelope as well as the embedded entry HAP."""
    symbols = package.parent / "symbol/release/app-symbol.zip"
    with zipfile.ZipFile(package) as app, zipfile.ZipFile(symbols) as native:
        require(app.testzip() is None and native.testzip() is None, "Damaged APP or symbols")
        summary = json.loads(read_member(app, "pack.info"))["summary"]
        config = json.loads((project / "AppScope/app.json5").read_text("utf-8"))["app"]
        require(summary["app"]["bundleName"] == STORE_BUNDLE, "Unregistered APP bundle")
        version = summary["app"]["version"]
        require(version["code"] == config["versionCode"] and version["name"] == config["versionName"],
                "APP version does not match AppScope")
        require([n for n in app.namelist() if n.endswith(".hap")] == ["entry-default.hap"],
                "Expected exactly one entry HAP")
        verify_contents(project, io.BytesIO(read_member(app, "entry-default.hap")), symbols=native)
    print("Release APP and symbols verified. Cloud signing is a separate step.")


def verify_signature(sdk, signed):
    home = sdk.resolve().parent
    java = home / "jbr/bin/java.exe"
    jar = sdk / "default/openharmony/toolchains/lib/hap-sign-tool.jar"
    require(java.is_file() and jar.is_file(), "Missing local DevEco signing tools")
    with tempfile.TemporaryDirectory(prefix="zt-verify-", dir=ROOT / "core/target") as folder:
        chain = Path(folder) / "chain.cer"
        profile = Path(folder) / "profile.p7b"
        proc = subprocess.run([str(java), "-jar", str(jar), "verify-app", "-inFile", str(signed),
                               "-outCertChain", str(chain), "-outProfile", str(profile)],
                              cwd=folder, capture_output=True, timeout=60, check=False)
        require(proc.returncode == 0 and chain.is_file() and chain.stat().st_size > 0
                and profile.is_file() and LOCAL_BUNDLE.encode() in profile.read_bytes(),
                "Local verify-app failed or the profile belongs to a different bundle")
    print("Signed debug HAP verified locally. Device authorization must match the local profile.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    shape = parser.add_mutually_exclusive_group()
    shape.add_argument("--signed", action="store_true")
    shape.add_argument("--release", action="store_true", help="Verify the default Release APP before upload")
    parser.add_argument("--sdk", type=Path, help="DevEco Studio SDK directory on Windows")
    args = parser.parse_args()
    project = ROOT / "apps/harmony"
    if args.release:
        package = project / "build/outputs/default/harmony-default-unsigned.app"
        verify_store(project, package)
        print(hashlib.sha256(package.read_bytes()).hexdigest(), package)
        return
    out = project / "entry/build/local/outputs/default"
    hap = out / "entry-default-unsigned.hap"
    expected = verify_contents(project, hap)
    if args.signed:
        require(args.sdk, "Provide --sdk to verify signing")
        hap = out / "entry-default-signed.hap"
        require(verify_contents(project, hap) == expected, "Signed and unsigned ArkTS code differs")
        verify_signature(args.sdk, hap)
    print(hashlib.sha256(hap.read_bytes()).hexdigest(), hap)


if __name__ == "__main__":
    main()
