// Modified by OddlyLabs in 2026. See THIRD_PARTY_NOTICES.md for upstream provenance.
//! 核心会话编排：强类型 `Session` 状态机（Idle / Single / Pick / Compare）
//! 快捷键 → 异步录音（零拷贝多路扇出、音量压低、提示音） → 识别 → LLM 融合定稿 / Jev 优选 → 标点处理与安全上屏 → 历史记录
mod models;
mod pick;
mod post_process;
mod punctuation;
mod session;

pub use models::{
    CompareModel, FinalizedRow, FinalizedState, HoverTarget, HudKind, HudModel, JevStatus, Msg,
    PickHistoryView, PickModel, Row, RowState, UiEvent,
};

use crate::activity::{self, SentActivityStore};
use crate::diagnostics::{Event, record};
use crate::history::{Delivery, HistoryStore};
use crate::hotkey::{Config as HotConfig, HotEvent, Shared as HotShared};
use crate::settings::{
    MULTI_CHANNEL, PickMode, PunctuationMode, Settings, find_plugin, provider_icon,
    provider_needs_login, provider_short, provider_title,
};
use crate::sound;
use crate::timing::{Route, Trace};
use futures_util::FutureExt;
use oddly_core::Engine;
use oddly_core::audio::Recorder;
use oddly_core::llm::CandidateInput;
use oddly_core::plugin::{InstalledPlugin, PluginAudio, PluginEngine, SharedWav};
use oddly_core::util::strip_punctuation;
use oddly_platform::{self as pf, PasteOutcome, Typer};
use punctuation::{StreamingPunctuation, adapt_to_context, trim_sentence_end};
use session::{CompareSession, PickSession, Segments, Session, SingleSession};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;

/// 热备空闲时常驻环形缓冲帧数（10 × 20ms = 200ms），兼顾起音兜底与不混入过早环境声
const STANDBY_IDLE_FRAMES: usize = 10;
/// 按下修饰键等待长按阈值期间的缓冲上限（28 × 20ms = 560ms），完整覆盖按下前 200ms + 阈值等待窗
const STANDBY_HOLD_FRAMES: usize = 28;
/// 热备流健康检测超时（兼容系统休眠唤醒后 WASAPI 回调静默假死）
const RECORDER_HEALTH_TIMEOUT: Duration = Duration::from_millis(1800);
/// 非热备模式下按键临时预采的安全超时，防止异常丢失抬键导致久占麦克风
const SPECULATIVE_TTL: Duration = Duration::from_secs(2);
/// 热备打开失败后的重试退避间隔，避免无麦克风环境高频空转
const STANDBY_RETRY_BACKOFF: Duration = Duration::from_secs(6);

struct StandbyRecorder {
    mic_setting: String,
    recorder: Recorder,
}

enum SpeculativeCapture {
    Starting {
        token: u64,
        mic_setting: String,
    },
    Ready {
        token: u64,
        mic_setting: String,
        recorder: Recorder,
    },
}

struct PendingAttach {
    generation: u64,
    recorder_gen: u64,
    is_resume: bool,
    speculative_token: u64,
    audio_tx: oddly_core::AudioSender,
}

struct PendingDraft {
    text: String,
    provider: String,
    record: bool,
}

#[cfg(test)]
type PasteRequest = (String, std::sync::mpsc::Sender<PasteOutcome>);

pub struct Controller {
    settings: Arc<RwLock<Settings>>,
    settings_rev: Arc<AtomicU64>,
    last_settings_rev: u64,
    cached_settings: Settings,
    hk: Arc<HotShared>,
    tx: UnboundedSender<Msg>,
    ui_tx: UnboundedSender<UiEvent>,
    plugins: Vec<InstalledPlugin>,
    history: HistoryStore,
    sent_activity: SentActivityStore,
    recorder: Option<Recorder>,
    standby: Option<StandbyRecorder>,
    standby_token: u64,
    standby_starting: bool,
    standby_skipped_bt: bool,
    standby_retry_after: Option<Instant>,
    speculative: Option<SpeculativeCapture>,
    speculative_token: u64,
    pending_attach: Option<PendingAttach>,
    meter: Option<Recorder>,
    meter_enabled: bool,
    meter_token: u64,
    meter_starting: bool,
    meter_retry_after: Option<Instant>,
    tasks: Vec<JoinHandle<()>>,
    generation: u64,
    recorder_gen: u64,
    pick_session_seq: u64,
    history_epoch: u64,
    draft_seq: u64,
    pending_drafts: std::collections::HashMap<u64, PendingDraft>,
    last_delivery: Option<JoinHandle<()>>,
    #[cfg(test)]
    paste_stub: Option<UnboundedSender<PasteRequest>>,
    pending_pastes: usize,
    restarting: bool,
    timeout_token: u64,
    hud_token: u64,
    partial_dirty: bool,
    session: Session,
    recording: bool,
    auto_stop: bool,
    volume_ducked: bool,
    timing_epoch: Option<u64>,
    trace: Option<Trace>,
    silence_clock: SilenceClock,
    last_multi_candidates: Arc<RwLock<Vec<CandidateInput>>>,
}

#[allow(clippy::too_many_arguments)]
pub fn spawn(
    settings: Arc<RwLock<Settings>>,
    settings_rev: Arc<AtomicU64>,
    plugins: Vec<InstalledPlugin>,
    hk: Arc<HotShared>,
    tx: UnboundedSender<Msg>,
    rx: UnboundedReceiver<Msg>,
    ui_tx: UnboundedSender<UiEvent>,
    last_multi_candidates: Arc<RwLock<Vec<CandidateInput>>>,
) {
    let mut ctl = Controller::new(
        settings,
        settings_rev,
        plugins,
        hk,
        tx,
        ui_tx,
        last_multi_candidates,
    );
    let path = oddly_core::util::data_file("sent-activity.json");
    ctl.sent_activity = SentActivityStore::open(path);
    ctl.emit_sent_activity();
    tokio::spawn(ctl.supervise(rx));
}

fn drop_recorder_async(rec: Recorder) {
    let mut rec = rec;
    tokio::task::spawn_blocking(move || {
        rec.stop();
        drop(rec);
    });
}

/// Time since opening the input, or since the last voiced sample once speech begins.
struct SilenceClock {
    reference: Instant,
    started: bool,
}
impl SilenceClock {
    fn new(now: Instant) -> Self {
        Self {
            reference: now,
            started: false,
        }
    }
    fn update(&mut self, level: f32, now: Instant) {
        if level.is_finite() && level > 0.3 {
            self.reference = now;
            self.started = true;
        }
    }
    fn expired(&self, now: Instant, quiet_secs: impl FnOnce() -> f64) -> bool {
        let timeout = if self.started { quiet_secs() } else { 8.0 };
        now.saturating_duration_since(self.reference).as_secs_f64() > timeout
    }
}

impl Controller {
    #[allow(clippy::too_many_arguments)]
    fn new(
        settings: Arc<RwLock<Settings>>,
        settings_rev: Arc<AtomicU64>,
        plugins: Vec<InstalledPlugin>,
        hk: Arc<HotShared>,
        tx: UnboundedSender<Msg>,
        ui_tx: UnboundedSender<UiEvent>,
        last_multi_candidates: Arc<RwLock<Vec<CandidateInput>>>,
    ) -> Self {
        let cached_settings = settings.read().unwrap_or_else(|e| e.into_inner()).clone();
        let last_settings_rev = settings_rev.load(Ordering::Acquire);
        Self {
            settings,
            settings_rev,
            last_settings_rev,
            cached_settings,
            hk,
            tx,
            ui_tx,
            plugins,
            history: HistoryStore::default(),
            sent_activity: SentActivityStore::default(),
            recorder: None,
            standby: None,
            standby_token: 0,
            standby_starting: false,
            standby_skipped_bt: false,
            standby_retry_after: None,
            speculative: None,
            speculative_token: 0,
            pending_attach: None,
            meter: None,
            meter_enabled: false,
            meter_token: 0,
            meter_starting: false,
            meter_retry_after: None,
            tasks: Vec::new(),
            generation: 0,
            recorder_gen: 0,
            pick_session_seq: 0,
            history_epoch: 0,
            draft_seq: 0,
            pending_drafts: Default::default(),
            last_delivery: None,
            #[cfg(test)]
            paste_stub: None,
            pending_pastes: 0,
            restarting: false,
            timeout_token: 0,
            hud_token: 0,
            partial_dirty: false,
            session: Session::Idle,
            recording: false,
            auto_stop: false,
            volume_ducked: false,
            timing_epoch: None,
            trace: None,
            silence_clock: SilenceClock::new(Instant::now()),
            last_multi_candidates,
        }
    }

    // The supervisor retains the channel and counters, so callbacks from the
    // failed session cannot acquire the identity of the next recording.
    async fn supervise(mut self, mut rx: UnboundedReceiver<Msg>) {
        for attempt in 0..=1 {
            if std::panic::AssertUnwindSafe(self.run(&mut rx))
                .catch_unwind()
                .await
                .is_ok()
            {
                return;
            }
            self.reset_runtime();
            self.emit_pick_hidden(self.pick_session_seq);
            let _ = self.ui_tx.send(UiEvent::Compare(CompareModel::default()));
            let _ = self.ui_tx.send(UiEvent::DraftActive(false));
            let _ = self.ui_tx.send(UiEvent::Level(0.0));
            if attempt == 0 {
                record(Event::ControllerRecovered);
                self.cached_settings = self
                    .settings
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                self.hud_error("本次听写已中断，服务已恢复，请重新录音");
            } else {
                record(Event::ControllerStopped);
                self.hk.paused.store(true, Ordering::Release);
                let _ = self.ui_tx.send(UiEvent::ControllerStopped);
                self.hud_error("听写服务已暂停，请重启 OddlyVoice");
                return;
            }
        }
    }

    async fn run(&mut self, rx: &mut UnboundedReceiver<Msg>) {
        // 启动时异步预热当前启用渠道的持久型运行时（keepAlive 常驻子进程 / HTTP 连接池）与非蓝牙麦克风热备
        self.prewarm_persistent();
        self.refresh_standby();
        let mut retry = tokio::time::interval(Duration::from_secs(2));
        let mut silence_tick = tokio::time::interval(Duration::from_millis(250));
        let mut partial_tick = tokio::time::interval(Duration::from_millis(16));
        partial_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                message = rx.recv() => {
                    let Some(event) = message else { break };
                    let was_idle = self.session.is_idle();
                    let was_draft = self.session.is_draft();
                    self.handle(event);
                    let now_idle = self.session.is_idle();
                    if was_draft && !self.session.is_draft() {
                        let _ = self.ui_tx.send(UiEvent::DraftActive(false));
                    }
                    if !was_idle && now_idle {
                        self.meter_retry_after = None;
                        self.refresh_meter();
                        self.refresh_standby();
                    }
                }
                _ = partial_tick.tick(), if self.partial_dirty => self.flush_partial(),
                _ = retry.tick() => {
                    self.poll_meter_health();
                    self.refresh_standby();
                }
                _ = silence_tick.tick() => {
                    // 即使麦克风设备卡顿停止推送电平回调，仍能按静音上限自动停录
                    if self.recording && self.recorder.as_ref().is_some_and(|r| !r.is_healthy(RECORDER_HEALTH_TIMEOUT)) {
                        self.on_capture_lost();
                    } else if self.recording && self.auto_stop {
                        self.check_silence_deadline();
                    }
                }
            }
        }
    }

    #[inline]
    pub(super) fn settings(&self) -> &Settings {
        &self.cached_settings
    }

    pub(super) fn sync_picking_hook(&self) {
        let (picking, outside) = match &self.session {
            Session::Pick(pick) => (
                pick.expanded,
                !self.recording && self.settings().pick_click_outside_close,
            ),
            _ => (false, false),
        };
        self.hk.picking.store(picking, Ordering::Release);
        self.hk.set_pick_outside_dismiss(outside);
    }

    pub(super) fn save_settings_mut(&mut self, f: impl FnOnce(&mut Settings)) {
        let (s, rev) = {
            let mut g = self.settings.write().unwrap_or_else(|e| e.into_inner());
            f(&mut g);
            g.sanitize_with_plugins(&self.plugins);
            let rev = self.settings_rev.fetch_add(1, Ordering::AcqRel) + 1;
            g.save(rev, &self.ui_tx);
            (g.clone(), rev)
        };
        // 锁内按版本排队保存，释放写锁后再广播
        self.last_settings_rev = rev;
        self.cached_settings = s.clone();
        let _ = self.ui_tx.send(UiEvent::SettingsChanged {
            rev,
            settings: Box::new(s),
        });
    }

    fn play_sound(&self, which: &str) {
        let s = self.settings();
        if !s.sound_enabled {
            return;
        }
        let id = match which {
            "start" => &s.sound_start,
            "processing" => &s.sound_processing,
            "error" => &s.sound_error,
            _ => return,
        };
        sound::play(id);
    }

    pub(super) fn prepare_output_text(&self, text: &str) -> String {
        if self.settings().strip_punctuation {
            strip_punctuation(text)
        } else {
            text.to_string()
        }
    }

    fn send_draft(&mut self, text: &str, provider: &str) {
        self.draft_seq = self.draft_seq.wrapping_add(1);
        let id = self.draft_seq;
        let record = self.settings().history_enabled && self.settings().history_limit > 0;
        self.pending_drafts.insert(
            id,
            PendingDraft {
                text: text.into(),
                provider: provider.into(),
                record,
            },
        );
        if self
            .ui_tx
            .send(UiEvent::DraftText {
                id,
                text: text.into(),
            })
            .is_err()
        {
            self.finish_draft(id, false);
        }
    }

    fn finish_draft(&mut self, id: u64, inserted: bool) {
        let Some(pending) = self.pending_drafts.remove(&id) else {
            return;
        };
        if pending.record && self.settings().history_enabled && self.settings().history_limit > 0 {
            let delivery = if inserted {
                Delivery::Draft
            } else {
                Delivery::Incomplete
            };
            self.record_history(&pending.text, &pending.provider, delivery);
            if !inserted {
                self.hud_info("草稿插入失败，可从听写历史取回", &pending.provider, 3000);
            }
        } else if !inserted {
            let _ = self.ui_tx.send(UiEvent::RecoverDraft(pending.text));
            self.hud_info("草稿插入失败，请在草稿页取回文字", &pending.provider, 3000);
        }
    }

    fn keep_undelivered(&mut self, text: &str, provider_id: &str) -> &'static str {
        if self.settings().history_enabled && self.settings().history_limit > 0 {
            self.record_history(text, provider_id, Delivery::Incomplete);
            "输入中断，已有文字保存在听写历史中"
        } else {
            self.send_draft(text, provider_id);
            "输入中断，请在听写草稿查看已有文字"
        }
    }

    fn remember_candidates(&self) {
        if self.settings().history_enabled && self.settings().history_limit > 0 {
            let candidates = self.collect_pick_candidates();
            if !candidates.is_empty() {
                *self
                    .last_multi_candidates
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = candidates;
            }
        }
    }

    fn record_history(&mut self, text: &str, provider_id: &str, delivery: Delivery) {
        let enabled = self.settings().history_enabled;
        let limit = self.settings().history_limit;
        if !enabled || text.trim().is_empty() {
            return;
        }
        let name = provider_short(&self.plugins, provider_id);
        let icon = provider_icon(&self.plugins, provider_id);
        self.history.push(
            text.to_string(),
            provider_id.to_string(),
            name,
            icon,
            delivery,
            limit,
        );
        let _ = self.ui_tx.send(UiEvent::History(self.history.snapshot()));
    }

    fn record_sent_activity(&mut self, text: &str) {
        if self.settings().history_enabled && !text.trim().is_empty() {
            if self.sent_activity.record(activity::today()).is_err() {
                record(Event::SaveFailed);
            }
            self.emit_sent_activity();
        }
    }

    fn emit_sent_activity(&self) {
        let _ = self
            .ui_tx
            .send(UiEvent::SentActivity(self.sent_activity.snapshot()));
    }

    fn handle(&mut self, m: Msg) {
        match m {
            #[cfg(test)]
            Msg::SimulatedFailure => panic!("controller test"),
            Msg::SetTiming(epoch) => {
                self.timing_epoch = epoch;
                self.trace = None;
            }
            Msg::CheckRestart { rev, mut result } => {
                if result.is_ok()
                    && (!self.session.is_idle()
                        || self.pending_attach.is_some()
                        || self.speculative.is_some()
                        || self.pending_pastes > 0
                        || !self.pending_drafts.is_empty())
                {
                    result = Err("听写或文字交付尚未结束，请稍后重试".into());
                }
                self.restarting = result.is_ok();
                let _ = self.ui_tx.send(UiEvent::RestartChecked { rev, result });
            }
            Msg::CancelRestart => self.restarting = false,
            Msg::Hot(_) | Msg::DraftToggle | Msg::CompareToggle if self.restarting => {}
            Msg::Hot(e) => self.hot(e),
            Msg::DraftToggle if self.session.is_idle() => {
                let silence_stop = self.settings().silence_stop;
                self.begin(silence_stop, false, true);
                let active = self.session.is_draft();
                let _ = self.ui_tx.send(UiEvent::DraftActive(active));
            }
            Msg::DraftToggle if self.session.is_draft() => self.end(),
            Msg::DraftCancel if self.session.is_draft() => self.abort(None),
            Msg::RecLevel {
                recorder_gen,
                level,
            } if self.recording && recorder_gen == self.recorder_gen => {
                if let Some(trace) = &mut self.trace {
                    trace.level();
                }
                let _ = self.ui_tx.send(UiEvent::Level(level));
                self.check_silence(level);
            }
            Msg::MeterLevel(v) if self.session.is_idle() && self.meter_enabled => {
                let _ = self.ui_tx.send(UiEvent::Level(v));
            }
            Msg::Partial {
                generation,
                provider_id,
                seg,
                text,
            } if generation == self.generation => self.partial(&provider_id, seg, text),
            Msg::Done {
                generation,
                provider_id,
                seg,
                res,
            } if generation == self.generation => self.done(&provider_id, seg, res),
            Msg::Timeout { token } if token == self.timeout_token && !self.session.is_idle() => {
                self.on_timeout();
            }
            Msg::PostWaitExpired {
                generation,
                post_gen,
            } if generation == self.generation => {
                let matches = matches!(
                    &self.session,
                    Session::Pick(pick) if pick.post_process_gen == post_gen && !pick.choose_pending
                );
                if matches {
                    self.maybe_trigger_post_process(true);
                }
            }
            Msg::LlmDelta {
                generation,
                post_gen,
                text,
            } if generation == self.generation => {
                let mut updated = false;
                if let Session::Pick(pick) = &mut self.session
                    && pick.post_process_gen == post_gen
                    && let Some(f) = pick.finalized.as_mut()
                    && f.state == FinalizedState::Busy
                {
                    f.text = text;
                    updated = true;
                }
                if updated {
                    self.emit_pick(None);
                }
            }
            Msg::LlmDone {
                generation,
                post_gen,
                res,
            } if generation == self.generation => {
                self.on_llm_done(post_gen, res);
            }
            Msg::JevDone {
                generation,
                post_gen,
                res,
                cand_rows,
                fallback_row,
            } if generation == self.generation => {
                self.on_jev_done(post_gen, res, cand_rows, fallback_row);
            }
            Msg::PickExpand(exp) => {
                if let Session::Pick(pick) = &mut self.session {
                    pick.expanded = exp;
                    self.sync_picking_hook();
                    self.emit_pick(None);
                }
            }
            Msg::PickChoose(session, i)
                if matches!(&self.session, Session::Pick(p)
                if p.session_id == session && !p.history_open) =>
            {
                self.choose(i)
            }
            Msg::PickChooseFinal(session)
                if matches!(&self.session, Session::Pick(p)
                if p.session_id == session && !p.history_open) =>
            {
                self.choose_final(Route::Manual)
            }
            Msg::PickRetryLlm(session) => self.retry_llm(session),
            Msg::PickHistory(session, id)
                if matches!(&self.session, Session::Pick(p)
                if p.session_id == session && p.history_open) =>
            {
                if let Some(i) = self
                    .history
                    .snapshot()
                    .iter()
                    .position(|item| item.id == id)
                {
                    self.choose_history_item(i);
                }
            }
            Msg::PickHoverEnter(session_id, target) => {
                let mut changed = false;
                if let Session::Pick(pick) = &mut self.session
                    && pick.session_id == session_id
                    && pick.hovered_target != Some(target)
                {
                    pick.hovered_target = Some(target);
                    if pick.hover_release && self.recording && !pick.history_open {
                        match target {
                            HoverTarget::Row(i) if i < pick.rows.len() => {
                                pick.sel_final = false;
                                pick.sel = i;
                                pick.user_picked = true;
                            }
                            HoverTarget::Final => {
                                pick.sel_final = true;
                                pick.user_picked = true;
                            }
                            _ => {}
                        }
                    }
                    changed = true;
                }
                if changed {
                    self.emit_pick(None);
                }
            }
            Msg::PickHoverLeave(session_id, target) => {
                let mut changed = false;
                if let Session::Pick(pick) = &mut self.session
                    && pick.session_id == session_id
                    && pick.hovered_target == Some(target)
                {
                    pick.hovered_target = None;
                    changed = true;
                }
                if changed {
                    self.emit_pick(None);
                }
            }
            Msg::PickKey(k) if matches!(self.session, Session::Pick(_)) => self.pick_key(k),
            Msg::Pause => {
                self.abort(None);
                self.pending_attach = None;
                self.cancel_speculative();
                self.stop_standby();
            }
            Msg::Unpause => {
                self.standby_skipped_bt = false;
                self.standby_retry_after = None;
                self.refresh_standby();
            }
            Msg::CompareToggle => match &self.session {
                Session::Compare(_) if self.recording => self.end(),
                Session::Idle => {
                    let ids: Vec<String> =
                        self.plugins.iter().map(|p| p.manifest.id.clone()).collect();
                    self.begin_multi(true, ids, false, false, false);
                }
                _ => {}
            },
            Msg::CompareStop if matches!(self.session, Session::Compare(_)) => self.abort(None),
            Msg::Meter(on) => {
                self.meter_enabled = on;
                self.meter_retry_after = None;
                let _ = self.ui_tx.send(UiEvent::MeterError(None));
                if on {
                    self.stop_standby();
                }
                self.refresh_meter();
                if !on {
                    self.refresh_standby();
                }
            }
            Msg::RefreshMeter => {
                self.meter_retry_after = None;
                let _ = self.ui_tx.send(UiEvent::MeterError(None));
                self.refresh_meter();
            }
            Msg::MeterStarted { token, res } => {
                if token != self.meter_token {
                    if let Ok(r) = res {
                        drop_recorder_async(r);
                    }
                    return;
                }
                self.meter_starting = false;
                if !self.meter_enabled || !self.session.is_idle() {
                    if let Ok(r) = res {
                        drop_recorder_async(r);
                    }
                    return;
                }
                match res {
                    Ok(recorder) => {
                        self.meter_retry_after = None;
                        if let Some(old) = self.meter.take() {
                            drop_recorder_async(old);
                        }
                        self.meter = Some(recorder);
                        let _ = self.ui_tx.send(UiEvent::MeterError(None));
                    }
                    Err(err) => {
                        self.meter_retry_after = Some(Instant::now() + STANDBY_RETRY_BACKOFF);
                        let _ = self.ui_tx.send(UiEvent::Level(0.0));
                        let _ = self.ui_tx.send(UiEvent::MeterError(Some(err)));
                    }
                }
            }
            Msg::MicrophonesChanged(mics) => {
                let _ = self.ui_tx.send(UiEvent::Microphones(mics.clone()));
                self.meter_retry_after = None;
                self.refresh_meter();
                self.standby_skipped_bt = false;
                self.standby_retry_after = None;
                let configured = self.settings().mic.clone();
                let keep_existing = !configured.is_empty()
                    && mics.iter().any(|m| m == &configured)
                    && self.standby.as_ref().is_some_and(|sb| {
                        sb.mic_setting == configured
                            && sb.recorder.is_healthy(RECORDER_HEALTH_TIMEOUT)
                    });
                if !keep_existing {
                    self.stop_standby();
                    self.refresh_standby();
                }
            }
            Msg::DraftFinished { id, inserted } => self.finish_draft(id, inserted),
            Msg::ClearHistory => {
                self.pending_drafts.clear();
                let _ = self.ui_tx.send(UiEvent::ClearRecovery);
                self.history_epoch = self.history_epoch.wrapping_add(1);
                self.history.clear();
                if self.sent_activity.clear().is_err() {
                    record(Event::SaveFailed);
                }
                self.emit_sent_activity();
                self.last_multi_candidates
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                if let Session::Pick(pick) = &mut self.session {
                    pick.history_sel = 0;
                    self.emit_pick(None);
                }
                let _ = self.ui_tx.send(UiEvent::History(self.history.snapshot()));
            }
            Msg::HistoryLimitChanged => {
                let limit = self.settings().history_limit;
                self.history.truncate(limit);
                let _ = self.ui_tx.send(UiEvent::History(self.history.snapshot()));
            }
            Msg::SettingsUpdated { rev, settings } => {
                if rev < self.last_settings_rev {
                    return;
                }
                self.last_settings_rev = rev;
                let s = *settings;
                let channels_changed = self.cached_settings.channel != s.channel
                    || self.cached_settings.multi != s.multi
                    || self.cached_settings.plugin_configs != s.plugin_configs;
                let audio_changed = self.cached_settings.mic != s.mic
                    || self.cached_settings.mic_preroll != s.mic_preroll;
                self.cached_settings = s.clone();
                self.history.truncate(s.history_limit);
                self.hk.sync_config(HotConfig::from_settings(&s));
                self.sync_picking_hook();
                if channels_changed {
                    self.prewarm_persistent();
                }
                if audio_changed {
                    self.standby_skipped_bt = false;
                    self.standby_retry_after = None;
                    self.stop_standby();
                    self.refresh_standby();
                }
            }
            Msg::PluginsUpdated(plugins) => {
                self.plugins = plugins;
                self.prewarm_persistent();
            }
            Msg::HudAutoHide { token } if token == self.hud_token => {
                let ch = self.settings().channel.clone();
                self.emit_hud(HudKind::Hidden, "", &ch);
            }
            Msg::RecorderStarted {
                generation,
                recorder_gen,
                is_resume,
                res,
            } => {
                self.finish_recorder_start(generation, recorder_gen, is_resume, res, None);
            }
            Msg::StandbyStarted {
                token,
                mic_setting,
                res,
            } => {
                self.on_standby_started(token, mic_setting, res);
            }
            Msg::SpeculativeStarted {
                token,
                mic_setting,
                res,
            } => {
                self.on_speculative_started(token, mic_setting, res);
            }
            Msg::SpeculativeTimeout { token } => {
                if self
                    .pending_attach
                    .as_ref()
                    .is_some_and(|p| p.speculative_token == token)
                {
                    return;
                }
                let matches_token = matches!(
                    &self.speculative,
                    Some(SpeculativeCapture::Starting { token: t, .. })
                        | Some(SpeculativeCapture::Ready { token: t, .. })
                        if *t == token
                );
                if matches_token {
                    self.cancel_speculative();
                }
            }
            Msg::PickCaretReady { generation, caret } if generation == self.generation => {
                let mut changed = false;
                if let Session::Pick(pick) = &mut self.session
                    && pick.caret.is_none()
                {
                    pick.caret = Some(caret);
                    changed = true;
                }
                if changed {
                    self.emit_pick(None);
                }
            }
            Msg::PasteFinished {
                history_epoch,
                new_dictation,
                text,
                provider_id,
                outcome,
            } => {
                self.pending_pastes = self.pending_pastes.saturating_sub(1);
                if history_epoch != self.history_epoch {
                    return;
                }
                match outcome {
                    PasteOutcome::Pasted => {
                        self.record_history(&text, &provider_id, Delivery::Sent);
                        if new_dictation {
                            self.record_sent_activity(&text);
                        }
                    }
                    PasteOutcome::Failed => {
                        let msg = self.keep_undelivered(&text, &provider_id);
                        self.hud_info(msg, &provider_id, 3000);
                    }
                    PasteOutcome::CopiedNoTarget => {
                        self.record_history(&text, &provider_id, Delivery::Copied);
                        self.hud_info("没有可输入的位置，文字已复制到剪贴板", &provider_id, 2400);
                    }
                }
            }
            _ => {}
        }
    }

    fn poll_meter_health(&mut self) {
        if !self.meter_enabled || !self.session.is_idle() {
            return;
        }
        if self
            .meter
            .as_ref()
            .is_some_and(|m| !m.is_healthy(RECORDER_HEALTH_TIMEOUT))
        {
            if let Some(dead) = self.meter.take() {
                drop_recorder_async(dead);
            }
            self.meter_retry_after = None;
            let _ = self.ui_tx.send(UiEvent::Level(0.0));
            let _ = self.ui_tx.send(UiEvent::MeterError(Some(
                "麦克风连接中断，正在尝试重新连接…".into(),
            )));
            self.refresh_meter();
        } else if self.meter.is_none()
            && !self.meter_starting
            && self
                .meter_retry_after
                .is_none_or(|deadline| Instant::now() >= deadline)
        {
            self.refresh_meter();
        }
    }

    fn refresh_meter(&mut self) {
        if !self.session.is_idle() {
            return;
        }
        self.meter_token = self.meter_token.wrapping_add(1);
        self.meter_starting = false;
        if let Some(old) = self.meter.take() {
            drop_recorder_async(old);
        }
        let _ = self.ui_tx.send(UiEvent::Level(0.0));
        if self.meter_enabled {
            self.meter_starting = true;
            let token = self.meter_token;
            let tx = self.tx.clone();
            let level_tx = self.tx.clone();
            let mic = self.settings().mic.clone();
            tokio::spawn(async move {
                let res = tokio::task::spawn_blocking(move || {
                    Recorder::start(Some(&mic), move |v| {
                        let _ = level_tx.send(Msg::MeterLevel(v));
                    })
                    .map(|(r, _)| r)
                    .map_err(|e| format!("{e:#}"))
                })
                .await
                .unwrap_or_else(|e| Err(format!("麦克风测试线程异常：{e}")));
                let _ = tx.send(Msg::MeterStarted { token, res });
            });
        }
    }

    fn hot(&mut self, e: HotEvent) {
        if self.hk.paused.load(Ordering::Acquire)
            && !matches!(
                e,
                HotEvent::RecordedHold { .. } | HotEvent::RecordedTap { .. }
            )
        {
            return;
        }
        match e {
            HotEvent::Press => {
                if !self.recording && !matches!(self.session, Session::Compare(_)) {
                    self.prewarm();
                    self.on_hot_press();
                }
            }
            HotEvent::PressCancel => {
                self.on_hot_press_cancel();
            }
            HotEvent::LongPress => match &self.session {
                Session::Single(_) | Session::Pick(_) => self.resume(false, true),
                Session::Idle => self.begin(false, true, false),
                Session::Compare(_) => {}
            },
            HotEvent::Release => {
                // 仅当当前录音段是由长按触发时才响应松手停录，防止与点按模式（关闭静音停录）冲突
                if self.recording && self.session.started_by_hold() {
                    self.end();
                } else if !self.recording {
                    self.on_hot_press_cancel();
                }
            }
            HotEvent::Tap => {
                if matches!(self.session, Session::Compare(_)) {
                    return;
                }
                if self.recording {
                    self.end();
                } else if matches!(self.session, Session::Single(_) | Session::Pick(_)) {
                    let silence_stop = self.settings().silence_stop;
                    self.resume(silence_stop, false);
                } else {
                    let silence_stop = self.settings().silence_stop;
                    self.begin(silence_stop, false, false);
                }
            }
            HotEvent::Escape => {
                if matches!(self.session, Session::Single(_) | Session::Pick(_)) {
                    self.abort(None);
                }
            }
            HotEvent::OutsideClick => {
                let close_on_outside = !self.recording && self.settings().pick_click_outside_close;
                if close_on_outside && let Session::Pick(pick) = &mut self.session {
                    // 点击选项框外部关闭时不强制拉回原窗口焦点，让本次外部点击自然生效
                    pick.front = None;
                    self.abort(None);
                }
            }
            HotEvent::Pick(k) if matches!(self.session, Session::Pick(_)) => self.pick_key(k),
            HotEvent::Pick(_) => {}
            HotEvent::RecordedTap { session, shortcut } => {
                // 校验会话号，忽略已取消或过期的录制结果
                if session == self.hk.recording_session.load(Ordering::Acquire)
                    && let Some(sc) = shortcut.clone()
                {
                    let mut next_cfg = self
                        .hk
                        .config
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    next_cfg.tap = Some(sc.clone());
                    self.hk.sync_config(next_cfg);
                    self.save_settings_mut(|s| s.tap_shortcut = Some(sc));
                }
                let _ = self.ui_tx.send(UiEvent::RecordedTap { session, shortcut });
            }
            HotEvent::RecordedHold { session, combo } => {
                if session == self.hk.recording_session.load(Ordering::Acquire)
                    && let Some(c) = combo.clone()
                {
                    let mut next_cfg = self
                        .hk
                        .config
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    next_cfg.hold_code = 0;
                    next_cfg.hold_combo = Some(c.clone());
                    self.hk.sync_config(next_cfg);
                    self.save_settings_mut(|s| {
                        s.hold_key = "custom".into();
                        s.hold_combo = Some(c);
                    });
                }
                let _ = self.ui_tx.send(UiEvent::RecordedHold { session, combo });
            }
        }
    }

    fn build_plugin_engine(&self, provider_id: &str) -> Option<PluginEngine> {
        let plugin = find_plugin(&self.plugins, provider_id)?.clone();
        let cfg = self.settings().provider_config(provider_id);
        Some(PluginEngine::new(plugin, cfg))
    }

    fn active_channel_ids(&self) -> Vec<String> {
        let s = self.settings();
        if s.is_multi() {
            s.multi.clone()
        } else {
            vec![s.channel.clone()]
        }
    }

    fn prewarm(&self) {
        for id in self.active_channel_ids() {
            if let Some(e) = self.build_plugin_engine(&id) {
                tokio::spawn(async move { e.prewarm().await });
            }
        }
    }

    fn prewarm_persistent(&self) {
        for id in self.active_channel_ids() {
            if let Some(e) = self.build_plugin_engine(&id) {
                tokio::spawn(async move { e.prewarm_persistent().await });
            }
        }
    }

    fn can_hold_standby(&self) -> bool {
        self.settings().mic_preroll
            && !self.hk.paused.load(Ordering::Acquire)
            && !self.meter_enabled
            && !self.recording
            && !matches!(self.session, Session::Compare(_))
    }

    fn stop_standby(&mut self) {
        self.standby_token = self.standby_token.wrapping_add(1);
        self.standby_starting = false;
        if let Some(sb) = self.standby.take() {
            drop_recorder_async(sb.recorder);
        }
    }

    fn refresh_standby(&mut self) {
        if !self.can_hold_standby() {
            if !self.settings().mic_preroll
                || self.hk.paused.load(Ordering::Acquire)
                || self.meter_enabled
            {
                self.stop_standby();
            }
            return;
        }
        let mic = self.settings().mic.clone();
        if let Some(sb) = &self.standby {
            if sb.mic_setting == mic && sb.recorder.is_healthy(RECORDER_HEALTH_TIMEOUT) {
                return;
            }
            self.stop_standby();
        }
        if self.standby_starting || self.standby_skipped_bt {
            return;
        }
        if self
            .standby_retry_after
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return;
        }
        self.standby_token = self.standby_token.wrapping_add(1);
        let token = self.standby_token;
        self.standby_starting = true;
        let tx = self.tx.clone();
        let mic_req = mic.clone();
        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                Recorder::start_ring_non_bluetooth(Some(&mic_req), STANDBY_IDLE_FRAMES)
                    .map_err(|e| format!("{e:#}"))
            })
            .await
            .unwrap_or_else(|e| Err(format!("热备麦克风线程异常：{e}")));
            let _ = tx.send(Msg::StandbyStarted {
                token,
                mic_setting: mic,
                res,
            });
        });
    }

    fn on_standby_started(
        &mut self,
        token: u64,
        mic_setting: String,
        res: Result<Option<Recorder>, String>,
    ) {
        if token != self.standby_token {
            if let Ok(Some(r)) = res {
                drop_recorder_async(r);
            }
            return;
        }
        self.standby_starting = false;
        if !self.can_hold_standby() || mic_setting != self.settings().mic {
            if let Ok(Some(r)) = res {
                drop_recorder_async(r);
            }
            return;
        }
        match res {
            Ok(Some(recorder)) => {
                self.standby_skipped_bt = false;
                self.standby_retry_after = None;
                if let Some(old) = self.standby.take() {
                    drop_recorder_async(old.recorder);
                }
                self.standby = Some(StandbyRecorder {
                    mic_setting,
                    recorder,
                });
            }
            Ok(None) => {
                // 检测到蓝牙通话/免提通道，跳过常驻热备以保护耳机播放音质
                self.standby_skipped_bt = true;
                self.standby_retry_after = None;
            }
            Err(_) => {
                self.standby_retry_after = Some(Instant::now() + STANDBY_RETRY_BACKOFF);
            }
        }
    }

    fn cancel_speculative(&mut self) {
        self.speculative_token = self.speculative_token.wrapping_add(1);
        if let Some(SpeculativeCapture::Ready { recorder, .. }) = self.speculative.take() {
            drop_recorder_async(recorder);
        }
    }

    fn on_hot_press(&mut self) {
        if self.recording || matches!(self.session, Session::Compare(_)) || self.meter.is_some() {
            return;
        }
        let mic = self.settings().mic.clone();
        // 1. 常驻热备已就绪且健康：直接扩容环形缓冲以兜住「按下前 200ms + 整个长按阈值等待窗」
        if let Some(sb) = &self.standby {
            if sb.mic_setting == mic && sb.recorder.is_healthy(RECORDER_HEALTH_TIMEOUT) {
                sb.recorder.set_ring_capacity(STANDBY_HOLD_FRAMES);
                return;
            }
            self.stop_standby();
        }
        // 2. 已有同设备的临时预采在途或就绪：直接复用，避免重复开流
        match &self.speculative {
            Some(SpeculativeCapture::Starting { mic_setting, .. }) if *mic_setting == mic => {
                return;
            }
            Some(SpeculativeCapture::Ready {
                mic_setting,
                recorder,
                ..
            }) if *mic_setting == mic && recorder.is_healthy(RECORDER_HEALTH_TIMEOUT) => {
                recorder.set_ring_capacity(STANDBY_HOLD_FRAMES);
                return;
            }
            _ => {
                self.cancel_speculative();
            }
        }
        // 3. 非热备模式 / 蓝牙设备 / 热备暂未就绪：按键按下瞬间立即后台预开麦克风写入环形缓冲
        self.speculative_token = self.speculative_token.wrapping_add(1);
        let token = self.speculative_token;
        self.speculative = Some(SpeculativeCapture::Starting {
            token,
            mic_setting: mic.clone(),
        });
        let tx = self.tx.clone();
        let mic_req = mic.clone();
        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                Recorder::start_ring(Some(&mic_req), STANDBY_HOLD_FRAMES)
                    .map_err(|e| format!("{e:#}"))
            })
            .await
            .unwrap_or_else(|e| Err(format!("麦克风预采线程异常：{e}")));
            let _ = tx.send(Msg::SpeculativeStarted {
                token,
                mic_setting: mic,
                res,
            });
        });
        let timeout_tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(SPECULATIVE_TTL).await;
            let _ = timeout_tx.send(Msg::SpeculativeTimeout { token });
        });
    }

    fn on_hot_press_cancel(&mut self) {
        if let Some(sb) = &self.standby {
            sb.recorder.set_ring_capacity(STANDBY_IDLE_FRAMES);
        }
        if !self.recording && self.pending_attach.is_none() {
            self.cancel_speculative();
        }
    }

    fn on_speculative_started(
        &mut self,
        token: u64,
        mic_setting: String,
        res: Result<Recorder, String>,
    ) {
        // 情况 A：正式录音已提前发起并挂载等待此条临时预采流
        if self
            .pending_attach
            .as_ref()
            .is_some_and(|p| p.speculative_token == token)
        {
            let pending = self.pending_attach.take().unwrap();
            if matches!(
                &self.speculative,
                Some(SpeculativeCapture::Starting { token: t, .. }) if *t == token
            ) {
                self.speculative = None;
            }
            self.finish_recorder_start(
                pending.generation,
                pending.recorder_gen,
                pending.is_resume,
                res,
                Some(pending.audio_tx),
            );
            return;
        }

        // 情况 B：尚未正式触发录音；若已被 PressCancel / 超时 / 新按键作废则立即释放
        let still_expected = token == self.speculative_token
            && matches!(
                &self.speculative,
                Some(SpeculativeCapture::Starting { token: t, .. }) if *t == token
            )
            && !self.recording
            && !self.hk.paused.load(Ordering::Acquire)
            && mic_setting == self.settings().mic;
        if !still_expected {
            if let Ok(r) = res {
                drop_recorder_async(r);
            }
            return;
        }
        match res {
            Ok(recorder) => {
                self.speculative = Some(SpeculativeCapture::Ready {
                    token,
                    mic_setting,
                    recorder,
                });
            }
            Err(_) => {
                self.speculative = None;
            }
        }
    }

    /// 释放或回收录音流：若开启热备预录且设备非蓝牙、流健康且与当前配置匹配，
    /// 冲刷尾帧并关闭 ASR 通道后直接切回环形缓冲复用，否则彻底异步关闭释放。
    fn release_or_park_recorder(&mut self, r: Recorder) {
        let cur_mic = self.settings().mic.clone();
        let can_recycle = self.can_hold_standby()
            && !r.is_bluetooth()
            && r.requested_mic() == cur_mic
            && r.is_healthy(RECORDER_HEALTH_TIMEOUT);
        if can_recycle {
            r.detach_to_ring(STANDBY_IDLE_FRAMES);
            self.standby_token = self.standby_token.wrapping_add(1);
            self.standby_starting = false;
            self.standby_skipped_bt = false;
            self.standby_retry_after = None;
            if let Some(old) = self.standby.take() {
                drop_recorder_async(old.recorder);
            }
            self.standby = Some(StandbyRecorder {
                mic_setting: cur_mic,
                recorder: r,
            });
        } else {
            drop_recorder_async(r);
        }
    }

    fn start_timing(&mut self, is_resume: bool) {
        if !is_resume {
            self.trace = self
                .timing_epoch
                .filter(|_| {
                    !self.session.is_draft() && !matches!(self.session, Session::Compare(_))
                })
                .map(Trace::new);
        }
    }

    fn level_callback(&self) -> impl Fn(f32) + Send + Sync + use<> {
        let tx = self.tx.clone();
        let recorder_gen = self.recorder_gen;
        move |level| {
            let _ = tx.send(Msg::RecLevel {
                recorder_gen,
                level,
            });
        }
    }

    /// 启动麦克风采集并与识别引擎建连并行执行：
    /// 1) 优先零延迟接管常驻热备流（冲刷按下前 200ms + 阈值等待期预录帧）；
    /// 2) 其次接管按键按下时已就绪或在途的临时预采流；
    /// 3) 均不可用时回落异步冷启动。
    fn start_recorder_async(&mut self, targets: Vec<(String, usize)>, is_resume: bool) {
        self.start_timing(is_resume);
        self.meter_token = self.meter_token.wrapping_add(1);
        self.meter_starting = false;
        if let Some(old_meter) = self.meter.take() {
            drop_recorder_async(old_meter);
        }
        let mic = self.settings().mic.clone();
        let lower_vol = self.settings().lower_system_volume;
        let duck_pct = self.settings().lower_system_volume_percent;
        if lower_vol {
            pf::volume_duck(duck_pct);
            self.volume_ducked = true;
        }
        self.recording = true;
        self.recorder_gen = self.recorder_gen.wrapping_add(1);
        self.pending_attach = None;
        self.sync_picking_hook();
        self.silence_clock = SilenceClock::new(Instant::now());

        let (audio_tx, audio_rx, overflow) = oddly_core::audio_channel();
        match &self.session {
            Session::Single(_) => {
                if let Some((ch, seg)) = targets.into_iter().next() {
                    self.spawn_engine(ch, seg, PluginAudio::Frames(audio_rx), overflow, None);
                }
            }
            Session::Pick(_) | Session::Compare(_) => {
                self.fan_out(audio_rx, targets, overflow);
            }
            Session::Idle => {}
        }

        let generation = self.generation;
        let recorder_gen = self.recorder_gen;

        // 快路径 1：零延迟接管常驻热备流
        if let Some(sb) = self.standby.take() {
            if sb.mic_setting == mic
                && sb.recorder.is_healthy(RECORDER_HEALTH_TIMEOUT)
                && sb
                    .recorder
                    .attach_live(audio_tx.clone(), self.level_callback())
                    .is_ok()
            {
                self.cancel_speculative();
                self.recorder = Some(sb.recorder);
                self.play_sound("start");
                return;
            }
            drop_recorder_async(sb.recorder);
        }

        // 快路径 2 & 3：接管按键按下时触发的临时预采流（已就绪则 0ms 接管，在途则直接挂载）
        match self.speculative.take() {
            Some(SpeculativeCapture::Ready {
                mic_setting,
                recorder,
                ..
            }) if mic_setting == mic && recorder.is_healthy(RECORDER_HEALTH_TIMEOUT) => {
                if recorder
                    .attach_live(audio_tx.clone(), self.level_callback())
                    .is_ok()
                {
                    self.speculative_token = self.speculative_token.wrapping_add(1);
                    self.recorder = Some(recorder);
                    self.play_sound("start");
                    return;
                }
                drop_recorder_async(recorder);
            }
            Some(SpeculativeCapture::Ready { recorder, .. }) => {
                drop_recorder_async(recorder);
            }
            Some(SpeculativeCapture::Starting { token, mic_setting }) if mic_setting == mic => {
                self.speculative = Some(SpeculativeCapture::Starting { token, mic_setting });
                self.pending_attach = Some(PendingAttach {
                    generation,
                    recorder_gen,
                    is_resume,
                    speculative_token: token,
                    audio_tx,
                });
                self.play_sound("start");
                return;
            }
            Some(SpeculativeCapture::Starting { .. }) => {
                self.speculative_token = self.speculative_token.wrapping_add(1);
            }
            None => {}
        }

        // 兜底冷启动路径
        self.play_sound("start");
        let tx = self.tx.clone();
        let on_level = self.level_callback();
        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                Recorder::start_with_sender(Some(&mic), audio_tx, on_level)
                    .map_err(|e| format!("{e:#}"))
            })
            .await
            .unwrap_or_else(|e| Err(format!("麦克风线程异常：{e}")));
            let _ = tx.send(Msg::RecorderStarted {
                generation,
                recorder_gen,
                is_resume,
                res,
            });
        });
    }

    fn finish_recorder_start(
        &mut self,
        generation: u64,
        recorder_gen: u64,
        is_resume: bool,
        res: Result<Recorder, String>,
        attach: Option<oddly_core::AudioSender>,
    ) {
        // 会话或录音轮次已过时：释放或回收刚打开的麦克风
        if generation != self.generation
            || recorder_gen != self.recorder_gen
            || self.session.is_idle()
        {
            if let Ok(r) = res {
                self.release_or_park_recorder(r);
            }
            return;
        }
        match res {
            Ok(r) => {
                // 若用户在麦克风打开的几十毫秒内已松手停止
                if !self.recording {
                    self.release_or_park_recorder(r);
                    if is_resume {
                        // 续录极短取消：不要销毁此前已经录好的段落！直接收尾当前空续录段即可
                        self.cancel_empty_resume_tail();
                    } else {
                        self.abort(Some("录音时间过短".into()));
                    }
                    return;
                }
                if let Some(tx) = attach
                    && let Err(e) = r.attach_live(tx, self.level_callback())
                {
                    drop_recorder_async(r);
                    self.recorder_start_failed(is_resume, format!("{e:#}"));
                    return;
                }
                self.recorder = Some(r);
            }
            Err(e) => self.recorder_start_failed(is_resume, e),
        }
    }

    fn recorder_start_failed(&mut self, is_resume: bool, e: String) {
        self.stop_recording();
        if is_resume {
            self.cancel_empty_resume_tail();
            if self.has_pending_recognition() {
                self.arm_timeout();
            }
            self.hud_error(&e);
        } else {
            self.abort(Some(e));
        }
    }

    fn has_pending_recognition(&self) -> bool {
        match &self.session {
            Session::Single(s) => !s.segs.finished(),
            Session::Pick(pick) => pick.any_pending(),
            Session::Compare(cmp) => cmp.any_pending(),
            Session::Idle => false,
        }
    }

    fn arm_timeout(&mut self) {
        self.timeout_token = self.timeout_token.wrapping_add(1);
        let (token, tx) = (self.timeout_token, self.tx.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let _ = tx.send(Msg::Timeout { token });
        });
    }

    fn cancel_empty_resume_tail(&mut self) {
        match &mut self.session {
            Session::Single(s) => {
                s.segs.cancel_pending_tail();
                if s.segs.finished() {
                    self.finish_single_session();
                }
            }
            Session::Pick(_) => {
                let finished = {
                    let Session::Pick(pick) = &mut self.session else {
                        return;
                    };
                    for (r, segs) in pick.rows.iter_mut().zip(&mut pick.row_segs) {
                        if matches!(r.state, RowState::Listen | RowState::Wait) {
                            segs.cancel_pending_tail();
                            if segs.finished() {
                                let t = segs.text();
                                if !t.is_empty() {
                                    t.clone_into(&mut r.text);
                                    r.state = RowState::Final;
                                } else {
                                    r.text = segs
                                        .error
                                        .clone()
                                        .unwrap_or_else(|| "没有识别到内容".into());
                                    r.state = RowState::Error;
                                }
                            } else {
                                segs.text().clone_into(&mut r.text);
                                if r.state == RowState::Listen {
                                    r.state = RowState::Wait;
                                }
                            }
                        }
                    }
                    let finished = !pick.any_pending();
                    if finished {
                        pick.choose_pending = false;
                        let cur_state = pick.rows.get(pick.sel).map(|r| r.state);
                        let need_fallback = (!pick.user_picked && !pick.sel_remembered)
                            || matches!(cur_state, Some(RowState::Error | RowState::Skip) | None);
                        if need_fallback
                            && cur_state != Some(RowState::Final)
                            && let Some(i) =
                                pick.rows.iter().position(|r| r.state == RowState::Final)
                        {
                            pick.sel = i;
                            pick.sel_final = false;
                        }
                        if !pick.llm_started && !pick.jev_started {
                            pick.expanded = true;
                        }
                    }
                    finished
                };
                if finished {
                    self.timeout_token = self.timeout_token.wrapping_add(1);
                    self.abort_recognition();
                }
                self.sync_picking_hook();
                self.emit_pick(None);
            }
            _ => {}
        }
    }

    fn abort_recognition(&mut self) {
        self.tasks.drain(..).for_each(|pending| pending.abort());
    }

    fn stop_recording(&mut self) {
        if !std::mem::take(&mut self.recording) {
            return;
        }
        if let Some(trace) = &mut self.trace {
            trace.stop();
        }
        self.auto_stop = false;
        self.sync_picking_hook();
        if let Some(input) = self.recorder.take() {
            self.release_or_park_recorder(input);
        }
        if std::mem::take(&mut self.volume_ducked) {
            pf::volume_restore();
        }
    }

    fn spawn_engine(
        &mut self,
        provider_id: String,
        seg: usize,
        audio: PluginAudio,
        mut input: oddly_core::AudioOverflow,
        branch: Option<oddly_core::AudioOverflow>,
    ) {
        let Some(engine) = self.build_plugin_engine(&provider_id) else {
            let _ = self.tx.send(Msg::Done {
                generation: self.generation,
                provider_id,
                seg,
                res: Err("未找到对应语音插件".into()),
            });
            return;
        };
        let hints = if provider_id == "groq-whisper" && !matches!(self.session, Session::Compare(_))
        {
            self.settings().vocabulary.groq_terms()
        } else {
            Vec::new()
        };
        let (generation, tx) = (self.generation, self.tx.clone());
        self.tasks.push(tokio::spawn(async move {
            let ptx = tx.clone();
            let pid_partial = provider_id.clone();
            // 有些引擎会连续推送相同假设。在建立消息、复制渠道 ID 和唤醒控制器前去重。
            let last = std::sync::Mutex::new(Arc::<str>::from(""));
            let partial = Box::new(move |t: &str| {
                let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
                if last.as_ref() == t {
                    return;
                }
                *last = Arc::from(t);
                let _ = ptx.send(Msg::Partial {
                    generation,
                    provider_id: pid_partial.clone(),
                    seg,
                    text: Arc::clone(&last),
                });
            });
            let mut local = branch.unwrap_or_else(|| input.clone());
            let res = tokio::select! {
                biased;
                _ = input.wait() => Err("录音积压，音频不完整".into()),
                _ = local.wait() => Err("渠道处理过慢，音频不完整".into()),
                result = engine.run_with_audio_and_hints(audio, partial, &hints) => {
                    if input.occurred() || local.occurred() {
                        Err("识别积压，音频不完整".into())
                    } else {
                        result.map_err(|e| format!("{e:#}"))
                    }
                }
            };
            let _ = tx.send(Msg::Done {
                generation,
                provider_id,
                seg,
                res,
            });
        }));
    }

    fn provider_skip_reason(&self, id: &str) -> Option<String> {
        let Some(plugin) = find_plugin(&self.plugins, id) else {
            return Some("插件未安装，已跳过".into());
        };
        self.settings()
            .plugin_unavailable_reason(plugin)
            .map(|reason| format!("{reason}，已跳过"))
    }

    fn begin(&mut self, auto_stop: bool, is_hold: bool, draft: bool) {
        if !self.session.is_idle() {
            return;
        }
        let channel = self.settings().channel.clone();
        if channel == MULTI_CHANNEL {
            let multi = self.settings().multi.clone();
            return self.begin_multi(false, multi, auto_stop, is_hold, draft);
        }
        if let Some(reason) = self.provider_skip_reason(&channel) {
            self.hud_error(&format!("{reason}。请打开「插件管理 → 已安装插件」"));
            return;
        }
        let streaming = self.settings().streaming;
        self.auto_stop = auto_stop;
        self.generation = self.generation.wrapping_add(1);
        let mut segs = Segments::default();
        let seg = segs.start();
        let typer = (streaming && !draft).then(Typer::default);
        let probe = (self.settings().punctuation_mode() == PunctuationMode::Smart)
            .then(|| typer.as_ref().and_then(Typer::probe_caret_context))
            .flatten();
        self.session = Session::Single(SingleSession {
            capture_lost: false,
            channel: channel.clone(),
            front: (!draft && !streaming).then(pf::front_app).flatten(),
            draft,
            started_by_hold: is_hold,
            typer,
            punctuation: StreamingPunctuation::new(probe),
            segs,
        });
        // 先行弹出录音浮窗（<1ms），再异步打开麦克风流
        self.emit_hud(HudKind::Listen, "", &channel);
        self.start_recorder_async(vec![(channel, seg)], false);
    }

    fn resume(&mut self, auto_stop: bool, is_hold: bool) {
        if self.recording {
            return;
        }
        self.auto_stop = auto_stop;
        self.timeout_token = self.timeout_token.wrapping_add(1);

        let pick_mode = self.settings().pick_mode;
        match &mut self.session {
            Session::Single(s) => {
                let ch = s.channel.clone();
                let seg = s.segs.start();
                s.started_by_hold = is_hold;
                self.recording = true;
                self.hud_single(&ch);
                self.start_recorder_async(vec![(ch, seg)], true);
            }
            Session::Pick(pick) => {
                // 关键：递增后处理代数并中止旧 LLM/Jev 任务，关闭历史视图、清空悬停状态
                pick.abort_post_process_tasks();
                self.pick_session_seq = self.pick_session_seq.wrapping_add(1);
                pick.session_id = self.pick_session_seq;
                pick.started_by_hold = is_hold;
                pick.released_at = None;
                pick.choose_pending = false;
                pick.suppress_auto_post_process = false;
                pick.sel_final = false;
                pick.history_open = false;
                pick.hovered_target = None;
                if let Some(f) = pick.finalized.as_mut() {
                    f.state = FinalizedState::Idle;
                    f.text.clear();
                    f.note.clear();
                    f.ms = None;
                }
                let mut targets = Vec::new();
                for (r, segs) in pick.rows.iter_mut().zip(&mut pick.row_segs) {
                    if r.state == RowState::Skip {
                        continue;
                    }
                    targets.push((r.provider_id.clone(), segs.start()));
                    r.state = RowState::Listen;
                    segs.text().clone_into(&mut r.text);
                    r.diff_segs.clear();
                }
                pick.hover_release = is_hold && pick_mode == PickMode::HoverRelease;
                if pick.hover_release {
                    if pick.hover_anchor.is_none() {
                        pick.hover_anchor = pf::cursor_pos();
                    }
                    pick.expanded = true;
                } else if pick_mode == PickMode::Compact
                    || (pick_mode == PickMode::HoverRelease && !is_hold)
                {
                    pick.expanded = false;
                }
                self.recording = true;
                self.sync_picking_hook();
                self.emit_pick(None);
                self.start_recorder_async(targets, true);
            }
            Session::Idle | Session::Compare(_) => {}
        }
    }

    fn begin_multi(
        &mut self,
        is_compare: bool,
        channels: Vec<String>,
        auto_stop: bool,
        is_hold: bool,
        draft: bool,
    ) {
        if channels.is_empty()
            || channels
                .iter()
                .all(|ch| self.provider_skip_reason(ch).is_some())
        {
            self.hud_error("没有可用语音插件，请在「插件管理」添加或配置插件");
            return;
        }
        self.auto_stop = auto_stop;
        self.generation = self.generation.wrapping_add(1);

        let mut rows: Vec<Row> = channels
            .into_iter()
            .map(|id| {
                let p_name = provider_title(&self.plugins, &id);
                let p_short = provider_short(&self.plugins, &id);
                let p_icon = provider_icon(&self.plugins, &id);
                let p_login = provider_needs_login(&self.plugins, &id);
                let reason = self.provider_skip_reason(&id);
                Row {
                    provider_id: id,
                    provider_name: p_name,
                    provider_short: p_short,
                    provider_icon: p_icon,
                    requires_login: p_login,
                    state: if reason.is_some() {
                        RowState::Skip
                    } else {
                        RowState::Listen
                    },
                    text: reason.unwrap_or_default(),
                    diff_segs: Vec::new(),
                    ms: None,
                }
            })
            .collect();
        // 在建立分段、数字键与悬停索引前固定顺序，续录和异步回调均沿用本轮索引。
        self.order_candidate_rows(&mut rows);
        let mut row_segs: Vec<Segments> = rows.iter().map(|_| Segments::default()).collect();
        let targets: Vec<(String, usize)> = rows
            .iter()
            .zip(&mut row_segs)
            .filter(|(r, _)| r.state == RowState::Listen)
            .map(|(r, segs)| (r.provider_id.clone(), segs.start()))
            .collect();

        if !is_compare {
            self.pick_session_seq = self.pick_session_seq.wrapping_add(1);
            let pick_mode = self.settings().pick_mode;
            let hover_release = is_hold && pick_mode == PickMode::HoverRelease;
            let hover_anchor = if hover_release {
                pf::cursor_pos()
            } else {
                None
            };
            let expanded = match pick_mode {
                PickMode::HoverRelease => hover_release,
                PickMode::Compact => false,
                PickMode::Expanded => true,
            };
            let finalized = self.settings().llm.is_configured().then(|| FinalizedRow {
                state: FinalizedState::Idle,
                text: String::new(),
                note: String::new(),
                ms: None,
                source_provider: None,
            });
            let mut sel = 0usize;
            let mut sel_remembered = false;
            if let Some(last) = &self.settings().last_pick
                && let Some(i) = rows
                    .iter()
                    .position(|r| r.provider_id == *last && r.state == RowState::Listen)
            {
                sel = i;
                sel_remembered = true;
            }
            let front = (!draft).then(pf::front_app).flatten();
            let caret = if hover_release || draft {
                None
            } else {
                pf::caret_fast()
            };
            let need_async_caret = !hover_release && !draft && caret.is_none();

            self.session = Session::Pick(Box::new(PickSession {
                session_id: self.pick_session_seq,
                capture_lost: false,
                draft,
                started_by_hold: is_hold,
                rows,
                row_segs,
                sel,
                sel_final: false,
                user_picked: false,
                sel_remembered,
                choose_pending: false,
                suppress_auto_post_process: false,
                released_at: None,
                front,
                expanded,
                caret,
                hover_release,
                hover_anchor,
                hovered_target: None,
                history_open: false,
                history_sel: 0,
                finalized,
                post_process_gen: 0,
                post_process_tasks: Vec::new(),
                llm_started: false,
                jev_status: JevStatus::Idle,
                jev_started: false,
                post_wait_scheduled: false,
            }));
            self.recording = true;
            self.sync_picking_hook();
            self.emit_pick(None);
            if need_async_caret {
                let generation = self.generation;
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    let probe = tokio::task::spawn_blocking(pf::caret);
                    if let Ok(Ok(Some(rect))) =
                        tokio::time::timeout(Duration::from_millis(160), probe).await
                    {
                        let _ = tx.send(Msg::PickCaretReady {
                            generation,
                            caret: rect,
                        });
                    }
                });
            }
        } else {
            self.session = Session::Compare(CompareSession {
                started_at: Instant::now(),
                released_at: None,
                rows,
                row_segs,
            });
            self.recording = true;
            self.emit_compare();
        }
        self.start_recorder_async(targets, false);
    }

    fn fan_out(
        &mut self,
        mut audio: oddly_core::Audio,
        targets: Vec<(String, usize)>,
        overflow: oddly_core::AudioOverflow,
    ) {
        let mut senders = Vec::with_capacity(targets.len());
        let mut shared_wav = None;
        for (ch, seg) in targets {
            let mut subscribe = || {
                let (tx, rx, signal) = oddly_core::audio_channel();
                senders.push(tx);
                (rx, signal)
            };
            let (input, signal) = if find_plugin(&self.plugins, &ch)
                .is_some_and(|plugin| !plugin.manifest.transport.is_streaming())
            {
                let (wav, signal) = shared_wav.get_or_insert_with(|| {
                    let (rx, signal) = subscribe();
                    (SharedWav::new(rx), signal)
                });
                (PluginAudio::Wav(wav.clone()), signal.clone())
            } else {
                let (rx, signal) = subscribe();
                (PluginAudio::Frames(rx), signal)
            };
            self.spawn_engine(ch, seg, input, overflow.clone(), Some(signal));
        }
        self.tasks.push(tokio::spawn(async move {
            while let Some(frame) = audio.recv().await {
                senders.retain(|s| s.send(Arc::clone(&frame)));
                if senders.is_empty() {
                    break;
                }
            }
        }));
    }

    fn partial(&mut self, provider_id: &str, seg: usize, text: Arc<str>) {
        let strip = self.settings().strip_punctuation;
        let live = self.settings().live_text;
        let (rows, segments) = match &mut self.session {
            Session::Single(s) => {
                if s.channel != provider_id || !s.segs.partial(seg, &text) {
                    return;
                }
                if !text.is_empty()
                    && let Some(trace) = &mut self.trace
                {
                    trace.partial();
                }
                if let Some(t) = s.typer.as_mut() {
                    let text = s.punctuation.apply(s.segs.text(), strip);
                    t.update(&text);
                }
                self.partial_dirty = live;
                return;
            }
            Session::Pick(pick) => (&mut pick.rows, &mut pick.row_segs),
            Session::Compare(cmp) => (&mut cmp.rows, &mut cmp.row_segs),
            Session::Idle => return,
        };
        if let Some(i) = rows.iter().position(|r| r.provider_id == provider_id)
            && segments[i].partial(seg, &text)
        {
            if !text.is_empty()
                && let Some(trace) = &mut self.trace
            {
                trace.partial();
            }
            segments[i].text().clone_into(&mut rows[i].text);
            self.partial_dirty = true;
        }
    }

    /// 临时结果每帧至多推一次完整模型。定稿、用户操作和取消仍立即刷新。
    fn flush_partial(&mut self) {
        if !std::mem::take(&mut self.partial_dirty) {
            return;
        }
        match &self.session {
            Session::Single(s) => self.hud_single(&s.channel.clone()),
            Session::Pick(_) => self.emit_pick(None),
            Session::Compare(_) => self.emit_compare(),
            Session::Idle => {}
        }
    }

    fn done(&mut self, provider_id: &str, seg: usize, res: Result<String, String>) {
        if res.is_err() {
            record(Event::RecognitionFailed);
        }
        match self.session {
            Session::Single(_) => self.done_single(provider_id, seg, res),
            Session::Compare(_) => self.done_compare(provider_id, seg, res),
            Session::Pick(_) => self.done_pick(provider_id, seg, res),
            Session::Idle => {}
        }
    }

    fn done_single(&mut self, provider_id: &str, seg: usize, res: Result<String, String>) {
        let strip = self.settings().strip_punctuation;
        let finished = {
            let Session::Single(s) = &mut self.session else {
                return;
            };
            let keep_partial = s.typer.is_some() || s.capture_lost || res.is_err();
            if s.channel != provider_id || !s.segs.done(seg, res, keep_partial) {
                return;
            }
            if !s.segs.finished() {
                if let Some(t) = s.typer.as_mut() {
                    let text = s.punctuation.apply(s.segs.text(), strip);
                    if !text.is_empty() {
                        t.update(&text);
                    }
                }
                return;
            }
            true
        };
        if finished {
            self.finish_single_session();
        }
    }

    fn finish_single_session(&mut self) {
        if !matches!(self.session, Session::Single(_)) {
            return;
        }
        self.stop_recording();
        self.timeout_token = self.timeout_token.wrapping_add(1);
        self.abort_recognition();
        let Session::Single(mut s) = std::mem::replace(&mut self.session, Session::Idle) else {
            return;
        };
        let error = s.segs.error.take();
        let provider_id = s.channel;
        let text = self.prepare_output_text(s.segs.text());
        let mut interruption = None;
        if !text.is_empty() {
            if s.capture_lost || error.is_some() {
                interruption = Some(self.keep_undelivered(&text, &provider_id));
            } else if let Some(mut t) = s.typer.take() {
                let formatted = s.punctuation.apply(&text, false);
                let timing = self
                    .trace
                    .take()
                    .and_then(|trace| trace.submit(Route::Stream));
                if t.update(&formatted) {
                    if let Some(timing) = timing {
                        let _ = self.ui_tx.send(UiEvent::Timing(timing.finish()));
                    }
                    self.record_history(&formatted, &provider_id, Delivery::Sent);
                    self.record_sent_activity(&formatted);
                } else {
                    interruption = Some(self.keep_undelivered(&text, &provider_id));
                }
            } else {
                self.deliver_text(&text, &provider_id, s.front, s.draft, Some(Route::Paste));
            }
        }
        self.trace = None;
        if let Some(e) = error {
            self.play_sound("error");
            let suffix = interruption
                .map(|msg| format!("。{msg}"))
                .unwrap_or_default();
            self.hud_error(&format!("识别失败：{e}{suffix}"));
        } else if text.is_empty() {
            self.play_sound("error");
            self.hud_info("没有识别到内容", &provider_id, 1200);
        } else if let Some(msg) = interruption {
            self.hud_info(msg, &provider_id, 3000);
        } else {
            self.emit_hud(HudKind::Hidden, "", &provider_id);
        }
    }

    fn done_compare(&mut self, provider_id: &str, seg: usize, res: Result<String, String>) {
        let finished = {
            let Session::Compare(cmp) = &mut self.session else {
                return;
            };
            let Some(i) = cmp.rows.iter().position(|r| r.provider_id == provider_id) else {
                return;
            };
            if !cmp.rows[i].complete(&mut cmp.row_segs[i], seg, res, cmp.released_at) {
                return;
            }
            !cmp.any_pending()
        };

        if finished {
            self.timeout_token = self.timeout_token.wrapping_add(1);
            self.stop_recording();
            self.abort_recognition();
            let Session::Compare(cmp) = std::mem::replace(&mut self.session, Session::Idle) else {
                return;
            };
            let _ = self.ui_tx.send(UiEvent::Compare(CompareModel {
                active: false,
                recording: false,
                started_at: Some(cmp.started_at),
                rows: cmp.rows,
            }));
        } else {
            self.emit_compare();
        }
    }

    fn done_pick(&mut self, provider_id: &str, seg: usize, res: Result<String, String>) {
        let (finished, auto_choose_row, choose_pending_now) = {
            let Session::Pick(pick) = &mut self.session else {
                return;
            };
            let Some(i) = pick.rows.iter().position(|r| r.provider_id == provider_id) else {
                return;
            };
            if !pick.rows[i].complete(&mut pick.row_segs[i], seg, res, pick.released_at) {
                return;
            }
            let cur = pick.rows[pick.sel].state;
            let fallback = (!pick.user_picked && !pick.sel_remembered)
                || matches!(cur, RowState::Error | RowState::Skip);
            if !pick.choose_pending
                && pick.rows[i].state == RowState::Final
                && fallback
                && cur != RowState::Final
            {
                pick.sel = i;
            }

            let finished = !pick.any_pending();
            if pick.choose_pending
                && matches!(pick.rows[pick.sel].state, RowState::Error | RowState::Skip)
            {
                // 指定的渠道失败时保留面板，不能自动交付另一行。
                pick.choose_pending = false;
                pick.suppress_auto_post_process = true;
                pick.expanded = true;
            }
            let auto_choose = (pick.choose_pending && pick.rows[pick.sel].state == RowState::Final)
                .then_some((pick.sel, pick.user_picked));
            (finished, auto_choose, pick.choose_pending)
        };

        if let Some((row_idx, explicitly_chosen)) = auto_choose_row {
            self.commit_row(row_idx, explicitly_chosen);
            return;
        }

        if !self.recording {
            self.remember_candidates();
            if !choose_pending_now {
                self.maybe_schedule_post_wait();
                self.maybe_trigger_post_process(finished);
            }
        }

        // 关键防僵尸窗校验：`maybe_trigger_post_process` 可能已调用 `choose()` 结束并隐藏了 Pick 会话！
        if !matches!(self.session, Session::Pick(_)) {
            return;
        }

        if finished {
            self.timeout_token = self.timeout_token.wrapping_add(1);
            let manual_rec = if let Session::Pick(pick) = &self.session
                && !pick.llm_started
                && !pick.jev_started
                && !pick.user_picked
                && (!pick.sel_remembered
                    || self.settings().vocabulary.terms.iter().any(|t| t.active()))
            {
                let (rows, rep) = self.evaluate_pick_consensus(false, 0.92);
                self.prefer_vocabulary_row(&rows, &rep).or_else(|| {
                    if rows.len() >= 2 && !pick.sel_remembered {
                        rep.recommended_index.and_then(|i| rows.get(i).copied())
                    } else {
                        None
                    }
                })
            } else {
                None
            };
            let mut need_sync = false;
            if let Session::Pick(pick) = &mut self.session {
                pick.choose_pending = false;
                if let Some(rec) = manual_rec {
                    pick.sel = rec;
                    pick.sel_final = false;
                }
                if !pick.llm_started && !pick.jev_started && !pick.expanded {
                    pick.expanded = true;
                    need_sync = true;
                }
            }
            if need_sync {
                self.sync_picking_hook();
            }
        }
        self.emit_pick(None);
    }

    /// 识别超时的精细化处理：单渠道中止会话；多渠道/对比仅将仍未完成的单行标为超时，保留已成功定稿的渠道
    fn on_timeout(&mut self) {
        match &mut self.session {
            Session::Idle => {}
            Session::Single(_) => {
                self.abort(Some("识别超时".into()));
            }
            Session::Compare(_) => {
                self.stop_recording();
                self.timeout_token = self.timeout_token.wrapping_add(1);
                self.abort_recognition();
                let Session::Compare(mut cmp) = std::mem::replace(&mut self.session, Session::Idle)
                else {
                    return;
                };
                for r in &mut cmp.rows {
                    if matches!(r.state, RowState::Listen | RowState::Wait) {
                        r.state = RowState::Error;
                        r.text = "识别超时".into();
                    }
                }
                let _ = self.ui_tx.send(UiEvent::Compare(CompareModel {
                    active: false,
                    recording: false,
                    started_at: Some(cmp.started_at),
                    rows: cmp.rows,
                }));
            }
            Session::Pick(_) => {
                self.abort_recognition();
                let choose_pending_now = {
                    let Session::Pick(pick) = &mut self.session else {
                        return;
                    };
                    for (r, segs) in pick.rows.iter_mut().zip(&mut pick.row_segs) {
                        if matches!(r.state, RowState::Listen | RowState::Wait) {
                            segs.expire_pending();
                            r.state = RowState::Error;
                            r.text = "识别超时".into();
                        }
                    }
                    if pick.choose_pending
                        && matches!(pick.rows[pick.sel].state, RowState::Error | RowState::Skip)
                    {
                        pick.choose_pending = false;
                        if pick.hover_release {
                            pick.suppress_auto_post_process = true;
                        }
                    }
                    pick.choose_pending
                };
                if !choose_pending_now {
                    self.remember_candidates();
                    self.maybe_trigger_post_process(true);
                }
                if !matches!(self.session, Session::Pick(_)) {
                    return;
                }
                if let Session::Pick(pick) = &mut self.session
                    && !pick.llm_started
                    && !pick.jev_started
                {
                    pick.expanded = true;
                }
                self.sync_picking_hook();
                self.emit_pick(None);
            }
        }
    }

    fn check_silence(&mut self, level: f32) {
        if self.recording && self.auto_stop {
            self.silence_clock.update(level, Instant::now());
            if level <= 0.3 {
                self.check_silence_deadline();
            }
        }
    }

    fn on_capture_lost(&mut self) {
        if !self.recording {
            return;
        }
        if let Session::Single(single) = &mut self.session {
            single.capture_lost = true;
            if let Some(typer) = &mut single.typer {
                typer.finish();
            }
        }
        if let Session::Pick(pick) = &mut self.session {
            pick.capture_lost = true;
            pick.choose_pending = false;
            pick.suppress_auto_post_process = true;
            pick.expanded = true;
        }
        // 关闭音频发送端，让识别器正常返回已有内容，沿用停录后的超时清理。
        self.end_inner(false);
        self.hud_error("麦克风连接中断，已停止录音，请检查输入设备");
    }

    fn check_silence_deadline(&mut self) {
        if self.recording
            && self.auto_stop
            && self
                .silence_clock
                .expired(Instant::now(), || self.settings().silence)
        {
            self.end();
        }
    }

    pub(super) fn end(&mut self) {
        self.end_inner(true);
    }

    pub(super) fn end_inner(&mut self, allow_hover_release: bool) {
        if !self.recording {
            return;
        }
        self.stop_recording();
        self.play_sound("processing");

        match &mut self.session {
            Session::Single(s) => {
                let ch = s.channel.clone();
                self.emit_hud(HudKind::Wait, "", &ch);
            }
            Session::Compare(cmp) => {
                cmp.released_at = Some(Instant::now());
                for r in &mut cmp.rows {
                    if r.state == RowState::Listen {
                        r.state = RowState::Wait;
                    }
                }
                self.emit_compare();
            }
            Session::Pick(_) => {
                let mut immediate_action: Option<ImmediatePickAction> = None;
                let (any_pending, choose_pending_now) = {
                    let Session::Pick(pick) = &mut self.session else {
                        return;
                    };
                    pick.released_at = Some(Instant::now());
                    for r in &mut pick.rows {
                        if r.state == RowState::Listen {
                            r.state = RowState::Wait;
                        }
                    }
                    // 按住悬停 · 松手即选（仅由真正松手触发时生效，避免覆盖用户显式点击/回车选行）
                    if allow_hover_release
                        && pick.hover_release
                        && !pick.history_open
                        && let Some(target) = pick.hovered_target
                    {
                        match target {
                            HoverTarget::Final => {
                                if let Some(f) = &pick.finalized
                                    && matches!(
                                        f.state,
                                        FinalizedState::Ready | FinalizedState::Skipped
                                    )
                                {
                                    immediate_action = Some(ImmediatePickAction::ChooseFinal);
                                }
                            }
                            HoverTarget::Row(i) => {
                                if let Some(r) = pick.rows.get(i) {
                                    match r.state {
                                        RowState::Final => {
                                            immediate_action =
                                                Some(ImmediatePickAction::ChooseRow(i));
                                        }
                                        RowState::Wait | RowState::Listen => {
                                            pick.sel_final = false;
                                            pick.sel = i;
                                            pick.user_picked = true;
                                            pick.choose_pending = true;
                                        }
                                        RowState::Error | RowState::Skip => {}
                                    }
                                }
                            }
                        }
                    }
                    (pick.any_pending(), pick.choose_pending)
                };

                if let Some(act) = immediate_action {
                    match act {
                        ImmediatePickAction::ChooseFinal => self.choose_final(Route::Manual),
                        ImmediatePickAction::ChooseRow(i) => self.choose(i),
                    }
                    return;
                }

                if !any_pending {
                    if !choose_pending_now {
                        self.remember_candidates();
                        self.maybe_trigger_post_process(true);
                    }
                    // 防僵尸窗：后处理若已直接选定并隐藏 Pick 窗口，立刻返回绝不再发出 visible=true
                    if !matches!(self.session, Session::Pick(_)) {
                        return;
                    }
                    let mut need_sync = false;
                    if let Session::Pick(pick) = &mut self.session
                        && !pick.llm_started
                        && !pick.jev_started
                        && !pick.expanded
                    {
                        pick.expanded = true;
                        need_sync = true;
                    }
                    if need_sync {
                        self.sync_picking_hook();
                    }
                    self.emit_pick(None);
                    return;
                }

                // 说完自动展开候选面板（除非已开启 LLM 自动上屏或 Jev 自动优选）
                self.maybe_schedule_post_wait();
                // 流式渠道可能在松开录音键前已经返回了足够的定稿。
                if !choose_pending_now
                    && self.settings().llm.wait_sources >= 2
                    && self.settings().llm.is_configured()
                {
                    self.maybe_trigger_post_process(false);
                }
                let auto_silent = self.settings().auto_insert();
                let mut need_sync = false;
                if let Session::Pick(pick) = &mut self.session
                    && !pick.expanded
                    && !auto_silent
                {
                    pick.expanded = true;
                    need_sync = true;
                }
                if need_sync {
                    self.sync_picking_hook();
                }
                self.emit_pick(None);
            }
            Session::Idle => return,
        }

        self.arm_timeout();
    }

    pub(super) fn abort(&mut self, message: Option<String>) {
        if self.session.is_idle() {
            return;
        }
        let was_compare = matches!(self.session, Session::Compare(_));
        let mut compare_snapshot = None;
        let mut restore_front = None;
        match &mut self.session {
            Session::Pick(pick) => {
                restore_front = pick.front.take();
            }
            Session::Compare(cmp) => {
                let reason = message.as_deref().unwrap_or("已取消");
                for pending in cmp
                    .rows
                    .iter_mut()
                    .filter(|row| matches!(row.state, RowState::Listen | RowState::Wait))
                {
                    pending.state = RowState::Error;
                    reason.clone_into(&mut pending.text);
                }
                compare_snapshot = Some((cmp.started_at, cmp.rows.clone()));
            }
            _ => {}
        }

        self.cancel();
        self.trace = None;

        if let Some(f) = restore_front {
            f.activate();
        }
        if was_compare {
            if let Some((started_at, rows)) = compare_snapshot {
                let _ = self.ui_tx.send(UiEvent::Compare(CompareModel {
                    active: false,
                    recording: false,
                    started_at: Some(started_at),
                    rows,
                }));
            }
            return;
        }
        match message {
            Some(m) => {
                self.play_sound("error");
                self.hud_error(&m);
            }
            None => {
                let ch = self.settings().channel.clone();
                self.emit_hud(HudKind::Hidden, "", &ch);
            }
        }
    }

    pub(super) fn cancel(&mut self) {
        self.partial_dirty = false;
        self.generation = self.generation.wrapping_add(1);
        self.recorder_gen = self.recorder_gen.wrapping_add(1);
        self.timeout_token = self.timeout_token.wrapping_add(1);
        self.pending_attach = None;
        self.abort_recognition();
        self.stop_recording();

        let prev = std::mem::replace(&mut self.session, Session::Idle);
        match prev {
            Session::Single(mut s) => {
                if let Some(mut t) = s.typer.take() {
                    t.finish();
                }
            }
            Session::Pick(mut pick) => {
                pick.abort_post_process_tasks();
                self.hk.picking.store(false, Ordering::Release);
                self.hk.set_pick_outside_dismiss(false);
                self.hk.set_pick_card_bounds(None);
                self.emit_pick_hidden(pick.session_id);
            }
            Session::Compare(_) | Session::Idle => {}
        }
    }

    pub(super) fn deliver_text(
        &mut self,
        text: &str,
        provider_id: &str,
        front: Option<pf::FrontApp>,
        is_draft: bool,
        route: Option<Route>,
    ) {
        let trace = self.trace.take();
        // 面板内的听写只写到编辑器，窗口失焦时也不会误发到别的应用
        if is_draft {
            self.send_draft(text, provider_id);
            return;
        }
        let force = self.settings().force_paste_without_target;
        let adjusted = (route.is_some()
            && self.settings().punctuation_mode() == PunctuationMode::Smart)
            .then(|| trim_sentence_end(text))
            .flatten();
        let text_owned = text.to_string();
        let pid_owned = provider_id.to_string();
        let history_epoch = self.history_epoch;
        let new_dictation = route.is_some();
        let tx = self.tx.clone();
        // 已确认的交付按提交顺序进行，取消下一轮录音不会丢弃上一轮的结果。
        self.pending_pastes += 1;
        let timing = trace
            .zip(route)
            .and_then(|(trace, route)| trace.submit(route))
            .map(|submission| (self.ui_tx.clone(), submission));
        let previous = self.last_delivery.take();
        #[cfg(test)]
        let paste_stub = self.paste_stub.clone();
        self.last_delivery = Some(tokio::spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let payload = text_owned.clone();
            let (outcome, adjusted) = tokio::task::spawn_blocking(move || {
                // 只替换平台调用，测试仍经过实际的排队、计时和回执处理。
                #[cfg(test)]
                if let Some(stub) = paste_stub {
                    let (reply, result) = std::sync::mpsc::channel();
                    stub.send((payload, reply)).unwrap();
                    return (result.recv_timeout(Duration::from_secs(5)).unwrap(), None);
                }
                front.map_or((PasteOutcome::Failed, None), |f| {
                    if let Some(adjusted) = adjusted {
                        f.paste_with_caret_context(&payload, force, |context| {
                            adapt_to_context(adjusted, context)
                        })
                    } else {
                        (f.paste(&payload, force), None)
                    }
                })
            })
            .await
            .unwrap_or((PasteOutcome::Failed, None));
            if matches!(outcome, PasteOutcome::Pasted)
                && let Some((ui, submission)) = timing
            {
                let _ = ui.send(UiEvent::Timing(submission.finish()));
            }
            let _ = tx.send(Msg::PasteFinished {
                history_epoch,
                new_dictation,
                text: adjusted.unwrap_or(text_owned),
                provider_id: pid_owned,
                outcome,
            });
        }));
    }

    fn hud_single(&mut self, provider_id: &str) {
        let text = if self.settings().live_text
            && let Session::Single(s) = &self.session
        {
            s.segs.text().to_owned()
        } else {
            String::new()
        };
        let kind = if self.recording {
            HudKind::Listen
        } else {
            HudKind::Wait
        };
        self.emit_hud(kind, text, provider_id);
    }

    fn emit_hud(&mut self, kind: HudKind, text: impl Into<String>, provider_id: &str) {
        self.partial_dirty = false;
        self.hud_token = self.hud_token.wrapping_add(1);
        let provider_name = provider_short(&self.plugins, provider_id);
        let provider_icon = provider_icon(&self.plugins, provider_id);
        let _ = self.ui_tx.send(UiEvent::Hud(HudModel {
            kind,
            text: text.into(),
            provider_id: provider_id.to_string(),
            provider_name,
            provider_icon,
        }));
    }

    fn hud_error(&mut self, msg: &str) {
        let ch = self.settings().channel.clone();
        self.emit_hud(HudKind::Error, msg, &ch);
        self.schedule_hud_hide(2600);
    }

    fn hud_info(&mut self, msg: &str, provider_id: &str, ms: u64) {
        self.emit_hud(HudKind::Info, msg, provider_id);
        self.schedule_hud_hide(ms);
    }

    fn schedule_hud_hide(&self, delay_ms: u64) {
        let token = self.hud_token;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            let _ = tx.send(Msg::HudAutoHide { token });
        });
    }

    fn emit_compare(&mut self) {
        self.partial_dirty = false;
        let Session::Compare(cmp) = &self.session else {
            return;
        };
        let _ = self.ui_tx.send(UiEvent::Compare(CompareModel {
            active: true,
            recording: self.recording,
            started_at: Some(cmp.started_at),
            rows: cmp.rows.clone(),
        }));
    }
}

impl Controller {
    fn reset_runtime(&mut self) {
        self.trace = None;
        self.hk.picking.store(false, Ordering::Release);
        self.hk.set_pick_outside_dismiss(false);
        self.hk.set_pick_card_bounds(None);
        self.hk.stop_record();
        self.meter_token = self.meter_token.wrapping_add(1);
        self.meter_starting = false;
        self.meter_retry_after = None;
        self.hud_token = self.hud_token.wrapping_add(1);
        if let Session::Pick(pick) = &mut self.session {
            pick.abort_post_process_tasks();
        }
        self.session = Session::Idle;
        self.partial_dirty = false;
        self.generation = self.generation.wrapping_add(1);
        self.recorder_gen = self.recorder_gen.wrapping_add(1);
        self.timeout_token = self.timeout_token.wrapping_add(1);
        self.abort_recognition();
        if let Some(rec) = self.recorder.take() {
            drop_recorder_async(rec);
        }
        self.stop_standby();
        self.cancel_speculative();
        self.pending_attach = None;
        if let Some(meter) = self.meter.take() {
            drop_recorder_async(meter);
        }
        self.recording = false;
        self.auto_stop = false;
        if std::mem::take(&mut self.volume_ducked) {
            pf::volume_restore();
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.hk.unavailable.store(true, Ordering::Release);
        self.reset_runtime();
    }
}

enum ImmediatePickAction {
    ChooseFinal,
    ChooseRow(usize),
}

#[cfg(test)]
mod tests {
    mod delivery;
    mod fusion;

    use super::*;
    use oddly_core::jev::JevMode;
    use oddly_core::plugin::builtin_plugins;
    use tokio::sync::mpsc;

    fn make_test_controller(mut s: Settings) -> (Controller, UnboundedReceiver<UiEvent>) {
        // draft 只隔离上屏，选中候选仍会保存 last_pick。将写入限制在测试产物目录。
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            let dir = std::env::current_exe().unwrap().with_extension("test-data");
            oddly_core::util::set_data_dir(dir.clone());
            // 数据目录只能设置一次。若已被其他测试初始化，必须在保存前停止。
            assert_eq!(oddly_core::util::data_dir(), dir);
        });
        s.sound_enabled = false;
        s.mic_preroll = false;
        let plugins = builtin_plugins();
        s.sanitize_with_plugins(&plugins);
        let settings = Arc::new(RwLock::new(s));
        let rev = Arc::new(AtomicU64::new(0));
        let hk = Arc::new(HotShared::default());
        let (tx, _rx) = mpsc::unbounded_channel();
        let (ui_tx, ui_rx) = mpsc::unbounded_channel();
        let cands = Arc::new(RwLock::new(Vec::new()));
        let ctl = Controller::new(settings, rev, plugins, hk, tx, ui_tx, cands);
        (ctl, ui_rx)
    }

    #[tokio::test]
    async fn timing_tracks_valid_preview_once_and_resets_across_segments() {
        let (mut ctl, _) = make_test_controller(Settings::default());
        seed_pick_session(&mut ctl, vec![make_row("a", RowState::Listen, "")], false);
        let mut stats = crate::timing::Statistics::default();
        ctl.handle(Msg::SetTiming(stats.reset(true)));
        ctl.start_timing(false);
        assert!(ctl.trace.is_none(), "draft sessions are excluded");
        let Session::Pick(pick) = &mut ctl.session else {
            unreachable!()
        };
        pick.draft = false;
        ctl.start_timing(false);
        ctl.recording = true;
        ctl.partial("other", 0, "ignored".into());
        ctl.partial("a", 1, "ignored".into());
        ctl.stop_recording();
        let first = ctl
            .trace
            .take()
            .unwrap()
            .submit(Route::Manual)
            .unwrap()
            .finish();
        assert!(stats.push(first));
        ctl.recording = true;
        ctl.start_timing(false);
        ctl.handle(Msg::RecLevel {
            recorder_gen: ctl.recorder_gen,
            level: 0.1,
        });
        ctl.partial("a", 0, "preview".into());
        ctl.stop_recording();
        ctl.start_timing(true);
        ctl.recording = true;
        ctl.stop_recording();
        let second = ctl
            .trace
            .take()
            .unwrap()
            .submit(Route::Manual)
            .unwrap()
            .finish();
        assert!(stats.push(second));
        let (_, group) = stats.groups().next().unwrap();
        for metric in [0, 1] {
            let summary = crate::timing::Summary::for_metric(group, metric);
            assert_eq!(summary.count, 1);
            assert!(summary.last.is_some());
        }
        ctl.start_timing(false);
        ctl.handle(Msg::SetTiming(stats.reset(true)));
        ctl.start_timing(true);
        assert!(
            ctl.trace.is_none(),
            "clearing excludes the entire active utterance"
        );
    }

    #[tokio::test]
    async fn timing_excludes_failed_delivery_without_a_target() {
        let (mut ctl, mut events) = make_test_controller(Settings::default());
        let mut trace = Trace::new(1);
        trace.stop();
        ctl.trace = Some(trace);
        ctl.deliver_text("example", "local", None, false, Some(Route::Paste));
        ctl.last_delivery.take().unwrap().await.unwrap();
        assert!(ctl.trace.is_none());
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn late_levels_cannot_start_the_next_segments_silence_timer() {
        let (mut ctl, mut ui) = make_test_controller(Settings::default());
        ctl.generation = 1;
        ctl.recorder_gen = 2;
        ctl.recording = true;
        ctl.auto_stop = true;
        let level = |recorder_gen| Msg::RecLevel {
            recorder_gen,
            level: 0.8,
        };
        ctl.handle(level(1));
        assert!(!ctl.silence_clock.started);
        assert!(ui.try_recv().is_err());
        ctl.handle(level(2));
        assert!(ctl.silence_clock.started);
        assert!(matches!(ui.try_recv(), Ok(UiEvent::Level(0.8))));
        ctl.stop_recording();
        ctl.handle(level(2));
        assert!(ui.try_recv().is_err());
    }

    #[tokio::test]
    async fn controller_recovers_once_then_disables_hooks_on_repeated_panics() {
        let (mut ctl, mut ui) = make_test_controller(Settings::default());
        let (tx, rx) = mpsc::unbounded_channel();
        ctl.tx = tx.clone();
        let hk = ctl.hk.clone();
        hk.picking.store(true, Ordering::Release);
        hk.set_pick_card_bounds(Some((1, 2, 3, 4)));
        tx.send(Msg::SimulatedFailure).unwrap();
        tx.send(Msg::ClearHistory).unwrap();
        tx.send(Msg::SimulatedFailure).unwrap();
        tokio::time::timeout(Duration::from_secs(2), ctl.supervise(rx))
            .await
            .unwrap();
        assert!(!hk.picking.load(Ordering::Acquire));
        assert!(hk.unavailable.load(Ordering::Acquire));
        assert_eq!(hk.contains_pick_point(2, 3), None);
        let events = std::iter::from_fn(|| ui.try_recv().ok()).collect::<Vec<_>>();
        assert!(events.iter().any(|e| matches!(e, UiEvent::History(_))));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, UiEvent::ControllerStopped))
        );
    }

    fn make_row(id: &str, state: RowState, text: &str) -> Row {
        Row {
            provider_id: id.into(),
            provider_name: id.into(),
            provider_short: id.into(),
            provider_icon: "cloud".into(),
            requires_login: false,
            text: text.into(),
            diff_segs: Vec::new(),
            state,
            ms: None,
        }
    }

    fn seed_pick_session(ctl: &mut Controller, rows: Vec<Row>, hover_release: bool) {
        let mut row_segs: Vec<Segments> = rows.iter().map(|_| Segments::default()).collect();
        for (r, segs) in rows.iter().zip(&mut row_segs) {
            let idx = segs.start();
            if r.state == RowState::Final {
                segs.done(idx, Ok(r.text.clone()), false);
            } else if r.state == RowState::Error {
                segs.done(idx, Err(r.text.clone()), false);
            }
        }
        ctl.generation += 1;
        ctl.pick_session_seq += 1;
        ctl.session = Session::Pick(Box::new(PickSession {
            session_id: ctl.pick_session_seq,
            capture_lost: false,
            draft: true, // 用 draft 模式避免在单测里触碰真实剪贴板与 Win32 SendInput
            started_by_hold: hover_release,
            rows,
            row_segs,
            sel: 0,
            sel_final: false,
            user_picked: false,
            sel_remembered: false,
            choose_pending: false,
            suppress_auto_post_process: false,
            released_at: None,
            front: None,
            expanded: true,
            caret: None,
            hover_release,
            hover_anchor: None,
            hovered_target: None,
            history_open: false,
            history_sel: 0,
            finalized: None,
            post_process_gen: 0,
            post_process_tasks: Vec::new(),
            llm_started: false,
            jev_status: JevStatus::Idle,
            jev_started: false,
            post_wait_scheduled: false,
        }));
    }

    #[tokio::test]
    async fn manual_picks_rank_next_session_only_and_ignore_failed_fallback() {
        let (mut ctl, _rx) = make_test_controller(Settings::default());
        let rows = vec![
            make_row("a", RowState::Final, "甲"),
            make_row("b", RowState::Final, "乙"),
            make_row("c", RowState::Final, "丙"),
        ];
        seed_pick_session(&mut ctl, rows.clone(), false);
        ctl.pick_key(pf::Special::Digit(2));
        assert!(ctl.settings().pick_counts.is_empty());
        ctl.pick_key(pf::Special::Enter);
        ctl.handle(Msg::PickChoose(ctl.pick_session_seq, 1)); // 重复输入不能再次记分
        assert_eq!(ctl.settings().pick_count("b"), 1);
        seed_pick_session(&mut ctl, rows.clone(), true);
        ctl.recording = true;
        ctl.handle(Msg::PickHoverEnter(
            ctl.pick_session_seq,
            HoverTarget::Row(1),
        ));
        ctl.end();
        assert_eq!(ctl.settings().pick_count("b"), 2);

        let mut next = rows.clone();
        ctl.order_candidate_rows(&mut next);
        assert_eq!(
            next.iter()
                .map(|r| r.provider_id.as_str())
                .collect::<Vec<_>>(),
            ["b", "a", "c"]
        );
        let mut skipped = rows.clone();
        skipped[1].state = RowState::Skip;
        ctl.order_candidate_rows(&mut skipped);
        assert_eq!(skipped[2].provider_id, "b");

        let mut waiting = rows.clone();
        waiting[2] = make_row("c", RowState::Wait, "");
        seed_pick_session(&mut ctl, waiting, false);
        ctl.choose(2);
        ctl.done("c", 0, Err("识别失败".into()));
        assert_eq!(ctl.settings().pick_count("c"), 0);
        assert_eq!(ctl.settings().pick_count("a"), 0);

        ctl.save_settings_mut(|s| s.auto_sort_channels = false);
        let mut disabled = rows.clone();
        ctl.order_candidate_rows(&mut disabled);
        assert_eq!(disabled[0].provider_id, "a");
        seed_pick_session(&mut ctl, rows, false);
        ctl.choose(1);
        assert_eq!(ctl.settings().pick_count("b"), 2);
    }

    #[tokio::test]
    async fn vocabulary_learns_only_live_explicit_comparisons() {
        let s = Settings {
            history_enabled: false,
            auto_sort_channels: false,
            vocabulary: crate::vocabulary::Vocabulary {
                learn_from_choices: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let (mut ctl, _) = make_test_controller(s);
        let rows = vec![
            make_row("a", RowState::Final, "打开 OddlyVoice"),
            make_row("b", RowState::Final, "打开奥德利"),
        ];
        seed_pick_session(&mut ctl, rows.clone(), false);
        ctl.commit_row(0, false);
        assert!(ctl.settings().vocabulary.terms.is_empty());
        seed_pick_session(&mut ctl, rows.clone(), false);
        if let Session::Pick(pick) = &mut ctl.session {
            pick.capture_lost = true;
        }
        ctl.choose(0);
        assert!(ctl.settings().vocabulary.terms.is_empty());
        seed_pick_session(&mut ctl, rows.clone(), false);
        ctl.pick_key(pf::Special::Enter);
        ctl.handle(Msg::PickChoose(ctl.pick_session_seq, 0));
        assert_eq!(ctl.settings().vocabulary.terms[0].confirmations, 1);
        seed_pick_session(&mut ctl, rows, true);
        ctl.recording = true;
        ctl.handle(Msg::PickHoverEnter(
            ctl.pick_session_seq,
            HoverTarget::Row(0),
        ));
        ctl.end();
        let terms = &ctl.settings().vocabulary.terms;
        assert_eq!(terms.len(), 1);
        assert_eq!(terms[0].text, "OddlyVoice");
        assert!(terms[0].active());
        assert!(ctl.settings().pick_counts.is_empty());
        assert!(ctl.settings().vocabulary.groq_terms().is_empty());
    }

    #[tokio::test]
    async fn vocabulary_highlight_waits_for_confirmation_and_respects_manual_selection() {
        let mut s = Settings::default();
        s.jev.mode = JevMode::Local;
        s.jev.skip_similar = false;
        s.history_enabled = false;
        let (mut ctl, mut events) = make_test_controller(s);
        let rows = vec![
            make_row(
                "a",
                RowState::Final,
                "请在部署前再次检查 AtlasX 的项目设置并确认服务状态",
            ),
            make_row(
                "b",
                RowState::Final,
                "请在部署前再次检查 AtlasY 的项目设置并确认服务状态",
            ),
        ];
        seed_pick_session(&mut ctl, rows.clone(), false);
        let (_, report) = ctl.evaluate_pick_consensus(false, 0.92);
        let base = report.recommended_index.unwrap();
        let preferred = 1 - base;
        ctl.save_settings_mut(|s| {
            assert!(s.vocabulary.add(["AtlasX", "AtlasY"][preferred].into()));
        });
        ctl.maybe_trigger_post_process(true);
        assert!(matches!(&ctl.session, Session::Pick(p) if p.sel == preferred));
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(event, UiEvent::DraftText { .. }));
        }

        seed_pick_session(&mut ctl, rows, false);
        if let Session::Pick(pick) = &mut ctl.session {
            pick.sel = base;
            pick.user_picked = true;
        }
        ctl.maybe_trigger_post_process(true);
        assert!(matches!(&ctl.session, Session::Pick(p) if p.sel == base));
    }

    #[tokio::test]
    async fn end_with_jev_single_final_does_not_emit_zombie_pick_window() {
        let mut s = Settings::default();
        s.jev.mode = JevMode::Official;
        s.jev.key = "k-test".into();
        let (mut ctl, mut ui_rx) = make_test_controller(s);
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "你好世界"),
                make_row("b", RowState::Error, "网络失败"),
            ],
            false,
        );
        ctl.recording = true;

        ctl.end();

        assert!(ctl.session.is_idle(), "session must transition to Idle");
        assert!(ctl.settings().pick_counts.is_empty());
        let mut last_pick_visible = None;
        while let Ok(ev) = ui_rx.try_recv() {
            if let UiEvent::Pick(p) = ev {
                last_pick_visible = Some(p.visible);
            }
        }
        assert_eq!(
            last_pick_visible,
            Some(false),
            "last Pick event must hide window, never re-show zombie panel"
        );
    }

    #[tokio::test]
    async fn on_llm_done_respects_user_picked_row_instead_of_auto_inserting_final() {
        let mut s = Settings::default();
        s.llm.enabled = true;
        s.llm.auto_insert = true;
        s.llm.base_url = "https://api.example.com".into();
        s.llm.api_key = "sk-test".into();
        s.llm.model = "gpt-4o-mini".into();
        let (mut ctl, _ui_rx) = make_test_controller(s);
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "第一路"),
                make_row("b", RowState::Final, "第二路"),
            ],
            false,
        );
        // 用户按数字键 2 选中了第二路（sel=1, sel_final=false, user_picked=true）
        ctl.pick_key(oddly_platform::Special::Digit(2));
        if let Session::Pick(pick) = &ctl.session {
            assert_eq!(pick.sel, 1);
            assert!(pick.user_picked);
            assert!(!pick.sel_final);
        }

        ctl.on_llm_done(
            0,
            Ok(oddly_core::llm::FusionOutcome::Fused {
                text: "融合结果".into(),
                ms: 120,
                model: "gpt-4o-mini".into(),
                usage: None,
            }),
        );

        // 用户已手选其他渠道时，LLM 定稿完成不应强行自动上屏并关闭面板
        assert!(
            matches!(ctl.session, Session::Pick(_)),
            "must keep Pick panel open when user explicitly picked another row"
        );
        if let Session::Pick(pick) = &ctl.session {
            assert_eq!(pick.sel, 1);
            assert!(!pick.sel_final);
        }
    }

    #[tokio::test]
    async fn partial_refresh_coalesces_and_final_never_waits_for_tick() {
        let (mut ctl, mut rx) = make_test_controller(Settings::default());
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Wait, ""),
                make_row("b", RowState::Wait, ""),
            ],
            false,
        );
        ctl.partial("a", 0, "你".into());
        ctl.partial("b", 0, "另一行".into());
        ctl.partial("a", 0, "你好".into());
        assert!(rx.try_recv().is_err());
        ctl.flush_partial();
        let UiEvent::Pick(model) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(model.rows[0].text, "你好");
        assert_eq!(model.rows[1].text, "另一行");
        ctl.partial("a", 0, "你好".into());
        ctl.flush_partial();
        assert!(rx.try_recv().is_err());
        ctl.partial("a", 0, "你好世".into());
        ctl.done("a", 0, Ok("你好世界".into()));
        let UiEvent::Pick(model) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(model.rows[0].text, "你好世界");
        assert_eq!(model.rows[0].state, RowState::Final);
        assert!(!model.rows[0].diff_segs.is_empty());
        ctl.flush_partial();
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn drafts_require_one_receipt_and_clearing_invalidates_old_receipts() {
        let (mut ctl, mut rx) = make_test_controller(Settings::default());
        ctl.send_draft("一", "a");
        let Ok(UiEvent::DraftText { id, .. }) = rx.try_recv() else {
            panic!()
        };
        assert!(ctl.history.is_empty());
        ctl.handle(Msg::DraftFinished { id, inserted: true });
        ctl.handle(Msg::DraftFinished {
            id,
            inserted: false,
        });
        assert_eq!(ctl.history.len(), 1);
        assert_eq!(ctl.history.get(0).unwrap().delivery, Delivery::Draft);
        ctl.send_draft("二", "a");
        ctl.finish_draft(ctl.draft_seq, false);
        assert_eq!(ctl.history.get(0).unwrap().delivery, Delivery::Incomplete);
        ctl.send_draft("三", "a");
        ctl.handle(Msg::ClearHistory);
        ctl.finish_draft(ctl.draft_seq, true);
        assert!(ctl.history.is_empty());
        ctl.cached_settings.history_enabled = false;
        ctl.send_draft("四", "a");
        ctl.finish_draft(ctl.draft_seq, false);
        assert!(ctl.history.is_empty());
        assert!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .any(|ev| matches!(ev, UiEvent::RecoverDraft(s) if s == "四"))
        );
    }

    #[tokio::test]
    async fn bounded_slow_channel_fails_without_stalling_fast_channel() {
        let (slow_tx, mut slow_rx, mut slow_overflow) = oddly_core::audio_channel();
        let (fast_tx, mut fast_rx, fast_overflow) = oddly_core::audio_channel();
        let frame: oddly_core::AudioFrame = Arc::from([1i16; 320]);
        for _ in 0..oddly_core::AUDIO_QUEUE_FRAMES {
            assert!(slow_tx.send(frame.clone()));
            assert!(fast_tx.send(frame.clone()));
            let got = fast_rx.recv().await.unwrap();
            assert_eq!(got.len(), 320);
        }
        assert!(!slow_tx.send(frame.clone()));
        assert!(fast_tx.send(frame));
        assert!(!fast_overflow.occurred());
        assert!(fast_rx.recv().await.is_some());
        assert!(
            tokio::time::timeout(Duration::from_millis(10), slow_overflow.wait())
                .await
                .is_ok()
        );
        assert!(slow_rx.recv().await.is_some());
    }

    #[tokio::test]
    async fn single_capture_loss_does_not_paste_truncated_text() {
        let (mut ctl, _rx) = make_test_controller(Settings::default());
        ctl.cached_settings.sound_enabled = false;
        let mut segs = Segments::default();
        let seg = segs.start();
        ctl.session = Session::Single(SingleSession {
            capture_lost: false,
            channel: "a".into(),
            front: None,
            draft: false,
            started_by_hold: true,
            typer: None,
            punctuation: StreamingPunctuation::default(),
            segs,
        });
        ctl.recording = true;
        ctl.on_capture_lost();
        ctl.done("a", seg, Ok("只说了一半".into()));
        assert!(ctl.last_delivery.is_none());
        assert_eq!(ctl.history.get(0).unwrap().delivery, Delivery::Incomplete);
    }

    #[tokio::test]
    async fn interrupted_stream_preserves_complete_text_without_reporting_success() {
        for enabled in [true, false] {
            let (mut ctl, mut rx) = make_test_controller(Settings {
                history_enabled: enabled,
                ..Settings::default()
            });
            let mut typer = Typer::default();
            typer.finish(); // 模拟已中断的上屏，后续不调用任何系统输入接口。
            let mut segs = Segments::default();
            let seg = segs.start();
            ctl.session = Session::Single(SingleSession {
                capture_lost: false,
                channel: "a".into(),
                front: None,
                draft: false,
                started_by_hold: false,
                typer: Some(typer),
                punctuation: StreamingPunctuation::default(),
                segs,
            });
            ctl.done("a", seg, Ok("完整文字".into()));
            if enabled {
                let item = ctl.history.get(0).unwrap();
                assert_eq!(item.text, "完整文字");
                assert_eq!(item.delivery, Delivery::Incomplete);
            } else {
                assert!(ctl.history.is_empty());
                assert!(
                    matches!(rx.try_recv(), Ok(UiEvent::DraftText { text: s, .. }) if s == "完整文字")
                );
            }
        }
    }

    #[tokio::test]
    async fn timed_out_channel_can_finish_a_new_segment() {
        let (mut ctl, _rx) = make_test_controller(Settings::default());
        seed_pick_session(&mut ctl, vec![make_row("a", RowState::Wait, "")], false);
        // 两段仍在等待，第一个没有定稿，第二个只有临时文本。
        let Session::Pick(pick) = &mut ctl.session else {
            panic!("expected pick");
        };
        let pending = pick.row_segs[0].start();
        ctl.partial("a", pending, "临时文本".into());
        ctl.on_timeout();

        // 只模拟续录添加分段和松手，避免启动真实麦克风。
        let Session::Pick(pick) = &mut ctl.session else {
            panic!("expected pick");
        };
        let next = pick.row_segs[0].start();
        pick.rows[0].state = RowState::Wait;
        ctl.done("a", next, Ok("续录成功".into()));
        let Session::Pick(pick) = &ctl.session else {
            panic!("expected pick");
        };
        assert_eq!(pick.rows[0].state, RowState::Final);
        assert_eq!(pick.rows[0].text, "续录成功");
    }

    #[tokio::test]
    async fn late_callbacks_after_timeout_preserve_previous_final_text() {
        let (mut ctl, _rx) = make_test_controller(Settings::default());
        seed_pick_session(
            &mut ctl,
            vec![make_row("a", RowState::Final, "此前定稿")],
            false,
        );
        let Session::Pick(pick) = &mut ctl.session else {
            panic!("expected pick");
        };
        let pending = pick.row_segs[0].start();
        pick.rows[0].state = RowState::Wait;
        ctl.on_timeout();
        ctl.partial("a", pending, "迟到草稿".into());
        ctl.done("a", pending, Ok("迟到结果".into()));
        let Session::Pick(pick) = &ctl.session else {
            panic!("expected pick");
        };
        assert_eq!(pick.rows[0].state, RowState::Error);
        assert_eq!(pick.rows[0].text, "识别超时");
        assert_eq!(pick.row_segs[0].text(), "此前定稿");
    }

    #[tokio::test]
    async fn editor_waits_for_all_channels_and_falls_back_to_manual_on_missing_service() {
        let mut settings = Settings::default();
        settings.jev.mode = JevMode::Edit;
        settings.jev.editors[0] = "removed".into();
        let (mut ctl, mut ui) = make_test_controller(settings);
        let (tx, mut rx) = mpsc::unbounded_channel();
        ctl.tx = tx;
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "下午三点开会"),
                make_row("b", RowState::Error, "识别失败"),
                make_row("c", RowState::Final, "下午三点开会"),
                make_row("d", RowState::Wait, ""),
            ],
            false,
        );
        ctl.maybe_schedule_post_wait();
        ctl.maybe_trigger_post_process(true);
        assert!(
            matches!(&ctl.session, Session::Pick(p) if !p.jev_started && !p.post_wait_scheduled)
        );
        ctl.done("d", 0, Ok("下午四点开会".into()));
        let msg = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(&msg, Msg::JevDone { res: Err(_), cand_rows, .. } if cand_rows == &[0, 2, 3])
        );
        ctl.handle(msg);
        assert!(
            matches!(&ctl.session, Session::Pick(p) if p.jev_status == JevStatus::Failed && p.expanded && p.sel != 1)
        );
        while let Ok(event) = ui.try_recv() {
            assert!(!matches!(event, UiEvent::DraftText { .. }));
        }
    }

    #[tokio::test]
    async fn editor_delivers_the_selected_original_once_across_a_failed_channel() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut plugin = builtin_plugins().remove(0);
        plugin.manifest.permissions.domains = vec!["127.0.0.1".into()];
        plugin.manifest.text_selection = Some(oddly_core::plugin::TextSelection {
            url: format!("http://{}/edit", listener.local_addr().unwrap()),
            model: "test".into(),
            api_key: String::new(),
        });
        let mut settings = Settings::default();
        settings.jev.mode = JevMode::Edit;
        settings.jev.editors[0] = plugin.manifest.editor_id().unwrap();
        let (mut ctl, mut ui) = make_test_controller(settings);
        ctl.plugins = vec![plugin];
        let (tx, mut rx) = mpsc::unbounded_channel();
        ctl.tx = tx;
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "下午三点开灰"),
                make_row("b", RowState::Error, "识别失败"),
                make_row("c", RowState::Final, "下午三点开会"),
            ],
            false,
        );
        ctl.maybe_trigger_post_process(true);
        ctl.maybe_trigger_post_process(true);
        let event = tokio::time::timeout(Duration::from_secs(3), async {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            let mut used = 0;
            loop {
                let n = conn.read(&mut buffer[used..]).await.unwrap();
                assert!(n > 0);
                used += n;
                if let Some(body) = String::from_utf8_lossy(&buffer[..used])
                    .split_once("\r\n\r\n")
                    .map(|(_, s)| s)
                    && let Ok(json) = serde_json::from_str::<serde_json::Value>(body)
                {
                    assert_eq!(
                        json["messages"][1]["content"],
                        r#"["下午三点开灰","下午三点开会"]"#
                    );
                    break;
                }
            }
            let response = r#"{"choices":[{"message":{"content":"2"}}]}"#;
            conn.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{response}",
                    response.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            rx.recv().await.unwrap()
        })
        .await
        .unwrap();
        ctl.handle(event);
        let mut texts = Vec::new();
        while let Ok(event) = ui.try_recv() {
            if let UiEvent::DraftText { text, .. } = event {
                texts.push(text);
            }
        }
        assert_eq!(texts, ["下午三点开会"]);
        assert_eq!(ctl.settings().last_pick.as_deref(), Some("c"));
    }

    #[tokio::test]
    async fn editor_skips_identical_results_and_leaves_manual_mode_untouched() {
        for automatic in [false, true] {
            let mut settings = Settings::default();
            settings.jev.mode = JevMode::Edit;
            if automatic {
                settings.jev.editors[0] = "unused".into();
            }
            let (mut ctl, mut ui) = make_test_controller(settings);
            seed_pick_session(
                &mut ctl,
                vec![
                    make_row("a", RowState::Final, "一致"),
                    make_row("b", RowState::Final, "一致"),
                ],
                false,
            );
            ctl.maybe_trigger_post_process(true);
            let mut texts = Vec::new();
            while let Ok(event) = ui.try_recv() {
                if let UiEvent::DraftText { text, .. } = event {
                    texts.push(text);
                }
            }
            if automatic {
                assert_eq!(texts, ["一致"]);
            } else {
                assert!(texts.is_empty());
                assert!(matches!(&ctl.session, Session::Pick(p) if !p.jev_started));
            }
        }
    }

    #[tokio::test]
    async fn manual_lock_ignores_in_flight_jev_result() {
        let mut s = Settings::default();
        s.jev.mode = JevMode::Official;
        s.jev.key = "k-test".into();
        let (mut ctl, mut rx) = make_test_controller(s);
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "第一路"),
                make_row("b", RowState::Final, "第二路"),
                make_row("c", RowState::Wait, ""),
            ],
            false,
        );
        // 前两路已满足优选阈值，模拟已发出的请求，无需联网。
        let Session::Pick(pick) = &mut ctl.session else {
            panic!("expected pick");
        };
        pick.jev_started = true;
        pick.jev_status = JevStatus::Busy;
        let post_gen = pick.post_process_gen;
        ctl.handle(Msg::PickChoose(ctl.pick_session_seq, 2));
        ctl.handle(Msg::JevDone {
            generation: ctl.generation,
            post_gen,
            res: Ok(oddly_core::jev::JevPickResult {
                index: 0,
                text: "第一路".into(),
                ms: 10,
                alias: String::new(),
                key: String::new(),
                confidence: Some(0.9),
                margin: Some(0.8),
                abstained: false,
            }),
            cand_rows: vec![0, 1],
            fallback_row: Some(0),
        });
        assert!(matches!(&ctl.session, Session::Pick(p) if p.choose_pending && p.sel == 2));
        ctl.done("c", 0, Ok("第三路".into()));
        let mut delivered = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let UiEvent::DraftText { text, .. } = event {
                delivered.push(text);
            }
        }
        assert_eq!(delivered, ["第三路"]);
        assert_eq!(ctl.settings().pick_count("c"), 1);
        assert_eq!(ctl.settings().pick_counts.len(), 1);
    }

    #[tokio::test]
    async fn per_row_timeout_keeps_completed_channels_usable() {
        let (mut ctl, _ui_rx) = make_test_controller(Settings::default());
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "已完成通道"),
                make_row("b", RowState::Wait, ""),
            ],
            false,
        );
        ctl.on_timeout();
        let Session::Pick(pick) = &ctl.session else {
            panic!("Pick session should stay open with completed rows");
        };
        assert_eq!(pick.rows[0].state, RowState::Final);
        assert_eq!(pick.rows[0].text, "已完成通道");
        assert_eq!(pick.rows[1].state, RowState::Error);
        assert_eq!(pick.rows[1].text, "识别超时");
    }

    #[tokio::test]
    async fn hover_lock_error_suppresses_auto_post_process_takeover() {
        let mut s = Settings::default();
        s.jev.mode = JevMode::Official;
        s.jev.key = "k-test".into();
        let (mut ctl, _ui_rx) = make_test_controller(s);
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "通道A"),
                make_row("b", RowState::Wait, ""),
            ],
            true,
        );
        if let Session::Pick(pick) = &mut ctl.session {
            pick.sel = 1;
            pick.choose_pending = true;
            pick.user_picked = true;
        }
        ctl.recording = false;

        // 悬停锁定的通道 b 最终失败：不应自动上屏通道 A，应保留面板让用户手动选
        ctl.done("b", 0, Err("连接断开".into()));
        let Session::Pick(pick) = &ctl.session else {
            panic!("must not auto-paste channel A when hover-locked channel B failed");
        };
        assert!(pick.suppress_auto_post_process);
        assert!(!pick.choose_pending);
    }

    #[tokio::test]
    async fn choose_pending_row_ignores_stale_hovered_target() {
        let (mut ctl, mut ui_rx) = make_test_controller(Settings::default());
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "通道A"),
                make_row("b", RowState::Listen, ""),
            ],
            true,
        );
        if let Session::Pick(pick) = &mut ctl.session {
            pick.hovered_target = Some(HoverTarget::Row(0));
        }
        ctl.recording = true;

        // 用户显式选择仍在转写的通道 B，不应被 hovered_target(Row(0)) 抢走直接上屏通道 A
        ctl.choose(1);
        let Session::Pick(pick) = &ctl.session else {
            panic!("should wait for row 1 instead of immediately delivering hovered row 0");
        };
        assert_eq!(pick.sel, 1);
        assert!(pick.choose_pending);
        while let Ok(ev) = ui_rx.try_recv() {
            assert!(
                !matches!(ev, UiEvent::DraftText { .. }),
                "must not deliver hovered row 0"
            );
        }
    }

    #[tokio::test]
    async fn press_cancel_pause_and_speculative_timeout_clear_pending_capture_state() {
        let (mut ctl, _ui_rx) = make_test_controller(Settings::default());
        // 模拟一条在途的临时预采（不触碰真实麦克风）
        ctl.speculative_token = 7;
        ctl.speculative = Some(SpeculativeCapture::Starting {
            token: 7,
            mic_setting: String::new(),
        });

        // PressCancel 应立即作废该预采并推进 token，防止迟到回调留下悬空流
        ctl.hot(HotEvent::PressCancel);
        assert!(ctl.speculative.is_none());
        assert_eq!(ctl.speculative_token, 8);

        // 模拟超时的临时预采（无 pending_attach 时）应被安全清理
        ctl.speculative_token = 12;
        ctl.speculative = Some(SpeculativeCapture::Starting {
            token: 12,
            mic_setting: String::new(),
        });
        ctl.handle(Msg::SpeculativeTimeout { token: 12 });
        assert!(ctl.speculative.is_none());
        assert_eq!(ctl.speculative_token, 13);

        // 若 pending_attach 正在等待该 token，SpeculativeTimeout 不得误杀
        let (audio_tx, _audio_rx, _) = oddly_core::audio_channel();
        ctl.speculative_token = 20;
        ctl.speculative = Some(SpeculativeCapture::Starting {
            token: 20,
            mic_setting: String::new(),
        });
        ctl.pending_attach = Some(PendingAttach {
            generation: 1,
            recorder_gen: 1,
            is_resume: false,
            speculative_token: 20,
            audio_tx,
        });
        ctl.handle(Msg::SpeculativeTimeout { token: 20 });
        assert!(ctl.speculative.is_some());
        assert_eq!(ctl.speculative_token, 20);

        // Pause 必须中止会话、清空预采并递增热备 token
        let prev_sb = ctl.standby_token;
        ctl.standby_skipped_bt = true;
        ctl.handle(Msg::Pause);
        assert!(ctl.speculative.is_none());
        assert_ne!(ctl.standby_token, prev_sb);

        // Unpause 应清除蓝牙跳过标记（因为测试控制器 mic_preroll=false，不会打开真实硬件）
        ctl.handle(Msg::Unpause);
        assert!(!ctl.standby_skipped_bt);
        assert!(ctl.standby_retry_after.is_none());
    }

    #[tokio::test]
    async fn capture_loss_stops_hold_and_retains_candidates_without_auto_commit() {
        let (mut ctl, _rx) = make_test_controller(Settings::default());
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "可用片段"),
                make_row("b", RowState::Listen, ""),
            ],
            true,
        );
        ctl.recording = true;
        ctl.on_capture_lost();
        let token = ctl.timeout_token;
        ctl.on_capture_lost();
        assert_eq!(ctl.timeout_token, token);
        assert!(!ctl.recording);
        assert!(
            matches!(&ctl.session, Session::Pick(p) if p.suppress_auto_post_process
            && p.expanded && p.rows[0].text == "可用片段" && p.rows[1].state == RowState::Wait)
        );
    }

    #[tokio::test]
    async fn partial_votes_and_expired_wait_leave_manual_choices() {
        for mode in [JevMode::Local, JevMode::Official] {
            for skip in [false, true] {
                let mut s = Settings::default();
                s.jev.mode = mode;
                s.jev.key = "test".into();
                s.jev.skip_similar = skip;
                let (mut ctl, mut rx) = make_test_controller(s);
                seed_pick_session(
                    &mut ctl,
                    vec![
                        make_row("a", RowState::Final, "第一条"),
                        make_row("b", RowState::Wait, ""),
                        make_row("c", RowState::Wait, ""),
                        make_row("d", RowState::Wait, ""),
                    ],
                    false,
                );
                let Session::Pick(pick) = &mut ctl.session else {
                    panic!()
                };
                pick.expanded = false;
                ctl.handle(Msg::PostWaitExpired {
                    generation: ctl.generation,
                    post_gen: 0,
                });
                assert!(matches!(rx.try_recv(), Ok(UiEvent::Pick(p)) if p.expanded));
                ctl.done("b", 0, Ok("第一条".into()));
                ctl.maybe_trigger_post_process(true);
                assert!(matches!(&ctl.session, Session::Pick(p) if p.expanded));
            }
        }
    }

    #[tokio::test]
    async fn local_close_transcripts_respect_auto_insert_and_late_votes() {
        let expected = "慢渠道等待上限，默认2.5秒，有点太久了吧。";
        let late = "慢渠道等待上线，默认2.5秒，有点太久了吧。";
        for (auto, manual) in [(true, false), (false, false), (true, true)] {
            let mut s = Settings::default();
            s.llm.enabled = true; // Legacy toggle with no credentials.
            s.set_auto_insert(true);
            assert_eq!(s.jev.mode, JevMode::Local);
            assert!(!s.llm.enabled);
            s.set_auto_insert(auto);
            let (mut ctl, mut ui) = make_test_controller(s);
            seed_pick_session(
                &mut ctl,
                vec![
                    make_row("a", RowState::Wait, ""),
                    make_row(
                        "b",
                        RowState::Final,
                        "慢渠道等待上限默认2.5秒，有点太久了吧",
                    ),
                    make_row("c", RowState::Final, "慢渠道等待上线默认2.5秒有点太久了吧"),
                    make_row("d", RowState::Final, expected),
                    make_row(
                        "e",
                        RowState::Final,
                        "慢渠道等待上线，默认 2.5 秒，有点太久了吧？",
                    ),
                ],
                false,
            );
            ctl.maybe_trigger_post_process(true);
            assert!(matches!(&ctl.session, Session::Pick(p) if p.expanded));
            if manual {
                ctl.pick_key(pf::Special::Digit(3));
            }
            ctl.done("a", 0, Ok(late.into()));
            if manual || !auto {
                assert!(
                    matches!(&ctl.session, Session::Pick(p) if p.expanded && p.sel == if manual {2} else {3})
                );
                assert!(
                    !std::iter::from_fn(|| ui.try_recv().ok())
                        .any(|ev| matches!(ev, UiEvent::DraftText { .. }))
                );
                ctl.pick_key(pf::Special::Enter);
            }
            assert!(ctl.session.is_idle());
            let sent: Vec<_> = std::iter::from_fn(|| ui.try_recv().ok())
                .filter_map(|ev| match ev {
                    UiEvent::DraftText { text, .. } => Some(text),
                    _ => None,
                })
                .collect();
            assert_eq!(
                sent,
                [if manual {
                    "慢渠道等待上线默认2.5秒有点太久了吧"
                } else {
                    expected
                }]
            );
        }
    }

    #[tokio::test]
    async fn local_fusion_waits_for_enter_when_auto_insert_is_off() {
        let mut s = Settings::default();
        s.jev.mode = JevMode::Local;
        s.set_auto_insert(false);
        let (mut ctl, mut ui) = make_test_controller(s);
        seed_pick_session(
            &mut ctl,
            vec![
                make_row(
                    "a",
                    RowState::Final,
                    "请帮我用 Codex 修改一下给他布上面的语音项目。",
                ),
                make_row(
                    "b",
                    RowState::Final,
                    "请帮我用扣带克斯修改一下 GitHub 上面的语音项目。",
                ),
                make_row(
                    "c",
                    RowState::Final,
                    "请帮我用 Codex 修改一下 GitHub 上面的语音项木。",
                ),
            ],
            false,
        );
        ctl.maybe_trigger_post_process(true);
        assert!(matches!(&ctl.session, Session::Pick(p) if p.expanded && p.sel_final));
        assert!(
            !std::iter::from_fn(|| ui.try_recv().ok())
                .any(|ev| matches!(ev, UiEvent::DraftText { .. }))
        );
        ctl.pick_key(pf::Special::Enter);
        assert!(std::iter::from_fn(|| ui.try_recv().ok()).any(|ev| matches!(ev, UiEvent::DraftText { text, .. } if text == "请帮我用 Codex 修改一下 GitHub 上面的语音项目。")));
    }

    #[tokio::test]
    async fn local_finalize_merges_complementary_results_once_after_release() {
        let mut s = Settings::default();
        s.jev.mode = JevMode::Local;
        s.history_enabled = false;
        let (mut ctl, mut ui) = make_test_controller(s);
        let texts = [
            "请帮我用 Codex 修改一下给他布上面的语音项目。",
            "请帮我用扣带克斯修改一下 GitHub 上面的语音项目。",
            "请帮我用 Codex 修改一下 GitHub 上面的语音项木。",
        ];
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, texts[0]),
                make_row("b", RowState::Final, texts[1]),
                make_row("c", RowState::Final, texts[2]),
                make_row("d", RowState::Wait, ""),
                make_row("e", RowState::Wait, ""),
            ],
            true,
        );
        ctl.recording = true;
        ctl.maybe_trigger_post_process(true);
        assert!(matches!(&ctl.session, Session::Pick(p) if !p.jev_started));
        ctl.recording = false;
        ctl.maybe_trigger_post_process(false);
        assert!(matches!(&ctl.session, Session::Pick(p) if !p.jev_started));
        ctl.done("d", 0, Ok(texts[0].into()));
        ctl.done("e", 0, Ok(texts[1].into()));
        assert!(ctl.session.is_idle());
        ctl.done("e", 0, Ok("迟到结果".into()));
        let delivered: Vec<_> = std::iter::from_fn(|| ui.try_recv().ok())
            .filter_map(|event| match event {
                UiEvent::DraftText { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(
            delivered,
            ["请帮我用 Codex 修改一下 GitHub 上面的语音项目。"]
        );
    }

    #[tokio::test]
    async fn local_finalize_needs_a_majority_of_enabled_channels() {
        let mut s = Settings::default();
        s.jev.mode = JevMode::Local;
        let (mut ctl, mut ui) = make_test_controller(s);
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "请检查项目设置。"),
                make_row("b", RowState::Final, "请检查项目设置。"),
                make_row("c", RowState::Wait, ""),
                make_row("d", RowState::Wait, ""),
                make_row("e", RowState::Wait, ""),
            ],
            false,
        );
        ctl.maybe_trigger_post_process(false);
        assert!(matches!(&ctl.session, Session::Pick(p) if !p.jev_started));
        let generation = ctl.generation;
        if let Session::Pick(pick) = &mut ctl.session {
            pick.abort_post_process_tasks();
        }
        ctl.handle(Msg::PostWaitExpired {
            generation,
            post_gen: 0,
        });
        assert!(matches!(&ctl.session, Session::Pick(p) if !p.jev_started));
        ctl.on_timeout();
        assert!(matches!(&ctl.session, Session::Pick(p)
            if p.jev_status == JevStatus::LowConfidence && p.expanded));
        assert!(
            !std::iter::from_fn(|| ui.try_recv().ok())
                .any(|event| matches!(event, UiEvent::DraftText { .. }))
        );
    }

    #[tokio::test]
    async fn local_question_agreement_keeps_punctuation_and_respects_quorum() {
        let question = "测试现在本地处理效果怎么样？";
        let bare = "测试现在本地处理效果怎么样";
        let nas = "测试一下 NAS 本地处理效果怎么样？";
        let mut s = Settings::default();
        s.jev.mode = JevMode::Local;
        assert!(s.vocabulary.add("NAS".into()));
        let (mut ctl, mut ui) = make_test_controller(s.clone());
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, question),
                make_row("b", RowState::Final, question),
                make_row("c", RowState::Final, bare),
                make_row("d", RowState::Final, "Sorcerers在ness本地处理效果"),
                make_row("e", RowState::Final, "梁"),
                make_row("f", RowState::Error, "测试连接失败"),
                make_row("g", RowState::Error, "识别超时"),
                make_row("h", RowState::Final, nas),
            ],
            false,
        );
        ctl.maybe_trigger_post_process(false);
        assert!(matches!(&ctl.session, Session::Pick(p)
            if p.rows[p.sel].text == question && p.expanded && p.jev_status == JevStatus::LowConfidence));
        assert!(
            !std::iter::from_fn(|| ui.try_recv().ok())
                .any(|event| matches!(event, UiEvent::DraftText { .. }))
        );

        let (mut ctl, mut ui) = make_test_controller(s);
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, question),
                make_row("b", RowState::Final, question),
                make_row("c", RowState::Final, bare),
                make_row("d", RowState::Wait, ""),
                make_row("e", RowState::Wait, ""),
            ],
            false,
        );
        ctl.maybe_trigger_post_process(false);
        assert!(ctl.session.is_idle());
        ctl.done("d", 0, Ok(nas.into()));
        let delivered: Vec<_> = std::iter::from_fn(|| ui.try_recv().ok())
            .filter_map(|event| match event {
                UiEvent::DraftText { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(delivered, [question]);
    }

    #[tokio::test]
    async fn local_finalize_leaves_sensitive_differences_for_manual_choice() {
        for (majority, minority) in [
            ("请在下午三点前提交材料。", "请在下午五点前提交材料。"),
            ("请确认可以提交这份申请。", "请确认不可以提交这份申请。"),
        ] {
            let mut s = Settings::default();
            s.jev.mode = JevMode::Local;
            let (mut ctl, mut ui) = make_test_controller(s);
            seed_pick_session(
                &mut ctl,
                vec![
                    make_row("a", RowState::Final, majority),
                    make_row("b", RowState::Final, majority),
                    make_row("c", RowState::Final, minority),
                ],
                false,
            );
            ctl.maybe_trigger_post_process(false);
            assert!(matches!(&ctl.session, Session::Pick(p)
                if p.jev_status == JevStatus::LowConfidence && p.expanded));
            assert!(
                !std::iter::from_fn(|| ui.try_recv().ok())
                    .any(|event| matches!(event, UiEvent::DraftText { .. }))
            );
            ctl.choose(2);
            ctl.done("c", 0, Ok(majority.into()));
            let delivered: Vec<_> = std::iter::from_fn(|| ui.try_recv().ok())
                .filter_map(|event| match event {
                    UiEvent::DraftText { text, .. } => Some(text),
                    _ => None,
                })
                .collect();
            assert_eq!(delivered, [minority]);
        }
    }

    #[tokio::test]
    async fn navigation_blocks_local_and_late_remote_commits() {
        let mut s = Settings::default();
        s.jev.mode = JevMode::Local;
        s.jev.skip_similar = true;
        let (mut ctl, mut rx) = make_test_controller(s);
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "第一条"),
                make_row("b", RowState::Final, "第二条"),
                make_row("c", RowState::Final, "第一条"),
            ],
            false,
        );
        ctl.pick_key(pf::Special::Down);
        ctl.maybe_trigger_post_process(true);
        ctl.on_jev_done(
            0,
            Ok(oddly_core::jev::JevPickResult {
                index: 0,
                text: "第一条".into(),
                ms: 1,
                alias: "test".into(),
                key: String::new(),
                confidence: Some(0.99),
                margin: Some(0.95),
                abstained: false,
            }),
            vec![0, 1],
            Some(0),
        );
        assert!(matches!(&ctl.session, Session::Pick(p) if p.sel == 1));
        ctl.pick_key(pf::Special::Enter);
        let mut sent = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let UiEvent::DraftText { text, .. } = ev {
                sent.push(text);
            }
        }
        assert_eq!(sent, ["第二条"]);
    }

    #[tokio::test]
    async fn stale_clicks_and_receipts_cannot_restore_cleared_history() {
        let (mut ctl, _rx) = make_test_controller(Settings::default());
        seed_pick_session(
            &mut ctl,
            vec![make_row("a", RowState::Final, "新结果")],
            false,
        );
        let session = ctl.pick_session_seq;
        ctl.handle(Msg::PickChoose(session - 1, 0));
        ctl.remember_candidates();
        assert_eq!(ctl.last_multi_candidates.read().unwrap().len(), 1);
        ctl.record_history("旧结果", "a", Delivery::Sent);
        let id = ctl.history.get(0).unwrap().id;
        ctl.pick_key(pf::Special::Tab);
        ctl.handle(Msg::PickChoose(session, 0));
        assert!(matches!(&ctl.session, Session::Pick(p) if p.history_open));
        let history_epoch = ctl.history_epoch;
        ctl.handle(Msg::ClearHistory);
        ctl.handle(Msg::PasteFinished {
            history_epoch,
            new_dictation: true,
            text: "旧回执".into(),
            provider_id: "a".into(),
            outcome: PasteOutcome::Pasted,
        });
        assert!(ctl.history.is_empty());
        ctl.record_history("新历史", "a", Delivery::Sent);
        ctl.handle(Msg::PickHistory(session, id));
        assert!(matches!(&ctl.session, Session::Pick(p) if p.history_open));
        ctl.cached_settings.history_enabled = false;
        ctl.remember_candidates();
        assert!(ctl.last_multi_candidates.read().unwrap().is_empty());
    }

    #[tokio::test]
    async fn jev_exact_and_high_consensus_commits_locally_without_network() {
        let mut s = Settings::default();
        s.jev.mode = JevMode::Official;
        // 故意不配可用端点，验证命中高共识时完全不发网络请求直接 0ms 上屏
        s.jev.key = "k-test".into();
        s.jev.endpoint = "https://127.0.0.1:1/unreachable".into();
        s.jev.skip_similar = true;
        let (mut ctl, mut ui_rx) = make_test_controller(s);
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "今天下午三点开会记得带ppt"),
                make_row("b", RowState::Final, "今天下午三点开会，记得带 PPT。"),
                make_row("c", RowState::Final, "今天下午三点开灰记得带ppt"),
            ],
            false,
        );
        ctl.recording = false;

        ctl.maybe_trigger_post_process(true);

        assert!(ctl.session.is_idle(), "高共识应直接上屏并结束 Pick 会话");
        let mut delivered = Vec::new();
        while let Ok(ev) = ui_rx.try_recv() {
            if let UiEvent::DraftText { text: t, .. } = ev {
                delivered.push(t);
            }
        }
        assert_eq!(delivered, ["今天下午三点开会，记得带 PPT。"]);
    }

    #[tokio::test]
    async fn local_mode_commits_on_consensus_and_highlights_recommendation_on_divergence() {
        let mut s = Settings::default();
        s.jev.mode = JevMode::Local;
        s.jev.skip_similar = true;

        // 1. 存在实质分歧：不盲目上屏，展开面板、标记 LowConfidence 并高亮 MBR 推荐项
        let (mut ctl, _rx) = make_test_controller(s.clone());
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "完全不同的句子甲"),
                make_row("b", RowState::Final, "去会议室讨论架构方案。"),
                make_row("c", RowState::Final, "去会议室讨论架构方案吧"),
            ],
            false,
        );
        ctl.recording = false;
        ctl.maybe_trigger_post_process(true);

        let Session::Pick(pick) = &ctl.session else {
            panic!("分歧较大时本地模式应保留候选面板供用户确认");
        };
        assert_eq!(pick.jev_status, JevStatus::LowConfidence);
        assert!(pick.expanded);
        assert_eq!(pick.sel, 1, "应默认高亮更一致且带标点的推荐项");

        // 2. 达成多数一致：0ms 直接上屏
        let (mut ctl2, mut rx2) = make_test_controller(s);
        seed_pick_session(
            &mut ctl2,
            vec![
                make_row("a", RowState::Final, "明天上午十点评审"),
                make_row("b", RowState::Final, "明天上午十点评审。"),
            ],
            false,
        );
        ctl2.recording = false;
        ctl2.maybe_trigger_post_process(true);
        assert!(ctl2.session.is_idle());
        let mut delivered = Vec::new();
        while let Ok(ev) = rx2.try_recv() {
            if let UiEvent::DraftText { text: t, .. } = ev {
                delivered.push(t);
            }
        }
        assert_eq!(delivered, ["明天上午十点评审。"]);
    }

    #[tokio::test]
    async fn jev_low_confidence_or_abstain_pauses_and_highlights_recommended_row() {
        let mut s = Settings::default();
        s.jev.mode = JevMode::Official;
        s.jev.key = "k-test".into();
        s.jev.min_confidence = 0.60;
        let (mut ctl, _rx) = make_test_controller(s);
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "今天去开灰"),
                make_row("b", RowState::Final, "今天去开会"),
            ],
            false,
        );

        // 置信度低于 0.60：不自动上屏，高亮模型选中的行并提示用户确认
        ctl.on_jev_done(
            0,
            Ok(oddly_core::jev::JevPickResult {
                index: 1,
                text: "今天去开会".into(),
                ms: 45,
                alias: "official".into(),
                key: "k-test".into(),
                confidence: Some(0.51),
                margin: Some(0.02),
                abstained: false,
            }),
            vec![0, 1],
            Some(1),
        );
        let Session::Pick(pick) = &ctl.session else {
            panic!("低置信度结果不应盲目自动上屏");
        };
        assert_eq!(pick.jev_status, JevStatus::LowConfidence);
        assert_eq!(pick.sel, 1);
        assert!(pick.expanded);

        // 远端失败时也应高亮本地 MBR 回退推荐行
        ctl.on_jev_done(0, Err("超时".into()), vec![0, 1], Some(1));
        let Session::Pick(pick) = &ctl.session else {
            panic!("失败时应保留面板");
        };
        assert_eq!(pick.jev_status, JevStatus::Failed);
        assert_eq!(pick.sel, 1);
    }

    #[tokio::test]
    async fn duplicate_or_unknown_finals_cannot_erase_highlights_or_complete_a_lock() {
        let (mut ctl, mut rx) = make_test_controller(Settings::default());
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Wait, "草稿"),
                make_row("b", RowState::Wait, ""),
            ],
            false,
        );
        ctl.done("a", 0, Ok("定稿".into()));
        for index in [0, 1, usize::MAX] {
            ctl.done("a", index, Ok("迟到".into()));
            let Session::Pick(p) = &ctl.session else {
                panic!("premature commit")
            };
            assert_eq!(p.rows[0].text, "定稿");
            assert_eq!(
                p.rows[0].diff_segs,
                oddly_core::util::diff_segments("草稿", "定稿")
            );
        }
        ctl.choose(1);
        ctl.done("b", 1, Ok("不存在".into()));
        assert!(matches!(&ctl.session,Session::Pick(p) if p.choose_pending));
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok())
                .any(|e| matches!(e, UiEvent::DraftText { .. }))
        );
    }

    #[tokio::test]
    async fn navigating_away_from_a_lock_requires_a_new_confirmation() {
        for key in [pf::Special::Down, pf::Special::Digit(2), pf::Special::Tab] {
            let (mut ctl, mut rx) = make_test_controller(Settings::default());
            seed_pick_session(
                &mut ctl,
                vec![
                    make_row("a", RowState::Wait, ""),
                    make_row("b", RowState::Final, "第二行"),
                ],
                false,
            );
            ctl.choose(0);
            ctl.pick_key(key);
            ctl.done("a", 0, Ok("第一行".into()));
            assert!(
                !std::iter::from_fn(|| rx.try_recv().ok())
                    .any(|e| matches!(e, UiEvent::DraftText { .. })),
                "{key:?}"
            );
            assert!(matches!(&ctl.session,Session::Pick(p) if !p.choose_pending));
            assert!(ctl.settings().pick_counts.is_empty());
        }
    }

    #[tokio::test]
    async fn empty_resume_tail_finishes_completed_single_session_without_timing_out() {
        let (mut ctl, mut rx) = make_test_controller(Settings::default());
        let mut segs = Segments::default();
        let seg0 = segs.start();
        let _seg1 = segs.start();
        assert!(segs.done(seg0, Ok("前一段已识别内容".into()), false));
        ctl.generation = 1;
        ctl.recorder_gen = 2;
        ctl.recording = false;
        ctl.timeout_token = 7;
        ctl.session = Session::Single(SingleSession {
            capture_lost: false,
            front: None,
            channel: "system-speech".into(),
            draft: true,
            started_by_hold: true,
            typer: None,
            punctuation: StreamingPunctuation::default(),
            segs,
        });
        ctl.tasks.push(tokio::spawn(std::future::pending::<()>()));

        ctl.cancel_empty_resume_tail();

        assert!(
            ctl.session.is_idle(),
            "已完成的单渠道前段应立即交付并结束会话"
        );
        assert!(ctl.tasks.is_empty(), "空续录尾段任务应被中止清理");
        assert_ne!(ctl.timeout_token, 7, "旧超时令牌应失效");
        let delivered: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|ev| match ev {
                UiEvent::DraftText { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(delivered, ["前一段已识别内容"]);
    }

    #[tokio::test]
    async fn empty_resume_tail_restores_pick_rows_and_disarms_stale_timeout() {
        let (mut ctl, mut rx) = make_test_controller(Settings::default());
        seed_pick_session(
            &mut ctl,
            vec![
                make_row("a", RowState::Final, "前段候选"),
                make_row("b", RowState::Error, "识别超时"),
            ],
            false,
        );
        if let Session::Pick(pick) = &mut ctl.session {
            pick.row_segs[1].error = Some("识别超时".into());
            pick.rows[0].state = RowState::Wait;
            pick.rows[1].state = RowState::Wait;
            pick.row_segs[0].start();
            pick.row_segs[1].start();
            pick.sel = 1;
            pick.expanded = false;
        }
        ctl.timeout_token = 11;
        let stale_timeout = ctl.timeout_token;
        ctl.tasks.push(tokio::spawn(std::future::pending::<()>()));

        ctl.cancel_empty_resume_tail();

        assert_ne!(ctl.timeout_token, stale_timeout, "无待定行时应撤销旧超时");
        assert!(ctl.tasks.is_empty());
        // 触发旧超时消息不应覆盖已恢复的候选行
        ctl.handle(Msg::Timeout {
            token: stale_timeout,
        });
        let Session::Pick(pick) = &ctl.session else {
            panic!("Pick 会话应保持打开供用户选择");
        };
        assert!(pick.expanded);
        assert_eq!(pick.rows[0].state, RowState::Final);
        assert_eq!(pick.rows[0].text, "前段候选");
        assert_eq!(pick.rows[1].state, RowState::Error);
        assert_eq!(pick.rows[1].text, "识别超时");
        assert_eq!(pick.sel, 0, "选中项落到失败行时应回退到可用定稿行");
        assert!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .any(|ev| matches!(ev, UiEvent::Pick(p) if p.expanded))
        );
    }

    #[tokio::test]
    async fn meter_failure_reports_error_sets_backoff_and_clears_when_stopped() {
        let (mut ctl, mut rx) = make_test_controller(Settings::default());
        ctl.meter_enabled = true;
        ctl.meter_token = 3;
        ctl.meter_starting = true;

        // 过期 token 的失败不应影响当前状态
        ctl.handle(Msg::MeterStarted {
            token: 2,
            res: Err("旧错误".into()),
        });
        assert!(ctl.meter_starting);
        assert!(ctl.meter_retry_after.is_none());

        // 当前 token 失败：应上报错误并设置退避
        ctl.handle(Msg::MeterStarted {
            token: 3,
            res: Err("无法打开麦克风".into()),
        });
        assert!(!ctl.meter_starting);
        assert!(ctl.meter_retry_after.is_some());
        let events: Vec<UiEvent> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(events.iter().any(|ev| matches!(
            ev,
            UiEvent::MeterError(Some(msg)) if msg == "无法打开麦克风"
        )));

        // 退避窗口内轮询不应触发重复启动
        let tok_before = ctl.meter_token;
        ctl.poll_meter_health();
        assert_eq!(ctl.meter_token, tok_before);
        assert!(!ctl.meter_starting);

        // 停止测试后应清除错误与退避
        ctl.handle(Msg::Meter(false));
        assert!(!ctl.meter_enabled);
        assert!(ctl.meter_retry_after.is_none());
        let events: Vec<UiEvent> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, UiEvent::MeterError(None)))
        );
    }
}

#[cfg(test)]
mod silence_tests {
    use super::*;
    #[test]
    fn separate_initial_and_trailing_deadlines() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let mut clock = SilenceClock::new(base);
        clock.update(0.3, at(6000));
        assert!(!clock.expired(at(8000), || panic!()));
        assert!(clock.expired(at(8001), || panic!()));
        clock.update(0.4, at(6500));
        clock.update(0.9, at(7000));
        clock.update(f32::NAN, at(8000));
        assert!(!clock.expired(at(8500), || 1.5));
        assert!(clock.expired(at(8501), || 1.5));
    }
}
