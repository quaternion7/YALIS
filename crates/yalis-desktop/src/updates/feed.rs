//! Release metadata is authenticated before using any field to select an installer.
use minisign_verify::{PublicKey, Signature};
use ring::digest::{Context, SHA256};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::Path,
    time::Duration,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const LIMIT: u64 = 128 * 1024;
const MAX_INSTALLER: u64 = 256 * 1024 * 1024;
#[cfg(windows)]
const PLATFORM: &str = "windows";
#[cfg(not(windows))]
const PLATFORM: &str = "linux";

#[derive(Clone)]
pub struct Feed {
    pub origin: &'static str,
    key: PublicKey,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Signed {
    pub manifest: String,
    pub signature: String,
}
#[derive(Deserialize)]
struct Release {
    schema: u32,
    project: String,
    tag: String,
    version: String,
    revision: String,
    platforms: BTreeMap<String, Platform>,
}
#[derive(Deserialize)]
struct Platform {
    target: String,
    files: BTreeMap<String, Asset>,
}
#[derive(Clone, Deserialize)]
struct Asset {
    size: u64,
    sha256: String,
}
#[derive(Clone)]
pub struct Offer {
    pub version: Version,
    pub name: String,
    pub size: u64,
    pub revision: String,
    pub hash: String,
}

impl Feed {
    pub fn configured() -> Option<Self> {
        let origin = option_env!("YALIS_UPDATE_ORIGIN")?;
        let valid = if let Some(repo) = origin.strip_prefix("https://github.com/") {
            let parts: Vec<_> = repo.split('/').collect();
            parts.len() == 2
                && parts.iter().all(|p| {
                    !p.is_empty()
                        && *p != "."
                        && *p != ".."
                        && p.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                })
        } else {
            origin
                .strip_prefix("http://127.0.0.1:")
                .and_then(|s| s.parse::<u16>().ok())
                .is_some_and(|p| p != 0)
        };
        valid.then_some(Self {
            origin,
            key: PublicKey::from_base64(option_env!("YALIS_UPDATE_PUBLIC_KEY")?).ok()?,
        })
    }
    fn get(&self, path: &str, timeout: u64) -> Result<impl Read + use<>> {
        let https = self.origin.starts_with("https:");
        let agent = ureq::Agent::config_builder()
            .https_only(https)
            .max_redirects(if https { 4 } else { 0 })
            .timeout_global(Some(Duration::from_secs(timeout)))
            .build()
            .new_agent();
        let response = agent.get(format!("{}{path}", self.origin)).call()?;
        if response.status() != 200 {
            return Err("Unexpected release server response".into());
        }
        Ok(response.into_body().into_reader())
    }
    pub fn check(&self) -> Result<(Signed, Option<Offer>)> {
        let text = |name: &str| -> Result<String> {
            let mut text = String::new();
            self.get(&format!("/releases/latest/download/{name}"), 12)?
                .take(LIMIT + 1)
                .read_to_string(&mut text)?;
            if text.len() as u64 > LIMIT {
                return Err("Release metadata exceeds the size limit".into());
            }
            Ok(text)
        };
        let signed = Signed {
            manifest: text("release.json")?,
            signature: text("release.json.minisig")?,
        };
        let offer = self.offer(&signed)?;
        Ok((signed, offer))
    }
    pub fn offer(&self, signed: &Signed) -> Result<Option<Offer>> {
        self.key.verify(
            signed.manifest.as_bytes(),
            &Signature::decode(&signed.signature)?,
            false,
        )?;
        signed.select()
    }
    pub fn download(
        &self,
        offer: &Offer,
        file: &mut fs::File,
        progress: impl FnMut(u64) -> Result<()>,
    ) -> Result<()> {
        let stream = self.get(
            &format!("/releases/download/v{}/{}", offer.version, offer.name),
            120,
        )?;
        offer.copy_verified(stream, file, progress)
    }
}
impl Signed {
    // Call only after authenticating these exact metadata bytes.
    fn select(&self) -> Result<Option<Offer>> {
        let r: Release = serde_json::from_str(&self.manifest)?;
        let version = Version::parse(&r.version)?;
        if !version.pre.is_empty()
            || r.schema != 1
            || r.project != "YALIS"
            || r.tag != format!("v{version}")
            || r.revision.len() != 40 && r.revision.len() != 64
            || !r.revision.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("Unexpected signed release identity".into());
        }
        let platform = r
            .platforms
            .get(PLATFORM)
            .ok_or("Release lacks this platform")?;
        if platform.target != yalis_build_info::TARGET {
            return Err("Release target differs from this installation".into());
        }
        let suffix = if cfg!(windows) {
            "-setup.exe"
        } else {
            ".tar.gz"
        };
        let name = format!("YALIS-{version}-{PLATFORM}-x86_64{suffix}");
        let asset = platform
            .files
            .get(&name)
            .ok_or("Installer missing from signed manifest")?;
        if asset.sha256.len() != 64
            || !asset.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || !(1..=MAX_INSTALLER).contains(&asset.size)
        {
            return Err("Invalid installer size or digest".into());
        }
        Ok(
            (version.cmp_precedence(&Version::parse(VERSION)?).is_gt()).then_some(Offer {
                version,
                name,
                revision: r.revision,
                size: asset.size,
                hash: asset.sha256.clone(),
            }),
        )
    }
}
impl Offer {
    pub fn identity(&self) -> (&Version, &str, &str) {
        (&self.version, &self.revision, &self.hash)
    }

    pub fn copy_verified(
        &self,
        mut input: impl Read,
        mut output: impl Write,
        mut progress: impl FnMut(u64) -> Result<()>,
    ) -> Result<()> {
        let mut digest = Context::new(&SHA256);
        let mut count = 0;
        let mut block = [0; 65536];
        loop {
            progress(count)?;
            let n = input.read(&mut block)?;
            if n == 0 {
                break;
            }
            count += n as u64;
            if count > self.size {
                return Err("Installer exceeded its signed size".into());
            }
            digest.update(&block[..n]);
            output.write_all(&block[..n])?;
        }
        let hash: String = digest
            .finish()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if count != self.size || hash != self.hash {
            return Err("Installer verification failed. Download again to retry.".into());
        }
        output.flush()?;
        Ok(())
    }
}
pub fn read_signed(path: &Path) -> Result<Signed> {
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(LIMIT * 4 + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > LIMIT * 4 {
        return Err("Invalid cached metadata".into());
    }
    Ok(serde_json::from_slice(&data)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn metadata(version: &str, target: &str) -> Signed {
        let suffix = if cfg!(windows) {
            "-setup.exe"
        } else {
            ".tar.gz"
        };
        let name = format!("YALIS-{version}-{PLATFORM}-x86_64{suffix}");
        let file = json!({"size":3,"sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"});
        Signed{manifest:json!({"project":"YALIS","schema":1,"revision":"a".repeat(40),
            "version":version,"tag":format!("v{version}"),"platforms":{(PLATFORM):{"target":target,"files":{(name):file}}}}).to_string(),signature:String::new()}
    }
    #[test]
    fn select_only_newer_stable_native_releases() {
        let target = yalis_build_info::TARGET;
        assert!(metadata(VERSION, target).select().unwrap().is_none());
        assert!(metadata("0.0.0", target).select().unwrap().is_none());
        assert!(metadata("99.0.0", target).select().unwrap().is_some());
        assert!(metadata("99.0.0", "another-target").select().is_err());
        assert!(metadata("99.0.0-rc.1", target).select().is_err());
    }
    #[test]
    fn reject_incomplete_appended_replaced_and_cancelled_downloads() {
        let offer = metadata("99.0.0", yalis_build_info::TARGET)
            .select()
            .unwrap()
            .unwrap();
        for bad in [&b"ab"[..], b"abcd", b"abd"] {
            assert!(
                offer
                    .copy_verified(bad, std::io::sink(), |_| Ok(()))
                    .is_err()
            );
        }
        assert!(
            offer
                .copy_verified(&b"abc"[..], std::io::sink(), |_| Err("cancel".into()))
                .is_err()
        );
        let mut result = Vec::new();
        offer
            .copy_verified(&b"abc"[..], &mut result, |_| Ok(()))
            .unwrap();
        assert_eq!(result, b"abc");
    }
}
