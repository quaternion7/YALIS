//! Optional audio enrollment follows the configured input pin, never app-supplied peers.
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use yalis_transport::{AudioHub, AudioPoll, RemoteAudio};
static HOST: Mutex<Option<(u64, String)>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);
pub(crate) struct ConfiguredHost {
    generation: u64,
    hub: Arc<AudioHub>,
}
pub(crate) fn configure(certificate: &[u8], hub: Arc<AudioHub>) -> ConfiguredHost {
    let generation = NEXT.fetch_add(1, Ordering::Relaxed);
    *HOST.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((generation, STANDARD.encode(certificate)));
    ConfiguredHost { generation, hub }
}
impl Drop for ConfiguredHost {
    fn drop(&mut self) {
        let mut host = HOST.lock().unwrap_or_else(|e| e.into_inner());
        if host
            .as_ref()
            .is_some_and(|(generation, _)| *generation == self.generation)
        {
            *host = None;
            let _ = self.hub.poll(AudioPoll::default(), &[]);
        }
    }
}
pub(crate) fn poll(poll: AudioPoll) -> std::io::Result<Vec<RemoteAudio>> {
    let host = HOST.lock().unwrap_or_else(|e| e.into_inner());
    let Some((_, key)) = &*host else {
        return Ok(Vec::new());
    };
    crate::interactions::hub()
        .audio
        .poll(poll, std::slice::from_ref(key))
}
