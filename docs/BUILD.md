# Desktop builds

Use an x86-64 Git checkout, Python 3.11 or later and the Rust toolchain in
`rust-toolchain.toml`. Install build prerequisites first. These commands compile
the application and its helpers, verify each executable's build identity, and
write a development bundle under `dist/linux` or `dist/windows`.

| Target | Prerequisites | Build from the repository root |
| --- | --- | --- |
| Linux | C compiler and linker, pkg-config, CMake, ALSA, libpulse, GTK 3.24, libudev and xkbcommon development files | `python3 tools/package.py linux --build` |
| Windows | Native x86-64 Rust GNU toolchain, MinGW-w64, CMake on PATH, MinGW make | `python tools/package.py windows --build` |

For the Windows GNU build, select the pinned GNU toolchain in the build shell
and set `CMAKE_GENERATOR` to `MinGW Makefiles`. The desktop UI, service/session
executable and audio worker build together.

## Linux binary compatibility

The Linux packager enables both X11 and the experimental Plasma Wayland
backend. For a direct Cargo invocation, add `--features yalis-desktop/wayland-ui`
to match the package. See the [isolated desktop tests](../tools/desktop-vm/README.md)
for the Plasma 5 and 6 scenarios.

Build distribution candidates on Debian 12 (glibc 2.36). A build on a newer
distribution may import newer symbols. From the repository root on x86-64 Linux:

```sh
docker build -t yalis-builder:bookworm packaging/linux
mkdir -p dist/linux
docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp \
  -e CARGO_HOME=/tmp/cargo -e CARGO_TARGET_DIR=/tmp/target \
  -v "$PWD:/src:ro" -v "$PWD/dist/linux:/bundle" yalis-builder:bookworm \
  python3 tools/package.py linux --build --output /bundle
```

The image pins the Rust/Debian base by digest. Native packages come from the
Debian 12 repositories. A desktop still needs the X11/GTK and audio runtime
libraries on its own system. Clean installation and service setup are separate
from compiling a bundle.

## Create an installation candidate

From the same reviewed checkout used to build the native bundle:

```sh
python3 tools/distribute.py dist/linux --output dist/install
```

For Windows use `python tools/distribute.py dist/windows --output dist/install`
with NSIS 3 (`makensis`) on PATH. This step accepts clean release bundles,
checks their runtime hashes and packages the installer resources from the
current tree. It produces a Linux tar.gz or a Windows setup.exe. Python and
NSIS are build dependencies. See [desktop installation](INSTALL.md) for use
on the target machine.

## Verify a bundle

Each packaged executable accepts `--version` without opening the tray, starting
a service or capturing input. Its output includes its name, workspace version,
source revision, Rust target and profile. On Windows redirect stdout through a
pipe to inspect the GUI executable's output. The manifest records those fields
and a SHA-256 for each payload. For signed candidates, follow the [release rehearsal](RELEASE.md).

`--output` selects another bundle directory. The build uses Cargo's configured
target directory. For a modified checkout pass `--dirty`; the embedded revision
then ends in `+dirty`. An exported source tree needs its full source commit via
`--revision`. A direct Cargo build without provenance reports `unversioned`.

## Windows service state

Fresh installations must provision `YALIS` directly under the Windows ProgramData
known folder before starting the application service. The installer must create
it securely, owned by SYSTEM or Administrators with a protected DACL granting
only those two principals full control, inherited by files and subdirectories.
The service rejects an absent, redirected or incorrectly protected machine
directory. Per-user tray preferences remain under LocalAppData.

Existing development installations continue using their protected sibling
`state` directory. See the [migration instructions](INSTALL.md#existing-development-installations). The
service and tray still authenticate their peer process and installed image.
