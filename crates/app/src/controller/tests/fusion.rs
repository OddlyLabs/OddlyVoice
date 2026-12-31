use super::*;

fn setup(
    wait_for_all: bool,
) -> (
    Controller,
    UnboundedReceiver<Msg>,
    UnboundedReceiver<UiEvent>,
) {
    let settings = Settings {
        history_enabled: false,
        llm: oddly_core::llm::LlmConfig {
            enabled: true,
            wait_for_all,
            auto_insert: true,
            base_url: "http://127.0.0.1:1".into(),
            api_key: "fixture".into(),
            model: "fixture".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut ctl, ui) = make_test_controller(settings);
    let (tx, rx) = mpsc::unbounded_channel();
    ctl.tx = tx;
    let rows = ["a", "b", "c", "d", "e"].map(|id| make_row(id, RowState::Wait, ""));
    seed_pick_session(&mut ctl, rows.into(), false);
    (ctl, rx, ui)
}

async fn next(rx: &mut UnboundedReceiver<Msg>) -> Msg {
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn majority_starts_one_timer_and_late_result_cannot_redeliver() {
    let (mut ctl, mut rx, mut ui) = setup(false);
    for id in ["a", "b"] {
        ctl.done(id, 0, Ok("开会".into()));
    }
    assert!(matches!(&ctl.session, Session::Pick(p) if !p.post_wait_scheduled));
    for id in ["c", "d"] {
        ctl.done(id, 0, Ok("开会".into()));
    }
    assert!(
        matches!(&ctl.session, Session::Pick(p) if !p.llm_started && p.post_process_tasks.len() == 1)
    );
    ctl.handle(next(&mut rx).await);
    assert!(matches!(&ctl.session, Session::Pick(p) if p.llm_started && p.any_pending()));
    ctl.done("e", 0, Ok("迟到".into()));
    ctl.handle(next(&mut rx).await);
    assert!(ctl.session.is_idle());
    let delivered = std::iter::from_fn(|| ui.try_recv().ok())
        .filter_map(|event| match event {
            UiEvent::DraftText { text, .. } => Some(text),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(delivered, ["开会"]);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn fixed_source_count_starts_immediately_once_and_only_counts_valid_finals() {
    for required in [2, 3] {
        let (mut ctl, mut rx, _ui) = setup(false);
        ctl.cached_settings.llm.wait_sources = required;
        ctl.done("e", 0, Err("无结果".into()));
        for (index, id) in ["a", "b", "c", "d"].into_iter().enumerate() {
            ctl.done(id, 0, Ok("开会".into()));
            let Session::Pick(p) = &ctl.session else {
                panic!()
            };
            assert_eq!(p.llm_started, index + 1 >= required);
            assert!(!p.post_wait_scheduled);
            assert_eq!(p.post_process_tasks.len(), usize::from(p.llm_started));
        }
        ctl.handle(next(&mut rx).await);
        assert!(ctl.session.is_idle());
    }
}

#[tokio::test]
async fn fixed_source_count_handles_early_streams_and_insufficient_results() {
    for required in [2, 6] {
        let (mut ctl, mut rx, _ui) = setup(false);
        ctl.cached_settings.llm.wait_sources = required;
        ctl.recording = true;
        for id in ["a", "b"] {
            ctl.done(id, 0, Ok("开会".into()));
        }
        assert!(matches!(&ctl.session, Session::Pick(p) if !p.llm_started));
        ctl.end();
        assert!(matches!(&ctl.session, Session::Pick(p) if p.llm_started == (required == 2)));
        if required == 6 {
            for id in ["c", "d", "e"] {
                ctl.done(id, 0, Err("无结果".into()));
            }
        }
        ctl.handle(next(&mut rx).await);
        assert!(ctl.session.is_idle());
    }
}

#[tokio::test]
async fn partial_fusion_never_uses_an_isolated_result_or_a_minority() {
    let (mut ctl, _rx, _ui) = setup(false);
    ctl.done("a", 0, Ok("唯一结果".into()));
    ctl.done("b", 0, Err("无结果".into()));
    ctl.maybe_trigger_post_process(true);
    assert!(matches!(&ctl.session, Session::Pick(p) if !p.llm_started && !p.post_wait_scheduled));
    ctl.done("c", 0, Ok("第二条".into()));
    ctl.maybe_trigger_post_process(true);
    assert!(matches!(&ctl.session, Session::Pick(p) if !p.llm_started && !p.post_wait_scheduled));
    ctl.done("d", 0, Err("无结果".into()));
    assert!(matches!(&ctl.session, Session::Pick(p) if !p.llm_started && p.post_wait_scheduled));
}

#[tokio::test]
async fn all_mode_and_explicit_lock_do_not_race_slow_channel() {
    for all in [true, false] {
        let (mut ctl, _rx, _ui) = setup(all);
        for id in ["a", "b", "c", "d"] {
            ctl.done(id, 0, Ok("开会".into()));
        }
        assert!(matches!(&ctl.session, Session::Pick(p) if p.post_wait_scheduled != all));
        if !all {
            ctl.choose(4);
        }
        ctl.handle(Msg::PostWaitExpired {
            generation: ctl.generation,
            post_gen: 0,
        });
        assert!(matches!(&ctl.session, Session::Pick(p) if !p.llm_started));
        ctl.done("e", 0, Ok("开会".into()));
        if all {
            assert!(matches!(&ctl.session, Session::Pick(p) if p.llm_started));
        } else {
            assert!(ctl.session.is_idle());
        }
    }
}

#[tokio::test]
async fn retry_uses_current_rows_once_and_rejects_stale_callbacks() {
    let (mut ctl, mut rx, mut ui) = setup(false);
    for id in ["a", "b", "c"] {
        ctl.done(id, 0, Ok("开会".into()));
    }
    ctl.on_llm_done(0, Err("临时故障".into()));
    assert!(
        std::iter::from_fn(|| ui.try_recv().ok())
            .any(|e| matches!(e, UiEvent::Pick(p) if p.can_retry_llm))
    );
    let session = ctl.pick_session_seq;
    ctl.handle(Msg::PickRetryLlm(session - 1));
    assert!(matches!(&ctl.session, Session::Pick(p) if p.post_process_gen == 0));
    ctl.handle(Msg::PickRetryLlm(session));
    ctl.handle(Msg::PickRetryLlm(session));
    ctl.on_llm_done(0, Err("旧请求".into()));
    assert!(
        matches!(&ctl.session, Session::Pick(p) if p.post_process_gen == 1 && p.post_process_tasks.len() == 1 && p.finalized.as_ref().unwrap().state == FinalizedState::Busy)
    );
    let result = next(&mut rx).await;
    ctl.cancel();
    ctl.handle(result);
    assert!(ctl.session.is_idle());
}

#[tokio::test]
async fn fusion_timing_replays_five_channels() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for all in [false, true] {
        let (mut ctl, mut rx, mut ui) = setup(all);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        ctl.cached_settings.llm.base_url = format!("http://{}", listener.local_addr().unwrap());
        ctl.cached_settings.llm.stream = false;
        let started = tokio::time::Instant::now();
        for (id, ms) in [("a", 120), ("b", 220), ("c", 270), ("d", 270), ("e", 2200)] {
            if !all && id == "e" {
                break;
            }
            tokio::time::sleep_until(started + Duration::from_millis(ms)).await;
            ctl.done(id, 0, Ok(format!("候选{id}")));
        }
        if !all {
            ctl.handle(next(&mut rx).await);
        }
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut request = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                assert!(stream.read_buf(&mut request).await.unwrap() > 0);
                if let Some(i) = request.windows(4).position(|s| s == b"\r\n\r\n")
                    && serde_json::from_slice::<serde_json::Value>(&request[i + 4..]).is_ok()
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
        let received = started.elapsed();
        let request = String::from_utf8(request).unwrap();
        assert!(request.contains("候选d"));
        assert_eq!(request.contains("候选e"), all);
        let body = r#"{"choices":[{"message":{"content":"定稿"}}]}"#;
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        ctl.handle(next(&mut rx).await);
        assert!(ctl.session.is_idle());
        assert!(
            std::iter::from_fn(|| ui.try_recv().ok())
                .any(|event| matches!(event, UiEvent::DraftText { text, .. } if text == "定稿"))
        );
        eprintln!(
            "wait_for_all={all} request={received:?} draft={:?}",
            started.elapsed()
        );
    }
}
