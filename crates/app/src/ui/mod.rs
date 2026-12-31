//! GPUI Kit 共享状态总线、主题管理与通用视觉组件
pub mod hud;
pub mod motion;
pub mod pick;
pub mod settings;
pub mod waveform;

use crate::controller::{CompareModel, HudModel, Msg, PickModel, UiEvent};
use crate::hotkey::Shared as HotShared;
use crate::settings::{Settings, ThemeFamily};
use crate::tray::{TrayAction, TrayHandle};
use crate::updater::{self, UpdateState};
use crate::{activity::SentActivity, history::HistorySnapshot};
use gpui_kit::{
    App, Context, EventEmitter, Hsla, IntoElement, ParentElement as _, Styled as _, Window, div,
    px, svg,
};
use oddly_core::jev::{self, JevConfig};
use oddly_core::llm::{self, CandidateInput, LlmConfig};
use oddly_core::plugin::{self, InstalledPlugin, PendingPluginImport, PluginIndex};
use oddly_platform as pf;
use qoder_design_gpui::{QTheme, icon, try_icon};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubChanged {
    Timing,
    Settings,
    Plugins,
    Level,
    Hud,
    Pick,
    Compare,
    History,
    Microphones,
    Update,
    TestStatus,
    Recorded,
}

#[derive(Clone, Debug)]
pub enum AsyncStatus {
    Idle,
    Busy,
    Ok(String),
    Err(String),
}

#[derive(Clone, Debug, Default)]
pub enum ImportStatus {
    #[default]
    Idle,
    Busy,
    Ok(String, Option<ImportDestination>),
    Err(String),
}

#[derive(Clone, Debug)]
pub enum ImportDestination {
    Installed(Option<String>),
    Source(String),
}

pub struct AppHub {
    pub settings: Arc<RwLock<Settings>>,
    pub settings_rev: Arc<AtomicU64>,
    last_settings_rev: u64,
    pub save_error: Option<&'static str>,
    pending_font: Option<String>,
    pub plugins: Vec<InstalledPlugin>,
    pub hk: Arc<HotShared>,
    pub tx: UnboundedSender<Msg>,
    pub ui_tx: UnboundedSender<UiEvent>,
    pub tray: Option<TrayHandle>,
    pub last_multi_candidates: Arc<RwLock<Vec<CandidateInput>>>,

    pub snapshot_settings: Settings,
    pub autostart_status: Result<bool, String>,
    pub shortcuts_status: pf::ShortcutsStatus,
    pub paused: bool,
    pub hooks_ready: bool,
    pub timing: crate::timing::Statistics,
    pub draft_active: bool,
    checking_restart: bool,
    pub draft_nonempty: bool,
    pub draft_recovery: Vec<String>,
    pub level: f32,
    pub level_history: waveform::LevelHistory,
    pub hud: HudModel,
    pub pick: PickModel,
    pub compare: CompareModel,
    pub history: HistorySnapshot,
    pub sent_activity: SentActivity,
    pub microphones: Vec<String>,
    pub meter_error: Option<String>,
    pub update_state: UpdateState,

    pub recording_mode: Option<bool>, // Some(true)=hold, Some(false)=tap
    pub recording_session: u64,
    pub llm_test: AsyncStatus,
    llm_test_id: u64,
    pub jev_test: AsyncStatus,
    jev_test_id: u64,
    pub plugin_tests: BTreeMap<String, AsyncStatus>,
    plugin_test_ids: BTreeMap<String, u64>,
    pub plugin_import_status: ImportStatus,
    pub pending_import: Option<PendingPluginImport>,
    pub pending_import_queue: VecDeque<PendingPluginImport>,
    pub plugin_indices: BTreeMap<String, Result<PluginIndex, String>>,
    plugin_index_loading_urls: HashSet<String>,
    pub font_downloads: BTreeMap<String, crate::fonts::FontDownloadState>,
    system_fonts: HashSet<String>,
    downloaded_fonts: HashSet<&'static str>,
    pub notice_seq: u64,
    pub notice_msg: Option<String>,
    pub anim_start: Instant,
}

impl EventEmitter<HubChanged> for AppHub {}

impl AppHub {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        settings: Arc<RwLock<Settings>>,
        settings_rev: Arc<AtomicU64>,
        plugins: Vec<InstalledPlugin>,
        hk: Arc<HotShared>,
        tx: UnboundedSender<Msg>,
        ui_tx: UnboundedSender<UiEvent>,
        tray: Option<TrayHandle>,
        last_multi_candidates: Arc<RwLock<Vec<CandidateInput>>>,
        system_fonts: HashSet<String>,
    ) -> Self {
        let snapshot_settings = settings.read().unwrap_or_else(|e| e.into_inner()).clone();
        let last_settings_rev = settings_rev.load(Ordering::Acquire);
        let downloaded_fonts = crate::fonts::FONT_PACKS
            .iter()
            .filter(|p| crate::fonts::is_pack_downloaded(p.id))
            .map(|p| p.id)
            .collect();
        Self {
            settings,
            settings_rev,
            last_settings_rev,
            save_error: None,
            pending_font: None,
            plugins,
            hk,
            tx,
            ui_tx,
            tray,
            last_multi_candidates,
            autostart_status: Ok(snapshot_settings.autostart),
            shortcuts_status: pf::shortcuts_status(),
            snapshot_settings,
            paused: false,
            hooks_ready: true,
            timing: Default::default(),
            draft_active: false,
            checking_restart: false,
            draft_nonempty: false,
            draft_recovery: Vec::new(),
            level: 0.0,
            level_history: waveform::LevelHistory::new(),
            hud: HudModel::default(),
            pick: PickModel::default(),
            compare: CompareModel::default(),
            history: HistorySnapshot::default(),
            sent_activity: SentActivity::default(),
            microphones: Vec::new(),
            meter_error: None,
            update_state: updater::status(),
            recording_mode: None,
            recording_session: 0,
            llm_test: AsyncStatus::Idle,
            llm_test_id: 0,
            jev_test: AsyncStatus::Idle,
            jev_test_id: 0,
            plugin_tests: BTreeMap::new(),
            plugin_test_ids: BTreeMap::new(),
            plugin_import_status: ImportStatus::Idle,
            pending_import: None,
            pending_import_queue: VecDeque::new(),
            plugin_indices: BTreeMap::new(),
            plugin_index_loading_urls: HashSet::new(),
            font_downloads: BTreeMap::new(),
            system_fonts,
            downloaded_fonts,
            notice_seq: 0,
            notice_msg: None,
            anim_start: Instant::now(),
        }
    }

    pub fn is_index_loading(&self) -> bool {
        !self.plugin_index_loading_urls.is_empty()
    }

    /// 零磁盘/零字库枚举查询字体包状态：`(本地已下载, 操作系统已安装)`
    pub fn font_pack_status(&self, id: &str) -> (bool, bool) {
        let downloaded = self.downloaded_fonts.contains(id);
        let system_installed = crate::fonts::find_pack(id).is_some_and(|p| {
            self.system_fonts
                .contains(&p.family_name.to_ascii_lowercase())
        });
        (downloaded, system_installed)
    }

    pub fn is_font_pack_available(&self, id: &str) -> bool {
        if id == "system" {
            return true;
        }
        let (dl, sys) = self.font_pack_status(id);
        dl || sys
    }

    fn emit_notice(&mut self, msg: String) {
        self.notice_seq = self.notice_seq.wrapping_add(1);
        self.notice_msg = Some(msg);
    }

    pub fn refresh_autostart(&mut self) {
        self.autostart_status = pf::autostart_status();
    }

    pub fn refresh_shortcuts(&mut self) {
        self.shortcuts_status = pf::shortcuts_status();
    }

    pub fn change_desktop_shortcut(&mut self, enable: bool, cx: &mut Context<Self>) {
        let result = pf::set_desktop_shortcut(enable);
        self.refresh_shortcuts();
        match result {
            Ok(()) => {
                let msg = if enable {
                    "已创建桌面快捷方式"
                } else {
                    "已移除桌面快捷方式"
                };
                self.emit_notice(msg.into());
            }
            Err(e) => self.emit_notice(e),
        }
        cx.emit(HubChanged::Settings);
        cx.notify();
    }

    pub fn change_start_menu_shortcut(&mut self, enable: bool, cx: &mut Context<Self>) {
        let result = pf::set_start_menu_shortcut(enable);
        self.refresh_shortcuts();
        match result {
            Ok(()) => {
                let msg = if enable {
                    "已添加到开始菜单，按 Win 键搜索 OddlyVoice 即可打开"
                } else {
                    "已从开始菜单移除"
                };
                self.emit_notice(msg.into());
            }
            Err(e) => self.emit_notice(e),
        }
        cx.emit(HubChanged::Settings);
        cx.notify();
    }

    pub fn pin_to_start_menu(&mut self, cx: &mut Context<Self>) {
        let result = pf::reveal_start_menu_shortcut();
        self.refresh_shortcuts();
        match result {
            Ok(()) => self.emit_notice(
                "已在资源管理器选中开始菜单快捷方式：右键 OddlyVoice →「固定到“开始”屏幕」即可完成固定"
                    .into(),
            ),
            Err(e) => self.emit_notice(e),
        }
        cx.emit(HubChanged::Settings);
        cx.notify();
    }

    pub fn change_autostart(&mut self, enable: bool, cx: &mut Context<Self>) {
        // 开关根据实时的系统状态触发，注册表与保存的偏好不一致时也能开、关。
        let result = pf::set_autostart_checked(enable);
        self.refresh_autostart();
        match result {
            Ok(()) => self.update_settings(cx, |s| s.autostart = enable),
            Err(e) => {
                self.emit_notice(e);
                cx.emit(HubChanged::Settings);
                cx.notify();
            }
        }
    }

    pub fn update_settings(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Settings)) {
        let old_channel = self.snapshot_settings.channel.clone();
        let old_auto_sort = self.snapshot_settings.auto_sort_channels;
        let old_hold_key = self.snapshot_settings.hold_key.clone();
        let old_hold_combo = self.snapshot_settings.hold_combo.clone();
        let old_tap = self.snapshot_settings.tap_shortcut.clone();
        let old_mic = self.snapshot_settings.mic.clone();
        let old_theme = self.snapshot_settings.theme.clone();
        let old_family = self.snapshot_settings.theme_family;
        let old_ui_scale = self.snapshot_settings.ui_scale;
        let old_font_size = self.snapshot_settings.font_size;
        let old_font_family = self.snapshot_settings.font_family.clone();
        let old_hist_limit = self.snapshot_settings.history_limit;
        let old_auto_check = self.snapshot_settings.auto_check_update;
        let old_auto_download = self.snapshot_settings.auto_download_update;

        let (next, rev) = {
            let mut g = self.settings.write().unwrap_or_else(|e| e.into_inner());
            f(&mut g);
            g.sanitize_with_plugins(&self.plugins);
            let rev = self.settings_rev.fetch_add(1, Ordering::AcqRel) + 1;
            g.save(rev, &self.ui_tx);
            (g.clone(), rev)
        };
        self.last_settings_rev = rev;
        let readiness_changed = self.snapshot_settings.multi != next.multi
            || self.snapshot_settings.plugin_configs != next.plugin_configs;
        let llm_changed = self.snapshot_settings.llm.base_url != next.llm.base_url
            || self.snapshot_settings.llm.api_key != next.llm.api_key
            || self.snapshot_settings.llm.model != next.llm.model
            || self.snapshot_settings.llm.system_prompt != next.llm.system_prompt
            || self.snapshot_settings.llm.timeout_ms != next.llm.timeout_ms;
        let jev_changed = self.snapshot_settings.jev.mode != next.jev.mode
            || self.snapshot_settings.jev.editors != next.jev.editors
            || (next.jev.mode == jev::JevMode::Edit
                && self.snapshot_settings.plugin_configs != next.plugin_configs)
            || self.snapshot_settings.jev.endpoint != next.jev.endpoint
            || self.snapshot_settings.jev.key != next.jev.key
            || self.snapshot_settings.jev.model != next.jev.model
            || self.snapshot_settings.jev.pool != next.jev.pool;
        self.snapshot_settings = next.clone();

        if llm_changed {
            self.llm_test_id = self.llm_test_id.wrapping_add(1);
            self.llm_test = AsyncStatus::Idle;
        }
        if jev_changed {
            self.jev_test_id = self.jev_test_id.wrapping_add(1);
            self.jev_test = AsyncStatus::Idle;
        }
        if llm_changed || jev_changed {
            cx.emit(HubChanged::TestStatus);
        }

        let _ = self.tx.send(Msg::SettingsUpdated {
            rev,
            settings: Box::new(next.clone()),
        });
        if readiness_changed
            || next.channel != old_channel
            || next.auto_sort_channels != old_auto_sort
            || next.hold_key != old_hold_key
            || next.hold_combo != old_hold_combo
            || next.tap_shortcut != old_tap
        {
            self.refresh_tray();
        }

        if next.mic != old_mic {
            let _ = self.tx.send(Msg::RefreshMeter);
        }
        if next.history_limit != old_hist_limit {
            let _ = self.tx.send(Msg::HistoryLimitChanged);
        }
        if next.font_family != old_font_family
            && next.font_family != "system"
            && self.downloaded_fonts.contains(next.font_family.as_str())
            && !crate::fonts::is_pack_loaded(&next.font_family)
        {
            // 若该已下载字体的后台预热尚未到达，改由后台线程异步读取，避免在 UI 线程同步读盘卡顿
            let fid = next.font_family.clone();
            let ui_tx = self.ui_tx.clone();
            tokio::spawn(async move {
                let fid_read = fid.clone();
                if let Ok(Some(blobs)) =
                    tokio::task::spawn_blocking(move || crate::fonts::read_pack_blobs(&fid_read))
                        .await
                {
                    let _ = ui_tx.send(UiEvent::FontPacksReady(vec![(fid, blobs)]));
                }
            });
        }
        if next.theme != old_theme
            || next.theme_family != old_family
            || next.ui_scale != old_ui_scale
            || next.font_size != old_font_size
            || next.font_family != old_font_family
        {
            apply_theme(
                &next.theme,
                next.theme_family,
                next.ui_scale,
                next.font_size,
                &next.font_family,
                cx,
            );
        }

        if !old_auto_download
            && next.auto_download_update
            && matches!(self.update_state, UpdateState::Available(_))
        {
            self.download_available_update();
        } else if !old_auto_check
            && next.auto_check_update
            && matches!(self.update_state, UpdateState::Idle | UpdateState::Error(_))
        {
            self.check_for_updates(false);
        }

        cx.emit(HubChanged::Settings);
        cx.notify();
    }

    fn sync_plugins(&mut self, cx: &mut Context<Self>) {
        crate::settings::register_secret_plugin_keys(&self.plugins);
        let _ = self.tx.send(Msg::PluginsUpdated(self.plugins.clone()));
        let needs_sanitize = {
            let cur = self.settings.read().unwrap_or_else(|e| e.into_inner());
            let mut check = cur.clone();
            check.sanitize_with_plugins(&self.plugins);
            check.channel != cur.channel || check.multi != cur.multi
        };
        if needs_sanitize {
            self.update_settings(cx, |_| {});
        } else {
            self.refresh_tray();
        }
    }

    fn add_installed_plugins(&mut self, installed: Vec<InstalledPlugin>, cx: &mut Context<Self>) {
        if installed.is_empty() {
            return;
        }
        for plugin in installed {
            self.plugins.retain(|p| p.manifest.id != plugin.manifest.id);
            self.invalidate_plugin_test(&plugin.manifest.id);
            self.plugins.push(plugin);
        }
        self.plugins.sort_by(|a, b| {
            b.builtin.cmp(&a.builtin).then_with(|| {
                if a.builtin && b.builtin {
                    std::cmp::Ordering::Equal
                } else {
                    (a.installed_at, &a.manifest.id).cmp(&(b.installed_at, &b.manifest.id))
                }
            })
        });
        self.sync_plugins(cx);
    }

    pub fn pending_import_count(&self) -> usize {
        self.pending_import_queue.len() + usize::from(self.pending_import.is_some())
    }

    pub fn import_blocked(&self) -> bool {
        matches!(self.plugin_import_status, ImportStatus::Busy) || self.pending_import.is_some()
    }

    pub fn import_plugin_from_file(&mut self, cx: &mut Context<Self>) {
        if self.import_blocked() {
            return;
        }
        let ui_tx = self.ui_tx.clone();
        self.plugin_import_status = ImportStatus::Busy;
        cx.emit(HubChanged::Plugins);
        cx.notify();
        tokio::task::spawn_blocking(move || {
            let paths = pf::pick_plugin_files();
            if paths.is_empty() {
                let _ = ui_tx.send(UiEvent::PluginPreviewReady(Err(String::new())));
                return;
            }
            let res = plugin::import_local_paths(&paths);
            let _ = ui_tx.send(UiEvent::LocalBatchImportFinished(res));
        });
    }

    /// 导入拖入的本地清单、文件夹、ZIP 压缩包或 index.json 插件源。
    pub fn import_local_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() || self.import_blocked() {
            return;
        }
        let ui_tx = self.ui_tx.clone();
        self.plugin_import_status = ImportStatus::Busy;
        cx.emit(HubChanged::Plugins);
        cx.notify();
        tokio::task::spawn_blocking(move || {
            let res = plugin::import_local_paths(&paths);
            let _ = ui_tx.send(UiEvent::LocalBatchImportFinished(res));
        });
    }

    pub fn open_plugins_dir(&self) {
        pf::open_folder(&plugin::plugins_dir());
    }

    pub fn rescan_plugins_dir(&mut self, cx: &mut Context<Self>) {
        if self.import_blocked() {
            return;
        }
        let before = self.plugins.len();
        self.plugin_import_status = ImportStatus::Busy;
        cx.emit(HubChanged::Plugins);
        cx.notify();
        let ui_tx = self.ui_tx.clone();
        tokio::task::spawn_blocking(move || {
            let loaded = plugin::load_all_plugins();
            let after = loaded.len();
            let msg = if after == before {
                format!("已完成插件目录扫描，共加载 {after} 个可用渠道")
            } else {
                format!(
                    "已完成插件目录扫描，已加载 {after} 个渠道（变更 {:+}）",
                    after as isize - before as isize
                )
            };
            let _ = ui_tx.send(UiEvent::PluginsChanged {
                plugins: loaded,
                status_msg: msg,
            });
        });
    }

    /// 智能导入：自动识别单个 `.ovp.json` 插件或 `index.json` 插件源目录
    pub fn import_smart_url(&mut self, url: String, cx: &mut Context<Self>) {
        if self.import_blocked() {
            return;
        }
        let trimmed = url.trim().to_string();
        if trimmed.is_empty() {
            self.plugin_import_status =
                ImportStatus::Err("请输入插件清单 (.ovp.json) 或插件源 (index.json) 地址".into());
            cx.emit(HubChanged::Plugins);
            cx.notify();
            return;
        }
        self.plugin_import_status = ImportStatus::Busy;
        cx.emit(HubChanged::Plugins);
        cx.notify();
        let ui_tx = self.ui_tx.clone();
        tokio::spawn(async move {
            match plugin::fetch_smart_url(&trimmed).await {
                Ok(plugin::SmartUrlPayload::Single(pending)) => {
                    let _ = ui_tx.send(UiEvent::PluginPreviewReady(Ok(pending)));
                }
                Ok(plugin::SmartUrlPayload::Index(idx)) => {
                    let _ = ui_tx.send(UiEvent::PluginIndexLoaded {
                        url: trimmed,
                        res: Ok(idx),
                        from_import: true,
                    });
                }
                Err(e) => {
                    let _ = ui_tx.send(UiEvent::PluginPreviewReady(Err(format!("{e:#}"))));
                }
            }
        });
    }

    pub fn preview_plugin_endpoint(&mut self, url: &str, cx: &mut Context<Self>) {
        if self.import_blocked() {
            return;
        }
        let preview = plugin::preview_compatible_endpoint(url)
            .map(Box::new)
            .map_err(|e| e.to_string());
        self.apply_ui_event(UiEvent::PluginPreviewReady(preview), cx);
    }

    pub fn import_plugin_from_index(
        &mut self,
        entry: plugin::PluginIndexEntry,
        cx: &mut Context<Self>,
    ) {
        if self.import_blocked() {
            return;
        }
        self.plugin_import_status = ImportStatus::Busy;
        cx.emit(HubChanged::Plugins);
        cx.notify();
        let ui_tx = self.ui_tx.clone();
        tokio::spawn(async move {
            let res = plugin::preview_index_entry(&entry)
                .await
                .map(Box::new)
                .map_err(|e| format!("{e:#}"));
            let _ = ui_tx.send(UiEvent::PluginPreviewReady(res));
        });
    }

    pub fn install_plugins_batch(
        &mut self,
        entries: Vec<plugin::PluginIndexEntry>,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() || self.import_blocked() {
            return;
        }
        self.plugin_import_status = ImportStatus::Busy;
        cx.emit(HubChanged::Plugins);
        cx.notify();
        let ui_tx = self.ui_tx.clone();
        tokio::spawn(async move {
            let (installed, errors) = plugin::install_from_index_entries(entries).await;
            let _ = ui_tx.send(UiEvent::BatchPluginInstallFinished { installed, errors });
        });
    }

    pub fn confirm_pending_import(&mut self, approved_local_exec: bool, cx: &mut Context<Self>) {
        if matches!(self.plugin_import_status, ImportStatus::Busy) {
            return;
        }
        let Some(pending) = self.pending_import.clone() else {
            return;
        };
        self.plugin_import_status = ImportStatus::Busy;
        cx.emit(HubChanged::Plugins);
        cx.notify();
        let tx = self.ui_tx.clone();
        tokio::task::spawn_blocking(move || {
            let result = plugin::install_plugin(&pending, approved_local_exec)
                .map(Box::new)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(UiEvent::PluginInstallFinished(result));
        });
    }

    pub fn confirm_pending_import_batch(
        &mut self,
        approved_local_exec: bool,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.plugin_import_status, ImportStatus::Busy) || self.pending_import.is_none()
        {
            return;
        }
        let mut pending = Vec::with_capacity(self.pending_import_count());
        if let Some(first) = self.pending_import.take() {
            pending.push(first);
        }
        pending.extend(self.pending_import_queue.drain(..));
        self.plugin_import_status = ImportStatus::Busy;
        cx.emit(HubChanged::Plugins);
        cx.notify();
        let tx = self.ui_tx.clone();
        tokio::task::spawn_blocking(move || {
            let mut installed = Vec::new();
            let mut failed = Vec::new();
            for item in pending {
                let approved = approved_local_exec && item.manifest.transport.requires_local_exec();
                match plugin::install_plugin(&item, approved) {
                    Ok(plugin) => installed.push(plugin),
                    Err(error) => {
                        let message = format!("{}：{error:#}", item.manifest.name);
                        failed.push((item, message));
                    }
                }
            }
            let _ = tx.send(UiEvent::PluginBatchInstallFinished { installed, failed });
        });
    }

    fn finish_pending_install(
        &mut self,
        result: Result<Box<InstalledPlugin>, String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(installed) => {
                let installed = *installed;
                self.pending_import = self.pending_import_queue.pop_front();
                self.plugin_import_status = ImportStatus::Ok(
                    format!(
                        "已安装插件「{}」v{}",
                        installed.manifest.name, installed.manifest.version
                    ),
                    Some(ImportDestination::Installed(Some(
                        installed.manifest.id.clone(),
                    ))),
                );
                self.add_installed_plugins(vec![installed], cx);
                cx.emit(HubChanged::Plugins);
                cx.notify();
            }
            Err(e) => {
                self.plugin_import_status = ImportStatus::Err(format!("{e:#}"));
                cx.emit(HubChanged::Plugins);
                cx.notify();
            }
        }
    }

    pub fn cancel_pending_import(&mut self, cx: &mut Context<Self>) {
        if matches!(self.plugin_import_status, ImportStatus::Busy) {
            return;
        }
        self.pending_import = self.pending_import_queue.pop_front();
        if !matches!(self.plugin_import_status, ImportStatus::Ok(_, Some(_))) {
            self.plugin_import_status = ImportStatus::Idle;
        }
        cx.emit(HubChanged::Plugins);
        cx.notify();
    }

    pub fn cancel_pending_import_batch(&mut self, cx: &mut Context<Self>) {
        if matches!(self.plugin_import_status, ImportStatus::Busy) {
            return;
        }
        self.pending_import = None;
        self.pending_import_queue.clear();
        self.plugin_import_status = ImportStatus::Idle;
        cx.emit(HubChanged::Plugins);
        cx.notify();
    }

    pub fn uninstall_plugin(&mut self, id: &str, cx: &mut Context<Self>) -> Result<(), String> {
        if matches!(self.plugin_import_status, ImportStatus::Busy) {
            return Err("请等当前的插件操作完成后再卸载".into());
        }
        match plugin::uninstall_plugin(id) {
            Ok(()) => {
                self.plugins.retain(|p| p.manifest.id != id);
                self.invalidate_plugin_test(id);
                let id_owned = id.to_string();
                self.update_settings(cx, move |s| {
                    s.plugin_configs.remove(&id_owned);
                    s.pick_counts.remove(&id_owned);
                    if s.last_pick.as_ref() == Some(&id_owned) {
                        s.last_pick = None;
                    }
                });
                self.sync_plugins(cx);
                cx.emit(HubChanged::Plugins);
                cx.notify();
                Ok(())
            }
            Err(e) => Err(format!("{e:#}")),
        }
    }

    #[allow(dead_code)]
    pub fn add_and_fetch_plugin_source(&mut self, url: String, cx: &mut Context<Self>) {
        let trimmed = url.trim().to_string();
        if let Err(e) = plugin::validate_fetch_url(&trimmed) {
            self.plugin_import_status = ImportStatus::Err(format!("{e:#}"));
            cx.emit(HubChanged::Plugins);
            cx.notify();
            return;
        }
        let u_add = trimmed.clone();
        self.update_settings(cx, move |s| {
            if !s.plugin_sources.contains(&u_add) {
                s.plugin_sources.push(u_add);
            }
        });
        self.fetch_plugin_source(trimmed, cx);
    }

    pub fn remove_plugin_source(&mut self, url: &str, cx: &mut Context<Self>) {
        let target = url.to_string();
        self.plugin_indices.remove(&target);
        self.plugin_index_loading_urls.remove(&target);
        self.update_settings(cx, move |s| {
            s.plugin_sources.retain(|x| x != &target);
        });
        cx.emit(HubChanged::Plugins);
        cx.notify();
    }

    pub fn fetch_plugin_source(&mut self, url: String, cx: &mut Context<Self>) {
        if !self.plugin_index_loading_urls.insert(url.clone()) {
            return;
        }
        cx.emit(HubChanged::Plugins);
        cx.notify();
        self.spawn_plugin_fetch(url);
    }

    fn spawn_plugin_fetch(&self, url: String) {
        let ui_tx = self.ui_tx.clone();
        tokio::spawn(async move {
            let res = plugin::fetch_index(&url)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = ui_tx.send(UiEvent::PluginIndexLoaded {
                url,
                res,
                from_import: false,
            });
        });
    }

    pub fn refresh_all_plugin_sources(&mut self, cx: &mut Context<Self>) {
        let mut started = false;
        for url in &self.snapshot_settings.plugin_sources {
            if self.plugin_index_loading_urls.insert(url.clone()) {
                self.spawn_plugin_fetch(url.clone());
                started = true;
            }
        }
        if started {
            cx.emit(HubChanged::Plugins);
            cx.notify();
        }
    }

    pub fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if self.hk.unavailable.load(Ordering::Acquire) {
            return;
        }
        self.paused = !self.paused;
        self.hk.paused.store(self.paused, Ordering::Release);
        if self.paused {
            let _ = self.tx.send(Msg::Pause);
        } else {
            let _ = self.tx.send(Msg::Unpause);
        }
        self.refresh_tray();
        cx.emit(HubChanged::Settings);
        cx.notify();
    }

    fn refresh_tray(&self) {
        if let Some(tray) = &self.tray {
            tray.refresh(
                self.snapshot_settings.clone(),
                self.plugins.clone(),
                self.paused,
                self.update_state.tray_menu(),
            );
        }
    }

    pub fn check_for_updates(&self, manual: bool) {
        let s = &self.snapshot_settings;
        let endpoint = updater::effective_endpoint();
        let auto_dl = s.auto_download_update;
        let ui_tx = self.ui_tx.clone();
        updater::check(endpoint, manual, auto_dl, move |st| {
            let _ = ui_tx.send(UiEvent::UpdateStatus(st));
        });
    }

    pub fn download_available_update(&self) {
        if let UpdateState::Available(info) = &self.update_state {
            let ui_tx = self.ui_tx.clone();
            updater::download(info.clone(), move |st| {
                let _ = ui_tx.send(UiEvent::UpdateStatus(st));
            });
        }
    }

    pub fn apply_update_and_restart(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Ready { info, file } = self.update_state.clone() else {
            return;
        };
        if self.checking_restart {
            return;
        }
        if self.draft_nonempty || !self.draft_recovery.is_empty() {
            self.emit_notice("重启会清空草稿，请先取回、保存并清空文字".into());
            cx.emit(HubChanged::Settings);
            return;
        }
        self.checking_restart = true;
        let rev = self.settings_rev.load(Ordering::Acquire);
        let tx = self.tx.clone();
        let ui_tx = self.ui_tx.clone();
        tokio::spawn(async move {
            let result =
                tokio::task::spawn_blocking(move || updater::prepare_restart(&info, &file))
                    .await
                    .map_err(|_| "更新检查任务中断".to_string())
                    .and_then(|result| result.map_err(|e| format!("{e:#}")));
            if tx.send(Msg::CheckRestart { rev, result }).is_err() {
                let _ = ui_tx.send(UiEvent::RestartChecked {
                    rev,
                    result: Err("控制器已停止".into()),
                });
            }
        });
    }

    fn finish_restart(&mut self, rev: u64, result: Result<(), String>, cx: &mut Context<Self>) {
        self.checking_restart = false;
        let result = result.and_then(|_| {
            if self.draft_nonempty
                || !self.draft_recovery.is_empty()
                || rev != self.settings_rev.load(Ordering::Acquire)
            {
                return Err("设置或草稿已变化，请先保存再重试".to_string());
            }
            let UpdateState::Ready { info, file } = &self.update_state else {
                return Err("更新状态已改变，请重新检查".into());
            };
            updater::apply_ready_and_restart(info, file).map_err(|e| format!("{e:#}"))
        });
        if let Err(e) = result {
            let _ = self.tx.send(Msg::CancelRestart);
            crate::diagnostics::record(crate::diagnostics::Event::UpdateApplyFailed);
            self.emit_notice(format!("已取消更新重启，{e}"));
            cx.emit(HubChanged::Settings);
        } else {
            let _ = self.ui_tx.send(UiEvent::RequestRestartForUpdate);
        }
    }

    pub fn start_record_shortcut(&mut self, hold: bool, cx: &mut Context<Self>) {
        if self.recording_mode == Some(hold) {
            self.stop_record_shortcut(cx);
            return;
        }
        let sess = self.hk.start_record(hold);
        self.recording_session = sess;
        self.recording_mode = Some(hold);
        cx.emit(HubChanged::Recorded);
        cx.notify();
    }

    pub fn stop_record_shortcut(&mut self, cx: &mut Context<Self>) {
        self.hk.stop_record();
        self.recording_mode = None;
        cx.emit(HubChanged::Recorded);
        cx.notify();
    }

    pub fn run_llm_test(&mut self, cfg: LlmConfig, cx: &mut Context<Self>) {
        if matches!(self.llm_test, AsyncStatus::Busy) {
            return;
        }
        self.llm_test_id = self.llm_test_id.wrapping_add(1);
        let request_id = self.llm_test_id;
        self.llm_test = AsyncStatus::Busy;
        cx.emit(HubChanged::TestStatus);
        cx.notify();
        let ui_tx = self.ui_tx.clone();
        tokio::spawn(async move {
            let res = llm::test_connection(&cfg)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = ui_tx.send(UiEvent::LlmTestFinished { request_id, res });
        });
    }

    pub fn run_jev_test(&mut self, cfg: JevConfig, cx: &mut Context<Self>) {
        if matches!(self.jev_test, AsyncStatus::Busy) {
            return;
        }
        self.jev_test_id = self.jev_test_id.wrapping_add(1);
        let request_id = self.jev_test_id;
        self.jev_test = AsyncStatus::Busy;
        cx.emit(HubChanged::TestStatus);
        cx.notify();
        let ui_tx = self.ui_tx.clone();
        let editors = (cfg.mode == jev::JevMode::Edit)
            .then(|| self.snapshot_settings.text_editors(&self.plugins));
        tokio::spawn(async move {
            let res = match editors {
                Some(Ok(engines)) => {
                    plugin::selection::choose(
                        &engines,
                        &["今天下午三点开会".into(), "今天下午三点开灰".into()],
                    )
                    .await
                }
                Some(Err(e)) => Err(e),
                None => jev::test_selection(&cfg).await,
            }
            .map_err(|e| format!("{e:#}"));
            let _ = ui_tx.send(UiEvent::JevTestFinished { request_id, res });
        });
    }

    fn invalidate_plugin_test(&mut self, id: &str) {
        self.plugin_test_ids.remove(id);
        self.plugin_tests.remove(id);
    }

    fn toggle_browser(&mut self, cx: &mut Context<Self>) {
        self.invalidate_plugin_test("web-speech");
        if plugin::browser::connected() {
            plugin::browser::disconnect();
        } else {
            let events = self.ui_tx.clone();
            match plugin::browser::pair(move || {
                let _ = events.send(UiEvent::BrowserConnectionChanged);
            }) {
                Ok(url) => pf::open_url(&url),
                Err(err) => {
                    self.plugin_tests.insert(
                        "web-speech".into(),
                        AsyncStatus::Err(format!("打开浏览器失败，{err}")),
                    );
                }
            }
        }
        self.refresh_tray();
        cx.emit(HubChanged::Plugins);
        cx.notify();
    }

    pub fn run_plugin_test(
        &mut self,
        plugin_id: String,
        cfg_override: Option<BTreeMap<String, String>>,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.plugin_tests.get(&plugin_id), Some(AsyncStatus::Busy)) {
            return;
        }
        let Some(plugin) = self
            .plugins
            .iter()
            .find(|p| p.manifest.id == plugin_id)
            .cloned()
        else {
            return;
        };
        let cfg =
            cfg_override.unwrap_or_else(|| self.snapshot_settings.provider_config(&plugin_id));
        static NEXT_TEST: AtomicU64 = AtomicU64::new(1);
        let request_id = NEXT_TEST.fetch_add(1, Ordering::Relaxed);
        self.plugin_test_ids.insert(plugin_id.clone(), request_id);
        self.plugin_tests
            .insert(plugin_id.clone(), AsyncStatus::Busy);
        cx.emit(HubChanged::TestStatus);
        cx.notify();
        let ui_tx = self.ui_tx.clone();
        tokio::spawn(async move {
            let engine = plugin::PluginEngine::new(plugin, cfg);
            let res = engine.test_connection().await.map_err(|e| format!("{e:#}"));
            let _ = ui_tx.send(UiEvent::PluginTestFinished {
                request_id,
                provider_id: plugin_id,
                res,
            });
        });
    }

    pub fn select_font(&mut self, font: &str, cx: &mut Context<Self>) {
        self.pending_font = None;
        self.update_settings(cx, |s| s.font_family = font.into());
    }

    pub fn download_font_pack(&mut self, font_id: String, cx: &mut Context<Self>) {
        if matches!(
            self.font_downloads.get(&font_id),
            Some(crate::fonts::FontDownloadState::Downloading { .. })
        ) {
            return;
        }
        self.pending_font = Some(font_id.clone());
        self.font_downloads.insert(
            font_id.clone(),
            crate::fonts::FontDownloadState::Downloading {
                progress: 0.01,
                detail: "正在准备下载…".into(),
            },
        );
        cx.emit(HubChanged::Settings);
        cx.notify();
        let ui_tx = self.ui_tx.clone();
        tokio::spawn(async move {
            let fid = font_id.clone();
            let tx_prog = ui_tx.clone();
            let res = match crate::fonts::download_pack(&font_id, move |progress, detail| {
                let _ = tx_prog.send(UiEvent::FontDownloadProgress {
                    font_id: fid.clone(),
                    progress,
                    detail,
                });
            })
            .await
            {
                Ok(()) => {
                    let fid_read = font_id.clone();
                    match tokio::task::spawn_blocking(move || {
                        crate::fonts::read_pack_blobs(&fid_read)
                    })
                    .await
                    {
                        Ok(Some(blobs)) => Ok(blobs),
                        Ok(None) => Err("字体文件写入不完整，请重试".into()),
                        Err(e) => Err(format!("读取字体文件线程异常：{e}")),
                    }
                }
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = ui_tx.send(UiEvent::FontDownloadFinished { font_id, res });
        });
    }

    pub fn remove_font_pack(&mut self, font_id: &str, cx: &mut Context<Self>) {
        if let Err(err) = crate::fonts::remove_pack(font_id) {
            self.font_downloads.insert(
                font_id.to_string(),
                crate::fonts::FontDownloadState::Error(format!("{err:#}")),
            );
            cx.emit(HubChanged::Settings);
            cx.notify();
            return;
        }
        if let Some(pack) = crate::fonts::find_pack(font_id) {
            self.downloaded_fonts.remove(pack.id);
        }
        self.font_downloads.remove(font_id);
        if self.snapshot_settings.font_family == font_id {
            self.update_settings(cx, |s| s.font_family = "system".into());
        } else {
            cx.emit(HubChanged::Settings);
            cx.notify();
        }
    }

    fn reset_timing(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let epoch = self.timing.reset(enabled);
        let _ = self.tx.send(Msg::SetTiming(epoch));
        cx.emit(HubChanged::Timing);
    }

    pub fn apply_ui_event(&mut self, ev: UiEvent, cx: &mut Context<Self>) {
        match ev {
            UiEvent::Timing(sample) => {
                if self.timing.push(sample) {
                    cx.emit(HubChanged::Timing);
                }
            }
            UiEvent::ControllerStopped => {
                self.recording_mode = None;
                self.paused = true;
                self.refresh_tray();
                cx.emit(HubChanged::Settings);
            }
            UiEvent::HookStatus(ready) => {
                self.hooks_ready = ready;
                cx.emit(HubChanged::Settings);
            }
            UiEvent::PluginInstallFinished(result) => {
                self.finish_pending_install(result, cx);
            }
            UiEvent::PluginBatchInstallFinished { installed, failed } => {
                let (mut pending, errors): (VecDeque<_>, Vec<_>) = failed.into_iter().unzip();
                self.pending_import = pending.pop_front();
                self.pending_import_queue = pending;
                self.plugin_import_status = if errors.is_empty() {
                    ImportStatus::Ok(
                        format!("已安装 {} 个插件", installed.len()),
                        Some(ImportDestination::Installed(None)),
                    )
                } else {
                    ImportStatus::Err(format!(
                        "已安装 {} 个，失败 {} 个：{}",
                        installed.len(),
                        errors.len(),
                        errors.join("；")
                    ))
                };
                if !installed.is_empty() {
                    self.add_installed_plugins(installed, cx);
                }
                cx.emit(HubChanged::Plugins);
                cx.notify();
            }
            UiEvent::Level(v) => {
                self.level = v;
                self.level_history.push(v, Instant::now());
                cx.emit(HubChanged::Level);
            }
            UiEvent::Hud(h) => {
                if h.kind == crate::controller::HudKind::Hidden
                    || (h.kind == crate::controller::HudKind::Listen
                        && self.hud.kind != crate::controller::HudKind::Listen)
                {
                    self.level_history.clear();
                }
                self.hud = h;
                cx.emit(HubChanged::Hud);
            }
            UiEvent::Pick(p) => {
                if !p.visible || (p.recording && !self.pick.recording) {
                    self.level_history.clear();
                }
                self.pick = p;
                cx.emit(HubChanged::Pick);
            }
            UiEvent::Compare(c) => {
                self.compare = c;
                cx.emit(HubChanged::Compare);
            }
            UiEvent::History(items) => {
                self.history = items;
                cx.emit(HubChanged::History);
            }
            UiEvent::SentActivity(activity) => {
                self.sent_activity = activity;
                cx.emit(HubChanged::History);
            }
            UiEvent::Microphones(mics) => {
                self.microphones = mics;
                cx.emit(HubChanged::Microphones);
            }
            UiEvent::MeterError(err) => {
                self.meter_error = err;
                cx.emit(HubChanged::Microphones);
            }
            UiEvent::RestartChecked { rev, result } => self.finish_restart(rev, result, cx),
            UiEvent::UpdateStatus(st) => {
                let refresh = self.update_state.tray_menu() != st.tray_menu();
                self.update_state = st;
                if refresh {
                    self.refresh_tray();
                }
                cx.emit(HubChanged::Update);
            }
            UiEvent::SettingsSaved { rev, result } => {
                if rev == self.settings_rev.load(Ordering::Acquire) {
                    self.save_error = result.err();
                    if let Some(error) = self.save_error {
                        self.emit_notice(format!("设置未写入磁盘（{error}），请在常规页重试"));
                    }
                    cx.emit(HubChanged::Settings);
                }
            }
            UiEvent::SettingsChanged { rev, settings } => {
                if rev < self.last_settings_rev {
                    return;
                }
                self.last_settings_rev = rev;
                self.snapshot_settings = *settings;
                self.refresh_tray();
                cx.emit(HubChanged::Settings);
            }
            UiEvent::PluginsChanged {
                plugins,
                status_msg,
            } => {
                self.plugins = plugins;
                self.sync_plugins(cx);
                self.plugin_import_status = ImportStatus::Ok(status_msg, None);
                cx.emit(HubChanged::Plugins);
            }
            UiEvent::PluginPreviewReady(res) => {
                match res {
                    Ok(pending) => {
                        if self.pending_import.is_none() {
                            self.pending_import = Some(*pending);
                        } else {
                            self.pending_import_queue.push_back(*pending);
                        }
                        self.plugin_import_status = ImportStatus::Idle;
                    }
                    Err(e) if e.is_empty() => {
                        self.plugin_import_status = ImportStatus::Idle;
                    }
                    Err(e) => {
                        self.plugin_import_status = ImportStatus::Err(e);
                    }
                }
                cx.emit(HubChanged::Plugins);
            }
            UiEvent::LocalBatchImportFinished(res) => {
                let review_count = res.pending_review.len();
                let index_count = res.local_indices.len();
                let error_count = res.errors.len();

                let destination = match res.local_indices.as_slice() {
                    [(url, _)] => Some(ImportDestination::Source(url.clone())),
                    _ => None,
                };
                let mut new_sources: Vec<String> = Vec::new();
                for (path_str, idx) in res.local_indices {
                    if !self.snapshot_settings.plugin_sources.contains(&path_str)
                        && !new_sources.contains(&path_str)
                    {
                        new_sources.push(path_str.clone());
                    }
                    self.plugin_indices.insert(path_str, Ok(idx));
                }
                if !new_sources.is_empty() {
                    self.update_settings(cx, move |s| {
                        for p_add in new_sources {
                            if !s.plugin_sources.contains(&p_add) {
                                s.plugin_sources.push(p_add);
                            }
                        }
                    });
                }
                for p in res.pending_review {
                    if self.pending_import.is_none() {
                        self.pending_import = Some(p);
                    } else {
                        self.pending_import_queue.push_back(p);
                    }
                }

                if index_count == 0 && review_count == 0 && error_count > 0 {
                    self.plugin_import_status = ImportStatus::Err(res.errors.join("；"));
                } else {
                    let mut parts = Vec::new();
                    if index_count > 0 {
                        parts.push(format!("已识别 {index_count} 个本地插件源"));
                    }
                    if error_count > 0 {
                        parts.push(format!(
                            "{error_count} 个失败（{}）",
                            res.errors.first().cloned().unwrap_or_default()
                        ));
                    }
                    self.plugin_import_status = if parts.is_empty() {
                        ImportStatus::Idle
                    } else {
                        ImportStatus::Ok(parts.join("，"), destination)
                    };
                }
                cx.emit(HubChanged::Plugins);
            }
            UiEvent::PluginIndexLoaded {
                url,
                res,
                from_import,
            } => {
                if !from_import && !self.plugin_index_loading_urls.remove(&url) {
                    return;
                }
                if let Ok(idx) = &res {
                    let count = idx.plugins.len();
                    let name = idx.name.clone();
                    if !self.snapshot_settings.plugin_sources.contains(&url) {
                        let u_add = url.clone();
                        self.update_settings(cx, move |s| {
                            if !s.plugin_sources.contains(&u_add) {
                                s.plugin_sources.push(u_add);
                            }
                        });
                    }
                    if from_import {
                        self.plugin_import_status = ImportStatus::Ok(
                            format!("已添加插件源「{name}」，共发现 {count} 个插件"),
                            Some(ImportDestination::Source(url.clone())),
                        );
                    }
                } else if from_import && let Err(err) = &res {
                    self.plugin_import_status = ImportStatus::Err(err.clone());
                }
                self.plugin_indices.insert(url, res);
                cx.emit(HubChanged::Plugins);
            }
            UiEvent::BrowserConnectionChanged => {
                self.invalidate_plugin_test("web-speech");
                self.refresh_tray();
                cx.emit(HubChanged::Plugins);
            }
            UiEvent::PluginTestFinished {
                request_id,
                provider_id,
                res,
            } => {
                if self.plugin_test_ids.get(&provider_id) != Some(&request_id) {
                    return;
                }
                self.plugin_test_ids.remove(&provider_id);
                let st = match res {
                    Ok(r) => AsyncStatus::Ok(format!("{} · {}ms", r.detail, r.ms)),
                    Err(e) => AsyncStatus::Err(e),
                };
                self.plugin_tests.insert(provider_id, st);
                cx.emit(HubChanged::TestStatus);
            }
            UiEvent::BatchPluginInstallFinished { installed, errors } => {
                let count = installed.len();
                let target = match installed.as_slice() {
                    [plugin] => Some(plugin.manifest.id.clone()),
                    _ => None,
                };
                let destination = Some(ImportDestination::Installed(target));
                self.add_installed_plugins(installed, cx);
                self.plugin_import_status = if errors.is_empty() {
                    ImportStatus::Ok(format!("已安装 {count} 个插件"), destination)
                } else if count == 0 {
                    ImportStatus::Err(errors.join("；"))
                } else {
                    ImportStatus::Ok(
                        format!(
                            "已安装 {count} 个插件（{} 个失败：{}）",
                            errors.len(),
                            errors[0]
                        ),
                        destination,
                    )
                };
                cx.emit(HubChanged::Plugins);
            }
            UiEvent::RecordedTap { session, .. } | UiEvent::RecordedHold { session, .. } => {
                if session == self.recording_session {
                    self.recording_mode = None;
                }
                cx.emit(HubChanged::Recorded);
            }
            UiEvent::LlmTestFinished { request_id, res } => {
                if request_id != self.llm_test_id {
                    return;
                }
                self.llm_test = match res {
                    Ok(r) => {
                        let tok = r
                            .usage
                            .map(|u| format!(" · {} tokens", u.total_tokens))
                            .unwrap_or_default();
                        AsyncStatus::Ok(format!(
                            "定稿：{}（{}ms · {}{}）",
                            r.text, r.ms, r.model, tok
                        ))
                    }
                    Err(e) => AsyncStatus::Err(e),
                };
                cx.emit(HubChanged::TestStatus);
            }
            UiEvent::JevTestFinished { request_id, res } => {
                if request_id != self.jev_test_id {
                    return;
                }
                self.jev_test = match res {
                    Ok(r) => AsyncStatus::Ok(format!(
                        "选中第 {} 条：{} · {}ms · {} · {}",
                        r.index + 1,
                        r.text,
                        r.ms,
                        r.alias,
                        r.key
                    )),
                    Err(e) => AsyncStatus::Err(e),
                };
                cx.emit(HubChanged::TestStatus);
            }
            UiEvent::FontDownloadProgress {
                font_id,
                progress,
                detail,
            } => {
                self.font_downloads.insert(
                    font_id,
                    crate::fonts::FontDownloadState::Downloading { progress, detail },
                );
                cx.emit(HubChanged::Settings);
            }
            UiEvent::FontPacksReady(packs) => {
                let mut active_registered = false;
                for (id, blobs) in packs {
                    if let Ok(true) = crate::fonts::register_pack_blobs(&id, blobs, cx)
                        && let Some(pack) = crate::fonts::find_pack(&id)
                    {
                        self.downloaded_fonts.insert(pack.id);
                        if self.snapshot_settings.font_family == pack.id {
                            active_registered = true;
                        }
                    }
                }
                if active_registered {
                    let s = &self.snapshot_settings;
                    apply_theme(
                        &s.theme,
                        s.theme_family,
                        s.ui_scale,
                        s.font_size,
                        &s.font_family,
                        cx,
                    );
                }
                cx.emit(HubChanged::Settings);
            }
            UiEvent::FontDownloadFinished { font_id, res } => {
                let activate = self.pending_font.as_ref() == Some(&font_id);
                if activate {
                    self.pending_font = None;
                }
                match res {
                    Ok(blobs) => {
                        self.font_downloads.remove(&font_id);
                        match crate::fonts::register_pack_blobs(&font_id, blobs, cx) {
                            Ok(true) => {
                                if let Some(pack) = crate::fonts::find_pack(&font_id) {
                                    self.downloaded_fonts.insert(pack.id);
                                }
                                if activate {
                                    self.select_font(&font_id, cx);
                                }
                            }
                            Ok(false) => {
                                self.font_downloads.insert(
                                    font_id,
                                    crate::fonts::FontDownloadState::Error(
                                        "字体文件写入不完整，请重试".into(),
                                    ),
                                );
                            }
                            Err(e) => {
                                self.font_downloads.insert(
                                    font_id,
                                    crate::fonts::FontDownloadState::Error(format!("{e:#}")),
                                );
                            }
                        }
                    }
                    Err(e) => {
                        self.font_downloads
                            .insert(font_id, crate::fonts::FontDownloadState::Error(e));
                    }
                }
                cx.emit(HubChanged::Settings);
            }
            UiEvent::Tray(TrayAction::TogglePause) => self.toggle_pause(cx),
            UiEvent::Tray(TrayAction::SelectChannel(ch)) => {
                if !self.draft_active
                    && !self.compare.active
                    && self.snapshot_settings.channel_ready(&ch, &self.plugins)
                {
                    self.update_settings(cx, |s| s.channel = ch);
                } else {
                    self.refresh_tray();
                }
            }
            UiEvent::Tray(TrayAction::UpdateApp) => match &self.update_state {
                UpdateState::Ready { .. } => self.apply_update_and_restart(cx),
                UpdateState::Available(_) => self.download_available_update(),
                _ => self.check_for_updates(true),
            },
            UiEvent::DraftActive(active) => {
                self.draft_active = active;
                cx.emit(HubChanged::Hud);
            }
            UiEvent::RecoverDraft(text) => {
                self.draft_recovery.push(text);
                cx.emit(HubChanged::Settings);
            }
            UiEvent::ClearRecovery => {
                self.draft_recovery.clear();
                cx.emit(HubChanged::Settings);
            }
            UiEvent::DraftText { .. } | UiEvent::Tray(_) | UiEvent::RequestRestartForUpdate => {}
        }
        cx.notify();
    }
}

/// 零 `Vec<char>` 分配地保留字符串末尾 `max_chars` 个字符（超出时前置 `…`）
pub fn truncate_tail(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut iter = s.char_indices().rev();
    if max_chars == 1 {
        return if iter.nth(1).is_some() {
            "…".into()
        } else {
            s.to_string()
        };
    }
    let Some((cut_idx, _)) = iter.nth(max_chars - 2) else {
        return s.to_string();
    };
    if iter.nth(1).is_none() {
        return s.to_string();
    }
    format!("…{}", &s[cut_idx..])
}

pub fn resolve_palette(theme: &str, family: ThemeFamily, dark_system: bool) -> &'static str {
    let dark = match theme {
        "dark" => true,
        "light" => false,
        _ => dark_system,
    };
    family.palette_id(dark)
}

pub fn resolve_font_family(font_family: &str, cx: &App) -> &'static str {
    let system_default = if cfg!(windows) {
        "Microsoft YaHei UI"
    } else {
        ".SystemUIFont"
    };
    if font_family == "system" {
        return system_default;
    }
    if let Some(pack) = crate::fonts::find_pack(font_family)
        && crate::fonts::is_family_available_in_gpui(pack.family_name, cx)
    {
        return pack.family_name;
    }
    system_default
}

pub fn apply_theme(
    theme: &str,
    family: ThemeFamily,
    ui_scale_pct: u8,
    font_size_px: u8,
    font_family: &str,
    cx: &mut App,
) {
    use gpui_kit::WindowAppearance;
    let dark_system = matches!(
        cx.window_appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    let palette = resolve_palette(theme, family, dark_system);
    let ui_scale = (ui_scale_pct.clamp(80, 150) as f32) / 100.0;
    let font_scale = (font_size_px.clamp(11, 20) as f32) / 13.0;
    QTheme::native(palette)
        .unwrap()
        .with_ui_scale(ui_scale)
        .with_font_scale(font_scale)
        .apply(cx);
    let resolved_font = resolve_font_family(font_family, cx);
    gpui_kit::component::Theme::update(cx, |theme| {
        theme.font_family = resolved_font.into();
    });
    cx.refresh_windows();
}

// ===== 共享渲染积木 =====

/// 需登录渠道统一徽章（带锁图标的暖黄标签）
pub fn login_required_badge(ui: QTheme) -> gpui_kit::Div {
    let (bg, ink) = ui.tone(qoder_design_gpui::Tone::Warning);
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(ui.s(3.5))
        .px(ui.s(6.5))
        .min_h(ui.ctrl_h(19., 10.5))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(ui.role("warning-border"))
        .text_color(ink)
        .text_size(ui.fs(10.5))
        .whitespace_nowrap()
        .child(icon("lock").size(ui.s(10.5)))
        .child("需登录")
}

fn parse_provider_icon_key(key: &str) -> (Option<&str>, &str) {
    if let Some(rest) = key.strip_prefix("svg:") {
        if let Some((hash, fallback)) = rest.split_once('|') {
            return (
                (!hash.is_empty()).then_some(hash),
                if fallback.is_empty() {
                    "puzzle"
                } else {
                    fallback
                },
            );
        }
        return ((!rest.is_empty()).then_some(rest), "puzzle");
    }
    (None, key)
}

/// Standard provider icon container. Plugin manifests embed monochrome SVGs (`iconSvg`),
/// content-addressed in memory and tinted by the active theme's primary color; if an SVG
/// hash is absent or unavailable, falls back to the manifest/protocol Tabler glyph set.
pub fn render_provider_icon(ui: QTheme, key: &str, size: f32) -> impl IntoElement {
    let scaled = size * ui.ui_scale();
    let radius = (scaled * 0.28).max(4.0);
    let icon_px = (scaled * 0.64).max(10.0);
    let (svg_hash, fallback_raw) = parse_provider_icon_key(key);
    let mapped = match fallback_raw {
        "server" => "world",
        "plug" => "puzzle",
        other => other,
    };
    let mut container = div()
        .w(px(scaled))
        .h(px(scaled))
        .rounded(px(radius))
        .flex_shrink_0()
        .bg(ui.role("primary-bg"))
        .border_1()
        .border_color(ui.role("primary-border"))
        .flex()
        .items_center()
        .justify_center()
        .text_color(ui.primary());
    if let Some(hash) = svg_hash.filter(|h| oddly_core::plugin::lookup_plugin_svg(h).is_some()) {
        container = container.child(
            svg()
                .path(format!("plugin-svg/{hash}"))
                .flex_shrink_0()
                .size(px(icon_px))
                .text_color(ui.primary()),
        );
    } else {
        let el = try_icon(mapped)
            .unwrap_or_else(|| icon("puzzle"))
            .size(px(icon_px));
        container = container.child(el);
    }
    container
}

pub fn status_dot(color: Hsla, size: f32) -> impl IntoElement {
    div()
        .w(px(size))
        .h(px(size))
        .rounded_full()
        .flex_shrink_0()
        .bg(color)
}

/// 导出 HWND（供 Windows 浮窗定位/隐藏/置顶使用）
pub fn raw_hwnd(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::truncate_tail;
    use crate::ui::try_icon;

    #[test]
    fn truncate_tail_handles_unicode_and_boundaries() {
        assert_eq!(truncate_tail("你好世界", 4), "你好世界");
        assert_eq!(truncate_tail("你好世界啊", 4), "…世界啊");
        assert_eq!(truncate_tail("abc", 5), "abc");
        assert_eq!(truncate_tail("abcdef", 4), "…def");
        assert_eq!(truncate_tail("a", 1), "a");
        assert_eq!(truncate_tail("ab", 1), "…");
        assert_eq!(truncate_tail("abc", 0), "");
    }

    #[test]
    fn provider_icon_set_contains_every_documented_glyph() {
        for glyph in [
            "bolt",
            "cloud",
            "cpu",
            "microphone",
            "puzzle",
            "sparkles",
            "terminal",
            "world",
        ] {
            assert!(try_icon(glyph).is_some(), "missing provider icon: {glyph}");
        }
    }

    #[test]
    fn provider_icon_key_parses_svg_hash_and_fallback() {
        assert_eq!(
            super::parse_provider_icon_key("svg:0123456789abcdef|bolt"),
            (Some("0123456789abcdef"), "bolt")
        );
        assert_eq!(
            super::parse_provider_icon_key("svg:0123456789abcdef"),
            (Some("0123456789abcdef"), "puzzle")
        );
        assert_eq!(
            super::parse_provider_icon_key("svg:|cloud"),
            (None, "cloud")
        );
        assert_eq!(super::parse_provider_icon_key("cloud"), (None, "cloud"));
    }
}
