"""Collect target-specific dependency notices and a CycloneDX build inventory."""
from collections import defaultdict
from html.parser import HTMLParser
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tomllib

from package import desktop_features


ROOT = Path(__file__).resolve().parents[1]
# These crates publish without the upstream license text in their Cargo archive.
UPSTREAM = {
    "accesskit": "accesskit", "clipboard-win": "clipboard-win", "dasp_sample": "dasp",
    "gl_generator": "gl-rs", "khronos_api": "gl-rs", "profiling": "profiling",
    **dict.fromkeys(("ecolor", "eframe", "egui", "egui-winit", "egui_glow", "emath",
                     "epaint", "epaint_default_fonts"), "egui"),
}
LICENSE_NAME = re.compile(r"^(licen[sc]e|copying|copyright|unlicense|notice|ofl)([._-].*)?$", re.I)


class Text(HTMLParser):
    def __init__(self):
        super().__init__()
        self.parts = []

    def handle_data(self, data):
        self.parts.append(data)


def capture(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True)


def inventory(platform, manifest, notices, sbom):
    target = manifest["target"]
    roots = ["yalis-desktop", "yalis-audio",
             "yalis-linux-input" if platform == "linux" else "yalis-windows-session"]
    features = desktop_features(target)
    tree = capture("cargo", "tree", "--locked", "--target", target, *features, "--edges", "normal,build",
                   "--prefix", "none", "--format", "{p}", *(v for p in roots for v in ("-p", p)))
    selected = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
    meta = json.loads(capture("cargo", "metadata", "--locked", "--filter-platform", target, *features,
                              "--format-version", "1"))
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
    hashes = {(p["name"], p["version"]): p["checksum"] for p in lock["package"] if "checksum" in p}
    blocks = defaultdict(list)
    components = []
    for pkg in sorted(meta["packages"], key=lambda p: (p["name"], p["version"])):
        name, version = pkg["name"], pkg["version"]
        key = (name, "v" + version)
        if key not in selected:
            continue
        selected.remove(key)
        if pkg["id"] in meta["workspace_members"]:
            continue
        directory = Path(pkg["manifest_path"]).parent
        component = {"type": "library", "name": name, "version": version,
                     "purl": f"pkg:cargo/{name}@{version}",
                     "hashes": [{"alg": "SHA-256", "content": hashes[name, version]}]}
        if pkg["license"]:
            component["licenses"] = [{"expression": pkg["license"].replace("/", " OR ")}]
        components.append(component)
        files = {p for p in directory.rglob("*") if p.is_file() and LICENSE_NAME.match(p.name)}
        if pkg["license_file"]:
            files.add(directory / pkg["license_file"])
        # Fonts have individual attribution texts beside the embedded font files.
        if name == "epaint_default_fonts":
            files.update((directory / "fonts").glob("*.txt"))
            for font in sorted((directory / "fonts").glob("*.ttf")):
                components.append({"type": "file", "name": font.name, "hashes": [
                    {"alg": "SHA-256", "content": hashlib.sha256(font.read_bytes()).hexdigest()}]})
        if name == "opusic-sys":
            spec = (directory / "opus/package_version").read_text().strip()
            opus = re.fullmatch(r'PACKAGE_VERSION="([0-9.]+)"', spec)
            if not opus:
                raise ValueError("Review the vendored Opus version")
            components.append({"type": "library", "name": "libopus", "version": opus[1]})
        if name in UPSTREAM:
            files.add(ROOT / "packaging/notices" / (UPSTREAM[name] + ".txt"))
        if not files:
            raise ValueError(f"Review missing license texts for {name} {version}")
        for path in sorted(files):
            label = path.relative_to(directory) if path.is_relative_to(directory) else path.name
            content = path.read_text(encoding="utf-8-sig").strip()
            if not content:
                raise ValueError(f"Empty notice for {name}: {label}")
            blocks[content].append(f"{name} {version} · {label}")
    if selected or not components:
        raise ValueError(f"Incomplete dependency inventory: {sorted(selected)}")

    rust = capture("rustc", "--version").split()[1]
    components.append({"type": "library", "name": "Rust standard library", "version": rust})
    doc = Path(capture("rustc", "--print", "sysroot").strip()) / "share/doc/rust/COPYRIGHT-library.html"
    parser = Text()
    parser.feed(doc.read_text(encoding="utf-8"))
    blocks["".join(parser.parts).strip()].append("Rust standard library " + rust)
    if platform == "windows":
        components.append({"type": "framework", "name": "NSIS installer runtime",
                           "version": capture("makensis", "-VERSION").strip().removeprefix("v")})
        for package in ("nsis", "mingw-w64-common"):
            path = Path("/usr/share/doc") / package / "copyright"
            blocks[path.read_text(encoding="utf-8").strip()].append(package)
    license_text = (ROOT / "LICENSE").read_text(encoding="utf-8").strip()
    header = f"YALIS {manifest['version']} · {target}\n\n{license_text}\n\nThird-party notices\n"
    with notices.open("w", encoding="utf-8", newline="\n") as output:
        output.write(header)
        for content, owners in blocks.items():
            output.write("\n" + "\n".join(owners) + "\n\n" + content + "\n")
    document = {"bomFormat": "CycloneDX", "specVersion": "1.5", "version": 1,
                "metadata": {"component": {"type": "application", "name": "YALIS",
                             "version": manifest["version"]},
                             "properties": [{"name": "yalis:target", "value": target},
                                            {"name": "yalis:revision", "value": manifest["revision"]}]},
                "components": components}
    sbom.write_text(json.dumps(document, indent=2) + "\n", newline="\n")
