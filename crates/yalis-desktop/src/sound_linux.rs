use super::Event;
use libloading::Library;
use std::{
    ffi::{CString, c_char, c_int, c_void},
    io,
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    ptr,
};

type Create = unsafe extern "C" fn(*mut *mut c_void) -> c_int;
type Destroy = unsafe extern "C" fn(*mut c_void) -> c_int;
type Cancel = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type Play = unsafe extern "C" fn(*mut c_void, u32, ...) -> c_int;

pub(super) struct Player {
    _library: Library,
    context: *mut c_void,
    destroy: Destroy,
    cancel: Cancel,
    play: Play,
    paths: [CString; 5],
}
impl Player {
    pub(super) fn new() -> io::Result<Self> {
        let directory = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache")))
            .ok_or_else(|| io::Error::other("No user audio cache directory"))?
            .join("yalis/sounds");
        std::fs::create_dir_all(&directory)?;
        let mut paths = Vec::new();
        for name in [
            "connect.wav",
            "disconnect.wav",
            "switch.wav",
            "edge-on.wav",
            "edge-off.wav",
        ] {
            let path = directory.join(name);
            paths
                .push(CString::new(path.as_os_str().as_encoded_bytes()).map_err(io::Error::other)?);
        }
        // SAFETY: Fixed libcanberra ABI; all symbols are loaded before creating
        // a context. The library and context stay on this one audio thread.
        unsafe {
            let library = Library::new("libcanberra.so.0").map_err(io::Error::other)?;
            let create: Create = *library
                .get(b"ca_context_create\0")
                .map_err(io::Error::other)?;
            let destroy: Destroy = *library
                .get(b"ca_context_destroy\0")
                .map_err(io::Error::other)?;
            let cancel: Cancel = *library
                .get(b"ca_context_cancel\0")
                .map_err(io::Error::other)?;
            let play: Play = *library
                .get(b"ca_context_play\0")
                .map_err(io::Error::other)?;
            let mut context = ptr::null_mut();
            let code = create(&mut context);
            if code < 0 {
                return Err(io::Error::other(format!(
                    "libcanberra initialization failed; code={code}"
                )));
            }
            Ok(Self {
                _library: library,
                context,
                destroy,
                cancel,
                play,
                paths: paths.try_into().unwrap(),
            })
        }
    }
    pub(super) fn set_samples(&mut self, waves: [Vec<u8>; 5]) -> io::Result<()> {
        for (path, bytes) in self.paths.iter().zip(waves) {
            let path = PathBuf::from(std::ffi::OsStr::from_bytes(path.as_bytes()));
            let pending = path.with_extension("wav.new");
            std::fs::write(&pending, bytes)?;
            std::fs::rename(pending, path)?;
        }
        Ok(())
    }
    pub(super) fn play(&mut self, event: Event) -> io::Result<()> {
        let index = match event {
            Event::Connect => 0,
            Event::Disconnect => 1,
            Event::Switch => 2,
            Event::EdgesOn => 3,
            Event::EdgesOff => 4,
        };
        // SAFETY: Context/library are owned here. NUL-terminated pairs end in a
        // null key. libcanberra copies properties and plays asynchronously.
        let code = unsafe {
            (self.cancel)(self.context, 1);
            (self.play)(
                self.context,
                1,
                c"media.filename".as_ptr(),
                self.paths[index].as_ptr(),
                c"media.role".as_ptr(),
                c"event".as_ptr(),
                c"application.name".as_ptr(),
                c"YALIS".as_ptr(),
                ptr::null::<c_char>(),
            )
        };
        if code < 0 {
            return Err(io::Error::other(format!(
                "Linux event sound unavailable; code={code}"
            )));
        }
        Ok(())
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: Destroy before unloading the retained library; no Rust callback
        // or borrowed user data survives asynchronous playback.
        unsafe {
            (self.destroy)(self.context);
        }
    }
}
