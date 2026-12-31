use super::*;
use crate::timing::{Statistics, Summary};

struct DeliveryTest {
    ctl: Controller,
    ui: UnboundedReceiver<UiEvent>,
    receipts: UnboundedReceiver<Msg>,
    requests: UnboundedReceiver<PasteRequest>,
    stats: Statistics,
}

impl DeliveryTest {
    fn new() -> Self {
        let (mut ctl, ui) = make_test_controller(Settings::default());
        let (tx, receipts) = mpsc::unbounded_channel();
        ctl.tx = tx;
        let (stub, requests) = mpsc::unbounded_channel();
        ctl.paste_stub = Some(stub);
        let mut stats = Statistics::default();
        ctl.handle(Msg::SetTiming(stats.reset(true)));
        Self {
            ctl,
            ui,
            receipts,
            requests,
            stats,
        }
    }

    fn dictate(&mut self, text: &str) {
        let ctl = &mut self.ctl;
        let mut segs = Segments::default();
        let seg = segs.start();
        ctl.generation += 1;
        ctl.recorder_gen += 1;
        ctl.session = Session::Single(SingleSession {
            capture_lost: false,
            front: None,
            channel: "a".into(),
            draft: false,
            started_by_hold: true,
            typer: None,
            punctuation: StreamingPunctuation::default(),
            segs,
        });
        ctl.recording = true;
        ctl.start_timing(false);
        ctl.handle(Msg::RecLevel {
            recorder_gen: ctl.recorder_gen,
            level: 0.5,
        });
        ctl.handle(Msg::Partial {
            generation: ctl.generation,
            provider_id: "a".into(),
            seg,
            text: "预览".into(),
        });
        ctl.handle(Msg::Hot(HotEvent::Release));
        ctl.handle(Msg::Done {
            generation: ctl.generation,
            provider_id: "a".into(),
            seg,
            res: Ok(text.into()),
        });
        assert!(ctl.session.is_idle());
        assert!(ctl.trace.is_none());
    }

    fn end_pick(&mut self, rows: Vec<Row>) {
        let ctl = &mut self.ctl;
        seed_pick_session(ctl, rows, false);
        let Session::Pick(pick) = &mut ctl.session else {
            unreachable!()
        };
        pick.draft = false;
        ctl.recording = true;
        ctl.start_timing(false);
        ctl.end();
    }

    async fn request(&mut self, expected: &str) -> std::sync::mpsc::Sender<PasteOutcome> {
        let (text, reply) = tokio::time::timeout(Duration::from_secs(5), self.requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(text, expected);
        reply
    }

    async fn finish(&mut self) {
        self.ctl.last_delivery.take().unwrap().await.unwrap();
        assert!(self.requests.try_recv().is_err());
        while let Ok(msg) = self.receipts.try_recv() {
            self.ctl.handle(msg);
        }
        assert_eq!(self.ctl.pending_pastes, 0);
        while let Ok(event) = self.ui.try_recv() {
            if let UiEvent::Timing(sample) = event {
                self.stats.push(sample);
            }
        }
    }
}

#[tokio::test]
async fn timing_only_counts_successful_pastes_and_keeps_the_correct_history_status() {
    for (outcome, delivery) in [
        (PasteOutcome::Pasted, Delivery::Sent),
        (PasteOutcome::CopiedNoTarget, Delivery::Copied),
        (PasteOutcome::Failed, Delivery::Incomplete),
    ] {
        let mut test = DeliveryTest::new();
        test.dictate("单路定稿");
        let reply = test.request("单路定稿").await;
        assert!(test.ctl.history.is_empty());
        assert!(
            !std::iter::from_fn(|| test.ui.try_recv().ok())
                .any(|e| matches!(e, UiEvent::Timing(_)))
        );
        reply.send(outcome).unwrap();
        test.finish().await;
        assert_eq!(test.ctl.history.len(), 1);
        let item = test.ctl.history.get(0).unwrap();
        assert_eq!((item.text.as_str(), item.delivery), ("单路定稿", delivery));
        assert_eq!(
            test.ctl.sent_activity.snapshot().count(activity::today()),
            u32::from(delivery == Delivery::Sent)
        );
        let groups: Vec<_> = test.stats.groups().collect();
        if delivery != Delivery::Sent {
            assert!(groups.is_empty());
            continue;
        }
        let [(Route::Paste, group)] = groups.as_slice() else {
            panic!()
        };
        assert_eq!(group.len(), 1);
        let last = |i| Summary::for_metric(group, i).last.unwrap();
        assert!(last(0) <= last(1));
        assert_eq!(last(2) + last(3), last(4));
    }
}

#[tokio::test]
async fn activity_excludes_old_text_and_paused_history_and_can_be_cleared() {
    let (mut ctl, _) = make_test_controller(Settings::default());
    let today = activity::today();
    for (new_dictation, history_enabled, expected) in
        [(false, true, 0), (true, false, 0), (true, true, 1)]
    {
        ctl.cached_settings.history_enabled = history_enabled;
        ctl.handle(Msg::PasteFinished {
            history_epoch: ctl.history_epoch,
            new_dictation,
            text: "测试听写".into(),
            provider_id: "a".into(),
            outcome: PasteOutcome::Pasted,
        });
        assert_eq!(ctl.sent_activity.snapshot().count(today), expected);
    }
    ctl.handle(Msg::ClearHistory);
    assert!(ctl.sent_activity.snapshot().is_empty());
}

#[tokio::test]
async fn timing_queued_pastes_keep_their_own_route_preview_and_epoch() {
    for clear in [false, true] {
        let mut test = DeliveryTest::new();
        test.dictate("第一条");
        let first = test.request("第一条").await;
        if clear {
            test.ctl.handle(Msg::SetTiming(test.stats.reset(true)));
        }
        test.end_pick(vec![make_row("b", RowState::Final, "第二条")]);
        let ctl = &mut test.ctl;
        ctl.handle(Msg::PickChoose(ctl.pick_session_seq, 0));
        let queued = Instant::now();
        tokio::task::yield_now().await;
        assert_eq!(ctl.pending_pastes, 2);
        assert!(test.requests.try_recv().is_err());
        let blocked = queued.elapsed();
        first.send(PasteOutcome::Pasted).unwrap();
        test.request("第二条")
            .await
            .send(PasteOutcome::Pasted)
            .unwrap();
        test.finish().await;

        assert_eq!(test.ctl.history.len(), 2);
        assert_eq!(test.ctl.history.get(1).unwrap().text, "第一条");
        assert_eq!(test.ctl.history.get(0).unwrap().text, "第二条");
        let mut groups = test.stats.groups();
        if !clear {
            let (route, first) = groups.next().unwrap();
            assert_eq!((route, first.len()), (Route::Paste, 1));
            assert!(Summary::for_metric(first, 1).last.is_some());
        }
        let (route, second) = groups.next().unwrap();
        assert_eq!((route, second.len()), (Route::Manual, 1));
        assert!(Summary::for_metric(second, 1).last.is_none());
        assert!(Summary::for_metric(second, 3).last.unwrap() >= blocked);
        assert!(groups.next().is_none());
    }
}

#[tokio::test]
async fn timing_records_automatic_consensus_once_even_after_history_resend() {
    let mut test = DeliveryTest::new();
    test.ctl.cached_settings.jev.mode = JevMode::Local;
    let text = "明天上午十点评审。";
    test.end_pick(vec![
        make_row("a", RowState::Final, text),
        make_row("b", RowState::Final, text),
    ]);
    assert!(test.ctl.session.is_idle());
    test.request(text).await.send(PasteOutcome::Pasted).unwrap();
    test.finish().await;
    let id = test.ctl.history.get(0).unwrap().id;
    assert!(
        test.stats
            .groups()
            .map(|(route, samples)| (route, samples.len()))
            .eq([(Route::Automatic, 1)])
    );

    test.ctl.handle(Msg::SetTiming(test.stats.reset(true)));
    test.end_pick(vec![make_row("c", RowState::Listen, "")]);
    test.ctl.handle(Msg::PickKey(pf::Special::Tab));
    test.ctl
        .handle(Msg::PickHistory(test.ctl.pick_session_seq, id));
    test.request(text).await.send(PasteOutcome::Pasted).unwrap();
    test.finish().await;
    assert_eq!(test.ctl.history.len(), 2);
    assert!(test.stats.groups().next().is_none());
}
