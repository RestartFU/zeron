//! The remote servers this app can drive instead of its own engine, and
//! which one is chosen (none: the engine on this computer). Kept in
//! `{data_dir}/servers.json` (owner-only): each server's name, address and
//! the device token its pairing gave it (crates/rpc/src/pairing.rs).
//!
//! The choice is read once when the app starts: choosing another reloads it.
//! The Settings page's host actions (`servers.*`) are [`install`]ed here.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};
use std::cell::RefCell;
use tungstenite::http::Uri;
use zgx_script::{ScriptHost, Shared, Value};

pub const FILE: &str = "servers.json";

#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub url: String,
    pub token: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Servers {
    pub servers: Vec<Server>,
    pub active: Option<String>,
}

/// Which engine the app talks to.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Local { port: u16, data_dir: PathBuf },
    Remote { url: String, token: String },
}

impl Target {
    /// This computer's engine on `port`, unless a remote server is chosen.
    pub fn resolve(port: u16, data_dir: &Path) -> Self {
        Servers::load(data_dir).target(port, data_dir)
    }

    pub fn is_remote(&self) -> bool {
        matches!(self, Target::Remote { .. })
    }

    pub fn url(&self) -> String {
        match self {
            Target::Local { port, .. } => format!("ws://127.0.0.1:{port}"),
            Target::Remote { url, .. } => url.clone(),
        }
    }

    /// The bearer to present: a local engine's changes with every start, so
    /// it is read now; a remote server's was issued once, by its pairing.
    pub fn token(&self) -> Option<String> {
        match self {
            Target::Local { data_dir, .. } => super::rpc::read_token(data_dir),
            Target::Remote { token, .. } => Some(token.clone()),
        }
    }
}

impl Servers {
    pub fn load(data_dir: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(data_dir.join(FILE)) else {
            return Self::default();
        };
        let Ok(json) = serde_json::from_str::<Json>(&raw) else {
            eprintln!("zeron-zgx: servers: {FILE} is damaged; no remote server is used");
            return Self::default();
        };
        let text = |v: &Json, key: &str| v[key].as_str().unwrap_or_default().to_owned();
        Self {
            servers: json["servers"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| Server {
                    id: text(s, "id"),
                    name: text(s, "name"),
                    url: text(s, "url"),
                    token: text(s, "token"),
                })
                .filter(|s| !s.id.is_empty() && !s.url.is_empty())
                .collect(),
            active: json["active"].as_str().map(str::to_owned),
        }
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        use std::io::Write;
        let servers: Vec<Json> = self
            .servers
            .iter()
            .map(|s| json!({ "id": s.id, "name": s.name, "url": s.url, "token": s.token }))
            .collect();
        let body = json!({ "servers": servers, "active": self.active }).to_string();
        std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
        let temp = data_dir.join(format!(".{FILE}.{}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let written = options
            .open(&temp)
            .and_then(|mut file| {
                file.write_all(body.as_bytes())
                    .and_then(|()| file.sync_all())
            })
            .and_then(|()| std::fs::rename(&temp, data_dir.join(FILE)));
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        written.map_err(|e| e.to_string())
    }

    pub fn target(&self, port: u16, data_dir: &Path) -> Target {
        let active = self
            .active
            .as_ref()
            .and_then(|id| self.servers.iter().find(|s| &s.id == id));
        match active {
            Some(server) => Target::Remote {
                url: server.url.clone(),
                token: server.token.clone(),
            },
            None => Target::Local {
                port,
                data_dir: data_dir.to_path_buf(),
            },
        }
    }

    pub fn add(&mut self, id: &str, name: &str, url: &str, token: &str) -> Server {
        let server = Server {
            id: id.to_owned(),
            name: name.to_owned(),
            url: url.to_owned(),
            token: token.to_owned(),
        };
        self.servers.retain(|s| s.id != server.id);
        self.servers.push(server.clone());
        server
    }

    pub fn remove(&mut self, id: &str) -> Option<Server> {
        let at = self.servers.iter().position(|s| s.id == id)?;
        if self.active.as_deref() == Some(id) {
            self.active = None;
        }
        Some(self.servers.remove(at))
    }
}

/// `host:port` or `ws://host:port` as a `ws://` address. TLS isn't spoken
/// here: reach a server over SSH, a VPN (Tailscale, WireGuard) or a TLS
/// proxy that terminates it on this computer.
pub fn normalize(address: &str) -> Result<String, String> {
    let address = address.trim().trim_end_matches('/');
    let full = match address.split_once("://") {
        Some(("ws", _)) => address.to_owned(),
        Some(("wss", _)) => return Err("TLS isn't supported yet: use an SSH tunnel, a VPN or a local TLS proxy and a ws:// address".into()),
        Some(_) => return Err("the address must start with ws://".into()),
        None if address.is_empty() => return Err("enter the server's address".into()),
        None => format!("ws://{address}"),
    };
    let uri: Uri = full
        .parse()
        .map_err(|_| "that isn't an address".to_string())?;
    if uri.host().is_none() || uri.port_u16().is_none() {
        return Err("the address needs a host and a port, like 100.64.0.5:27655".into());
    }
    Ok(full)
}

/// Whether a plain `ws://` address leaves private networks: anything but
/// loopback, RFC 1918, CGNAT (100.64/10, which Tailscale uses), link-local
/// and IPv6 unique-local addresses. A name can't be told, so it warns.
pub fn exposes_traffic(url: &str) -> bool {
    let Some(host) = url
        .parse::<Uri>()
        .ok()
        .and_then(|uri| uri.host().map(str::to_owned))
    else {
        return true;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            let [a, b, ..] = ip.octets();
            !(ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || (a == 100 && (64..128).contains(&b)))
        }
        Ok(IpAddr::V6(ip)) => {
            let first = ip.segments()[0];
            !(ip.is_loopback() || first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80)
        }
        Err(_) => host != "localhost" && !host.ends_with(".localhost"),
    }
}

fn data_dir() -> Result<PathBuf, String> {
    super::data_dir().ok_or_else(|| "Zeron isn't available here".to_owned())
}

fn snapshot() -> Value {
    let engine = super::get();
    let servers = data_dir()
        .map(|dir| Servers::load(&dir))
        .unwrap_or_default();
    let rows: Vec<Value> = servers
        .servers
        .iter()
        .map(|s| {
            Value::record([
                ("id", Value::from(s.id.as_str())),
                ("name", Value::from(s.name.as_str())),
                ("url", Value::from(s.url.as_str())),
                ("exposed", Value::Bool(exposes_traffic(&s.url))),
            ])
        })
        .collect();
    Value::record([
        (
            "active",
            servers.active.as_deref().map_or(Value::Nil, Value::from),
        ),
        ("remote", Value::Bool(engine.is_remote())),
        ("revoked", Value::Bool(engine.access_revoked())),
        ("servers", Value::List(rows.into())),
    ])
}

thread_local! {
    static SHARED: RefCell<Vec<Shared>> = const { RefCell::new(Vec::new()) };
}

fn publish() {
    let value = snapshot();
    SHARED.with(|shared| {
        shared.borrow().iter().for_each(|shared| {
            shared.set(value.clone());
        })
    });
}

async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, mut rx) = zgx::task::latest();
    std::thread::spawn(move || {
        tx.send(work());
    });
    rx.recv().await
}

fn text(arg: &Value, key: &str) -> String {
    arg.field(key)
        .map(|v| crate::auth::text(&v))
        .unwrap_or_default()
        .trim()
        .to_owned()
}

async fn add(arg: Value) -> Result<Value, String> {
    let url = normalize(&text(&arg, "address"))?;
    let code = text(&arg, "code");
    if code.is_empty() {
        return Err("Enter the pairing code `zeron pair` printed on the server.".into());
    }
    let label = format!("Zeron app ({})", std::env::consts::OS);
    let paired = {
        let url = url.clone();
        off_thread(move || super::rpc::pair(&url, &code, &label))
            .await
            .ok_or("failed")?
    };
    let (id, token) = paired?;
    let name = Some(text(&arg, "name"))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| {
            url.parse::<Uri>()
                .ok()
                .and_then(|uri| uri.host().map(str::to_owned))
                .unwrap_or_else(|| url.clone())
        });
    let dir = data_dir()?;
    let mut servers = Servers::load(&dir);
    servers.add(&id, &name, &url, &token);
    servers.save(&dir)?;
    publish();
    Ok(Value::record([
        ("id", Value::from(id.as_str())),
        ("exposed", Value::Bool(exposes_traffic(&url))),
    ]))
}

async fn remove(arg: Value) -> Result<Value, String> {
    let id = text(&arg, "id");
    let dir = data_dir()?;
    let mut servers = Servers::load(&dir);
    let was_active = servers.active.as_deref() == Some(id.as_str());
    let server = servers
        .remove(&id)
        .ok_or("That server isn't in the list.")?;
    let target = Target::Remote {
        url: server.url,
        token: server.token,
    };
    let revoked = off_thread(move || {
        let _ = super::rpc::call_blocking(
            &target,
            "DeviceRevoke",
            json!({ "id": id }),
            std::time::Duration::from_secs(5),
        );
        matches!(
            super::rpc::dial(&target),
            Err(super::rpc::DialError::Unauthorized)
        )
    })
    .await
    .unwrap_or(false);
    servers.save(&dir)?;
    publish();
    Ok(Value::record([
        ("revoked", Value::Bool(revoked)),
        ("was_active", Value::Bool(was_active)),
    ]))
}

fn select(arg: &Value) -> Result<Value, String> {
    let id = text(arg, "id");
    let dir = data_dir()?;
    let mut servers = Servers::load(&dir);
    if !id.is_empty() && !servers.servers.iter().any(|s| s.id == id) {
        return Err("That server isn't in the list.".into());
    }
    servers.active = Some(id).filter(|id| !id.is_empty());
    servers.save(&dir)?;
    publish();
    Ok(Value::Nil)
}

pub fn install(host: &ScriptHost) {
    SHARED.with(|shared| shared.borrow_mut().push(host.shared("servers", snapshot())));
    host.async_action("servers.list", |_| async {
        publish();
        Ok(snapshot())
    });
    host.async_action("servers.add", |arg| {
        let allowed = crate::plugins::preview::refuse("servers.add");
        async move {
            allowed?;
            add(arg).await
        }
    });
    host.async_action("servers.remove", |arg| {
        let allowed = crate::plugins::preview::refuse("servers.remove");
        async move {
            allowed?;
            remove(arg).await
        }
    });
    host.async_action("servers.select", |arg| {
        let allowed = crate::plugins::preview::refuse("servers.select");
        async move {
            allowed?;
            select(&arg)
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zgx-servers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn no_choice_is_this_computers_engine() {
        let dir = dir("local");
        assert_eq!(
            Target::resolve(27654, &dir),
            Target::Local {
                port: 27654,
                data_dir: dir.clone()
            }
        );
        assert_eq!(Target::resolve(27654, &dir).url(), "ws://127.0.0.1:27654");
    }

    #[test]
    fn a_chosen_server_is_the_target_and_survives_a_restart() {
        let dir = dir("chosen");
        let mut servers = Servers::default();
        let added = servers.add("dev1", "vps", "ws://100.64.0.5:27655", &"ab".repeat(32));
        servers.active = Some(added.id.clone());
        servers.save(&dir).unwrap();

        let target = Target::resolve(27654, &dir);
        assert_eq!(
            target,
            Target::Remote {
                url: "ws://100.64.0.5:27655".into(),
                token: "ab".repeat(32)
            }
        );
        assert!(target.is_remote());
        assert_eq!(target.token(), Some("ab".repeat(32)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(dir.join(FILE))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn removing_the_chosen_server_returns_to_the_local_engine() {
        let dir = dir("remove");
        let mut servers = Servers::default();
        let id = servers.add("dev1", "vps", "ws://10.0.0.2:1", "tok").id;
        servers.active = Some(id.clone());
        assert!(servers.remove(&id).is_some());
        assert!(servers.remove(&id).is_none());
        servers.save(&dir).unwrap();
        assert!(!Target::resolve(1, &dir).is_remote());
    }

    #[test]
    fn a_damaged_file_means_no_remote_server() {
        let dir = dir("damaged");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE), "{").unwrap();
        assert!(!Target::resolve(1, &dir).is_remote());
    }

    #[test]
    fn addresses_are_normalized_and_tls_is_refused() {
        assert_eq!(
            normalize(" 10.0.0.2:27655/ ").unwrap(),
            "ws://10.0.0.2:27655"
        );
        assert_eq!(normalize("ws://box.ts.net:1").unwrap(), "ws://box.ts.net:1");
        assert!(normalize("wss://box:1").unwrap_err().contains("TLS"));
        assert!(normalize("").is_err());
        assert!(normalize("10.0.0.2").is_err());
    }

    #[test]
    fn only_private_addresses_go_unwarned() {
        for quiet in [
            "ws://127.0.0.1:1",
            "ws://[::1]:1",
            "ws://192.168.1.4:1",
            "ws://10.1.2.3:1",
            "ws://172.16.0.1:1",
            "ws://100.64.0.1:1",
            "ws://100.127.255.1:1",
            "ws://169.254.1.1:1",
            "ws://[fd12::1]:1",
            "ws://localhost:1",
        ] {
            assert!(!exposes_traffic(quiet), "{quiet}");
        }
        for loud in [
            "ws://8.8.8.8:1",
            "ws://100.128.0.1:1",
            "ws://172.32.0.1:1",
            "ws://[2001:db8::1]:1",
            "ws://example.com:1",
        ] {
            assert!(exposes_traffic(loud), "{loud}");
        }
    }
}
