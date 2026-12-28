"""Installer checks with synthetic desktop payloads."""
import hashlib
import json
import shutil
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import package
from release import RUNTIMES, assemble, check_native, contents


class DesktopFeatures(unittest.TestCase):
    def test_linux_includes_wayland_and_windows_keeps_native_defaults(self):
        root = Path(__file__).resolve().parents[2]
        for platform, targets in package.TARGETS.items():
            for target in targets:
                with self.subTest(target=target), \
                     patch.object(package, "capture", return_value='{"target_directory":"target"}'), \
                     patch.object(package, "check_build_paths"), patch.object(package.subprocess, "run") as run:
                    package.build(root, RUNTIMES[platform], target, "a" * 40)
                    command = run.call_args.args[0]
                    if platform == "linux":
                        self.assertEqual(command[command.index("--features") + 1], "yalis-desktop/wayland-ui")
                    else:
                        self.assertNotIn("--features", command)


class WindowsImports(unittest.TestCase):
    def test_desktop_system_imports(self):
        table = ("file format pei-x86-64\nDLL Name: CFGMGR32.dll\nDLL Name: comctl32.dll\n"
                 "DLL Name: SHLWAPI.DLL\nDLL Name: api-ms-win-core-synch-l1-2-0.dll\n")
        with patch("release.subprocess.check_output", return_value=table):
            check_native(Path("bundle"), "windows")
        with patch("release.subprocess.check_output", return_value=table + "DLL Name: other.dll\n"):
            with self.assertRaisesRegex(ValueError, r"dependencies for yalis\.exe: \['other\.dll'\]"):
                check_native(Path("bundle"), "windows")


class LinuxArchive(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        bundle = root / "bundle"
        bundle.mkdir()
        files = {}
        for name in RUNTIMES["linux"]:
            data = name.encode()
            (bundle / name).write_bytes(data)
            files[name] = hashlib.sha256(data).hexdigest()
        manifest = {"project": "YALIS", "platform": "linux", "version": "1.0.0",
                    "revision": "a" * 40, "schema": 1, "dirty": False, "profile": "release",
                    "target": "x86_64-unknown-linux-gnu", "files": files}
        (bundle / "manifest.json").write_text(json.dumps(manifest))
        notice = root / "notice.txt"
        notice.write_text("Test fixture\n")
        self.good = assemble(bundle, root / "dist", notice)
        self.bad = root / "bad.tar.gz"

    def test_packaged_notices(self):
        self.assertEqual(contents(self.good, "linux", "1.0.0")["THIRD-PARTY.txt"], b"Test fixture\n")

    def test_reject_unknown_member(self):
        with tarfile.open(self.good) as original, tarfile.open(self.bad, "w:gz") as copy:
            for m in original:
                copy.addfile(m, original.extractfile(m) if m.isfile() else None)
            copy.addfile(tarfile.TarInfo("unexpected.apk"))
        with self.assertRaisesRegex(ValueError, "Unexpected Linux archive contents"):
            contents(self.bad, "linux", "1.0.0")


@unittest.skipUnless(shutil.which("makensis"), "NSIS is required for the Windows packaging test")
class WindowsInstaller(unittest.TestCase):
    def test_payload_paths_with_spaces(self):
        with tempfile.TemporaryDirectory(prefix="YALIS test ") as tmp:
            root = Path(tmp)
            files = {}
            for name in RUNTIMES["windows"]:
                data = name.encode()
                (root / name).write_bytes(data)
                files[name] = hashlib.sha256(data).hexdigest()
            manifest = {"project": "YALIS", "platform": "windows", "version": "1.0.0",
                        "revision": "b" * 40, "schema": 1, "dirty": False, "profile": "release",
                        "target": "x86_64-pc-windows-gnu", "files": files}
            (root / "manifest.json").write_text(json.dumps(manifest))
            notices = root / "THIRD-PARTY.txt"
            notices.write_text("Fixture", encoding="utf-8")
            installer = assemble(root, root / "build output", notices)
            self.assertEqual(installer.read_bytes()[:2], b"MZ")


if __name__ == "__main__":
    unittest.main()
