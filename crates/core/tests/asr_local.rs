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

async fn whisper() -> (tokio::process::Child, PluginEngine) {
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
    (server, e)
}

#[tokio::test]
#[ignore = "requires ODDLY_WHISPER_SERVER, ODDLY_WHISPER_MODEL and ODDLY_TEST_WAV"]
async fn local_whisper_cpp_http() {
    let (mut server, e) = whisper().await;
    let probe = e.test_connection().await.unwrap();
    assert!(probe.detail.contains("无法确认转写路径"));
    println!("whisper.cpp HEAD: {probe:?}");
    // Transport replay checks recovered phrases. Tiny misrecognizes a homophone in this WAV.
    replay(&e, 3, "whisper.cpp HTTP", &["今天天气很好", "系统工作正常"]).await;
    server.kill().await.unwrap();
}

#[cfg(windows)]
mod selection_audit {
    use super::*;
    use oddly_core::{
        local_finalize::{Finalization, finalize},
        selector::{Candidate, SelectorConfig, evaluate},
    };

    struct VoskRuntime;

    impl Drop for VoskRuntime {
        fn drop(&mut self) {
            evict_plugin_runtime("vosk-sdk");
        }
    }

    #[derive(serde::Deserialize)]
    struct Sample {
        wav: String,
        reference: String,
    }

    #[derive(serde::Serialize)]
    struct TranscriptSample<'a> {
        wav: &'a str,
        reference: &'a str,
        candidates: BTreeMap<&'a str, &'a str>,
    }

    fn normalize(text: &str) -> Vec<char> {
        text.chars().filter(|c| c.is_alphanumeric()).collect()
    }

    fn edits(a: &[char], b: &[char]) -> usize {
        let mut row: Vec<_> = (0..=b.len()).collect();
        for (i, ca) in a.iter().enumerate() {
            let mut diagonal = row[0];
            row[0] = i + 1;
            for (j, cb) in b.iter().enumerate() {
                let old = row[j + 1];
                row[j + 1] = (row[j + 1] + 1)
                    .min(row[j] + 1)
                    .min(diagonal + usize::from(ca != cb));
                diagonal = old;
            }
        }
        row[b.len()]
    }

    async fn recognize(
        pcm: &[i16],
        paced: bool,
        run: impl AsyncFnOnce(
            tokio::sync::mpsc::Receiver<oddly_core::AudioFrame>,
        ) -> anyhow::Result<String>,
    ) -> anyhow::Result<String> {
        let (tx, rx) = tokio::sync::mpsc::channel(oddly_core::AUDIO_QUEUE_FRAMES);
        let feed = async move {
            let start = Instant::now();
            let mut samples = 0;
            for frame in pcm.chunks(oddly_core::audio::FRAME) {
                if paced {
                    samples += frame.len();
                    let at = start + Duration::from_secs_f64(samples as f64 / 16_000.0);
                    tokio::time::sleep_until(at.into()).await;
                }
                if tx.send(frame.into()).await.is_err() {
                    break;
                }
            }
        };
        let budget = Duration::from_secs_f64(pcm.len() as f64 / 16_000.0 + 30.0);
        let (_, text) = tokio::time::timeout(budget, async { tokio::join!(feed, run(rx)) }).await?;
        text
    }

    #[derive(Default)]
    struct Metrics {
        count: usize,
        edits: usize,
        reference_chars: usize,
        exact: usize,
    }

    impl Metrics {
        fn record(&mut self, edits: usize, reference_chars: usize) {
            self.count += 1;
            self.edits += edits;
            self.reference_chars += reference_chars;
            self.exact += usize::from(edits == 0);
        }

        fn print(&self, name: &str) {
            println!(
                "{name}: outputs={} exact={} edits={} reference_chars={}",
                self.count, self.exact, self.edits, self.reference_chars
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires Windows SAPI, local Vosk and whisper.cpp, and ODDLY_SELECTION_CORPUS"]
    async fn score_real_transcripts() {
        let manifest = std::path::PathBuf::from(env("ODDLY_SELECTION_CORPUS"));
        let samples: Vec<Sample> =
            serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        assert!(!samples.is_empty());
        let (mut server, whisper) = whisper().await;
        let (plugin, config) = vosk();
        let _vosk_runtime = VoskRuntime;
        let vosk = PluginEngine::new(plugin, config);
        let names = ["SAPI zh-CN", "Vosk", "whisper.cpp"];
        let mut engines: [Metrics; 3] = Default::default();
        let mut failed = [0; 3];
        let mut recommendation = Metrics::default();
        let mut mbr = Metrics::default();
        let mut local = Metrics::default();
        let mut majority = Metrics::default();
        let mut exact_votes = Metrics::default();
        let mut oracle = Metrics::default();
        let export = std::env::var_os("ODDLY_SELECTION_EXPORT");
        let mut transcript_samples = Vec::new();
        let cfg = SelectorConfig {
            allow_high_consensus: false,
            ..Default::default()
        };
        for (sample_i, sample) in samples.iter().enumerate() {
            let mut wav =
                hound::WavReader::open(manifest.parent().unwrap().join(&sample.wav)).unwrap();
            let spec = wav.spec();
            assert_eq!(
                (spec.sample_rate, spec.channels, spec.bits_per_sample),
                (16_000, 1, 16)
            );
            let pcm: Vec<i16> = wav.samples::<i16>().map(Result::unwrap).collect();
            let reference = normalize(&sample.reference);
            assert!(!reference.is_empty());
            let results = tokio::join!(
                recognize(&pcm, true, async |rx| oddly_core::system_speech::run(
                    rx,
                    Box::new(|_| {}),
                    "zh-CN"
                )
                .await),
                recognize(&pcm, false, async |rx| vosk.run(rx, Box::new(|_| {})).await),
                recognize(&pcm, false, async |rx| whisper
                    .run(rx, Box::new(|_| {}))
                    .await),
            );
            let rows: Vec<_> = [results.0, results.1, results.2]
                .into_iter()
                .enumerate()
                .filter_map(|(i, result)| {
                    let text = result.unwrap_or_default();
                    if normalize(&text).is_empty() {
                        failed[i] += 1;
                        engines[i].record(reference.len(), reference.len());
                        return None;
                    }
                    engines[i].record(edits(&reference, &normalize(&text)), reference.len());
                    Some(Candidate {
                        id: i.to_string(),
                        name: names[i].into(),
                        text,
                        ms: None,
                        pick_count: 0,
                    })
                })
                .collect();
            println!("sample={} valid={}", sample_i + 1, rows.len());
            if export.is_some() {
                transcript_samples.push(
                    serde_json::to_value(TranscriptSample {
                        wav: &sample.wav,
                        reference: &sample.reference,
                        candidates: rows
                            .iter()
                            .map(|row| (row.name.as_str(), row.text.as_str()))
                            .collect(),
                    })
                    .unwrap(),
                );
            }
            let report = evaluate(&cfg, &rows);
            let Some(preferred) = report.recommended_index else {
                continue;
            };
            let distances: Vec<_> = rows
                .iter()
                .map(|r| edits(&reference, &normalize(&r.text)))
                .collect();
            recommendation.record(distances[preferred], reference.len());
            oracle.record(*distances.iter().min().unwrap(), reference.len());
            if let Some(first) = report.model_candidates.iter().max_by(|a, b| {
                a.mbr_score
                    .total_cmp(&b.mbr_score)
                    .then(a.votes.cmp(&b.votes))
                    .then(b.index.cmp(&a.index))
            }) {
                mbr.record(distances[first.index], reference.len());
            }
            let mut order: Vec<_> = report
                .scores
                .iter()
                .filter(|s| !s.is_outlier && !s.is_truncated && !s.is_repetition)
                .map(|s| s.index)
                .collect();
            if let Some(pos) = order.iter().position(|&i| i == preferred) {
                order.swap(0, pos);
            }
            let texts: Vec<_> = order.iter().map(|&i| rows[i].text.as_str()).collect();
            // The selector's broad normalization is a comparison baseline only.
            if let Some(candidate) = report.model_candidates.iter().find(|g| g.votes >= 2) {
                majority.record(distances[candidate.index], reference.len());
            }
            if let Some(&i) = order.iter().find(|&&i| {
                order
                    .iter()
                    .filter(|&&j| rows[j].text == rows[i].text)
                    .count()
                    >= 2
            }) {
                exact_votes.record(distances[i], reference.len());
            }
            if rows.len() == 1 {
                local.record(distances[0], reference.len());
            } else if order.len() == rows.len() {
                match finalize(&texts, 3, true) {
                    Some(Finalization::Original(i)) => {
                        local.record(distances[order[i]], reference.len())
                    }
                    Some(Finalization::Fused { text, .. }) => {
                        local.record(edits(&reference, &normalize(&text)), reference.len())
                    }
                    None => {}
                }
            }
        }
        for (i, result) in engines.iter().enumerate() {
            result.print(names[i]);
        }
        println!("failed_or_empty={failed:?}");
        recommendation.print("vote-first recommendation");
        mbr.print("MBR-first recommendation");
        oracle.print("best available candidate");
        local.print("current local automatic");
        majority.print("normalized whole-transcript majority");
        exact_votes.print("literal whole-transcript majority");
        assert!(
            failed.iter().all(|&count| count < samples.len()),
            "at least one engine returned no usable outputs"
        );
        if let Some(path) = export {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .unwrap();
            serde_json::to_writer(file, &transcript_samples).unwrap();
        }
        server.kill().await.unwrap();
    }
}
