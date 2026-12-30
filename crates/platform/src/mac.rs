// Modified by OddlyLabs in 2026. See THIRD_PARTY_NOTICES.md for upstream provenance.
//! 非 Windows 平台桩实现（保留跨平台编译接口；当前开发与验证环境为 Windows）
use crate::{HookFn, MouseClickFn, PasteOutcome, Rect, WorkArea, is_safe_http_url};

pub fn start_hook(_f: HookFn) {}
pub fn hooks_ready() -> bool {
    false
}
pub fn stop_hook() {}
pub fn set_mouse_click_listener(_f: Option<MouseClickFn>) {}
pub fn set_mouse_click_watch(_enabled: bool) {}
pub fn set_mouse_hook_needed(_needed: bool) {}
pub fn inject_key(_code: u32, _down: bool) {}
pub fn inject_key_tap(_code: u32) {}
pub(super) fn input_target() -> Option<crate::InputTarget> {
    None
}
pub(super) fn probe_caret_context(_target: crate::InputTarget) -> Option<crate::CaretContextProbe> {
    None
}
pub(super) fn edit_text(_target: crate::InputTarget, _remove: usize, _text: &str) -> bool {
    false
}
pub fn copy_to_clipboard(_text: &str) -> bool {
    false
}
pub fn has_input_target() -> bool {
    true
}
pub fn paste_checked(_text: &str, _force: bool) -> PasteOutcome {
    PasteOutcome::Failed
}
pub fn caret() -> Option<Rect> {
    None
}
pub fn caret_fast() -> Option<Rect> {
    None
}

#[derive(Clone, Copy, Debug)]
pub struct FrontApp;
pub fn front_app() -> Option<FrontApp> {
    None
}
pub fn secure_input() -> bool {
    false
}
impl FrontApp {
    pub fn activate(&self) {}
    pub fn paste(&self, _text: &str, _force: bool) -> PasteOutcome {
        PasteOutcome::Failed
    }
    pub fn paste_with_caret_context(
        &self,
        text: &str,
        force: bool,
        _adjust: impl FnOnce(&crate::CaretContext) -> Option<String>,
    ) -> (PasteOutcome, Option<String>) {
        (self.paste(text, force), None)
    }
}

pub fn volume_duck(_percent: u8) {}
pub fn volume_restore() {}
pub fn volume_restore_sync() {}
pub fn monitor_work_area_for_point(_x: i32, _y: i32) -> Option<WorkArea> {
    None
}
pub fn cursor_monitor_work_area() -> Option<WorkArea> {
    None
}
pub fn cursor_pos() -> Option<(f64, f64)> {
    None
}
pub fn configure_overlay_window(_hwnd: isize, _click_through: bool) {}
pub fn install_hidden_paint_guard(_hwnd: isize) {}
pub fn position_window(_hwnd: isize, _x: i32, _y: i32, _w: i32, _h: i32) {}
pub fn show_window(_hwnd: isize, _activate: bool) {}
pub fn hide_window(_hwnd: isize) {}
pub fn invalidate_window(_hwnd: isize) {}
pub fn autostart_status() -> Result<bool, String> {
    Ok(false)
}
pub fn reconcile_autostart(_requested: bool) -> Result<bool, String> {
    autostart_status()
}
pub fn set_autostart_checked(_enable: bool) -> Result<(), String> {
    Err("当前平台尚不支持开机自启".into())
}
pub fn init_app_identity() {}
pub fn shortcuts_status() -> crate::ShortcutsStatus {
    crate::ShortcutsStatus::unsupported()
}
pub fn reconcile_shortcuts() -> crate::ShortcutsStatus {
    crate::ShortcutsStatus::unsupported()
}
pub fn set_desktop_shortcut(_enable: bool) -> Result<(), String> {
    Err("当前平台尚不支持管理桌面快捷方式".into())
}
pub fn set_start_menu_shortcut(_enable: bool) -> Result<(), String> {
    Err("当前平台尚不支持管理开始菜单快捷方式".into())
}
pub fn reveal_start_menu_shortcut() -> Result<(), String> {
    Err("当前平台尚不支持固定到开始菜单".into())
}
pub fn acquire_single_instance() -> bool {
    true
}
pub fn release_single_instance() {}
pub fn protect_secret(plain: &str) -> Result<String, &'static str> {
    Ok(plain.to_string())
}
pub fn unprotect_secret(stored: &str) -> Result<String, &'static str> {
    if stored.starts_with("dpapi:") {
        return Err("仅 Windows 可解密");
    }
    Ok(stored.to_string())
}
pub fn open_url(url: &str) {
    if !is_safe_http_url(url) {
        return;
    }
    let _ = std::process::Command::new("open")
        .arg("--")
        .arg(url.trim())
        .spawn();
}
pub fn open_folder(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    let _ = std::process::Command::new("open")
        .arg("--")
        .arg(path)
        .spawn();
}
pub fn pick_plugin_files() -> Vec<std::path::PathBuf> {
    let script = r#"
        set picked to choose file with prompt "导入本地 OddlyVoice 插件（支持多选）" of type {"public.json", "json", "public.zip-archive", "zip"} with multiple selections allowed
        set out to ""
        repeat with f in picked
            set out to out & (POSIX path of f) & (character id 0)
        end repeat
        return out
    "#;
    let Ok(out) = std::process::Command::new("osascript")
        .args(["-e", script])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .collect()
}
pub fn pick_plugin_file() -> Option<std::path::PathBuf> {
    pick_plugin_files().into_iter().next()
}

pub fn open_mic() {}
