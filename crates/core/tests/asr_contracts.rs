//! Real sockets, isolated listeners and synthetic audio. No credentials or microphone.
use futures_util::{SinkExt, StreamExt};
use oddly_core::{Engine, audio_channel, plugin::*};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_tungstenite::tungstenite::Message;

fn builtin(id: &str) -> InstalledPlugin {
    builtin_plugins()
        .into_iter()
        .find(|p| p.manifest.id == id)
        .unwrap()
}
fn engine(transport: Value) -> PluginEngine {
    let mut p = builtin("local-whisper");
    p.manifest.id = "fixture".into();
    p.manifest.config_schema.clear();
    p.manifest.transport = serde_json::from_value(transport).unwrap();
    validate_manifest(&p.manifest).unwrap();
    PluginEngine::new(p, BTreeMap::new())
}

async fn http(
    status: u16,
    mime: &'static str,
    result: &'static str,
) -> (String, tokio::task::JoinHandle<(String, Vec<u8>)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/asr", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut input = BufReader::new(&mut sock);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert_ne!(input.read_line(&mut head).await.unwrap(), 0);
        }
        let size = head
            .to_ascii_lowercase()
            .lines()
            .find_map(|line| line.strip_prefix("content-length: ")?.parse().ok())
            .unwrap_or(0);
        let mut data = vec![0; size];
        input.read_exact(&mut data).await.unwrap();
        sock.write_all(format!("HTTP/1.1 {status} Test\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{result}",result.len()).as_bytes()).await.unwrap();
        (head, data)
    });
    (url, task)
}

async fn transcribe(e: &PluginEngine) -> anyhow::Result<String> {
    let (tx, rx, _) = audio_channel();
    assert!(tx.send(vec![1, -2, 3].into()));
    drop(tx);
    e.run(rx, Box::new(|_| {})).await
}

#[tokio::test]
async fn browser_rejects_an_invalid_local_only_value_before_connecting() {
    let mut plugin = builtin("web-speech");
    validate_manifest(&plugin.manifest).unwrap();
    let engine = PluginEngine::new(
        plugin.clone(),
        BTreeMap::from([("localOnly".into(), "yes".into())]),
    );
    for err in [
        transcribe(&engine).await.unwrap_err(),
        engine.test_connection().await.unwrap_err(),
    ] {
        assert!(err.to_string().contains("仅本机识别」开关值无效"), "{err}");
    }
    plugin
        .manifest
        .config_schema
        .iter_mut()
        .find(|f| f.key == "localOnly")
        .unwrap()
        .default
        .clear();
    assert!(validate_manifest(&plugin.manifest).is_err());
}

#[tokio::test]
async fn http_probe_distinguishes_post_only_from_outage() {
    for (status, expected) in [
        (404, Some("无法确认转写路径")),
        (429, None),
        (500, None),
        (401, None),
        (403, None),
        (405, Some("仅确认网络可达")),
        (200, Some("未测试转写")),
    ] {
        let (url, server) = http(status, "text/plain", "").await;
        let e = PluginEngine::new(
            builtin("local-whisper"),
            BTreeMap::from([("baseUrl".into(), url)]),
        );
        let r = e.test_connection().await;
        match expected {
            Some(hint) => assert!(r.unwrap().detail.contains(hint)),
            None => assert!(r.is_err(), "HTTP {status}: {r:?}"),
        }
        assert!(server.await.unwrap().0.starts_with("HEAD "));
    }
    let (url, server) = http(404, "text/plain", "").await;
    let e = engine(json!({"protocol":"http-audio","encoding":"wav","url":url}));
    assert!(e.test_connection().await.is_err());
    server.await.unwrap();
}

#[tokio::test]
async fn local_whisper_rejects_broken_success_responses() {
    for (mime, body) in [
        ("text/html", "<html>Login</html>"),
        ("application/json", "{\"text\":"),
        ("application/json", "{\"text\":false}"),
        (
            "application/json",
            "{\"error\":{\"message\":\"busy\"},\"text\":\"wrong\"}",
        ),
    ] {
        let (url, server) = http(200, mime, body).await;
        let e = PluginEngine::new(
            builtin("local-whisper"),
            BTreeMap::from([("baseUrl".into(), url)]),
        );
        assert!(transcribe(&e).await.is_err(), "{body}");
        server.await.unwrap();
    }
}

#[tokio::test]
async fn wyoming_probe_requires_asr_and_decodes_external_data() {
    for response in [
        "not wyoming\n",
        "{\"type\":\"info\",\"data\":{\"asr\":[]}}\n",
        "{\"type\":\"error\"}\n",
        "",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let e = PluginEngine::new(
            builtin("wyoming-local"),
            BTreeMap::from([("port".into(), port)]),
        );
        let t = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0; 128];
            s.read_exact(&mut buf[..20]).await.unwrap();
            let data = json!({"asr":[{"name":"offline"}]}).to_string();
            let ext = format!(
                "{{\"type\":\"info\",\"data_length\":{}}}\n{data}",
                data.len()
            );
            s.write_all(if response.is_empty() {
                ext.as_bytes()
            } else {
                response.as_bytes()
            })
            .await
            .unwrap();
        });
        let r = e.test_connection().await;
        t.await.unwrap();
        if response.is_empty() {
            assert!(r.unwrap().detail.contains("offline"));
        } else {
            assert!(r.is_err(), "{r:?}");
        }
    }
}

#[tokio::test]
async fn ws_exact_packet_size_and_tail_on_cold_and_warm_connections() {
    for warm in [false, true] {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let e = engine(
            json!({"protocol":"ws-stream","url":format!("ws://{}",l.local_addr().unwrap()),"typePath":"type","finalPath":"text","chunkMs":30,"endMessage":"stop"}),
        );
        let t = tokio::spawn(async move {
            let mut ws = tokio_tungstenite::accept_async(l.accept().await.unwrap().0)
                .await
                .unwrap();
            let mut chunks = Vec::new();
            while let Some(Ok(msg)) = ws.next().await {
                match msg {
                    Message::Binary(b) => chunks.push(b),
                    Message::Text(s) if s == "stop" => break,
                    _ => panic!(),
                }
            }
            ws.send(Message::Text(
                json!({"type":"final","text":"ok"}).to_string(),
            ))
            .await
            .unwrap();
            chunks
        });
        if warm {
            e.prewarm().await;
        }
        let (tx, rx, _) = audio_channel();
        for n in 0..5 {
            assert!(tx.send(vec![n; 320].into()));
        }
        drop(tx);
        assert_eq!(e.run(rx, Box::new(|_| {})).await.unwrap(), "ok");
        let chunks = t.await.unwrap();
        assert_eq!(
            chunks.iter().map(Vec::len).collect::<Vec<_>>(),
            [960, 960, 960, 320]
        );
        let expected: Vec<_> = (0i16..5)
            .flat_map(|n| n.to_le_bytes().repeat(320))
            .collect();
        assert_eq!(chunks.concat(), expected);
    }
}

#[tokio::test]
async fn custom_http_encodings_keep_pcm_and_nested_response_intact() {
    use base64::Engine as _;
    for encoding in ["pcm16", "wav", "json-base64", "multipart"] {
        let (url, task) = http(
            200,
            "application/json",
            r#"{"results":[{"transcript":" 早上好 "}]}"#,
        )
        .await;
        let mut transport = json!({"protocol":"http-audio","encoding":encoding,"url":url,"textPath":"results.0.transcript","headers":{"X-Test":"{{config.token}}"}});
        if encoding == "json-base64" {
            transport["audioTemplate"] = json!(
                r#"{"data":"{{audio}}","key":"{{config.token}}","prompt":"{{config.prompt}}"}"#
            );
            transport["rawPcm"] = json!(true);
        } else if encoding == "multipart" {
            transport["audioField"] = json!("recording");
            transport["fields"] = json!({"mode":"dictate"});
        }
        let mut p = builtin("local-whisper");
        p.manifest.transport = serde_json::from_value(transport).unwrap();
        let cfg = BTreeMap::from([
            ("token".into(), "sample".into()),
            ("prompt".into(), "\"{{audio}}\n".into()),
        ]);
        let e = PluginEngine::new(p, cfg);
        assert_eq!(transcribe(&e).await.unwrap(), "早上好");
        let (head, data) = task.await.unwrap();
        assert!(head.to_lowercase().contains("x-test: sample"));
        let wav = encode_wav_16k_mono(&[1, -2, 3]);
        match encoding {
            "pcm16" => assert_eq!(data, &wav[44..]),
            "wav" => assert_eq!(data, wav),
            "json-base64" => {
                let v: Value = serde_json::from_slice(&data).unwrap();
                assert_eq!(
                    v["data"],
                    base64::engine::general_purpose::STANDARD.encode(&wav[44..])
                );
                assert_eq!(v["key"], "sample");
                assert_eq!(v["prompt"], "\"{{audio}}\n");
            }
            _ => {
                let raw = String::from_utf8_lossy(&data);
                assert!(raw.contains("name=\"recording\"") && raw.contains("dictate"));
                assert!(!raw.contains("response_format"));
                assert!(data.windows(wav.len()).any(|p| p == wav));
            }
        }
    }
}

#[tokio::test]
async fn custom_endpoint_is_reviewable_and_transcribes_with_an_independent_config() {
    let (url, server) = http(200, "application/json", r#"{"text":"私有服务"}"#).await;
    let review = preview_compatible_endpoint(&url).unwrap();
    let second = preview_compatible_endpoint(&url).unwrap();
    assert_ne!(review.manifest.id, second.manifest.id);
    assert_eq!(review.manifest.permissions.domains, ["127.0.0.1"]);
    assert!(!review.manifest.permissions.local_exec);
    assert!(review.raw_json.contains(&url));
    assert!(preview_compatible_endpoint("https://relay.example/custom/speech").is_ok());
    assert!(preview_compatible_endpoint("http://[::1]:8080/transcribe").is_ok());
    for bad in [
        "http://relay.example/asr",
        "https://user:token@relay.example/asr",
        "https://relay.example/asr?key=token",
        "https://relay.example/",
    ] {
        assert!(preview_compatible_endpoint(bad).is_err());
    }
    let mut p = builtin("local-whisper");
    p.manifest = review.manifest;
    let e = PluginEngine::new(
        p,
        BTreeMap::from([
            ("model".into(), "my-model".into()),
            ("apiKey".into(), "fake-token".into()),
            ("baseUrl".into(), "https://unused.example/asr".into()),
        ]),
    );
    assert_eq!(transcribe(&e).await.unwrap(), "私有服务");
    let (head, body) = server.await.unwrap();
    assert!(
        head.to_ascii_lowercase()
            .contains("authorization: bearer fake-token")
    );
    assert!(String::from_utf8_lossy(&body).contains("my-model"));
}

#[tokio::test]
async fn http_gateway_uses_one_content_type_and_collects_nested_segments() {
    let (url, server) = http(200, "application/json", r#"{"results":[{"choices":[{"text":" one "},{"text":null}]},{"choices":[{"text":"two"}]}]}"#).await;
    let e = engine(json!({"protocol":"http-audio","encoding":"pcm16","url":url,
        "headers":{"cOnTeNt-TyPe":"application/x-pcm; format=s16le; rate=16000"},"textPath":"$.results.*.choices.*.text"}));
    assert_eq!(transcribe(&e).await.unwrap(), "one two");
    let (head, data) = server.await.unwrap();
    let head = head.to_ascii_lowercase();
    assert_eq!(
        head.lines()
            .filter(|line| line.starts_with("content-type:"))
            .collect::<Vec<_>>(),
        ["content-type: application/x-pcm; format=s16le; rate=16000"]
    );
    assert_eq!(data, [1, 0, 254, 255, 3, 0]);
}

#[tokio::test]
async fn generic_http_honors_service_errors_and_allowlist() {
    let (url, server) = http(
        200,
        "application/json",
        r#"{"fault":{"detail":"quota"},"text":"ignored"}"#,
    )
    .await;
    let e = engine(
        json!({"protocol":"http-audio","encoding":"wav","url":url,"errorPath":"fault.detail"}),
    );
    assert!(
        transcribe(&e)
            .await
            .unwrap_err()
            .to_string()
            .contains("quota")
    );
    server.await.unwrap();
    for url in ["http://example.org/asr", "https://example.org/asr"] {
        let e = engine(json!({"protocol":"http-audio","encoding":"wav","url":url}));
        assert!(e.test_connection().await.is_err());
        assert!(transcribe(&e).await.is_err());
    }
}

#[tokio::test]
async fn relay_auth_header_overrides_automatic_bearer_once() {
    let (url, server) = http(200, "application/json", r#"{"text":"relay"}"#).await;
    let e = engine(
        json!({"protocol":"openai-http","url":url,"apiKey":"ignored",
        "headers":{"aUtHoRiZaTiOn":"Custom fake-token"}}),
    );
    assert_eq!(transcribe(&e).await.unwrap(), "relay");
    let headers = server.await.unwrap().0.to_ascii_lowercase();
    assert_eq!(
        headers
            .lines()
            .filter(|l| l.starts_with("authorization:"))
            .collect::<Vec<_>>(),
        ["authorization: custom fake-token"]
    );
}

#[tokio::test]
async fn openai_whisper_and_local_choose_their_own_request_fields() {
    for id in ["openai-whisper", "local-whisper"] {
        let (url, s) = http(200, "application/json", r#"{"text":"你好"}"#).await;
        let p = builtin(id);
        let mut cfg = BTreeMap::from([("baseUrl".into(), url)]);
        if id == "openai-whisper" {
            assert!(p.manifest.missing_required_field(&cfg).is_some());
            cfg.insert("apiKey".into(), "fixture".into());
        }
        assert_eq!(
            transcribe(&PluginEngine::new(p, cfg)).await.unwrap(),
            "你好"
        );
        let (head, body) = s.await.unwrap();
        assert_eq!(
            head.to_lowercase()
                .contains("authorization: bearer fixture"),
            id == "openai-whisper"
        );
        let raw = String::from_utf8_lossy(&body);
        for token in [
            "name=\"model\"",
            "whisper-1",
            "name=\"file\"",
            "name=\"language\"",
            "name=\"response_format\"",
        ] {
            assert!(raw.contains(token), "{id}: {token}");
        }
    }
}

#[tokio::test]
async fn ws_json_templates_do_not_rescan_config_or_promote_an_interrupted_preview() {
    for final_sent in [true, false] {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut plugin = builtin("local-whisper");
        plugin.manifest.transport=serde_json::from_value(json!({
            "protocol":"ws-stream","url":format!("ws://{}",l.local_addr().unwrap()),
            "audioMode":"json-base64","audioTemplate":r#"{"audio":"{{audio}}","hint":"{{config.hint}}"}"#,
            "typePath":"type","partialPath":"text","finalPath":"text","endMessage":"stop"
        })).unwrap();
        let e = PluginEngine::new(
            plugin,
            BTreeMap::from([("hint".into(), "\"{{audio}}".into())]),
        );
        let task = tokio::spawn(async move {
            let mut ws = tokio_tungstenite::accept_async(l.accept().await.unwrap().0)
                .await
                .unwrap();
            let msg = ws.next().await.unwrap().unwrap();
            let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            assert_eq!(v, json!({"audio":"AQD+/wMA","hint":"\"{{audio}}"}));
            assert_eq!(ws.next().await.unwrap().unwrap().to_text().unwrap(), "stop");
            ws.send(Message::Text(
                json!({"type":"partial","text":"maybe"}).to_string(),
            ))
            .await
            .unwrap();
            if final_sent {
                ws.send(Message::Text(
                    json!({"type":"final","text":"done"}).to_string(),
                ))
                .await
                .unwrap();
            }
            ws.close(None).await.unwrap();
        });
        let r = transcribe(&e).await;
        task.await.unwrap();
        if final_sent {
            assert_eq!(r.unwrap(), "done");
        } else {
            assert!(r.is_err());
        }
    }
}

#[tokio::test]
async fn browser_pairs_only_with_its_page_cancels_and_reuses_track_sessions() {
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    tokio::time::timeout(Duration::from_secs(8), async {
        let (tx, mut changes) = tokio::sync::mpsc::unbounded_channel();
        let url = browser::pair(move || {
            let _ = tx.send(browser::connected());
        })
        .unwrap();
        let (origin, nonce) = url.split_once("/#").unwrap();
        let page = reqwest::get(&url).await.unwrap();
        assert_eq!(page.headers()["permissions-policy"], "microphone=()");
        let text = page.text().await.unwrap();
        assert!(text.contains("rec.start(s.track)") && !text.contains("getUserMedia"));
        let ws_url = format!("{}/pair/{nonce}", origin.replace("http://", "ws://"));
        let connect = |origin: &str| {
            let mut request = ws_url.as_str().into_client_request().unwrap();
            request
                .headers_mut()
                .insert("Origin", origin.parse().unwrap());
            tokio_tungstenite::connect_async(request)
        };
        assert!(connect("https://example.org").await.is_err());
        let (mut ws, _) = connect(origin).await.unwrap();
        ws.send(Message::Text("ready".into())).await.unwrap();
        assert_eq!(changes.recv().await, Some(true));
        let engine = std::sync::Arc::new(PluginEngine::new(builtin("web-speech"), BTreeMap::new()));
        let probe = async {
            assert_eq!(
                ws.next().await.unwrap().unwrap().to_text().unwrap(),
                r#"{"type":"ping"}"#
            );
            ws.send(Message::Text("pong".into())).await.unwrap();
        };
        let (res, _) = tokio::join!(engine.test_connection(), probe);
        res.unwrap();
        let offline = PluginEngine::new(
            builtin("web-speech"),
            BTreeMap::from([("localOnly".into(), "true".into())]),
        );
        let reject_missing_pack = async {
            let message = ws.next().await.unwrap().unwrap();
            let check: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
            assert_eq!(check["type"], "checkLocal");
            assert_eq!(check["language"], "zh-CN");
            ws.send(Message::Text(
                json!({"type":"error","id":check["id"],"text":"missing pack"}).to_string(),
            ))
            .await
            .unwrap();
            assert_eq!(
                ws.next().await.unwrap().unwrap().to_text().unwrap(),
                r#"{"type":"abort"}"#
            );
        };
        let (res, _) = tokio::join!(transcribe(&offline), reject_missing_pack);
        assert_eq!(res.unwrap_err().to_string(), "missing pack");
        assert!(browser::connected());
        let (_hold, rx, _) = audio_channel();
        let e = engine.clone();
        let abandoned = tokio::spawn(async move { e.run(rx, Box::new(|_| {})).await });
        let first = ws.next().await.unwrap().unwrap();
        assert!(first.to_text().unwrap().contains("start"));
        abandoned.abort();
        assert!(
            ws.next()
                .await
                .unwrap()
                .unwrap()
                .to_text()
                .unwrap()
                .contains("abort")
        );
        let mut old = json!("stale");
        for (raw, expected) in [
            (" 一 二 GPT Voice 三 四 ", "一二 GPT Voice 三四"),
            ("轉 寫", "轉寫"),
        ] {
            let client = async {
                let msg = ws.next().await.unwrap().unwrap();
                let start: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
                assert_eq!(start["language"], "zh-CN");
                assert_eq!(
                    ws.next().await.unwrap().unwrap(),
                    Message::Binary(vec![1, 0, 254, 255, 3, 0])
                );
                assert!(
                    ws.next()
                        .await
                        .unwrap()
                        .unwrap()
                        .to_text()
                        .unwrap()
                        .contains("stop")
                );
                for (id, text) in [(&old, "wrong"), (&start["id"], raw)] {
                    ws.send(Message::Text(
                        json!({"type":"final","id":id,"text":text}).to_string(),
                    ))
                    .await
                    .unwrap();
                }
                old = start["id"].clone();
            };
            let (r, _) = tokio::join!(transcribe(&engine), client);
            assert_eq!(r.unwrap(), expected);
        }
        ws.close(None).await.unwrap();
        assert_eq!(changes.recv().await, Some(false));
        assert!(engine.test_connection().await.is_err());
        browser::disconnect();
    })
    .await
    .unwrap();
}
