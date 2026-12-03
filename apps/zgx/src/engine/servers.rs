//! The paired servers this app can drive instead of its own engine, and the
//! one chosen, kept in `{data_dir}/servers.json` (owner-only: it holds each
//! server's device token). The choice is read once at launch.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tungstenite::http::Uri;
use zgx_script::{ScriptHost, Shared, Value};

const FILE: &str = "servers.json";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    pub id: String,
    pub url: String,
    pub token: String,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Servers {
    pub servers: Vec<Server>,
    pub active: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Local { port: u16, data_dir: PathBuf },
    Remote { url: String, token: String },
}

impl Target {
    pub fn resolve(port: u16, data_dir: &Path) -> Self {
        let Servers { servers, active } = Servers::load(data_dir);
        match servers.into_iter().find(|s| Some(&s.id) == active.as_ref()) {
            Some(Server { url, token, .. }) => Target::Remote { url, token },
            None => Target::Local { port, data_dir: data_dir.to_path_buf() },
        }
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

    pub fn token(&self) -> Option<String> {
        match self {
            Target::Local { data_dir, .. } => super::rpc::read_token(data_dir),
            Target::Remote { token, .. } => Some(token.clone()),
        }
    }
}

impl Servers {
    pub fn load(data_dir: &Path) -> Self {
        let raw = std::fs::read_to_string(data_dir.join(FILE)).unwrap_or_default();
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        use std::io::Write;
        let body = serde_json::to_string(self).map_err(|e| e.to_string())?;
        let temp = data_dir.join(format!(".{FILE}.{}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        std::fs::create_dir_all(data_dir)
            .and_then(|()| options.open(&temp))
            .and_then(|mut file| file.write_all(body.as_bytes()).and_then(|()| file.sync_all()))
            .and_then(|()| std::fs::rename(&temp, data_dir.join(FILE)))
            .inspect_err(|_| drop(std::fs::remove_file(&temp)))
            .map_err(|e| e.to_string())
    }

    pub fn remove(&mut self, id: &str) -> Option<Server> {
        let at = self.servers.iter().position(|s| s.id == id)?;
        if self.active.as_deref() == Some(id) {
            self.active = None;
        }
        Some(self.servers.remove(at))
    }
}

pub fn normalize(address: &str) -> Result<String, String> {
    let address = address.trim().trim_end_matches('/');
    if address.starts_with("wss://") {
        return Err("TLS isn't supported yet: reach the server over SSH, a VPN or a local TLS proxy and use ws://".into());
    }
    let url = if address.contains("://") { address.to_owned() } else { format!("ws://{address}") };
    match url.parse::<Uri>() {
        Ok(uri) if uri.scheme_str() == Some("ws") && uri.host().is_some() && uri.port_u16().is_some() => Ok(url),
        _ => Err("Enter the server's address and port, like 100.64.0.5:27655".into()),
    }
}

thread_local! {
    static SHARED: RefCell<Vec<Shared>> = const { RefCell::new(Vec::new()) };
}

fn data_dir() -> Result<PathBuf, String> {
    super::data_dir().ok_or_else(|| "Zeron isn't available here".to_owned())
}

fn snapshot() -> Value {
    let servers = data_dir().map(|dir| Servers::load(&dir)).unwrap_or_default();
    let rows = servers.servers.iter().map(|s| {
        Value::record([("id", Value::from(s.id.as_str())), ("url", Value::from(s.url.as_str()))])
    });
    Value::record([
        ("active", servers.active.as_deref().map_or(Value::Nil, Value::from)),
        ("servers", Value::List(rows.collect::<Vec<_>>().into())),
    ])
}

fn publish() {
    let value = snapshot();
    SHARED.with(|shared| {
        for shared in shared.borrow().iter() {
            shared.set(value.clone());
        }
    });
}

fn text(arg: &Value, key: &str) -> String {
    arg.field(key).map(crate::auth::text).unwrap_or_default().trim().to_owned()
}

async fn add(arg: Value) -> Result<Value, String> {
    let url = normalize(&text(&arg, "address"))?;
    let code = text(&arg, "code");
    let label = format!("Zeron app ({})", std::env::consts::OS);
    let target = url.clone();
    let (id, token) = crate::plugins::off_thread(move || super::rpc::pair(&target, &code, &label)).await.ok_or("failed")??;
    let dir = data_dir()?;
    let mut servers = Servers::load(&dir);
    servers.servers.retain(|s| s.id != id);
    servers.servers.push(Server { id, url, token });
    servers.save(&dir)?;
    publish();
    Ok(Value::Nil)
}

async fn remove(arg: Value) -> Result<Value, String> {
    let dir = data_dir()?;
    let mut servers = Servers::load(&dir);
    let server = servers.remove(&text(&arg, "id")).ok_or("That server isn't in the list.")?;
    servers.save(&dir)?;
    publish();
    let target = Target::Remote { url: server.url, token: server.token };
    let revoked = crate::plugins::off_thread(move || {
        let _ = super::rpc::call_blocking(&target, "DeviceRevoke", json!({}), std::time::Duration::from_secs(5));
        matches!(super::rpc::dial(&target), Err(super::rpc::DialError::Unauthorized))
    });
    Ok(Value::Bool(revoked.await.unwrap_or(false)))
}

fn select(arg: &Value) -> Result<Value, String> {
    let id = Some(text(arg, "id")).filter(|id| !id.is_empty());
    let dir = data_dir()?;
    let mut servers = Servers::load(&dir);
    if id.as_ref().is_some_and(|id| !servers.servers.iter().any(|s| &s.id == id)) {
        return Err("That server isn't in the list.".into());
    }
    servers.active = id;
    servers.save(&dir)?;
    publish();
    Ok(Value::Nil)
}

pub fn install(host: &ScriptHost) {
    SHARED.with(|shared| shared.borrow_mut().push(host.shared("servers", snapshot())));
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

    fn paired(active: bool) -> Servers {
        let server = Server { id: "dev1".into(), url: "ws://100.64.0.5:27655".into(), token: "ab".repeat(32) };
        Servers { servers: vec![server], active: active.then(|| "dev1".into()) }
    }

    #[test]
    fn no_choice_is_this_computers_engine() {
        let dir = dir("local");
        assert_eq!(Target::resolve(27654, &dir), Target::Local { port: 27654, data_dir: dir.clone() });
        assert_eq!(Target::resolve(27654, &dir).url(), "ws://127.0.0.1:27654");
        paired(false).save(&dir).unwrap();
        assert!(!Target::resolve(27654, &dir).is_remote());
    }

    #[test]
    fn a_chosen_server_is_the_target_and_survives_a_restart() {
        let dir = dir("chosen");
        paired(true).save(&dir).unwrap();
        let target = Target::resolve(27654, &dir);
        assert_eq!(target, Target::Remote { url: "ws://100.64.0.5:27655".into(), token: "ab".repeat(32) });
        assert_eq!(target.token(), Some("ab".repeat(32)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn removing_the_chosen_server_returns_to_the_local_engine() {
        let dir = dir("remove");
        let mut servers = paired(true);
        assert!(servers.remove("dev1").is_some());
        assert!(servers.remove("dev1").is_none());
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
        assert_eq!(normalize(" 10.0.0.2:27655/ ").unwrap(), "ws://10.0.0.2:27655");
        assert_eq!(normalize("ws://box.ts.net:1").unwrap(), "ws://box.ts.net:1");
        assert!(normalize("wss://box:1").unwrap_err().contains("TLS"));
        assert!(normalize("http://box:1").is_err());
        assert!(normalize("").is_err());
        assert!(normalize("10.0.0.2").is_err());
    }
}
