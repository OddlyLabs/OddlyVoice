//! 系统托盘（Windows 事件驱动 GetMessageW 零空转消息循环 + 退出优雅销毁图标）
use crate::assets::TRAY_PNG;
use crate::settings::{MULTI_CHANNEL, Settings};
use crate::updater::TrayUpdateMenu;
use oddly_core::plugin::InstalledPlugin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

#[derive(Clone, Debug)]
pub enum TrayAction {
    ShowSettings,
    SelectChannel(String),
    TogglePause,
    UpdateApp,
    Quit,
}

#[derive(Clone)]
pub struct TrayHandle {
    cmd_tx: mpsc::Sender<TrayCmd>,
    #[cfg(windows)]
    thread_id: Arc<AtomicU32>,
    join: Arc<Mutex<Option<JoinHandle<()>>>>,
}

enum TrayCmd {
    Refresh {
        settings: Box<Settings>,
        plugins: Vec<InstalledPlugin>,
        paused: bool,
        update_menu: Option<TrayUpdateMenu>,
    },
    Shutdown,
}

#[cfg(windows)]
const WM_APP_TRAY_CMD: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 10;

impl TrayHandle {
    pub fn refresh(
        &self,
        settings: Settings,
        plugins: Vec<InstalledPlugin>,
        paused: bool,
        update_menu: Option<TrayUpdateMenu>,
    ) {
        let _ = self.cmd_tx.send(TrayCmd::Refresh {
            settings: Box::new(settings),
            plugins,
            paused,
            update_menu,
        });
        #[cfg(windows)]
        self.wake_win32_thread(WM_APP_TRAY_CMD);
    }

    /// 应用退出时通知托盘线程优雅退出并销毁 `TrayIcon`，彻底杜绝系统托盘残留幽灵图标
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(TrayCmd::Shutdown);
        #[cfg(windows)]
        self.wake_win32_thread(windows::Win32::UI::WindowsAndMessaging::WM_QUIT);
        if let Some(handle) = self
            .join
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }

    #[cfg(windows)]
    fn wake_win32_thread(&self, msg: u32) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                    tid,
                    msg,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
            }
        }
    }
}

fn load_icon() -> Option<Icon> {
    #[cfg(windows)]
    {
        // Windows 优先通过 LoadImageW 从可执行文件内嵌的多分辨率 app.ico (资源 ID=1)
        // 按当前系统 DPI 精确加载 1:1 托盘尺寸（16/20/24/28/32px），避免 CreateIcon 缩放锯齿
        if let Ok(icon) = Icon::from_resource(1, None) {
            return Some(icon);
        }
    }
    let img = image::load_from_memory(TRAY_PNG).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).ok()
}

fn build_menu(
    s: &Settings,
    plugins: &[InstalledPlugin],
    paused: bool,
    update_menu: Option<&TrayUpdateMenu>,
) -> Menu {
    let menu = Menu::new();
    let head = if paused {
        "已暂停监听".to_string()
    } else {
        let tap = s
            .tap_shortcut
            .as_ref()
            .map(|t| format!(" 或点按 {}", t.title()))
            .unwrap_or_default();
        format!("长按 {}{} 说话", s.hold_name(), tap)
    };
    let _ = menu.append(&MenuItem::with_id("head", head, false, None));
    let _ = menu.append(&PredefinedMenuItem::separator());

    for p in s.ordered_plugins(plugins) {
        let id = format!("ch:{}", p.manifest.id);
        let label = if p.manifest.needs_login() {
            format!("{} [需登录]", p.manifest.name)
        } else {
            p.manifest.name.clone()
        };
        let item = CheckMenuItem::with_id(id, label, true, s.channel == p.manifest.id, None);
        let _ = menu.append(&item);
    }
    if plugins.len() >= 2 {
        let _ = menu.append(&CheckMenuItem::with_id(
            format!("ch:{MULTI_CHANNEL}"),
            "多渠道（说完挑选）",
            true,
            s.is_multi(),
            None,
        ));
    }

    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&CheckMenuItem::with_id("pause", "暂停监听", true, paused, None));
    let _ = menu.append(&MenuItem::with_id("settings", "设置…", true, None));
    if let Some(um) = update_menu {
        let _ = menu.append(&MenuItem::with_id("update", &um.label, um.clickable, None));
    }
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&MenuItem::with_id("quit", "退出 OddlyVoice", true, None));
    menu
}

fn drain_refresh_cmds(
    cmd_rx: &mpsc::Receiver<TrayCmd>,
    tray: &tray_icon::TrayIcon,
) -> bool {
    let mut latest = None;
    let mut should_exit = false;
    while let Ok(cmd) = cmd_rx.try_recv() {
        match cmd {
            TrayCmd::Refresh {
                settings,
                plugins,
                paused,
                update_menu,
            } => latest = Some((settings, plugins, paused, update_menu)),
            TrayCmd::Shutdown => should_exit = true,
        }
    }
    if !should_exit
        && let Some((settings, plugins, paused, update_menu)) = latest
    {
        tray.set_menu(Some(Box::new(build_menu(
            &settings,
            &plugins,
            paused,
            update_menu.as_ref(),
        ))));
    }
    should_exit
}

pub fn start(
    initial: Settings,
    initial_plugins: Vec<InstalledPlugin>,
    on_action: impl Fn(TrayAction) + Send + Sync + 'static,
) -> TrayHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel::<TrayCmd>();
    let on_action = Arc::new(on_action);

    // 注册直接事件回调（事件驱动，彻底摆脱 50Hz 轮询）
    let menu_cb = on_action.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
        let id = ev.id.0.as_str();
        if let Some(ch_id) = id.strip_prefix("ch:") {
            menu_cb(TrayAction::SelectChannel(ch_id.to_string()));
        } else {
            match id {
                "pause" => menu_cb(TrayAction::TogglePause),
                "settings" => menu_cb(TrayAction::ShowSettings),
                "update" => menu_cb(TrayAction::UpdateApp),
                "quit" => menu_cb(TrayAction::Quit),
                _ => {}
            }
        }
    })));

    let tray_cb = on_action.clone();
    TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = ev
        {
            tray_cb(TrayAction::ShowSettings);
        }
    }));

    #[cfg(windows)]
    let thread_id = Arc::new(AtomicU32::new(0));
    #[cfg(windows)]
    let tid_worker = thread_id.clone();

    let handle = std::thread::Builder::new()
        .name("oddlyvoice-tray".into())
        .spawn(move || {
            #[cfg(windows)]
            {
                let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
                tid_worker.store(tid, Ordering::Release);
            }

            let menu = build_menu(&initial, &initial_plugins, false, None);
            let mut builder = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("OddlyVoice — 语音输入")
                .with_menu_on_left_click(false);
            if let Some(icon) = load_icon() {
                builder = builder.with_icon(icon);
            }
            let Ok(tray) = builder.build() else {
                eprintln!("创建系统托盘失败");
                #[cfg(windows)]
                tid_worker.store(0, Ordering::Release);
                return;
            };

            // 处理构建完成前已入队的刷新/退出指令
            if drain_refresh_cmds(&cmd_rx, &tray) {
                drop(tray);
                #[cfg(windows)]
                tid_worker.store(0, Ordering::Release);
                return;
            }

            #[cfg(windows)]
            {
                use windows::Win32::UI::WindowsAndMessaging::{
                    DispatchMessageW, GetMessageW, MSG, TranslateMessage,
                };
                let mut msg = MSG::default();
                loop {
                    let r = unsafe { GetMessageW(&mut msg, None, 0, 0).0 };
                    if r <= 0 {
                        break;
                    }
                    if msg.message == WM_APP_TRAY_CMD {
                        if drain_refresh_cmds(&cmd_rx, &tray) {
                            break;
                        }
                        continue;
                    }
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                drop(tray);
                tid_worker.store(0, Ordering::Release);
            }

            #[cfg(not(windows))]
            {
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        TrayCmd::Refresh {
                            settings,
                            plugins,
                            paused,
                            update_menu,
                        } => {
                            tray.set_menu(Some(Box::new(build_menu(
                                &settings,
                                &plugins,
                                paused,
                                update_menu.as_ref(),
                            ))));
                        }
                        TrayCmd::Shutdown => break,
                    }
                }
                drop(tray);
            }
        })
        .ok();

    TrayHandle {
        cmd_tx,
        #[cfg(windows)]
        thread_id,
        join: Arc::new(Mutex::new(handle)),
    }
}
