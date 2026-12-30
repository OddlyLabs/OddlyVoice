//! OddlyVoice 开放标准语音识别插件引擎（OVPP v1）
//!
//! 遵循「开放标准协议优先（Open-Standards First）」设计，主程序不包含任何厂商私有接口或硬编码密钥，
//! 统一通过标准 JSON 清单（`.ovp.json` / HTTPS URL / 插件源订阅）接入开放标准协议：
//! - `openai-http`：OpenAI Audio API 标准（`POST /v1/audio/transcriptions`）
//! - http-audio 支持 WAV、PCM、Base64 JSON 或自定义 multipart；web-speech 连接浏览器音轨
//! - `ws-stream`：标准流式 WebSocket（二进制 PCM16 / Base64 JSON 帧）
//! - `wyoming-tcp`：Wyoming 开源语音协议 over TCP
//! - `wyoming-stdio`：Wyoming 开源语音协议 over 本地子进程 Stdin/Stdout（需用户显式授权 `localExec`）
//! - `system-speech`：操作系统原生语音识别

pub mod browser;
mod endpoint;
mod http;
mod manifest;
mod pool;
mod registry;
pub mod selection;
mod template;
mod transports;

pub use manifest::{
    ConfigField, ConfigFieldType, HttpBody, InstalledPlugin, LocalBatchImportResult,
    MAX_PLUGIN_ICON_SVG_BYTES, MULTI_PROVIDER_ID, PendingPluginImport, PluginIndex,
    PluginIndexEntry, PluginPermissions, PluginTestResult, ProviderManifest, SmartUrlPayload,
    TextSelection, TransportSpec, WsAudioMode, builtin_plugins, check_domain_allowed,
    is_builtin_id, is_loopback_host, lookup_plugin_svg, register_plugin_svg, sha256_hex,
    validate_fetch_url, validate_icon_svg, validate_id, validate_manifest,
};
pub use pool::{evict_plugin_runtime, shutdown_all_plugin_runtimes};
pub use registry::{
    fetch_index, fetch_smart_url, import_local_paths, install_from_index_entries, install_plugin,
    load_all_plugins, load_local_smart, plugins_dir, preview_compatible_endpoint, preview_file,
    preview_index_entry, preview_manifest_bytes, preview_url, resolve_local_input_path,
    uninstall_plugin,
};
pub use template::{encode_wav_16k_mono, extract_json_string};
pub use transports::PluginEngine;

use crate::{Audio, Engine, Partial};
use anyhow::{Result, bail};
use bytes::Bytes;
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use uuid::Uuid;

const MAX_WAV_SAMPLES: usize = 64 * 1024 * 1024 / 2;

/// 每次录音或续录单独创建。所有 HTTP 渠道共享一个消费者，最后一个等待者取消时自动释放。
#[derive(Clone)]
pub struct SharedWav(Shared<BoxFuture<'static, Result<Option<Bytes>, &'static str>>>);

impl SharedWav {
    pub fn new(mut audio: Audio) -> Self {
        Self(
            async move {
                let mut wav = template::WavBuffer::new(16_000 * 4);
                let mut samples = 0usize;
                while let Some(frame) = audio.recv().await {
                    samples = samples.saturating_add(frame.len());
                    if samples > MAX_WAV_SAMPLES {
                        return Err("单段 HTTP 音频超过 64 MiB，请分段听写");
                    }
                    wav.push(&frame);
                }
                Ok((samples > 0).then(|| Bytes::from(wav.finish())))
            }
            .boxed()
            .shared(),
        )
    }
}

pub enum PluginAudio {
    Frames(Audio),
    Wav(SharedWav),
}

impl PluginAudio {
    fn frames(self) -> Result<Audio> {
        match self {
            Self::Frames(audio) => Ok(audio),
            Self::Wav(_) => bail!("流式插件需要实时音频帧"),
        }
    }

    async fn wav(self) -> Result<Option<Bytes>, &'static str> {
        match self {
            Self::Frames(audio) => SharedWav::new(audio).0.await,
            Self::Wav(shared) => shared.0.await,
        }
    }
}

#[async_trait::async_trait]
impl Engine for PluginEngine {
    async fn prewarm(&self) {
        self.prewarm_inner().await;
    }

    async fn run(&self, audio: Audio, partial: Partial) -> Result<String> {
        self.run_with_audio(PluginAudio::Frames(audio), partial)
            .await
    }
}

impl PluginEngine {
    pub async fn run_with_audio(&self, audio: PluginAudio, partial: Partial) -> Result<String> {
        self.run_with_audio_and_hints(audio, partial, &[]).await
    }

    /// Personal spelling hints are consumed only by the designated Groq Whisper transport.
    pub async fn run_with_audio_and_hints(
        &self,
        audio: PluginAudio,
        partial: Partial,
        hints: &[String],
    ) -> Result<String> {
        if let Some(missing) = self.plugin.manifest.missing_required_field(&self.config) {
            bail!("{missing}，请在识别渠道中完成插件配置");
        }
        match &self.plugin.manifest.transport {
            TransportSpec::OpenAiHttp { .. } | TransportSpec::HttpAudio { .. } => {
                self.run_http(audio, hints).await
            }
            TransportSpec::WebSpeech { language } => {
                browser::run(audio.frames()?, partial, self.browser_options(language)).await
            }
            TransportSpec::WsStream { .. } => self.run_ws_stream(audio.frames()?, partial).await,
            TransportSpec::WyomingTcp {
                host,
                port,
                name,
                language,
                chunk_ms,
            } => {
                self.run_wyoming_tcp(
                    audio.frames()?,
                    partial,
                    host,
                    port,
                    name,
                    language,
                    *chunk_ms,
                )
                .await
            }
            TransportSpec::WyomingStdio {
                command,
                args,
                env,
                name,
                language,
                chunk_ms,
                keep_alive,
            } => {
                self.run_wyoming_stdio(
                    audio.frames()?,
                    partial,
                    command,
                    args,
                    env,
                    name,
                    language,
                    *chunk_ms,
                    *keep_alive,
                )
                .await
            }
            TransportSpec::SystemSpeech { language } => {
                let req_id = Uuid::new_v4().to_string();
                let lang = template::interpolate(language, &self.config, &req_id);
                crate::system_speech::run(audio.frames()?, partial, &lang).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioFrame;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::Message;

    fn frame(samples: Vec<i16>) -> AudioFrame {
        Arc::from(samples)
    }

    #[test]
    fn domain_allowlist_enforces_exact_and_wildcard_only() {
        let rules = vec!["api.openai.com".into(), "*.example.org".into()];
        assert!(check_domain_allowed("api.openai.com", &rules).is_ok());
        assert!(check_domain_allowed("API.OPENAI.COM", &rules).is_ok());
        assert!(check_domain_allowed("asr.example.org", &rules).is_ok());
        assert!(check_domain_allowed("a.b.example.org", &rules).is_ok());

        // 防止伪造后缀绕过
        assert!(check_domain_allowed("evil-api.openai.com", &rules).is_err());
        assert!(check_domain_allowed("example.org", &rules).is_err());
        assert!(check_domain_allowed("notexample.org", &rules).is_err());
        assert!(check_domain_allowed("evil.com", &rules).is_err());
    }

    #[test]
    fn single_pass_interpolation_blocks_second_order_injection_and_escapes_json() {
        let mut cfg = BTreeMap::new();
        cfg.insert("a".into(), "{{config.secret}}".into());
        cfg.insert("secret".into(), "TOP_SECRET".into());
        cfg.insert("quoted".into(), "foo\"bar\\baz\nqux".into());

        // 单遍替换：a 的值不会被二次展开为 TOP_SECRET
        let out = template::interpolate("{{config.a}}|{{config.missing}}|{{uuid}}", &cfg, "u1");
        assert_eq!(out, "{{config.secret}}||u1");

        // JSON 安全插值：字符串字面量内的引号/换行被正确转义
        let js = template::interpolate_json(
            r#"{"text":"{{config.quoted}}","raw":123,"audio":"{{audio}}"}"#,
            &cfg,
            "u1",
        );
        let parsed: Value = serde_json::from_str(&js).unwrap();
        assert_eq!(parsed["text"], "foo\"bar\\baz\nqux");
        assert_eq!(parsed["audio"], "{{audio}}");
    }

    #[test]
    fn ws_warm_key_skips_uuid_templates_before_interpolation() {
        let plugin = builtin_plugins().into_iter().next().unwrap();
        let eng = PluginEngine::new(plugin, BTreeMap::new());
        let headers = BTreeMap::new();
        assert!(
            eng.ws_warm_key(
                "wss://example.com/ws?id={{uuid}}",
                "wss://example.com/ws?id=abc",
                &headers
            )
            .is_none()
        );
        assert!(
            eng.ws_warm_key("wss://example.com/ws", "wss://example.com/ws", &headers)
                .is_some()
        );
    }

    #[test]
    fn wyoming_stdio_interpolates_command_and_flags_templated_command() {
        let mut plugin = builtin_plugins().into_iter().next().unwrap();
        plugin.manifest.transport = TransportSpec::WyomingStdio {
            command: "{{config.pythonPath}}".into(),
            args: vec!["-m".into(), "demo".into()],
            env: BTreeMap::new(),
            name: String::new(),
            language: String::new(),
            chunk_ms: 40,
            keep_alive: true,
        };
        assert!(plugin.manifest.transport.has_templated_command());

        let mut cfg = BTreeMap::new();
        cfg.insert("pythonPath".into(), "C:\\Python312\\python.exe".into());
        let eng = PluginEngine::new(plugin, cfg);
        let sig = eng.stdio_signature(
            "{{config.pythonPath}}",
            &["-m".into(), "demo".into()],
            &BTreeMap::new(),
        );
        assert!(sig.starts_with("C:\\Python312\\python.exe\0-m\0demo"));
    }

    #[test]
    fn json_path_extracts_nested_array_and_bool_values() {
        let v = json!({
            "results": [{ "alternatives": [{ "transcript": "你好世界" }] }],
            "is_final": true,
            "text": "直接文本"
        });
        assert_eq!(extract_json_string(&v, "text").as_deref(), Some("直接文本"));
        assert_eq!(extract_json_string(&v, "is_final").as_deref(), Some("true"));
        assert_eq!(
            extract_json_string(&v, "$.results.0.alternatives.0.transcript").as_deref(),
            Some("你好世界")
        );
    }

    #[tokio::test]
    async fn one_wav_per_segment_shares_storage_and_survives_a_cancelled_consumer() {
        let (tx, rx) = mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
        let shared = SharedWav::new(rx);
        let cancelled = tokio::spawn(PluginAudio::Wav(shared.clone()).wav());
        tx.try_send(frame(vec![123, -7])).unwrap();
        tokio::task::yield_now().await;
        cancelled.abort();
        tx.try_send(frame(vec![i16::MAX, i16::MIN, 0])).unwrap();
        drop(tx);
        let (a, b) = tokio::join!(
            PluginAudio::Wav(shared.clone()).wav(),
            PluginAudio::Wav(shared).wav()
        );
        let (a, b) = (a.unwrap().unwrap(), b.unwrap().unwrap());
        assert_eq!(a.as_ptr(), b.as_ptr());
        assert_eq!(
            &a[..],
            encode_wav_16k_mono(&[123, -7, i16::MAX, i16::MIN, 0])
        );
        let (tx, rx) = mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
        drop(tx);
        assert!(PluginAudio::Frames(rx).wav().await.unwrap().is_none());
        let (tx, rx) = mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
        drop(SharedWav::new(rx));
        assert!(tx.is_closed());
    }

    #[tokio::test]
    async fn http_consumers_send_identical_audio_with_independent_config() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let engines = ["whisper-large-v3", "model-two"].map(|model| {
            let mut plugin = builtin_plugins().remove(1);
            // Even a plugin claiming the Groq ID must not get personal terms on a custom URL.
            plugin.manifest.id = "groq-whisper".into();
            plugin.manifest.config_schema.clear();
            plugin.manifest.permissions.domains = vec!["127.0.0.1".into()];
            plugin.manifest.transport = serde_json::from_value(json!({
                "protocol":"openai-http", "url":format!("http://{addr}/{model}"), "model": model,
                "prompt": "configured prompt"
            }))
            .unwrap();
            PluginEngine::new(plugin, BTreeMap::new())
        });
        let responder = tokio::spawn(async move {
            let expected = encode_wav_16k_mono(&[1, 2, 3, -1, -2]);
            for _ in 0..2 {
                let (mut sock, _) = server.accept().await.unwrap();
                let mut input = BufReader::new(&mut sock);
                let mut header = String::new();
                while !header.ends_with("\r\n\r\n") {
                    assert!(input.read_line(&mut header).await.unwrap() > 0);
                }
                let model = header
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .trim_start_matches('/');
                let size = header
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("content-length: ")
                            .and_then(|n| n.parse::<usize>().ok())
                    })
                    .unwrap();
                let mut body = vec![0u8; size];
                input.read_exact(&mut body).await.unwrap();
                assert!(body.windows(expected.len()).any(|part| part == expected));
                assert!(String::from_utf8_lossy(&body).contains(&format!("\r\n\r\n{model}\r\n")));
                let body = String::from_utf8_lossy(&body);
                assert!(body.contains("configured prompt"));
                assert!(!body.contains("PersonalVocabulary"));
                let result = json!({"text":model}).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{result}",
                    result.len()
                );
                sock.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let (tx, rx) = mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
        let wav = SharedWav::new(rx);
        tx.try_send(frame(vec![1, 2, 3])).unwrap();
        tx.try_send(frame(vec![-1, -2])).unwrap();
        drop(tx);
        let test = async {
            let hints = ["PersonalVocabulary".into()];
            tokio::join!(
                engines[0].run_with_audio_and_hints(
                    PluginAudio::Wav(wav.clone()),
                    Box::new(|_| {}),
                    &hints
                ),
                engines[1].run_with_audio_and_hints(
                    PluginAudio::Wav(wav),
                    Box::new(|_| {}),
                    &hints
                ),
                responder,
            )
        };
        let (one, two, server) = tokio::time::timeout(std::time::Duration::from_secs(5), test)
            .await
            .unwrap();
        server.unwrap();
        assert_eq!(one.unwrap(), "whisper-large-v3");
        assert_eq!(two.unwrap(), "model-two");
    }

    #[test]
    fn fast_wav_encoder_produces_valid_16k_mono_pcm() {
        let samples = vec![0i16, 1234, -5678, i16::MAX, i16::MIN];
        let wav = encode_wav_16k_mono(&samples);
        assert_eq!(wav.len(), 44 + samples.len() * 2);
        let mut reader = hound::WavReader::new(Cursor::new(wav)).unwrap();
        let spec = reader.spec();
        assert_eq!(spec.channels, 1);
        assert_eq!(spec.sample_rate, 16_000);
        assert_eq!(spec.bits_per_sample, 16);
        let decoded: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
        assert_eq!(decoded, samples);
    }

    #[test]
    fn manifest_validation_rejects_reserved_ids_and_missing_permissions() {
        assert!(validate_id("groq-whisper").is_ok());
        assert!(validate_id("multi").is_err());
        assert!(validate_id("all").is_err());
        assert!(validate_id("UpperCase").is_err());
        assert!(validate_fetch_url("https://example.com/a.ovp.json").is_ok());
        assert!(validate_fetch_url("http://127.0.0.1:18765/a.ovp.json").is_ok());
        assert!(validate_fetch_url("http://evil.com/a.ovp.json").is_err());
    }

    #[tokio::test]
    async fn wyoming_io_rejects_oversized_data_and_payload_lengths() {
        let (client_stream, server_stream) = tokio::io::duplex(4096);
        let (_sr, mut sw) = tokio::io::split(server_stream);
        tokio::spawn(async move {
            let evil = json!({"type": "transcript", "data_length": 50_000_000u64});
            let _ = sw.write_all(format!("{evil}\n").as_bytes()).await;
            let _ = sw.flush().await;
        });
        let (cr, cw) = tokio::io::split(client_stream);
        let mut reader = BufReader::new(cr);
        let (tx, rx) = mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
        drop(tx);
        let (res, _, clean) =
            transports::run_wyoming_io(&mut reader, cw, rx, Box::new(|_| {}), 20, false).await;
        assert!(res.is_err());
        assert!(!clean);
        assert!(res.unwrap_err().to_string().contains("超过安全上限"));
    }

    #[tokio::test]
    async fn wyoming_tcp_plugin_reuses_prewarmed_socket_and_streams() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_srv = accepts.clone();

        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            accepts_srv.fetch_add(1, Ordering::SeqCst);
            let (r, mut w) = sock.into_split();
            let mut reader = BufReader::new(r);
            let mut line = String::new();
            let mut bytes_received = 0usize;
            loop {
                line.clear();
                let n = reader.read_line(&mut line).await.unwrap();
                if n == 0 {
                    break;
                }
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                let plen = v
                    .get("payload_length")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0) as usize;
                if plen > 0 {
                    let mut p = vec![0u8; plen];
                    reader.read_exact(&mut p).await.unwrap();
                    bytes_received += plen;
                }
                match v.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                    "audio-chunk" => {
                        let chunk = json!({"type":"transcript-chunk","data":{"text":"你好"}});
                        w.write_all(format!("{chunk}\n").as_bytes()).await.unwrap();
                    }
                    "audio-stop" => {
                        let fin = json!({"type":"transcript","data":{"text":format!("识别完成:{bytes_received}")}});
                        w.write_all(format!("{fin}\n").as_bytes()).await.unwrap();
                        w.flush().await.unwrap();
                        break;
                    }
                    _ => {}
                }
            }
        });

        let plugin = InstalledPlugin {
            manifest: ProviderManifest {
                ovpp: 1,
                id: "test-wyoming-prewarm".into(),
                name: "Test Wyoming".into(),
                short_name: "Wyoming".into(),
                version: "1.0.0".into(),
                description: String::new(),
                tags: vec![],
                requires_login: false,
                icon: None,
                icon_svg: r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><circle cx="12" cy="12" r="8"/></svg>"#.into(),
                homepage: None,
                permissions: PluginPermissions {
                    domains: vec!["127.0.0.1".into()],
                    local_exec: false,
                },
                config_schema: vec![],
                text_selection: None,
                transport: TransportSpec::WyomingTcp {
                    host: "127.0.0.1".into(),
                    port: port.to_string(),
                    name: "base".into(),
                    language: "zh".into(),
                    chunk_ms: 40,
                },
            },
            builtin: false,
            source_url: None,
            sha256: String::new(),
            approved_local_exec: false,
            installed_at: 0,
        };
        let eng = PluginEngine::new(plugin, BTreeMap::new());
        // 先预热建立 TCP 连接，再执行识别，应直接复用预热连接（accept 总数仅 1 次）
        eng.prewarm().await;
        let (tx, rx) = mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
        tx.try_send(frame(vec![100i16; 1600])).unwrap(); // 3200 bytes
        drop(tx);

        let partials = Arc::new(std::sync::Mutex::new(Vec::new()));
        let p_clone = partials.clone();
        let res = eng
            .run(
                rx,
                Box::new(move |t| p_clone.lock().unwrap().push(t.to_string())),
            )
            .await
            .unwrap();
        assert_eq!(res, "识别完成:3200");
        assert_eq!(partials.lock().unwrap().as_slice(), &["你好"]);
        assert_eq!(accepts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refused_local_ws_reports_host_and_port_without_query() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let mut plugin = builtin_plugins().remove(1);
        plugin.manifest.permissions.domains = vec!["127.0.0.1".into()];
        plugin.manifest.config_schema.clear();
        plugin.manifest.transport = serde_json::from_value(json!({
            "protocol": "ws-stream", "url": format!("ws://{addr}/stream?token=example")
        }))
        .unwrap();
        let engine = PluginEngine::new(plugin, BTreeMap::new());
        let msg = engine.test_connection().await.unwrap_err().to_string();
        assert!(
            msg.contains(&addr.to_string()) && msg.contains("桥接"),
            "{msg}"
        );
        assert!(!msg.contains("example"));
    }

    #[tokio::test]
    async fn ws_stream_plugin_reuses_prewarm_and_supports_commit_on_final() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_srv = accepts.clone();

        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            accepts_srv.fetch_add(1, Ordering::SeqCst);
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            while let Some(Ok(msg)) = ws.next().await {
                match msg {
                    Message::Binary(_) => {
                        let _ = ws
                            .send(Message::Text(
                                json!({"is_final": false, "channel": {"alternatives": [{"transcript": "你好"}]}})
                                    .to_string(),
                            ))
                            .await;
                        let _ = ws
                            .send(Message::Text(
                                json!({"is_final": true, "channel": {"alternatives": [{"transcript": "你好，"}]}})
                                    .to_string(),
                            ))
                            .await;
                    }
                    Message::Text(t) if t.contains("CloseStream") => {
                        let _ = ws
                            .send(Message::Text(
                                json!({"is_final": true, "channel": {"alternatives": [{"transcript": "世界。"}]}})
                                    .to_string(),
                            ))
                            .await;
                        let _ = ws.close(None).await;
                        break;
                    }
                    _ => {}
                }
            }
        });

        let plugin = InstalledPlugin {
            manifest: ProviderManifest {
                ovpp: 1,
                id: "test-ws-deepgram".into(),
                name: "Test WS".into(),
                short_name: "WS".into(),
                version: "1.0.0".into(),
                description: String::new(),
                tags: vec![],
                requires_login: false,
                icon: None,
                icon_svg: r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><circle cx="12" cy="12" r="8"/></svg>"#.into(),
                homepage: None,
                permissions: PluginPermissions {
                    domains: vec!["127.0.0.1".into()],
                    local_exec: false,
                },
                config_schema: vec![],
                text_selection: None,
                transport: TransportSpec::WsStream {
                    url: format!("ws://127.0.0.1:{port}/v1/listen"),
                    headers: BTreeMap::new(),
                    start_message: None,
                    audio_mode: WsAudioMode::BinaryPcm,
                    audio_template: None,
                    chunk_ms: 40,
                    end_message: Some(r#"{"type":"CloseStream"}"#.into()),
                    type_path: Some("is_final".into()),
                    partial_type: "false".into(),
                    final_type: "true".into(),
                    error_type: "error".into(),
                    partial_path: Some("channel.alternatives.0.transcript".into()),
                    final_path: Some("channel.alternatives.0.transcript".into()),
                    error_path: "error".into(),
                    append_partials: false,
                    commit_on_final: true,
                },
            },
            builtin: false,
            source_url: None,
            sha256: String::new(),
            approved_local_exec: false,
            installed_at: 0,
        };
        let eng = PluginEngine::new(plugin, BTreeMap::new());
        eng.prewarm().await;
        let (tx, rx) = mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
        tx.try_send(frame(vec![42i16; 640])).unwrap();
        drop(tx);

        let partials = Arc::new(std::sync::Mutex::new(Vec::new()));
        let p_clone = partials.clone();
        let res = eng
            .run(
                rx,
                Box::new(move |t| p_clone.lock().unwrap().push(t.to_string())),
            )
            .await
            .unwrap();
        assert_eq!(res, "你好，世界。");
        assert_eq!(
            partials.lock().unwrap().as_slice(),
            &["你好", "你好，", "你好，世界。"]
        );
        assert_eq!(accepts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_connection_measures_ws_and_wyoming_latency() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((sock, _)) = listener.accept().await {
                let (r, mut w) = sock.into_split();
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                if reader.read_line(&mut line).await.is_ok() && line.contains("describe") {
                    let info = json!({"type":"info","data":{"asr":[{"name":"faster-whisper"}]}});
                    let _ = w.write_all(format!("{info}\n").as_bytes()).await;
                    let _ = w.flush().await;
                }
            }
        });

        let plugin = InstalledPlugin {
            manifest: ProviderManifest {
                ovpp: 1,
                id: "test-wyoming-probe".into(),
                name: "Probe".into(),
                short_name: "Probe".into(),
                version: "1.0.0".into(),
                description: String::new(),
                tags: vec![],
                requires_login: false,
                icon: None,
                icon_svg: r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><circle cx="12" cy="12" r="8"/></svg>"#.into(),
                homepage: None,
                permissions: PluginPermissions {
                    domains: vec!["127.0.0.1".into()],
                    local_exec: false,
                },
                config_schema: vec![],
                text_selection: None,
                transport: TransportSpec::WyomingTcp {
                    host: "127.0.0.1".into(),
                    port: port.to_string(),
                    name: String::new(),
                    language: String::new(),
                    chunk_ms: 40,
                },
            },
            builtin: false,
            source_url: None,
            sha256: String::new(),
            approved_local_exec: false,
            installed_at: 0,
        };
        let eng = PluginEngine::new(plugin, BTreeMap::new());
        let probe = eng.test_connection().await.unwrap();
        assert!(probe.detail.contains("faster-whisper"));
    }

    #[tokio::test]
    async fn wyoming_io_discards_writer_when_error_precedes_trailing_events() {
        let (client_stream, server_stream) = tokio::io::duplex(8192);
        let (sr, mut sw) = tokio::io::split(server_stream);
        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(sr);
            let mut line = String::new();
            loop {
                line.clear();
                let n = reader.read_line(&mut line).await.unwrap();
                if n == 0 {
                    break;
                }
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                let plen = v
                    .get("payload_length")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0) as usize;
                if plen > 0 {
                    let mut p = vec![0u8; plen];
                    reader.read_exact(&mut p).await.unwrap();
                }
                if v.get("type").and_then(|x| x.as_str()) == Some("audio-stop") {
                    sw.write_all(b"{\"type\":\"transcript-start\"}\n{\"type\":\"error\",\"data\":{\"text\":\"no-speech\"}}\n{\"type\":\"transcript-stop\"}\n").await.unwrap();
                    sw.flush().await.unwrap();
                    break;
                }
            }
        });

        let (cr, cw) = tokio::io::split(client_stream);
        let mut reader = BufReader::new(cr);

        let (tx1, rx1) = mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
        tx1.try_send(frame(vec![0i16; 320])).unwrap();
        drop(tx1);
        let (res1, reclaimed1, clean1) =
            transports::run_wyoming_io(&mut reader, cw, rx1, Box::new(|_| {}), 20, true).await;
        assert_eq!(res1.unwrap_err().to_string(), "no-speech");
        assert!(!clean1);
        assert!(reclaimed1.is_none());
        server.await.unwrap();
    }

    #[test]
    fn needs_login_detects_explicit_flag_tags_and_description() {
        let base = builtin_plugins().into_iter().next().unwrap().manifest;
        assert!(!base.needs_login());

        let mut explicit = base.clone();
        explicit.requires_login = true;
        assert!(explicit.needs_login());

        let mut by_tag = base.clone();
        by_tag.tags.push("需登录".into());
        assert!(by_tag.needs_login());

        let mut by_desc = base.clone();
        by_desc.description = "需要先登录账号后使用".into();
        assert!(by_desc.needs_login());
    }

    #[test]
    fn local_import_handles_utf8_bom_and_relative_index() {
        let dir = std::env::temp_dir().join(format!("ov_local_test_{}", Uuid::new_v4().simple()));
        let sub = dir.join("plugins");
        std::fs::create_dir_all(&sub).unwrap();

        let manifest = json!({
            "ovpp": 1,
            "id": "local-bom-test",
            "name": "本地 BOM 测试",
            "iconSvg": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\" fill=\"currentColor\"><circle cx=\"12\" cy=\"12\" r=\"8\"/></svg>",
            "permissions": { "domains": ["api.example.com"], "localExec": false },
            "transport": {
                "protocol": "openai-http",
                "url": "https://api.example.com/v1/audio/transcriptions"
            }
        });
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(serde_json::to_string(&manifest).unwrap().as_bytes());
        let plugin_file = sub.join("local-bom-test.ovp.json");
        std::fs::write(&plugin_file, &with_bom).unwrap();

        // 1) 单文件 BOM 解析
        let single = load_local_smart(&plugin_file).unwrap();
        let SmartUrlPayload::Single(pending) = single else {
            panic!("expected single plugin");
        };
        assert_eq!(pending.manifest.id, "local-bom-test");

        // 2) 本地 index.json 相对路径自动解析
        let index = json!({
            "ovppIndex": 1,
            "name": "本地目录源",
            "plugins": [{
                "id": "local-bom-test",
                "name": "本地 BOM 测试",
                "url": "plugins/local-bom-test.ovp.json"
            }]
        });
        let index_file = dir.join("index.json");
        std::fs::write(&index_file, serde_json::to_vec(&index).unwrap()).unwrap();
        let loaded = load_local_smart(&index_file).unwrap();
        let SmartUrlPayload::Index(idx) = loaded else {
            panic!("expected index");
        };
        assert_eq!(idx.plugins.len(), 1);
        assert_eq!(PathBuf::from(&idx.plugins[0].url), plugin_file);

        // 3) 路径识别支持引号包裹与忽略 https
        let quoted = format!("\"{}\"", plugin_file.display());
        assert_eq!(resolve_local_input_path(&quoted), Some(plugin_file.clone()));
        assert!(resolve_local_input_path("https://example.com/a.ovp.json").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transport_scheme_enforces_https_and_wss_for_remote_hosts() {
        let mut plugin = builtin_plugins().into_iter().nth(1).unwrap();
        plugin.manifest.permissions.domains = vec!["api.example.com".into()];
        let eng = PluginEngine::new(plugin, BTreeMap::new());
        assert!(
            eng.build_ws_request("ws://api.example.com/stream", &BTreeMap::new(), "")
                .is_err()
        );
        assert!(
            eng.build_ws_request("wss://api.example.com/stream", &BTreeMap::new(), "")
                .is_ok()
        );
    }

    #[tokio::test]
    async fn long_recordings_share_one_wav_and_fail_closed_over_the_sample_budget() {
        // 不访问麦克风或网络，以生产帧大小连续灌入 10、30 分钟及边界长度的音频。
        for total in [
            16_000 * 600,
            16_000 * 1800,
            MAX_WAV_SAMPLES,
            MAX_WAV_SAMPLES + 1,
        ] {
            let (tx, rx) = mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
            let shared = SharedWav::new(rx);
            let produce = async move {
                let block = frame(vec![1234; crate::audio::FRAME]);
                for _ in 0..total / block.len() {
                    tx.send(block.clone()).await.unwrap();
                }
                let tail = total % block.len();
                if tail > 0 {
                    tx.send(frame(vec![1234; tail])).await.unwrap();
                }
            };
            let (_, a, b) = tokio::join!(produce, shared.clone().0, shared.0);
            if total > MAX_WAV_SAMPLES {
                assert!(a.is_err() && b.is_err());
                continue;
            }
            let (a, b) = (a.unwrap().unwrap(), b.unwrap().unwrap());
            assert_eq!(a.as_ptr(), b.as_ptr());
            assert_eq!(a.len(), 44 + total * 2);
            assert_eq!(
                u32::from_le_bytes(a[40..44].try_into().unwrap()) as usize,
                total * 2
            );
            assert_eq!(&a[a.len() - 2..], &1234i16.to_le_bytes());
        }
    }
}
