//! Development pilot files. No installer, device access or automatic peer trust.
use crate::{Configuration, ConfiguredRole, Result, Settings};
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};
use yalis_transport::{Credentials, PEER_NAME};

pub const PILOT_HOST_PORT: u16 = 24192;
pub const PILOT_CLIENT_PORT: u16 = 24193;
pub const PILOT_SECONDS: u64 = 120;
pub const PILOT_WAIT_SECONDS: u64 = 300;

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)?;
    Ok(())
}
pub fn prepare_pilot_identity(directory: &Path) -> Result<()> {
    fs::create_dir(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    }
    let identity = rcgen::generate_simple_self_signed(vec![PEER_NAME.into()])?;
    write_new(&directory.join("certificate.der"), identity.cert.der())?;
    write_new(
        &directory.join("private-key.der"),
        &identity.signing_key.serialize_der(),
    )?;
    Ok(())
}
fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(16385).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() > 16384 {
        return Err(io::Error::other("Pilot identity file length limit").into());
    }
    Ok(bytes)
}
pub fn pilot_public_identity(directory: &Path) -> Result<String> {
    Ok(STANDARD.encode(read_bounded(&directory.join("certificate.der"))?))
}
pub struct PilotConfig {
    pub settings: Settings,
    pub multi: Option<crate::multi_peer::MultiPeerSettings>,
    pub credentials: Credentials,
}
impl PilotConfig {
    pub fn load(directory: &Path, role: ConfiguredRole) -> Result<Self> {
        let config = Self::load_application(directory)?;
        let settings = &config.settings;
        if config.multi.is_some()
            || settings.role != role
            || !settings.connect_automatically
            || settings.start_automatically
        {
            return Err(io::Error::other("Pilot requires the intended role, explicit peer, manual OS start and automatic connection").into());
        }
        Ok(config)
    }
    /// Installed service configuration. Loading creates no input or connection.
    pub fn load_application(directory: &Path) -> Result<Self> {
        let configuration = Configuration::load(&directory.join("settings.toml"))?;
        let settings = configuration.common();
        let multi = configuration.multi().cloned();
        let credentials = Credentials {
            certificate: CertificateDer::from(read_bounded(&directory.join("certificate.der"))?),
            private_key: PrivatePkcs8KeyDer::from(read_bounded(
                &directory.join("private-key.der"),
            )?)
            .into(),
        };
        let mut roots = rustls::RootCertStore::empty();
        roots.add(credentials.certificate.clone())?;
        // Validate the key/certificate pair without opening a network endpoint.
        rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(
            vec![credentials.certificate.clone()],
            credentials.private_key.clone_key(),
        )?;
        Ok(Self {
            settings,
            multi,
            credentials,
        })
    }
}
