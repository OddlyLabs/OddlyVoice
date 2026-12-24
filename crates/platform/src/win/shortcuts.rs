//! Windows 桌面与开始菜单快捷方式管理（原生 COM `IShellLinkW` + `IPersistFile` + `IPropertyStore`）
//! 同时服务于单文件绿色便携版与标准安装版，支持实时检测、迁移自动修复、创建/移除与资源管理器定位固定。
use super::{ComGuard, os_str_to_wide, to_wide};
use crate::{APP_USER_MODEL_ID, ShortcutState, ShortcutsStatus};
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoTaskMemFree, IPersistFile,
    STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, ILCreateFromPathW, ILFree, IShellItem, IShellLinkW,
    IStartMenuPinnedList, KF_FLAG_DEFAULT, SHCNE_CREATE, SHCNE_DELETE, SHCNE_UPDATEDIR,
    SHCNE_UPDATEITEM, SHCNF_PATHW, SHChangeNotify, SHCreateItemFromParsingName,
    SHGetKnownFolderPath, SHOpenFolderAndSelectItems, SetCurrentProcessExplicitAppUserModelID,
    ShellLink, StartMenuPin,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{GUID, Interface, PCWSTR, PWSTR};

const LINK_FILE_NAME: &str = "OddlyVoice.lnk";
const SHORTCUT_DESC: &str = "OddlyVoice — 语音输入";

// System.AppUserModel.ID = {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, pid 5
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

struct ShortcutLocations {
    desktop_dir: Result<PathBuf, String>,
    programs_dir: Result<PathBuf, String>,
    exe: Result<PathBuf, String>,
}

impl ShortcutLocations {
    fn current() -> Self {
        Self {
            desktop_dir: known_folder_path(&FOLDERID_Desktop, "桌面"),
            programs_dir: known_folder_path(&FOLDERID_Programs, "开始菜单"),
            exe: std::env::current_exe().map_err(|e| format!("无法确定程序路径（{e}）")),
        }
    }

    fn desktop_link(&self) -> Result<PathBuf, String> {
        Ok(self.desktop_dir.as_ref().map_err(Clone::clone)?.join(LINK_FILE_NAME))
    }

    fn start_menu_link(&self) -> Result<PathBuf, String> {
        Ok(self.programs_dir.as_ref().map_err(Clone::clone)?.join(LINK_FILE_NAME))
    }

    fn status(&self, repair_broken_stale: bool) -> ShortcutsStatus {
        let exe = match &self.exe {
            Ok(p) => p,
            Err(e) => {
                return ShortcutsStatus {
                    supported: true,
                    desktop: Err(e.clone()),
                    start_menu: Err(e.clone()),
                };
            }
        };
        let desktop = self.inspect_one(self.desktop_link(), exe, repair_broken_stale, false);
        let start_menu = self.inspect_one(self.start_menu_link(), exe, repair_broken_stale, true);
        ShortcutsStatus {
            supported: true,
            desktop,
            start_menu,
        }
    }

    fn inspect_one(
        &self,
        lnk_path: Result<PathBuf, String>,
        exe: &Path,
        repair_broken_stale: bool,
        notify_dir: bool,
    ) -> Result<ShortcutState, String> {
        let lnk = lnk_path?;
        if !lnk.is_file() {
            return Ok(ShortcutState::Missing);
        }
        let target = read_shortcut_target(&lnk)?;
        if paths_equal_windows(&target, exe) && exe.is_file() {
            return Ok(ShortcutState::Active);
        }
        // 便携版移动或改名后原目标文件已不存在：自动修复到当前路径；若旧目标仍存在则保留给用户显式决定
        if repair_broken_stale && !target.is_file() && exe.is_file() {
            write_shortcut(&lnk, exe, notify_dir)?;
            return Ok(ShortcutState::Active);
        }
        Ok(ShortcutState::Stale(target))
    }

    fn set_desktop(&self, enable: bool) -> Result<(), String> {
        let lnk = self.desktop_link()?;
        if enable {
            let exe = self.exe.as_ref().map_err(Clone::clone)?;
            write_shortcut(&lnk, exe, false)
        } else {
            remove_shortcut(&lnk, false)
        }
    }

    fn set_start_menu(&self, enable: bool) -> Result<(), String> {
        let lnk = self.start_menu_link()?;
        if enable {
            let exe = self.exe.as_ref().map_err(Clone::clone)?;
            write_shortcut(&lnk, exe, true)
        } else {
            unpin_start_menu_best_effort(&lnk);
            remove_shortcut(&lnk, true)
        }
    }
}

fn known_folder_path(folder_id: &GUID, label: &str) -> Result<PathBuf, String> {
    unsafe {
        let raw = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None)
            .map_err(|e| format!("无法获取 Windows {label}目录（{e}）"))?;
        let path = pwstr_to_path(raw);
        CoTaskMemFree(Some(raw.0.cast()));
        if path.as_os_str().is_empty() {
            return Err(format!("Windows {label}目录路径为空"));
        }
        Ok(path)
    }
}

unsafe fn pwstr_to_path(ptr: PWSTR) -> PathBuf {
    if ptr.0.is_null() {
        return PathBuf::new();
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr.0, len);
        PathBuf::from(OsString::from_wide(slice))
    }
}

fn normalize_win_path(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| raw.into_owned());
    stripped.replace('/', r"\")
}

fn paths_equal_windows(a: &Path, b: &Path) -> bool {
    normalize_win_path(a).eq_ignore_ascii_case(&normalize_win_path(b))
}

fn read_shortcut_target(lnk_path: &Path) -> Result<PathBuf, String> {
    unsafe {
        let _com = ComGuard::init(COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("无法创建快捷方式读取组件（{e}）"))?;
        let persist: IPersistFile = link
            .cast()
            .map_err(|e| format!("无法获取快捷方式持久化接口（{e}）"))?;
        let lnk_w = os_str_to_wide(lnk_path.as_os_str());
        persist
            .Load(PCWSTR(lnk_w.as_ptr()), STGM_READ)
            .map_err(|e| format!("无法读取快捷方式（{e}）"))?;
        let mut buf = vec![0u16; 32768];
        let mut find_data = WIN32_FIND_DATAW::default();
        link.GetPath(&mut buf, &mut find_data, 0)
            .map_err(|e| format!("无法解析快捷方式目标路径（{e}）"))?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(PathBuf::from(OsString::from_wide(&buf[..end])))
    }
}

fn write_shortcut(lnk_path: &Path, exe: &Path, notify_parent_dir: bool) -> Result<(), String> {
    if !exe.is_absolute() || !exe.is_file() {
        return Err("当前程序路径无效，请确认可执行文件仍存在".into());
    }
    if let Some(parent) = lnk_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("无法创建快捷方式目录（{e}）"))?;
    }
    let existed = lnk_path.is_file();
    unsafe {
        let _com = ComGuard::init(COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("无法创建 Windows 快捷方式组件（{e}）"))?;
        let exe_w = os_str_to_wide(exe.as_os_str());
        link.SetPath(PCWSTR(exe_w.as_ptr()))
            .map_err(|e| format!("无法设置快捷方式目标（{e}）"))?;
        if let Some(work_dir) = exe.parent() {
            let dir_w = os_str_to_wide(work_dir.as_os_str());
            let _ = link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()));
        }
        let _ = link.SetIconLocation(PCWSTR(exe_w.as_ptr()), 0);
        let desc_w = to_wide(SHORTCUT_DESC);
        let _ = link.SetDescription(PCWSTR(desc_w.as_ptr()));
        let _ = link.SetShowCmd(SW_SHOWNORMAL);

        if let Ok(store) = link.cast::<IPropertyStore>() {
            // 通过 PROPVARIANT::from(&str) 交由 COM 分配器管理内存，Drop 时 PropVariantClear 才能安全释放
            let pv = PROPVARIANT::from(APP_USER_MODEL_ID);
            let _ = store.SetValue(&PKEY_APP_USER_MODEL_ID, &pv);
            let _ = store.Commit();
        }

        let persist: IPersistFile = link
            .cast()
            .map_err(|e| format!("无法获取快捷方式保存接口（{e}）"))?;
        let lnk_w = os_str_to_wide(lnk_path.as_os_str());
        persist
            .Save(PCWSTR(lnk_w.as_ptr()), true)
            .map_err(|e| format!("无法写入快捷方式文件（{e}）"))?;

        let event = if existed {
            SHCNE_UPDATEITEM
        } else {
            SHCNE_CREATE
        };
        SHChangeNotify(event, SHCNF_PATHW, Some(lnk_w.as_ptr().cast()), None);
        if notify_parent_dir && let Some(parent) = lnk_path.parent() {
            let parent_w = os_str_to_wide(parent.as_os_str());
            SHChangeNotify(
                SHCNE_UPDATEDIR,
                SHCNF_PATHW,
                Some(parent_w.as_ptr().cast()),
                None,
            );
        }
    }
    Ok(())
}

fn remove_shortcut(lnk_path: &Path, notify_parent_dir: bool) -> Result<(), String> {
    match std::fs::remove_file(lnk_path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("无法删除快捷方式（{e}）")),
    }
    unsafe {
        let lnk_w = os_str_to_wide(lnk_path.as_os_str());
        SHChangeNotify(SHCNE_DELETE, SHCNF_PATHW, Some(lnk_w.as_ptr().cast()), None);
        if notify_parent_dir && let Some(parent) = lnk_path.parent() {
            let parent_w = os_str_to_wide(parent.as_os_str());
            SHChangeNotify(
                SHCNE_UPDATEDIR,
                SHCNF_PATHW,
                Some(parent_w.as_ptr().cast()),
                None,
            );
        }
    }
    Ok(())
}

/// 尽力将已固定的开始菜单项同步解除固定（若未固定或接口不可用则静默忽略）
fn unpin_start_menu_best_effort(lnk_path: &Path) {
    if !lnk_path.is_file() {
        return;
    }
    unsafe {
        let _com = ComGuard::init(COINIT_APARTMENTTHREADED);
        let lnk_w = os_str_to_wide(lnk_path.as_os_str());
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(lnk_w.as_ptr()), None)
        else {
            return;
        };
        if let Ok(pinned) =
            CoCreateInstance::<_, IStartMenuPinnedList>(&StartMenuPin, None, CLSCTX_INPROC_SERVER)
        {
            let _ = pinned.RemoveFromList(&item);
        }
    }
}

fn select_file_in_explorer(path: &Path) -> Result<(), String> {
    unsafe {
        let _com = ComGuard::init(COINIT_APARTMENTTHREADED);
        let path_w = os_str_to_wide(path.as_os_str());
        let pidl = ILCreateFromPathW(PCWSTR(path_w.as_ptr()));
        if !pidl.is_null() {
            let res = SHOpenFolderAndSelectItems(pidl, None, 0);
            ILFree(Some(pidl));
            if res.is_ok() {
                return Ok(());
            }
        }
    }
    // COM 线程套间不匹配等极端情况下回退到标准 explorer /select
    use std::os::windows::process::CommandExt as _;
    let raw_arg = format!("/select,\"{}\"", path.display());
    std::process::Command::new("explorer.exe")
        .raw_arg(raw_arg)
        .spawn()
        .map_err(|e| format!("无法打开资源管理器定位快捷方式（{e}）"))?;
    Ok(())
}

/// 启动初期绑定应用 AppUserModelID，确保任务栏、桌面与开始菜单快捷方式图标归一
pub fn init_app_identity() {
    let app_id = to_wide(APP_USER_MODEL_ID);
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(PCWSTR(app_id.as_ptr()));
    }
}

pub fn shortcuts_status() -> ShortcutsStatus {
    ShortcutLocations::current().status(false)
}

/// 正式版启动时自动修复因便携版移动/改名而失效的旧快捷方式；调试运行不改写用户快捷方式
pub fn reconcile_shortcuts() -> ShortcutsStatus {
    ShortcutLocations::current().status(!cfg!(debug_assertions))
}

pub fn set_desktop_shortcut(enable: bool) -> Result<(), String> {
    ShortcutLocations::current().set_desktop(enable)
}

pub fn set_start_menu_shortcut(enable: bool) -> Result<(), String> {
    ShortcutLocations::current().set_start_menu(enable)
}

/// 确保开始菜单快捷方式已创建并在资源管理器中选中，方便用户右键固定到「开始」屏幕或任务栏
pub fn reveal_start_menu_shortcut() -> Result<(), String> {
    let locs = ShortcutLocations::current();
    locs.set_start_menu(true)?;
    let lnk = locs.start_menu_link()?;
    select_file_in_explorer(&lnk)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_shortcut_app_id(lnk_path: &Path) -> Option<String> {
        unsafe {
            let _com = ComGuard::init(COINIT_APARTMENTTHREADED);
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            let persist: IPersistFile = link.cast().ok()?;
            let lnk_w = os_str_to_wide(lnk_path.as_os_str());
            persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ).ok()?;
            let store: IPropertyStore = link.cast().ok()?;
            let pv = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
            let text = pv.to_string();
            (!text.is_empty()).then_some(text)
        }
    }

    #[test]
    fn windows_path_comparison_is_case_insensitive_and_strips_verbatim_prefix() {
        assert!(paths_equal_windows(
            Path::new(r"\\?\C:\Users\Test\OddlyVoice.exe"),
            Path::new(r"c:/users/test/oddlyvoice.exe"),
        ));
        assert!(!paths_equal_windows(
            Path::new(r"C:\Apps\OddlyVoice.exe"),
            Path::new(r"D:\Apps\OddlyVoice.exe"),
        ));
    }

    #[test]
    fn isolated_shortcuts_roundtrip_stale_detection_and_auto_repair() {
        let root = std::env::temp_dir().join(format!(
            "oddlyvoice-shortcuts-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let desktop_dir = root.join("Desktop");
        let programs_dir = root.join("Programs");
        let exe_a = root.join("bin_a").join("OddlyVoice.exe");
        let exe_b = root.join("bin_b").join("OddlyVoice.exe");
        std::fs::create_dir_all(exe_a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(exe_b.parent().unwrap()).unwrap();
        std::fs::write(&exe_a, b"stub-a").unwrap();
        std::fs::write(&exe_b, b"stub-b").unwrap();

        let locs_a = ShortcutLocations {
            desktop_dir: Ok(desktop_dir.clone()),
            programs_dir: Ok(programs_dir.clone()),
            exe: Ok(exe_a.clone()),
        };
        let initial = locs_a.status(false);
        assert!(initial.supported);
        assert_eq!(initial.desktop, Ok(ShortcutState::Missing));
        assert_eq!(initial.start_menu, Ok(ShortcutState::Missing));

        // 创建桌面与开始菜单快捷方式
        locs_a.set_desktop(true).unwrap();
        locs_a.set_start_menu(true).unwrap();
        let active = locs_a.status(false);
        assert_eq!(active.desktop, Ok(ShortcutState::Active));
        assert_eq!(active.start_menu, Ok(ShortcutState::Active));
        assert!(desktop_dir.join(LINK_FILE_NAME).is_file());
        assert!(programs_dir.join(LINK_FILE_NAME).is_file());
        assert_eq!(
            read_shortcut_app_id(&desktop_dir.join(LINK_FILE_NAME)).as_deref(),
            Some(APP_USER_MODEL_ID)
        );
        assert_eq!(
            read_shortcut_app_id(&programs_dir.join(LINK_FILE_NAME)).as_deref(),
            Some(APP_USER_MODEL_ID)
        );

        // 切换到另一个仍并存的可执行路径 B：检测到 Stale，且因为 A 仍存在不应静默覆盖
        let locs_b = ShortcutLocations {
            desktop_dir: Ok(desktop_dir.clone()),
            programs_dir: Ok(programs_dir.clone()),
            exe: Ok(exe_b.clone()),
        };
        let stale_with_existing_old = locs_b.status(true);
        assert!(matches!(
            stale_with_existing_old.desktop,
            Ok(ShortcutState::Stale(ref p)) if paths_equal_windows(p, &exe_a)
        ));
        assert!(matches!(
            stale_with_existing_old.start_menu,
            Ok(ShortcutState::Stale(ref p)) if paths_equal_windows(p, &exe_a)
        ));

        // 模拟便携版原文件 A 被移走（不再存在）：reconcile 自动修复到当前路径 B
        std::fs::remove_file(&exe_a).unwrap();
        let repaired = locs_b.status(true);
        assert_eq!(repaired.desktop, Ok(ShortcutState::Active));
        assert_eq!(repaired.start_menu, Ok(ShortcutState::Active));

        // 移除两个快捷方式后恢复 Missing，且重复删除幂等
        locs_b.set_desktop(false).unwrap();
        locs_b.set_start_menu(false).unwrap();
        locs_b.set_desktop(false).unwrap();
        locs_b.set_start_menu(false).unwrap();
        let removed = locs_b.status(false);
        assert_eq!(removed.desktop, Ok(ShortcutState::Missing));
        assert_eq!(removed.start_menu, Ok(ShortcutState::Missing));

        let _ = std::fs::remove_dir_all(&root);
    }
}
