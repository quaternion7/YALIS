#!/usr/bin/env python3
"""Wrap a verified native build in the desktop distribution format."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tarfile
import tempfile


from package import RUNTIMES, TARGETS

ROOT = Path(__file__).resolve().parents[1]


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def assemble(bundle, output, notices=None):
    manifest = json.loads((bundle / "manifest.json").read_text())
    platform = manifest["platform"]
    names = RUNTIMES[platform]
    version = manifest["version"]
    revision = manifest["revision"]
    if (manifest["project"] != "YALIS" or manifest["schema"] != 1 or
            manifest["target"] not in TARGETS[platform] or
            manifest["profile"] != "release" or manifest["dirty"] or
            not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?", version) or
            not re.fullmatch("[0-9a-f]{40}|[0-9a-f]{64}", revision)):
        raise ValueError("Expected a versioned, clean desktop build")
    output.mkdir(parents=True, exist_ok=True)
    label = f"YALIS-{version}-{platform}-x86_64"
    with tempfile.TemporaryDirectory(dir=output) as temporary:
        stage = Path(temporary) / label
        stage.mkdir()
        for name in names:
            source = bundle / name
            if source.is_symlink() or not source.is_file():
                raise ValueError(f"Invalid runtime file: {name}")
            copied = Path(shutil.copy2(source, stage / name))
            if digest(copied) != manifest["files"][name]:
                raise ValueError(f"Runtime digest mismatch: {name}")
        if notices is not None:
            shutil.copyfile(notices, stage / "THIRD-PARTY.txt")
        icon = ROOT / "assets/branding/dark/yalis-48.png"
        if platform == "linux":
            shutil.copy2(ROOT / "tools/install-linux-user.sh", stage / "setup")
            shutil.copyfile(icon, stage / "yalis.png")
            (stage / "BUILD").write_text(f"{version} {revision}\n", newline="\n")
            for name in (*names, "setup"):
                (stage / name).chmod(0o755)
            checks = [f"{digest(p)}  {p.name}\n" for p in sorted(stage.iterdir())]
            (stage / "SHA256SUMS").write_text("".join(checks), newline="\n")
            artifact = Path(temporary) / (label + ".tar.gz")
            with tarfile.open(artifact, "w:gz") as archive:
                def neutral_owner(info):
                    info.uid = info.gid = 0
                    info.uname = info.gname = ""
                    return info
                archive.add(stage, arcname=label, filter=neutral_owner)
        else:
            shutil.copy2(ROOT / "packaging/windows/maintenance.ps1", stage)
            png = icon.read_bytes()
            entry = struct.pack("<BBBBHHII", 48, 48, 0, 0, 1, 32, len(png), 22)
            (stage / "yalis.ico").write_bytes(struct.pack("<HHH", 0, 1, 1) + entry + png)
            inventory = {"project": "YALIS", "version": version, "revision": revision,
                         "files": {p.name: digest(p) for p in sorted(stage.iterdir())}}
            (stage / "install.json").write_text(json.dumps(inventory, indent=2) + "\n", newline="\n")
            artifact = Path(temporary) / (label + "-setup.exe")
            prefix = "/" if os.name == "nt" else "-"
            subprocess.run(["makensis", f"{prefix}DOUTFILE={artifact.resolve()}",
                            f"{prefix}DPAYLOAD={stage.resolve()}",
                            str(ROOT / "packaging/windows/setup.nsi")], check=True)
        final = output / artifact.name
        artifact.replace(final)
        return final


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path)
    parser.add_argument("--output", type=Path, default=ROOT / "dist")
    parser.add_argument("--notices", type=Path, help="Include third-party notices in the installed app")
    args = parser.parse_args()
    print(assemble(args.bundle, args.output, args.notices))
