use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use zeron_rpc::pairing::{CODE_TTL, LOCKOUT, MAX_FAILURES, PairError, Pairing, PairingService};
use zeron_rpc::{
    RpcError, RpcReply, RpcService, connect_ws, methods, pair_ws, serve_remote_listener,
};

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
    let task = tokio::spawn(serve_remote_listener(
        listener,
        Arc::new(Echo),
        pairing.clone(),
    ));
    Server {
        url,
        pairing,
        dir,
        task,
    }
}

async fn restarted(server: Server) -> Server {
    server.task.abort();
    let _ = server.task.await;
    remote(server.dir).await
}

fn refused(result: Result<impl Sized, RpcError>) -> String {
    match result {
        Err(error) => error.to_string(),
        Ok(_) => panic!("access was granted"),
    }
}

#[tokio::test]
async fn a_code_pairs_once_and_the_token_survives_an_engine_restart() {
    let server = remote(tempfile::tempdir().unwrap()).await;
    let code = server.pairing.create_code().unwrap().code;
    let (client, id, token) = pair_ws(&server.url, &code, "laptop").await.unwrap();
    let echoed = client
        .call("Anything", serde_json::json!({ "n": 1 }))
        .await
        .unwrap();
    assert_eq!(echoed["method"], "Anything");
    assert_eq!(server.pairing.list()[0].label, "laptop");
    assert_eq!(server.pairing.list()[0].id, id);

    let server = restarted(server).await;
    let client = connect_ws(&server.url, Some(&token)).await.unwrap();
    client
        .call("Anything", serde_json::json!({}))
        .await
        .unwrap();

    let stored = std::fs::read_to_string(server.dir.path().join("paired-devices.json")).unwrap();
    assert!(
        !stored.contains(&token),
        "only a hash of the token is stored"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(server.dir.path().join("paired-devices.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn a_used_code_is_refused() {
    let server = remote(tempfile::tempdir().unwrap()).await;
    let code = server.pairing.create_code().unwrap().code;
    pair_ws(&server.url, &code, "first").await.unwrap();
    assert!(refused(pair_ws(&server.url, &code, "second").await).contains("refused"));
    assert_eq!(server.pairing.list().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_expired_code_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let pairing = Pairing::open(dir.path()).unwrap();
    let code = pairing.create_code().unwrap().code;
    tokio::time::advance(CODE_TTL + Duration::from_secs(1)).await;
    assert!(matches!(
        pairing.redeem(&code, "late"),
        Err(PairError::Refused)
    ));
    assert!(pairing.list().is_empty());
}

#[tokio::test]
async fn a_wrong_code_is_refused_and_a_remote_without_credentials_gets_nothing() {
    let server = remote(tempfile::tempdir().unwrap()).await;
    server.pairing.create_code().unwrap();
    assert!(refused(pair_ws(&server.url, "0000000000", "x").await).contains("refused"));
    assert!(refused(connect_ws(&server.url, None).await).contains("401"));
    assert!(refused(connect_ws(&server.url, Some(&"ab".repeat(32))).await).contains("401"));
    assert!(server.pairing.list().is_empty());
}

#[tokio::test(start_paused = true)]
async fn repeated_failures_lock_pairing_out_even_for_the_right_code() {
    let dir = tempfile::tempdir().unwrap();
    let pairing = Pairing::open(dir.path()).unwrap();
    let code = pairing.create_code().unwrap().code;
    for _ in 0..MAX_FAILURES {
        assert!(matches!(
            pairing.redeem("WRONGWRONG", "x"),
            Err(PairError::Refused)
        ));
    }
    assert!(matches!(
        pairing.redeem(&code, "x"),
        Err(PairError::LockedOut)
    ));
    tokio::time::advance(LOCKOUT + Duration::from_secs(1)).await;
    assert!(pairing.redeem(&code, "x").is_ok());
}

#[tokio::test]
async fn a_revoked_device_is_refused_and_its_live_socket_closes() {
    let server = remote(tempfile::tempdir().unwrap()).await;
    let code = server.pairing.create_code().unwrap().code;
    let (client, id, token) = pair_ws(&server.url, &code, "laptop").await.unwrap();
    client
        .call("Anything", serde_json::json!({}))
        .await
        .unwrap();

    assert!(server.pairing.revoke(&id).unwrap());
    tokio::time::timeout(Duration::from_secs(5), client.closed())
        .await
        .expect("the revoked device's socket closes");
    assert!(refused(connect_ws(&server.url, Some(&token)).await).contains("401"));
}

#[tokio::test]
async fn a_remote_device_cannot_mint_codes_or_list_devices_but_may_revoke_itself() {
    let server = remote(tempfile::tempdir().unwrap()).await;
    let code = server.pairing.create_code().unwrap().code;
    let (client, id, _) = pair_ws(&server.url, &code, "laptop").await.unwrap();
    let other = {
        let code = server.pairing.create_code().unwrap().code;
        pair_ws(&server.url, &code, "other").await.unwrap().1
    };
    for method in [methods::PAIR_CREATE, methods::DEVICE_LIST] {
        let error = refused(client.call(method, serde_json::json!({})).await);
        assert!(
            error.contains("only open on the server itself"),
            "{method}: {error}"
        );
    }
    let error = refused(
        client
            .call(methods::DEVICE_REVOKE, serde_json::json!({ "id": other }))
            .await,
    );
    assert!(error.contains("only revoke its own"), "{error}");
    assert_eq!(server.pairing.list().len(), 2);
    let _ = client
        .call(methods::DEVICE_REVOKE, serde_json::json!({ "id": id }))
        .await;
    assert_eq!(server.pairing.list().len(), 1);
}

#[tokio::test]
async fn a_server_not_told_to_listen_mints_no_code() {
    let dir = tempfile::tempdir().unwrap();
    let service = |listening| PairingService {
        inner: Arc::new(Echo),
        pairing: Arc::new(Pairing::open(dir.path()).unwrap()),
        listening,
    };
    let error = refused(
        service(false)
            .handle(methods::PAIR_CREATE, serde_json::json!({}))
            .await,
    );
    assert!(
        error.contains("not accepting remote connections"),
        "{error}"
    );
    assert!(
        service(true)
            .handle(methods::PAIR_CREATE, serde_json::json!({}))
            .await
            .is_ok()
    );
}
