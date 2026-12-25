mod feed;
pub(crate) mod install;

use eframe::egui;
use feed::{Feed, Offer, Result, Signed, VERSION};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize, Serialize)]
struct Policy {
    automatic: bool,
    next_check: u64,
}
enum Reply {
    Checked(Signed, Option<Offer>),
    Downloaded,
    HandedOff,
    Failed(String),
}
#[derive(PartialEq)]
enum Job {
    Idle,
    Check,
    Download,
    Install,
}
pub struct Updates {
    feed: Option<Feed>,
    dir: PathBuf,
    policy: Policy,
    offer: Option<Offer>,
    ready: bool,
    reveal: bool,
    visible: bool,
    reminder: bool,
    status: String,
    job: Job,
    tx: mpsc::Sender<Reply>,
    rx: mpsc::Receiver<Reply>,
    bytes: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn write_json(dir: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    fs::create_dir_all(dir)?;
    let mut out = atomic_write_file::AtomicWriteFile::open(dir.join(name))?;
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    out.commit()?;
    Ok(())
}
impl Updates {
    pub fn new(preferences: &Path) -> Self {
        let dir = preferences.with_file_name("updates");
        let feed = Feed::configured();
        let (tx, rx) = mpsc::channel();
        let mut status = String::new();
        let mut policy = match fs::read(dir.join("policy.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                status = "Update preferences could not be read. Automatic checks are off.".into();
                Policy {
                    automatic: false,
                    next_check: 0,
                }
            }),
            Err(e) => Policy {
                automatic: e.kind() == std::io::ErrorKind::NotFound && feed.is_some(),
                next_check: 0,
            },
        };
        policy.automatic &= feed.is_some();
        let offer = feed.as_ref().and_then(|f| {
            feed::read_signed(&dir.join("release.json"))
                .ok()
                .and_then(|s| f.offer(&s).ok().flatten())
        });
        let attempt = dir.join("install-attempt.json");
        if let Some(ref candidate) = offer
            && let Ok(bytes) = fs::read(&attempt)
            && serde_json::from_slice::<String>(&bytes).ok().as_deref()
                == Some(candidate.hash.as_str())
        {
            status = format!("Setup did not finish. YALIS {VERSION} is still installed.");
        }
        let _ = fs::remove_file(attempt);
        let ready = offer.is_some() && dir.join("package").is_file();
        // Only the desktop singleton owns this device's update cache.
        let _ = fs::remove_file(dir.join("partial"));
        if offer.is_none() {
            let _ = fs::remove_file(dir.join("package"));
        }
        Self {
            dir,
            feed,
            policy,
            tx,
            rx,
            offer,
            ready,
            reveal: false,
            visible: false,
            reminder: false,
            status,
            job: Job::Idle,
            bytes: Arc::default(),
            cancel: Arc::default(),
        }
    }
    fn save(&mut self) {
        if let Err(e) = write_json(&self.dir, "policy.json", &self.policy) {
            self.status = format!("Could not save update preference: {e}");
        }
    }
    fn start(&mut self, job: Job, work: impl FnOnce() -> Result<Reply> + Send + 'static) {
        self.job = job;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work().unwrap_or_else(|e| Reply::Failed(e.to_string())));
        });
    }
    fn check(&mut self) {
        let Some(feed) = self.feed.clone() else {
            return;
        };
        self.policy.next_check = now() + 86400;
        self.save();
        self.status = "Checking for updates…".into();
        self.start(Job::Check, move || {
            let (signed, offer) = feed.check()?;
            Ok(Reply::Checked(signed, offer))
        });
    }
    fn download(&mut self) {
        let (Some(feed), Some(offer)) = (self.feed.clone(), self.offer.clone()) else {
            return;
        };
        let dir = self.dir.clone();
        let (count, cancel) = (self.bytes.clone(), self.cancel.clone());
        count.store(0, Ordering::Relaxed);
        cancel.store(false, Ordering::Relaxed);
        self.status.clear();
        self.start(Job::Download, move || {
            let path = dir.join("partial");
            let mut file = fs::File::create_new(&path)?;
            let result = feed.download(&offer, &mut file, |n| {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Download cancelled".into());
                }
                count.store(n, Ordering::Relaxed);
                Ok(())
            });
            drop(file);
            if let Err(e) = result {
                let _ = fs::remove_file(path);
                return Err(e);
            }
            fs::rename(&path, dir.join("package")).inspect_err(|_| {
                let _ = fs::remove_file(path);
            })?;
            Ok(Reply::Downloaded)
        });
    }
    pub fn tick(&mut self, visible: bool) {
        if visible && !self.visible {
            self.reminder = self.offer.is_some();
            self.reveal = true;
        }
        self.visible = visible;
        if let Ok(reply) = self.rx.try_recv() {
            let previous = std::mem::replace(&mut self.job, Job::Idle);
            match reply {
                Reply::Checked(signed, offer) => {
                    let changed = self.offer.as_ref().map(Offer::identity)
                        != offer.as_ref().map(Offer::identity);
                    if changed {
                        self.ready = false;
                        let _ = fs::remove_file(self.dir.join("package"));
                    }
                    match write_json(&self.dir, "release.json", &signed) {
                        Ok(()) => {
                            self.offer = offer;
                            self.reminder = self.offer.is_some();
                            self.status = if self.reminder {
                                "Update available."
                            } else {
                                "Up to date."
                            }
                            .into();
                        }
                        Err(e) => {
                            self.offer = None;
                            self.reminder = false;
                            self.status = e.to_string();
                        }
                    }
                }
                Reply::Downloaded => {
                    self.ready = true;
                    self.reminder = true;
                    self.status = "Download verified.".into();
                }
                Reply::HandedOff => {
                    self.status = "Setup is restarting YALIS…".into();
                    self.reminder = false;
                }
                Reply::Failed(e) => {
                    if previous == Job::Install {
                        let _ = fs::remove_file(self.dir.join("install-attempt.json"));
                        self.ready = false;
                        let _ = fs::remove_file(self.dir.join("package"));
                    }

                    self.status = e;
                    self.reminder = self.offer.is_some();
                }
            }
        }
        if self.feed.is_some()
            && self.policy.automatic
            && self.job == Job::Idle
            && now() >= self.policy.next_check
        {
            self.check();
        }
    }
    pub fn settings(&mut self, ui: &mut egui::Ui) {
        ui.collapsing("Updates", |ui| {
            ui.label(format!("Installed version  {VERSION}"));
            ui.add_enabled_ui(self.feed.is_some(), |ui| {
                if ui
                    .checkbox(
                        &mut self.policy.automatic,
                        "Check for updates automatically",
                    )
                    .changed()
                {
                    self.save();
                }
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.job == Job::Idle, egui::Button::new("Check now"))
                        .clicked()
                    {
                        self.reveal = true;
                        self.check();
                    }
                    if self.offer.is_some()
                        && !self.reminder
                        && ui.button("Review update").clicked()
                    {
                        self.reminder = true;
                        self.reveal = true;
                    }
                });
            });
            if self.feed.is_none() {
                ui.weak("This build has no configured release channel.");
            } else if !self.status.is_empty() {
                ui.label(&self.status);
            }
        });
    }
    pub fn reminder(&mut self, ui: &mut egui::Ui) {
        if !self.reminder {
            return;
        }
        let Some(offer) = self.offer.clone() else {
            return;
        };
        let card = egui::Frame::new()
            .fill(egui::Color32::from_rgb(25, 39, 54))
            .stroke(egui::Stroke::new(1., egui::Color32::from_rgb(57, 88, 117)))
            .corner_radius(6)
            .inner_margin(10)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.strong(if self.ready {
                    format!("Ready to install YALIS {}", offer.version)
                } else {
                    format!("YALIS {} is available", offer.version)
                });
                if self.job == Job::Download {
                    let n = self.bytes.load(Ordering::Relaxed);
                    ui.add(egui::ProgressBar::new(n as f32 / offer.size as f32).show_percentage());
                    if ui.button("Cancel download").clicked() {
                        self.cancel.store(true, Ordering::Relaxed);
                    }
                } else if self.job == Job::Install {
                    ui.label("Preparing setup…");
                } else {
                    if self.ready {
                        ui.label("Sharing and audio will pause. Input returns to the host.");
                    } else {
                        ui.label(format!(
                            "Installed {VERSION}  ·  {:.1} MB download",
                            offer.size as f64 / 1e6
                        ));
                    }
                    if !self.status.is_empty()
                        && self.status != "Update available."
                        && self.status != "Download verified."
                    {
                        ui.label(&self.status);
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(
                                self.job == Job::Idle,
                                egui::Button::new(if self.ready {
                                    "Install and restart"
                                } else {
                                    "Download update"
                                }),
                            )
                            .clicked()
                        {
                            if self.ready {
                                let dir = self.dir.clone();
                                let feed = self.feed.clone().unwrap();
                                let digest = offer.hash.clone();
                                self.start(Job::Install, move || {
                                    write_json(&dir, "install-attempt.json", &digest)?;
                                    install::apply(&feed, &dir, &digest)?;
                                    Ok(Reply::HandedOff)
                                });
                            } else {
                                self.download();
                            }
                        }
                        if ui.button("Later").clicked() {
                            self.reminder = false;
                        }
                        ui.hyperlink_to(
                            "Release notes",
                            format!(
                                "{}/releases/tag/v{}",
                                self.feed.as_ref().unwrap().origin,
                                offer.version
                            ),
                        );
                    });
                }
            });
        if std::mem::take(&mut self.reveal) {
            card.response.scroll_to_me(Some(egui::Align::TOP));
        }
        ui.add_space(5.);
    }
}
