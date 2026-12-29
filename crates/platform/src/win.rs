// Modified by OddlyLabs in 2026. See THIRD_PARTY_NOTICES.md for upstream provenance.
use crate::{
    ALT, CTRL, HookFn, KeyEvent, KeyKind, META, MOUSE_MIDDLE, MOUSE_X1, MOUSE_X2, MouseClickFn,
    PasteOutcome, Rect, SHIFT, WorkArea, is_safe_http_url, keys,
};
use arboard::SetExtWindows;
use base64::Engine as _;
use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HLOCAL, HWND,
    LPARAM, LRESULT, LocalFree, POINT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, GetMonitorInfoW, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, PAINTSTRUCT,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::Win32::Storage::FileSystem::GetLongPathNameW;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_CHAR,
    MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GUITHREADINFO, GWL_EXSTYLE, GetCursorPos,
    GetForegroundWindow, GetGUIThreadInfo, GetMessageW, GetWindowLongPtrW,
    GetWindowThreadProcessId, HC_ACTION, HHOOK, HWND_TOPMOST, IsWindowVisible, KBDLLHOOKSTRUCT,
    MSG, MSLLHOOKSTRUCT, PostThreadMessageW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, SetWindowsHookExW, ShowWindow, TranslateMessage,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_NCDESTROY, WM_PAINT, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows::core::{Interface, PCWSTR, PWSTR};

mod caret_context;
pub(super) use caret_context::probe_caret_context;

/// 自己注入的事件标记（dwExtraInfo），钩子里直接放行
const MAGIC: usize = 0x4F56_4B59;
const WM_APP_SYNC_MOUSE_HOOK: u32 = WM_APP + 1;

struct ComGuard(bool);

impl ComGuard {
    unsafe fn init(coinit: windows::Win32::System::Com::COINIT) -> Self {
        let hr = unsafe { CoInitializeEx(None, coinit) };
        Self(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

// ===== 全局低级键鼠钩子（单线程零锁热路径 + 按需动态挂载鼠标钩子 + 退出干净卸载） =====

struct LocalHookState {
    hook: Option<HookFn>,
    down: [bool; 256],
    intercepted_mouse: [bool; 3],
}

impl Default for LocalHookState {
    fn default() -> Self {
        Self {
            hook: None,
            down: [false; 256],
            intercepted_mouse: [false; 3],
        }
    }
}

thread_local! {
    static LOCAL_HOOK: RefCell<LocalHookState> = RefCell::new(LocalHookState::default());
}

static HOOK_READY: AtomicBool = AtomicBool::new(false);
pub fn hooks_ready() -> bool {
    HOOK_READY.load(Ordering::Acquire)
}
static HOOK_STARTED: AtomicBool = AtomicBool::new(false);
static HOOK_TID: AtomicU32 = AtomicU32::new(0);
static MOUSE_HOOK_NEEDED: AtomicBool = AtomicBool::new(false);
static MOUSE_CLICK_WATCH: AtomicBool = AtomicBool::new(false);
static MOUSE_CLICK_FN: Mutex<Option<MouseClickFn>> = Mutex::new(None);

fn notify_mouse_hook_sync() {
    let tid = HOOK_TID.load(Ordering::Acquire);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_APP_SYNC_MOUSE_HOOK, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn set_mouse_click_listener(f: Option<MouseClickFn>) {
    *MOUSE_CLICK_FN.lock().unwrap_or_else(|e| e.into_inner()) = f;
}

pub fn set_mouse_click_watch(enabled: bool) {
    let prev = MOUSE_CLICK_WATCH.swap(enabled, Ordering::AcqRel);
    if prev != enabled {
        notify_mouse_hook_sync();
    }
}

/// 告知平台层当前是否需要挂载 `WH_MOUSE_LL`（仅当快捷键含鼠标键或正在录制快捷键时为 true）
pub fn set_mouse_hook_needed(needed: bool) {
    let prev = MOUSE_HOOK_NEEDED.swap(needed, Ordering::AcqRel);
    if prev != needed {
        notify_mouse_hook_sync();
    }
}

fn should_mount_mouse_hook() -> bool {
    MOUSE_HOOK_NEEDED.load(Ordering::Acquire)
        || MOUSE_CLICK_WATCH.load(Ordering::Acquire)
        || LOCAL_HOOK.with(|cell| cell.borrow().intercepted_mouse.contains(&true))
}

/// 计算当前修饰键掩码，并自动修正因 UAC / 提权窗口丢失 key-up 导致的卡滞修饰键
fn compute_mods_reconciled(down: &mut [bool; 256], current_vk: Option<usize>) -> u8 {
    let mut m = 0;
    for (vks, bit) in [
        ([0xA2usize, 0xA3], CTRL),
        ([0xA4, 0xA5], ALT),
        ([0xA0, 0xA1], SHIFT),
        ([0x5B, 0x5C], META),
    ] {
        let mut active = false;
        for vk in vks {
            if down[vk] {
                // 非本次正在处理的键，若系统异步态已松开则自动清除残留状态
                if current_vk != Some(vk)
                    && (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) == 0
                {
                    down[vk] = false;
                } else {
                    active = true;
                }
            }
        }
        if active {
            m |= bit;
        }
    }
    m
}

fn dispatch_key(native: u32, message: u32) -> bool {
    let pressed = match message {
        WM_KEYDOWN | WM_SYSKEYDOWN => true,
        WM_KEYUP | WM_SYSKEYUP => false,
        _ => return false,
    };
    LOCAL_HOOK.with(|cell| {
        let Ok(mut state) = cell.try_borrow_mut() else {
            return false;
        };
        let index = native as usize;
        let Some(slot) = state.down.get_mut(index) else {
            return false;
        };
        let was_pressed = std::mem::replace(slot, pressed);
        let kind = match (keys::modifier(native), pressed) {
            (Some(_), _) => KeyKind::Modifier(pressed),
            (None, true) => KeyKind::Down,
            (None, false) => KeyKind::Up,
        };
        let chars = if kind == KeyKind::Down
            && !was_pressed
            && !keys::is_function_key(native)
            && keys::label(native).is_none()
        {
            let raw = unsafe { MapVirtualKeyW(native, MAPVK_VK_TO_CHAR) };
            char::from_u32(raw & 0xffff)
                .filter(|c| !c.is_control())
                .map(String::from)
        } else {
            None
        };
        let event = KeyEvent {
            code: native,
            kind,
            mods: compute_mods_reconciled(&mut state.down, Some(index)),
            repeat: was_pressed && pressed,
            chars,
        };
        state.hook.as_mut().is_some_and(|handle| handle(&event))
    })
}
unsafe extern "system" fn ll_kb_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 {
        // Windows guarantees a KBDLLHOOKSTRUCT for HC_ACTION during this callback.
        let data = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if data.dwExtraInfo != MAGIC && dispatch_key(data.vkCode, wparam.0 as u32) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn ll_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;
        if (msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN)
            && MOUSE_CLICK_WATCH.load(Ordering::Acquire)
            && let Ok(guard) = MOUSE_CLICK_FN.try_lock()
            && let Some(cb) = guard.as_ref()
        {
            cb(m.pt.x, m.pt.y);
        }
        let btn = match msg {
            WM_MBUTTONDOWN => Some((MOUSE_MIDDLE, KeyKind::Down)),
            WM_MBUTTONUP => Some((MOUSE_MIDDLE, KeyKind::Up)),
            WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let xbtn = (m.mouseData >> 16) & 0xFFFF;
                let code = match xbtn {
                    1 => Some(MOUSE_X1),
                    2 => Some(MOUSE_X2),
                    _ => None,
                };
                let kind = if msg == WM_XBUTTONDOWN {
                    KeyKind::Down
                } else {
                    KeyKind::Up
                };
                code.map(|c| (c, kind))
            }
            _ => None,
        };
        if let Some((btn_code, kind)) = btn {
            let swallowed = LOCAL_HOOK.with(|cell| {
                let mut st = cell.borrow_mut();
                let mods = compute_mods_reconciled(&mut st.down, None);
                let ev = KeyEvent {
                    kind,
                    code: btn_code,
                    mods,
                    repeat: false,
                    chars: None,
                };
                let consumed = st.hook.as_mut().is_some_and(|f| f(&ev));
                // A rebind or the end of shortcut recording can disable the hook
                // before the intercepted button comes up. Keep it until that edge.
                let held = &mut st.intercepted_mouse[(btn_code - MOUSE_MIDDLE) as usize];
                if kind == KeyKind::Down {
                    *held = consumed;
                } else if std::mem::take(held) && !MOUSE_HOOK_NEEDED.load(Ordering::Acquire) {
                    notify_mouse_hook_sync();
                }
                consumed
            });
            if swallowed {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub fn start_hook(f: HookFn) {
    if HOOK_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let worker = std::thread::Builder::new()
        .name("oddlyvoice-ll-hook".into())
        .spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            HOOK_TID.store(tid, Ordering::Release);
            LOCAL_HOOK.with(|cell| {
                cell.borrow_mut().hook = Some(f);
            });
            let module = GetModuleHandleW(None).ok();
            let hinst = module.map(Into::into);
            use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer, WM_TIMER};
            let mut kb_hook = None;
            let mut ms_hook = None;
            let sync_hooks = |kb: &mut Option<HHOOK>, ms: &mut Option<HHOOK>, refresh: bool| {
                if (kb.is_none() || refresh)
                    && let Ok(h) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_kb_proc), hinst, 0)
                    && let Some(old) = kb.replace(h)
                {
                    let _ = UnhookWindowsHookEx(old);
                }
                let want = should_mount_mouse_hook();
                if want {
                    if (ms.is_none() || refresh)
                        && let Ok(h) = SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), hinst, 0)
                        && let Some(old) = ms.replace(h)
                    {
                        let _ = UnhookWindowsHookEx(old);
                    }
                } else if let Some(old) = ms.take() {
                    let _ = UnhookWindowsHookEx(old);
                }
                HOOK_READY.store(kb.is_some() && (!want || ms.is_some()), Ordering::Release);
            };
            sync_hooks(&mut kb_hook, &mut ms_hook, false);
            let timer = SetTimer(None, 0, 5000, None);
            let mut last = std::time::Instant::now();
            let mut msg = MSG::default();
            loop {
                let r = GetMessageW(&mut msg, None, 0, 0).0;
                if r <= 0 {
                    break;
                }
                if msg.message == WM_APP_SYNC_MOUSE_HOOK
                    || (msg.message == WM_TIMER && msg.wParam.0 == timer)
                {
                    let resume = last.elapsed() > Duration::from_secs(12);
                    last = std::time::Instant::now();
                    sync_hooks(&mut kb_hook, &mut ms_hook, resume);
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            HOOK_READY.store(false, Ordering::Release);
            let _ = KillTimer(None, timer);
            if let Some(h) = ms_hook.take() {
                let _ = UnhookWindowsHookEx(h);
            }
            if let Some(h) = kb_hook {
                let _ = UnhookWindowsHookEx(h);
            }
            LOCAL_HOOK.with(|cell| {
                cell.borrow_mut().hook = None;
            });
            HOOK_TID.store(0, Ordering::Release);
            HOOK_STARTED.store(false, Ordering::Release);
        });
    if worker.is_err() {
        HOOK_STARTED.store(false, Ordering::Release);
    }
}

/// 应用退出时优雅卸载全局低级键鼠钩子并结束消息循环线程
pub fn stop_hook() {
    let tid = HOOK_TID.swap(0, Ordering::AcqRel);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

// ===== 键盘模拟与异步注入队列（避免在低级钩子回调内同步调用 SendInput） =====

fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    let ki = KEYBDINPUT {
        wVk: VIRTUAL_KEY(vk),
        wScan: scan,
        dwFlags: flags,
        dwExtraInfo: MAGIC,
        ..Default::default()
    };
    INPUT {
        Anonymous: INPUT_0 { ki },
        r#type: INPUT_KEYBOARD,
    }
}

fn send(inputs: &[INPUT]) -> bool {
    if inputs.is_empty() {
        return true;
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    sent as usize == inputs.len()
}

/// Windows 扩展键判定（右 Ctrl / 右 Alt / Win / 方向与导航键必须带 KEYEVENTF_EXTENDEDKEY，
/// 否则 Raw Input 会将右 Ctrl(0xA3) / 右 Alt(0xA5) 误判为左 Ctrl / 左 Alt）
fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0xA3 // VK_RCONTROL
            | 0xA5 // VK_RMENU
            | 0x5B // VK_LWIN
            | 0x5C // VK_RWIN
            | 0x5D // VK_APPS
            | 0x21
            ..=0x28 // PgUp..Down
            | 0x2D // Insert
            | 0x2E // Delete
            | 0x6F // Numpad Divide
    )
}

/// 构造带精确硬件扫描码与扩展键标志的 SendInput 事件，确保 Raw Input / WM_KEYDOWN / WH_KEYBOARD_LL 左右分侧完全对称
fn vk_key_input(vk: u16, up: bool) -> INPUT {
    let vsc = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC_EX) };
    let scan = (vsc & 0xFF) as u16;
    let hi = (vsc >> 8) & 0xFF;
    let extended = hi == 0xE0 || hi == 0xE1 || is_extended_vk(vk);
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    key_input(vk, scan, flags)
}

enum InjectCmd {
    Key(u16, bool),
    Tap(u16),
}

static INJECT_TX: OnceLock<mpsc::Sender<InjectCmd>> = OnceLock::new();

fn inject_sender() -> &'static mpsc::Sender<InjectCmd> {
    INJECT_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<InjectCmd>();
        let _ = std::thread::Builder::new()
            .name("oddlyvoice-key-inject".into())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        InjectCmd::Key(vk, down) => {
                            let _ = send(&[vk_key_input(vk, !down)]);
                        }
                        InjectCmd::Tap(vk) => {
                            let _ = send(&[vk_key_input(vk, false), vk_key_input(vk, true)]);
                        }
                    }
                }
            });
        tx
    })
}

pub fn inject_key(code: u32, down: bool) {
    if crate::is_mouse_button(code) || code == 0 || code > u16::MAX as u32 {
        return;
    }
    let _ = inject_sender().send(InjectCmd::Key(code as u16, down));
}

pub fn inject_key_tap(code: u32) {
    if crate::is_mouse_button(code) || code == 0 || code > u16::MAX as u32 {
        return;
    }
    let _ = inject_sender().send(InjectCmd::Tap(code as u16));
}

fn held_conflict_modifiers() -> Vec<u16> {
    const CONFLICT_MODS: [u16; 7] = [0xA0, 0xA1, 0xA3, 0xA4, 0xA5, 0x5B, 0x5C];
    let mut held = Vec::new();
    for vk in CONFLICT_MODS {
        if (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0 {
            held.push(vk);
        }
    }
    held
}

// Resolve focus and caret from the same foreground thread. A failed GUI query
// still leaves a window for the accessibility fallback, never for direct typing.
struct Foreground {
    window: HWND,
    thread: u32,
    gui: Option<GUITHREADINFO>,
}
impl Foreground {
    fn read() -> Option<Self> {
        let window = unsafe { GetForegroundWindow() };
        if window.is_invalid() {
            return None;
        }
        let thread = unsafe { GetWindowThreadProcessId(window, None) };
        if thread == 0 {
            return None;
        }
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let gui = unsafe { GetGUIThreadInfo(thread, &mut info) }
            .ok()
            .map(|()| info);
        (unsafe { GetForegroundWindow() } == window).then_some(Self {
            window,
            thread,
            gui,
        })
    }
    fn focus(&self) -> Option<HWND> {
        let info = self.gui.as_ref()?;
        [info.hwndFocus, info.hwndCaret]
            .into_iter()
            .find(|h| !h.is_invalid())
    }
    fn caret_pixels(&self) -> Option<Rect> {
        let info = self.gui.as_ref().filter(|g| !g.hwndCaret.is_invalid())?;
        let bounds = info.rcCaret;
        let width = bounds.right.checked_sub(bounds.left)?;
        let height = bounds.bottom.checked_sub(bounds.top)?;
        let mut origin = POINT {
            x: bounds.left,
            y: bounds.top,
        };
        if !unsafe { ClientToScreen(info.hwndCaret, &mut origin) }.as_bool() {
            return None;
        }
        Rect::from_pixels((origin.x, origin.y), (width, height))
    }
    fn accessible_caret(&self) -> Option<Rect> {
        let target = self
            .gui
            .as_ref()
            .map(|g| g.hwndFocus)
            .filter(|h| !h.is_invalid())
            .unwrap_or(self.window);
        msaa_caret(target)
    }
}

pub(super) fn input_target() -> Option<crate::InputTarget> {
    let active = Foreground::read()?;
    Some(crate::InputTarget {
        window: active.window.0 as isize,
        focus: active.focus()?.0 as isize,
        thread: active.thread,
    })
}

pub(super) fn edit_text(target: crate::InputTarget, remove: usize, text: &str) -> bool {
    // 在每一批 SendInput 之前核对焦点，失败后立即停止，避免在其他窗口继续退格。
    let flush =
        |inputs: &[INPUT]| inputs.is_empty() || (input_target() == Some(target) && send(inputs));
    let mut inputs = Vec::with_capacity(132);
    for vk in held_conflict_modifiers() {
        inputs.push(vk_key_input(vk, true));
    }
    for _ in 0..remove {
        inputs.push(vk_key_input(0x08, false));
        inputs.push(vk_key_input(0x08, true));
        if inputs.len() >= 128 {
            if !flush(&inputs) {
                return false;
            }
            inputs.clear();
        }
    }
    for ch in text.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            inputs.push(vk_key_input(0x0D, false));
            inputs.push(vk_key_input(0x0D, true));
        } else {
            let mut buf = [0u16; 2];
            for u in ch.encode_utf16(&mut buf).iter().copied() {
                inputs.push(key_input(0, u, KEYEVENTF_UNICODE));
                inputs.push(key_input(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
        }
        if inputs.len() >= 128 {
            if !flush(&inputs) {
                return false;
            }
            inputs.clear();
        }
    }
    flush(&inputs)
}

pub fn copy_to_clipboard(text: &str) -> bool {
    arboard::Clipboard::new()
        .and_then(|mut cb| cb.set().exclude_from_monitoring().text(text))
        .is_ok()
}

/// 仅在系统没有提供焦点和插入符句柄时才查询辅助功能。
pub fn has_input_target() -> bool {
    Foreground::read()
        .is_some_and(|active| active.focus().is_some() || active.accessible_caret().is_some())
}

/// 带目标检测的粘贴上屏：若无输入位置且未开启强制粘贴，则仅复制到剪贴板；
/// 若目标为提权窗口（UIPI 拦截 SendInput），保留识别结果在剪贴板并返回 `CopiedNoTarget` 提示用户手动粘贴。
pub fn paste_checked(text: &str, force_without_target: bool) -> PasteOutcome {
    match front_app() {
        Some(front) => front.paste(text, force_without_target),
        None => PasteOutcome::Failed,
    }
}

/// 构建原子 Ctrl+V 粘贴键序列：
/// - 释放可能残留按下的冲突修饰键（避免与快捷键刚松开的右 Alt/右 Ctrl 叠加成 Ctrl+Alt+V 或左右 Ctrl 错配）
/// - 使用明确的 `VK_LCONTROL (0xA2)` + 硬件扫描码 `0x1D`（非扩展）与 `VK_V (0x56)` + `0x2F` 严格成对按下/抬起，
///   彻底杜绝 `VK_CONTROL (0x11)` 导致的 Raw Input 左右分侧失配与左 Ctrl 粘滞问题。
fn build_paste_inputs(held_modifiers: &[u16]) -> Vec<INPUT> {
    let mut inputs = Vec::with_capacity(held_modifiers.len() + 4);
    for &vk in held_modifiers {
        inputs.push(vk_key_input(vk, true));
    }
    inputs.push(vk_key_input(0xA2, false)); // VK_LCONTROL down (scan 0x1D)
    inputs.push(vk_key_input(0x56, false)); // VK_V down (scan 0x2F)
    inputs.push(vk_key_input(0x56, true)); // VK_V up
    inputs.push(vk_key_input(0xA2, true)); // VK_LCONTROL up
    inputs
}

enum SavedClipboard {
    Text(String),
    Image(arboard::ImageData<'static>),
}

#[derive(Default)]
struct PasteRestoreState {
    generation: u64,
    original: Option<SavedClipboard>,
    sequence: Option<u32>,
}

static PASTE_STATE: Mutex<PasteRestoreState> = Mutex::new(PasteRestoreState {
    generation: 0,
    original: None,
    sequence: None,
});

impl PasteRestoreState {
    fn observe(&mut self, sequence: u32) {
        if self.sequence != Some(sequence) || sequence == 0 {
            self.original = None;
            self.sequence = None;
        }
    }
}

fn paste_now(text: &str, front: FrontApp) -> PasteOutcome {
    let target = front.target;
    let type_fallback = || {
        if target.is_some_and(|t| edit_text(t, 0, text)) {
            PasteOutcome::Pasted
        } else {
            PasteOutcome::Failed
        }
    };
    let Ok(mut cb) = arboard::Clipboard::new() else {
        return type_fallback();
    };

    let my_gen = {
        let mut st = PASTE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.observe(unsafe { GetClipboardSequenceNumber() });
        st.generation = st.generation.wrapping_add(1);
        // 连续 500ms 内快速多次粘贴时，保留最早一次用户原始剪贴板，避免覆盖为上一段听写文本
        if st.original.is_none() {
            if let Ok(t) = cb.get_text() {
                st.original = Some(SavedClipboard::Text(t));
            } else if let Ok(img) = cb.get_image() {
                st.original = Some(SavedClipboard::Image(img.to_owned_img()));
            }
        }
        st.generation
    };

    if cb.set().exclude_from_monitoring().text(text).is_err() {
        let mut st = PASTE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if st.generation == my_gen {
            st.original = None;
        }
        drop(st);
        return type_fallback();
    }
    let seq = unsafe { GetClipboardSequenceNumber() };
    {
        let mut st = PASTE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if st.generation != my_gen {
            return PasteOutcome::Failed;
        }
        st.sequence = Some(seq);
    }
    let held = held_conflict_modifiers();
    let inputs = build_paste_inputs(&held);
    if front_app() != Some(front) || !send(&inputs) {
        // UIPI 拦截（例如前台是管理员终端）：保留当前听写内容在剪贴板中，不恢复旧剪贴板
        let mut st = PASTE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if st.generation == my_gen {
            st.original = None;
        }
        return PasteOutcome::CopiedNoTarget;
    }

    let has_original = PASTE_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .original
        .is_some();
    if has_original {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            let mut st = PASTE_STATE.lock().unwrap_or_else(|e| e.into_inner());
            if st.generation != my_gen {
                return;
            }
            let Ok(mut cb) = arboard::Clipboard::new() else {
                return;
            };
            st.observe(unsafe { GetClipboardSequenceNumber() });
            if let Some(saved) = st.original.take() {
                match saved {
                    SavedClipboard::Text(t) => {
                        let _ = cb.set().exclude_from_monitoring().text(t);
                    }
                    SavedClipboard::Image(i) => {
                        let _ = cb.set().exclude_from_monitoring().image(i);
                    }
                }
            }
        });
    }
    PasteOutcome::Pasted
}

// ===== 插入符探测（Win32 极速路径 + 独立 STA 线程隔离 MSAA COM） =====

/// 只读取系统插入符，不等待跨进程辅助功能调用。
pub fn caret_fast() -> Option<Rect> {
    Foreground::read()?.caret_pixels()
}

// Two independent STA calls at most. A hung provider cannot grow a queue or
// permanently monopolize the only worker. A slot is released when COM returns.
static CARET_CALLS: AtomicUsize = AtomicUsize::new(0);
struct CaretSlot;
impl CaretSlot {
    fn acquire() -> Option<Self> {
        CARET_CALLS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < 2).then_some(n + 1)
            })
            .ok()
            .map(|_| Self)
    }
}
impl Drop for CaretSlot {
    fn drop(&mut self) {
        CARET_CALLS.fetch_sub(1, Ordering::Release);
    }
}

unsafe fn query_msaa_caret(hwnd: HWND) -> Option<Rect> {
    const CARET_OBJECT: u32 = (-8_i32) as u32;
    let mut ptr = std::ptr::null_mut();
    unsafe {
        AccessibleObjectFromWindow(hwnd, CARET_OBJECT, &IAccessible::IID, &mut ptr).ok()?;
    }
    if ptr.is_null() {
        return None;
    }
    let acc = unsafe { IAccessible::from_raw(ptr) };
    let (mut x, mut y, mut w, mut h) = (0, 0, 0, 0);
    unsafe {
        acc.accLocation(&mut x, &mut y, &mut w, &mut h, &VARIANT::from(0i32))
            .ok()?;
    }
    Rect::from_pixels((x, y), (w, h))
}

/// 当前输入焦点插入符屏幕坐标（物理像素）：先取 Win32 caret，再通过专用 STA 线程回退 MSAA caret
pub fn caret() -> Option<Rect> {
    let active = Foreground::read()?;
    active.caret_pixels().or_else(|| active.accessible_caret())
}

fn msaa_caret(target_hwnd: HWND) -> Option<Rect> {
    let slot = CaretSlot::acquire()?;
    let hwnd = target_hwnd.0 as isize;
    let (rtx, rrx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("oddlyvoice-msaa-sta".into())
        .spawn(move || {
            let _slot = slot;
            let _com = unsafe { ComGuard::init(COINIT_APARTMENTTHREADED) };
            let _ = rtx.send(unsafe { query_msaa_caret(HWND(hwnd as *mut _)) });
        })
        .ok()?;
    rrx.recv_timeout(Duration::from_millis(140)).ok().flatten()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrontApp {
    window: isize,
    process: u32,
    thread: u32,
    target: Option<crate::InputTarget>,
}

pub fn front_app() -> Option<FrontApp> {
    let h = unsafe { GetForegroundWindow() };
    if h.is_invalid() {
        return None;
    }
    let mut process = 0;
    let thread = unsafe { GetWindowThreadProcessId(h, Some(&mut process)) };
    let target = input_target();
    if thread == 0
        || process == 0
        || unsafe { GetForegroundWindow() } != h
        || target.is_some_and(|t| t.window != h.0 as isize || t.thread != thread)
    {
        return None;
    }
    Some(FrontApp {
        window: h.0 as isize,
        process,
        thread,
        target,
    })
}

pub const fn secure_input() -> bool {
    false
}

impl FrontApp {
    pub fn activate(&self) {
        let h = HWND(self.window as *mut _);
        let mut pid = 0;
        unsafe {
            if GetWindowThreadProcessId(h, Some(&mut pid)) == self.thread && pid == self.process {
                let _ = SetForegroundWindow(h);
            }
        }
    }

    pub fn paste(&self, text: &str, force: bool) -> PasteOutcome {
        self.paste_inner(text, force, |_| None).0
    }

    pub fn paste_with_caret_context(
        &self,
        text: &str,
        force: bool,
        adjust: impl FnOnce(&crate::CaretContext) -> Option<String>,
    ) -> (PasteOutcome, Option<String>) {
        self.paste_inner(text, force, |target| {
            let context = probe_caret_context(target)?
                .0
                .recv_timeout(Duration::from_millis(120))
                .ok()?;
            adjust(&context)
        })
    }

    fn paste_inner(
        &self,
        text: &str,
        force: bool,
        adjust: impl FnOnce(crate::InputTarget) -> Option<String>,
    ) -> (PasteOutcome, Option<String>) {
        // 只有本程序浮窗占用焦点时才尝试恢复，不能抢回用户切换到的其他窗口。
        let current = front_app();
        if current.is_some_and(|c| c.window != self.window && c.process == std::process::id()) {
            self.activate();
            for _ in 0..10 {
                if front_app() == Some(*self) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        if front_app() != Some(*self) {
            return (PasteOutcome::Failed, None);
        }
        if self.target.is_none() && !force {
            let outcome = if copy_to_clipboard(text) {
                PasteOutcome::CopiedNoTarget
            } else {
                PasteOutcome::Failed
            };
            return (outcome, None);
        }
        let adjusted = self.target.and_then(adjust);
        if front_app() != Some(*self) {
            return (PasteOutcome::Failed, None);
        }
        let outcome = paste_now(adjusted.as_deref().unwrap_or(text), *self);
        let adjusted = (outcome != PasteOutcome::Failed)
            .then_some(adjusted)
            .flatten();
        (outcome, adjusted)
    }
}

// ===== 系统音量压低（WASAPI 专用 COM 线程，惰性启动 + 精确端点恢复 + 退出同步等待） =====

enum DuckCmd {
    Duck(u8),
    Restore(Option<mpsc::SyncSender<()>>),
}

static DUCK_TX: OnceLock<mpsc::Sender<DuckCmd>> = OnceLock::new();
fn volume_unchanged(actual: f32, applied: f32) -> bool {
    (actual - applied).abs() < 0.0001
}

fn duck_sender() -> &'static mpsc::Sender<DuckCmd> {
    DUCK_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<DuckCmd>();
        let _ = std::thread::Builder::new()
            .name("oddlyvoice-volume-duck".into())
            .spawn(move || unsafe {
                let _com = ComGuard::init(COINIT_MULTITHREADED);
                let mut enumerator: Option<IMMDeviceEnumerator> =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok();
                let mut saved: Option<(IAudioEndpointVolume, f32, Option<f32>)> = None;

                let mut get_vol = || -> Option<IAudioEndpointVolume> {
                    if enumerator.is_none() {
                        enumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok();
                    }
                    let en = enumerator.as_ref()?;
                    let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
                    dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()
                };

                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        DuckCmd::Duck(percent) => {
                            // Restore only the property we changed on the original device.
                            if saved.is_some() {
                                continue;
                            }
                            let Some(vol) = get_vol() else {
                                continue;
                            };
                            let (Ok(level), Ok(muted)) =
                                (vol.GetMasterVolumeLevelScalar(), vol.GetMute())
                            else {
                                continue;
                            };
                            if muted.as_bool() {
                                continue;
                            }
                            let percent = percent.clamp(20, 100);
                            if percent == 100 {
                                if vol.SetMute(true, std::ptr::null()).is_ok() {
                                    saved = Some((vol, level, None));
                                }
                            } else {
                                let target = level * (100 - percent) as f32 / 100.;
                                if vol
                                    .SetMasterVolumeLevelScalar(target, std::ptr::null())
                                    .is_ok()
                                {
                                    let applied =
                                        vol.GetMasterVolumeLevelScalar().unwrap_or(target);
                                    saved = Some((vol, level, Some(applied)));
                                }
                            }
                        }
                        DuckCmd::Restore(ack) => {
                            if let Some((vol, original, applied)) = saved.take() {
                                if let Some(applied) = applied {
                                    if vol
                                        .GetMasterVolumeLevelScalar()
                                        .is_ok_and(|actual| volume_unchanged(actual, applied))
                                    {
                                        let _ = vol
                                            .SetMasterVolumeLevelScalar(original, std::ptr::null());
                                    }
                                } else if vol.GetMute().is_ok_and(|muted| muted.as_bool()) {
                                    let _ = vol.SetMute(false, std::ptr::null());
                                }
                            }
                            if let Some(tx) = ack {
                                let _ = tx.send(());
                            }
                        }
                    }
                }
            });
        tx
    })
}

pub fn volume_duck(percent: u8) {
    let _ = duck_sender().send(DuckCmd::Duck(percent));
}

pub fn volume_restore() {
    if let Some(tx) = DUCK_TX.get() {
        let _ = tx.send(DuckCmd::Restore(None));
    }
}

/// 进程退出时同步等待音量恢复完成（最多 300ms），避免进程退出中断 COM 调用导致系统残留静音
pub fn volume_restore_sync() {
    if let Some(tx) = DUCK_TX.get() {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if tx.send(DuckCmd::Restore(Some(ack_tx))).is_ok() {
            let _ = ack_rx.recv_timeout(Duration::from_millis(300));
        }
    }
}

// ===== 显示器工作区、真实每屏 DPI 与浮窗 Win32 控制 =====

pub fn monitor_work_area_for_point(x: i32, y: i32) -> Option<WorkArea> {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut info).as_bool() {
            return None;
        }
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let scale = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x >= 48
        {
            (dpi_x as f64 / 96.0).clamp(0.5, 4.0)
        } else {
            1.0
        };
        let r = info.rcWork;
        Some(WorkArea {
            x: r.left as f64,
            y: r.top as f64,
            w: (r.right - r.left) as f64,
            h: (r.bottom - r.top) as f64,
            scale,
        })
    }
}

pub fn cursor_monitor_work_area() -> Option<WorkArea> {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            return monitor_work_area_for_point(pt.x, pt.y);
        }
        monitor_work_area_for_point(0, 0)
    }
}

/// 读取当前鼠标指针屏幕物理坐标（< 0.01ms）
pub fn cursor_pos() -> Option<(f64, f64)> {
    unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt)
            .is_ok()
            .then_some((pt.x as f64, pt.y as f64))
    }
}

const HIDDEN_PAINT_SUBCLASS_ID: usize = 0x4F56_5041; // "OVPA"

/// 防止 `gpui-fast-windows` 在窗口隐藏（`!WS_VISIBLE`）时陷入 `WM_PAINT` 死循环：
/// `gpui-fast-windows` 在 `WM_PAINT` 中仅调用 `ValidateRect(hwnd, None)` 而非 `BeginPaint`/`EndPaint`。
/// 在 Windows `win32k` 中，对不可见窗口调用 `ValidateRect` 会直接跳过而不清除脏更新区，
/// 导致 `GetMessageW` 以每秒数千次持续合成 `WM_PAINT`、在托盘空闲态吃满单核 CPU。
/// 当窗口不可见且收到系统合成的 `WM_PAINT`（`wparam == 0`）时，用 `BeginPaint`/`EndPaint`
/// 真正清空更新区即可消除空转；窗口重新可见后完全透明透传给原窗口过程。
unsafe extern "system" fn hidden_paint_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid: usize,
    _ref_data: usize,
) -> LRESULT {
    if msg == WM_PAINT && wparam.0 == 0 && !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        let mut ps = PAINTSTRUCT::default();
        unsafe {
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
        }
        return LRESULT(0);
    }
    if msg == WM_NCDESTROY {
        unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(hidden_paint_subclass_proc), uid);
        }
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// 为原生窗口安装隐藏态 `WM_PAINT` 防护子类（幂等，仅在窗口所属 UI 线程生效）
pub fn install_hidden_paint_guard(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let h = HWND(hwnd as *mut _);
        if GetWindowThreadProcessId(h, None) != GetCurrentThreadId() {
            return;
        }
        let _ = SetWindowSubclass(
            h,
            Some(hidden_paint_subclass_proc),
            HIDDEN_PAINT_SUBCLASS_ID,
            0,
        );
    }
}

pub fn configure_overlay_window(hwnd: isize, click_through: bool) {
    if hwnd == 0 {
        return;
    }
    install_hidden_paint_guard(hwnd);
    unsafe {
        let h = HWND(hwnd as *mut _);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let mut next = (ex & !(WS_EX_APPWINDOW.0 as isize))
            | (WS_EX_TOOLWINDOW.0 as isize)
            | (WS_EX_NOACTIVATE.0 as isize)
            | (WS_EX_TOPMOST.0 as isize);
        if click_through {
            next |= (WS_EX_TRANSPARENT.0 as isize) | (WS_EX_LAYERED.0 as isize);
        } else {
            next &= !(WS_EX_TRANSPARENT.0 as isize);
        }
        SetWindowLongPtrW(h, GWL_EXSTYLE, next);
        // 透明浮窗由 DirectComposition 自行绘制圆角与投影，禁用 DWM 外框、圆角裁剪与矩形阴影
        let policy = DWMNCRP_DISABLED.0 as u32;
        let _ = DwmSetWindowAttribute(
            h,
            DWMWA_NCRENDERING_POLICY,
            (&raw const policy).cast(),
            std::mem::size_of_val(&policy) as u32,
        );
        let corner = DWMWCP_DONOTROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            h,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast(),
            std::mem::size_of_val(&corner) as u32,
        );
        let no_border = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            h,
            DWMWA_BORDER_COLOR,
            (&raw const no_border).cast(),
            std::mem::size_of_val(&no_border) as u32,
        );
        let _ = SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

pub fn position_window(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let hwin = HWND(hwnd as *mut _);
        let _ = SetWindowPos(hwin, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
    }
}

pub fn show_window(hwnd: isize, activate: bool) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let hwin = HWND(hwnd as *mut _);
        let _ = ShowWindow(hwin, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
        if activate {
            let _ = SetForegroundWindow(hwin);
        } else {
            let _ = SetWindowPos(
                hwin,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

pub fn hide_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    install_hidden_paint_guard(hwnd);
    unsafe {
        let _ = ShowWindow(HWND(hwnd as *mut _), SW_HIDE);
    }
}

/// 强制标记浮窗客户区需重绘，确保首次 ShowWindow(SW_SHOWNOACTIVATE) 立刻触发 WM_PAINT 呈现首帧
pub fn invalidate_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = InvalidateRect(Some(HWND(hwnd as *mut _)), None, false);
    }
}

mod autostart;
pub use autostart::{autostart_status, reconcile_autostart, set_autostart_checked};

mod shortcuts;
pub use shortcuts::{
    init_app_identity, reconcile_shortcuts, reveal_start_menu_shortcut, set_desktop_shortcut,
    set_start_menu_shortcut, shortcuts_status,
};

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn os_str_to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// 展开 Windows 8.3 短路径（如 `RUNNER~1` -> `runneradmin`）；若目标文件不存在则回溯到最近存在的父目录展开
fn expand_long_win_path(p: &Path) -> PathBuf {
    fn query(path: &Path) -> Option<PathBuf> {
        let wide = os_str_to_wide(path.as_os_str());
        unsafe {
            let needed = GetLongPathNameW(PCWSTR(wide.as_ptr()), None);
            if needed == 0 {
                return None;
            }
            let mut buf = vec![0u16; needed as usize];
            let written = GetLongPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf));
            if written == 0 || (written as usize) >= buf.len() {
                return None;
            }
            Some(PathBuf::from(OsString::from_wide(&buf[..written as usize])))
        }
    }
    if let Some(full) = query(p) {
        return full;
    }
    let mut tail = Vec::new();
    let mut cur = p;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else { break };
        cur = parent;
        if let Some(mut expanded) = query(cur) {
            for seg in tail.into_iter().rev() {
                expanded.push(seg);
            }
            return expanded;
        }
    }
    p.to_path_buf()
}

fn normalize_win_path(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let unified = if raw.contains('/') {
        PathBuf::from(raw.replace('/', r"\"))
    } else {
        p.to_path_buf()
    };
    let expanded = expand_long_win_path(&unified);
    let expanded_raw = expanded.to_string_lossy();
    let stripped = expanded_raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| expanded_raw.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| expanded_raw.into_owned());
    stripped.replace('/', r"\")
}

/// Windows 路径规范化比对（忽略大小写、斜杠方向、`\\?\` 前缀以及 8.3 短路径与长路径差异）
pub(super) fn paths_equal_windows(a: &Path, b: &Path) -> bool {
    normalize_win_path(a).eq_ignore_ascii_case(&normalize_win_path(b))
}

// ===== Windows DPAPI 本地密钥透明加解密（当前用户凭据保护，兼容旧明文配置） =====

const DPAPI_PREFIX: &str = "dpapi:";

pub fn protect_secret(plain: &str) -> Result<String, &'static str> {
    if plain.is_empty() || plain.starts_with(DPAPI_PREFIX) {
        return Ok(plain.to_string());
    }
    let in_bytes = plain.as_bytes();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: in_bytes.len() as u32,
        pbData: in_bytes.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .is_ok()
    };
    if !ok || out_blob.pbData.is_null() {
        return Err("Windows 无法加密密钥");
    }
    let enc = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let encoded = base64::engine::general_purpose::STANDARD.encode(enc);
    unsafe {
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast())));
    }
    Ok(format!("{DPAPI_PREFIX}{encoded}"))
}

pub fn unprotect_secret(stored: &str) -> Result<String, &'static str> {
    let Some(b64) = stored.strip_prefix(DPAPI_PREFIX) else {
        return Ok(stored.to_string());
    };
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
        return Err("密文格式无效");
    };
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: raw.len() as u32,
        pbData: raw.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .is_ok()
    };
    if !ok || out_blob.pbData.is_null() {
        return Err("当前 Windows 账户无法解密密钥");
    }
    let plain = unsafe {
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        String::from_utf8(slice.to_vec()).map_err(|_| "密钥编码无效")
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast())));
    }
    plain
}

// ===== 单实例锁与安全 ShellExecuteW 外链/目录打开 =====

static INSTANCE_HANDLE: AtomicUsize = AtomicUsize::new(0);

pub fn acquire_single_instance() -> bool {
    unsafe {
        let name = to_wide("Local\\OddlyVoiceSingleInstanceMutex");
        match CreateMutexW(None, false, PCWSTR(name.as_ptr())) {
            Ok(h) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(h);
                    return false;
                }
                let prev = INSTANCE_HANDLE.swap(h.0 as usize, Ordering::AcqRel);
                if prev != 0 {
                    let _ = CloseHandle(HANDLE(prev as *mut _));
                }
                true
            }
            Err(e) => {
                // ERROR_ACCESS_DENIED 表示其他权限上下文已创建同名互斥体，安全起见按已存在处理
                e.code() != ERROR_ACCESS_DENIED.to_hresult()
            }
        }
    }
}

pub fn release_single_instance() {
    let raw = INSTANCE_HANDLE.swap(0, Ordering::AcqRel);
    if raw != 0 {
        unsafe {
            let _ = CloseHandle(HANDLE(raw as *mut _));
        }
    }
}

fn shell_open_wide(target: &[u16]) {
    let verb = to_wide("open");
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn open_url(url: &str) {
    if !is_safe_http_url(url) {
        return;
    }
    let target = to_wide(url.trim());
    shell_open_wide(&target);
}

pub fn open_folder(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    let target = os_str_to_wide(path.as_os_str());
    shell_open_wide(&target);
}

/// 打开 Windows 原生文件选择对话框，支持单选或多选本地 `.ovp.json` / `.json` 插件清单（或本地 `index.json`）
pub fn pick_plugin_files() -> Vec<std::path::PathBuf> {
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let mut filter: Vec<u16> =
        "OddlyVoice 插件 (*.ovp.json;*.json)\0*.ovp.json;*.json\0所有文件 (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
    let title: Vec<u16> = "导入本地 OddlyVoice 插件（支持多选）\0"
        .encode_utf16()
        .collect();
    let mut file_buf = vec![0u16; 32768];
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: PCWSTR(filter.as_mut_ptr()),
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_ALLOWMULTISELECT
            | OFN_EXPLORER
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    let ok = unsafe { GetOpenFileNameW(&mut ofn).as_bool() };
    if !ok {
        return Vec::new();
    }
    // Explorer 多选格式：dir\0file1\0file2\0\0；单选格式：full_path\0\0
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0usize;
    while start < file_buf.len() {
        let Some(rel_end) = file_buf[start..].iter().position(|&c| c == 0) else {
            break;
        };
        if rel_end == 0 {
            break;
        }
        parts.push(String::from_utf16_lossy(&file_buf[start..start + rel_end]));
        start += rel_end + 1;
    }
    match parts.len() {
        0 => Vec::new(),
        1 => vec![std::path::PathBuf::from(&parts[0])],
        _ => {
            let dir = std::path::PathBuf::from(&parts[0]);
            parts[1..].iter().map(|name| dir.join(name)).collect()
        }
    }
}

/// 打开 Windows 原生文件选择对话框，用于选择单个本地 `.ovp.json` / `.json` 插件清单
pub fn pick_plugin_file() -> Option<std::path::PathBuf> {
    pick_plugin_files().into_iter().next()
}

// ===== 权限（Windows 恒为已授权） =====

pub fn open_mic() {
    shell_open_wide(&to_wide("ms-settings:privacy-microphone"));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn focus_prefers_control_then_caret_and_rejects_invalid_bounds() {
        let window = HWND(std::ptr::dangling_mut());
        let control = HWND(std::ptr::without_provenance_mut(2));
        let mut state = Foreground {
            window,
            thread: 1,
            gui: None,
        };
        assert_eq!(state.focus(), None);
        state.gui = Some(GUITHREADINFO {
            hwndFocus: control,
            hwndCaret: window,
            ..Default::default()
        });
        assert_eq!(state.focus(), Some(control));
        state.gui.as_mut().unwrap().hwndFocus = HWND::default();
        assert_eq!(state.focus(), Some(window));
        assert!(Rect::from_pixels((0, 0), (-1, 10)).is_none());
        assert!(Rect::from_pixels((0, 0), (0, 0)).is_none());
        assert!(Rect::from_pixels((-1200, 60), (0, 16)).is_some());
    }

    #[test]
    fn delivery_identity_includes_focus_process_and_window() {
        let focus = crate::InputTarget {
            window: 1,
            focus: 2,
            thread: 3,
        };
        let original = FrontApp {
            window: 1,
            process: 4,
            thread: 3,
            target: Some(focus),
        };
        assert_ne!(
            original,
            FrontApp {
                process: 5,
                ..original
            }
        );
        assert_ne!(
            original,
            FrontApp {
                window: 5,
                ..original
            }
        );
        assert_ne!(
            original,
            FrontApp {
                target: None,
                ..original
            }
        );
        assert_ne!(
            original,
            FrontApp {
                target: Some(crate::InputTarget { focus: 6, ..focus }),
                ..original
            }
        );
    }

    #[test]
    fn external_clipboard_or_volume_change_cancels_restore() {
        let mut state = PasteRestoreState {
            generation: 1,
            sequence: Some(40),
            original: Some(SavedClipboard::Text("test".into())),
        };
        state.observe(40);
        assert!(state.original.is_some());
        state.observe(41);
        assert!(state.original.is_none());
        assert!(volume_unchanged(0.35, 0.35));
        assert!(!volume_unchanged(0.72, 0.35));
    }

    #[test]
    fn paste_inputs_use_paired_lcontrol_with_hardware_scancodes() {
        let inputs = build_paste_inputs(&[0xA5]); // 右 Alt 残留抬起 + LCtrl+V
        assert_eq!(inputs.len(), 5);
        unsafe {
            // 0: 右 Alt 抬起必须携带 EXTENDEDKEY 与 KEYUP
            let ralt = inputs[0].Anonymous.ki;
            assert_eq!(ralt.wVk.0, 0xA5);
            assert!(ralt.dwFlags.contains(KEYEVENTF_EXTENDEDKEY));
            assert!(ralt.dwFlags.contains(KEYEVENTF_KEYUP));
            assert_eq!(ralt.dwExtraInfo, MAGIC);

            // 1 & 4: 左 Ctrl(0xA2) 成对按下/抬起，带硬件扫描码 0x1D 且不含 EXTENDEDKEY
            let lctrl_down = inputs[1].Anonymous.ki;
            let lctrl_up = inputs[4].Anonymous.ki;
            assert_eq!(lctrl_down.wVk.0, 0xA2);
            assert_eq!(lctrl_up.wVk.0, 0xA2);
            assert_eq!(lctrl_down.wScan, 0x1D);
            assert_eq!(lctrl_up.wScan, 0x1D);
            assert!(!lctrl_down.dwFlags.contains(KEYEVENTF_EXTENDEDKEY));
            assert!(!lctrl_up.dwFlags.contains(KEYEVENTF_EXTENDEDKEY));
            assert!(!lctrl_down.dwFlags.contains(KEYEVENTF_KEYUP));
            assert!(lctrl_up.dwFlags.contains(KEYEVENTF_KEYUP));

            // 2 & 3: V 键成对按下/抬起
            let v_down = inputs[2].Anonymous.ki;
            let v_up = inputs[3].Anonymous.ki;
            assert_eq!(v_down.wVk.0, 0x56);
            assert_eq!(v_up.wVk.0, 0x56);
            assert_eq!(v_down.wScan, 0x2F);
            assert_eq!(v_up.wScan, 0x2F);
            assert!(!v_down.dwFlags.contains(KEYEVENTF_KEYUP));
            assert!(v_up.dwFlags.contains(KEYEVENTF_KEYUP));
        }
    }

    #[test]
    fn rcontrol_inject_sets_extended_flag() {
        let rc_down = vk_key_input(0xA3, false);
        let rc_up = vk_key_input(0xA3, true);
        unsafe {
            assert_eq!(rc_down.Anonymous.ki.wVk.0, 0xA3);
            assert_eq!(rc_down.Anonymous.ki.wScan, 0x1D);
            assert!(rc_down.Anonymous.ki.dwFlags.contains(KEYEVENTF_EXTENDEDKEY));
            assert!(rc_up.Anonymous.ki.dwFlags.contains(KEYEVENTF_EXTENDEDKEY));
            assert!(rc_up.Anonymous.ki.dwFlags.contains(KEYEVENTF_KEYUP));
        }
    }

    #[test]
    fn dpapi_protects_and_unprotects_secrets_and_passes_through_plaintext() {
        let secret = "sk-test-1234567890-你好";
        let protected = protect_secret(secret).unwrap();
        assert!(protected.starts_with(DPAPI_PREFIX));
        assert_ne!(protected, secret);
        assert_eq!(unprotect_secret(&protected).unwrap(), secret);
        // 幂等保护
        assert_eq!(protect_secret(&protected).unwrap(), protected);
        // 兼容旧明文配置
        assert_eq!(
            unprotect_secret("sk-legacy-plain").unwrap(),
            "sk-legacy-plain"
        );
        // 空串保持空串
        assert_eq!(protect_secret(""), Ok(String::new()));
        assert_eq!(unprotect_secret(""), Ok(String::new()));
    }

    #[test]
    fn windows_path_comparison_expands_83_short_paths_even_after_leaf_removal() {
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;

        let root = std::env::temp_dir().join(format!(
            "oddlyvoice-long-shortpath-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let exe = root.join("VeryLongSubDirectoryName").join("OddlyVoice.exe");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"stub").unwrap();

        let long_path = expand_long_win_path(&exe);
        let wide = os_str_to_wide(long_path.as_os_str());
        let short_path = unsafe {
            let needed = GetShortPathNameW(PCWSTR(wide.as_ptr()), None);
            if needed > 0 {
                let mut buf = vec![0u16; needed as usize];
                let written = GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf));
                (written > 0 && (written as usize) < buf.len())
                    .then(|| PathBuf::from(OsString::from_wide(&buf[..written as usize])))
            } else {
                None
            }
        };

        if let Some(short) = short_path {
            assert!(paths_equal_windows(&short, &long_path));
            let verbatim_short = PathBuf::from(format!(r"\\?\{}", short.display()));
            assert!(paths_equal_windows(&verbatim_short, &long_path));

            // 模拟目标文件已被移走/删除，但父目录链中存在 8.3 短路径（如 CI 的 RUNNER~1）
            let short_parent_with_long_leaf = short.parent().unwrap().join("OddlyVoice.exe");
            std::fs::remove_file(&exe).unwrap();
            assert!(paths_equal_windows(
                &short_parent_with_long_leaf,
                &long_path
            ));
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hidden_paint_guard_clears_update_region_when_hidden_and_passes_through_when_visible() {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{GetUpdateRect, ValidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SendMessageW,
            WNDCLASSW, WS_CAPTION, WS_CLIPSIBLINGS, WS_EX_TOOLWINDOW, WS_SYSMENU,
        };

        static BASE_PAINTS: AtomicU32 = AtomicU32::new(0);
        unsafe extern "system" fn validate_only_wndproc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            if msg == WM_PAINT {
                BASE_PAINTS.fetch_add(1, Ordering::Relaxed);
                unsafe {
                    let _ = ValidateRect(Some(hwnd), None);
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        let cls_name = to_wide(&format!(
            "OddlyVoiceHiddenPaintTest_{}_{}",
            std::process::id(),
            unsafe { GetCurrentThreadId() }
        ));
        let hinst = unsafe { GetModuleHandleW(None).unwrap() };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(validate_only_wndproc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(cls_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(cls_name.as_ptr()),
                PCWSTR::null(),
                WS_CAPTION | WS_SYSMENU | WS_CLIPSIBLINGS,
                -32000,
                -32000,
                200,
                120,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .expect("create hidden test window")
        };

        BASE_PAINTS.store(0, Ordering::Relaxed);
        let raw = hwnd.0 as isize;
        // 幂等重复安装不得叠加多次或破坏子类链
        install_hidden_paint_guard(raw);
        install_hidden_paint_guard(raw);

        // 隐藏态标脏并派发 WM_PAINT：防护子类通过 BeginPaint/EndPaint 彻底清空脏区，避免空转
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        let mut rect = RECT::default();
        let still_dirty = unsafe { GetUpdateRect(hwnd, Some(&mut rect), false) }.as_bool();
        assert!(!still_dirty, "hidden WM_PAINT must clear update rect");
        assert_eq!(
            BASE_PAINTS.load(Ordering::Relaxed),
            0,
            "hidden WM_PAINT must not spin into ValidateRect-only base proc"
        );

        // 显示后派发 WM_PAINT：完全透传给原窗口过程
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(
            BASE_PAINTS.load(Ordering::Relaxed),
            1,
            "visible WM_PAINT must forward to base window procedure"
        );

        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}
