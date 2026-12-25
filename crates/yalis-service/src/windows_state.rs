//! Windows machine state. Existing development installs retain their sibling
//! state directory. Fresh installs provision one protected directory in ProgramData.
use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
            SE_FILE_OBJECT,
        },
        DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL,
    },
    System::Com::CoTaskMemFree,
    UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath},
};

fn machine_directory() -> io::Result<PathBuf> {
    // SAFETY: Shell allocates a terminated known-folder string on success.
    unsafe {
        let mut value = null_mut();
        let hr = SHGetKnownFolderPath(&FOLDERID_ProgramData, 0, null_mut(), &mut value);
        if hr < 0 {
            return Err(io::Error::other(format!(
                "ProgramData lookup failed ({hr:#x})"
            )));
        }
        let mut n = 0;
        while *value.add(n) != 0 {
            n += 1;
        }
        let root = OsString::from_wide(std::slice::from_raw_parts(value, n));
        CoTaskMemFree(value.cast());
        Ok(PathBuf::from(root).join("YALIS"))
    }
}

/// The tray gets its configuration over the authenticated service pipe. It
/// can resolve this location before installation or without service file access.
pub fn application_directory(executable: &Path) -> io::Result<PathBuf> {
    let parent = executable
        .parent()
        .ok_or_else(|| io::Error::other("Missing executable directory"))?;
    let legacy = parent.join("state");
    if legacy.is_dir() {
        Ok(legacy)
    } else {
        machine_directory()
    }
}

fn validate_directory(path: &Path) -> io::Result<()> {
    // Inspect the same directory object for both attributes and security.
    // Opening the reparse point itself prevents following a junction here.
    let directory = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = directory.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("Expected a protected service directory"));
    }
    let flags = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    // SAFETY: the two Windows-allocated buffers outlive their consumers and are
    // freed with LocalFree. No owner or ACL pointer escapes the descriptor.
    let sddl = unsafe {
        let mut descriptor = null_mut();
        let err = GetSecurityInfo(
            directory.as_raw_handle(),
            SE_FILE_OBJECT,
            flags,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        );
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        let mut string = null_mut();
        let mut length = 0;
        let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            flags,
            &mut string,
            &mut length,
        );
        let failure = io::Error::last_os_error();
        LocalFree(descriptor);
        if ok == 0 {
            return Err(failure);
        }
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(string, length as usize));
        LocalFree(string.cast());
        result
    };
    let allowed = sddl
        .trim_end_matches('\0')
        .split_once("D:")
        .is_some_and(|(owner, acl)| {
            matches!(owner, "O:BA" | "O:SY")
                && matches!(
                    acl,
                    "P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)" | "P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
                )
        });
    if allowed {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Invalid service state owner or permissions",
        ))
    }
}

pub fn protected_directory(executable: &Path) -> io::Result<PathBuf> {
    let path = application_directory(executable)?;
    if path.file_name() != Some(std::ffi::OsStr::new("state")) {
        validate_directory(&path)?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_and_fresh_paths_are_distinct() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("yalis-layout-{}", std::process::id()));
        std::fs::create_dir(&root)?;
        let executable = root.join("yalis.exe");
        let fresh = application_directory(&executable)?;
        assert_eq!(fresh, machine_directory()?);
        let legacy = root.join("state");
        std::fs::create_dir(&legacy)?;
        assert_eq!(protected_directory(&executable)?, legacy);
        assert!(validate_directory(&legacy).is_err());
        std::fs::remove_dir(legacy)?;
        std::fs::remove_dir(root)
    }

    #[test]
    #[ignore = "requires an isolated installer-provisioned test directory"]
    fn accepts_provisioned_acl() {
        let fixture = std::env::var_os("YALIS_ACL_TEST_DIRECTORY").expect("Set ACL fixture path");
        validate_directory(Path::new(&fixture)).unwrap();
    }
}
