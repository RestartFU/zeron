use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use zeron_rpc::pairing::{CODE_HEADER, CODE_TTL, ID_HEADER, LABEL_HEADER, Pairing, PairingService, TOKEN_HEADER};
use zeron_rpc::{RpcError, RpcReply, RpcService, connect_ws, methods, serve_remote_listener};

struct Echo;

#[async_trait]
impl RpcService for Echo {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
        RpcReply::value(&serde_json::json!({ "method": method, "params": params }))
    }
}

struct Server {
    url: String,
    pairing: Arc<Pairing>,
    dir: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
}

async fn remote(dir: tempfile::TempDir) -> Server {
    let pairing = Arc::new(Pairing::open(dir.path()).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(serve_remote_listener(listener, Arc::new(Echo), pairing.clone()));
    Server { url, pairing, dir, task }
}

async fn restarted(server: Server) -> Server {
    server.task.abort();
    let _ = server.task.await;
    remote(server.dir).await
}

async fn handshake(url: &str, headers: &[(&'static str, &str)]) -> Result<(String, String), String> {
    let mut request = url.into_client_request().unwrap();
    for (name, value) in headers {
        request.headers_mut().insert(*name, value.parse().unwrap());
    }
    let (_, response) = tokio_tungstenite::connect_async(request).await.map_err(|e| e.to_string())?;
    let header = |name: &str| response.headers().get(name).map(|v| v.to_str().unwrap().to_owned()).unwrap_or_default();
    Ok((header(ID_HEADER), header(TOKEN_HEADER)))
}

async fn pair(url: &str, code: &str) -> Result<(String, String), String> {
    handshake(url, &[(CODE_HEADER, code), (LABEL_HEADER, "laptop")]).await
}

fn refused(result: Result<impl Sized, impl ToString>) -> String {
    match result {
        Err(error) => error.to_string(),
        Ok(_) => panic!("access was granted"),
    }
}

#[tokio::test]
async fn a_code_pairs_once_and_the_token_survives_an_engine_restart() {
    let server = remote(tempfile::tempdir().unwrap()).await;
    let code = server.pairing.create_code().unwrap();
    let (id, token) = pair(&server.url, &code).await.unwrap();
    assert_eq!(server.pairing.authenticate(&token), Some(id));
    assert!(refused(pair(&server.url, &code).await).contains("401"));

    let server = restarted(server).await;
    let client = connect_ws(&server.url, Some(&token)).await.unwrap();
    let echoed = client.call("Anything", serde_json::json!({})).await.unwrap();
    assert_eq!(echoed["method"], "Anything");

    let path = server.dir.path().join("paired-devices.json");
    assert!(!std::fs::read_to_string(&path).unwrap().contains(&token), "only a hash of the token is stored");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[tokio::test(start_paused = true)]
async fn an_expired_code_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let pairing = Pairing::open(dir.path()).unwrap();
    let code = pairing.create_code().unwrap();
    tokio::time::advance(CODE_TTL + Duration::from_secs(1)).await;
    assert!(pairing.redeem(&code, "late").unwrap().is_none());
}

#[tokio::test]
async fn a_wrong_code_a_missing_credential_or_a_browser_origin_gets_nothing() {
    let server = remote(tempfile::tempdir().unwrap()).await;
    let code = server.pairing.create_code().unwrap();
    assert!(refused(pair(&server.url, "0000000000").await).contains("401"));
    assert!(refused(connect_ws(&server.url, None).await).contains("401"));
    assert!(refused(connect_ws(&server.url, Some(&"ab".repeat(32))).await).contains("401"));
    let origin = [(CODE_HEADER, code.as_str()), ("origin", "https://example.com")];
    assert!(refused(handshake(&server.url, &origin).await).contains("403"));
    assert!(pair(&server.url, &code).await.is_ok());
}

#[tokio::test]
async fn a_revoked_device_is_refused_and_its_live_socket_closes() {
    let server = remote(tempfile::tempdir().unwrap()).await;
    let code = server.pairing.create_code().unwrap();
    let (id, token) = pair(&server.url, &code).await.unwrap();
    let client = connect_ws(&server.url, Some(&token)).await.unwrap();
    client.call("Anything", serde_json::json!({})).await.unwrap();

    server.pairing.revoke(&id).unwrap();
    tokio::time::timeout(Duration::from_secs(5), client.closed()).await.expect("the revoked device's socket closes");
    assert!(refused(connect_ws(&server.url, Some(&token)).await).contains("401"));
}

#[tokio::test]
async fn a_remote_device_cannot_mint_codes_and_revokes_only_itself() {
    let server = remote(tempfile::tempdir().unwrap()).await;
    let (_, token) = pair(&server.url, &server.pairing.create_code().unwrap()).await.unwrap();
    let (other, other_token) = pair(&server.url, &server.pairing.create_code().unwrap()).await.unwrap();
    let client = connect_ws(&server.url, Some(&token)).await.unwrap();
    let error = refused(client.call(methods::PAIR_CREATE, serde_json::json!({})).await);
    assert!(error.contains("only open on the server itself"), "{error}");

    let _ = client.call(methods::DEVICE_REVOKE, serde_json::json!({ "id": other })).await;
    assert!(server.pairing.authenticate(&token).is_none());
    assert!(server.pairing.authenticate(&other_token).is_some());
}

#[tokio::test]
async fn a_server_not_told_to_listen_mints_no_code() {
    let dir = tempfile::tempdir().unwrap();
    let service = |listening| PairingService {
        inner: Arc::new(Echo),
        pairing: Arc::new(Pairing::open(dir.path()).unwrap()),
        listening,
        device: None,
    };
    let error = refused(service(false).handle(methods::PAIR_CREATE, serde_json::json!({})).await);
    assert!(error.contains("not accepting remote connections"), "{error}");
    assert!(service(true).handle(methods::PAIR_CREATE, serde_json::json!({})).await.is_ok());
}
