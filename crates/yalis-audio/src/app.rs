//! Local audio configuration. Remote peers never supply endpoint names/commands.
use serde::{Deserialize, Serialize};
use std::{io, net::SocketAddr, path::PathBuf};
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub peer: Option<String>,
    pub send: bool,
    pub receive: bool,
    pub input: Option<String>,
    pub output: Option<String>,
}
impl Settings {
    pub fn validate(&self) -> io::Result<()> {
        for id in [&self.peer, &self.input, &self.output]
            .into_iter()
            .flatten()
        {
            if id.is_empty() || id.len() > 2048 || id.chars().any(char::is_control) {
                return Err(io::Error::other("Invalid audio selection"));
            }
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub bind: SocketAddr,
    pub host: bool,
    pub profile: PathBuf,
    pub certificate: Vec<u8>,
    pub peer: Option<SocketAddr>,
    pub source: String,
    pub sink: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub direction: String,
}
