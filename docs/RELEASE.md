# Desktop release candidates

A candidate contains two x86-64 installers, per-target CycloneDX inventories
and third-party notices, plus a signed `release.json`. The manifest binds the
tag, source commit, targets, compatibility baselines, byte sizes and SHA-256
hashes. Each installer carries its own copy of the corresponding notices.

## Rehearsal

Use a clean checkout at `v<workspace version>`. The tag must name the same
commit on both builders. For a local rehearsal use a disposable Git clone and
keep its tag local.

1. Follow the [native build instructions](BUILD.md) on Windows and Debian 12.
   Copy the resulting bundles into `dist/native/windows` and
   `dist/native/linux` on the packaging machine. Keep the original manifests.
2. From that same tag, build the Debian packaging image and assemble both
   installers. The output directory must be new.

   ```sh
   docker build -t yalis-builder packaging/linux
   docker run --rm -e HOME=/tmp -v "$PWD:/src:ro" -v "$PWD/dist:/src/dist" \
     yalis-builder sh -ec 'git config --global --add safe.directory /src
       python3 tools/release.py prepare dist/native dist/candidate --tag "$(git describe --tags --exact-match)"'
   ```

3. Sign the manifest with Minisign. For a rehearsal use a temporary key pair,
   keep the public key outside the candidate directory and discard the private
   key after the check. For a password-protected Ed25519 key use
   `minisign -G -E -p yalis.pub -s yalis.key` on Minisign 2. Omit `-E` on
   Minisign 0.x. The updater only accepts Ed25519 keys.

   ```sh
   minisign -S -s /path/to/signing.key -m dist/candidate/release.json \
     -x dist/candidate/release.json.minisig
   python3 tools/release.py verify dist/candidate --public-key /path/to/trusted.pub \
     --tag "$(git describe --tags --exact-match)" --revision "$(git rev-parse HEAD)"
   ```

Verification requires Python 3.11+, Minisign and 7-Zip on Linux. It opens the
installers, checks their file lists and compares the packaged executables with
the native build hashes. Native builds remap workspace, Cargo cache and build
directories in Rust and compiled C/C++ code. The packager checks for residual
paths before accepting the binaries. Verification also checks the installed notices against the
release copies. Verification takes the expected tag, revision and public key
from the caller.

## GitHub workflow

The [desktop candidate workflow](../.github/workflows/desktop-candidate.yml)
runs on version tags or manual dispatch at a tag in a public repository.
Set both [update variables](#desktop-update-channel) before tagging. The
workflow checks the origin and key format, builds on native Windows and Linux
runners and assembles the candidate on Debian 12. It has read-only repository
permissions. A disposable key tests verification. The review artifact contains
the unsigned candidate and separate rehearsal files for 14 days.

### Retry packaging

If a tag push built both native bundles but the packaging checks failed, review
the failure first. For a fix confined to the packaging driver, run **Desktop
release candidate** on `main` with the original failed run ID in `resume_run`.
The job checks the tag against the original commit and runs the current
`tools/release.py` against that clean checkout and its two native bundles.
The installer sources, dependency graph and app binaries come from the original
tag. Record both runs in the release notes. If the application or installer
needs a change, build from a new version tag instead.

### Publish a release

1. Review the tagged commit, the build logs and the packaged installers.
   Match the compiled update key to your offline public key. Verify the candidate
   with the rehearsal signature and key before signing. Rehearsal files stay
   outside the release.
2. Check the manifest against the approved commit and the files you reviewed.
   Sign only this manifest on the offline machine using the command above.
   Keep the private key and passphrase off GitHub and away from the builders.
3. Put the resulting `release.json.minisig` beside `release.json`. Run the
   verification command again with the independently trusted public key.
4. Create a GitHub release draft at the reviewed tag. Attach only the eight files
   in `dist/candidate`. Download the draft assets and verify them before
   publishing. Immutable releases freeze the published assets and tag.
   Windows v0.1.0 has no Authenticode signature. Windows may show an unknown
   publisher warning on the first install.

## Inventories

The generator uses the locked Cargo graph for each desktop target, including
normal and build dependencies of the shipped binaries. It adds the Rust standard
library, bundled Opus and font resources, plus installer notices on Windows.
Cargo archive checksums identify the source crates. System libraries supplied
by the operating system are external prerequisites.

`packaging/notices/` holds upstream texts omitted from individual Cargo
archives. The first line of each file identifies its source revision. Review
these mappings, embedded assets and native components when updating dependencies.

## Desktop update channel

The official Windows and Linux builds use this Minisign Ed25519 public key
from v0.1.0 onward. The key ID is `ADFFD77D64D3E3C5`.

```text
RWTF49Nkfdf/rZ5jdFPsop/WBKJNa5NyMkJmxL8WWwihg3ZC0y9nTD3A
```

To check an installer manually, keep an independently trusted copy of the
public key. Download the manifest and signature from the same release. Run
`minisign -V -P "$PUBLIC_KEY" -m release.json -x release.json.minisig` with
the base64 line as `PUBLIC_KEY`. After successful verification, compare the
installer size and SHA-256 with its entry in the signed manifest.

The candidate workflow reads these two GitHub repository variables. For a
local build, set both in the native build environment before packaging. With Docker,
pass both through with `-e YALIS_UPDATE_ORIGIN -e YALIS_UPDATE_PUBLIC_KEY`.

| Build variable | Value |
| --- | --- |
| `YALIS_UPDATE_ORIGIN` | `https://github.com/quaternion7/YALIS` for official builds. For a local rehearsal use `http://127.0.0.1:PORT`. |
| `YALIS_UPDATE_PUBLIC_KEY` | Base64 public-key line from the independently provisioned Minisign public key. |

The app checks `/releases/latest/download/release.json` and its `.minisig`
signature. A newer stable version can offer the current platform's installer
under `/releases/download/vVERSION/`. Release notes open the matching tag page
in the default browser. The check works without a token. The rehearsal signing
key belongs only to the rehearsal. Build with the official verification key
before distributing a desktop that will follow public releases.

To rehearse offline, mirror those paths beneath a local directory, include the
tag page under `releases/tag/vVERSION/index.html`, and serve it using
`python3 -m http.server PORT --bind 127.0.0.1 --directory DIRECTORY`. Use a
managed test installation of an older build configured for that origin and key.
Check the HTTP log after **Later**, after **Download update**, and after
**Install and restart**. Compare all installed binary versions, service status
and identity files before and after the last step.
