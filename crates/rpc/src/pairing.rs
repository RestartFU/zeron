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

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LEN: usize = 10;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Device {
    id: String,
    label: String,
    token_hash: String,
}

#[derive(Default)]
struct State {
    code: Option<(String, Instant)>,
    devices: Vec<Device>,
}

pub struct Pairing {
    path: PathBuf,
    state: Mutex<State>,
    revoked: broadcast::Sender<String>,
}

fn token_hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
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
            state: Mutex::new(State { code: None, devices }),
            revoked: broadcast::channel(16).0,
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn persist(&self, devices: &[Device]) -> io::Result<()> {
        write_token(&self.path, &serde_json::to_string(devices).map_err(io::Error::other)?)
    }

    pub fn create_code(&self) -> io::Result<String> {
        let mut bytes = [0u8; CODE_LEN];
        getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
        let code: String = bytes.iter().map(|b| ALPHABET[usize::from(b & 31)] as char).collect();
        self.state().code = Some((code.clone(), Instant::now() + CODE_TTL));
        Ok(code)
    }

    pub fn redeem(&self, code: &str, label: &str) -> io::Result<Option<(String, String)>> {
        let presented: String = code.chars().filter(|c| !matches!(c, '-' | ' ')).map(|c| c.to_ascii_uppercase()).collect();
        let mut state = self.state();
        let live = state.code.as_ref().is_some_and(|(code, expires)| {
            constant_time_eq(presented.as_bytes(), code.as_bytes()) && Instant::now() < *expires
        });
        if !live {
            return Ok(None);
        }
        state.code = None;
        let token = generate_token()?;
        let id = generate_token()?[..16].to_owned();
        let mut devices = state.devices.clone();
        devices.push(Device { id: id.clone(), label: label.chars().take(64).collect(), token_hash: token_hash(&token) });
        self.persist(&devices)?;
        state.devices = devices;
        Ok(Some((id, token)))
    }

    pub fn authenticate(&self, token: &str) -> Option<String> {
        let presented = token_hash(token);
        self.state().devices.iter().fold(None, |found, device| {
            let hit = constant_time_eq(presented.as_bytes(), device.token_hash.as_bytes());
            found.or_else(|| hit.then(|| device.id.clone()))
        })
    }

    pub fn revoke(&self, id: &str) -> io::Result<()> {
        let mut state = self.state();
        let remaining: Vec<Device> = state.devices.iter().filter(|d| d.id != id).cloned().collect();
        self.persist(&remaining)?;
        state.devices = remaining;
        let _ = self.revoked.send(id.to_owned());
        Ok(())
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

/// `device: None` is the server's own IPC; `Some` is a paired device, which
/// mints no codes and may only revoke itself.
pub struct PairingService {
    pub inner: Arc<dyn RpcService>,
    pub pairing: Arc<Pairing>,
    pub listening: bool,
    pub device: Option<String>,
}

#[async_trait::async_trait]
impl RpcService for PairingService {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
        let failed = |err: io::Error| RpcError::Failed(err.to_string());
        match (method, &self.device) {
            (methods::PAIR_CREATE, Some(_)) => Err(RpcError::Failed("PairCreate is only open on the server itself".into())),
            (methods::PAIR_CREATE, None) if !self.listening => Err(RpcError::Failed(
                "this engine is not accepting remote connections; start it with `zeron headless --listen <addr>`".into(),
            )),
            (methods::PAIR_CREATE, None) => {
                let code = self.pairing.create_code().map_err(failed)?;
                RpcReply::value(&serde_json::json!({ "code": code, "expiresInSecs": CODE_TTL.as_secs() }))
            }
            (methods::DEVICE_REVOKE, Some(id)) => {
                self.pairing.revoke(id).map_err(failed)?;
                RpcReply::value(&serde_json::json!({ "revoked": true }))
            }
            _ => self.inner.handle(method, params).await,
        }
    }
}
