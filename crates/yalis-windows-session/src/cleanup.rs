//! A per-helper retirement receipt independent of helper destructors.
//! Guardians mark it pending before Hello, then confirm only after their input
//! loop has ended and every owned release succeeded. Process exit alone is not proof.
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
};
#[derive(Clone)]
pub struct Receipt {
    path: PathBuf,
    id: String,
}
#[derive(Serialize, Deserialize)]
struct Record {
    id: String,
    confirmed: bool,
}
static CONTEXT: OnceLock<Receipt> = OnceLock::new();
impl Receipt {
    pub fn new(directory: &Path, id: &str) -> io::Result<Self> {
        if id.len() != 32
            || !id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(io::Error::other("Invalid input cleanup identity"));
        }
        Ok(Self {
            path: directory.join(format!("input-cleanup-{id}.json")),
            id: id.into(),
        })
    }
    pub fn write(&self, confirmed: bool) -> io::Result<()> {
        let mut file = atomic_write_file::AtomicWriteFile::open(&self.path)?;
        serde_json::to_writer(
            file.as_file_mut(),
            &Record {
                id: self.id.clone(),
                confirmed,
            },
        )?;
        file.write_all(b"\n")?;
        file.commit()
    }
    pub fn confirmed(&self) -> bool {
        (|| -> Option<bool> {
            if std::fs::metadata(&self.path).ok()?.len() > 4096 {
                return None;
            }
            let record: Record = serde_json::from_slice(&std::fs::read(&self.path).ok()?).ok()?;
            Some(record.id == self.id && record.confirmed)
        })()
        .unwrap_or(false)
    }
    pub fn id(&self) -> &str {
        &self.id
    }
}
pub fn helper_directory(image: &Path) -> io::Result<PathBuf> {
    let package = image
        .parent()
        .ok_or_else(|| io::Error::other("Missing package directory"))?;
    let pilot = package.join("pilot");
    if !package.join("state").is_dir() && pilot.is_dir() {
        return Ok(pilot);
    }
    #[cfg(windows)]
    {
        yalis_service::windows_state::protected_directory(image)
    }
    #[cfg(not(windows))]
    {
        Ok(package.join("state"))
    }
}
pub fn set_context(id: &str) -> io::Result<()> {
    let directory = helper_directory(&std::env::current_exe()?)?;
    CONTEXT
        .set(Receipt::new(&directory, id)?)
        .map_err(|_| io::Error::other("Input cleanup context already set"))
}
pub fn context() -> Option<&'static Receipt> {
    CONTEXT.get()
}
/// Keep two old receipts plus the next one. Call before creating a new helper,
/// only after the previous helper's exit and input retirement were confirmed.
pub fn retain_recent(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut records: Vec<_> = entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|s| s.starts_with("input-cleanup-") && s.ends_with(".json"))
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    records.sort_by_key(|r| std::cmp::Reverse(r.0));
    for (_, path) in records.into_iter().skip(2) {
        let _ = std::fs::remove_file(path);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_current_generation_success_certifies_retirement() {
        let directory = std::env::temp_dir().join(format!("yalis-receipt-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let receipt = Receipt::new(&directory, "0123456789abcdef0123456789abcdef").unwrap();
        assert!(!receipt.confirmed());
        receipt.write(true).unwrap(); // no injector has started
        assert!(receipt.confirmed());
        receipt.write(false).unwrap(); // guardian before Hello
        assert!(!receipt.confirmed()); // helper death alone is insufficient
        receipt.write(true).unwrap(); // loop ended and releases succeeded
        assert!(receipt.confirmed());
        let other = Receipt::new(&directory, "1123456789abcdef0123456789abcdef").unwrap();
        std::fs::copy(&receipt.path, &other.path).unwrap();
        assert!(!other.confirmed());
        std::fs::write(&receipt.path, "{").unwrap();
        assert!(!receipt.confirmed());
        std::fs::remove_dir_all(directory).unwrap();
    }
}
