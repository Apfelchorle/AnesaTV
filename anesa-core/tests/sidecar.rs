#![cfg(feature = "sidecar")]

use std::process::Stdio;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

fn temp_dirs(name: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "anesa-sidecar-test-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config = root.join("config");
    let data = root.join("data");
    let downloads = root.join("downloads");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&downloads).unwrap();
    (config, data, downloads)
}

#[tokio::test]
async fn sidecar_requires_token_and_streams_events() {
    let (config, data, downloads) = temp_dirs("rpc");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_anesa-sidecar"))
        .arg("--config-dir")
        .arg(&config)
        .arg("--data-dir")
        .arg(&data)
        .arg("--download-dir")
        .arg(&downloads)
        .arg("--port")
        .arg("0")
        .arg("--token")
        .arg(TOKEN)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("sidecar starts");

    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    let ready_line = tokio::time::timeout(Duration::from_secs(20), lines.next_line())
        .await
        .expect("sidecar ready timeout")
        .expect("read stdout")
        .expect("ready line");
    let ready_json = ready_line
        .strip_prefix("ANESA_READY ")
        .expect("ANESA_READY prefix");
    let ready: Value = serde_json::from_str(ready_json).unwrap();
    let port = ready["port"].as_u64().unwrap() as u16;
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();

    // Unauthenticated RPC is rejected.
    let response = client
        .post(format!("{base}/rpc"))
        .json(&json!({ "method": "version", "params": {} }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Authenticated RPC returns the envelope.
    let response = client
        .post(format!("{base}/rpc"))
        .bearer_auth(TOKEN)
        .json(&json!({ "id": 7, "method": "version", "params": {} }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["id"], 7);
    assert_eq!(body["ok"], true);
    assert_eq!(body["value"], env!("CARGO_PKG_VERSION"));

    // Validation failures stay inside the envelope.
    let body: Value = client
        .post(format!("{base}/rpc"))
        .bearer_auth(TOKEN)
        .json(&json!({ "method": "torrent_info", "params": { "hash": "bad" } }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["ok"], false);
    assert!(body["error"].as_str().unwrap().contains("Invalid infohash"));

    // Subscribe to SSE, then emit an event through RPC.
    let events = client
        .get(format!("{base}/events"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(events.status(), reqwest::StatusCode::OK);
    let mut stream = events.bytes_stream();

    let progress = client
        .post(format!("{base}/rpc"))
        .bearer_auth(TOKEN)
        .json(&json!({
            "method": "torrent_download_progress",
            "params": { "percent": 0.25 }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(progress.status(), reqwest::StatusCode::OK);

    let mut seen = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !seen.contains("torrent://download-progress") {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "SSE event timeout; saw: {seen}");
        let chunk = tokio::time::timeout(remaining, stream.next())
            .await
            .expect("event chunk timeout")
            .expect("stream ended")
            .unwrap();
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(seen.contains("\"percent\":0.25"));

    child.kill().await.ok();
    let _ = child.wait().await;
    let _ = std::fs::remove_dir_all(config.parent().unwrap());
}

#[tokio::test]
async fn sidecar_exits_when_watched_stdin_closes() {
    let (config, data, downloads) = temp_dirs("watch-stdin");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_anesa-sidecar"))
        .arg("--config-dir")
        .arg(&config)
        .arg("--data-dir")
        .arg(&data)
        .arg("--download-dir")
        .arg(&downloads)
        .arg("--port")
        .arg("0")
        .arg("--token")
        .arg(TOKEN)
        .arg("--watch-stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("sidecar starts");

    let stdin = child.stdin.take().expect("stdin pipe");
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    let ready_line = tokio::time::timeout(Duration::from_secs(20), lines.next_line())
        .await
        .expect("sidecar ready timeout")
        .expect("read stdout")
        .expect("ready line");
    assert!(ready_line.starts_with("ANESA_READY "));

    // With the parent pipe still open the sidecar stays up.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), child.wait())
            .await
            .is_err(),
        "sidecar exited before parent pipe closed"
    );

    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("sidecar did not exit after parent pipe closed")
        .expect("wait sidecar");
    assert!(status.success(), "unexpected sidecar exit: {status:?}");
    let _ = std::fs::remove_dir_all(config.parent().unwrap());
}
