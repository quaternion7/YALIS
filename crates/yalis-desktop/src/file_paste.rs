//! Local file offers and destination-owned save dialogs for peer paste.
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};
use tempfile::{NamedTempFile, TempDir};
use yalis_service::interactions::FILE_BYTES;

pub(crate) struct LocalFile {
    pub text: String,
    pub size: u64,
    pub file: File,
}
impl LocalFile {
    pub fn from_text(text: &str) -> Option<Self> {
        if text.len() > 4096 || text.contains(char::is_control) {
            return None;
        }
        let path = text
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(text);
        let path = Path::new(path);
        if !path.is_absolute() || !local_disk(path) || !fs::metadata(path).ok()?.is_file() {
            return None;
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // A path replaced by a FIFO between stat and open cannot hang the worker.
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = options.open(path).ok()?;
        let meta = file.metadata().ok()?;
        meta.is_file().then(|| Self {
            text: text.to_owned(),
            size: meta.len(),
            file,
        })
    }
}
#[cfg(windows)]
fn local_disk(path: &Path) -> bool {
    matches!(path.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)))
}
#[cfg(not(windows))]
fn local_disk(_: &Path) -> bool {
    true
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Choice {
    Path,
    Save(PathBuf),
    Cancel,
}

pub(crate) struct Prompt {
    process: Child,
    result: TempDir,
}
impl Prompt {
    pub fn open(text: &str, size: u64) -> io::Result<Self> {
        let result = tempfile::tempdir()?;
        let name = text
            .trim_matches('"')
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("");
        let name = if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains([':', '*', '?', '"', '<', '>', '|'])
        {
            "download"
        } else {
            name
        };
        let process = Command::new(std::env::current_exe()?)
            .arg("--clipboard-file-choice")
            .env("YALIS_OFFER_PATH", text)
            .env("YALIS_OFFER_NAME", name)
            .env("YALIS_OFFER_SIZE", size.to_string())
            .env(
                "YALIS_CAN_SAVE",
                if size <= FILE_BYTES as u64 { "1" } else { "0" },
            )
            .env("YALIS_CHOICE_RESULT", result.path().join("choice"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self { process, result })
    }
    pub fn poll(&mut self) -> io::Result<Option<Choice>> {
        let Some(status) = self.process.try_wait()? else {
            return Ok(None);
        };
        if !status.success() {
            return Err(io::Error::other("File dialog failed"));
        }
        let bytes = fs::read(self.result.path().join("choice"))?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }
}
impl Drop for Prompt {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
#[cfg(windows)]
#[allow(unsafe_code)]
#[path = "file_paste_windows.rs"]
mod native;
#[cfg(windows)]
pub(crate) fn dialog() -> Result<(), Box<dyn std::error::Error>> {
    let result = native::choose()?;
    fs::write(
        std::env::var_os("YALIS_CHOICE_RESULT").ok_or("Missing dialog result")?,
        serde_json::to_vec(&result)?,
    )?;
    Ok(())
}
#[cfg(target_os = "linux")]
pub(crate) fn dialog() -> Result<(), Box<dyn std::error::Error>> {
    use gtk::{ResponseType, prelude::*};
    gtk::init()?;
    let dialog = gtk::MessageDialog::new(
        None::<&gtk::Window>,
        gtk::DialogFlags::MODAL,
        gtk::MessageType::Question,
        gtk::ButtonsType::None,
        "Paste a file from the other device?",
    );
    let text = std::env::var("YALIS_OFFER_PATH")?;
    let size = std::env::var("YALIS_OFFER_SIZE")?;
    let allowed = std::env::var("YALIS_CAN_SAVE")? == "1";
    dialog.set_title("YALIS · Peer clipboard");
    let limit = if allowed {
        ""
    } else {
        " · exceeds the 1 GiB transfer limit"
    };
    dialog.set_secondary_text(Some(&format!("{text}\n{size} bytes{limit}")));
    dialog.add_button("Cancel", ResponseType::Cancel);
    dialog.add_button("Paste path", ResponseType::Accept);
    if allowed {
        dialog.add_button("Save file…", ResponseType::Yes);
    }
    dialog.set_default_response(ResponseType::Cancel);
    let choice = match dialog.run() {
        ResponseType::Accept => Choice::Path,
        ResponseType::Yes if allowed => {
            let picker = gtk::FileChooserNative::new(
                Some("Save peer file"),
                Some(&dialog),
                gtk::FileChooserAction::Save,
                Some("Save"),
                Some("Cancel"),
            );
            picker.set_current_name(&std::env::var("YALIS_OFFER_NAME")?);
            picker.set_do_overwrite_confirmation(true);
            if picker.run() == ResponseType::Accept {
                picker.filename().map_or(Choice::Cancel, Choice::Save)
            } else {
                Choice::Cancel
            }
        }
        _ => Choice::Cancel,
    };
    fs::write(
        std::env::var_os("YALIS_CHOICE_RESULT").ok_or("Missing dialog result")?,
        serde_json::to_vec(&choice)?,
    )?;
    Ok(())
}

/// Stage in the chosen directory so a cancelled transfer never truncates its destination.
pub(crate) struct Download {
    path: PathBuf,
    temp: NamedTempFile,
    overwrite: bool,
    pub received: usize,
}
impl Download {
    pub fn new(path: PathBuf) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::other("Expected an absolute save destination"));
        }
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("Invalid save destination"))?;
        let temp = NamedTempFile::new_in(parent)?;
        let overwrite = path.try_exists()?;
        Ok(Self {
            path,
            temp,
            overwrite,
            received: 0,
        })
    }
    pub fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.temp.write_all(bytes)?;
        self.received += bytes.len();
        Ok(())
    }
    pub fn finish(self) -> io::Result<()> {
        if self.overwrite {
            self.temp.persist(self.path)?;
        } else {
            self.temp.persist_noclobber(self.path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offer_preserves_quoted_path_and_rejects_nonfiles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two words.txt");
        fs::write(&path, b"abc").unwrap();
        let text = format!("\"{}\"", path.display());
        let offer = LocalFile::from_text(&text).unwrap();
        assert_eq!(offer.text, text);
        assert_eq!(offer.size, 3);
        for input in [
            "two words.txt",
            dir.path().to_str().unwrap(),
            "ordinary text",
        ] {
            assert!(LocalFile::from_text(input).is_none());
        }
    }
    #[test]
    fn interrupted_or_racing_download_preserves_destination() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saved.bin");
        fs::write(&path, b"original").unwrap();
        let mut interrupted = Download::new(path.clone()).unwrap();
        interrupted.append(b"incomplete").unwrap();
        drop(interrupted);
        assert_eq!(fs::read(&path).unwrap(), b"original");
        let mut accepted = Download::new(path.clone()).unwrap();
        accepted.append(&[0, 255, 3]).unwrap();
        accepted.finish().unwrap();
        assert_eq!(fs::read(&path).unwrap(), [0, 255, 3]);
        fs::remove_file(&path).unwrap();
        let raced = Download::new(path.clone()).unwrap();
        fs::write(&path, b"another app").unwrap();
        assert!(raced.finish().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"another app");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }
}
