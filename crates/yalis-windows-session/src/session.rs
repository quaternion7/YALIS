use crate::{SourceReply, SourceRequest};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};
use yalis_core::OWNER_STALL_MS;
use yalis_service::SwitchKey;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum SessionCommand {
    Poll {
        sequence: u64,
        echo: u64,
        source: Vec<SourceRequest>,
    },
    ConfigureHost {
        sequence: u64,
        echo: u64,
        binding: Vec<SwitchKey>,
        #[serde(default)]
        unattended_startup_check: bool,
    },
    ConfigureApplicationHost {
        sequence: u64,
        echo: u64,
        binding: Vec<SwitchKey>,
    },
    ConfigureCoordinatedHost {
        sequence: u64,
        echo: u64,
        binding: Vec<SwitchKey>,
    },
    ConfigureClient {
        sequence: u64,
        echo: u64,
        repeat: yalis_service::RepeatSettings,
    },
    PollClient {
        sequence: u64,
        echo: u64,
        frames: Vec<Vec<u8>>,
    },
    Stop {
        sequence: u64,
        echo: u64,
    },
}
impl SessionCommand {
    pub fn sequence(&self) -> u64 {
        match self {
            Self::Poll { sequence, .. }
            | Self::ConfigureHost { sequence, .. }
            | Self::ConfigureApplicationHost { sequence, .. }
            | Self::ConfigureCoordinatedHost { sequence, .. }
            | Self::ConfigureClient { sequence, .. }
            | Self::PollClient { sequence, .. }
            | Self::Stop { sequence, .. } => *sequence,
        }
    }
    pub fn echo(&self) -> u64 {
        match self {
            Self::Poll { echo, .. }
            | Self::ConfigureHost { echo, .. }
            | Self::ConfigureApplicationHost { echo, .. }
            | Self::ConfigureCoordinatedHost { echo, .. }
            | Self::ConfigureClient { echo, .. }
            | Self::PollClient { echo, .. }
            | Self::Stop { echo, .. } => *echo,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionStatus {
    pub sequence: u64,
    pub challenge: u64,
    pub session: u32,
    pub desktop: String,
    pub captured_events: u64,
    #[serde(default)]
    pub deferred_replies: usize,
    pub input_authority: bool,
    pub request_secure_attention: bool,
    pub source_ready: bool,
    pub pilot_stopped: bool,
    pub source: Vec<SourceReply>,
    #[serde(default)]
    pub host_phase: Option<String>,
    #[serde(default)]
    pub destination: Vec<Vec<u8>>,
    /// Metadata from the most recent capture cycle; no input identities/data.
    #[serde(default)]
    pub source_cycle_us: u64,
}

/// The session owner gets no arrival-based lease renewal from queued Polls.
pub struct OwnerLease {
    probes: BTreeMap<u64, u64>,
    challenge: u64,
    last_issue: u64,
    deadline: u64,
    now: u64,
}
impl OwnerLease {
    pub fn new(now: u64) -> Self {
        Self {
            probes: BTreeMap::from([(1, now)]),
            challenge: 1,
            last_issue: now,
            deadline: now.saturating_add(OWNER_STALL_MS),
            now,
        }
    }
    /// Only while no native input authority exists, after bounded startup.
    /// Old queued echoes are discarded; activation waits for the new challenge.
    pub fn rebase_unarmed(&mut self, now: u64) -> io::Result<u64> {
        self.challenge = self
            .challenge
            .checked_add(1)
            .filter(|n| *n < u64::MAX)
            .ok_or_else(|| io::Error::other("Session challenge exhausted"))?;
        self.probes.clear();
        self.probes.insert(self.challenge, now);
        self.last_issue = now;
        self.now = now;
        self.deadline = now.saturating_add(OWNER_STALL_MS);
        Ok(self.challenge)
    }
    pub fn check(&mut self, now: u64) -> io::Result<()> {
        if now < self.now || now >= self.deadline {
            return Err(io::Error::other(format!(
                "Session owner progress lease expired; now_ms={now}; deadline_ms={}; last_check_ms={}",
                self.deadline, self.now
            )));
        }
        self.now = now;
        Ok(())
    }
    pub fn receive(&mut self, echo: u64, now: u64) -> io::Result<u64> {
        self.check(now)?;
        let sent = *self
            .probes
            .get(&echo)
            .ok_or_else(|| io::Error::other("Unknown session owner challenge"))?;
        if now >= sent.saturating_add(OWNER_STALL_MS) {
            return Err(io::Error::other("Expired session owner challenge"));
        }
        self.deadline = self.deadline.max(sent.saturating_add(OWNER_STALL_MS));
        self.probes
            .retain(|_, sent| now < sent.saturating_add(OWNER_STALL_MS));
        if now.saturating_sub(self.last_issue) >= 20 {
            self.challenge = self
                .challenge
                .checked_add(1)
                .filter(|n| *n < u64::MAX)
                .ok_or_else(|| io::Error::other("Session challenge exhausted"))?;
            self.probes.insert(self.challenge, now);
            self.last_issue = now;
        }
        Ok(self.challenge)
    }
}
