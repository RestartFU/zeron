//! Remote pairing: a one-time code trades for a long-lived device token, and
//! the paired devices persist at `{data_dir}/paired-devices.json`.
//!
//! The per-start `ipc-token` cannot be the credential (it is re-minted on
//! every engine start), so a device gets a token of its own. Only its SHA-256
//! is kept, so the file leaks no usable credential.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;
use tokio::time::Instant;

use crate::ipc_auth::{constant_time_eq, generate_token, hex, write_token};
use crate::{RpcError, RpcReply, RpcService, methods};

pub const FILE_NAME: &str = "paired-devices.json";
pub const CODE_HEADER: &str = "x-zeron-pair";
pub const LABEL_HEADER: &str = "x-zeron-device-label";
pub const TOKEN_HEADER: &str = "x-zeron-device-token";
pub const ID_HEADER: &str = "x-zeron-device-id";
pub const CODE_TTL: Duration = Duration::from_secs(300);
pub const LOCKOUT: Duration = Duration::from_secs(60);
pub const MAX_FAILURES: u32 = 5;

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LEN: usize = 10;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct PairedDevice {
    pub id: String,
    pub label: String,
    pub created: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct PairCode {
    pub code: String,
    pub expires_in_secs: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Stored {
    #[serde(flatten)]
    device: PairedDevice,
    token_hash: String,
}

#[derive(Debug)]
pub enum PairError {
    Refused,
    LockedOut,
    Io(io::Error),
}

#[derive(Default)]
struct State {
    code: Option<(String, Instant)>,
    failures: u32,
    locked_until: Option<Instant>,
    devices: Vec<Stored>,
}

pub struct Pairing {
    path: PathBuf,
    state: Mutex<State>,
    revoked: broadcast::Sender<String>,
}

fn token_hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn normalize(code: &str) -> String {
    code.chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

impl Pairing {
    pub fn open(data_dir: &Path) -> io::Result<Self> {
        let path = data_dir.join(FILE_NAME);
        let devices = match std::fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str(&raw).map_err(io::Error::other)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err),
        };
        Ok(Self {
            path,
            state: Mutex::new(State {
                devices,
                ..State::default()
            }),
            revoked: broadcast::channel(16).0,
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn persist(&self, devices: &[Stored]) -> io::Result<()> {
        write_token(
            &self.path,
            &serde_json::to_string(devices).map_err(io::Error::other)?,
        )
    }

    pub fn create_code(&self) -> io::Result<PairCode> {
        let mut bytes = [0u8; CODE_LEN];
        getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
        let code: String = bytes
            .iter()
            .map(|b| ALPHABET[usize::from(b & 31)] as char)
            .collect();
        self.state().code = Some((code.clone(), Instant::now() + CODE_TTL));
        Ok(PairCode {
            code,
            expires_in_secs: CODE_TTL.as_secs(),
        })
    }

    pub fn redeem(&self, code: &str, label: &str) -> Result<(PairedDevice, String), PairError> {
        let now = Instant::now();
        let mut state = self.state();
        if state.locked_until.is_some_and(|until| now < until) {
            return Err(PairError::LockedOut);
        }
        let presented = normalize(code);
        let good = state.code.as_ref().is_some_and(|(code, expires)| {
            let matches = constant_time_eq(presented.as_bytes(), code.as_bytes());
            matches && now < *expires
        });
        if !good {
            state.failures += 1;
            if state.failures >= MAX_FAILURES {
                state.failures = 0;
                state.locked_until = Some(now + LOCKOUT);
            }
            return Err(PairError::Refused);
        }
        state.code = None;
        state.failures = 0;
        let token = generate_token().map_err(PairError::Io)?;
        let device = PairedDevice {
            id: generate_token().map_err(PairError::Io)?[..16].to_owned(),
            label: label.chars().take(64).collect(),
            created: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        };
        let mut devices = state.devices.clone();
        devices.push(Stored {
            device: device.clone(),
            token_hash: token_hash(&token),
        });
        self.persist(&devices).map_err(PairError::Io)?;
        state.devices = devices;
        Ok((device, token))
    }

    pub fn authenticate(&self, token: &str) -> Option<String> {
        let presented = token_hash(token);
        let state = self.state();
        state.devices.iter().fold(None, |found, stored| {
            let hit = constant_time_eq(presented.as_bytes(), stored.token_hash.as_bytes());
            found.or_else(|| hit.then(|| stored.device.id.clone()))
        })
    }

    pub fn list(&self) -> Vec<PairedDevice> {
        self.state()
            .devices
            .iter()
            .map(|s| s.device.clone())
            .collect()
    }

    pub fn revoke(&self, id: &str) -> io::Result<bool> {
        let mut state = self.state();
        let remaining: Vec<Stored> = state
            .devices
            .iter()
            .filter(|s| s.device.id != id)
            .cloned()
            .collect();
        if remaining.len() == state.devices.len() {
            return Ok(false);
        }
        self.persist(&remaining)?;
        state.devices = remaining;
        let _ = self.revoked.send(id.to_owned());
        Ok(true)
    }

    pub fn subscribe_revoked(&self) -> broadcast::Receiver<String> {
        self.revoked.subscribe()
    }
}

pub async fn revoked(mut feed: broadcast::Receiver<String>, id: &str) {
    loop {
        match feed.recv().await {
            Ok(revoked) if revoked == id => return,
            Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
            _ => {}
        }
    }
}

/// The server's own side of pairing, on its loopback IPC only: minting codes
/// and listing or removing devices for `zeron pair` and `zeron devices`.
pub struct PairingService {
    pub inner: Arc<dyn RpcService>,
    pub pairing: Arc<Pairing>,
    pub listening: bool,
}

#[async_trait::async_trait]
impl RpcService for PairingService {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
        let failed = |err: io::Error| RpcError::Failed(err.to_string());
        match method {
            methods::PAIR_CREATE if !self.listening => Err(RpcError::Failed(
                "this engine is not accepting remote connections; start it with `zeron headless --listen <addr>`"
                    .into(),
            )),
            methods::PAIR_CREATE => RpcReply::value(&self.pairing.create_code().map_err(failed)?),
            methods::DEVICE_LIST => RpcReply::value(&serde_json::json!({ "devices": self.pairing.list() })),
            methods::DEVICE_REVOKE => {
                let id = params.get("id").and_then(serde_json::Value::as_str).unwrap_or_default();
                let revoked = self.pairing.revoke(id).map_err(failed)?;
                RpcReply::value(&serde_json::json!({ "revoked": revoked }))
            }
            _ => self.inner.handle(method, params).await,
        }
    }
}
