"""Construct the APK file inventory from the frozen source-build inputs."""

import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import runpy
import shutil
import tempfile

from abi import verify_drive_client_id
from apk_contract import (DRIVE_CLIENT_ID_ENV, ORDINARY_BINARY, RM1_BINARY, RM1_PROFILE,
                          RM2_PROFILE, RM2_QT_TAG, canonical, require, rm2_tools)


LICENSE = "usr/share/remarkable-buddies/LICENSE"
METADATA = "usr/share/remarkable-buddies/build.json"
ORDINARY_FILES = {ORDINARY_BINARY: 0o755, LICENSE: 0o644, METADATA: 0o644}
QT_PINS = ("qt-editor-profile.sha256", "qt-editor-plugin.sha256")
TOOL_FILES = ("build_payload.py", "policy.json", "reader-buddy.service",
              "reader-buddy-stock-recovery.service", "qt-editor-policy.json", *QT_PINS)
BUNDLE_FILE = "rm2-native-bundle.tar.gz"


def stage_resident_tools(modules, source, sdk_tag):
    tools = rm2_tools()
    staged = modules / "rm2-resident"
    staged.mkdir()
    for name in TOOL_FILES:
        shutil.copyfile(tools / name, staged / name)
    if sdk_tag == RM2_QT_TAG:
        # These two hashes are compiled into the selected Buddy executable.
        for name in QT_PINS:
            pin = source / "cicd" / "deploy" / "rm2-resident" / name
            require(pin.is_file() and not pin.is_symlink() and
                    pin.read_text(encoding="ascii").strip() == (staged / name).read_text(encoding="ascii").strip(),
                    f"release and staged Qt editor pins disagree: {name}")


def selected_bundle(inputs, build):
    bundle = inputs / BUNDLE_FILE
    present = bundle.exists() or bundle.is_symlink()
    resident = build["build"]["profile"] == RM2_PROFILE
    require(resident == (present and build["target"]["apk_arch"] == "armv7"),
            "resident option and pinned SDK bundle must agree")
    return bundle if resident else None


def directories(layout):
    return {str(parent) for path in layout for parent in PurePosixPath(path).parents
            if str(parent) != "."}


def copy_input(origin, destination, limit, mode, epoch):
    require(origin.is_file() and not origin.is_symlink(), "regular internal build input")
    with origin.open("rb") as source:
        data = source.read(limit + 1)
    require(0 < len(data) <= limit, "input file bound")
    destination.parent.mkdir(parents=True, exist_ok=True)
    with destination.open("xb") as output:
        output.write(data)
    destination.chmod(mode)
    os.utime(destination, (epoch, epoch))
    return {"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}


def prepare(source, build, bundle, tree):
    """Return the expected hashes and modes and materialize the exact package tree."""
    resident = build["build"]["profile"] == RM2_PROFILE
    require(not resident or bundle is not None, "resident build requires pinned SDK bundle")
    tree.mkdir()
    tree.chmod(0o755)
    epoch = build["source"]["epoch"]
    maintenance = build["build"]["profile"] == RM1_PROFILE
    metadata_root = PurePosixPath(RM1_BINARY).parent
    license_path = str(metadata_root / "LICENSE") if maintenance else LICENSE
    metadata_path = str(metadata_root / "build.json") if maintenance else METADATA
    layout = {license_path: 0o644, metadata_path: 0o644}
    expected = {
        license_path: copy_input(source / "LICENSE", tree / license_path, 65536, 0o644, epoch),
        metadata_path: copy_input(source / "build.json", tree / metadata_path, 65536, 0o644, epoch),
    }
    require((tree / metadata_path).read_bytes() == canonical(build), "canonical build metadata")
    binary = build["binary"]
    if resident:
        assemble = runpy.run_path(str(rm2_tools() / "build_payload.py"))["build"]
        with tempfile.TemporaryDirectory(dir=tree.parent) as temporary:
            output = Path(temporary) / "payload"
            assemble(source / "reader-buddy", binary["sha256"], bundle, output,
                     qt_editor_preview=build["sdk"]["tag"] == RM2_QT_TAG)
            files = json.loads((output / "payload.json").read_bytes())["files"]
            for path, record in files.items():
                mode = record["mode"]
                expected[path] = copy_input(output / "root" / path, tree / path,
                                            record["bytes"], mode, epoch)
                require(expected[path] == {"bytes": record["bytes"], "sha256": record["sha256"]},
                        "resident payload input correspondence")
                layout[path] = mode
    else:
        path = RM1_BINARY if maintenance else ORDINARY_BINARY
        layout[path] = 0o755
        expected[path] = copy_input(source / "reader-buddy", tree / path, 134217728, 0o755, epoch)
        if maintenance:
            verify_drive_client_id(tree / path, build["build"]["environment"][DRIVE_CLIENT_ID_ENV])
    require(expected[binary["path"]] == {"bytes": binary["bytes"], "sha256": binary["sha256"]},
            "actual executable identity")
    for directory in directories(layout):
        path = tree / directory
        path.chmod(0o755)
        os.utime(path, (epoch, epoch))
    return expected, layout
