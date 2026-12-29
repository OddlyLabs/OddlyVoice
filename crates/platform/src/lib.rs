// Modified by OddlyLabs in 2026. See THIRD_PARTY_NOTICES.md for upstream provenance.
//! 平台相关能力：全局键鼠钩子、模拟输入/粘贴、输入位置检测、系统音量压低、开机自启、浮窗控制与本地密钥保护

#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as imp;
#[cfg(not(windows))]
mod mac;
#[cfg(not(windows))]
use mac as imp;
mod keys;
pub use keys::{
    HoldKey, default_shortcuts, hold_keys, is_function_key, key_name, modifier, mods_prefix,
    special,
};

pub use imp::{
    FrontApp, acquire_single_instance, autostart_status, caret, caret_fast,
    configure_overlay_window, copy_to_clipboard, cursor_monitor_work_area, cursor_pos, front_app,
    has_input_target, hide_window, hooks_ready, init_app_identity, inject_key, inject_key_tap,
    install_hidden_paint_guard, invalidate_window, monitor_work_area_for_point, open_folder,
    open_url, paste_checked, pick_plugin_file, pick_plugin_files, position_window, protect_secret,
    reconcile_autostart, reconcile_shortcuts, release_single_instance, reveal_start_menu_shortcut,
    secure_input, set_autostart_checked, set_desktop_shortcut, set_mouse_click_listener,
    set_mouse_click_watch, set_mouse_hook_needed, set_start_menu_shortcut, shortcuts_status,
    show_window, start_hook, stop_hook, unprotect_secret, volume_duck, volume_restore,
    volume_restore_sync,
};

/// Windows AppUserModelID（统一进程、开始菜单与桌面快捷方式身份，避免任务栏图标重复）
pub const APP_USER_MODEL_ID: &str = "OddlyLabs.OddlyVoice";

/// 开机自启时附加给可执行文件的启动参数，用于识别由系统登录触发的启动。
pub const AUTOSTART_ARG: &str = "--autostart";

/// 桌面 / 开始菜单快捷方式的实时状态
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutState {
    /// 快捷方式已存在且指向当前程序
    Active,
    /// 快捷方式已存在但指向其他路径（如便携版移动目录或另一安装位置）
    Stale(std::path::PathBuf),
    /// 尚未创建
    Missing,
}

/// 桌面与开始菜单快捷方式汇总状态
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutsStatus {
    pub supported: bool,
    pub desktop: Result<ShortcutState, String>,
    pub start_menu: Result<ShortcutState, String>,
}

impl ShortcutsStatus {
    pub fn unsupported() -> Self {
        Self {
            supported: false,
            desktop: Ok(ShortcutState::Missing),
            start_menu: Ok(ShortcutState::Missing),
        }
    }
}

pub fn autostart_enabled() -> bool {
    autostart_status().unwrap_or(false)
}

pub fn set_autostart(enable: bool) -> bool {
    set_autostart_checked(enable).is_ok()
}

// These bit positions are persisted in shortcut settings.
pub const CTRL: u8 = 1 << 0;
pub const ALT: u8 = 1 << 1;
pub const SHIFT: u8 = 1 << 2;
pub const META: u8 = 1 << 3;
pub const FN: u8 = 1 << 4;

/// 鼠标按键虚拟键码（与键盘键码分离）
pub const MOUSE_MIDDLE: u32 = 0x1004;
pub const MOUSE_X1: u32 = 0x1005;
pub const MOUSE_X2: u32 = 0x1006;

pub fn is_mouse_button(code: u32) -> bool {
    matches!(code, MOUSE_MIDDLE | MOUSE_X1 | MOUSE_X2)
}

/// 校验外链 URL 是否为安全的 http/https 地址且不含控制字符
pub fn is_safe_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

/// A modifier reports its resulting state. Other keys use separate edges.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum KeyKind {
    Modifier(bool),
    Down,
    Up,
}
impl KeyKind {
    pub fn released(self) -> bool {
        matches!(self, Self::Up | Self::Modifier(false))
    }
}
#[derive(Debug, Clone)]
pub struct KeyEvent {
    /// Native scan position or one of the mouse constants above.
    pub code: u32,
    pub kind: KeyKind,
    pub repeat: bool,
    /// Modifier mask after processing this edge.
    pub mods: u8,
    pub chars: Option<String>,
}

/// 返回 true 表示吞掉该键鼠事件
pub type HookFn = Box<dyn FnMut(&KeyEvent) -> bool + Send>;

/// 全局鼠标左/右键点击观察回调（仅监听不拦截，坐标为屏幕物理像素）
pub type MouseClickFn = Box<dyn Fn(i32, i32) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Special {
    Escape,
    Enter,
    Tab,
    Up,
    Down,
    Digit(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteOutcome {
    /// 已成功上屏
    Pasted,
    /// 检测到无输入焦点（或目标为更高权限窗口无法注入按键）：已复制到剪贴板
    CopiedNoTarget,
    /// 剪贴板与按键注入均未能完成。
    Failed,
}

#[derive(Clone, Copy, Debug)]
pub struct WorkArea {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub scale: f64,
}

/// Coordinates use display pixels when physical is true and logical points otherwise.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub physical: bool,
}
impl Rect {
    pub fn from_pixels(origin: (i32, i32), size: (i32, i32)) -> Option<Self> {
        let (w, h) = size;
        (w >= 0 && h >= 0 && (w != 0 || h != 0)).then_some(Self {
            x: origin.0.into(),
            y: origin.1.into(),
            w: w.into(),
            h: h.into(),
            physical: true,
        })
    }
}
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum MicStatus {
    Undetermined,
    Granted,
    Denied,
}
/// The Windows permission panel is exposed separately from opening a stream.
pub mod perm {
    pub use super::imp::open_mic;
    pub const fn accessibility(_: bool) -> bool {
        true
    }
    pub const fn mic() -> super::MicStatus {
        super::MicStatus::Granted
    }
    pub fn request_mic() {}
    pub fn open_accessibility() {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InputTarget {
    window: isize,
    focus: isize,
    thread: u32,
}

pub struct CaretContext {
    pub before: String,
    pub after: String,
}

/// An optional, read-only lookup started before the first streaming edit.
pub struct CaretContextProbe(std::sync::mpsc::Receiver<CaretContext>);

impl CaretContextProbe {
    pub fn try_read(self) -> Option<CaretContext> {
        self.0.try_recv().ok()
    }
}

/// 仅允许在开始录音时的窗口和焦点控件内修订文本。中断后即使焦点切回也不再退格。
pub struct Typer {
    target: Option<InputTarget>,
    typed: String,
}

impl Default for Typer {
    fn default() -> Self {
        Self {
            target: imp::input_target(),
            typed: String::new(),
        }
    }
}

impl Typer {
    pub fn probe_caret_context(&self) -> Option<CaretContextProbe> {
        self.target.and_then(imp::probe_caret_context)
    }

    pub fn update(&mut self, text: &str) -> bool {
        self.update_with(text, imp::input_target, imp::edit_text)
    }

    fn update_with(
        &mut self,
        text: &str,
        current: impl FnOnce() -> Option<InputTarget>,
        send: impl FnOnce(InputTarget, usize, &str) -> bool,
    ) -> bool {
        let Some(original) = self.target else {
            return false;
        };
        if self.typed == text {
            return true;
        }
        if current() != Some(original) {
            self.target = None;
            return false;
        }
        // 使用 UTF-8 字节边界借用新后缀，避免每个临时结果都创建两份字符数组。
        let common = self
            .typed
            .chars()
            .zip(text.chars())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum::<usize>();
        let remove = self.typed[common..].chars().filter(|c| *c != '\r').count();
        if !send(original, remove, &text[common..]) {
            self.target = None;
            return false;
        }
        self.typed.truncate(common);
        self.typed.push_str(&text[common..]);
        true
    }

    pub fn finish(&mut self) {
        self.target = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_stops_on_focus_change_or_partial_injection() {
        let original = InputTarget {
            window: 1,
            focus: 2,
            thread: 3,
        };
        for current in [
            None,
            Some(InputTarget {
                window: 4,
                ..original
            }),
            Some(InputTarget {
                focus: 4,
                ..original
            }),
            Some(original),
        ] {
            let mut typer = Typer {
                target: Some(original),
                typed: "公园散步".into(),
            };
            assert!(!typer.update_with(
                "公园走走",
                || current,
                |_, n, tail| {
                    assert_eq!(current, Some(original));
                    assert_eq!((n, tail), (2, "走走"));
                    false
                }
            ));
            assert!(!typer.update_with(
                "定稿",
                || Some(original),
                |_, _, _| panic!("must not resume")
            ));
            assert_eq!(typer.typed, "公园散步");
        }
    }

    #[test]
    fn streaming_only_replaces_the_changed_suffix_once() {
        let target = InputTarget {
            window: 1,
            focus: 2,
            thread: 3,
        };
        let mut typer = Typer {
            target: Some(target),
            typed: "你好🌏".into(),
        };
        assert!(typer.update_with(
            "你好世界",
            || Some(target),
            |_, n, tail| (n, tail) == (1, "世界")
        ));
        assert!(typer.update_with("你好世界", || Some(target), |_, _, _| panic!()));
    }

    #[test]
    fn key_name_ignores_nul_and_control_characters() {
        let ev = KeyEvent {
            kind: KeyKind::Down,
            code: 0xBE,
            mods: 0,
            repeat: false,
            chars: Some("\0\r\n".into()),
        };
        assert_eq!(key_name(&ev), "#190");

        let printable = KeyEvent {
            kind: KeyKind::Down,
            code: 0x41,
            mods: 0,
            repeat: false,
            chars: Some("a".into()),
        };
        assert_eq!(key_name(&printable), "A");
    }

    #[test]
    fn safe_http_url_rejects_non_http_and_control_chars() {
        assert!(is_safe_http_url("https://github.com/OddlyLabs/OddlyVoice"));
        assert!(is_safe_http_url("http://127.0.0.1:8080/test"));
        assert!(!is_safe_http_url("file:///C:/Windows/System32/calc.exe"));
        assert!(!is_safe_http_url("ms-msdt:/id"));
        assert!(!is_safe_http_url("https://example.com/\nfoo"));
    }

    #[test]
    fn streaming_edit_scripts_reconstruct_the_target_and_stop_at_every_focus_boundary() {
        let original = InputTarget {
            window: 1,
            focus: 2,
            thread: 3,
        };
        let words = [
            "",
            "新",
            "新词",
            "🍎",
            "👩‍💻",
            "e\u{301}",
            "中\n文",
            "中文🍏",
            "新词🍎",
        ];
        for old in words {
            for new in words {
                let mut typer = Typer {
                    target: Some(original),
                    typed: old.into(),
                };
                let mut visible = old.to_owned();
                assert!(typer.update_with(
                    new,
                    || Some(original),
                    |target, remove, tail| {
                        assert_eq!(target, original);
                        for _ in 0..remove {
                            visible.pop().expect("over-deletion");
                        }
                        visible.push_str(tail);
                        true
                    }
                ));
                assert_eq!(visible, new);
                assert!(typer.update_with(
                    new,
                    || Some(original),
                    |_, _, _| panic!("duplicate edit")
                ));
                assert!(!typer.update_with(
                    "终",
                    || Some(InputTarget {
                        thread: 4,
                        ..original
                    }),
                    |_, _, _| panic!("changed focus")
                ));
                assert!(!typer.update_with("重试", || Some(original), |_, _, _| panic!("resumed")));
            }
        }
    }
}
