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
    down_code: Option<u32>,
    swallowed_code: Option<u32>,
    pressed_at: Option<Instant>,
    cancelled: bool,
    active: bool,
    /// 当前是否由自定义长按组合键触发
    combo_active: bool,
    generation: u64,
    held_swallowed: bool,
    rec_session: u64,
    rec_pending: Option<u32>,
    rec_multi: bool,
    rec_mods_seen: u8,
    rec_swallowed_down: Option<u32>,
}

/// 复用单个长按定时器线程，避免每次按修饰键创建 OS 线程
struct LongPressTimer {
    pending: Mutex<Option<(u64, Instant)>>,
    cv: Condvar,
}

impl LongPressTimer {
    fn spawn(
        shared: Arc<Shared>,
        state: Arc<Mutex<State>>,
        emit: EmitFn,
    ) -> Arc<Self> {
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
                                    if g.generation == generation
                                        && g.down_code.is_some()
                                        && !g.cancelled
                                    {
                                        g.active = true;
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
    if sh.unavailable.load(Ordering::Acquire) {
        return false;
    }
    if sh.recording.load(Ordering::Acquire) {
        return record(
            sh,
            &mut st.lock().unwrap_or_else(|e| e.into_inner()),
            emit,
            e,
        );
    }

    if sh.paused.load(Ordering::Acquire) {
        // 暂停状态不再拦截候选键，只清理暂停前已经吞掉的抬键事件。
        let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
        return cleanup_released_when_inactive(&mut s, emit, e);
    }

    // 候选面板展开时，仅拦截「无任何修饰键」的单键操作，避免误吞 Alt+Tab / Ctrl+1 / Ctrl+Shift+Esc
    if sh.picking.load(Ordering::Acquire) {
        if e.kind == KeyKind::Down && (e.mods & MOD_MASK) == 0 {
            if let Some(k) = pf::special(e.code) {
                let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
                s.swallowed_code = Some(e.code);
                if !e.repeat {
                    emit(HotEvent::Pick(k));
                }
                return true;
            }
        } else if e.kind == KeyKind::Up {
            let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
            if s.swallowed_code == Some(e.code) {
                s.swallowed_code = None;
                return true;
            }
        }
    }

    // 钩子热路径零堆分配：直接借用 Config 读锁，避免每次击键 clone String/Vec
    let cfg = sh.config.read().unwrap_or_else(|e| e.into_inner());
    let mut s = st.lock().unwrap_or_else(|e| e.into_inner());

    // 1. 检查自定义长按组合键（含鼠标中键/侧键或修饰键组合）
    if let Some(combo) = &cfg.hold_combo {
        if handle_hold_combo(&mut s, combo, emit, e) {
            return true;
        }
    } else if s.combo_active && matches!(e.kind, KeyKind::Up | KeyKind::Modifier(false)) {
        // 组合键在录音中被切换/移除时，确保抬键能正常收尾
        s.combo_active = false;
        emit(HotEvent::Release);
    }

    match e.kind {
        KeyKind::Down => {
            if pf::special(e.code) == Some(Special::Escape)
                && (e.mods & MOD_MASK) == 0
                && !e.repeat
            {
                emit(HotEvent::Escape);
            }
            // 点按快捷键：非修饰键（组合键、功能键、或鼠标按键）
            if let Some(t) = cfg.tap.as_ref().filter(|t| !t.is_modifier())
                && e.code == t.code
                && (e.mods & MOD_MASK) == t.mods
            {
                s.swallowed_code = Some(e.code);
                if !e.repeat {
                    emit(HotEvent::Tap);
                }
                return true;
            }
            if s.down_code.is_some() && !s.active {
                cancel_pending(&mut s, emit);
            }
            false
        }
        KeyKind::Up => {
            if s.swallowed_code == Some(e.code) {
                s.swallowed_code = None;
                return true;
            }
            false
        }
        KeyKind::Modifier(pressed) => {
            let tap_code = cfg.tap.as_ref().filter(|t| t.is_modifier()).map(|t| t.code);
            let hold_code = cfg.hold_code;
            // 若该修饰键原本由我们追踪按下，即使中途配置变更，松开时也必须正确收尾
            if !pressed && s.down_code == Some(e.code) {
                return finish_modifier_release(&mut s, tap_code, emit, e.code);
            }
            let ours = e.code == s.down_code.unwrap_or(e.code)
                && ((hold_code != 0 && e.code == hold_code) || Some(e.code) == tap_code);
            if !ours {
                if s.down_code.is_some() && !s.active {
                    cancel_pending(&mut s, emit);
                }
                return false;
            }
            if pressed && s.down_code.is_none() {
                s.down_code = Some(e.code);
                s.pressed_at = Some(Instant::now());
                s.cancelled = false;
                s.generation += 1;
                emit(HotEvent::Press);
                if hold_code != 0 && e.code == hold_code {
                    timer.schedule(s.generation, THRESHOLD);
                }
                s.held_swallowed = cfg!(windows);
                return s.held_swallowed;
            }
            if pressed {
                return s.held_swallowed;
            }
            false
        }
    }
}

fn finish_modifier_release(
    s: &mut State,
    tap_code: Option<u32>,
    emit: &EmitFn,
    code: u32,
) -> bool {
    s.down_code = None;
    s.generation += 1;
    let swallowed = std::mem::take(&mut s.held_swallowed);
    if s.active {
        s.active = false;
        emit(HotEvent::Release);
    } else if Some(code) == tap_code
        && !s.cancelled
        && s.pressed_at.is_some_and(|t| t.elapsed() < THRESHOLD)
    {
        emit(HotEvent::Tap);
    } else {
        if !s.cancelled {
            emit(HotEvent::PressCancel);
        }
        if swallowed {
            pf::inject_key_tap(code);
        }
    }
    swallowed
}

fn cleanup_released_when_inactive(
    s: &mut State,
    emit: &EmitFn,
    e: &KeyEvent,
) -> bool {
    match e.kind {
        KeyKind::Up if s.swallowed_code == Some(e.code) => {
            s.swallowed_code = None;
            if s.combo_active {
                s.combo_active = false;
                emit(HotEvent::Release);
            }
            true
        }
        KeyKind::Modifier(false) if s.down_code == Some(e.code) => {
            s.down_code = None;
            s.generation += 1;
            let swallowed = std::mem::take(&mut s.held_swallowed);
            if s.active {
                s.active = false;
                emit(HotEvent::Release);
            } else if !s.cancelled {
                s.cancelled = true;
                emit(HotEvent::PressCancel);
            }
            swallowed
        }
        _ => false,
    }
}

fn handle_hold_combo(
    s: &mut State,
    combo: &Combo,
    emit: &EmitFn,
    e: &KeyEvent,
) -> bool {
    let cur_mods = e.mods & MOD_MASK;
    // 情况 A：单鼠标键 / 修饰键+主键
    if let Some(&main_code) = combo.codes.first() {
        if e.kind == KeyKind::Down && e.code == main_code && cur_mods == combo.mods {
            s.swallowed_code = Some(main_code);
            if !s.combo_active {
                s.combo_active = true;
                emit(HotEvent::Press);
                emit(HotEvent::LongPress);
            }
            return true;
        }
        if s.combo_active
            && ((e.kind == KeyKind::Up && e.code == main_code)
                || (matches!(e.kind, KeyKind::Modifier(false))
                    && (cur_mods & combo.mods) != combo.mods))
        {
            s.combo_active = false;
            emit(HotEvent::Release);
            if e.kind == KeyKind::Up && e.code == main_code {
                s.swallowed_code = None;
                return true;
            }
            return false;
        }
        return false;
    }
    // 情况 B：纯多修饰键组合（如 Ctrl + Alt）
    if combo.mods != 0 {
        if matches!(e.kind, KeyKind::Modifier(true)) && cur_mods == combo.mods && !s.combo_active {
            s.combo_active = true;
            emit(HotEvent::Press);
            emit(HotEvent::LongPress);
            return false;
        }
        if matches!(e.kind, KeyKind::Modifier(false))
            && s.combo_active
            && (cur_mods & combo.mods) != combo.mods
        {
            s.combo_active = false;
            emit(HotEvent::Release);
        }
    }
    false
}

fn cancel_pending(s: &mut State, emit: &EmitFn) {
    if !s.cancelled {
        s.cancelled = true;
        emit(HotEvent::PressCancel);
    }
    s.generation += 1;
    if std::mem::take(&mut s.held_swallowed)
        && let Some(c) = s.down_code
    {
        pf::inject_key(c, true);
    }
}

fn format_combo_name(mods: u8, codes: &[u32], last_event: &KeyEvent) -> String {
    let prefix = pf::mods_prefix(mods);
    if codes.is_empty() {
        prefix.trim_end_matches('+').to_string()
    } else {
        format!("{prefix}{}", pf::key_name(last_event))
    }
}

/// 录制下一次快捷键（支持键盘修饰键、组合键、功能键以及鼠标中键/侧键；Esc 取消）
fn record(sh: &Shared, s: &mut State, emit: &EmitFn, e: &KeyEvent) -> bool {
    let session = sh.recording_session.load(Ordering::Acquire);
    if s.rec_session != session {
        s.rec_session = session;
        s.rec_pending = None;
        s.rec_multi = false;
        s.rec_mods_seen = 0;
        s.rec_swallowed_down = None;
    }
    let hold_mode = sh.recording_hold.load(Ordering::Acquire);

    let finish_tap = |sc: Option<Shortcut>| {
        sh.recording.store(false, Ordering::Release);
        sh.sync_mouse_hook();
        emit(HotEvent::RecordedTap {
            session,
            shortcut: sc,
        });
    };
    let finish_hold = |combo: Option<Combo>| {
        sh.recording.store(false, Ordering::Release);
        sh.sync_mouse_hook();
        emit(HotEvent::RecordedHold { session, combo });
    };

    let mut swallow = true;
    if hold_mode {
        match e.kind {
            KeyKind::Down => {
                let mods = e.mods & MOD_MASK;
                s.rec_swallowed_down = Some(e.code);
                if pf::special(e.code) == Some(Special::Escape) && mods == 0 {
                    finish_hold(None);
                } else if pf::is_mouse_button(e.code) || mods != 0 || pf::is_function_key(e.code) {
                    let codes = vec![e.code];
                    let name = format_combo_name(mods, &codes, e);
                    finish_hold(Some(Combo { mods, codes, name }));
                }
            }
            KeyKind::Modifier(true) => {
                s.rec_mods_seen |= e.mods & MOD_MASK;
                swallow = false;
            }
            KeyKind::Modifier(false) => {
                swallow = false;
                if (e.mods & MOD_MASK) == 0 && s.rec_mods_seen.count_ones() >= 2 {
                    let mods = s.rec_mods_seen;
                    let name = format_combo_name(mods, &[], e);
                    s.rec_mods_seen = 0;
                    finish_hold(Some(Combo {
                        mods,
                        codes: vec![],
                        name,
                    }));
                } else if (e.mods & MOD_MASK) == 0 {
                    s.rec_mods_seen = 0;
                }
            }
            KeyKind::Up => {
                // 只吞掉本轮录制期间按下的键，放行开始录制前就已按住的按键抬起
                swallow = s.rec_swallowed_down == Some(e.code);
                if swallow {
                    s.rec_swallowed_down = None;
                }
            }
        }
    } else {
        match e.kind {
            KeyKind::Down => {
                let mods = e.mods & MOD_MASK;
                s.rec_swallowed_down = Some(e.code);
                if pf::special(e.code) == Some(Special::Escape) && mods == 0 {
                    finish_tap(None);
                } else if pf::is_mouse_button(e.code) || mods != 0 || pf::is_function_key(e.code) {
                    finish_tap(Some(Shortcut {
                        code: e.code,
                        mods,
                        name: pf::key_name(e),
                    }));
                }
            }
            KeyKind::Modifier(true) => {
                swallow = false;
                if s.rec_pending.is_none() && !s.rec_multi {
                    s.rec_pending = Some(e.code);
                } else {
                    s.rec_pending = None;
                    s.rec_multi = true;
                }
            }
            KeyKind::Modifier(false) => {
                swallow = false;
                if s.rec_pending == Some(e.code) {
                    s.rec_pending = None;
                    finish_tap(Some(Shortcut {
                        code: e.code,
                        mods: 0,
                        name: pf::key_name(e),
                    }));
                } else if e.mods & (MOD_MASK | pf::FN) == 0 {
                    s.rec_pending = None;
                    s.rec_multi = false;
                }
            }
            KeyKind::Up => {
                swallow = s.rec_swallowed_down == Some(e.code);
                if swallow {
                    s.rec_swallowed_down = None;
                }
            }
        }
    }

    if !sh.recording.load(Ordering::Acquire) {
        s.rec_pending = None;
        s.rec_multi = false;
        s.rec_mods_seen = 0;
        if let Some(code) = s.rec_swallowed_down.take() {
            s.swallowed_code = Some(code);
        }
    }
    swallow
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
        let sh=Arc::new(Shared::default());
        sh.paused.store(true,Ordering::Release);
        sh.picking.store(true,Ordering::Release);
        let st=Arc::new(Mutex::new(State::default()));
        let emit:EmitFn=Arc::new(|_|panic!("unexpected hotkey"));
        let timer=LongPressTimer{pending:Mutex::default(),cv:Condvar::new()};
        for code in [0x0d,0x1b,0x09,0x31,0x26,0x28] {
            let mut key=KeyEvent{kind:KeyKind::Down,code,mods:0,repeat:false,chars:None};
            assert!(!handle(&sh,&st,&timer,&emit,&key));
            st.lock().unwrap().swallowed_code=Some(code);
            key.kind=KeyKind::Up;
            assert!(handle(&sh,&st,&timer,&emit,&key));
            assert!(!handle(&sh,&st,&timer,&emit,&key));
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
        st.lock().unwrap().held_swallowed = false; // 单测不触发真实系统 SendInput
        assert!(matches!(rx.try_recv(), Ok(HotEvent::Press)));
        handle(&sh, &st, &timer, &emit, &alt_up);
        assert!(matches!(rx.try_recv(), Ok(HotEvent::PressCancel)));
        assert!(rx.try_recv().is_err());

        // 2. 按下右 Alt 后紧接着按字母键（形成组合键）→ 只发一次 PressCancel，抬起不再重复发
        handle(&sh, &st, &timer, &emit, &alt_down);
        st.lock().unwrap().held_swallowed = false;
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
        st.lock().unwrap().held_swallowed = false;
        assert!(matches!(rx.try_recv(), Ok(HotEvent::Press)));
        handle(&sh, &st, &timer, &emit, &ctrl_up);
        assert!(matches!(rx.try_recv(), Ok(HotEvent::Tap)));
        assert!(rx.try_recv().is_err());
    }
}
