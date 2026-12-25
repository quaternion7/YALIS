//! Kernel-held ownership. Never unlink the lock file: its inode is the lock.
use std::{
    fs::{File, OpenOptions},
    io,
    path::Path,
};

pub struct InstanceLock(File);
/// Shared by all launches in this login, regardless of --state overrides.
#[cfg(unix)]
pub fn user_instance_directory() -> io::Result<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let directory = if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        std::path::PathBuf::from(runtime).join("yalis")
    } else {
        std::path::PathBuf::from(
            std::env::var_os("HOME")
                .ok_or_else(|| io::Error::other("Missing user home directory"))?,
        )
        .join(".local/state/yalis/instances")
    };
    std::fs::create_dir_all(&directory)?;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    Ok(directory)
}
impl InstanceLock {
    pub fn acquire(path: &Path) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(path)?;
        file.try_lock().map_err(io::Error::from)?;
        Ok(Self(file))
    }
}
impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ownership_survives_stale_file_but_excludes_second_owner() {
        let path = std::env::temp_dir().join(format!("yalis-lock-{}", std::process::id()));
        let first = InstanceLock::acquire(&path).unwrap();
        assert_eq!(
            InstanceLock::acquire(&path).err().unwrap().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(first);
        drop(InstanceLock::acquire(&path).unwrap());
        std::fs::remove_file(path).unwrap();
    }
}
