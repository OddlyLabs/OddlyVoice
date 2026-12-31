use crate::hotkey::HotEvent;
use crate::settings::{Combo, Settings, Shortcut};
use crate::{activity::SentActivity, history::HistorySnapshot};
use oddly_core::audio::Recorder;
use oddly_core::jev::JevPickResult;
use oddly_core::llm::{FusionOutcome, LlmTestResult};
use oddly_core::plugin::{InstalledPlugin, PendingPluginImport, PluginIndex};
use oddly_platform::{PasteOutcome, Rect, Special};
use std::borrow::Cow;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowState {
    Listen,
    Wait,
    Final,
    Error,
    Skip,
}

#[derive(Clone, Debug)]
pub struct Row {
    #[allow(dead_code)]
    pub provider_id: String,
    pub provider_name: String,
    pub provider_short: String,
    pub provider_icon: String,
    pub requires_login: bool,
    pub text: String,
    /// 预先在定稿瞬间计算好的草稿→定稿修订高亮分段，避免 UI 每帧重算 LCS DP
    pub diff_segs: Vec<(String, bool)>,
    pub state: RowState,
    pub ms: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FinalizedState {
    Idle,
    Busy,
    Ready,
    Skipped,
    Failed,
}

#[derive(Clone, Debug)]
pub struct FinalizedRow {
    pub state: FinalizedState,
    pub text: String,
    pub note: String,
    pub ms: Option<u64>,
    pub source_provider: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum JevStatus {
    #[default]
    Idle,
    Busy,
    /// 模型把握不足或本地分歧较大，已自动高亮推荐项待用户一键确认
    LowConfidence,
    Failed,
}

#[derive(Clone, Debug)]
pub struct PickHistoryView {
    pub enabled: bool,
    pub items: HistorySnapshot,
    pub sel: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HoverTarget {
    Row(usize),
    Final,
}

#[derive(Clone, Debug, Default)]
pub struct PickModel {
    pub session: u64,
    pub visible: bool,
    pub expanded: bool,
    pub recording: bool,
    pub draft: bool,
    /// 当前会话是否处于「按住悬停 · 松手即选」模式
    pub hover_release: bool,
    /// 鼠标锚点（物理像素）：按住录音瞬间捕获一次并定住，悬停拖动过程中浮窗不漂移
    pub hover_anchor: Option<(f64, f64)>,
    /// 鼠标当前悬停的候选目标
    pub hovered: Option<HoverTarget>,
    /// 松手时已锁定悬停行、正等待该行最后几百毫秒定稿后自动上屏
    pub locked_pending: bool,
    pub can_retry_llm: bool,
    /// 当前长按录音键名称（如「右 Alt」），用于底部提示
    pub hold_key_name: String,
    pub rows: Vec<Row>,
    pub sel: usize,
    pub sel_final: bool,
    pub finalized: Option<FinalizedRow>,
    pub jev: JevStatus,
    pub history: Option<PickHistoryView>,
    #[allow(dead_code)]
    pub shake_row: Option<usize>,
    pub caret: Option<Rect>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HudKind {
    Hidden,
    Listen,
    Wait,
    Error,
    Info,
}

#[derive(Clone, Debug)]
pub struct HudModel {
    pub kind: HudKind,
    pub text: String,
    #[allow(dead_code)]
    pub provider_id: String,
    pub provider_name: String,
    pub provider_icon: String,
}

impl Default for HudModel {
    fn default() -> Self {
        Self {
            kind: HudKind::Hidden,
            text: String::new(),
            provider_id: "system-speech".into(),
            provider_name: "系统语音".into(),
            provider_icon: "microphone".into(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CompareModel {
    pub active: bool,
    pub recording: bool,
    pub started_at: Option<Instant>,
    pub rows: Vec<Row>,
}

/// 推送给 GPUI 前端的实时事件
#[derive(Clone, Debug)]
pub enum UiEvent {
    Timing(crate::timing::Sample),
    ControllerStopped,
    HookStatus(bool),
    PluginInstallFinished(Result<Box<InstalledPlugin>, String>),
    PluginBatchInstallFinished {
        installed: Vec<InstalledPlugin>,
        failed: Vec<(PendingPluginImport, String)>,
    },
    Level(f32),
    Hud(HudModel),
    Pick(PickModel),
    Compare(CompareModel),
    History(HistorySnapshot),
    SentActivity(SentActivity),
    Microphones(Vec<String>),
    MeterError(Option<String>),
    UpdateStatus(crate::updater::UpdateState),
    RequestRestartForUpdate,
    RestartChecked {
        rev: u64,
        result: Result<(), String>,
    },
    SettingsChanged {
        rev: u64,
        settings: Box<Settings>,
    },
    PluginsChanged {
        plugins: Vec<InstalledPlugin>,
        status_msg: String,
    },
    PluginPreviewReady(Result<Box<PendingPluginImport>, String>),
    LocalBatchImportFinished(oddly_core::plugin::LocalBatchImportResult),
    PluginIndexLoaded {
        url: String,
        res: Result<PluginIndex, String>,
        from_import: bool,
    },
    BatchPluginInstallFinished {
        installed: Vec<InstalledPlugin>,
        errors: Vec<String>,
    },
    BrowserConnectionChanged,
    PluginTestFinished {
        request_id: u64,
        provider_id: String,
        res: Result<oddly_core::plugin::PluginTestResult, String>,
    },
    RecordedTap {
        session: u64,
        #[allow(dead_code)]
        shortcut: Option<Shortcut>,
    },
    RecordedHold {
        session: u64,
        #[allow(dead_code)]
        combo: Option<Combo>,
    },
    LlmTestFinished {
        request_id: u64,
        res: Result<LlmTestResult, String>,
    },
    JevTestFinished {
        request_id: u64,
        res: Result<JevPickResult, String>,
    },
    FontDownloadProgress {
        font_id: String,
        progress: f32,
        detail: String,
    },
    FontDownloadFinished {
        font_id: String,
        res: Result<Vec<Cow<'static, [u8]>>, String>,
    },
    /// 后台异步读取完已下载的非激活字体包，回主线程注册进 GPUI
    FontPacksReady(Vec<(String, Vec<Cow<'static, [u8]>>)>),
    Tray(crate::tray::TrayAction),
    SettingsSaved {
        rev: u64,
        result: Result<(), &'static str>,
    },
    DraftText {
        id: u64,
        text: String,
    },
    RecoverDraft(String),
    ClearRecovery,
    DraftActive(bool),
}

pub enum Msg {
    SetTiming(Option<u64>),
    #[cfg(test)]
    SimulatedFailure,
    Hot(HotEvent),
    /// 每次续录都有独立轮次，丢弃上一段迟到的电平。
    RecLevel {
        recorder_gen: u64,
        level: f32,
    },
    /// 音频设置页空闲电平表电平
    MeterLevel(f32),
    Partial {
        generation: u64,
        provider_id: String,
        seg: usize,
        text: Arc<str>,
    },
    Done {
        generation: u64,
        provider_id: String,
        seg: usize,
        res: Result<String, String>,
    },
    Timeout {
        token: u64,
    },
    PostWaitExpired {
        generation: u64,
        post_gen: u64,
    },
    LlmDelta {
        generation: u64,
        post_gen: u64,
        text: String,
    },
    LlmDone {
        generation: u64,
        post_gen: u64,
        res: Result<FusionOutcome, String>,
    },
    JevDone {
        generation: u64,
        post_gen: u64,
        res: Result<JevPickResult, String>,
        cand_rows: Vec<usize>,
        fallback_row: Option<usize>,
    },
    PickExpand(bool),
    PickChoose(u64, usize),
    PickChooseFinal(u64),
    PickRetryLlm(u64),
    PickHistory(u64, u64),
    PickHoverEnter(u64, HoverTarget),
    PickHoverLeave(u64, HoverTarget),
    PickKey(Special),
    Pause,
    Unpause,
    DraftToggle,
    DraftCancel,
    CompareToggle,
    CompareStop,
    Meter(bool),
    RefreshMeter,
    MeterStarted {
        token: u64,
        res: Result<Recorder, String>,
    },
    MicrophonesChanged(Vec<String>),
    CheckRestart {
        rev: u64,
        result: Result<(), String>,
    },
    CancelRestart,
    ClearHistory,
    DraftFinished {
        id: u64,
        inserted: bool,
    },
    HistoryLimitChanged,
    SettingsUpdated {
        rev: u64,
        settings: Box<Settings>,
    },
    PluginsUpdated(Vec<InstalledPlugin>),
    HudAutoHide {
        token: u64,
    },
    RecorderStarted {
        generation: u64,
        recorder_gen: u64,
        is_resume: bool,
        res: Result<Recorder, String>,
    },
    StandbyStarted {
        token: u64,
        mic_setting: String,
        res: Result<Option<Recorder>, String>,
    },
    SpeculativeStarted {
        token: u64,
        mic_setting: String,
        res: Result<Recorder, String>,
    },
    SpeculativeTimeout {
        token: u64,
    },
    PickCaretReady {
        generation: u64,
        caret: Rect,
    },
    PasteFinished {
        history_epoch: u64,
        new_dictation: bool,
        text: String,
        provider_id: String,
        outcome: PasteOutcome,
    },
}
