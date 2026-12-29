//! Optional checks for installed models. No microphone, online service or user settings.
use oddly_core::{Engine, plugin::*};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, BufReader};

fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| panic!("set {key} to an absolute path"))
}

fn vosk() -> (InstalledPlugin, BTreeMap<String, String>) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/asr");
    let pending = preview_file(&dir.join("vosk.ovp.json")).unwrap();
    let plugin = InstalledPlugin {
        manifest: pending.manifest,
        builtin: false,
        source_url: None,
        sha256: pending.sha256,
        installed_at: 0,
        approved_local_exec: true,
    };
    let cfg = BTreeMap::from([
        ("python".into(), env("ODDLY_VOSK_PYTHON")),
        (
            "script".into(),
            dir.join("vosk_adapter.py").display().to_string(),
        ),
        ("model".into(), env("ODDLY_VOSK_MODEL")),
    ]);
    (plugin, cfg)
}

async fn replay(engine: &PluginEngine, n: usize, label: &str, expected: &[&str]) {
    let mut wav = hound::WavReader::open(env("ODDLY_TEST_WAV")).unwrap();
    assert_eq!((wav.spec().sample_rate, wav.spec().channels), (16000, 1));
    assert_eq!(wav.spec().bits_per_sample, 16);
    let pcm: Vec<i16> = wav.samples::<i16>().map(Result::unwrap).collect();
    let paced = std::env::var("ODDLY_REPLAY_REALTIME").as_deref() == Ok("1");
    let mode = if paced { "paced" } else { "fast" };
    for trial in 1..=n {
        let (tx, rx) = tokio::sync::mpsc::channel(oddly_core::AUDIO_QUEUE_FRAMES);
        let first = Arc::new(OnceLock::new());
        let preview = first.clone();
        let recognize = engine.run(
            rx,
            Box::new(move |text| {
                if !text.trim().is_empty() {
                    preview.get_or_init(Instant::now);
                }
            }),
        );
        let start = Instant::now();
        let feed = async {
            let mut samples = 0;
            for frame in pcm.chunks(oddly_core::audio::FRAME) {
                if paced {
                    // 按累计采样数定位帧末，避免系统调度误差逐帧累积。
                    samples += frame.len();
                    let at = start + Duration::from_secs_f64(samples as f64 / 16_000.0);
                    tokio::time::sleep_until(at.into()).await;
                }
                tx.send(frame.into()).await.unwrap();
            }
            let stop = Instant::now();
            drop(tx);
            stop
        };
        let (stop, result) = tokio::join!(feed, recognize);
        let done = Instant::now();
        let text = result.unwrap().replace(' ', "");
        let preview_ms = first
            .get()
            .map_or_else(|| "none".into(), |t| (*t - start).as_millis().to_string());
        println!(
            "{label} {mode} {trial} samples={} preview_ms={preview_ms} feed_ms={} eof_to_final_ms={} total_ms={}",
            pcm.len(),
            (stop - start).as_millis(),
            (done - stop).as_millis(),
            (done - start).as_millis()
        );
        assert!(
            expected.iter().all(|word| text.contains(word)),
            "{label} missing expected keywords"
        );
    }
}

#[tokio::test]
#[ignore = "requires ODDLY_VOSK_PYTHON, ODDLY_VOSK_MODEL and ODDLY_TEST_WAV"]
async fn vosk_stdio_cold_warm_and_evicted() {
    let (plugin, config) = vosk();
    let engine = PluginEngine::new(plugin, config);
    println!(
        "Vosk Stdio probe_ms={}",
        engine.test_connection().await.unwrap().ms
    );
    let expected = &["天气", "语音识别"];
    replay(&engine, 1, "Vosk Stdio cold", expected).await;
    replay(&engine, 3, "Vosk Stdio warm", expected).await;
    evict_plugin_runtime("vosk-sdk");
    replay(&engine, 1, "Vosk Stdio restart", expected).await;
    evict_plugin_runtime("vosk-sdk");
}

#[tokio::test]
#[ignore = "requires ODDLY_VOSK_PYTHON, ODDLY_VOSK_MODEL and ODDLY_TEST_WAV"]
async fn wyoming_local_vosk_tcp() {
    let (_, cfg) = vosk();
    let mut server = tokio::process::Command::new(&cfg["python"])
        .args([&cfg["script"], &cfg["model"]])
        .args(["--tcp", "0"])
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut port = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut port)
        .await
        .unwrap();
    let plugin = builtin_plugins()
        .into_iter()
        .find(|p| p.manifest.id == "wyoming-local")
        .unwrap();
    let e = PluginEngine::new(
        plugin,
        BTreeMap::from([(
            "port".into(),
            port.trim().parse::<u16>().unwrap().to_string(),
        )]),
    );
    println!(
        "Wyoming TCP probe_ms={}",
        e.test_connection().await.unwrap().ms
    );
    e.prewarm().await;
    replay(&e, 3, "Wyoming TCP", &["天气", "语音识别"]).await;
    server.kill().await.unwrap();
}

#[tokio::test]
#[ignore = "requires ODDLY_WHISPER_SERVER, ODDLY_WHISPER_MODEL and ODDLY_TEST_WAV"]
async fn local_whisper_cpp_http() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    drop(listener);
    let mut server = tokio::process::Command::new(env("ODDLY_WHISPER_SERVER"))
        .args([
            "-m",
            &env("ODDLY_WHISPER_MODEL"),
            "-l",
            "zh",
            "-ng",
            "-t",
            "4",
            "--port",
            &port,
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let inference = format!("http://127.0.0.1:{port}/inference");
    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        while tokio::net::TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap()))
            .await
            .is_err()
        {
            assert!(
                server.try_wait().unwrap().is_none(),
                "whisper-server exited before startup"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let plugin = builtin_plugins()
        .into_iter()
        .find(|p| p.manifest.id == "local-whisper")
        .unwrap();
    let e = PluginEngine::new(plugin, BTreeMap::from([("baseUrl".into(), inference)]));
    let probe = e.test_connection().await.unwrap();
    assert!(probe.detail.contains("无法确认转写路径"));
    println!("whisper.cpp HEAD: {probe:?}");
    // Transport replay checks recovered phrases. Tiny misrecognizes a homophone in this WAV.
    replay(&e, 3, "whisper.cpp HTTP", &["今天天气很好", "系统工作正常"]).await;
    server.kill().await.unwrap();
}
