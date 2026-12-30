//! User-defined plugins, local fixtures only. No installed plugins or accounts required.
use futures_util::{SinkExt, StreamExt};
use oddly_core::{Engine, audio_channel, plugin::*};
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_tungstenite::tungstenite::{
    Message,
    handshake::server::{Request, Response},
};

// Exercise the same preview path as the UI without writing to the user's registry.
fn reviewed(pending: PendingPluginImport) -> InstalledPlugin {
    InstalledPlugin {
        manifest: pending.manifest,
        sha256: pending.sha256,
        builtin: false,
        source_url: pending.source_url,
        installed_at: 0,
        approved_local_exec: false,
    }
}

fn stream_file() -> PendingPluginImport {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stream.ovp.json");
    let SmartUrlPayload::Single(pending) = load_local_smart(&path).unwrap() else {
        panic!("expected a plugin manifest");
    };
    *pending
}

#[tokio::test]
async fn subscription_matches_file_and_rejects_modified_manifest() {
    let local = stream_file();
    let catalog = json!({"ovppIndex":1,"name":"Test catalog","plugins":[{
        "id":"fixture-stream", "name":"Test stream", "version":"1.0.0",
        "url":"stream.ovp.json", "sha256":local.sha256
    }]})
    .to_string();
    let raw = include_str!("fixtures/stream.ovp.json");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/plugins/index.json",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        for (file, body) in [
            ("index.json", catalog),
            ("stream.ovp.json", raw.to_owned()),
            ("stream.ovp.json", format!("{raw} ")),
        ] {
            let (socket, _) = listener.accept().await.unwrap();
            let mut io = BufReader::new(socket);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert_ne!(io.read_line(&mut head).await.unwrap(), 0);
            }
            assert!(head.starts_with(&format!("GET /plugins/{file} HTTP/")));
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            io.get_mut().write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let index = fetch_index(&url).await.unwrap();
    let entry = &index.plugins[0];
    let preview = preview_index_entry(entry).await.unwrap();
    assert_eq!(preview.manifest, local.manifest);
    assert_eq!(entry.version, preview.manifest.version);
    assert_eq!(preview.source_url.as_ref(), Some(&entry.url));
    let err = preview_index_entry(entry).await.unwrap_err();
    assert!(err.to_string().contains("SHA-256"), "{err}");
    server.await.unwrap();
}

async fn replay_with_partials(
    e: &PluginEngine,
    partials: Arc<Mutex<Vec<String>>>,
) -> anyhow::Result<String> {
    let (tx, rx, _) = audio_channel();
    for frame in [vec![2048; 320], vec![-2048; 320], vec![257; 13]] {
        assert!(tx.send(frame.into()));
    }
    drop(tx);
    e.run(
        rx,
        Box::new(move |s| partials.lock().unwrap().push(s.to_owned())),
    )
    .await
}

#[tokio::test]
async fn keyless_plugin_streams_and_recovers_after_service_error() {
    tokio::time::timeout(Duration::from_secs(15), stream_rounds())
        .await
        .unwrap();
}

async fn stream_rounds() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let plugin = reviewed(stream_file());
    let config = BTreeMap::from([("port".into(), port)]);
    assert!(!plugin.manifest.needs_login());
    assert_eq!(plugin.manifest.missing_required_field(&config), None);
    let e = PluginEngine::new(plugin, config);
    let server = tokio::spawn(async move {
        for fail in [false, true, false] {
            #[allow(clippy::result_large_err)]
            let check = |request: &Request, response: Response| {
                assert_eq!(
                    request.uri().path_and_query().unwrap().as_str(),
                    "/stream?language=zh"
                );
                assert!(!request.headers().contains_key("authorization"));
                Ok(response)
            };
            let mut stream =
                tokio_tungstenite::accept_hdr_async(listener.accept().await.unwrap().0, check)
                    .await
                    .unwrap();
            for (sample, n) in [(2048i16, 320), (-2048, 320), (257, 13)] {
                assert_eq!(
                    stream.next().await.unwrap().unwrap(),
                    Message::Binary(sample.to_le_bytes().repeat(n))
                );
            }
            assert_eq!(
                stream.next().await.unwrap().unwrap(),
                Message::Text(r#"{"type":"eof"}"#.into())
            );
            if fail {
                stream
                    .send(Message::Text(
                        r#"{"type":"error","error":"fixture unavailable"}"#.into(),
                    ))
                    .await
                    .unwrap();
            } else {
                stream
                    .send(Message::Text(
                        r#"{"type":"partial","text":"fixture partial"}"#.into(),
                    ))
                    .await
                    .unwrap();
                stream
                    .send(Message::Text(
                        r#"{"type":"final","text":"fixture final"}"#.into(),
                    ))
                    .await
                    .unwrap();
            }
        }
    });
    for i in 0..3 {
        if i == 0 {
            e.prewarm().await;
        }

        let partials = Arc::new(Mutex::new(Vec::new()));
        let result = replay_with_partials(&e, partials.clone()).await;
        if i == 1 {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("fixture unavailable")
            );
        } else {
            assert_eq!(result.unwrap(), "fixture final");
            assert_eq!(*partials.lock().unwrap(), ["fixture partial"]);
        }
    }
    server.await.unwrap();
}

#[tokio::test]
async fn local_process_still_requires_explicit_approval() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/asr/vosk.ovp.json");
    let batch = import_local_paths(&[path]);
    assert!(batch.errors.is_empty() && batch.local_indices.is_empty());
    assert_eq!(batch.pending_review.len(), 1);
    let pending = batch.pending_review.into_iter().next().unwrap();
    assert!(pending.manifest.transport.requires_local_exec());
    let config = BTreeMap::from([
        ("python".into(), "fixture-no-exec".into()),
        ("script".into(), "test.py".into()),
        ("model".into(), "model".into()),
    ]);
    let e = PluginEngine::new(reviewed(pending), config);
    let err = replay_with_partials(&e, Arc::default()).await.unwrap_err();
    assert!(err.to_string().contains("未授权"), "{err}");
}
