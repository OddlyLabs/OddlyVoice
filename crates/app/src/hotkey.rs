// Modified by OddlyLabs in 2026. See THIRD_PARTY_NOTICES.md for upstream provenance.
//! 快捷键状态机：支持单修饰键（长按/点按两用）、自定义长按组合键、点按组合键、鼠标中键/侧键、候选面板拦截
use crate::settings::{Combo, Settings, Shortcut};
use oddly_platform::{self as pf, KeyEvent, KeyKind, Special};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

const THRESHOLD: Duration = Duration::from_millis(180);
const MOD_MASK: u8 = pf::CTRL | pf::ALT | pf::SHIFT | pf::META;

type EmitFn = Arc<dyn Fn(HotEvent) + Send + Sync>;

#[derive(Debug, Clone)]
pub enum HotEvent {
    Press,
    PressCancel,
    LongPress,
    Release,
    Tap,
    Escape,
    OutsideClick,
    Pick(Special),
    RecordedTap {
        session: u64,
        shortcut: Option<Shortcut>,
    },
    RecordedHold {
        session: u64,
        combo: Option<Combo>,
    },
}

#[derive(Default, Clone)]
pub struct Config {
    pub hold_code: u32,
    pub hold_combo: Option<Combo>,
    pub tap: Option<Shortcut>,
}

impl Config {
    pub fn from_settings(s: &Settings) -> Self {
        Self {
            hold_code: s.hold_code(),
            hold_combo: if s.hold_key == "custom" {
                s.hold_combo.clone()
            } else {
                None
            },
            tap: s.tap_shortcut.clone(),
        }
    }

    pub fn uses_mouse_button(&self) -> bool {
        let hold_mouse = self
            .hold_combo
            .as_ref()
            .is_some_and(|c| c.codes.iter().any(|&code| pf::is_mouse_button(code)));
        let tap_mouse = self.tap.as_ref().is_some_and(Shortcut::is_mouse);
        hold_mouse || tap_mouse
    }
}

#[derive(Default)]
pub struct Shared {
    pub config: RwLock<Config>,
    /// 候选面板展开时拦截无修饰键的 1-9 / ↑↓ / Enter / Tab / Esc
    pub picking: AtomicBool,
    /// 设置页正在录制快捷键
    pub recording: AtomicBool,
    /// true = 录制长按组合键，false = 录制点按快捷键
    pub recording_hold: AtomicBool,
    pub recording_session: AtomicU64,
    /// 托盘「暂停监听」
    pub paused: AtomicBool,
    pub unavailable: AtomicBool,
    /// 录音结束后是否监听选项框外点击自动关闭弹窗
    pub pick_outside_dismiss: AtomicBool,
    /// 候选卡片物理像素矩形（原子整块读取，避免四坐标撕裂）
    pick_rect: Mutex<Option<(i32, i32, i32, i32)>>,
}

impl Shared {
    pub fn sync_config(&self, next: Config) {
        let uses_mouse = next.uses_mouse_button();
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = next;
        pf::set_mouse_hook_needed(uses_mouse || self.recording.load(Ordering::Acquire));
    }

    pub fn sync_mouse_hook(&self) {
        let uses_mouse = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .uses_mouse_button();
        pf::set_mouse_hook_needed(uses_mouse || self.recording.load(Ordering::Acquire));
    }

    pub fn set_pick_outside_dismiss(&self, active: bool) {
        self.pick_outside_dismiss.store(active, Ordering::Release);
        pf::set_mouse_click_watch(active);
    }

    pub fn set_pick_card_bounds(&self, rect: Option<(i32, i32, i32, i32)>) {
        *self.pick_rect.lock().unwrap_or_else(|e| e.into_inner()) = rect;
    }

    /// 判断屏幕物理坐标 `(x, y)` 是否落在当前可见候选卡片内；未就绪或锁竞争时返回 `None`
    pub fn contains_pick_point(&self, x: i32, y: i32) -> Option<bool> {
        let guard = self.pick_rect.try_lock().ok()?;
        let (l, t, r, b) = (*guard)?;
        Some(x >= l && x <= r && y >= t && y <= b)
    }

    pub fn start_record(&self, hold: bool) -> u64 {
        let sess = self.recording_session.fetch_add(1, Ordering::AcqRel) + 1;
        self.recording_hold.store(hold, Ordering::Release);
        self.recording.store(true, Ordering::Release);
        pf::set_mouse_hook_needed(true);
        sess
    }

    pub fn stop_record(&self) {
        self.recording.store(false, Ordering::Release);
        self.sync_mouse_hook();
    }
}

#[derive(Default)]
struct State {
    modifier: Option<Gesture>,
    chord: Option<Chord>,
    intercepted: Intercepted,
    generation: u64,
    capture: Capture,
}
// One bit per native key, plus a separate word for the three mouse buttons.
// An intercepted down owns its repeats and up even after a configuration change.
#[derive(Default)]
struct Intercepted([u64; 5]);
impl Intercepted {
    fn slot(&mut self, code: u32) -> Option<(&mut u64, u64)> {
        let index = match code {
            0..=255 => code as usize,
            pf::MOUSE_MIDDLE => 256,
            pf::MOUSE_X1 => 257,
            pf::MOUSE_X2 => 258,
            _ => return None,
        };
        Some((&mut self.0[index / 64], 1 << (index % 64)))
    }
    fn press(&mut self, code: u32) {
        if let Some((word, bit)) = self.slot(code) {
            *word |= bit;
        }
    }
    fn consume(&mut self, code: u32, release: bool) -> bool {
        let Some((word, bit)) = self.slot(code) else {
            return false;
        };
        let held = *word & bit != 0;
        if release {
            *word &= !bit;
        }
        held
    }
}
#[derive(PartialEq, Eq)]
enum Phase {
    Pending,
    Speaking,
    Forwarded,
}
struct Gesture {
    key: u32,
    start: Instant,
    phase: Phase,
    intercepted: bool,
}
struct Chord {
    key: Option<u32>,
    required: u8,
}
#[derive(Default)]
struct Capture {
    session: u64,
    mask: u8,
    solo: Option<u32>,
    mixed: bool,
}
impl State {
    fn activate(&mut self, token: u64) -> bool {
        if token != self.generation {
            return false;
        }
        let Some(gesture) = self.modifier.as_mut().filter(|g| g.phase == Phase::Pending) else {
            return false;
        };
        gesture.phase = Phase::Speaking;
        true
    }
    fn forward_pending(&mut self, emit: &EmitFn) {
        let Some(g) = self.modifier.as_mut().filter(|g| g.phase == Phase::Pending) else {
            return;
        };
        g.phase = Phase::Forwarded;
        emit(HotEvent::PressCancel);
        if std::mem::take(&mut g.intercepted) {
            pf::inject_key(g.key, true);
        }
    }
    fn release_modifier(
        &mut self,
        key: u32,
        tap: Option<u32>,
        enabled: bool,
        emit: &EmitFn,
    ) -> Option<bool> {
        if self.modifier.as_ref()?.key != key {
            return None;
        }
        let g = self.modifier.take()?;
        match g.phase {
            Phase::Speaking => emit(HotEvent::Release),
            Phase::Pending if enabled && tap == Some(key) && g.start.elapsed() < THRESHOLD => {
                emit(HotEvent::Tap)
            }
            Phase::Pending => {
                emit(HotEvent::PressCancel);
                if enabled && g.intercepted {
                    pf::inject_key_tap(key);
                }
            }
            Phase::Forwarded => {}
        }
        Some(g.intercepted)
    }
    // Release against the original chord even if settings changed while it was held.
    fn end_chord(&mut self, e: &KeyEvent, emit: &EmitFn) {
        if let Some(c) = &self.chord
            && match e.kind {
                KeyKind::Up => c.key == Some(e.code),
                KeyKind::Modifier(false) => e.mods & c.required != c.required,
                _ => false,
            }
        {
            self.chord = None;
            emit(HotEvent::Release);
        }
    }
}

/// 复用单个长按定时器线程，避免每次按修饰键创建 OS 线程
struct LongPressTimer {
    pending: Mutex<Option<(u64, Instant)>>,
    cv: Condvar,
}

impl LongPressTimer {
    fn spawn(shared: Arc<Shared>, state: Arc<Mutex<State>>, emit: EmitFn) -> Arc<Self> {
        let timer = Arc::new(Self {
            pending: Mutex::new(None),
            cv: Condvar::new(),
        });
        let worker = timer.clone();
        let _ = std::thread::Builder::new()
            .name("oddlyvoice-hold-timer".into())
            .spawn(move || {
                let mut guard = worker.pending.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    match *guard {
                        None => {
                            guard = worker.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        Some((generation, deadline)) => {
                            let now = Instant::now();
                            if now >= deadline {
                                *guard = None;
                                drop(guard);
                                if !shared.paused.load(Ordering::Acquire)
                                    && !shared.recording.load(Ordering::Acquire)
                                {
                                    let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                                    if !shared.unavailable.load(Ordering::Acquire)
                                        && g.activate(generation)
                                    {
                                        emit(HotEvent::LongPress);
                                    }
                                }
                                guard = worker.pending.lock().unwrap_or_else(|e| e.into_inner());
                            } else {
                                let (next, _) = worker
                                    .cv
                                    .wait_timeout(guard, deadline - now)
                                    .unwrap_or_else(|e| e.into_inner());
                                guard = next;
                            }
                        }
                    }
                }
            });
        timer
    }

    fn schedule(&self, generation: u64, delay: Duration) {
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some((generation, Instant::now() + delay));
        self.cv.notify_one();
    }
}

pub fn start(shared: Arc<Shared>, on_event: impl Fn(HotEvent) + Send + Sync + 'static) {
    shared.sync_mouse_hook();
    let emit: EmitFn = Arc::new(on_event);
    let state = Arc::new(Mutex::new(State::default()));
    let timer = LongPressTimer::spawn(shared.clone(), state.clone(), emit.clone());
    let click_shared = shared.clone();
    let click_emit = emit.clone();
    pf::set_mouse_click_listener(Some(Box::new(move |x, y| {
        if click_shared.pick_outside_dismiss.load(Ordering::Acquire)
            && click_shared.contains_pick_point(x, y) == Some(false)
        {
            click_emit(HotEvent::OutsideClick);
        }
    })));
    pf::start_hook(Box::new(move |e| handle(&shared, &state, &timer, &emit, e)));
}

fn handle(
    sh: &Shared,
    st: &Arc<Mutex<State>>,
    timer: &LongPressTimer,
    emit: &EmitFn,
    e: &KeyEvent,
) -> bool {
    let inactive = sh.paused.load(Ordering::Acquire) || sh.unavailable.load(Ordering::Acquire);
    let recording = sh.recording.load(Ordering::Acquire);
    if e.kind == KeyKind::Down && e.repeat {
        return st
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .intercepted
            .consume(e.code, false);
    }
    if e.kind.released() {
        let mut state = st.lock().unwrap_or_else(|err| err.into_inner());
        state.end_chord(e, emit);
        if e.kind == KeyKind::Up {
            return state.intercepted.consume(e.code, true);
        }
        if (inactive || recording)
            && let KeyKind::Modifier(false) = e.kind
            && let Some(consumed) = state.release_modifier(e.code, None, false, emit)
        {
            return consumed;
        }
    }
    if sh.unavailable.load(Ordering::Acquire) {
        return false;
    }
    if recording {
        return record(
            sh,
            &mut st.lock().unwrap_or_else(|e| e.into_inner()),
            emit,
            e,
        );
    }
    if inactive {
        return false;
    }

    // 候选面板展开时，仅拦截「无任何修饰键」的单键操作，避免误吞 Alt+Tab / Ctrl+1 / Ctrl+Shift+Esc
    if sh.picking.load(Ordering::Acquire)
        && e.kind == KeyKind::Down
        && (e.mods & MOD_MASK) == 0
        && e.code < 256
        && let Some(k) = pf::special(e.code)
    {
        let mut state = st.lock().unwrap_or_else(|e| e.into_inner());
        state.intercepted.press(e.code);
        drop(state);
        emit(HotEvent::Pick(k));
        return true;
    }

    // 钩子热路径零堆分配：直接借用 Config 读锁，避免每次击键 clone String/Vec
    let cfg = sh.config.read().unwrap_or_else(|e| e.into_inner());
    let mut s = st.lock().unwrap_or_else(|e| e.into_inner());

    let mods = e.mods & MOD_MASK;
    if let Some(binding) = &cfg.hold_combo
        && mods == binding.mods
    {
        let key = binding.codes.first().copied();
        let starts = match key {
            Some(code) => e.kind == KeyKind::Down && e.code == code,
            None => mods != 0 && e.kind == KeyKind::Modifier(true),
        };
        if starts {
            if s.chord.is_none() && !e.repeat {
                s.forward_pending(emit);
                s.chord = Some(Chord {
                    key,
                    required: mods,
                });
                emit(HotEvent::Press);
                emit(HotEvent::LongPress);
            }
            if let Some(code) = key {
                s.intercepted.press(code);
            }
            return key.is_some();
        }
    }
    let tap = cfg.tap.as_ref();
    let tap_modifier = tap
        .filter(|shortcut| shortcut.is_modifier())
        .map(|shortcut| shortcut.code);
    match e.kind {
        KeyKind::Up => false,
        KeyKind::Down => {
            s.forward_pending(emit);
            if mods == 0 && pf::special(e.code) == Some(Special::Escape) {
                emit(HotEvent::Escape);
            }
            let matched = tap.is_some_and(|shortcut| {
                shortcut.code == e.code && shortcut.mods == mods && !shortcut.is_modifier()
            });
            if matched {
                s.intercepted.press(e.code);
                emit(HotEvent::Tap);
            }
            matched
        }
        KeyKind::Modifier(false) => s
            .release_modifier(e.code, tap_modifier, true, emit)
            .unwrap_or(false),
        KeyKind::Modifier(true) => {
            if let Some(gesture) = &s.modifier {
                if gesture.key == e.code {
                    return gesture.intercepted;
                }
                s.forward_pending(emit);
                return false;
            }
            let hold = cfg.hold_code != 0 && e.code == cfg.hold_code;
            if (!hold && tap_modifier != Some(e.code)) || e.repeat {
                return false;
            }
            s.generation = s.generation.wrapping_add(1);
            s.modifier = Some(Gesture {
                key: e.code,
                start: Instant::now(),
                phase: Phase::Pending,
                intercepted: cfg!(windows),
            });
            emit(HotEvent::Press);
            if hold {
                timer.schedule(s.generation, THRESHOLD);
            }
            cfg!(windows)
        }
    }
}

fn record(sh: &Shared, state: &mut State, emit: &EmitFn, e: &KeyEvent) -> bool {
    let session = sh.recording_session.load(Ordering::Acquire);
    let hold = sh.recording_hold.load(Ordering::Acquire);
    let capture = &mut state.capture;
    if capture.session != session {
        *capture = Capture {
            session,
            ..Default::default()
        };
    }
    let mods = e.mods & MOD_MASK;
    let (result, consume) = match e.kind {
        KeyKind::Up => return false,
        KeyKind::Down => {
            state.intercepted.press(e.code);
            let cancel = mods == 0 && pf::special(e.code) == Some(Special::Escape);
            if !cancel && mods == 0 && !pf::is_function_key(e.code) && !pf::is_mouse_button(e.code)
            {
                return true;
            }
            let action = if hold {
                HotEvent::RecordedHold {
                    session,
                    combo: (!cancel).then(|| Combo {
                        codes: vec![e.code],
                        mods,
                        name: pf::mods_prefix(mods) + &pf::key_name(e),
                    }),
                }
            } else {
                HotEvent::RecordedTap {
                    session,
                    shortcut: (!cancel).then(|| Shortcut {
                        code: e.code,
                        mods,
                        name: pf::key_name(e),
                    }),
                }
            };
            (action, true)
        }
        KeyKind::Modifier(true) => {
            capture.mask |= mods;
            if capture.solo.is_some_and(|key| key != e.code) {
                capture.mixed = true;
            }
            capture.solo = Some(e.code);
            return false;
        }
        KeyKind::Modifier(false) => {
            if e.mods & (MOD_MASK | pf::FN) != 0 {
                return false;
            }
            let saved = std::mem::take(capture);
            capture.session = session;
            if hold && saved.mask.count_ones() >= 2 {
                let name = pf::mods_prefix(saved.mask).trim_end_matches('+').to_owned();
                (
                    HotEvent::RecordedHold {
                        session,
                        combo: Some(Combo {
                            mods: saved.mask,
                            codes: vec![],
                            name,
                        }),
                    },
                    false,
                )
            } else if !hold && !saved.mixed && saved.solo == Some(e.code) {
                (
                    HotEvent::RecordedTap {
                        session,
                        shortcut: Some(Shortcut {
                            code: e.code,
                            mods: 0,
                            name: pf::key_name(e),
                        }),
                    },
                    false,
                )
            } else {
                return false;
            }
        }
    };
    *capture = Capture::default();
    sh.recording.store(false, Ordering::Release);
    sh.sync_mouse_hook();
    emit(result);
    consume
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[test]
    fn pick_card_bounds_hit_testing_handles_unset_inside_and_outside() {
        let sh = Shared::default();
        assert_eq!(sh.contains_pick_point(100, 100), None);
        sh.set_pick_card_bounds(Some((100, 200, 640, 480)));
        assert_eq!(sh.contains_pick_point(100, 200), Some(true));
        assert_eq!(sh.contains_pick_point(350, 320), Some(true));
        assert_eq!(sh.contains_pick_point(640, 480), Some(true));
        assert_eq!(sh.contains_pick_point(99, 320), Some(false));
        assert_eq!(sh.contains_pick_point(350, 481), Some(false));
        sh.set_pick_card_bounds(None);
        assert_eq!(sh.contains_pick_point(350, 320), None);
    }

    #[test]
    fn picking_mode_does_not_swallow_alt_tab_or_ctrl_digit() {
        let sh = Arc::new(Shared::default());
        sh.picking.store(true, Ordering::Release);
        let st = Arc::new(Mutex::new(State::default()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let emit: EmitFn = Arc::new(move |ev| {
            let _ = tx.send(ev);
        });
        let timer = LongPressTimer::spawn(sh.clone(), st.clone(), emit.clone());

        // Alt+Tab 不应被候选面板吞掉
        let alt_tab = KeyEvent {
            kind: KeyKind::Down,
            code: 0x09, // VK_TAB
            mods: pf::ALT,
            repeat: false,
            chars: None,
        };
        assert!(!handle(&sh, &st, &timer, &emit, &alt_tab));
        assert!(rx.try_recv().is_err());

        // 纯 Tab 应被候选面板吞掉，且随后的 Up 也应被吞掉
        let bare_tab_down = KeyEvent {
            kind: KeyKind::Down,
            code: 0x09,
            mods: 0,
            repeat: false,
            chars: None,
        };
        assert!(handle(&sh, &st, &timer, &emit, &bare_tab_down));
        assert!(matches!(rx.try_recv(), Ok(HotEvent::Pick(Special::Tab))));
        let bare_tab_up = KeyEvent {
            kind: KeyKind::Up,
            code: 0x09,
            mods: 0,
            repeat: false,
            chars: None,
        };
        assert!(handle(&sh, &st, &timer, &emit, &bare_tab_up));
    }

    #[test]
    fn paused_candidate_keys_pass_through_except_previously_swallowed_releases() {
        let sh = Arc::new(Shared::default());
        sh.paused.store(true, Ordering::Release);
        sh.picking.store(true, Ordering::Release);
        let st = Arc::new(Mutex::new(State::default()));
        let emit: EmitFn = Arc::new(|_| panic!("unexpected hotkey"));
        let timer = LongPressTimer {
            pending: Mutex::default(),
            cv: Condvar::new(),
        };
        for code in [0x0d, 0x1b, 0x09, 0x31, 0x26, 0x28] {
            let mut key = KeyEvent {
                kind: KeyKind::Down,
                code,
                mods: 0,
                repeat: false,
                chars: None,
            };
            assert!(!handle(&sh, &st, &timer, &emit, &key));
            st.lock().unwrap().intercepted.press(code);
            key.kind = KeyKind::Up;
            assert!(handle(&sh, &st, &timer, &emit, &key));
            assert!(!handle(&sh, &st, &timer, &emit, &key));
        }
    }

    #[test]
    fn modifier_press_cancel_fires_once_on_combo_and_short_non_tap_release() {
        let sh = Arc::new(Shared::default());
        *sh.config.write().unwrap() = Config {
            hold_code: 0xA5, // Right Alt
            hold_combo: None,
            tap: Some(Shortcut {
                code: 0xA3, // Right Ctrl
                mods: 0,
                name: "右 Ctrl".into(),
            }),
        };
        let st = Arc::new(Mutex::new(State::default()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let emit: EmitFn = Arc::new(move |ev| {
            let _ = tx.send(ev);
        });
        // 不启动后台定时器线程，确定性测试按键状态机本身
        let timer = LongPressTimer {
            pending: Mutex::default(),
            cv: Condvar::new(),
        };

        // 1. 按下右 Alt 后很快松开（非点按热键）→ Press + PressCancel
        let alt_down = KeyEvent {
            kind: KeyKind::Modifier(true),
            code: 0xA5,
            mods: pf::ALT,
            repeat: false,
            chars: None,
        };
        let alt_up = KeyEvent {
            kind: KeyKind::Modifier(false),
            code: 0xA5,
            mods: 0,
            repeat: false,
            chars: None,
        };
        handle(&sh, &st, &timer, &emit, &alt_down);
        st.lock().unwrap().modifier.as_mut().unwrap().intercepted = false; // 单测不触发真实系统 SendInput
        assert!(matches!(rx.try_recv(), Ok(HotEvent::Press)));
        handle(&sh, &st, &timer, &emit, &alt_up);
        assert!(matches!(rx.try_recv(), Ok(HotEvent::PressCancel)));
        assert!(rx.try_recv().is_err());

        // 2. 按下右 Alt 后紧接着按字母键（形成组合键）→ 只发一次 PressCancel，抬起不再重复发
        handle(&sh, &st, &timer, &emit, &alt_down);
        st.lock().unwrap().modifier.as_mut().unwrap().intercepted = false;
        assert!(matches!(rx.try_recv(), Ok(HotEvent::Press)));
        let letter_c = KeyEvent {
            kind: KeyKind::Down,
            code: 0x43,
            mods: pf::ALT,
            repeat: false,
            chars: None,
        };
        handle(&sh, &st, &timer, &emit, &letter_c);
        assert!(matches!(rx.try_recv(), Ok(HotEvent::PressCancel)));
        handle(&sh, &st, &timer, &emit, &alt_up);
        assert!(rx.try_recv().is_err());

        // 3. 短按点按热键（右 Ctrl）→ Press + Tap，不发 PressCancel
        let ctrl_down = KeyEvent {
            kind: KeyKind::Modifier(true),
            code: 0xA3,
            mods: pf::CTRL,
            repeat: false,
            chars: None,
        };
        let ctrl_up = KeyEvent {
            kind: KeyKind::Modifier(false),
            code: 0xA3,
            mods: 0,
            repeat: false,
            chars: None,
        };
        handle(&sh, &st, &timer, &emit, &ctrl_down);
        st.lock().unwrap().modifier.as_mut().unwrap().intercepted = false;
        assert!(matches!(rx.try_recv(), Ok(HotEvent::Press)));
        handle(&sh, &st, &timer, &emit, &ctrl_up);
        assert!(matches!(rx.try_recv(), Ok(HotEvent::Tap)));
        assert!(rx.try_recv().is_err());
    }

    #[cfg(windows)]
    #[test]
    fn overlapping_candidate_keys_keep_each_release_even_after_pause_or_close() {
        for codes in [[0x31, 0x32], [0x26, 0x28], [0x09, 0x0d]] {
            for reverse in [false, true] {
                for (picking, paused) in [(true, false), (false, false), (false, true)] {
                    let sh = Arc::new(Shared::default());
                    sh.picking.store(true, Ordering::Release);
                    let st = Arc::new(Mutex::new(State::default()));
                    let timer = LongPressTimer {
                        pending: Mutex::default(),
                        cv: Condvar::new(),
                    };
                    let (tx, mut rx) = mpsc::unbounded_channel();
                    let emit: EmitFn = Arc::new(move |e| {
                        tx.send(e).unwrap();
                    });
                    let key = |code, kind, repeat| {
                        handle(
                            &sh,
                            &st,
                            &timer,
                            &emit,
                            &KeyEvent {
                                kind,
                                code,
                                mods: 0,
                                repeat,
                                chars: None,
                            },
                        )
                    };
                    for code in codes {
                        assert!(key(code, KeyKind::Down, false));
                        assert!(key(code, KeyKind::Down, true));
                        assert!(matches!(rx.try_recv(), Ok(HotEvent::Pick(_))));
                        assert!(rx.try_recv().is_err());
                    }
                    sh.picking.store(picking, Ordering::Release);
                    sh.paused.store(paused, Ordering::Release);
                    let mut up = codes;
                    if reverse {
                        up.reverse();
                    }
                    for code in up {
                        assert!(
                            key(code, KeyKind::Up, false),
                            "{codes:?}, release={code}, picking={picking}, paused={paused}"
                        );
                        assert!(!key(code, KeyKind::Up, false));
                    }
                }
            }
        }
    }

    #[test]
    fn timer_cannot_promote_stale_or_cancelled_gestures() {
        let mut state = State {
            generation: 4,
            modifier: Some(Gesture {
                key: 0xa3,
                start: Instant::now(),
                phase: Phase::Pending,
                intercepted: false,
            }),
            ..Default::default()
        };
        assert!(!state.activate(3));
        assert!(state.activate(4));
        assert!(!state.activate(4));
        let emit: EmitFn = Arc::new(|event| assert!(matches!(event, HotEvent::Release)));
        assert_eq!(
            state.release_modifier(0xa3, None, false, &emit),
            Some(false)
        );
        assert!(!state.activate(4));
    }
    #[test]
    fn overlapping_chord_and_tap_keep_their_repeats_and_releases() {
        for main in [0x43, pf::MOUSE_MIDDLE, pf::MOUSE_X1, pf::MOUSE_X2] {
            for modifier_first in [true, false] {
                let sh = Shared::default();
                *sh.config.write().unwrap() = Config {
                    hold_combo: Some(Combo {
                        codes: vec![main],
                        mods: pf::CTRL,
                        name: String::new(),
                    }),
                    tap: Some(Shortcut {
                        code: 0x54,
                        mods: pf::CTRL,
                        name: String::new(),
                    }),
                    ..Default::default()
                };
                let state = Arc::new(Mutex::new(State::default()));
                let timer = LongPressTimer {
                    pending: Mutex::default(),
                    cv: Condvar::new(),
                };
                let (tx, mut rx) = mpsc::unbounded_channel();
                let emit: EmitFn = Arc::new(move |e| tx.send(e).unwrap());
                let key = |code, kind, mods, repeat| {
                    handle(
                        &sh,
                        &state,
                        &timer,
                        &emit,
                        &KeyEvent {
                            code,
                            kind,
                            mods,
                            repeat,
                            chars: None,
                        },
                    )
                };
                assert!(key(main, KeyKind::Down, pf::CTRL, false));
                assert!(key(0x54, KeyKind::Down, pf::CTRL, false));
                assert!(matches!(rx.try_recv(), Ok(HotEvent::Press)));
                assert!(matches!(rx.try_recv(), Ok(HotEvent::LongPress)));
                assert!(matches!(rx.try_recv(), Ok(HotEvent::Tap)));
                sh.paused.store(true, Ordering::Release);
                *sh.config.write().unwrap() = Config::default();
                assert!(!key(0x44, KeyKind::Up, pf::CTRL, false));
                assert!(rx.try_recv().is_err());
                if modifier_first {
                    assert!(!key(0xa2, KeyKind::Modifier(false), 0, false));
                    assert!(matches!(rx.try_recv(), Ok(HotEvent::Release)));
                }
                let mods = if modifier_first { 0 } else { pf::CTRL };
                for code in [main, 0x54] {
                    assert!(key(code, KeyKind::Down, mods, true));
                    assert!(key(code, KeyKind::Up, mods, false));
                    assert!(!key(code, KeyKind::Up, mods, false));
                }
                if !modifier_first {
                    assert!(matches!(rx.try_recv(), Ok(HotEvent::Release)));
                    assert!(!key(0xa2, KeyKind::Modifier(false), 0, false));
                }
                assert!(rx.try_recv().is_err());
            }
        }
    }

    #[test]
    fn paused_modifier_only_chord_still_releases_after_rebinding() {
        let sh = Shared::default();
        sh.config.write().unwrap().hold_combo = Some(Combo {
            mods: pf::CTRL | pf::ALT,
            codes: vec![],
            name: String::new(),
        });
        let state = Arc::new(Mutex::new(State::default()));
        let timer = LongPressTimer {
            pending: Mutex::default(),
            cv: Condvar::new(),
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let emit: EmitFn = Arc::new(move |e| tx.send(e).unwrap());
        let mut key = KeyEvent {
            code: 0xa4,
            mods: pf::CTRL | pf::ALT,
            kind: KeyKind::Modifier(true),
            repeat: false,
            chars: None,
        };
        assert!(!handle(&sh, &state, &timer, &emit, &key));
        assert!(matches!(rx.try_recv(), Ok(HotEvent::Press)));
        assert!(matches!(rx.try_recv(), Ok(HotEvent::LongPress)));
        sh.paused.store(true, Ordering::Release);
        sh.config.write().unwrap().hold_combo = None;
        key.mods = pf::CTRL;
        key.kind = KeyKind::Modifier(false);
        for _ in 0..2 {
            assert!(!handle(&sh, &state, &timer, &emit, &key));
        }
        assert!(matches!(rx.try_recv(), Ok(HotEvent::Release)));
        assert!(rx.try_recv().is_err());
    }
}
