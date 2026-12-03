//! `zeron sync` and `zeron quiesce`: the running engine's sync state and the
//! Cloud sleep handshake, over its local IPC.

/// `zeron sync`: dial the running engine's IPC and print per-room sync state.
/// The introspection surface every 2026-08 incident was missing — "is this
/// device's workspace room actually receiving?" as a one-liner.
/// `zeron quiesce`'s exit status when the engine is busy (EX_TEMPFAIL); the
/// edge's sleep workflow reads it (`QUIESCE_BUSY_EXIT`).
const QUIESCE_BUSY_EXIT: i32 = 75;

pub async fn quiesce_cli(ipc_port: u16, data_dir: &std::path::Path) -> anyhow::Result<()> {
    let client = zeron_rpc::connect_ipc(ipc_port, Some(data_dir))
        .await
        .map_err(|e| anyhow::anyhow!("no engine listening on 127.0.0.1:{ipc_port} ({e})"))?;
    let reply = client
        .call(zeron_rpc::methods::QUIESCE_FOR_SLEEP, serde_json::json!({}))
        .await
        .map_err(|e| anyhow::anyhow!("QuiesceForSleep failed: {e}"))?;
    if reply["quiesced"].as_bool() == Some(true) {
        println!("quiesced");
        return Ok(());
    }
    eprintln!(
        "busy: {}",
        reply["busy"].as_str().unwrap_or("the engine is busy")
    );
    std::process::exit(QUIESCE_BUSY_EXIT);
}

async fn local_engine(ipc_port: u16, data_dir: &std::path::Path) -> anyhow::Result<zeron_rpc::RpcClient> {
    zeron_rpc::connect_ipc(ipc_port, Some(data_dir))
        .await
        .map_err(|e| anyhow::anyhow!("no engine listening on 127.0.0.1:{ipc_port} ({e}) — is `zeron headless` running?"))
}

/// `zeron pair`: a one-time code for adding this server in the desktop app.
pub async fn pair_cli(ipc_port: u16, data_dir: &std::path::Path) -> anyhow::Result<()> {
    let client = local_engine(ipc_port, data_dir).await?;
    let reply = client
        .call_as::<zeron_rpc::pairing::PairCode>(zeron_rpc::methods::PAIR_CREATE, serde_json::json!({}))
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("Pairing code: {}", reply.code);
    println!("Valid for {} minutes, one use. Enter it in the app with this server's address.", reply.expires_in_secs / 60);
    Ok(())
}

/// `zeron devices [revoke <id>]`: the apps paired with this server.
pub async fn devices_cli(ipc_port: u16, data_dir: &std::path::Path, revoke: Option<String>) -> anyhow::Result<()> {
    let client = local_engine(ipc_port, data_dir).await?;
    if let Some(id) = revoke {
        let reply = client
            .call(zeron_rpc::methods::DEVICE_REVOKE, serde_json::json!({ "id": id }))
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        anyhow::ensure!(reply["revoked"].as_bool() == Some(true), "no paired device {id}");
        println!("Revoked {id}");
        return Ok(());
    }
    let reply = client
        .call(zeron_rpc::methods::DEVICE_LIST, serde_json::json!({}))
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let devices: Vec<zeron_rpc::pairing::PairedDevice> =
        serde_json::from_value(reply["devices"].clone()).unwrap_or_default();
    if devices.is_empty() {
        println!("No paired devices.");
    }
    for device in devices {
        println!("{}  {}  paired {}", device.id, device.label, device.created);
    }
    Ok(())
}

pub async fn sync_cli(ipc_port: u16, data_dir: &std::path::Path) -> anyhow::Result<()> {
    let client = zeron_rpc::connect_ipc(ipc_port, Some(data_dir))
        .await
        .map_err(|e| {
            anyhow::anyhow!("no engine listening on 127.0.0.1:{ipc_port} ({e}) — is zeron running?")
        })?;
    let status = client
        .call(zeron_rpc::methods::SYNC_STATUS, serde_json::json!({}))
        .await
        .map_err(|e| anyhow::anyhow!("SyncStatus failed: {e}"))?;
    let now = status.get("nowMs").and_then(|v| v.as_i64()).unwrap_or(0);
    let age = |ms: i64| -> String {
        if ms <= 0 {
            return "never".into();
        }
        let s = (now - ms).max(0) / 1000;
        if s >= 3600 {
            format!("{}h{}m ago", s / 3600, (s % 3600) / 60)
        } else if s >= 60 {
            format!("{}m{}s ago", s / 60, s % 60)
        } else {
            format!("{s}s ago")
        }
    };
    let room_line = |room: Option<&serde_json::Value>| -> String {
        let Some(room) = room else {
            return "no room (dialing or edge-less)".into();
        };
        let get = |k: &str| room.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
        // REJECTED is loud and only shown when nonzero: rejected writes with
        // a fresh-looking room is exactly the latched-session wedge
        // (2026-08-04) this readout previously masked.
        let rejected = get("rejected");
        format!(
            "{} pushed {} · acked {} · rejoins {} probes {} resyncs {} drops {}{}",
            if room.get("connected").and_then(|v| v.as_bool()) == Some(true) {
                "connected ·"
            } else {
                "DISCONNECTED ·"
            },
            age(get("lastPushedMs")),
            age(get("lastAckMs")),
            get("rejoins"),
            get("probes"),
            get("fullResyncs"),
            get("disconnects"),
            if rejected > 0 {
                format!(" REJECTED {rejected}")
            } else {
                String::new()
            },
        )
    };
    println!(
        "Device:    {}",
        status
            .get("deviceId")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
    );
    println!(
        "Workspace: {}",
        room_line(status.get("workspace").filter(|v| !v.is_null()))
    );
    let chats = status
        .get("chats")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if chats.is_empty() {
        println!("Chats:     none open");
    }
    // Chat rooms speak chat2: cursor/head tell "am I caught up?", pending
    // tells "did my writes leave?", resets/rejected are the loud tells.
    let chat_line = |room: Option<&serde_json::Value>| -> String {
        let Some(room) = room else {
            return "no room (dialing or edge-less)".into();
        };
        let get = |k: &str| room.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        let resets = get("serverResets");
        let rejected = get("rejected");
        format!(
            "{} cursor {}/{} · pending {} · rows {} ({}KB) · rejoins {} drops {}{}{}",
            if room.get("connected").and_then(|v| v.as_bool()) == Some(true) {
                "connected ·"
            } else {
                "DISCONNECTED ·"
            },
            get("cursor"),
            get("headSeq"),
            get("pendingPushes"),
            get("rowCount"),
            get("rowBytes") / 1024,
            get("rejoins"),
            get("disconnects"),
            if resets > 0 {
                format!(" RESETS {resets}")
            } else {
                String::new()
            },
            if rejected > 0 {
                format!(" REJECTED {rejected}")
            } else {
                String::new()
            },
        )
    };
    for chat in &chats {
        println!(
            "Chat {}: {}",
            chat.get("chatId")
                .and_then(|v| v.as_str())
                .map(|s| &s[..s.len().min(8)])
                .unwrap_or("?"),
            chat_line(chat.get("room").filter(|v| !v.is_null()))
        );
    }
    Ok(())
}
