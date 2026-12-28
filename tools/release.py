#!/usr/bin/env python3
"""Prepare a desktop release from a tag or verify a signed offline candidate."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import tomllib

from distribute import assemble, digest
from package import RUNTIMES, TARGETS
from release_notices import ROOT, inventory

VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?")
REVISION = re.compile(r"[0-9a-f]{40}(?:[0-9a-f]{24})?")
NSIS = {"modern-wizard.bmp", "nsDialogs.dll", "System.dll", "nsExec.dll", "Uninstall.exe"}


def filenames(platform, version):
    label = f"YALIS-{version}-{platform}-x86_64"
    return {"installer": label + (".tar.gz" if platform == "linux" else "-setup.exe"),
            "notices": label + "-notices.txt", "sbom": label + ".cdx.json"}


def check(condition, message):
    if not condition:
        raise ValueError(message)


def provenance(tag):
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    check(VERSION.fullmatch(version) and tag == "v" + version, "Tag must match the workspace version")

    def git(*args):
        return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()

    revision = git("rev-parse", "--verify", f"refs/tags/{tag}^{{commit}}")
    check(revision == git("rev-parse", "HEAD") and not git("status", "--porcelain"),
          "Check out a clean tree at the release tag")
    return version, revision


COMPATIBILITY = {"linux": "x86-64 Linux, glibc 2.36, X11 or experimental Plasma Wayland with XWayland",
                 "windows": "x64 Windows 10 or later"}
SYSTEM_DLLS = set("""
    advapi32 bcrypt bcryptprimitives cfgmgr32 combase comctl32 dwmapi gdi32 imm32 kernel32
    mmdevapi ntdll ole32 oleaut32 opengl32 shell32 shlwapi user32 uxtheme winmm ws2_32
""".split())


def check_native(bundle, platform):
    for name in RUNTIMES[platform]:
        image = str(bundle / name)
        output = subprocess.check_output(["objdump", "-p", image], text=True)
        if platform == "windows":
            check("file format pei-x86-64" in output, f"Unexpected Windows architecture: {name}")
            dlls = re.findall(r"DLL Name: (.+)", output.lower(), re.I)
            check(dlls, f"Missing Windows import table for {name}")
            unknown = sorted({n for n in dlls if not n.startswith(("api-ms-win-", "ext-ms-win-"))
                              and n.removesuffix(".dll") not in SYSTEM_DLLS})
            check(not unknown, f"Review native DLL dependencies for {name}: {unknown}")
        else:
            check("file format elf64-x86-64" in output, f"Unexpected Linux architecture: {name}")
            versions = [tuple(map(int, v.split("."))) for v in re.findall(r"GLIBC_([0-9.]+)", output)]
            check(versions and max(versions) <= (2, 36), f"glibc requirement exceeds 2.36: {name}")


def contents(artifact, platform, version):
    runtimes = set(RUNTIMES[platform])
    if platform == "linux":
        root = f"YALIS-{version}-linux-x86_64"
        names = runtimes | {"THIRD-PARTY.txt", "BUILD", "setup", "SHA256SUMS", "yalis.png"}
        with tarfile.open(artifact, "r:gz") as archive:
            members = archive.getmembers()
            expected = {root} | {root + "/" + n for n in names}
            check(len(members) == len(expected) and {m.name for m in members} == expected,
                  "Unexpected Linux archive contents")
            check(archive.getmember(root).isdir(), "Invalid Linux archive root")
            data = {}
            for n in names:
                m = archive.getmember(root + "/" + n)
                check(m.isfile() and (n not in runtimes | {"setup"} or m.mode & 0o100),
                      f"Invalid archive member: {n}")
                data[n] = archive.extractfile(m).read()
            checks = "".join(f"{hashlib.sha256(data[n]).hexdigest()}  {n}\n"
                             for n in sorted(names - {"SHA256SUMS"}))
            check(checks.encode() == data["SHA256SUMS"], "Linux inventory mismatch")
            return data
    names = runtimes | {"THIRD-PARTY.txt", "install.json", "maintenance.ps1", "yalis.ico"}
    listing = subprocess.check_output(["7z", "l", "-slt", "-ba", str(artifact)], text=True)
    paths = re.findall(r"^Path = (.+)$", listing, re.M)
    expected = {"$PLUGINSDIR/" + n for n in names | NSIS}
    check(set(paths) == expected and len(paths) == len(expected), "Unexpected Windows installer contents")
    data = {n: subprocess.check_output(["7z", "x", "-so", str(artifact), "$PLUGINSDIR/" + n])
            for n in names}
    internal = json.loads(data["install.json"])
    hashes = {n: hashlib.sha256(b).hexdigest() for n, b in data.items() if n != "install.json"}
    check(internal["files"] == hashes, "Windows inventory mismatch")
    return data


def inspect(folder, platform, manifest, version, revision):
    names = filenames(platform, version)
    check(manifest["target"] in TARGETS[platform], "Unexpected target")
    check(manifest["compatibility"] == COMPATIBILITY[platform], "Unexpected compatibility baseline")
    files = manifest["files"]
    check(set(files) == set(names.values()), "Unexpected release filenames")
    for filename, stats in files.items():
        p = folder / filename
        check(p.is_file() and not p.is_symlink() and p.stat().st_size == stats["size"]
              and digest(p) == stats["sha256"], f"Size or digest mismatch: {filename}")
    data = contents(folder / names["installer"], platform, version)
    if platform == "linux":
        check(data["BUILD"].decode() == f"{version} {revision}\n", "Linux build identity mismatch")
    else:
        identity = json.loads(data["install.json"])
        check((identity["project"], identity["version"], identity["revision"]) == ("YALIS", version, revision),
              "Windows build identity mismatch")
    hashes = {n: hashlib.sha256(data[n]).hexdigest() for n in RUNTIMES[platform]}
    check(hashes == manifest["runtimes"], "Native executable digest mismatch")
    check(data["THIRD-PARTY.txt"] == (folder / names["notices"]).read_bytes(), "Installed notices differ")
    bom = json.loads((folder / names["sbom"]).read_bytes())
    meta = bom["metadata"]
    check(bom["bomFormat"] == "CycloneDX" and bom["components"] and meta["component"]["version"] == version
          and {p["name"]: p["value"] for p in meta["properties"]} ==
          {"yalis:revision": revision, "yalis:target": manifest["target"]}, "SBOM identity mismatch")


def prepare(bundles, output, tag):
    version, revision = provenance(tag)
    check(not output.exists(), "Select a new output directory")
    output.parent.mkdir(parents=True, exist_ok=True)
    release = {"schema": 1, "project": "YALIS", "tag": tag, "version": version,
               "revision": revision, "platforms": {}}
    with tempfile.TemporaryDirectory(dir=output.parent) as work:
        folder = Path(work) / "candidate"
        folder.mkdir()
        for platform, runtimes in RUNTIMES.items():
            bundle = bundles / platform
            m = json.loads((bundle / "manifest.json").read_bytes())
            check((m["platform"], m["version"], m["revision"]) == (platform, version, revision),
                  "Native build differs from the release tag")
            check_native(bundle, platform)
            names = filenames(platform, version)
            inventory(platform, m, folder / names["notices"], folder / names["sbom"])
            assemble(bundle, folder, folder / names["notices"])
            record = {"target": m["target"], "compatibility": COMPATIBILITY[platform], "runtimes": {n: m["files"][n] for n in runtimes},
                      "files": {n: {"sha256": digest(folder / n), "size": (folder / n).stat().st_size}
                                for n in names.values()}}
            inspect(folder, platform, record, version, revision)
            release["platforms"][platform] = record
        (folder / "release.json").write_text(json.dumps(release, indent=2) + "\n", newline="\n")
        folder.rename(output)


def verify(folder, public_key, tag, revision):
    path = folder / "release.json"
    check(path.is_file() and not path.is_symlink(), "Missing release manifest")
    # Parse exactly the bytes authenticated by Minisign.
    verified = subprocess.check_output([
        "minisign", "-Vqo", "-m", str(path), "-x", str(path) + ".minisig", "-p", str(public_key)
    ])
    release = json.loads(verified)
    v = release["version"]
    check(release["schema"] == 1 and release["project"] == "YALIS" and VERSION.fullmatch(v)
          and "v" + v == tag == release["tag"] and REVISION.fullmatch(revision)
          and revision == release["revision"] and set(release["platforms"]) == set(RUNTIMES),
          "Release identity mismatch")
    expected = {"release.json", "release.json.minisig"}
    for platform, record in release["platforms"].items():
        inspect(folder, platform, record, v, revision)
        expected.update(filenames(platform, v).values())
    check({p.name for p in folder.iterdir()} == expected, "Unexpected release assets")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(dest="command", required=True)
    pack = commands.add_parser("prepare")
    pack.add_argument("bundles", type=Path)
    pack.add_argument("output", type=Path)
    verify_cmd = commands.add_parser("verify")
    verify_cmd.add_argument("folder", type=Path)
    verify_cmd.add_argument("--public-key", required=True, type=Path)
    verify_cmd.add_argument("--revision", required=True)
    for cmd in (pack, verify_cmd):
        cmd.add_argument("--tag", required=True)
    args = cli.parse_args()
    try:
        if args.command == "prepare":
            prepare(args.bundles, args.output, args.tag)
        else:
            verify(args.folder, args.public_key, args.tag, args.revision)
    except (ValueError, KeyError, OSError, subprocess.CalledProcessError) as error:
        cli.exit(1, f"Release check failed: {error}\n")
