// Modified by OddlyLabs in 2026. See THIRD_PARTY_NOTICES.md for upstream provenance.
//! 应用设置与动态语音插件配置（支持 Windows DPAPI 本地透明密钥加密、原子落盘与退出刷盘）
use oddly_core::jev::{JevConfig, JevMode};
use oddly_core::llm::LlmConfig;
use oddly_core::plugin::{ConfigFieldType, InstalledPlugin, MULTI_PROVIDER_ID, builtin_plugins};
use oddly_core::util::{now_ms, write_file_atomic};
use oddly_platform as pf;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

/// 多渠道并行模式的虚拟渠道 ID
pub const MULTI_CHANNEL: &str = MULTI_PROVIDER_ID;

/// 绑定的官方开源仓库地址
pub const REPO_URL: &str = "https://github.com/OddlyLabs/OddlyVoice";

/// 记录各插件清单中标记为 `Secret` 的配置字段 `(plugin_id, field_key)`，用于落盘前透明 DPAPI 加密
static SECRET_PLUGIN_KEYS: OnceLock<Mutex<HashSet<(String, String)>>> = OnceLock::new();

pub fn register_secret_plugin_keys(plugins: &[InstalledPlugin]) {
    let set = SECRET_PLUGIN_KEYS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut g = set.lock().unwrap_or_else(|e| e.into_inner());
    for p in plugins {
        for f in &p.manifest.config_schema {
            if f.field_type == ConfigFieldType::Secret {
                g.insert((p.manifest.id.clone(), f.key.clone()));
            }
        }
    }
}

fn is_secret_plugin_field(plugin_id: &str, key: &str) -> bool {
    if let Some(set) = SECRET_PLUGIN_KEYS.get()
        && set
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&(plugin_id.to_string(), key.to_string()))
    {
        return true;
    }
    let lower = key.to_ascii_lowercase();
    lower.contains("key")
        || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("password")
        || lower.contains("cookie")
}

/// 点按快捷键：单修饰键、组合键、功能键或鼠标中键/侧键
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shortcut {
    /// Persist the display name separately so settings can render without a live key event.
    pub name: String,
    pub code: u32,
    pub mods: u8,
}

impl Shortcut {
    pub fn is_modifier(&self) -> bool {
        oddly_platform::modifier(self.code).is_some()
    }

    pub fn is_mouse(&self) -> bool {
        oddly_platform::is_mouse_button(self.code)
    }

    pub fn title(&self) -> String {
        let mut text = oddly_platform::mods_prefix(self.mods);
        text.push_str(&self.name);
        text
    }
}

/// 自定义长按组合键（支持 修饰键+键、多修饰键组合或鼠标中键/侧键）
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Combo {
    pub mods: u8,
    #[serde(default)]
    pub codes: Vec<u32>,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeFamily {
    #[default]
    Forest,
    Mint,
    Bee,
    Parchment,
}

impl ThemeFamily {
    pub const ALL: [Self; 4] = [Self::Forest, Self::Mint, Self::Bee, Self::Parchment];

    pub fn label(self) -> &'static str {
        match self {
            Self::Forest => "森林",
            Self::Mint => "薄荷",
            Self::Bee => "蜜色",
            Self::Parchment => "羊皮纸",
        }
    }

    pub fn desc(self) -> &'static str {
        match self {
            Self::Forest => "自然松林绿，静谧沉稳",
            Self::Mint => "清爽薄荷青，轻盈通透",
            Self::Bee => "暖阳蜜金调，柔和明亮",
            Self::Parchment => "温润羊皮纸，专注阅读",
        }
    }

    pub fn palette_id(self, dark: bool) -> &'static str {
        match (self, dark) {
            (Self::Forest, false) => "forest-light",
            (Self::Forest, true) => "forest-dark",
            (Self::Mint, false) => "mint-light",
            (Self::Mint, true) => "mint-dark",
            (Self::Bee, false) => "bee-light",
            (Self::Bee, true) => "bee-dark",
            (Self::Parchment, false) => "light-parchment",
            (Self::Parchment, true) => "parchment-dark",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DockAppearance {
    #[default]
    App,
    Light,
    Dark,
}

impl DockAppearance {
    pub fn label(self) -> &'static str {
        match self {
            Self::App => "跟随主题",
            Self::Light => "浅色胶囊",
            Self::Dark => "深色胶囊",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PickPanelStart {
    #[default]
    Remember,
    Collapsed,
    Expanded,
}

/// 收起胶囊停靠位置（屏幕下方 / 屏幕上方）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PickDockEdge {
    #[default]
    Bottom,
    Top,
}

impl PickDockEdge {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bottom => "屏幕下方",
            Self::Top => "屏幕上方",
        }
    }
}

/// 多渠道候选浮窗交互模式
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum PickMode {
    /// 长按录音在鼠标旁弹出并定住，悬停到最优候选后松手自动上屏（点按仍保持底部声纹胶囊）
    HoverRelease,
    /// 录音时收起为声纹胶囊，需要手选时再展开。
    #[default]
    Compact,
    /// 开始听写时直接展开候选面板，按键或点击挑选
    Expanded,
}

impl PickMode {
    #[allow(dead_code)]
    pub const ALL: [Self; 3] = [Self::Compact, Self::HoverRelease, Self::Expanded];

    pub fn label(self) -> &'static str {
        match self {
            Self::HoverRelease => "按住悬停 · 松手即选",
            Self::Compact => "紧凑胶囊 · 说完展开",
            Self::Expanded => "始终展开 · 手动选择",
        }
    }

    pub fn desc(self) -> &'static str {
        match self {
            Self::HoverRelease => {
                "长按录音时在鼠标旁定住展开，移到最优识别项后松手即自动上屏；点按模式仍保持底部胶囊不挡输入框。"
            }
            Self::Compact => "录音时只显示声纹胶囊。说完后，需要手选时自动展开候选列表。",
            Self::Expanded => {
                "开始听写立即在光标附近展开完整候选面板，支持数字键 1–9、方向键或点击选择。"
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PunctuationMode {
    Preserve,
    Smart,
    Strip,
}

impl PunctuationMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Preserve => "保留原样",
            Self::Smart => "智能标点",
            Self::Strip => "去除标点",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    // Failed ciphertext never reaches a provider, a text input or a second JSON field.
    #[serde(skip)]
    pub(crate) locked_secrets: BTreeMap<(String, String), String>,
    /// 当前启用的语音插件 ID，或 `"multi"`（多渠道并行识别）
    pub channel: String,
    pub hold_key: String,
    pub hold_combo: Option<Combo>,
    pub tap_shortcut: Option<Shortcut>,
    pub silence: f64,
    pub silence_stop: bool,
    pub streaming: bool,
    pub live_text: bool,
    pub mic: String,
    /// 麦克风热备预录：空闲时保持非蓝牙麦克风待机并预录最近 200ms 语音，消除长按开口漏字
    pub mic_preroll: bool,
    /// 多渠道模式下同时识别的插件 ID 列表（至少 2 个）
    pub multi: Vec<String>,
    /// 各插件的用户配置项（如 apiKey、baseUrl、model、host、port 等）
    pub plugin_configs: BTreeMap<String, BTreeMap<String, String>>,
    /// 已订阅的外部插件源 URL 列表（Index JSON）
    pub plugin_sources: Vec<String>,
    pub pick_panel_start: PickPanelStart,
    pub pick_panel_last_expanded: bool,
    /// 多渠道候选浮窗交互模式（按住悬停松手即选 / 紧凑胶囊说完展开 / 始终展开）
    pub pick_mode: PickMode,
    /// 候选浮窗收起后的停靠位置（屏幕下方 / 屏幕上方）
    pub pick_dock_edge: PickDockEdge,
    /// 录音结束后，点击候选选项框外部自动关闭弹窗
    pub pick_click_outside_close: bool,
    /// 兼容旧配置字段（已并入 `pick_mode`）
    pub pick_compact_while_recording: bool,
    pub last_pick: Option<String>,
    /// 根据用户确认的多渠道结果排序，保留原始渠道配置顺序。
    pub auto_sort_channels: bool,
    pub pick_counts: BTreeMap<String, u64>,
    pub sound_enabled: bool,
    pub sound_start: String,
    pub sound_processing: String,
    pub sound_error: String,
    pub autostart: bool,
    /// 开机自启时默认隐藏主窗口到系统托盘
    pub autostart_hidden: bool,
    pub theme: String,
    pub theme_family: ThemeFamily,
    pub dock_joined: bool,
    pub dock_appearance: DockAppearance,
    /// 悬浮 Dock 胶囊不透明度（40..=100，百分比）
    pub dock_opacity: u8,
    /// 界面缩放百分比（80..=150，默认 100）
    pub ui_scale: u8,
    /// 界面基础字体大小（11..=20，默认 13）
    pub font_size: u8,
    /// 界面字体族：`"system"`（默认系统字体）、`"misans"`、`"harmonyos"` 或 `"opposans"`（按需下载）
    pub font_family: String,
    /// 启动与定时自动检查更新
    pub auto_check_update: bool,
    /// 发现新版本后自动静默下载并就绪，等待用户一键重启应用
    pub auto_download_update: bool,
    pub lower_system_volume: bool,
    pub lower_system_volume_percent: u8,
    pub onboarded: bool,
    pub jev: JevConfig,
    pub llm: LlmConfig,
    pub history_enabled: bool,
    pub history_limit: usize,
    pub vocabulary: crate::vocabulary::Vocabulary,
    pub strip_punctuation: bool,
    pub smart_punctuation: bool,
    pub force_paste_without_target: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let (hold, tap) = oddly_platform::default_shortcuts();
        Self {
            locked_secrets: BTreeMap::new(),
            channel: "system-speech".into(),
            hold_key: hold.id.into(),
            hold_combo: None,
            tap_shortcut: Some(Shortcut {
                code: tap.code,
                mods: 0,
                name: tap.name.into(),
            }),
            silence: 1.5,
            silence_stop: true,
            streaming: true,
            live_text: true,
            mic: String::new(),
            mic_preroll: true,
            multi: vec!["system-speech".into(), "openai-whisper".into()],
            plugin_configs: BTreeMap::new(),
            plugin_sources: Vec::new(),
            pick_panel_start: PickPanelStart::Remember,
            pick_panel_last_expanded: true,
            pick_mode: PickMode::default(),
            pick_dock_edge: PickDockEdge::Bottom,
            pick_click_outside_close: true,
            pick_compact_while_recording: true,
            last_pick: None,
            auto_sort_channels: true,
            pick_counts: BTreeMap::new(),
            sound_enabled: true,
            sound_start: "Glass".into(),
            sound_processing: "Pop".into(),
            sound_error: "none".into(),
            autostart: false,
            autostart_hidden: true,
            theme: "system".into(),
            theme_family: ThemeFamily::Forest,
            dock_joined: false,
            dock_appearance: DockAppearance::App,
            dock_opacity: 82,
            ui_scale: 100,
            font_size: 13,
            font_family: "system".into(),
            auto_check_update: true,
            auto_download_update: true,
            lower_system_volume: false,
            lower_system_volume_percent: 70,
            onboarded: false,
            jev: JevConfig::default(),
            llm: LlmConfig::default(),
            history_enabled: true,
            history_limit: 20,
            vocabulary: crate::vocabulary::Vocabulary::default(),
            strip_punctuation: false,
            smart_punctuation: true,
            force_paste_without_target: false,
        }
    }
}

impl Settings {
    // Keep the existing JSON key so upgrades preserve the user's confirmation preference.
    pub fn auto_insert(&self) -> bool {
        self.llm.auto_insert && (self.jev.is_active() || self.llm.is_configured())
    }

    pub fn set_auto_insert(&mut self, enabled: bool) {
        self.llm.auto_insert = enabled;
        if enabled && !self.auto_insert() {
            self.llm.enabled = false;
            self.jev.mode = JevMode::Local;
        }
    }

    pub fn punctuation_mode(&self) -> PunctuationMode {
        if self.strip_punctuation {
            PunctuationMode::Strip
        } else if self.smart_punctuation {
            PunctuationMode::Smart
        } else {
            PunctuationMode::Preserve
        }
    }

    pub fn set_punctuation_mode(&mut self, mode: PunctuationMode) {
        self.strip_punctuation = mode == PunctuationMode::Strip;
        self.smart_punctuation = mode == PunctuationMode::Smart;
    }
}

type SaveResult = Result<(), &'static str>;
type SaveEvents = tokio::sync::mpsc::UnboundedSender<crate::controller::UiEvent>;

enum SaveCmd {
    Write(Box<Settings>, u64, SaveEvents),
    Flush(mpsc::SyncSender<SaveResult>),
}

static WRITER: OnceLock<mpsc::Sender<SaveCmd>> = OnceLock::new();

/// 测试进程即使未初始化控制器或全局数据目录，也只能读写测试目录。
fn settings_path() -> std::path::PathBuf {
    #[cfg(test)]
    {
        let dir = std::env::current_exe().unwrap().with_extension("test-data");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("settings.json")
    }
    #[cfg(not(test))]
    {
        oddly_core::util::data_file("settings.json")
    }
}

fn run_writer(rx: mpsc::Receiver<SaveCmd>, persist: impl Fn(Settings) -> SaveResult) {
    let mut result = Ok(());
    while let Ok(cmd) = rx.recv() {
        let mut latest = None;
        let mut barrier = None;
        for cmd in std::iter::once(cmd).chain(rx.try_iter()) {
            match cmd {
                SaveCmd::Write(settings, rev, events) => latest = Some((settings, rev, events)),
                SaveCmd::Flush(ack) => {
                    barrier = Some(ack);
                    break;
                }
            }
        }
        if let Some((settings, rev, events)) = latest {
            result = persist(*settings);
            if result.is_err() {
                crate::diagnostics::record(crate::diagnostics::Event::SaveFailed);
            }
            let _ = events.send(crate::controller::UiEvent::SettingsSaved { rev, result });
        }
        if let Some(ack) = barrier {
            let _ = ack.send(result);
        }
    }
}

fn writer_sender() -> &'static mpsc::Sender<SaveCmd> {
    WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("oddlyvoice-settings-save".into())
            .spawn(move || {
                run_writer(rx, |mut settings| {
                    settings.encrypt_secrets_in_place()?;
                    let bytes = serde_json::to_vec_pretty(&settings).map_err(|_| "序列化失败")?;
                    write_file_atomic(&settings_path(), &bytes).map_err(|_| "保存失败")
                })
            });
        tx
    })
}

impl Settings {
    fn visit_secrets(&mut self, mut visit: impl FnMut(&str, &str, &mut String)) {
        visit("", "llm", &mut self.llm.api_key);
        visit("", "jev", &mut self.jev.key);
        visit("", "pool", &mut self.jev.pool);
        for (pid, map) in &mut self.plugin_configs {
            for (key, value) in map {
                if value.starts_with("dpapi:")
                    || is_secret_plugin_field(pid, key)
                    || self
                        .locked_secrets
                        .contains_key(&(pid.clone(), key.clone()))
                {
                    visit(pid, key, value);
                }
            }
        }
    }

    pub fn has_locked_secrets(&self) -> bool {
        self.locked_secrets
            .keys()
            .any(|(pid, key)| match (pid.as_str(), key.as_str()) {
                ("", "llm") => self.llm.api_key.is_empty(),
                ("", "jev") => self.jev.key.is_empty(),
                ("", "pool") => self.jev.pool.is_empty(),
                _ => self
                    .plugin_configs
                    .get(pid)
                    .and_then(|m| m.get(key))
                    .is_some_and(String::is_empty),
            })
    }

    fn encrypt_secrets_in_place(&mut self) -> Result<(), &'static str> {
        let locked = self.locked_secrets.clone();
        let mut result = Ok(());
        self.visit_secrets(|pid, key, value| {
            if value.is_empty()
                && let Some(original) = locked.get(&(pid.to_string(), key.to_string()))
            {
                value.clone_from(original);
            } else {
                match pf::protect_secret(value) {
                    Ok(encrypted) => *value = encrypted,
                    Err(e) => result = Err(e),
                }
            }
        });
        result
    }

    fn decrypt_secrets_in_place(&mut self) {
        let mut locked = BTreeMap::new();
        self.visit_secrets(|pid, key, value| match pf::unprotect_secret(value) {
            Ok(plain) => *value = plain,
            Err(_) => {
                locked.insert((pid.to_string(), key.to_string()), std::mem::take(value));
            }
        });
        self.locked_secrets = locked;
        if self.has_locked_secrets() {
            crate::diagnostics::record(crate::diagnostics::Event::SecretLocked);
        }
    }

    pub fn load_with_plugins(plugins: &[InstalledPlugin]) -> Self {
        register_secret_plugin_keys(plugins);
        let path = settings_path();
        let mut s = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Settings>(&bytes) {
                Ok(parsed) => parsed,
                Err(err) => {
                    // 配置文件损坏时先保留备份，避免下一次保存静默覆写丢失用户密钥与自定义配置
                    let bak = path.with_extension(format!("json.corrupt.{}", now_ms()));
                    let _ = std::fs::copy(&path, &bak);
                    eprintln!(
                        "[settings] corrupted settings.json ({err}); backed up to {}",
                        bak.display()
                    );
                    Settings::default()
                }
            },
            Err(_) => Settings::default(),
        };
        s.decrypt_secrets_in_place();
        s.sanitize_with_plugins(plugins);
        s
    }

    /// 两个写入入口均在共享写锁内分配版本并入队。磁盘和加密工作在后台执行。
    pub fn save(&self, rev: u64, events: &SaveEvents) {
        let cmd = SaveCmd::Write(Box::new(self.clone()), rev, events.clone());
        if writer_sender().send(cmd).is_err() {
            let _ = events.send(crate::controller::UiEvent::SettingsSaved {
                rev,
                result: Err("保存线程不可用"),
            });
        }
    }

    pub fn flush() -> SaveResult {
        let Some(tx) = WRITER.get() else {
            return Ok(());
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        tx.send(SaveCmd::Flush(ack_tx))
            .map_err(|_| "保存线程不可用")?;
        ack_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "等待保存超时")?
    }

    pub fn is_multi(&self) -> bool {
        self.channel == MULTI_CHANNEL
    }

    pub fn record_pick(&mut self, id: &str) {
        if self.auto_sort_channels && id != MULTI_CHANNEL {
            let count = self.pick_counts.entry(id.to_owned()).or_default();
            *count = count.saturating_add(1);
        }
    }

    pub fn pick_count(&self, id: &str) -> u64 {
        self.pick_counts.get(id).copied().unwrap_or(0)
    }

    /// 仅排序视图，次数相同时保持插件原有顺序。
    pub fn ordered_plugins<'a>(&self, plugins: &'a [InstalledPlugin]) -> Vec<&'a InstalledPlugin> {
        let mut ordered: Vec<_> = plugins.iter().collect();
        if self.auto_sort_channels {
            ordered.sort_by_key(|p| std::cmp::Reverse(self.pick_count(&p.manifest.id)));
        }
        ordered
    }

    pub fn provider_config(&self, id: &str) -> BTreeMap<String, String> {
        self.plugin_configs.get(id).cloned().unwrap_or_default()
    }

    pub fn text_editors(
        &self,
        plugins: &[InstalledPlugin],
    ) -> anyhow::Result<Vec<oddly_core::plugin::PluginEngine>> {
        let [first, second] = &self.jev.editors;
        anyhow::ensure!(
            !first.is_empty() && first != second,
            "请先选择不同的优选插件"
        );
        self.jev
            .editors
            .iter()
            .filter(|id| !id.is_empty())
            .map(|id| {
                let plugin = plugins
                    .iter()
                    .find(|p| p.manifest.editor_id().as_ref() == Some(id))
                    .ok_or_else(|| anyhow::anyhow!("优选插件已移除或地址已变更，请重新选择"))?;
                if let Some(reason) = self.plugin_unavailable_reason(plugin) {
                    anyhow::bail!("{}：{reason}", plugin.manifest.name);
                }
                Ok(oddly_core::plugin::PluginEngine::new(
                    plugin.clone(),
                    self.provider_config(&plugin.manifest.id),
                ))
            })
            .collect()
    }

    pub fn channel_ready(&self, id: &str, plugins: &[InstalledPlugin]) -> bool {
        let ready = |p: &InstalledPlugin| self.plugin_unavailable_reason(p).is_none();
        if id == MULTI_CHANNEL {
            plugins
                .iter()
                .filter(|p| self.multi.contains(&p.manifest.id) && ready(p))
                .count()
                >= 2
        } else {
            plugins.iter().any(|p| p.manifest.id == id && ready(p))
        }
    }

    pub fn plugin_unavailable_reason(&self, plugin: &InstalledPlugin) -> Option<String> {
        if matches!(
            plugin.manifest.transport,
            oddly_core::plugin::TransportSpec::WebSpeech { .. }
        ) && !oddly_core::plugin::browser::connected()
        {
            return Some("未连接浏览器".into());
        }
        if plugin.manifest.transport.requires_local_exec() && !plugin.approved_local_exec {
            return Some("未授权本地命令执行".into());
        }
        plugin
            .manifest
            .missing_required_field_opt(self.plugin_configs.get(&plugin.manifest.id))
    }

    #[allow(dead_code)]
    pub fn sanitize(&mut self) {
        let defaults = builtin_plugins();
        self.sanitize_with_plugins(&defaults);
    }

    pub fn sanitize_with_plugins(&mut self, plugins: &[InstalledPlugin]) {
        // 兼容旧配置中的 "all" 多渠道标识
        if self.channel == "all" {
            self.channel = MULTI_CHANNEL.into();
        }
        let ids: Vec<&str> = plugins.iter().map(|p| p.manifest.id.as_str()).collect();
        if !self.is_multi() && !ids.contains(&self.channel.as_str()) {
            self.channel = ids.first().copied().unwrap_or("system-speech").to_string();
        }

        let valid_hold = self.hold_key == "custom" && self.hold_combo.is_some()
            || oddly_platform::hold_keys()
                .iter()
                .any(|k| k.id == self.hold_key);
        if !valid_hold {
            self.hold_key = oddly_platform::hold_keys()[0].id.into();
        }
        if !matches!(self.theme.as_str(), "system" | "light" | "dark") {
            self.theme = "system".into();
        }
        self.dock_opacity = self.dock_opacity.clamp(40, 100);
        self.ui_scale = self.ui_scale.clamp(80, 150);
        self.font_size = self.font_size.clamp(11, 20);
        if !crate::fonts::is_valid_font_id(&self.font_family) {
            self.font_family = "system".into();
        }
        self.silence = if self.silence.is_finite() {
            self.silence.clamp(1.0, 5.0)
        } else {
            1.5
        };
        self.lower_system_volume_percent = self.lower_system_volume_percent.clamp(20, 100);
        self.history_limit = self.history_limit.clamp(1, 100);
        self.vocabulary.sanitize();
        // 旧配置可能只保存了「去除标点」，加载后保持两种模式互斥。
        self.set_punctuation_mode(self.punctuation_mode());
        self.llm.timeout_ms = self.llm.timeout_ms.clamp(2000, 30000);
        self.llm.similarity_threshold = if self.llm.similarity_threshold.is_finite() {
            self.llm.similarity_threshold.clamp(0.80, 1.0)
        } else {
            0.92
        };
        self.llm.min_agree_channels = self.llm.min_agree_channels.clamp(2, 3);
        if self.llm.wait_for_all || self.llm.wait_sources < 2 {
            self.llm.wait_sources = 0;
        } else {
            self.llm.wait_sources = self.llm.wait_sources.min(10);
        }
        self.jev.selection_wait_ms = self.jev.selection_wait_ms.clamp(500, 5000);
        self.jev.similarity_threshold = if self.jev.similarity_threshold.is_finite() {
            self.jev.similarity_threshold.clamp(0.80, 1.0)
        } else {
            0.92
        };
        self.jev.min_confidence = if self.jev.min_confidence.is_finite() {
            self.jev.min_confidence.clamp(0.0, 0.95)
        } else {
            0.55
        };

        // 过滤多渠道列表，仅保留已存在的插件且去重
        let mut multi = Vec::new();
        for id in &self.multi {
            if ids.contains(&id.as_str()) && !multi.contains(id) {
                multi.push(id.clone());
            }
        }
        // 移除失效 ID 时不能把其他插件自动加入音频接收方。
        self.multi = multi;

        // 清理订阅源空白与重复项
        let mut sources = Vec::new();
        for u in &self.plugin_sources {
            let trimmed = u.trim();
            if !trimmed.is_empty() && !sources.iter().any(|x: &String| x == trimmed) {
                sources.push(trimmed.to_string());
            }
        }
        self.plugin_sources = sources;
    }

    pub fn hold_code(&self) -> u32 {
        if self.hold_key == "custom" {
            return 0;
        }
        oddly_platform::hold_keys()
            .iter()
            .find(|k| k.id == self.hold_key)
            .map_or(0, |k| k.code)
    }

    pub fn hold_name(&self) -> String {
        if self.hold_key == "custom"
            && let Some(c) = &self.hold_combo
        {
            return c.name.clone();
        }
        oddly_platform::hold_keys()
            .iter()
            .find(|k| k.id == self.hold_key)
            .map_or_else(String::new, |k| k.name.to_string())
    }
}

pub fn find_plugin<'a>(plugins: &'a [InstalledPlugin], id: &str) -> Option<&'a InstalledPlugin> {
    plugins.iter().find(|p| p.manifest.id == id)
}

pub fn provider_title(plugins: &[InstalledPlugin], id: &str) -> String {
    if id == MULTI_CHANNEL {
        return "多渠道（说完挑选）".into();
    }
    find_plugin(plugins, id)
        .map(|p| p.manifest.name.clone())
        .unwrap_or_else(|| id.to_string())
}

pub fn provider_short(plugins: &[InstalledPlugin], id: &str) -> String {
    if id == MULTI_CHANNEL {
        return "多渠道".into();
    }
    find_plugin(plugins, id)
        .map(|p| p.manifest.display_short().to_string())
        .unwrap_or_else(|| id.to_string())
}

pub fn provider_icon(plugins: &[InstalledPlugin], id: &str) -> String {
    if id == MULTI_CHANNEL {
        return "sparkles".into();
    }
    find_plugin(plugins, id)
        .map(|p| p.manifest.icon_key().to_string())
        .unwrap_or_else(|| "plug".into())
}

pub fn provider_needs_login(plugins: &[InstalledPlugin], id: &str) -> bool {
    if id == MULTI_CHANNEL {
        return false;
    }
    find_plugin(plugins, id).is_some_and(|p| p.manifest.needs_login())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_reports_failure_until_success_and_respects_flush_barriers() {
        let (tx, rx) = mpsc::channel();
        let (events, mut ui) = tokio::sync::mpsc::unbounded_channel();
        let (ack, replies) = mpsc::sync_channel(3);
        for rev in [1, 2] {
            tx.send(SaveCmd::Write(Box::default(), rev, events.clone()))
                .unwrap();
        }
        tx.send(SaveCmd::Flush(ack.clone())).unwrap();
        tx.send(SaveCmd::Flush(ack.clone())).unwrap();
        tx.send(SaveCmd::Write(Box::default(), 3, events)).unwrap();
        tx.send(SaveCmd::Flush(ack)).unwrap();
        drop(tx);
        let first = std::cell::Cell::new(true);
        run_writer(rx, |_| {
            if first.replace(false) {
                Err("保存失败")
            } else {
                Ok(())
            }
        });
        assert_eq!(
            replies.iter().collect::<Vec<_>>(),
            [Err("保存失败"), Err("保存失败"), Ok(())]
        );
        assert!(matches!(
            ui.try_recv(),
            Ok(crate::controller::UiEvent::SettingsSaved {
                rev: 2,
                result: Err(_)
            })
        ));
        assert!(matches!(
            ui.try_recv(),
            Ok(crate::controller::UiEvent::SettingsSaved {
                rev: 3,
                result: Ok(())
            })
        ));
    }

    #[test]
    fn plugin_removal_never_expands_audio_recipients() {
        let plugins = builtin_plugins();
        let mut s = Settings {
            multi: vec!["system-speech".into(), "removed".into()],
            ..Settings::default()
        };
        s.sanitize_with_plugins(&plugins);
        assert_eq!(s.multi, ["system-speech"]);
        assert!(!s.channel_ready(MULTI_CHANNEL, &plugins));
        assert!(!s.channel_ready("removed", &plugins));
    }

    #[test]
    fn settings_path_is_isolated_even_before_controller_setup() {
        let dir = std::env::current_exe().unwrap().with_extension("test-data");
        assert_eq!(settings_path(), dir.join("settings.json"));
    }

    #[test]
    fn punctuation_modes_preserve_legacy_preferences_and_round_trip() {
        assert_eq!(
            Settings::default().punctuation_mode(),
            PunctuationMode::Smart
        );
        let legacy: Settings = serde_json::from_str(r#"{"stripPunctuation":false}"#).unwrap();
        assert_eq!(legacy.punctuation_mode(), PunctuationMode::Smart);
        let mut s: Settings = serde_json::from_str(r#"{"stripPunctuation":true}"#).unwrap();
        s.sanitize();
        assert_eq!(s.punctuation_mode(), PunctuationMode::Strip);
        assert!(!s.smart_punctuation);
        for mode in [
            PunctuationMode::Smart,
            PunctuationMode::Strip,
            PunctuationMode::Preserve,
        ] {
            s.set_punctuation_mode(mode);
            let saved: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
            assert_eq!(saved.punctuation_mode(), mode);
            assert!(!(saved.strip_punctuation && saved.smart_punctuation));
        }
    }

    #[test]
    fn channel_ranking_preserves_ties_and_settings_round_trip() {
        let plugins = builtin_plugins();
        let first = &plugins[0].manifest.id;
        let other = &plugins[1].manifest.id;
        let mut s: Settings = serde_json::from_str(r#"{"autoDownloadUpdate":false}"#).unwrap();
        assert!(s.auto_sort_channels);
        assert!(s.autostart_hidden);
        assert!(Settings::default().autostart_hidden);
        assert!(Settings::default().auto_download_update);
        assert!(!s.auto_download_update);
        s.record_pick(other);
        assert_eq!(s.ordered_plugins(&plugins)[0].manifest.id, *other);
        s.record_pick(first);
        assert_eq!(s.ordered_plugins(&plugins)[0].manifest.id, *first);
        s.pick_counts.insert(other.clone(), u64::MAX);
        s.record_pick(other);
        s.auto_sort_channels = false;
        let saved: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(saved.pick_count(other), u64::MAX);
        assert_eq!(saved.ordered_plugins(&plugins)[0].manifest.id, *first);
    }

    #[test]
    fn pick_mode_defaults_to_compact_and_migrates_legacy_all_channel() {
        let legacy_json = r#"{"channel":"all","pickCompactWhileRecording":true}"#;
        let mut parsed: Settings =
            serde_json::from_str(legacy_json).expect("legacy settings parse");
        parsed.sanitize();
        assert_eq!(parsed.channel, MULTI_CHANNEL);
        assert!(parsed.is_multi());
        assert_eq!(Settings::default().pick_mode, PickMode::Compact);
        assert_eq!(parsed.pick_mode, PickMode::Compact);

        for mode in PickMode::ALL {
            let s = Settings {
                pick_mode: mode,
                ..Default::default()
            };
            let raw = serde_json::to_string(&s).unwrap();
            let back: Settings = serde_json::from_str(&raw).unwrap();
            assert_eq!(back.pick_mode, mode);
        }
    }

    #[test]
    fn appearance_scale_font_nan_and_legacy_repo_fields_sanitize() {
        let def = Settings::default();
        assert!(def.pick_click_outside_close);
        assert_eq!(def.ui_scale, 100);
        assert_eq!(def.font_size, 13);
        assert_eq!(def.font_family, "system");

        // 兼容旧版配置中遗留的 repoUrl / updateUrl 字段（反序列化时忽略）
        let legacy: Settings = serde_json::from_str(
            r#"{"repoUrl":"https://example.com/fork","updateUrl":"https://example.com/latest.json"}"#,
        )
        .expect("legacy repoUrl/updateUrl ignored");
        assert!(legacy.auto_check_update);
        assert!(legacy.auto_download_update);

        let mut bad = Settings {
            ui_scale: 250,
            font_size: 4,
            font_family: "unknown-font".into(),
            pick_click_outside_close: false,
            silence: f64::NAN,
            ..Default::default()
        };
        bad.llm.similarity_threshold = f64::INFINITY;
        bad.sanitize();
        assert_eq!(bad.ui_scale, 150);
        assert_eq!(bad.font_size, 11);
        assert_eq!(bad.font_family, "system");
        assert!(!bad.pick_click_outside_close);
        assert!((bad.silence - 1.5).abs() < 1e-6);
        assert!((bad.llm.similarity_threshold - 0.92).abs() < 1e-6);
        assert_eq!(REPO_URL, "https://github.com/OddlyLabs/OddlyVoice");

        for valid in ["system", "misans", "harmonyos", "opposans"] {
            let mut ok = Settings {
                font_family: valid.into(),
                ..Default::default()
            };
            ok.sanitize();
            assert_eq!(ok.font_family, valid);
        }
    }

    #[test]
    fn secret_encryption_round_trips_all_sensitive_fields() {
        register_secret_plugin_keys(&builtin_plugins());
        let mut s = Settings::default();
        s.llm.api_key = "sk-llm-secret".into();
        s.jev.key = "jev-secret".into();
        s.jev.pool = "https://a.example|k1|m1".into();
        s.plugin_configs
            .entry("openai-whisper".into())
            .or_default()
            .insert("apiKey".into(), "sk-whisper".into());
        s.plugin_configs
            .entry("openai-whisper".into())
            .or_default()
            .insert("model".into(), "whisper-1".into());

        s.encrypt_secrets_in_place().unwrap();
        #[cfg(windows)]
        {
            assert!(s.llm.api_key.starts_with("dpapi:"));
            assert!(s.jev.key.starts_with("dpapi:"));
            assert!(s.jev.pool.starts_with("dpapi:"));
            assert!(s.plugin_configs["openai-whisper"]["apiKey"].starts_with("dpapi:"));
        }
        assert_eq!(s.plugin_configs["openai-whisper"]["model"], "whisper-1");

        s.decrypt_secrets_in_place();
        assert_eq!(s.llm.api_key, "sk-llm-secret");
        assert_eq!(s.jev.key, "jev-secret");
        assert_eq!(s.jev.pool, "https://a.example|k1|m1");
        assert_eq!(s.plugin_configs["openai-whisper"]["apiKey"], "sk-whisper");
    }

    #[cfg(windows)]
    #[test]
    fn broken_secrets_survive_unrelated_edits_without_reaching_providers() {
        let mut s = Settings::default();
        s.llm.api_key = "dpapi:bad!".into();
        s.plugin_configs
            .entry("test".into())
            .or_default()
            .insert("apiKey".into(), "dpapi:YWJj".into());
        s.decrypt_secrets_in_place();
        assert!(s.has_locked_secrets() && s.llm.api_key.is_empty());
        assert!(s.provider_config("test")["apiKey"].is_empty());
        s.theme = "light".into();
        let mut saved = s.clone();
        saved.encrypt_secrets_in_place().unwrap();
        assert_eq!(saved.llm.api_key, "dpapi:bad!");
        assert_eq!(saved.plugin_configs["test"]["apiKey"], "dpapi:YWJj");
        s.llm.api_key = "new-key".into();
        s.encrypt_secrets_in_place().unwrap();
        assert_eq!(pf::unprotect_secret(&s.llm.api_key).unwrap(), "new-key");
    }

    #[test]
    fn mic_preroll_defaults_true_for_legacy_json() {
        let legacy: Settings = serde_json::from_str(r#"{"mic":""}"#).unwrap();
        assert!(legacy.mic_preroll);
        let disabled: Settings = serde_json::from_str(r#"{"micPreroll":false}"#).unwrap();
        assert!(!disabled.mic_preroll);
    }

    #[test]
    fn sanitizing_is_idempotent_and_never_adds_multi_channel_recipients() {
        let plugins = builtin_plugins();
        for enabled in 0..(1usize << plugins.len()) {
            for removed in 0..(1usize << plugins.len()) {
                let remaining: Vec<_> = plugins
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| removed & (1 << i) == 0)
                    .map(|(_, p)| p.clone())
                    .collect();
                let mut s = Settings {
                    channel: "all".into(),
                    multi: vec!["missing".into()],
                    plugin_sources: vec!["  ".into(), " a ".into(), "a".into(), "b".into()],
                    ..Default::default()
                };
                let mut expected = Vec::new();
                for (i, p) in plugins.iter().enumerate().rev() {
                    if enabled & (1 << i) != 0 {
                        s.multi
                            .extend([p.manifest.id.clone(), p.manifest.id.clone()]);
                        if removed & (1 << i) == 0 {
                            expected.push(p.manifest.id.clone());
                        }
                    }
                }
                s.sanitize_with_plugins(&remaining);
                assert_eq!(s.multi, expected);
                assert_eq!(s.plugin_sources, ["a", "b"]);
                let once = serde_json::to_value(&s).unwrap();
                s.sanitize_with_plugins(&remaining);
                assert_eq!(serde_json::to_value(&s).unwrap(), once);
            }
        }
    }
}
