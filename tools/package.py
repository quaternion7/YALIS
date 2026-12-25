#!/usr/bin/env python3
"""Create one repeatable prebuilt YALIS update bundle, without private state."""
import argparse
import hashlib
import json
import os
import re
import shlex
import sys
import tomllib
from pathlib import Path
import shutil
import subprocess


RUNTIMES = {
    "linux": ("yalis", "yalis-service", "yalis-input-worker", "yalis-audio-worker"),
    "windows": ("yalis.exe", "yalis-windows-session.exe", "yalis-audio-worker.exe"),
}
TARGETS = {
    "linux": {"x86_64-unknown-linux-gnu"},
    "windows": {"x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc"},
}


def capture(*args, cwd):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def source_identity(repo, revision, dirty):
    if (repo / ".git").exists():
        current = capture("git", "rev-parse", "HEAD", cwd=repo)
        if revision and current != revision:
            raise ValueError("Supplied revision differs from the checkout")
        return current, dirty or bool(capture("git", "status", "--porcelain", cwd=repo))
    if not revision or not re.fullmatch("[0-9a-f]{40}|[0-9a-f]{64}", revision):
        raise ValueError("An exported source tree requires --revision with its full commit ID")
    return revision, dirty


def build_roots(repo, target_dir):
    cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
    return [(repo.resolve(), "/yalis-source"), (cargo, "/cargo-src"),
            (Path(target_dir).resolve(), "/cargo-out")]


def check_build_paths(binary, roots):
    data = binary.read_bytes()
    for root, label in roots:
        # A container root such as /src is also a common *interior* component
        # of registry paths. Match its actual workspace subtrees in that case.
        paths = [root]
        if label == "/yalis-source" and len(root.parts) == 2:
            paths = [root / subtree for subtree in ("crates", "tools")]
        for prefix in {value for path in paths for value in (str(path), path.as_posix())}:
            for separator in ("/", "\\"):
                for encoding in ("utf-8", "utf-16-le"):
                    if (prefix + separator).encode(encoding) in data:
                        raise ValueError(f"{binary.name} contains a local build path")


def desktop_features(target):
    """Use the same Cargo feature set for binaries, notices and the SBOM."""
    if target in TARGETS["linux"]:
        return ("--features", "yalis-desktop/wayland-ui")
    return ()


def build(repo, names, target, stamp):
    metadata = json.loads(capture("cargo", "metadata", "--no-deps", "--locked",
                                  "--format-version", "1", cwd=repo))
    target_dir = Path(metadata["target_directory"])
    binaries = target_dir / target / "release"
    roots = build_roots(repo, target_dir)
    env = {**os.environ, "YALIS_BUILD_REVISION": stamp}
    flags = env.get("CARGO_ENCODED_RUSTFLAGS")
    inherited = flags.split("\x1f") if flags else env.get("RUSTFLAGS", "").split()
    # Rust uses the last matching prefix, so nested build roots come last.
    remaps = [f"--remap-path-prefix={path}={label}" for path, label in
              sorted(roots, key=lambda item: len(str(item[0])))]
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(inherited + remaps)
    native_map = "/pathmap:" if target.endswith("-msvc") else "-ffile-prefix-map="
    native_flags = [f"{native_map}{path.as_posix()}={label}" for path, label in roots]
    env["CC_SHELL_ESCAPED_FLAGS"] = "1"
    for key in ("CFLAGS", "CXXFLAGS"):
        env[key] = (env.get(key, "") + " " + shlex.join(native_flags)).strip()
    packages = {"yalis": "yalis-desktop", "yalis-service": "yalis-desktop",
                "yalis-input-worker": "yalis-linux-input", "yalis-windows-session": "yalis-windows-session",
                "yalis-audio-worker": "yalis-audio"}
    command = ["cargo", "build", "--locked", "--release", "--target", target,
               *desktop_features(target)]
    bins = [name.removesuffix(".exe") for name in names]
    for package in dict.fromkeys(packages[name] for name in bins):
        command.extend(["-p", package])
    for name in bins:
        command.extend(["--bin", name])
    subprocess.run(command, cwd=repo, env=env, check=True)
    for name in names:
        check_build_paths(binaries / name, roots)
    return binaries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform", choices=("linux", "windows"))
    parser.add_argument("--binaries", type=Path, help="Package existing stamped binaries")
    parser.add_argument("--output", type=Path, help="Bundle destination (default: dist/<platform>)")
    parser.add_argument("--revision", help="Commit identity when packaging a source archive without Git metadata")
    parser.add_argument("--dirty", action="store_true", help="Mark the supplied revision as modified")
    parser.add_argument("--build", action="store_true", help="Compile the native desktop binaries first")
    args = parser.parse_args()
    repo = Path(__file__).resolve().parent.parent
    names = RUNTIMES[args.platform]
    update = f"update-{args.platform}{'-user.sh' if args.platform == 'linux' else '.ps1'}"
    if args.platform != {"win32": "windows", "linux": "linux"}.get(sys.platform):
        parser.error("Build and verify the bundle on the matching desktop OS")
    if args.build and args.binaries:
        parser.error("--build and --binaries are mutually exclusive")
    try:
        revision, dirty = source_identity(repo, args.revision, args.dirty)
        if args.build and dirty and not args.dirty:
            raise ValueError("Commit source changes or pass --dirty for a development build")
        stamp = revision + ("+dirty" if dirty else "")
        if args.build:
            target = next(line.removeprefix("host: ") for line in
                          capture("rustc", "-vV", cwd=repo).splitlines() if line.startswith("host: "))
            binaries = build(repo, names, target, stamp)
            if (revision, dirty) != source_identity(repo, args.revision, args.dirty):
                raise ValueError("Source changed during build")
        else:
            binaries = (args.binaries or Path("target/release")).resolve()
            target = None

        sources = {name: binaries / name for name in names}
        sources[update] = repo / "tools" / update
        for source in sources.values():
            if not source.is_file():
                raise ValueError(f"Missing package file: {source}")
        with (repo / "Cargo.toml").open("rb") as manifest_file:
            version = tomllib.load(manifest_file)["workspace"]["package"]["version"]
        for name in names:
            identity = subprocess.check_output([sources[name], "--version"], cwd=repo,
                                               text=True, timeout=10).strip().split()
            if len(identity) != 5 or identity[3] not in TARGETS[args.platform]:
                raise ValueError(f"Unrecognized build identity for {name}")
            target = target or identity[3]
            if identity != [name.removesuffix(".exe"), version, stamp, target, "release"]:
                raise ValueError(f"Build identity mismatch for {name}")
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        parser.error(str(error))
    output = (args.output or repo / "dist" / args.platform).resolve()
    if output.exists() and any(output.iterdir()):
        marker = output / "manifest.json"
        if not marker.is_file() or json.loads(marker.read_text()).get("project") != "YALIS":
            parser.error("Refusing to replace an unrecognized package directory")
        existing = {item.name for item in output.iterdir()}
        if not existing <= set(sources) | {"manifest.json"}:
            parser.error("Package contains unexpected files; leave it untouched")
    output.mkdir(parents=True, exist_ok=True)
    hashes = {}
    for name, source in sources.items():
        temporary = output / (name + ".new")
        shutil.copy2(source, temporary)
        temporary.replace(output / name)
        hashes[name] = hashlib.sha256((output / name).read_bytes()).hexdigest()
    manifest = {"schema": 1, "project": "YALIS", "platform": args.platform,
                "revision": revision, "dirty": dirty, "version": version, "target": target,
                "profile": "release", "files": hashes}
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", newline="\n")
    print(output)


if __name__ == "__main__":
    main()
