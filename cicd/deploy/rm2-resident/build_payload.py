"""Prepare the fixed RM2 resident payload for the Buddy package builder."""

import argparse
import hashlib
import io
import json
from pathlib import Path
import tarfile


HERE = Path(__file__).resolve().parent
LIB = "home/root/.local/lib/remarkable-buddies"
UNITS = "usr/lib/systemd/system"
SDK_FILES = {"profile.json", "libremarkable-resident.so", "LICENSE", "Dobby-LICENSE", "SHA256SUMS"}
QT_EDITOR_PLUGIN = "generic/libbuddyeditor.so"
QT_EDITOR_FILES = {"profile.json", "LICENSE", QT_EDITOR_PLUGIN, "SHA256SUMS"}
QT_EDITOR_POLICY = {
    "companion": "rm2-3.29.2.1-qt-editor-v1",
    "firmware": "3.29.2.1",
    "sdk_bundle_sha256": "ac015e66c7f6034050063781e27859c8013ab3a2b5db876889bbf42cfb220b4f",
    "kernel": "5.4.70-v1.6.4-rm11x",
    "stock_executable_sha256": "dec257e07b443685a612a058119a88ede6dcba5365b81e265180785851ada6cc",
}


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def read_verified(path, expected, limit):
    if not path.is_file() or path.is_symlink():
        raise ValueError(f"Expected a regular file at {path}")
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    if not 0 < len(data) <= limit or sha256(data) != expected:
        raise ValueError(f"Size or digest mismatch for {path}")
    return data


def sdk_bundle(path, bundle_sha256, stock_ui_sha256, *, qt_editor_preview=False):
    expected_files = QT_EDITOR_FILES if qt_editor_preview else SDK_FILES
    raw = read_verified(path, bundle_sha256, 8 * 1024 * 1024)
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:gz") as archive:
        files = archive.getmembers()
        if (
            len(files) != len(expected_files)
            or {member.name for member in files} != expected_files
            or any(not member.isreg() or not 0 < member.size <= 8 * 1024 * 1024 for member in files)
        ):
            raise ValueError("Unexpected native SDK bundle inventory")
        contents = {member.name: archive.extractfile(member).read() for member in files}
    profile = json.loads(contents["profile.json"])
    if profile["executable_sha256"] != stock_ui_sha256:
        raise ValueError("SDK bundle and RM2 recovery policy target different stock UI builds")
    if qt_editor_preview:
        if profile != {
            "schema": 1,
            "profile": "rm2-3.29.2.1-qt-editor-development-v1",
            "qt": "6.10.3",
            "executable_sha256": stock_ui_sha256,
            "plugin": "buddyeditor",
            "wire": 4,
        }:
            raise ValueError("Unexpected Qt editor development profile")
        names = ("profile.json", QT_EDITOR_PLUGIN, "LICENSE")
        expected_checksums = "".join(f"{sha256(contents[name])}  {name}\n" for name in names)
        if contents["SHA256SUMS"] != expected_checksums.encode("ascii"):
            raise ValueError("Unexpected Qt editor bundle checksums")
        # The supervisor compiles these same two pins into the ARM binary.
        for member, pin in (("profile.json", "qt-editor-profile.sha256"),
                            (QT_EDITOR_PLUGIN, "qt-editor-plugin.sha256")):
            if sha256(contents[member]) != (HERE / pin).read_text(encoding="ascii").strip():
                raise ValueError(f"{member} does not match the Buddy recovery pin in {pin}")
    return contents


def build(app, app_sha256, bundle, output, *, qt_editor_preview=False):
    binary = read_verified(app, app_sha256, 128 * 1024 * 1024)
    if binary[:6] != b"\x7fELF\x01\x01" or int.from_bytes(binary[18:20], "little") != 40:
        raise ValueError("The resident payload requires the ARMv7 Buddy executable")
    profile = json.loads((HERE / "policy.json").read_bytes())
    if qt_editor_preview:
        profile.update(QT_EDITOR_POLICY)
    bundle_sha256 = profile.pop("sdk_bundle_sha256")
    sdk = sdk_bundle(
        bundle, bundle_sha256, profile["stock_executable_sha256"], qt_editor_preview=qt_editor_preview
    )
    adapter = QT_EDITOR_PLUGIN if qt_editor_preview else "libremarkable-resident.so"
    adapter_path = f"qt-plugins/{adapter}" if qt_editor_preview else adapter
    buddy_unit = (HERE / "reader-buddy.service").read_bytes()
    helper_unit = (HERE / "reader-buddy-stock-recovery.service").read_bytes()
    for key in ("stock_executable_sha256", "stock_unit_sha256", "stock_dropin_sha256"):
        profile[key] = list(bytes.fromhex(profile[key]))
    profile.update(
        version=6,
        app_sha256=list(bytes.fromhex(app_sha256)),
        native_profile_sha256=list(hashlib.sha256(sdk["profile.json"]).digest()),
        adapter_sha256=list(hashlib.sha256(sdk[adapter]).digest()),
        buddy_unit_sha256=list(hashlib.sha256(buddy_unit).digest()),
        helper_unit_sha256=list(hashlib.sha256(helper_unit).digest()),
    )
    files = {
        f"{LIB}/reader-buddy": (binary, 0o755),
        f"{UNITS}/reader-buddy.service": (buddy_unit, 0o644),
        f"{UNITS}/reader-buddy-stock-recovery.service": (helper_unit, 0o644),
        f"{LIB}/resident-recovery.json": (
            (json.dumps(profile, sort_keys=True, separators=(",", ":")) + "\n").encode(),
            0o644,
        ),
        f"{LIB}/resident-profile.json": (sdk["profile.json"], 0o644),
        f"{LIB}/{adapter_path}": (sdk[adapter], 0o644),
        f"{LIB}/OpenSDK-LICENSE": (sdk["LICENSE"], 0o644),
    }
    if not qt_editor_preview:
        files[f"{LIB}/Dobby-LICENSE"] = (sdk["Dobby-LICENSE"], 0o644)
    output.mkdir()
    for name, (data, mode) in files.items():
        path = output / "root" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as stream:
            stream.write(data)
        path.chmod(mode)
    receipt = {
        "sdk_bundle_sha256": bundle_sha256,
        "files": {
            name: {"sha256": sha256(data), "bytes": len(data), "mode": mode}
            for name, (data, mode) in sorted(files.items())
        },
    }
    with (output / "payload.json").open("x", encoding="ascii", newline="\n") as stream:
        json.dump(receipt, stream, indent=2)
        stream.write("\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, required=True)
    parser.add_argument("--app-sha256", required=True)
    parser.add_argument("--bundle", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--qt-editor-preview", action="store_true")
    args = parser.parse_args()
    build(args.app, args.app_sha256, args.bundle, args.output, qt_editor_preview=args.qt_editor_preview)
