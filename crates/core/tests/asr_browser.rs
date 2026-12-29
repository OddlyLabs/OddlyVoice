//! Isolated Chrome integration. The default test supplies a fake recognizer only.
use oddly_core::{Engine, audio_channel, plugin::*};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::time::{sleep, timeout};

#[tokio::test]
#[ignore = "requires ODDLY_CHROME and Node.js 22+; optional ODDLY_BROWSER_LOCAL_WAV or ODDLY_ONLINE_SYNTHETIC_WAV"]
async fn chrome_audio_track() {
    let local = std::env::var_os("ODDLY_BROWSER_LOCAL_WAV");
    let online = std::env::var_os("ODDLY_ONLINE_SYNTHETIC_WAV");
    assert!(local.is_none() || online.is_none());
    let mode = if local.is_some() {
        "local"
    } else if online.is_some() {
        "native"
    } else {
        "fixture"
    };
    let (tx, mut changes) = tokio::sync::mpsc::unbounded_channel();
    let page = browser::pair(move || {
        let _ = tx.send(browser::connected());
    })
    .unwrap();
    let mut child = tokio::process::Command::new("node")
        .arg("../../scripts/asr-browser-test.mjs")
        .arg(std::env::var_os("ODDLY_CHROME").unwrap())
        .arg(page)
        .arg(mode)
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    timeout(
        Duration::from_secs(if mode == "local" { 165 } else { 55 }),
        async {
            tokio::select! {
                ready = changes.recv() => assert_eq!(ready, Some(true)),
                status = child.wait() => panic!("Chrome driver exited early: {status:?}"),
            }
            let plugin = builtin_plugins()
                .into_iter()
                .find(|p| p.manifest.id == "web-speech")
                .unwrap();
            let offline = Arc::new(PluginEngine::new(
                plugin.clone(),
                BTreeMap::from([("localOnly".into(), "true".into())]),
            ));
            let engine = Arc::new(PluginEngine::new(plugin, BTreeMap::new()));
            engine.test_connection().await.unwrap();
            let replay = |engine: Arc<PluginEngine>, samples: Vec<i16>| async move {
                let (tx, rx, _) = audio_channel();
                let feed = async {
                    let mut clock = tokio::time::interval(Duration::from_millis(20));
                    for frame in samples.chunks(320) {
                        clock.tick().await;
                        if !tx.send(frame.into()) {
                            break;
                        }
                    }
                    drop(tx);
                };
                tokio::join!(feed, engine.run(rx, Box::new(|_| {}))).1
            };
            if mode != "native" {
                if mode == "fixture" {
                    let err = replay(offline.clone(), vec![1; 320]).await.unwrap_err();
                    assert!(err.to_string().contains("下载 zh-CN 离线包"), "{err}");
                } else {
                    eprintln!("Chrome local probe: {:?}", offline.test_connection().await);
                }
                let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
                assert_eq!(
                    lines.next_line().await.unwrap().as_deref(),
                    Some("local ready")
                );
                assert!(
                    offline
                        .test_connection()
                        .await
                        .unwrap()
                        .detail
                        .contains("zh-CN")
                );
            }
            let mut native_result = None;
            if let Some(path) = local.or(online) {
                let mut wav = hound::WavReader::open(path).unwrap();
                assert_eq!((wav.spec().sample_rate, wav.spec().channels), (16000, 1));
                let e = if mode == "local" { offline } else { engine };
                native_result =
                    Some(replay(e, wav.samples::<i16>().map(Result::unwrap).collect()).await);
                println!("Chrome SpeechRecognition ({mode}): {native_result:?}");
            } else {
                let tone: Vec<i16> = (0..8000)
                    .map(|i| ((i as f32 * 0.17).sin() * 12000.) as i16)
                    .collect();
                let cancelled = tokio::spawn(replay(engine.clone(), tone.clone()));
                sleep(Duration::from_millis(250)).await;
                cancelled.abort();
                assert!(cancelled.await.unwrap_err().is_cancelled());
                for (expected, e) in [("track 2", engine), ("track 3", offline)] {
                    let result = replay(e, tone.clone()).await;
                    if result.is_err() {
                        eprintln!("{expected}: {result:?}; browser: {:?}", child.wait().await);
                    }
                    assert_eq!(result.unwrap(), expected);
                }
            }
            assert!(child.wait().await.unwrap().success());
            assert_eq!(changes.recv().await, Some(false));
            if let Some(result) = native_result {
                let text = result.unwrap();
                assert!(!text.trim().is_empty());
                if mode == "local" {
                    assert!(text.contains("天气") && text.contains("语音识别"), "{text}");
                }
            }
        },
    )
    .await
    .unwrap();
    browser::disconnect();
}
