//! Keep an independent installer alive while the tray and service are replaced.
use super::feed::{Feed, Offer, Result, read_signed};
use std::{fs, path::Path, process::Command};

pub fn apply(feed: &Feed, stage: &Path, approved: &str) -> Result<()> {
    let offer = verified_offer(feed, stage)?;
    if offer.hash != approved {
        return Err("The release changed. Check for updates again.".into());
    }
    platform::apply(stage, &offer)
}

fn verified_offer(feed: &Feed, stage: &Path) -> Result<Offer> {
    feed.offer(&read_signed(&stage.join("release.json"))?)?
        .ok_or_else(|| "This release is already installed".into())
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use flate2::read::GzDecoder;
    use std::{
        collections::BTreeSet,
        io::{Read, Seek},
        os::unix::fs::PermissionsExt,
        path::PathBuf,
    };

    pub(super) fn apply(stage: &Path, offer: &Offer) -> Result<()> {
        let root = PathBuf::from(std::env::var_os("HOME").ok_or("Missing home directory")?)
            .join(".local/lib/yalis");
        if !root.join(".yalis-user-install").is_file()
            || root.join("current/yalis").canonicalize()?
                != std::env::current_exe()?.canonicalize()?
        {
            return Err("Open the copy installed by YALIS setup to update it.".into());
        }
        let dir = tempfile::Builder::new()
            .prefix(".update-")
            .tempdir_in(&root)?;
        let mut archive = tempfile::tempfile_in(dir.path())?;
        offer.copy_verified(fs::File::open(stage.join("package"))?, &mut archive, |_| {
            Ok(())
        })?;
        archive.rewind()?;
        unpack(offer, archive, dir.path())?;
        // Positional arguments carry the paths. systemd owns this transaction,
        // so stopping the old tray unit cannot terminate its installer.
        let script = dir.path().join("apply.sh");
        fs::write(
            &script,
            r#"trap 'rm -rf -- "$1"' EXIT
"$1/setup"
result=$?
"$2/current/yalis"
exit "$result"
"#,
        )?;
        let status = Command::new("/usr/bin/systemd-run")
            .args(["--user", "--collect", "--quiet", "--wait", "--", "/bin/sh"])
            .arg(script)
            .arg(dir.path())
            .arg(&root)
            .status()?;
        if !status.success() {
            return Err("Setup failed. The previous installation is available.".into());
        }
        Ok(())
    }

    pub(super) fn unpack(offer: &Offer, archive: impl Read, output: &Path) -> Result<()> {
        let prefix = format!("YALIS-{}-linux-x86_64", offer.version);
        let mut expected = BTreeSet::from([
            "setup",
            "BUILD",
            "SHA256SUMS",
            "THIRD-PARTY.txt",
            "yalis",
            "yalis.png",
            "yalis-service",
            "yalis-audio-worker",
            "yalis-input-worker",
        ]);
        let mut total = 0u64;
        for entry in tar::Archive::new(GzDecoder::new(archive)).entries()? {
            let mut entry = entry?;
            let path = entry.path()?;
            if entry.header().entry_type().is_dir() && path == Path::new(&prefix) {
                continue;
            }
            let name = path
                .strip_prefix(&prefix)?
                .to_str()
                .ok_or("Invalid archive name")?
                .to_owned();
            if !entry.header().entry_type().is_file() || !expected.remove(name.as_str()) {
                return Err("Unexpected file in update archive".into());
            }
            total = total.checked_add(entry.size()).ok_or("Archive too large")?;
            if total > 512 * 1024 * 1024 {
                return Err("Update expands beyond the size limit".into());
            }
            let path = output.join(&name);
            let mut file = fs::File::create_new(path)?;
            std::io::copy(&mut entry, &mut file)?;
            if name == "setup" || name == "yalis" || name.starts_with("yalis-") {
                file.set_permissions(fs::Permissions::from_mode(0o700))?;
            }
        }
        if !expected.is_empty() {
            return Err("Incomplete update archive".into());
        }
        let build = fs::read_to_string(output.join("BUILD"))?;
        if build.trim() != format!("{} {}", offer.version, offer.revision) {
            return Err("Bundle identity differs from the signed release".into());
        }
        Ok(())
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod platform {
    use super::*;
    use std::{
        ffi::OsString,
        os::windows::{ffi::OsStringExt, process::CommandExt},
        path::PathBuf,
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        System::{
            Com::CoTaskMemFree,
            Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW},
        },
        UI::Shell::{FOLDERID_ProgramFiles, FOLDERID_System, SHGetKnownFolderPath},
    };
    fn folder(id: &windows_sys::core::GUID) -> Result<PathBuf> {
        folder_for(id, null_mut())
    }
    fn folder_for(
        id: &windows_sys::core::GUID,
        token: windows_sys::Win32::Foundation::HANDLE,
    ) -> Result<PathBuf> {
        let mut ptr = null_mut();
        // The shell allocates a terminated path; copy it before releasing it.
        unsafe {
            if SHGetKnownFolderPath(id, 0, token, &mut ptr) < 0 {
                return Err("Windows folder lookup failed".into());
            }
            let mut len = 0;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let path = OsString::from_wide(std::slice::from_raw_parts(ptr, len));
            CoTaskMemFree(ptr.cast());
            Ok(path.into())
        }
    }
    fn installed() -> Result<PathBuf> {
        let root = folder(&FOLDERID_ProgramFiles)?.join("YALIS");
        if !root.join("install.json").is_file()
            || root.join("yalis.exe").canonicalize()? != std::env::current_exe()?.canonicalize()?
        {
            return Err("Open the copy installed by YALIS setup to update it.".into());
        }
        Ok(root)
    }
    pub(super) fn apply(_: &Path, offer: &Offer) -> Result<()> {
        let image = installed()?.join("yalis.exe");
        crate::service_control::elevate(&image, &format!("--apply-update {}", offer.hash))?;
        let result = image.with_file_name("update-result");
        // Only reached while the old tray is still running. An installer can
        // fail before stopping it, so release the UI for a retry in that case.
        for _ in 0..240 {
            if let Ok(status) = fs::read_to_string(&result)
                && status.trim() != "pending"
            {
                if status.trim() == "0" {
                    return Ok(());
                }
                return Err("Windows setup failed. The previous installation is available.".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        Err(
            "Setup has not reported completion. Check the installed version before retrying."
                .into(),
        )
    }
    fn interactive_stage() -> Result<PathBuf> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::{
            Security::{TOKEN_IMPERSONATE, TOKEN_QUERY},
            System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
            UI::{
                Shell::FOLDERID_LocalAppData,
                WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId},
            },
        };
        // Resolve the desktop user's cache even when UAC used another account.
        // The caller supplies only a digest; it never supplies a privileged path.
        unsafe {
            let mut pid = 0;
            if GetWindowThreadProcessId(GetShellWindow(), &mut pid) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if p.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            let p = OwnedHandle::from_raw_handle(p);
            let mut token = null_mut();
            if OpenProcessToken(
                p.as_raw_handle(),
                TOKEN_QUERY | TOKEN_IMPERSONATE,
                &mut token,
            ) == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            let token = OwnedHandle::from_raw_handle(token);
            Ok(folder_for(&FOLDERID_LocalAppData, token.as_raw_handle())?
                .join("Yalis")
                .join("updates"))
        }
    }
    pub(crate) fn elevated(approved: &str) -> Result<()> {
        let root = installed()?;
        let stage = interactive_stage()?;
        let feed = Feed::configured().ok_or("Update channel unavailable")?;
        let offer = verified_offer(&feed, &stage)?;
        if approved != offer.hash {
            return Err("The release differs from the approved download".into());
        }
        let receipt = root.join("update-result");
        let dir = tempfile::Builder::new()
            .prefix(".update-")
            .tempdir_in(root)?;
        let mut out = fs::File::create_new(dir.path().join("setup.exe"))?;
        offer.copy_verified(fs::File::open(stage.join("package"))?, &mut out, |_| Ok(()))?;
        out.sync_all()?;
        drop(out);
        let script = dir.path().join("apply.ps1");
        fs::write(
            &script,
            r#"$ErrorActionPreference = 'Stop'
$code = 1
try {
    $p = Start-Process -FilePath (Join-Path $PSScriptRoot 'setup.exe') -ArgumentList '/S' -Wait -PassThru
    $code = $p.ExitCode
} finally {
    [IO.File]::WriteAllText((Join-Path (Split-Path $PSScriptRoot -Parent) 'update-result'), [string]$code)
    Remove-Item -LiteralPath $PSScriptRoot -Recurse -Force
}
"#,
        )?;
        fs::write(receipt, "pending")?;
        Command::new(folder(&FOLDERID_System)?.join(r"WindowsPowerShell\v1.0\powershell.exe"))
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(script)
            .current_dir(folder(&FOLDERID_System)?)
            .creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()?;
        let _ = dir.keep();
        Ok(())
    }
}
#[cfg(windows)]
pub(crate) use platform::elevated;
