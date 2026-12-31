#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod activity;
mod assets;
mod controller;
mod diagnostics;
mod fonts;
mod history;
mod hotkey;
mod notices;
#[cfg(feature = "screenshots")]
mod screenshots;
mod settings;
mod sound;
mod timing;
mod tray;
mod ui;
mod updater;
mod vocabulary;

use controller::{Msg, UiEvent};
use gpui_kit::{
    App, AsyncApp, Bounds, Entity, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowKind, WindowOptions, prelude::*, px, size,
};
use oddly_platform as pf;
use settings::Settings;
use std::collections::HashSet;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::mpsc;
use tray::TrayAction;
use ui::{AppHub, hud, pick, settings::SettingsView};

fn main() -> anyhow::Result<()> {
    if notices::export_if_requested(std::env::args_os().skip(1))? {
        return Ok(());
    }
    #[cfg(feature = "screenshots")]
    if std::env::args().any(|arg| arg == "--screenshots") {
        screenshots::run();
        return Ok(());
    }
    if !pf::acquire_single_instance() {
        return Ok(());
    }
    pf::init_app_identity();
    diagnostics::init();
    updater::cleanup_after_restart();
    let rt = tokio::runtime::Runtime::new()?;
    let _guard = rt.enter();
    let tray_slot: Arc<Mutex<Option<tray::TrayHandle>>> = Arc::new(Mutex::new(None));
    let tray_for_run = tray_slot.clone();

    gpui_kit::application()
        .with_assets(assets::CombinedAssets)
        .run(move |cx| {
            let initial_plugins = oddly_core::plugin::load_all_plugins();
            let initial = Settings::load_with_plugins(&initial_plugins);
            // 绿色版移动或升级后可能仍指向旧位置。尊重任务管理器中显式禁用的状态。
            let startup = pf::reconcile_autostart(initial.autostart);
            let shortcuts = pf::reconcile_shortcuts();
            let start_hidden =
                should_start_hidden(std::env::args().skip(1), initial.autostart_hidden);
            let system_fonts = init(&initial, cx);
            let settings = Arc::new(RwLock::new(initial.clone()));
            let settings_rev = Arc::new(AtomicU64::new(0));
            let hk = Arc::new(hotkey::Shared::default());
            // 在启动全局钩子前同步初始化快捷键配置，杜绝启动竞态
            hk.sync_config(hotkey::Config::from_settings(&initial));
            let candidates = Arc::new(RwLock::new(Vec::new()));
            let (tx, rx) = mpsc::unbounded_channel();
            let (ui_tx, ui_rx) = mpsc::unbounded_channel();

            let events = ui_tx.clone();
            let tray = tray::start(initial.clone(), initial_plugins.clone(), move |action| {
                let _ = events.send(UiEvent::Tray(action));
            });
            *tray_for_run.lock().unwrap_or_else(|e| e.into_inner()) = Some(tray.clone());

            let hub = cx.new(|_| {
                let mut hub = AppHub::new(
                    settings.clone(),
                    settings_rev.clone(),
                    initial_plugins.clone(),
                    hk.clone(),
                    tx.clone(),
                    ui_tx.clone(),
                    Some(tray),
                    candidates.clone(),
                    system_fonts,
                );
                hub.autostart_status = startup;
                hub.shortcuts_status = shortcuts;
                hub
            });

            // 后台异步加载其余已下载的字体包与初始麦克风列表，不阻塞首帧
            let active_font = initial.font_family.clone();
            let font_tx = ui_tx.clone();
            tokio::task::spawn_blocking(move || {
                let mut packs = Vec::new();
                for p in fonts::FONT_PACKS {
                    if p.id != active_font
                        && fonts::is_pack_downloaded(p.id)
                        && let Some(blobs) = fonts::read_pack_blobs(p.id)
                    {
                        packs.push((p.id.to_string(), blobs));
                    }
                }
                if !packs.is_empty() {
                    let _ = font_tx.send(UiEvent::FontPacksReady(packs));
                }
            });
            let mic_init_tx = ui_tx.clone();
            tokio::task::spawn_blocking(move || {
                let mics = oddly_core::audio::microphones();
                let _ = mic_init_tx.send(UiEvent::Microphones(mics));
            });

            let upd_tx = ui_tx.clone();
            updater::start_scheduler(settings.clone(), move |st| {
                let _ = upd_tx.send(UiEvent::UpdateStatus(st));
            });
            let hook_ui = ui_tx.clone();
            tokio::spawn(async move {
                let mut last = true;
                loop {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if hook_ui.is_closed() {
                        break;
                    }
                    let ready = pf::hooks_ready();
                    if last != ready {
                        if !ready {
                            diagnostics::record(diagnostics::Event::HookFailed);
                        }
                        let _ = hook_ui.send(UiEvent::HookStatus(ready));
                        last = ready;
                    }
                }
            });
            controller::spawn(
                settings,
                settings_rev,
                initial_plugins,
                hk.clone(),
                tx.clone(),
                rx,
                ui_tx,
                candidates,
            );
            let hot_ctl = tx.clone();
            hotkey::start(hk, move |e| {
                let _ = hot_ctl.send(Msg::Hot(e));
            });
            oddly_core::audio::watch_microphones(move |devices| {
                let _ = tx.send(Msg::MicrophonesChanged(devices));
            });
            cx.spawn(async move |cx| {
                if let Err(err) = run(hub, ui_rx, start_hidden, cx).await {
                    diagnostics::record(diagnostics::Event::WindowInitFailed);
                    eprintln!("OddlyVoice 窗口初始化失败 {err:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });

    // 优雅有序关闭：销毁系统托盘图标 -> 卸载钩子/设备监听 -> 清理子进程 -> 刷盘设置 -> 同步恢复音量 -> 关闭运行时
    if let Some(tray) = tray_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
        tray.shutdown();
    }
    pf::stop_hook();
    oddly_core::audio::stop_watch_microphones();
    oddly_core::plugin::shutdown_all_plugin_runtimes();
    if let Err(err) = Settings::flush() {
        eprintln!("退出时设置未保存 {err}");
    }
    pf::volume_restore_sync();
    pf::release_single_instance();
    drop(_guard);
    rt.shutdown_timeout(Duration::from_secs(2));
    diagnostics::record(diagnostics::Event::Shutdown);
    Ok(())
}

/// 初始化 GPUI 与主题，并在加载自定义字体前记录操作系统原生已安装字体家族快照
pub(crate) fn init(s: &Settings, cx: &mut App) -> HashSet<String> {
    gpui_kit::init(cx);
    let system_fonts: HashSet<String> = cx
        .text_system()
        .all_font_names()
        .into_iter()
        .map(|n| n.to_ascii_lowercase())
        .collect();
    fonts::load_active_font_sync(&s.font_family, cx);
    gpui_kit::component::set_locale("zh-CN");
    ui::apply_theme(
        &s.theme,
        s.theme_family,
        s.ui_scale,
        s.font_size,
        &s.font_family,
        cx,
    );
    system_fonts
}

pub(crate) fn settings_options(show: bool, cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(None, size(px(1240.), px(780.)), cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(720.), px(540.))),
        titlebar: Some(TitlebarOptions {
            title: Some("OddlyVoice".into()),
            appears_transparent: true,
            ..Default::default()
        }),
        show,
        focus: show,
        ..Default::default()
    }
}

pub(crate) fn overlay(width: f32, height: f32, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        titlebar: None,
        kind: WindowKind::PopUp,
        show: false,
        focus: false,
        is_resizable: false,
        is_minimizable: false,
        is_movable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    }
}

fn should_start_hidden(args: impl IntoIterator<Item = String>, autostart_hidden: bool) -> bool {
    let mut autostart = false;
    for arg in args {
        if arg.eq_ignore_ascii_case("--hidden") {
            return true;
        }
        if arg.eq_ignore_ascii_case(pf::AUTOSTART_ARG) {
            autostart = true;
        }
    }
    autostart && autostart_hidden
}

async fn run(
    hub: Entity<AppHub>,
    mut events: mpsc::UnboundedReceiver<UiEvent>,
    start_hidden: bool,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    let state = hub.clone();
    let mut main_shown_once = !start_hidden;
    let (main, view) = cx
        .update(|cx| {
            gpui_kit::open_window(settings_options(!start_hidden, cx), cx, move |w, cx| {
                if let Some(hwnd) = ui::raw_hwnd(w) {
                    pf::install_hidden_paint_guard(hwnd);
                }
                let tray = state.read(cx).tray.clone();
                let view = cx.new(|cx| SettingsView::new(state, w, cx));
                if start_hidden {
                    view.update(cx, |v, _| v.set_window_visible(false));
                }
                let weak = view.downgrade();
                w.on_window_should_close(cx, move |w, cx| {
                    if !tray.as_ref().is_some_and(tray::TrayHandle::is_alive) {
                        cx.quit();
                        return true;
                    }
                    if let Some(hwnd) = ui::raw_hwnd(w) {
                        let _ = weak.update(cx, |v, cx| {
                            v.set_window_visible(false);
                            v.suspend(cx);
                        });
                        pf::hide_window(hwnd);
                        return false;
                    }
                    cx.quit();
                    true
                });
                view
            })
        })
        .await?;
    let state = hub.clone();
    // 浮窗不经 gpui_kit::open_window 包裹 Root，避免 RootPlugin 铺满不透明窗口底色（白底）
    cx.update(|cx| {
        cx.open_window(overlay(hud::HUD_W, hud::HUD_H, cx), move |w, cx| {
            cx.new(|cx| hud::HudView::new(state, w, cx))
        })
    })
    .await?;
    let state = hub.clone();
    cx.update(|cx| {
        cx.open_window(overlay(pick::PICK_W, 200., cx), move |w, cx| {
            cx.new(|cx| pick::PickView::new(state, w, cx))
        })
    })
    .await?;

    diagnostics::record(diagnostics::Event::WindowsReady);
    updater::confirm_update_ready();
    while let Some(first) = events.recv().await {
        let mut batch = vec![first];
        while let Ok(ev) = events.try_recv() {
            batch.push(ev);
        }
        let mut hub_events: Vec<UiEvent> = Vec::with_capacity(batch.len());
        let mut latest_level: Option<f32> = None;
        let mut latest_pick: Option<controller::PickModel> = None;
        let mut latest_hud: Option<controller::HudModel> = None;
        let mut latest_compare: Option<controller::CompareModel> = None;
        let mut should_quit = false;

        for ev in batch {
            match ev {
                UiEvent::DraftText { id, text } => {
                    let result = main.update(cx, |_, w, cx| {
                        view.update(cx, |v, cx| v.insert_text(text, w, cx))
                    });
                    hub.update(cx, |h, _| {
                        let _ = h.tx.send(Msg::DraftFinished {
                            id,
                            inserted: result.is_ok(),
                        });
                    });
                    if let Err(err) = result {
                        eprintln!("[main] failed to deliver DraftText to settings window: {err:#}");
                    }
                }
                UiEvent::RequestRestartForUpdate | UiEvent::Tray(TrayAction::Quit) => {
                    should_quit = true;
                }
                UiEvent::Tray(TrayAction::ShowSettings) => {
                    hub.update(cx, |h, _| {
                        h.refresh_autostart();
                        h.refresh_shortcuts();
                    });
                    if let Err(err) = main.update(cx, |_, w, cx| {
                        view.update(cx, |v, cx| {
                            v.set_window_visible(true);
                            cx.notify();
                        });
                        if main_shown_once {
                            if let Some(hwnd) = ui::raw_hwnd(w) {
                                pf::show_window(hwnd, true);
                                pf::invalidate_window(hwnd);
                            }
                        } else {
                            main_shown_once = true;
                        }
                        w.activate_window();
                        w.refresh();
                    }) {
                        eprintln!("[main] failed to show settings window: {err:#}");
                    }
                }
                UiEvent::Level(v) => {
                    latest_level = Some(latest_level.map_or(v, |prev| prev.max(v)));
                }
                UiEvent::Pick(p) => latest_pick = Some(p),
                UiEvent::Hud(h) => latest_hud = Some(h),
                UiEvent::Compare(c) => latest_compare = Some(c),
                other => hub_events.push(other),
            }
        }
        // 先应用 Hud/Pick 状态切换再应用 Level，避免 Hud/Pick 切换把同批次的新电平清空
        if let Some(h) = latest_hud {
            hub_events.push(UiEvent::Hud(h));
        }
        if let Some(p) = latest_pick {
            hub_events.push(UiEvent::Pick(p));
        }
        if let Some(c) = latest_compare {
            hub_events.push(UiEvent::Compare(c));
        }
        if let Some(v) = latest_level {
            hub_events.push(UiEvent::Level(v));
        }
        if !hub_events.is_empty() {
            cx.update(|cx| {
                hub.update(cx, |hub, cx| {
                    for ev in hub_events {
                        hub.apply_ui_event(ev, cx);
                    }
                });
            });
        }
        if should_quit {
            cx.update(|cx| cx.quit());
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_hides_window_by_default_and_respects_setting() {
        assert!(!should_start_hidden(Vec::<String>::new(), true));
        assert!(should_start_hidden(vec!["--autostart".into()], true));
        assert!(should_start_hidden(vec!["--AUTOSTART".into()], true));
        assert!(!should_start_hidden(vec!["--autostart".into()], false));
        assert!(should_start_hidden(vec!["--hidden".into()], false));
    }
}
