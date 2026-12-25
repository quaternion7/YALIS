//! Local master gate, separate from saved rules and older preference schemas.
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::{
    io,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use yalis_service::{
    ConfiguredRole, DesktopStatus, SwitchKey,
    interactions::{EdgeControl, PasteShortcut},
};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    pub shortcut: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            shortcut: String::new(),
        }
    }
}
pub fn path() -> PathBuf {
    super::preferences::path().with_file_name("edge-switching.json")
}
pub fn binding(text: &str) -> io::Result<Option<PasteShortcut>> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let keys = super::desktop_features::binding(text).map_err(|e| {
        io::Error::other(
            e.to_string()
                .replace("Paste shortcut", "Edge shortcut")
                .replace("paste shortcut", "edge shortcut"),
        )
    })?;
    Ok(canonical(&keys))
}
pub(crate) fn canonical(keys: &[SwitchKey]) -> Option<PasteShortcut> {
    let mut key = 0;
    let mut count = 0;
    let mut modifiers = 0;
    for k in keys {
        if (0xe0..=0xe7).contains(&k.usage) {
            modifiers |= 1 << ((k.usage - 0xe0) % 4);
        } else {
            key = k.usage;
            count += 1;
        }
    }
    (count == 1).then_some(PasteShortcut { key, modifiers })
}
impl Settings {
    pub fn load() -> io::Result<Self> {
        Self::load_at(&path())
    }
    fn load_at(path: &Path) -> io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let state: Self = serde_json::from_slice(&bytes)?;
                state.capability()?;
                Ok(state)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }
    fn save_at(&self, p: &Path) -> io::Result<()> {
        self.capability()?;
        std::fs::create_dir_all(p.parent().unwrap())?;
        let mut f = atomic_write_file::AtomicWriteFile::open(p)?;
        f.write_all(&serde_json::to_vec(self)?)?;
        f.write_all(b"\n")?;
        f.commit()
    }
    pub fn set_enabled(enabled: bool) -> io::Result<Self> {
        Self::update_at(&path(), |s| s.enabled = enabled)
    }
    pub fn set_shortcut(shortcut: String) -> io::Result<Self> {
        Self::update_at(&path(), |s| s.shortcut = shortcut)
    }
    fn update_at(path: &Path, update: impl FnOnce(&mut Self)) -> io::Result<Self> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        // Tray and supervised renderer may both write. Merge under a separate
        // nonblocking lock; never pause input/UI waiting for another process.
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let mut state = Self::load_at(path)?;
        update(&mut state);
        state.save_at(path)?;
        Ok(state)
    }
    pub fn capability(&self) -> io::Result<EdgeControl> {
        Ok(EdgeControl {
            enabled: self.enabled,
            shortcut: binding(&self.shortcut)?,
        })
    }
    pub fn validate_bindings(
        &self,
        status: Option<&DesktopStatus>,
        switch: &[SwitchKey],
        paste: &str,
    ) -> io::Result<()> {
        let Some(edge) = binding(&self.shortcut)? else {
            return Ok(());
        };
        if canonical(switch) == Some(edge) || binding(paste)? == Some(edge) {
            return Err(io::Error::other(
                "Edge, switch and clipboard shortcuts must differ",
            ));
        }
        if status
            .and_then(|s| s.multi.as_ref())
            .and_then(|m| m.roster.as_ref())
            .is_some_and(|r| {
                r.entries
                    .iter()
                    .any(|d| d.capabilities.paste_shortcut == Some(edge))
            })
        {
            return Err(io::Error::other(
                "Edge shortcut matches a device's clipboard shortcut",
            ));
        }
        Ok(())
    }
}
#[derive(Default)]
pub struct Ui {
    state: Settings,
    refresh: Option<Instant>,
    dirty: bool,
    error: Option<String>,
}
impl Ui {
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        status: Option<&DesktopStatus>,
        role: ConfiguredRole,
        switch: &[SwitchKey],
        paste: &str,
    ) {
        if self.refresh.is_none_or(|t| Instant::now() >= t) {
            match Settings::load() {
                Ok(s) => {
                    self.state.enabled = s.enabled;
                    if !self.dirty {
                        self.state.shortcut = s.shortcut;
                    }
                }
                Err(e) => self.error = Some(e.to_string()),
            }
            self.refresh = Some(Instant::now() + Duration::from_millis(500));
        }
        if ui
            .checkbox(&mut self.state.enabled, "Edge switching on this computer")
            .changed()
        {
            match Settings::set_enabled(self.state.enabled) {
                Ok(_) => self.error = None,
                Err(e) => self.error = Some(e.to_string()),
            }
        }
        if role == ConfiguredRole::Host {
            ui.horizontal(|ui| {
                ui.label("Toggle focused edges");
                self.dirty |= ui.add(egui::TextEdit::singleline(&mut self.state.shortcut).desired_width(150.0).hint_text("Unassigned"))
                    .on_hover_text("Optional shortcut. Affects the computer receiving input; leave empty to unassign.").changed();
                if ui.add_enabled(self.dirty, egui::Button::new("Set")).clicked() {
                    let result = self.state.validate_bindings(status, switch, paste)
                        .and_then(|()| Settings::set_shortcut(self.state.shortcut.clone()));
                    match result {
                        Ok(_) => { self.dirty = false; self.error = None; }
                        Err(e) => self.error = Some(e.to_string()),
                    }
                }
            });
        } else {
            ui.small("Configure the focused-computer toggle shortcut on Host.");
        }
        if let Some(error) = &self.error {
            ui.colored_label(egui::Color32::from_rgb(240, 181, 126), error);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persisted_gate_and_binding_merge_without_rewriting_rules_or_waiting_on_locks() {
        let directory =
            std::env::temp_dir().join(format!("yalis-edge-settings-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("state.json");
        Settings::update_at(&path, |s| {
            s.enabled = false;
            s.shortcut = "Ctrl+F11".into();
        })
        .unwrap();
        let state = Settings::load_at(&path).unwrap();
        assert!(!state.enabled);
        assert_eq!(state.shortcut, "Ctrl+F11");
        Settings::update_at(&path, |s| s.shortcut = "Ctrl+Shift+F12".into()).unwrap();
        assert!(!Settings::load_at(&path).unwrap().enabled);
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .open(path.with_extension("lock"))
            .unwrap();
        lock.try_lock().unwrap();
        assert!(Settings::update_at(&path, |s| s.enabled = true).is_err());
        drop(lock);
        assert!(!Settings::load_at(&path).unwrap().enabled);
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.ends_with(b"\n") && !bytes.contains(&b'\r'));
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn no_binding_preserves_existing_rules_and_conflicts_are_normalized() {
        let mut s = Settings::default();
        assert!(s.enabled);
        assert_eq!(s.capability().unwrap().shortcut, None);
        s.shortcut = "Shift+Ctrl+F12".into();
        assert!(
            s.validate_bindings(
                None,
                &super::super::shortcut::parse("F12").unwrap(),
                "Ctrl+F12"
            )
            .is_ok()
        );
        assert!(
            s.validate_bindings(
                None,
                &super::super::shortcut::parse("Ctrl+Shift+F12").unwrap(),
                "Ctrl+F12"
            )
            .is_err()
        );
        assert!(s.validate_bindings(None, &[], "Ctrl+Shift+F12").is_err());
    }
}
