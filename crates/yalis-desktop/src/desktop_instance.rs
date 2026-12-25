//! One UI per state directory. Reopening asks the existing UI to show itself.
use std::{
    fs,
    io::{self},
    os::unix::{fs::PermissionsExt, net::UnixDatagram},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use yalis_service::InstanceLock;

pub struct Owner {
    listener: Option<UnixDatagram>,
    socket: PathBuf,
    _lock: InstanceLock,
    pending: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    task: Option<std::thread::JoinHandle<()>>,
}
impl Owner {
    pub fn claim(directory: &Path, reveal: bool) -> io::Result<Option<Self>> {
        fs::create_dir_all(directory)?;
        let socket = directory.join("desktop.sock");
        let lock = match InstanceLock::acquire(&directory.join("desktop.lock")) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if !reveal {
                    return Ok(None);
                }
                // The winner may still be binding its listener. Never remove
                // its socket or launch another UI during this startup race.
                let notification = UnixDatagram::unbound()?;
                notification.set_nonblocking(true)?;
                for _ in 0..40 {
                    if notification.send_to(b"O", &socket).is_ok() {
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                return Err(io::Error::other(
                    "YALIS is already running; its window is not responding yet",
                ));
            }
            Err(error) => return Err(error),
        };
        match fs::remove_file(&socket) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        let listener = UnixDatagram::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Some(Self {
            listener: Some(listener),
            socket,
            _lock: lock,
            pending: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            task: None,
        }))
    }
    pub fn attach(&mut self, ctx: &eframe::egui::Context) -> io::Result<()> {
        let Some(listener) = &self.listener else {
            return Ok(());
        };
        let receiver = listener.try_clone()?;
        receiver.set_read_timeout(Some(Duration::from_millis(100)))?;
        receiver.set_nonblocking(false)?;
        // A separate wake path is necessary while the configuration window is
        // hidden: repaint polling alone cannot wake every X11 event-loop state.
        let ctx = ctx.clone();
        let pending = self.pending.clone();
        let stop = self.stop.clone();
        self.task = Some(std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let mut byte = [0; 2];
                if receiver
                    .recv(&mut byte)
                    .is_ok_and(|n| n == 1 && byte[0] == b'O')
                {
                    pending.store(true, Ordering::Release);
                    ctx.request_repaint();
                }
            }
        }));
        self.listener.take();
        Ok(())
    }
    pub fn open_requested(&self) -> bool {
        let Some(listener) = &self.listener else {
            return self.pending.swap(false, Ordering::AcqRel);
        };
        let mut open = false;
        for _ in 0..16 {
            let mut byte = [0; 2];
            match listener.recv(&mut byte) {
                Ok(1) if byte[0] == b'O' => open = true,
                Ok(_) => (),
                Err(_) => break,
            }
        }
        open
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
        let _ = fs::remove_file(&self.socket);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reopening_hands_off_without_replacing_the_owner() {
        let dir = std::env::temp_dir().join(format!("yalis-ui-instance-{}", std::process::id()));
        let mut first = Owner::claim(&dir, true).unwrap().unwrap();
        assert!(Owner::claim(&dir, true).unwrap().is_none());
        assert!(first.open_requested());
        assert!(!first.open_requested());
        first.attach(&eframe::egui::Context::default()).unwrap();
        assert!(Owner::claim(&dir, true).unwrap().is_none());
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while !first.open_requested() {
            assert!(
                std::time::Instant::now() < deadline,
                "Hidden UI handoff was lost"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(Owner::claim(&dir, false).unwrap().is_none());
        assert!(!first.open_requested());
        drop(first);
        // A dead process leaves a lock file, which must not block restart.
        drop(Owner::claim(&dir, true).unwrap().unwrap());
        fs::remove_dir_all(dir).unwrap();
    }
}
