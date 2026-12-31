//! Run the real GPUI renderer in an isolated hidden window, without global input or capture.
use crate::settings::{Settings, ThemeFamily};
use crate::ui::{
    self, AppHub, hud, pick,
    settings::{ABOUT_SCROLL_ID, APPEARANCE_SCROLL_ID, INSTALLED_SCROLL_ID, SettingsView},
};
use crate::updater::{self, UpdateState};
use crate::{assets, controller::UiEvent};
use crate::{init, overlay, settings_options};
use gpui_kit::{
    AnyWindowHandle, App, AsyncApp, Entity, ExternalPaths, FileDropEvent, PlatformInput, Window,
    point, prelude::*, px, size, test::TestWindowExt,
};
use oddly_core::plugin::builtin_plugins;
use std::collections::HashSet;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::mpsc,
};

pub fn run() {
    let data_dir = std::env::current_dir()
        .unwrap()
        .join("target/ui-test-data")
        .join(format!(
            "{}-{}",
            std::process::id(),
            oddly_core::util::now_ms()
        ));
    oddly_core::util::set_data_dir(data_dir);
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime for screenshots");
    let _guard = rt.enter();
    gpui_kit::application()
        .with_assets(assets::CombinedAssets)
        .run(|cx| {
            let initial = Settings {
                theme: "light".into(),
                theme_family: ThemeFamily::Forest,
                ..Default::default()
            };
            let _ = init(&initial, cx);
            cx.set_reduce_motion(true);
            cx.spawn(async |cx| {
                if let Err(err) = capture(cx).await {
                    eprintln!("截图失败 {err:#}");
                    std::process::exit(1);
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}

async fn resize(
    handle: AnyWindowHandle,
    width: f32,
    height: f32,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    let target = size(px(width), px(height));
    handle.update(cx, |_, w, _| w.resize(target))?;
    for _ in 0..100 {
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
        let actual = handle.update(cx, |_, w, _| w.viewport_size())?;
        if (actual.width - target.width).abs() <= px(1.)
            && (actual.height - target.height).abs() <= px(1.)
        {
            return Ok(());
        }
    }
    anyhow::bail!("窗口未能调整至 {width} × {height}")
}

async fn capture(cx: &mut AsyncApp) -> anyhow::Result<()> {
    std::fs::create_dir_all("target/screenshots")?;
    let (ui_tx, mut ui_events) = mpsc::unbounded_channel();
    let (handle, hub) = cx.update(|cx| {
        let plugins = builtin_plugins();
        let settings = Settings {
            theme: "light".into(),
            theme_family: ThemeFamily::Forest,
            ..Default::default()
        };
        let state = cx.new(|_| {
            AppHub::new(
                Arc::new(RwLock::new(settings)),
                Arc::new(AtomicU64::new(0)),
                plugins,
                Arc::default(),
                mpsc::unbounded_channel().0,
                ui_tx,
                None,
                Arc::default(),
                HashSet::new(),
            )
        });
        let hub = state.clone();
        let window = gpui_kit::open_window(settings_options(false, cx), cx, move |w, cx| {
            cx.new(|cx| SettingsView::new(state, w, cx))
        });
        (window, hub)
    });
    let handle = handle.await?.0;
    resize(handle, 1240., 780., cx).await?;
    let window = PreviewWindow(handle);
    window.save("home", cx)?;
    let record = window.check(cx, |w| Ok(w.find("record").bounds()))?;
    window.click("pause", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(
            (record.origin.y - w.find("record").bounds().origin.y).abs() < px(0.5),
            "切换快捷键暂停状态时输入框位置变化"
        );
        Ok(())
    })?;
    window.click("pause", cx)?;
    let dock = window.check(cx, |w| {
        let dock = w.find("dock-workbench").bounds();
        anyhow::ensure!(w.find("wb-draft").selected() == Some(true));
        anyhow::ensure!(w.find("open-settings").bounds().origin.y - dock.origin.y > px(400.));
        Ok(dock)
    })?;
    window.click("dock-split-toggle", cx)?;
    window.save("dock-joined", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.find("open-settings").bounds().origin.y - dock.origin.y < px(220.),
            "合并后悬浮栏未合拢"
        );
        Ok(())
    })?;
    window.click("dock-split-toggle", cx)?;
    window.click("toggle-sidebar", cx)?;
    window.save("collapsed", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.try_find("wb-draft").is_none());
        anyhow::ensure!(dock == w.find("dock-workbench").bounds());
        Ok(())
    })?;
    window.click("dock-engines", cx)?;
    window.expect_selected("eng-installed", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.try_find("engines-nav-links").is_none());
        Ok(())
    })?;
    window.click("back", cx)?;
    window.expect_selected("dock-workbench", cx)?;
    window.click("forward", cx)?;
    window.expect_selected("dock-engines", cx)?;
    window.click("toggle-sidebar", cx)?;
    window.save("plugins", cx)?;
    window.expect_selected("eng-installed", cx)?;
    let plugin_count = cx.read_entity(&hub, |h, _| h.plugins.len());
    // The plugin card has one line per adjacent pair. The single-item
    // multi-channel card above it adds no line.
    window.expect_settings_dividers(plugin_count - 1, cx)?;
    window.click("installed-add", cx)?;
    window.save("add-plugins", cx)?;
    window.expect_selected("eng-add", cx)?;
    window.click("plugin-endpoint-input", cx)?;
    window.update(cx, |w, cx| {
        w.input("https://relay.example.com/speech/transcribe", cx);
        w.press("enter", cx);
        Ok(())
    })?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        h.pending_import.as_ref().is_some_and(|p| {
            p.manifest.permissions.domains == ["relay.example.com"]
                && !p.manifest.permissions.local_exec
        })
    }));
    window.save("custom-endpoint-review", cx)?;
    window.click("cancel-import", cx)?;
    window.click("dock-history", cx)?;
    capture_history_activity(&window, &hub, cx).await?;
    window.expect_selected("hist-all", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.try_find("eng-add").is_none());
        Ok(())
    })?;
    window.click("dock-engines", cx)?;
    window.expect_selected("eng-add", cx)?;
    window.click("eng-compare", cx)?;
    window.save("compare", cx)?;
    window.expect_selected("dock-engines", cx)?;
    window.expect_selected("eng-compare", cx)?;
    capture_compare_results(&window, &hub, cx).await?;

    window.click("open-settings", cx)?;
    window.save("general", cx)?;
    window.expect_selected("settings-general", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.try_find("dock-workbench").is_none());
        anyhow::ensure!(
            w.try_find("eng-installed").is_none()
                && w.try_find("plugin-cfg-system-speech").is_none()
        );
        anyhow::ensure!(w.try_find("按选用次数排序").is_none());
        Ok(())
    })?;
    window.click("settings-intelligence", cx)?;
    window.save("intelligence", cx)?;
    window.expect_settings_dividers(1, cx)?;
    window.check_painted_settings_divider(cx)?;
    window.click("settings-vocabulary", cx)?;
    window.expect_selected("settings-vocabulary", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        let v = &h.snapshot_settings.vocabulary;
        !v.learn_from_choices && !v.send_to_groq && v.terms.is_empty()
    }));
    window.click("vocabulary-input", cx)?;
    window.update(cx, |w, cx| {
        w.input("OddlyVoice", cx);
        w.press("enter", cx);
        Ok(())
    })?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        let v = &h.snapshot_settings.vocabulary;
        v.terms.len() == 1 && v.terms[0].text == "OddlyVoice" && v.terms[0].active()
    }));
    window.save("vocabulary", cx)?;
    window.click("从手动确认的候选学词", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        let v = &h.snapshot_settings.vocabulary;
        v.learn_from_choices && !v.send_to_groq
    }));
    window.click("将词条发给 Groq Whisper", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        h.snapshot_settings.vocabulary.groq_terms() == ["OddlyVoice"]
    }));
    Settings::flush().map_err(anyhow::Error::msg)?;
    let saved = Settings::load_with_plugins(&builtin_plugins()).vocabulary;
    anyhow::ensure!(saved.learn_from_choices && saved.groq_terms() == ["OddlyVoice"]);
    window.click(("remove-vocabulary", 0usize), cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        h.snapshot_settings.vocabulary.terms.is_empty()
    }));
    window.click("vocabulary-input", cx)?;
    window.update(cx, |w, cx| {
        w.input("AtlasX", cx);
        Ok(())
    })?;
    window.click("vocabulary-add", cx)?;
    window.click("vocabulary-clear", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        h.snapshot_settings.vocabulary.terms.len() == 1
    }));
    window.click("vocabulary-clear", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        h.snapshot_settings.vocabulary.terms.is_empty()
    }));
    window.click("settings-help", cx)?;
    window.expect_selected("settings-help", cx)?;
    window.save("help", cx)?;
    window.click("help-goto-keys", cx)?;
    window.expect_selected("settings-keys", cx)?;
    window.click("settings-help", cx)?;
    window.click("help-goto-intelligence", cx)?;
    window.expect_selected("settings-intelligence", cx)?;
    window.click("settings-help", cx)?;
    window.update(cx, |w, cx| {
        settle(w, cx);
        w.scroll(
            "help-goto-plugins",
            gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-420.))),
            cx,
        );
        Ok(())
    })?;
    window.click("help-goto-about", cx)?;
    window.expect_selected("settings-about", cx)?;
    check_update_layout(handle, &window, &hub, cx).await?;
    anyhow::ensure!(!cx.read_entity(&hub, |h, _| h.timing.enabled()));
    window.click("timing-toggle", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| h.timing.enabled()));
    cx.update(|cx| {
        hub.update(cx, |h, cx| {
            for i in 0..crate::timing::LIMIT as u64 {
                h.apply_ui_event(UiEvent::Timing(h.timing.preview_sample(i)), cx);
            }
        })
    });
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        h.timing
            .groups()
            .next()
            .is_some_and(|(_, samples)| samples.len() == crate::timing::LIMIT)
    }));
    for (width, height, name) in [(1240., 780., "timing"), (720., 540., "timing-compact")] {
        resize(handle, width, height, cx).await?;
        window.update(cx, |w, cx| {
            settle(w, cx);
            w.scroll(
                ABOUT_SCROLL_ID,
                gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-1200.))),
                cx,
            );
            Ok(())
        })?;
        window.check(cx, |w| {
            let panel = w.find(ABOUT_SCROLL_ID).bounds();
            let card = w.find(("timing-result", crate::timing::Route::Paste as usize));
            let bounds = card.bounds();
            anyhow::ensure!(card.visible() && bounds.top() >= panel.top());
            anyhow::ensure!(bounds.bottom() <= panel.bottom() && bounds.right() <= panel.right());
            Ok(())
        })?;
        window.save(name, cx)?;
    }
    resize(handle, 1240., 780., cx).await?;
    window.click("timing-clear", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| h.timing.enabled()
        && h.timing.groups().next().is_none()));
    window.click("timing-toggle", cx)?;
    anyhow::ensure!(!cx.read_entity(&hub, |h, _| h.timing.enabled()));
    window.click("app-menu", cx)?;
    window.save("app-menu", cx)?;
    window.choose_menu_item("关于 OddlyVoice", cx)?;
    window.click("close-about", cx)?;
    window.click("settings-about-dialog", cx)?;
    window.save("about-dialog", cx)?;
    check_about_sticker(&window, cx)?;
    window.click("close-about", cx)?;
    window.click("settings-appearance", cx)?;
    window.save("appearance", cx)?;
    window.expect_selected("theme-forest", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.try_find("dock-opacity").is_some());
        Ok(())
    })?;
    for id in ["theme-mint", "theme-bee", "theme-parchment"] {
        window.click(id, cx)?;
        window.save(id, cx)?;
        window.expect_selected(id, cx)?;
    }
    window.click("theme-forest", cx)?;
    window.show_candidate_settings(cx)?;
    window.save("candidate-appearance", cx)?;
    window.update(cx, |w, cx| {
        let offset = px(140.) - w.find("use-font-system").bounds().top();
        w.scroll(
            APPEARANCE_SCROLL_ID,
            gpui_kit::ScrollDelta::Pixels(point(px(0.), offset)),
            cx,
        );
        Ok(())
    })?;
    window.check(cx, |w| {
        anyhow::ensure!(w.find("use-font-system").visible(), "字体设置不可见");
        Ok(())
    })?;
    window.save("appearance-fonts", cx)?;
    window.update(cx, |w, cx| {
        let offset = px(200.) - w.find("pick-mode").bounds().top();
        w.scroll(
            APPEARANCE_SCROLL_ID,
            gpui_kit::ScrollDelta::Pixels(point(px(0.), offset)),
            cx,
        );
        Ok(())
    })?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| h.snapshot_settings.pick_mode
        == crate::settings::PickMode::Compact));
    window.click("pick-mode", cx)?;
    window.choose_menu_item("始终展开 · 手动选择", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| h.snapshot_settings.pick_mode
        == crate::settings::PickMode::Expanded));
    window.click("pick-mode", cx)?;
    window.choose_menu_item("紧凑胶囊 · 说完展开", cx)?;
    window.click("pick-intelligence", cx)?;
    window.expect_selected("settings-intelligence", cx)?;
    window.click("jev-mode", cx)?;
    window.choose_menu_item("本地定稿（离线）", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        let s = &h.snapshot_settings;
        s.pick_mode == crate::settings::PickMode::Compact
            && s.jev.mode == oddly_core::jev::JevMode::Local
    }));
    window.save("intelligence-local", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.find("自动上屏").visible() && w.try_find("llm-url").is_none());
        Ok(())
    })?;
    cx.update(|cx| cx.set_reduce_motion(false));
    for enabled in [false, true] {
        window.click("自动上屏", cx)?;
        anyhow::ensure!(cx.read_entity(&hub, |h, _| h.snapshot_settings.auto_insert() == enabled));
    }
    cx.update(|cx| cx.set_reduce_motion(true));
    window.click("jev-mode", cx)?;
    window.choose_menu_item("LLM 融合定稿", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.try_find("llm-url").is_some() && w.try_find("jev-wait-ms").is_none());
        Ok(())
    })?;
    for (label, all, count) in [
        ("全部来源", true, 0),
        ("自动（过半）", false, 0),
        ("3 个来源", false, 3),
        ("2 个来源", false, 2),
    ] {
        window.click("llm-wait-sources", cx)?;
        window.choose_menu_item(label, cx)?;
        anyhow::ensure!(cx.read_entity(&hub, |h, _| {
            let cfg = &h.snapshot_settings.llm;
            cfg.wait_for_all == all && cfg.wait_sources == count
        }));
    }
    window.save("intelligence-fusion", cx)?;
    for expected in [false, true] {
        window.click("自动重试", cx)?;
        anyhow::ensure!(
            cx.read_entity(&hub, |h, _| h.snapshot_settings.llm.auto_retry == expected)
        );
    }
    capture_llm_models(&window, &hub, cx).await?;
    window.click("jev-mode", cx)?;
    window.choose_menu_item("二次编辑优选", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.try_find("editor-primary").is_some());
        anyhow::ensure!(w.try_find("jev-threshold").is_none());
        Ok(())
    })?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| h.snapshot_settings.jev.mode
        == oddly_core::jev::JevMode::Edit
        && !h.snapshot_settings.jev.is_active()));
    window.save("intelligence-edit", cx)?;
    cx.update(|cx| {
        hub.update(cx, |h, cx| {
            for i in 1..=2 {
                let mut p = builtin_plugins().remove(0);
                p.manifest.id = format!("test-editor-{i}");
                p.manifest.short_name = format!("本机优选 {i}");
                p.manifest.permissions.domains = vec!["127.0.0.1".into()];
                p.manifest.text_selection = Some(oddly_core::plugin::TextSelection {
                    url: format!("http://127.0.0.1:1143{i}/v1/chat/completions"),
                    model: "preview".into(),
                    api_key: String::new(),
                });
                h.plugins.push(p);
            }
            cx.emit(ui::HubChanged::Plugins);
        })
    });
    window.click("editor-primary", cx)?;
    window.choose_menu_item("本机优选 1", cx)?;
    window.click("editor-second", cx)?;
    window.choose_menu_item("本机优选 2", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        h.snapshot_settings
            .text_editors(&h.plugins)
            .is_ok_and(|e| e.len() == 2)
    }));
    window.save("intelligence-edit-dual", cx)?;
    window.click("editor-primary", cx)?;
    window.choose_menu_item("手动复制", cx)?;
    cx.update(|cx| {
        hub.update(cx, |h, cx| {
            h.plugins
                .retain(|p| !p.manifest.id.starts_with("test-editor-"));
            cx.emit(ui::HubChanged::Plugins);
        })
    });
    window.click("jev-mode", cx)?;
    window.choose_menu_item("手动选择", cx)?;
    anyhow::ensure!(!cx.read_entity(&hub, |h, _| h.snapshot_settings.jev.is_active()));
    window.click("自动上屏", cx)?;
    anyhow::ensure!(
        cx.read_entity(&hub, |h, _| h.snapshot_settings.auto_insert()
            && h.snapshot_settings.jev.mode == oddly_core::jev::JevMode::Local
            && !h.snapshot_settings.llm.enabled)
    );
    window.click("jev-mode", cx)?;
    window.choose_menu_item("手动选择", cx)?;
    for (id, name) in [("settings-audio", "audio"), ("settings-keys", "shortcuts")] {
        window.click(id, cx)?;
        window.save(name, cx)?;
        window.expect_selected(id, cx)?;
    }
    window.click("back-to-app", cx)?;
    window.expect_selected("eng-compare", cx)?;
    window.click("dock-workbench", cx)?;
    window.save("editor", cx)?;
    cx.update(|cx| hub.update(cx, |h, cx| h.apply_ui_event(UiEvent::DraftActive(true), cx)));
    window.click("dock-engines", cx)?;
    window.expect_selected("dock-workbench", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.find("draft-channel").disabled() == Some(true));
        Ok(())
    })?;
    cx.update(|cx| {
        hub.update(cx, |h, cx| {
            h.apply_ui_event(UiEvent::DraftActive(false), cx)
        })
    });
    window.click("draft-channel", cx)?;
    window.choose_menu_item("本地 Whisper / SenseVoice HTTP", cx)?;
    window.expect_selected("dock-workbench", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| h.snapshot_settings.channel == "local-whisper"));
    window.click("draft-channel", cx)?;
    window.choose_menu_item("OpenAI Whisper（官方兼容） · 未配置「API Key」", cx)?;
    window.expect_selected("eng-installed", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.find(("plugin-field", 0usize)).visible());
        Ok(())
    })?;
    window.click("dock-workbench", cx)?;
    window.click("draft-channel", cx)?;
    window.save("draft-channel-picker", cx)?;
    window.choose_menu_item("管理语音插件…", cx)?;
    window.expect_selected("eng-installed", cx)?;
    window.click("plugin-cfg-web-speech", cx)?;
    window.expect_settings_dividers(plugin_count - 1, cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.find_all("plugin-config-divider").len() == 1);
        anyhow::ensure!(w.find("cfg-browser").visible());
        anyhow::ensure!(w.find("cfg-test").disabled() == Some(true));
        Ok(())
    })?;
    window.save("browser-speech-config", cx)?;
    window.click(("plugin-switch", 1usize), cx)?;
    window.save("browser-speech-offline-config", cx)?;
    window.click("cfg-save", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        h.snapshot_settings
            .provider_config("web-speech")
            .get("localOnly")
            .is_some_and(|v| v == "true")
    }));
    window.click("cfg-close", cx)?;
    window.click("plugin-cfg-system-speech", cx)?;
    window.save("system-speech-config", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.find("cfg-save").disabled() == Some(true));
        Ok(())
    })?;
    window.click(("plugin-field", 0usize), cx)?;
    window.update(cx, |w, cx| {
        w.input("en-US", cx);
        Ok(())
    })?;
    window.click("cfg-save", cx)?;
    anyhow::ensure!(cx.read_entity(&hub, |h, _| {
        h.snapshot_settings
            .provider_config("system-speech")
            .get("language")
            .is_some_and(|v| v == "en-US")
    }));
    window.click("cfg-close", cx)?;
    window.click("theme", cx)?;
    window.save("plugins-dark", cx)?;
    window.click("theme", cx)?;
    resize(handle, 720., 540., cx).await?;
    window.save("plugins-compact", cx)?;
    window.expect_selected("eng-installed", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.try_find("engines-nav-links").is_none(),
            "窄窗口默认收起侧栏"
        );
        Ok(())
    })?;
    window.click("eng-compare", cx)?;
    window.save("compare-compact", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.find("compare-start").visible());
        Ok(())
    })?;
    window.click("toggle-sidebar", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.try_find("engines-nav-links").is_some(),
            "窄窗口可以手动展开侧栏"
        );
        Ok(())
    })?;
    window.click("toggle-sidebar", cx)?;
    window.click("open-settings", cx)?;
    window.click("settings-section", cx)?;
    window.choose_menu_item("通用设置", cx)?;
    window.click("back-to-app", cx)?;
    window.expect_selected("eng-compare", cx)?;
    window.click("dock-history", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.find("history-query").visible() && w.find("history-filter").visible());
        Ok(())
    })?;
    window.click("dock-engines", cx)?;
    window.expect_selected("eng-compare", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.try_find("eng-overlay").is_none());
        Ok(())
    })?;
    window.click("open-settings", cx)?;
    window.click("settings-section", cx)?;
    window.choose_menu_item("外观与主题", cx)?;
    window.show_candidate_settings(cx)?;
    window.save("channel-preferences-compact", cx)?;
    window.click("back-to-app", cx)?;
    window.expect_selected("eng-compare", cx)?;
    window.click("eng-add", cx)?;
    capture_plugin_import(&window, &hub, &mut ui_events, cx).await?;
    resize(handle, 1240., 780., cx).await?;
    window.check(cx, |w| {
        anyhow::ensure!(w.try_find("engines-nav-links").is_some());
        Ok(())
    })?;
    window.expect_selected("eng-installed", cx)?;
    capture_overlays(cx).await
}

async fn check_update_layout(
    handle: AnyWindowHandle,
    window: &PreviewWindow,
    hub: &Entity<AppHub>,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    let set_state = |cx: &mut AsyncApp, state| {
        cx.update(|cx| {
            hub.update(cx, |h, cx| {
                h.apply_ui_event(UiEvent::UpdateStatus(state), cx)
            })
        });
    };
    window.save("about", cx)?;
    window.check(cx, |w| {
        let check = w.find("check-update");
        let auto = w.find("自动检查更新");
        let repo = w.find("about-open-repo");
        let diagnostics = w.find("open-diagnostics");
        anyhow::ensure!(check.visible(), "进入页面后应直接显示检查更新");
        anyhow::ensure!(check.bounds().bottom() < auto.bounds().top());
        anyhow::ensure!(auto.bounds().bottom() < repo.bounds().top());
        anyhow::ensure!(repo.bounds().bottom() < diagnostics.bounds().top());
        Ok(())
    })?;

    resize(handle, 720., 540., cx).await?;
    window.save("about-compact", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(w.find("check-update").visible(), "窄窗口应直接显示检查更新");
        Ok(())
    })?;

    set_state(cx, UpdateState::Checking);
    window.check(cx, |w| {
        anyhow::ensure!(w.find("check-update").disabled() == Some(true));
        Ok(())
    })?;
    set_state(cx, UpdateState::Error("无法连接到更新服务器".into()));
    window.check(cx, |w| {
        let retry = w.find("check-update");
        anyhow::ensure!(retry.visible() && retry.disabled() != Some(true));
        Ok(())
    })?;

    let info = updater::parse_release_payload(
        r#"{"version":"99.0.0","url":"https://example.com/OddlyVoice-99.0.0-win-x64.exe","size":41943040}"#,
    )?;
    set_state(cx, UpdateState::Available(info.clone()));
    window.check(cx, |w| {
        anyhow::ensure!(w.find("download-update").visible());
        Ok(())
    })?;
    set_state(
        cx,
        UpdateState::Downloading {
            info: info.clone(),
            progress: 0.42,
            downloaded: 17_616_076,
            total: info.size,
        },
    );
    window.check(cx, |w| {
        let progress = w.find("update-progress");
        anyhow::ensure!(progress.visible(), "窄窗口应直接显示下载进度");
        anyhow::ensure!(progress.bounds().right() <= w.viewport_size().width);
        Ok(())
    })?;
    resize(handle, 1240., 780., cx).await?;
    window.save("update-downloading", cx)?;
    set_state(cx, UpdateState::Idle);
    Ok(())
}

struct PreviewWindow(AnyWindowHandle);

impl PreviewWindow {
    fn update<T>(
        &self,
        cx: &mut AsyncApp,
        f: impl FnOnce(&mut Window, &mut App) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        self.0.update(cx, |_, w, cx| f(w, cx))?
    }

    fn check<T>(
        &self,
        cx: &mut AsyncApp,
        f: impl FnOnce(&mut Window) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        self.update(cx, |w, cx| {
            settle(w, cx);
            f(w)
        })
    }

    fn click(&self, id: impl Into<gpui_kit::ElementId>, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.update(cx, |w, cx| {
            settle(w, cx);
            w.click(id, cx);
            Ok(())
        })
    }

    fn save(&self, name: &str, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.update(cx, |w, cx| save(name, w, cx))
    }

    fn expect_selected(&self, id: &'static str, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.check(cx, |w| {
            anyhow::ensure!(w.find(id).selected() == Some(true), "{id} 未选中");
            Ok(())
        })
    }

    fn expect_settings_dividers(&self, expected: usize, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.check(cx, |w| {
            for index in 0..expected {
                anyhow::ensure!(
                    w.find_all(("settings-divider", index)).len() == 1,
                    "设置项之间应有且仅有一条虚线，位置 {index}"
                );
            }
            anyhow::ensure!(
                w.find_all(("settings-divider", expected)).is_empty(),
                "末项后不应再有虚线"
            );
            Ok(())
        })
    }

    fn check_painted_settings_divider(&self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.update(cx, |w, cx| {
            settle(w, cx);
            let line = w.find(("settings-divider", 0usize)).bounds();
            let image = w.render_to_image()?;
            let scale = w.scale_factor();
            let x = (f32::from(line.center().x) * scale) as u32;
            let y = (f32::from(line.center().y) * scale) as u32;
            let bg = image.get_pixel(x, y - 2);
            let dots = (x..x + 32).filter(|&x| image.get_pixel(x, y) != bg).count();
            anyhow::ensure!(dots > 0 && dots < 32, "组内虚线应同时包含画线和空隙");
            Ok(())
        })
    }

    fn show_candidate_settings(&self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.update(cx, |w, cx| {
            settle(w, cx);
            let offset = px(200.) - w.find("pick-mode").bounds().origin.y;
            w.scroll(
                "theme-select",
                gpui_kit::ScrollDelta::Pixels(point(px(0.), offset)),
                cx,
            );
            Ok(())
        })?;
        self.check(cx, |w| {
            anyhow::ensure!(w.find("pick-mode").visible() && w.find("pick-intelligence").visible());
            for id in ["pick-dock-edge", "点击选项框外自动关闭", "按选用次数排序"]
            {
                anyhow::ensure!(w.try_find(id).is_some());
            }
            Ok(())
        })
    }

    fn choose_menu_item(&self, label: &str, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.update(cx, |w, cx| {
            settle(w, cx);
            let mut menu = w.within("popup-menu");
            let item = menu.find_by_label(label);
            anyhow::ensure!(item.visible(), "菜单选项 {label} 不可见");
            menu.click(item.path().last().unwrap().clone(), cx);
            Ok(())
        })
    }
}

fn check_about_sticker(window: &PreviewWindow, cx: &mut AsyncApp) -> anyhow::Result<()> {
    use gpui_kit::{MouseButton, MouseDownEvent, MouseUpEvent};

    window.update(cx, |w, cx| {
        let bounds = w.find("about-sticker").bounds();
        let center = bounds.center();
        let outside = center + point(bounds.size.width, px(0.));
        let sample = |w: &mut Window, cx: &mut App, name: &str| -> anyhow::Result<_> {
            settle(w, cx);
            let image = w.render_to_image()?;
            if !name.is_empty() {
                image.save(format!("target/screenshots/about-{name}.png"))?;
            }
            let pixel = |y: f32| {
                image
                    .get_pixel(
                        (f32::from(center.x) * w.scale_factor()) as u32,
                        (f32::from(bounds.origin.y + bounds.size.height * y) * w.scale_factor())
                            as u32,
                    )
                    .0
            };
            Ok([pixel(0.19), pixel(0.31), pixel(0.50), pixel(0.8)])
        };
        let down = || {
            PlatformInput::MouseDown(MouseDownEvent {
                position: center,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            })
        };
        let up = |position| {
            PlatformInput::MouseUp(MouseUpEvent {
                position,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            })
        };
        let flat = sample(w, cx, "")?;
        w.simulate_mouse_move(center, cx);
        let hover = sample(w, cx, "hover")?;
        w.dispatch_event(down(), cx);
        let pressed = sample(w, cx, "pressed")?;
        anyhow::ensure!(
            flat[0] != hover[0]
                && hover[1] != pressed[1]
                && hover[2] != pressed[2]
                // 下沿的猫脸应始终可见，允许指针高光带来的亮度变化。
                && [flat, hover, pressed].iter().all(|pixels| pixels[3][0] < 32),
            "贴纸未按悬停、按住两档翻折 {flat:?} {hover:?} {pressed:?}"
        );
        w.dispatch_event(up(center), cx);
        anyhow::ensure!(sample(w, cx, "")? == hover, "松手后应退回悬停状态");
        w.dispatch_event(down(), cx);
        settle(w, cx);
        w.dispatch_event(
            PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                position: outside,
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }),
            cx,
        );
        w.dispatch_event(up(outside), cx);
        anyhow::ensure!(sample(w, cx, "")? == flat, "在图标外松手后应贴平");
        Ok(())
    })
}

fn settle(w: &mut Window, cx: &mut App) {
    w.render_frame(cx);
    for _ in 0..2 {
        w.simulate_next_frame(cx);
        w.render_frame(cx);
    }
}

async fn capture_compare_results(
    window: &PreviewWindow,
    hub: &Entity<AppHub>,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    use crate::controller::{CompareModel, Row, RowState};

    let result = "请把渠道对比的验收记录整理成一份清单。";
    let row = |id: &str, name: &str, text: &str, state, ms| Row {
        provider_id: id.into(),
        provider_name: name.into(),
        provider_short: name.into(),
        provider_icon: "microphone".into(),
        requires_login: false,
        text: text.into(),
        diff_segs: Vec::new(),
        state,
        ms,
    };
    let mut rows = vec![
        row(
            "local",
            "拥有很长显示名称的本地实时语音识别渠道",
            result,
            RowState::Final,
            Some(120),
        ),
        row(
            "cloud",
            "云端语音",
            "正在整理渠道对比的验收记录",
            RowState::Wait,
            None,
        ),
        row(
            "other",
            "备用语音",
            "服务暂时不可用，请稍后再试。",
            RowState::Error,
            Some(10),
        ),
    ];
    let apply = |cx: &mut AsyncApp, model| {
        cx.update(|cx| hub.update(cx, |h, cx| h.apply_ui_event(UiEvent::Compare(model), cx)));
    };
    let mut listening = rows.clone();
    for row in &mut listening {
        row.state = RowState::Listen;
        row.ms = None;
        row.text.clear();
    }
    apply(
        cx,
        CompareModel {
            active: true,
            recording: true,
            started_at: Some(std::time::Instant::now()),
            rows: listening,
        },
    );
    window.check(cx, |w| {
        anyhow::ensure!(w.find("compare-start").disabled().is_none());
        anyhow::ensure!(w.find("compare-stop").visible());
        anyhow::ensure!(w.try_find("compare-manage").is_none());
        Ok(())
    })?;
    window.save("compare-recording", cx)?;
    apply(
        cx,
        CompareModel {
            active: true,
            rows: rows.clone(),
            ..Default::default()
        },
    );
    window.check(cx, |w| {
        anyhow::ensure!(w.find("compare-start").disabled() == Some(true));
        anyhow::ensure!(w.find("compare-stop").visible());
        anyhow::ensure!(w.try_find(("compare-fastest", 0usize)).is_none());
        anyhow::ensure!(w.try_find(("compare-latency", 0usize)).is_none());
        Ok(())
    })?;
    window.save("compare-processing", cx)?;
    rows[1].state = RowState::Final;
    rows[1].ms = Some(370);
    rows[1].text = "整理渠道对比的验收记录。".into();
    rows[1].diff_segs = vec![
        ("整理渠道对比的验收记录".into(), false),
        ("。".into(), true),
    ];
    apply(
        cx,
        CompareModel {
            rows,
            ..Default::default()
        },
    );
    window.check(cx, |w| {
        anyhow::ensure!(w.find(("compare-fastest", 0usize)).visible());
        anyhow::ensure!(w.find(("compare-time", 1usize)).visible());
        anyhow::ensure!(
            w.find(("compare-latency", 0usize))
                .label()
                .is_some_and(|text| text.ends_with("120 毫秒"))
        );
        anyhow::ensure!(w.find(("compare-error", 2usize)).visible());
        anyhow::ensure!(w.try_find(("compare-fastest", 1usize)).is_none());
        anyhow::ensure!(w.try_find(("compare-time", 2usize)).is_none());
        anyhow::ensure!(w.try_find(("result", 2usize)).is_none());
        Ok(())
    })?;
    window.save("compare-results", cx)?;
    window.click("theme", cx)?;
    window.save("compare-results-dark", cx)?;
    window.click("theme", cx)?;
    resize(window.0, 720., 540., cx).await?;
    window.check(cx, |w| {
        let card = w.find(("compare-result", 0usize)).bounds();
        let copy = w.find(("result", 0usize));
        anyhow::ensure!(copy.visible() && copy.bounds().right() < card.right());
        anyhow::ensure!(card.right() < w.viewport_size().width);
        Ok(())
    })?;
    window.save("compare-results-compact", cx)?;
    resize(window.0, 1240., 780., cx).await?;
    apply(
        cx,
        CompareModel {
            active: true,
            ..Default::default()
        },
    );
    window.click("dock-history", cx)?;
    window.expect_selected("eng-compare", cx)?;
    apply(cx, CompareModel::default());
    Ok(())
}

async fn capture_history_activity(
    window: &PreviewWindow,
    hub: &Entity<AppHub>,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    use crate::activity::{self, SentActivityStore};
    use crate::history::{Delivery, HistoryStore};
    use jiff::ToSpan as _;

    let today = activity::today();
    let today_id = format!("activity-{today}");
    let yesterday = today - 1.day();
    let yesterday_id = format!("activity-{yesterday}");
    window.check(cx, |w| {
        let square = w.find(today_id.clone());
        anyhow::ensure!(square.label() == Some(format!("{today} · 已发送 0 条听写").as_str()));
        anyhow::ensure!(w.find("clear-history").disabled() == Some(true));
        Ok(())
    })?;

    let mut fixture = SentActivityStore::default();
    for (offset, count) in [(0, 12), (1, 25), (3, 6), (7, 18), (9, 1)] {
        for _ in 0..count {
            fixture.record(today - offset.days())?;
        }
    }
    for offset in 10i32..156 {
        if offset % 7 < 5 && offset % 4 != 0 {
            for _ in 0..(offset * 17 % 27) {
                fixture.record(today - offset.days())?;
            }
        }
    }
    let mut history = HistoryStore::default();
    history.push(
        "这是一条听写记录，可复制，也可以插回草稿继续编辑。".into(),
        "local".into(),
        "一个用于检查窄窗口和大字号的本地实时语音识别渠道".into(),
        "microphone".into(),
        Delivery::Sent,
        20,
    );
    cx.update(|cx| {
        hub.update(cx, |h, cx| {
            h.apply_ui_event(UiEvent::SentActivity(fixture.snapshot()), cx);
            h.apply_ui_event(UiEvent::History(history.snapshot()), cx);
        })
    });
    window.check(cx, |w| {
        let square = w.find(today_id.clone());
        let previous = w.find(yesterday_id.clone());
        anyhow::ensure!(square.visible() && previous.visible());
        anyhow::ensure!(square.label() == Some(format!("{today} · 已发送 12 条听写").as_str()));
        anyhow::ensure!(
            previous.label() == Some(format!("{yesterday} · 已发送 25 条听写").as_str())
        );
        anyhow::ensure!(w.find("clear-history").disabled().is_none());
        Ok(())
    })?;
    window.save("history", cx)?;

    resize(window.0, 720., 540., cx).await?;
    window.check(cx, |w| {
        let square = w.find(today_id.clone());
        anyhow::ensure!(square.visible() && square.bounds().right() < w.viewport_size().width);
        Ok(())
    })?;
    window.save("history-compact", cx)?;
    window.update(cx, |w, cx| {
        w.scroll(
            today_id,
            gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-350.))),
            cx,
        );
        Ok(())
    })?;
    window.check(cx, |w| {
        let card = w.find(("history-result", 0usize)).bounds();
        for action in ["copy", "insert"] {
            let button = w.find((action, 0usize));
            anyhow::ensure!(button.visible() && button.bounds().right() < card.right());
        }
        Ok(())
    })?;
    window.save("history-record-compact", cx)?;
    resize(window.0, 1240., 780., cx).await?;
    Ok(())
}

async fn capture_llm_models(
    window: &PreviewWindow,
    hub: &Entity<AppHub>,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    window.click("llm-fetch-models", cx)?;
    wait_for_model_control(window, "llm-model-list-error", cx).await?;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut stream = BufReader::new(stream);
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await? == 0 || line.trim().is_empty() {
                break;
            }
            headers.push_str(&line);
        }
        anyhow::ensure!(headers.starts_with("GET /v1/models HTTP/1.1"));
        anyhow::ensure!(
            headers
                .lines()
                .any(|line| line == "authorization: Bearer fixture-key")
        );
        let body = r#"{"data":[{"id":"fixture-small"},{"id":"fixture-large"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        );
        stream.get_mut().write_all(response.as_bytes()).await?;
        Ok::<_, anyhow::Error>(())
    });
    window.update(cx, |w, cx| {
        w.click("llm-url", cx);
        w.input(&url, cx);
        w.click("llm-key", cx);
        w.input("fixture-key", cx);
        Ok(())
    })?;
    window.click("llm-fetch-models", cx)?;
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .map_err(|_| anyhow::anyhow!("模拟服务未收到模型列表请求"))???;
    wait_for_model_control(window, "llm-model-picker", cx).await?;
    window.click("llm-model-picker", cx)?;
    window.save("intelligence-models", cx)?;
    window.update(cx, |w, cx| {
        w.input("small", cx);
        Ok(())
    })?;
    window.update(cx, |w, cx| {
        use gpui_kit::test::TestQueryExt as _;
        settle(w, cx);
        anyhow::ensure!(
            w.try_find_by_label("fixture-large").is_none(),
            "搜索应隐藏名称不匹配的模型"
        );
        let item = w.find_by_label("fixture-small");
        w.click(item.path().last().unwrap().clone(), cx);
        Ok(())
    })?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.find("llm-model").value() == Some("fixture-small"),
            "应回填所选模型名称"
        );
        Ok(())
    })?;
    anyhow::ensure!(cx.read_entity(hub, |h, _| h.snapshot_settings.llm.model.is_empty()));
    window.update(cx, |w, cx| {
        w.click("llm-key", cx);
        w.input("-changed", cx);
        Ok(())
    })?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.try_find("llm-model-picker").is_none(),
            "更换密钥后应清除旧列表"
        );
        Ok(())
    })?;
    window.update(cx, |w, cx| {
        w.click("llm-fallback-model", cx);
        w.input("fixture-large", cx);
        Ok(())
    })?;
    window.click("save-llm", cx)?;
    anyhow::ensure!(
        cx.read_entity(hub, |h, _| h.snapshot_settings.llm.fallback_model
            == "fixture-large")
    );
    anyhow::ensure!(cx.read_entity(hub, |h, _| h.snapshot_settings.llm.model == "fixture-small"));
    Ok(())
}

async fn wait_for_model_control(
    window: &PreviewWindow,
    id: &'static str,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    for _ in 0..100 {
        if window.check(cx, |w| Ok(w.try_find(id).is_some()))? {
            return Ok(());
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
    anyhow::bail!("等待模型列表控件 {id} 超时")
}

async fn apply_next_plugin_event(
    hub: &Entity<AppHub>,
    events: &mut mpsc::UnboundedReceiver<UiEvent>,
    cx: &mut AsyncApp,
    stage: &str,
    expected: impl Fn(&UiEvent) -> bool,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let event = tokio::time::timeout_at(deadline, events.recv())
            .await
            .map_err(|_| anyhow::anyhow!("等待插件事件超时 {stage}"))?
            .ok_or_else(|| anyhow::anyhow!("插件事件通道关闭 {stage}"))?;
        let done = expected(&event);
        cx.update(|cx| hub.update(cx, |h, cx| h.apply_ui_event(event, cx)));
        if done {
            return Ok(());
        }
    }
}

async fn capture_plugin_import(
    window: &PreviewWindow,
    hub: &Entity<AppHub>,
    events: &mut mpsc::UnboundedReceiver<UiEvent>,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    let data_dir = oddly_core::util::data_dir();
    let source_path = data_dir.join("index.json");
    std::fs::write(
        data_dir.join("test.ovp.json"),
        r#"{
        "ovpp": 1,
        "id": "demo-http-asr",
        "name": "Demo HTTP ASR",
        "shortName": "Demo",
        "version": "1.0.0",
        "description": "用于界面回归测试的第三方 HTTP 转写插件夹具。",
        "icon": "cloud",
        "iconSvg": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.9\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><path d=\"M7 18a4.6 4.4 0 0 1 0 -9a5 4.5 0 0 1 11 2h1a3.5 3.5 0 0 1 0 7h-12\" /></svg>",
        "permissions": {
            "domains": ["asr.example.com"],
            "localExec": false
        },
        "configSchema": [
            { "key": "apiKey", "label": "API Key", "type": "secret", "default": "", "placeholder": "sk-...", "required": true },
            { "key": "model", "label": "模型", "type": "text", "default": "whisper-1", "required": false }
        ],
        "transport": {
            "protocol": "openai-http",
            "url": "https://asr.example.com/v1/audio/transcriptions",
            "apiKey": "{{config.apiKey}}",
            "model": "{{config.model}}",
            "textPath": "text"
        }
    }"#,
    )?;
    std::fs::write(
        &source_path,
        r#"{
        "ovppIndex": 1, "name": "测试插件源", "plugins": [
            { "id": "demo-http-asr", "name": "Demo HTTP ASR", "url": "test.ovp.json" }
        ]
    }"#,
    )?;
    window.click("plugin-url-input", cx)?;
    window.update(cx, |w, cx| {
        w.input(&source_path.to_string_lossy(), cx);
        w.press("enter", cx);
        Ok(())
    })?;
    apply_next_plugin_event(hub, events, cx, "订阅", |e| {
        matches!(e, UiEvent::PluginIndexLoaded { .. })
    })
    .await?;
    window.save("source-added", cx)?;
    window.click("import-follow-up", cx)?;
    window.click("src-install-0-0", cx)?;
    apply_next_plugin_event(hub, events, cx, "预览", |e| {
        matches!(e, UiEvent::PluginPreviewReady(_))
    })
    .await?;
    window.save("import-review-compact", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.find("confirm-import").visible(),
            "订阅列表中的安装确认应滚动到视野内"
        );
        Ok(())
    })?;
    window.click("confirm-import", cx)?;
    apply_next_plugin_event(hub, events, cx, "安装", |e| {
        matches!(e, UiEvent::PluginInstallFinished(_))
    })
    .await?;
    anyhow::ensure!(
        cx.read_entity(hub, |h, _| h.plugins.iter().any(|p| {
            p.manifest.id == "demo-http-asr" && p.manifest.config_schema.len() == 2
        })),
        "安装后的测试插件应包含密钥和模型字段"
    );
    window.save("plugin-install-result-compact", cx)?;
    window.click("import-follow-up", cx)?;
    window.expect_selected("eng-installed", cx)?;
    window.save("plugin-installed-compact", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.find(("plugin-field", 0usize)).visible(),
            "安装结果应直达新插件的配置"
        );
        Ok(())
    })?;
    window.click(("plugin-field", 0usize), cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.find(("plugin-field", 0usize)).focused() == Some(true),
            "插件 API Key 输入框应获得焦点",
        );
        Ok(())
    })?;
    window.update(cx, |w, cx| {
        w.input("fixture-key", cx);
        Ok(())
    })?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.find("cfg-save").disabled() != Some(true),
            "输入 API Key 后应可保存"
        );
        Ok(())
    })?;
    window.click("eng-add", cx)?;
    window.click("eng-installed", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.find("cfg-save").disabled() != Some(true),
            "切页后应保留尚未保存的输入"
        );
        Ok(())
    })?;
    window.click("cfg-save", cx)?;
    anyhow::ensure!(cx.read_entity(hub, |h, _| {
        h.snapshot_settings
            .provider_config("demo-http-asr")
            .get("apiKey")
            .is_some_and(|v| v == "fixture-key")
    }));
    window.click("cfg-close", cx)?;
    window.click("use-plugin-demo-http-asr", cx)?;
    anyhow::ensure!(cx.read_entity(hub, |h, _| h.snapshot_settings.channel == "demo-http-asr"));
    window.click("plugin-del-demo-http-asr", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.find("uninstall-confirm").visible(),
            "卸载确认应滚动到视野内"
        );
        Ok(())
    })?;
    window.save("uninstall-review-compact", cx)?;
    window.click("uninstall-cancel", cx)?;
    anyhow::ensure!(cx.read_entity(hub, |h, _| {
        h.plugins.iter().any(|p| p.manifest.id == "demo-http-asr")
    }));
    capture_plugin_batch(window, hub, events, cx).await
}

async fn capture_plugin_batch(
    window: &PreviewWindow,
    hub: &Entity<AppHub>,
    events: &mut mpsc::UnboundedReceiver<UiEvent>,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    use oddly_core::plugin::{load_all_plugins, plugins_dir};
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let data_dir = oddly_core::util::data_dir();
    let archive_path = data_dir.join("batch-plugins.zip");
    let mut network: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data_dir.join("test.ovp.json"))?)?;
    network["id"] = "batch-network".into();
    network["name"] = "批量安装测试（网络）".into();
    let local = serde_json::json!({
        "ovpp": 1,
        "id": "batch-local",
        "name": "批量安装测试（本地）",
        "version": "1.0.0",
        "iconSvg": network["iconSvg"],
        "permissions": { "localExec": true },
        "transport": { "protocol": "wyoming-stdio", "command": "fixture-not-executed" }
    });
    let mut archive = zip::ZipWriter::new(std::fs::File::create(&archive_path)?);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, manifest) in [
        ("plugins/batch-local.ovp.json", local),
        ("plugins/batch-network.ovp.json", network),
    ] {
        archive.start_file(name, options)?;
        archive.write_all(&serde_json::to_vec(&manifest)?)?;
    }
    archive.finish()?;
    let ids = ["batch-local", "batch-network"];
    let exists_on_disk = |id: &str| plugins_dir().join(format!("{id}.ovp.json")).exists();

    for cancel in [true, false] {
        window.click("eng-installed", cx)?;
        window.update(cx, |w, cx| {
            settle(w, cx);
            let panel = w.find(INSTALLED_SCROLL_ID);
            anyhow::ensure!(panel.visible());
            let position = panel.bounds().center();
            w.dispatch_event(
                PlatformInput::FileDrop(FileDropEvent::Entered {
                    position,
                    paths: ExternalPaths([archive_path.clone()].into_iter().collect()),
                }),
                cx,
            );
            settle(w, cx);
            w.dispatch_event(
                PlatformInput::FileDrop(FileDropEvent::Submit { position }),
                cx,
            );
            Ok(())
        })?;
        apply_next_plugin_event(hub, events, cx, "拖入含多个插件的 ZIP", |e| {
            if let UiEvent::LocalBatchImportFinished(result) = e {
                assert!(result.errors.is_empty(), "{:?}", result.errors);
            }
            matches!(e, UiEvent::LocalBatchImportFinished(_))
        })
        .await?;
        window.expect_selected("eng-add", cx)?;
        anyhow::ensure!(cx.read_entity(hub, |h, _| h.pending_import_count() == 2));
        anyhow::ensure!(!ids.into_iter().any(exists_on_disk), "确认前不应安装插件");
        window.check(cx, |w| {
            anyhow::ensure!(w.find("confirm-import-batch").visible());
            Ok(())
        })?;
        if cancel {
            window.click("cancel-import-batch", cx)?;
            anyhow::ensure!(cx.read_entity(hub, |h, _| h.pending_import_count() == 0));
            anyhow::ensure!(!ids.into_iter().any(exists_on_disk), "取消后不应安装插件");
        } else {
            window.save("import-batch-review-compact", cx)?;
            window.click("confirm-import-batch", cx)?;
        }
    }
    apply_next_plugin_event(hub, events, cx, "批量安装", |e| {
        matches!(e, UiEvent::PluginBatchInstallFinished { .. })
    })
    .await?;
    anyhow::ensure!(cx.read_entity(hub, |h, _| h.pending_import_count() == 0));
    let plugins = load_all_plugins();
    for (id, approval) in [("batch-local", true), ("batch-network", false)] {
        anyhow::ensure!(exists_on_disk(id));
        anyhow::ensure!(
            plugins
                .iter()
                .any(|p| p.manifest.id == id && p.approved_local_exec == approval)
        );
    }

    window.click("import-follow-up", cx)?;
    window.update(cx, |w, cx| {
        settle(w, cx);
        w.scroll(
            INSTALLED_SCROLL_ID,
            gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-1500.))),
            cx,
        );
        Ok(())
    })?;
    for id in ["demo-http-asr", "batch-local", "batch-network"] {
        window.click(format!("plugin-select-{id}"), cx)?;
    }
    window.click("uninstall-selected", cx)?;
    window.check(cx, |w| {
        anyhow::ensure!(
            w.find("uninstall-batch-confirm").visible(),
            "批量卸载确认应显示"
        );
        Ok(())
    })?;
    window.save("uninstall-batch-review", cx)?;
    window.click("uninstall-batch-confirm", cx)?;
    anyhow::ensure!(
        !["demo-http-asr", "batch-local", "batch-network"]
            .into_iter()
            .any(exists_on_disk)
    );
    anyhow::ensure!(cx.read_entity(hub, |h, _| {
        h.plugins.iter().all(|p| p.builtin)
            && h.snapshot_settings.channel == "system-speech"
            && h.snapshot_settings
                .provider_config("demo-http-asr")
                .is_empty()
    }));
    Ok(())
}

async fn capture_overlays(cx: &mut AsyncApp) -> anyhow::Result<()> {
    use crate::controller::{
        FinalizedRow, FinalizedState, HoverTarget, HudKind, HudModel, PickModel, Row, RowState,
    };

    let sample_wave = [
        0.04, 0.06, 0.14, 0.28, 0.52, 0.78, 0.44, 0.19, 0.08, 0.24, 0.62, 0.88, 0.71, 0.35, 0.16,
        0.05, 0.18, 0.49, 0.82, 0.64, 0.31, 0.15, 0.42, 0.76, 0.58, 0.29, 0.11, 0.38, 0.67, 0.51,
        0.22, 0.09,
    ];

    let mk = |id: &str,
              short: &str,
              icon: &str,
              state: RowState,
              draft: &str,
              text: &str,
              ms: Option<u64>| Row {
        provider_id: id.into(),
        provider_name: short.into(),
        provider_short: short.into(),
        provider_icon: icon.into(),
        requires_login: false,
        diff_segs: if state == RowState::Final && !draft.is_empty() && draft != text {
            oddly_core::util::diff_segments(draft, text)
        } else {
            Vec::new()
        },
        text: text.into(),
        state,
        ms,
    };

    let listening = |id, short, icon, text| mk(id, short, icon, RowState::Listen, "", text, None);
    let sample_rows = || {
        vec![
            mk(
                "openai-whisper",
                "Whisper",
                "cloud",
                RowState::Final,
                "你好呀看看效果如何",
                "你好呀，看看效果如何。",
                Some(370),
            ),
            mk(
                "groq-whisper",
                "Groq",
                "bolt",
                RowState::Final,
                "",
                "你好呀，看看效果如何。",
                Some(290),
            ),
            mk(
                "siliconflow",
                "硅基流动",
                "sparkles",
                RowState::Final,
                "",
                "你好呀，看看效果如何",
                Some(230),
            ),
            mk(
                "local-whisper",
                "本地 HTTP",
                "cpu",
                RowState::Final,
                "",
                "你好呀看看效果如何",
                Some(210),
            ),
            mk(
                "wyoming-local",
                "Wyoming",
                "world",
                RowState::Final,
                "",
                "你好呀，看看效果如何？",
                Some(180),
            ),
            mk(
                "custom-ws",
                "自定义 WS",
                "puzzle",
                RowState::Error,
                "",
                "未配置「API Key」",
                None,
            ),
        ]
    };

    let (pick_tx, mut pick_rx) = mpsc::unbounded_channel();
    let hub = cx.update(|cx| {
        ui::apply_theme("light", ThemeFamily::Forest, 100, 13, "misans", cx);
        let plugins = builtin_plugins();
        let settings = Settings {
            theme: "light".into(),
            theme_family: ThemeFamily::Forest,
            ..Default::default()
        };
        cx.new(|_| {
            let mut h = AppHub::new(
                Arc::new(RwLock::new(settings)),
                Arc::new(AtomicU64::new(0)),
                plugins,
                Arc::default(),
                pick_tx,
                mpsc::unbounded_channel().0,
                None,
                Arc::default(),
                HashSet::new(),
            );
            h.level = 0.62;
            h.level_history.seed(&sample_wave);
            h.pick = PickModel {
                visible: true,
                expanded: true,
                recording: false,
                sel: 4,
                rows: sample_rows(),
                finalized: Some(FinalizedRow {
                    state: FinalizedState::Ready,
                    text: "你好呀，看看效果如何？".into(),
                    note: "综合 5 路插件候选语义与标点，已优选最自然表达".into(),
                    ms: Some(310),
                    source_provider: None,
                }),
                sel_final: true,
                ..Default::default()
            };
            h
        })
    });

    let (lw, lh) = cx.read_entity(&hub, |h, _| pick::PickView::estimate_logical_size(&h.pick));
    let pick_win: AnyWindowHandle = cx
        .update(|cx| {
            let state = hub.clone();
            cx.open_window(overlay(lw, lh, cx), move |w, cx| {
                cx.new(|cx| pick::PickView::new_preview(state, w, cx))
            })
        })
        .await?
        .into();
    resize(pick_win, lw, lh, cx).await?;
    cx.background_executor()
        .timer(Duration::from_millis(450))
        .await;
    pick_win.update(cx, |_, w, cx| save_transparent("pick-light", w, cx))??;

    cx.update(|cx| {
        hub.update(cx, |h, cx| {
            h.pick.can_retry_llm = true;
            h.pick.session = 17;
            h.pick.sel_final = false;
            h.pick.finalized = Some(FinalizedRow {
                state: FinalizedState::Failed,
                text: "模型不存在（HTTP 400），请在智能定稿中重新获取并保存模型".into(),
                note: String::new(),
                ms: None,
                source_provider: None,
            });
            cx.notify();
        })
    });
    pick_win.update(cx, |_, w, cx| {
        save_transparent("pick-retry", w, cx)?;
        anyhow::ensure!(w.find("pick-retry-llm").visible());
        w.click("pick-retry-llm", cx);
        Ok::<_, anyhow::Error>(())
    })??;
    anyhow::ensure!(matches!(
        pick_rx.try_recv(),
        Ok(crate::controller::Msg::PickRetryLlm(17))
    ));

    cx.update(|cx| {
        hub.update(cx, |h, cx| {
            h.pick.can_retry_llm = false;
            h.snapshot_settings.jev.mode = oddly_core::jev::JevMode::Edit;
            h.pick.finalized = None;
            h.pick.sel_final = false;
            cx.notify();
        })
    });
    let (ew, eh) = cx.read_entity(&hub, |h, _| pick::PickView::estimate_logical_size(&h.pick));
    resize(pick_win, ew, eh, cx).await?;
    pick_win.update(cx, |_, w, cx| {
        save_transparent("pick-edit", w, cx)?;
        anyhow::ensure!(w.find("pick-copy-candidates").visible());
        Ok::<_, anyhow::Error>(())
    })??;

    // 录音态候选浮窗
    cx.update(|cx| {
        hub.update(cx, |h, cx| {
            h.snapshot_settings.jev.mode = oddly_core::jev::JevMode::Off;
            h.pick.recording = true;
            h.pick.hover_release = false;
            h.pick.hovered = None;
            h.pick.finalized = None;
            h.pick.sel_final = false;
            h.pick.sel = 0;
            h.pick.rows = vec![
                listening(
                    "openai-whisper",
                    "Whisper",
                    "cloud",
                    "你好呀，正在测试全新的 Qoder 声纹",
                ),
                listening(
                    "wyoming-local",
                    "Wyoming",
                    "world",
                    "你好呀，正在测试全新 Qoder",
                ),
                mk(
                    "local-whisper",
                    "本地 HTTP",
                    "cpu",
                    RowState::Wait,
                    "",
                    "",
                    None,
                ),
            ];
            cx.notify();
        });
    });
    let (rw, rh) = cx.read_entity(&hub, |h, _| pick::PickView::estimate_logical_size(&h.pick));
    resize(pick_win, rw, rh, cx).await?;
    pick_win.update(cx, |_, w, cx| save_transparent("pick-recording", w, cx))??;

    // 按住悬停 · 松手即选模式
    cx.update(|cx| {
        hub.update(cx, |h, cx| {
            h.pick.recording = true;
            h.pick.hover_release = true;
            h.pick.hovered = Some(HoverTarget::Row(1));
            h.pick.hold_key_name = "右 Alt".into();
            h.pick.sel = 1;
            h.pick.rows = vec![
                listening(
                    "openai-whisper",
                    "Whisper",
                    "cloud",
                    "你好呀，拖动鼠标到最优候选",
                ),
                listening(
                    "wyoming-local",
                    "Wyoming",
                    "world",
                    "你好呀，拖动鼠标到最优候选，松手即上屏。",
                ),
                listening(
                    "local-whisper",
                    "本地 HTTP",
                    "cpu",
                    "你好呀拖动鼠标到最优候选松手上屏",
                ),
            ];
            cx.notify();
        });
    });
    let (hw, hh) = cx.read_entity(&hub, |h, _| pick::PickView::estimate_logical_size(&h.pick));
    resize(pick_win, hw, hh, cx).await?;
    pick_win.update(cx, |_, w, cx| save_transparent("pick-hover", w, cx))??;
    cx.update(|cx| {
        hub.update(cx, |h, _| {
            h.pick.hover_release = false;
            h.pick.hovered = None;
        });
    });

    // 深色完成态候选浮窗
    cx.update(|cx| {
        ui::apply_theme("dark", ThemeFamily::Forest, 100, 13, "misans", cx);
        hub.update(cx, |h, cx| {
            h.pick.recording = false;
            h.pick.rows = sample_rows();
            h.pick.sel = 4;
            cx.notify();
        });
    });
    let (dw, dh) = cx.read_entity(&hub, |h, _| pick::PickView::estimate_logical_size(&h.pick));
    resize(pick_win, dw, dh, cx).await?;
    pick_win.update(cx, |_, w, cx| save_transparent("pick-dark", w, cx))??;

    // 长多行候选回归场景
    cx.update(|cx| {
        ui::apply_theme("light", ThemeFamily::Forest, 100, 13, "misans", cx);
        hub.update(cx, |h, cx| {
            h.pick.recording = false;
            h.pick.expanded = true;
            h.pick.finalized = None;
            h.pick.sel_final = false;
            h.pick.sel = 1;
            h.pick.rows = vec![
                mk(
                    "openai-whisper",
                    "Whisper",
                    "cloud",
                    RowState::Final,
                    "",
                    "你好你好你好你好。你好你好，看看效果。",
                    Some(450),
                ),
                mk(
                    "wyoming-local",
                    "Wyoming",
                    "world",
                    RowState::Final,
                    "",
                    "你好。你好。你好，你好，你好。你好，你好，你好，看看效果。",
                    Some(920),
                ),
                mk(
                    "groq-whisper",
                    "Groq",
                    "bolt",
                    RowState::Final,
                    "",
                    "你好你好呀你好，你好，你好你好你好你好，看看效果",
                    Some(240),
                ),
                mk(
                    "siliconflow",
                    "硅基流动",
                    "sparkles",
                    RowState::Final,
                    "",
                    "你好明天晚上你好你好你你好你好你好看看效果",
                    Some(220),
                ),
                mk(
                    "local-whisper",
                    "本地 HTTP",
                    "cpu",
                    RowState::Final,
                    "",
                    "你好你好你好你这个",
                    Some(50),
                ),
                mk(
                    "deepgram",
                    "Deepgram",
                    "puzzle",
                    RowState::Final,
                    "",
                    "你好。明天晚上你好，你好，你好。你好，你好，你好，看看效果。",
                    Some(230),
                ),
                mk(
                    "custom-ws",
                    "自定义 WS",
                    "terminal",
                    RowState::Error,
                    "",
                    "未授权域名访问",
                    None,
                ),
            ];
            cx.notify();
        });
    });
    let (long_w, long_h) =
        cx.read_entity(&hub, |h, _| pick::PickView::estimate_logical_size(&h.pick));
    resize(pick_win, long_w, long_h, cx).await?;
    pick_win.update(cx, |_, w, cx| save_transparent("pick-long", w, cx))??;

    // 收起态实时声纹胶囊
    cx.update(|cx| {
        ui::apply_theme("light", ThemeFamily::Forest, 100, 13, "misans", cx);
        hub.update(cx, |h, cx| {
            h.pick.expanded = false;
            h.pick.recording = true;
            h.pick.rows = vec![
                listening(
                    "openai-whisper",
                    "Whisper",
                    "cloud",
                    "你好呀，录音时不会挡住输入框",
                ),
                listening("wyoming-local", "Wyoming", "world", ""),
            ];
            h.pick.sel = 0;
            cx.notify();
        });
    });
    let (cw, ch) = cx.read_entity(&hub, |h, _| pick::PickView::estimate_logical_size(&h.pick));
    resize(pick_win, cw, ch, cx).await?;
    pick_win.update(cx, |_, w, cx| save_transparent("pick-chip", w, cx))??;

    // 底部悬浮录音 HUD（浅色 & 深色）
    cx.update(|cx| {
        hub.update(cx, |h, cx| {
            h.hud = HudModel {
                kind: HudKind::Listen,
                provider_id: "openai-whisper".into(),
                provider_name: "Whisper".into(),
                provider_icon: "cloud".into(),
                text: "你好呀，看看全新的 Qoder 声纹效果。".into(),
            };
            cx.notify();
        });
    });
    let hud_win: AnyWindowHandle = cx
        .update(|cx| {
            let state = hub.clone();
            cx.open_window(overlay(hud::HUD_W, hud::HUD_H, cx), move |w, cx| {
                cx.new(|cx| hud::HudView::new_preview(state, w, cx))
            })
        })
        .await?
        .into();
    resize(hud_win, hud::HUD_W, hud::HUD_H, cx).await?;
    cx.background_executor()
        .timer(Duration::from_millis(250))
        .await;
    hud_win.update(cx, |_, w, cx| save_transparent("hud-listen", w, cx))??;

    cx.update(|cx| ui::apply_theme("dark", ThemeFamily::Forest, 100, 13, "misans", cx));
    hud_win.update(cx, |_, w, cx| save_transparent("hud-dark", w, cx))??;

    Ok(())
}

fn save_transparent(name: &str, w: &mut Window, cx: &mut App) -> anyhow::Result<()> {
    w.simulate_mouse_move(point(px(-1.), px(-1.)), cx);
    w.render_frame(cx);
    w.simulate_next_frame(cx);
    w.render_frame(cx);
    let image = w.render_to_image()?;
    anyhow::ensure!(
        image.width() > 0 && image.height() > 0,
        "浮窗 {name} 渲染出空尺寸图像"
    );
    let tl = image.get_pixel(0, 0).0;
    let br = image.get_pixel(image.width() - 1, image.height() - 1).0;
    anyhow::ensure!(
        tl[3] == 0 && br[3] <= 2,
        "浮窗 {name} 存在不透明底色（疑似白底回归）：top_left={tl:?}, bottom_right={br:?}"
    );
    let path = format!("target/screenshots/{name}.png");
    image.save(&path)?;
    println!("{path}");
    Ok(())
}

fn save(name: &str, w: &mut Window, cx: &mut App) -> anyhow::Result<()> {
    w.simulate_mouse_move(point(px(-1.), px(-1.)), cx);
    w.render_frame(cx);
    w.simulate_next_frame(cx);
    w.render_frame(cx);
    let image = w.render_to_image()?;
    let path = format!("target/screenshots/{name}.png");
    image.save(&path)?;
    println!("{path}");
    Ok(())
}
