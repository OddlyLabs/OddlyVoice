use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock, RwLock};
use url::Url;

pub use crate::util::is_loopback_host;

pub const MULTI_PROVIDER_ID: &str = "multi";
pub(crate) const MAX_MANIFEST_BYTES: usize = 512 * 1024;
pub const MAX_PLUGIN_ICON_SVG_BYTES: usize = 16 * 1024;
const MAX_CACHED_PLUGIN_SVGS: usize = 512;
pub(crate) const USER_AGENT: &str = "OddlyVoice-OVPP/1.0";

const BUILTIN_MIC_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9 5a3 3 0 0 1 6 0v5a3 3 0 0 1 -6 0z"/><path d="M5 10a7 7 0 0 0 14 0"/><path d="M8 21h8"/><path d="M12 17v4"/></svg>"#;
const BUILTIN_CLOUD_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M6.657 18c-2.572 0 -4.657 -2.007 -4.657 -4.483c0 -2.475 2.085 -4.482 4.657 -4.482c.393 -1.762 1.794 -3.2 3.675 -3.773c1.88 -.572 3.956 -.193 5.444 1c1.488 1.19 2.162 3.007 1.77 4.769h.99c1.913 0 3.464 1.56 3.464 3.486c0 1.927 -1.551 3.487 -3.465 3.487h-11.878"/></svg>"#;
const BUILTIN_CPU_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="5" y="5" width="14" height="14" rx="2"/><rect x="9" y="9" width="6" height="6" rx="1"/><path d="M3 10h2m-2 4h2m14 -4h2m-2 4h2M10 3v2m4 -2v2m-4 14v2m4 -2v2"/></svg>"#;
const BUILTIN_WORLD_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M3.6 9h16.8M3.6 15h16.8"/><path d="M11.5 3a17 17 0 0 0 0 18"/><path d="M12.5 3a17 17 0 0 1 0 18"/></svg>"#;

static PLUGIN_SVG_STORE: OnceLock<RwLock<HashMap<String, Arc<[u8]>>>> = OnceLock::new();

/// 注册一段已通过安全校验的单色 SVG 到进程内存缓存，返回 16 位内容哈希作为稳定资源键
pub fn register_plugin_svg(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    validate_icon_svg(trimmed).ok()?;
    let hash = sha256_hex(trimmed.as_bytes())[..16].to_string();
    let store = PLUGIN_SVG_STORE.get_or_init(|| RwLock::new(HashMap::new()));
    {
        let guard = store.read().unwrap_or_else(|e| e.into_inner());
        if guard.contains_key(&hash) {
            return Some(hash);
        }
    }
    let mut guard = store.write().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_CACHED_PLUGIN_SVGS && !guard.contains_key(&hash) {
        guard.clear();
    }
    guard
        .entry(hash.clone())
        .or_insert_with(|| Arc::from(trimmed.as_bytes()));
    Some(hash)
}

/// 按内容哈希读取已注册的插件单色 SVG 字节
pub fn lookup_plugin_svg(hash: &str) -> Option<Arc<[u8]>> {
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let store = PLUGIN_SVG_STORE.get()?;
    store
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(hash)
        .cloned()
}

/// 插件连通性与延迟测试结果
#[derive(Clone, Debug)]
pub struct PluginTestResult {
    pub provider_id: String,
    pub ms: u64,
    pub detail: String,
}

/// 插件配置表单字段类型
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ConfigFieldType {
    #[default]
    Text,
    Secret,
    Url,
    Number,
    Boolean,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigField {
    pub key: String,
    pub label: String,
    #[serde(default, rename = "type")]
    pub field_type: ConfigFieldType,
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default)]
    pub required: bool,
}

/// 插件权限声明（安装前向用户展示，运行时由 Rust 宿主层强制校验）
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPermissions {
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub local_exec: bool,
}

/// WebSocket 流式音频分片编码方式
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum WsAudioMode {
    /// 直接发送 16kHz / 16-bit LE / mono 原始 PCM 二进制帧
    #[default]
    BinaryPcm,
    /// 将 PCM16 Base64 后填入 JSON 文本帧（配合 `audioTemplate`，占位符 `{{audio}}`）
    JsonBase64,
}

fn default_text_path() -> String {
    "text".into()
}
fn default_chunk_ms() -> u32 {
    40
}
fn default_partial_type() -> String {
    "partial".into()
}
fn default_final_type() -> String {
    "final".into()
}
fn default_error_type() -> String {
    "error".into()
}
fn default_error_path() -> String {
    "error".into()
}

/// Entire recordings use the same shared 16 kHz mono WAV. PCM skips its fixed header.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "encoding", rename_all = "kebab-case")]
pub enum HttpBody {
    Wav,
    Pcm16,
    #[serde(rename_all = "camelCase")]
    JsonBase64 {
        audio_template: String,
        #[serde(default)]
        raw_pcm: bool,
    },
    #[serde(rename_all = "camelCase")]
    Multipart {
        audio_field: String,
        #[serde(default)]
        fields: BTreeMap<String, String>,
    },
}

/// 开放标准传输协议定义
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "kebab-case")]
pub enum TransportSpec {
    /// OpenAI Audio API 标准：`POST /v1/audio/transcriptions` (multipart/form-data WAV)
    #[serde(
        rename = "openai-http",
        alias = "open-ai-http",
        rename_all = "camelCase"
    )]
    OpenAiHttp {
        url: String,
        #[serde(default)]
        api_key: String,
        #[serde(default)]
        model: String,
        #[serde(default)]
        language: String,
        #[serde(default)]
        prompt: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default = "default_text_path")]
        text_path: String,
    },
    /// Non-OpenAI POST endpoints, including hosted gateways and local SDK servers.
    #[serde(rename_all = "camelCase")]
    HttpAudio {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(flatten)]
        body: HttpBody,
        #[serde(default = "default_text_path")]
        text_path: String,
        #[serde(default)]
        error_path: String,
    },
    WebSpeech {
        #[serde(default)]
        language: String,
    },
    /// 标准流式 WebSocket 语音协议
    #[serde(rename_all = "camelCase")]
    WsStream {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default)]
        start_message: Option<String>,
        #[serde(default)]
        audio_mode: WsAudioMode,
        #[serde(default)]
        audio_template: Option<String>,
        #[serde(default = "default_chunk_ms")]
        chunk_ms: u32,
        #[serde(default)]
        end_message: Option<String>,
        #[serde(default)]
        type_path: Option<String>,
        #[serde(default = "default_partial_type")]
        partial_type: String,
        #[serde(default = "default_final_type")]
        final_type: String,
        #[serde(default = "default_error_type")]
        error_type: String,
        #[serde(default)]
        partial_path: Option<String>,
        #[serde(default)]
        final_path: Option<String>,
        #[serde(default = "default_error_path")]
        error_path: String,
        #[serde(default)]
        append_partials: bool,
        /// 多句流式模式（如 Deepgram `is_final: true`）：收到 `finalType` 时将当前段追加提交而不立刻断开，直到流结束
        #[serde(default)]
        commit_on_final: bool,
    },
    /// Wyoming 开源语音协议 over TCP（Home Assistant / Rhasspy / Faster-Whisper / Sherpa-ONNX 标准）
    #[serde(rename_all = "camelCase")]
    WyomingTcp {
        host: String,
        port: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        language: String,
        #[serde(default = "default_chunk_ms")]
        chunk_ms: u32,
    },
    /// Wyoming 开源语音协议 over 本地子进程 Stdin/Stdout
    #[serde(rename_all = "camelCase")]
    WyomingStdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default)]
        name: String,
        #[serde(default)]
        language: String,
        #[serde(default = "default_chunk_ms")]
        chunk_ms: u32,
        /// 是否常驻复用本地子进程（避免 Python / Whisper 模型每次热键冷启动）
        #[serde(default)]
        keep_alive: bool,
    },
    /// 操作系统原生语音识别（Windows SAPI 5 离线听写 / macOS Speech.framework）
    #[serde(rename_all = "camelCase")]
    SystemSpeech {
        #[serde(default)]
        language: String,
    },
}

impl TransportSpec {
    pub fn protocol_label(&self) -> &'static str {
        match self {
            Self::OpenAiHttp { .. } => "OpenAI HTTP",
            Self::HttpAudio { .. } => "HTTP Audio",
            Self::WebSpeech { .. } => "Web Speech",
            Self::WsStream { .. } => "流式 WebSocket",
            Self::WyomingTcp { .. } => "Wyoming TCP",
            Self::WyomingStdio { .. } => "Wyoming Stdio",
            Self::SystemSpeech { .. } => "系统原生",
        }
    }

    pub fn is_streaming(&self) -> bool {
        !matches!(self, Self::OpenAiHttp { .. } | Self::HttpAudio { .. })
    }

    pub fn requires_local_exec(&self) -> bool {
        matches!(self, Self::WyomingStdio { .. })
    }

    pub fn requires_network(&self) -> bool {
        !matches!(
            self,
            Self::WyomingStdio { .. } | Self::SystemSpeech { .. } | Self::WebSpeech { .. }
        )
    }

    /// 检查本地命令是否使用配置模板占位符（用于安全审查弹窗额外提示）
    pub fn has_templated_command(&self) -> bool {
        matches!(
            self,
            Self::WyomingStdio { command, .. } if command.contains("{{config.") || command.contains("{{uuid}}")
        )
    }
}

/// 需用户另行选定，才可接收其他渠道文本。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextSelection {
    pub url: String,
    pub model: String,
    #[serde(default)]
    pub api_key: String,
}

/// 统一插件清单（`.ovp.json`）
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderManifest {
    pub ovpp: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub short_name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// 是否需要账号登录（用于渠道列表、托盘与插件目录显式标注「需登录」）
    #[serde(default)]
    pub requires_login: bool,
    #[serde(default)]
    pub icon: Option<String>,
    /// Required embedded monochrome SVG icon (`<svg ... viewBox="...">...</svg>`).
    #[serde(default)]
    pub icon_svg: String,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub permissions: PluginPermissions,
    #[serde(default)]
    pub config_schema: Vec<ConfigField>,
    pub transport: TransportSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_selection: Option<TextSelection>,
}

fn default_version() -> String {
    "1.0.0".into()
}

impl ProviderManifest {
    pub fn display_short(&self) -> &str {
        if self.short_name.trim().is_empty() {
            &self.name
        } else {
            &self.short_name
        }
    }

    pub fn icon_glyph(&self) -> &str {
        let fallback = match self.transport {
            TransportSpec::OpenAiHttp { .. } | TransportSpec::HttpAudio { .. } => "cloud",
            TransportSpec::WebSpeech { .. } => "world",
            TransportSpec::WsStream { .. } => "puzzle",
            TransportSpec::WyomingTcp { .. } => "world",
            TransportSpec::WyomingStdio { .. } => "terminal",
            TransportSpec::SystemSpeech { .. } => "microphone",
        };
        canonical_icon_glyph(self.icon.as_deref(), fallback)
    }

    /// Stable key used by all plugin icon renderers.
    /// Valid embedded monochrome SVGs encode `svg:{hash16}|{fallback}` for zero-I/O rendering.
    pub fn icon_key(&self) -> String {
        let fallback = self.icon_glyph();
        if let Some(hash) = register_plugin_svg(&self.icon_svg) {
            return format!("svg:{hash}|{fallback}");
        }
        fallback.to_string()
    }

    pub fn default_config(&self) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        for f in &self.config_schema {
            if !f.default.is_empty() {
                m.insert(f.key.clone(), f.default.clone());
            }
        }
        m
    }

    /// 检查用户配置是否满足必填字段，返回首个缺失字段的提示（零克隆引用版本）
    pub fn missing_required_field_opt(
        &self,
        cfg: Option<&BTreeMap<String, String>>,
    ) -> Option<String> {
        for f in &self.config_schema {
            if !f.required && f.field_type != ConfigFieldType::Boolean {
                continue;
            }
            let val = cfg
                .and_then(|m| m.get(&f.key))
                .map(String::as_str)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| (!f.default.trim().is_empty()).then_some(f.default.as_str()));
            if val.is_none() {
                return Some(format!("未配置「{}」", f.label));
            }
            if f.field_type == ConfigFieldType::Boolean && !matches!(val, Some("true" | "false")) {
                return Some(format!("「{}」开关值无效", f.label));
            }
        }
        None
    }

    /// 检查用户配置是否满足必填字段，返回首个缺失字段的提示
    pub fn missing_required_field(&self, cfg: &BTreeMap<String, String>) -> Option<String> {
        self.missing_required_field_opt(Some(cfg))
    }

    /// 判断渠道是否需要用户账号登录（支持清单显式声明 `requiresLogin: true`，并兼容已有外置桥接清单）
    pub fn needs_login(&self) -> bool {
        if self.requires_login {
            return true;
        }
        if self.tags.iter().any(|t| {
            let lower = t.to_ascii_lowercase();
            t.contains("需登录")
                || t.contains("需要登录")
                || lower == "login"
                || lower == "requires-login"
        }) {
            return true;
        }
        if self.description.contains("登录")
            || self.description.contains("accounts.json")
            || self.description.contains("Cookie")
        {
            return true;
        }
        false
    }
}

/// 已注册的提供商条目（内置标准模板或用户导入插件）
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPlugin {
    pub manifest: ProviderManifest,
    pub builtin: bool,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub approved_local_exec: bool,
    #[serde(default)]
    pub installed_at: u64,
}

/// 导入前安全审查预览对象
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPluginImport {
    pub manifest: ProviderManifest,
    pub source_url: Option<String>,
    pub source_label: String,
    pub raw_json: String,
    pub sha256: String,
    pub already_installed: bool,
}

/// 插件源目录（Repository Index JSON）
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginIndex {
    pub ovpp_index: u32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub plugins: Vec<PluginIndexEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginIndexEntry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub short_name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub protocol: String,
    /// Optional built-in icon glyph fallback. When omitted, the glyph follows the protocol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Optional embedded monochrome SVG icon for direct preview in plugin source lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_svg: Option<String>,
    #[serde(default)]
    pub description: String,
    pub url: String,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub requires_login: bool,
}

impl PluginIndexEntry {
    pub fn icon_glyph(&self) -> &str {
        let fallback = match self.protocol.as_str() {
            "openai-http" => "cloud",
            "wyoming-tcp" => "world",
            "wyoming-stdio" => "terminal",
            "system-speech" => "microphone",
            "web-speech" => "world",
            "http-audio" => "cloud",
            _ => "puzzle",
        };
        canonical_icon_glyph(self.icon.as_deref(), fallback)
    }

    /// Stable key used by all plugin icon renderers.
    /// Entries embedding `iconSvg` encode `svg:{hash16}|{fallback}` for immediate list preview.
    pub fn icon_key(&self) -> String {
        let fallback = self.icon_glyph();
        if let Some(hash) = self.icon_svg.as_deref().and_then(register_plugin_svg) {
            return format!("svg:{hash}|{fallback}");
        }
        fallback.to_string()
    }

    pub fn needs_login(&self) -> bool {
        if self.requires_login {
            return true;
        }
        if self.description.contains("登录")
            || self.description.contains("accounts.json")
            || self.description.contains("Cookie")
        {
            return true;
        }
        false
    }
}

/// Provider icons use a small, stable subset of the embedded Tabler icon set.
/// Aliases keep older manifests compatible, and unknown names use the transport default.
fn canonical_icon_glyph(icon: Option<&str>, fallback: &str) -> &'static str {
    match icon.map(str::trim).filter(|name| !name.is_empty()) {
        Some("bolt") => "bolt",
        Some("cloud") => "cloud",
        Some("cpu") => "cpu",
        Some("microphone") => "microphone",
        Some("puzzle" | "plug") => "puzzle",
        Some("sparkles") => "sparkles",
        Some("terminal") => "terminal",
        Some("world" | "server") => "world",
        _ => match fallback {
            "bolt" => "bolt",
            "cloud" => "cloud",
            "cpu" => "cpu",
            "microphone" => "microphone",
            "sparkles" => "sparkles",
            "terminal" => "terminal",
            "world" => "world",
            _ => "puzzle",
        },
    }
}

/// 本地多文件 / 文件夹批量导入结果
#[derive(Clone, Debug, Default)]
pub struct LocalBatchImportResult {
    pub pending_review: Vec<PendingPluginImport>,
    pub local_indices: Vec<(String, PluginIndex)>,
    pub errors: Vec<String>,
}

/// 智能 URL / 本地路径拉取结果：自动区分单个 `.ovp.json` 插件与 `index.json` 插件源目录
#[derive(Clone, Debug)]
pub enum SmartUrlPayload {
    Single(Box<PendingPluginImport>),
    Index(PluginIndex),
}

// ===== 内置开放标准模板（零厂商私钥、零私有逆向接口，进程级缓存） =====

pub fn builtin_plugins() -> Vec<InstalledPlugin> {
    static BUILTINS: OnceLock<Vec<InstalledPlugin>> = OnceLock::new();
    BUILTINS
        .get_or_init(|| {
            let language_field = || ConfigField {
                key: "language".into(),
                label: "语言（可选）".into(),
                field_type: ConfigFieldType::Text,
                default: "zh".into(),
                placeholder: "zh".into(),
                required: false,
            };
            let list =
                vec![
                ProviderManifest {
                    ovpp: 1,
                    id: "system-speech".into(),
                    name: if cfg!(target_os = "macos") {
                        "系统自带语音识别（macOS）".into()
                    } else if cfg!(windows) {
                        "系统自带语音识别（Windows）".into()
                    } else {
                        "系统自带语音识别".into()
                    },
                    short_name: "系统语音".into(),
                    version: "1.0.0".into(),
                    description: "使用系统语音包，语言留空时跟随系统。".into(),
                    tags: vec!["系统原生".into(), "免配置".into(), "流式".into()],
                    requires_login: false,
                    icon: Some("microphone".into()),
                    icon_svg: BUILTIN_MIC_SVG.into(),
                    homepage: None,
                    permissions: PluginPermissions {
                        domains: vec![],
                        local_exec: false,
                    },
                    config_schema: vec![ConfigField {
                        key: "language".into(),
                        label: "识别语言（可选）".into(),
                        field_type: ConfigFieldType::Text,
                        default: String::new(),
                        placeholder: "zh-CN / en-US（留空跟随系统默认）".into(),
                        required: false,
                    }],
                    text_selection: None,
                    transport: TransportSpec::SystemSpeech {
                        language: "{{config.language}}".into(),
                    },
                },
                ProviderManifest {
                    ovpp: 1,
                    id: "openai-whisper".into(),
                    name: "OpenAI Whisper（官方兼容）".into(),
                    short_name: "Whisper".into(),
                    version: "1.0.0".into(),
                    description: "填写完整转写地址，以及对应服务的密钥和模型。".into(),
                    tags: vec!["开放标准".into(), "OpenAI API".into(), "推荐".into()],
                    requires_login: false,
                    icon: Some("cloud".into()),
                    icon_svg: BUILTIN_CLOUD_SVG.into(),
                    homepage: Some("https://platform.openai.com/docs/guides/speech-to-text".into()),
                    permissions: PluginPermissions {
                        domains: vec![
                            "api.openai.com".into(),
                            "api.groq.com".into(),
                            "api.siliconflow.cn".into(),
                            "127.0.0.1".into(),
                            "localhost".into(),
                        ],
                        local_exec: false,
                    },
                    config_schema: vec![
                        ConfigField {
                            key: "baseUrl".into(),
                            label: "接口地址".into(),
                            field_type: ConfigFieldType::Url,
                            default: "https://api.openai.com/v1/audio/transcriptions".into(),
                            placeholder: "https://api.openai.com/v1/audio/transcriptions".into(),
                            required: true,
                        },
                        ConfigField {
                            key: "apiKey".into(),
                            label: "API Key".into(),
                            field_type: ConfigFieldType::Secret,
                            default: String::new(),
                            placeholder: "sk-...（官方或兼容平台密钥）".into(),
                            required: true,
                        },
                        ConfigField {
                            key: "model".into(),
                            label: "模型名称".into(),
                            field_type: ConfigFieldType::Text,
                            default: "whisper-1".into(),
                            placeholder: "whisper-1 / whisper-large-v3-turbo".into(),
                            required: true,
                        },
                        ConfigField {
                            key: "language".into(),
                            label: "语言（可选）".into(),
                            field_type: ConfigFieldType::Text,
                            default: "zh".into(),
                            placeholder: "zh / en".into(),
                            required: false,
                        },
                    ],
                    text_selection: None,
                    transport: TransportSpec::OpenAiHttp {
                        url: "{{config.baseUrl}}".into(),
                        api_key: "{{config.apiKey}}".into(),
                        model: "{{config.model}}".into(),
                        language: "{{config.language}}".into(),
                        prompt: String::new(),
                        headers: BTreeMap::new(),
                        text_path: "text".into(),
                    },
                },
                ProviderManifest {
                    ovpp: 1,
                    id: "local-whisper".into(),
                    name: "本地 Whisper / SenseVoice HTTP".into(),
                    short_name: "本地 HTTP".into(),
                    version: "1.0.0".into(),
                    description: "请先启动本机兼容服务，地址需包含转写路径。".into(),
                    tags: vec!["本机离线".into(), "OpenAI API".into()],
                    requires_login: false,
                    icon: Some("cpu".into()),
                    icon_svg: BUILTIN_CPU_SVG.into(),
                    homepage: Some("https://github.com/ggml-org/whisper.cpp".into()),
                    permissions: PluginPermissions {
                        domains: vec!["127.0.0.1".into(), "localhost".into(), "::1".into()],
                        local_exec: false,
                    },
                    config_schema: vec![
                        ConfigField {
                            key: "baseUrl".into(),
                            label: "本地接口地址".into(),
                            field_type: ConfigFieldType::Url,
                            default: "http://127.0.0.1:8080/v1/audio/transcriptions".into(),
                            placeholder: "http://127.0.0.1:8080/v1/audio/transcriptions".into(),
                            required: true,
                        },
                        ConfigField {
                            key: "model".into(),
                            label: "模型名（可选）".into(),
                            field_type: ConfigFieldType::Text,
                            default: "whisper-1".into(),
                            placeholder: "whisper-1".into(),
                            required: false,
                        },
                        language_field(),
                    ],
                    text_selection: None,
                    transport: TransportSpec::OpenAiHttp {
                        url: "{{config.baseUrl}}".into(),
                        api_key: String::new(),
                        model: "{{config.model}}".into(),
                        language: "{{config.language}}".into(),
                        prompt: String::new(),
                        headers: BTreeMap::new(),
                        text_path: "text".into(),
                    },
                },
                ProviderManifest {
                    ovpp: 1,
                    id: "wyoming-local".into(),
                    name: "Wyoming 开源语音服务".into(),
                    short_name: "Wyoming".into(),
                    version: "1.0.0".into(),
                    description: "连接本机 Wyoming 语音服务，模型留空时由服务选择。".into(),
                    tags: vec!["开源标准".into(), "Wyoming".into(), "流式".into()],
                    requires_login: false,
                    icon: Some("world".into()),
                    icon_svg: BUILTIN_WORLD_SVG.into(),
                    homepage: Some("https://github.com/rhasspy/wyoming".into()),
                    permissions: PluginPermissions {
                        domains: vec!["127.0.0.1".into(), "localhost".into(), "::1".into()],
                        local_exec: false,
                    },
                    config_schema: vec![
                        ConfigField {
                            key: "host".into(),
                            label: "服务主机".into(),
                            field_type: ConfigFieldType::Text,
                            default: "127.0.0.1".into(),
                            placeholder: "127.0.0.1".into(),
                            required: true,
                        },
                        ConfigField {
                            key: "port".into(),
                            label: "端口".into(),
                            field_type: ConfigFieldType::Number,
                            default: "10300".into(),
                            placeholder: "10300".into(),
                            required: true,
                        },
                        ConfigField {
                            key: "name".into(),
                            label: "模型 / 通道名（可选）".into(),
                            field_type: ConfigFieldType::Text,
                            default: String::new(),
                            placeholder: "留空使用服务端默认模型".into(),
                            required: false,
                        },
                        language_field(),
                    ],
                    text_selection: None,
                    transport: TransportSpec::WyomingTcp {
                        host: "{{config.host}}".into(),
                        port: "{{config.port}}".into(),
                        name: "{{config.name}}".into(),
                        language: "{{config.language}}".into(),
                        chunk_ms: default_chunk_ms(),
                    },
                },
                ProviderManifest {
                    ovpp: 1,
                    id: "web-speech".into(),
                    name: "浏览器语音识别".into(),
                    short_name: "浏览器".into(),
                    version: "1.1.0".into(),
                    description:
                        "连接支持音轨输入的浏览器并保持标签页开启。浏览器可能将音频发往其语音服务。"
                            .into(),
                    tags: vec!["浏览器".into()],
                    requires_login: false,
                    icon: Some("world".into()),
                    icon_svg: BUILTIN_WORLD_SVG.into(),
                    homepage: None,
                    permissions: PluginPermissions::default(),
                    config_schema: vec![ConfigField {
                        key: "language".into(),
                        label: "语言".into(),
                        field_type: ConfigFieldType::Text,
                        default: "zh-CN".into(),
                        placeholder: "zh-CN / en-US".into(),
                        required: false,
                    }, ConfigField {
                        key: "localOnly".into(),
                        label: "仅本机识别".into(),
                        field_type: ConfigFieldType::Boolean,
                        default: "false".into(),
                        placeholder: String::new(),
                        required: false,
                    }],
                    text_selection: None,
                    transport: TransportSpec::WebSpeech {
                        language: "{{config.language}}".into(),
                    },
                },
            ];

            list.into_iter()
                .map(|manifest| {
                    let raw = serde_json::to_vec(&manifest).unwrap_or_default();
                    InstalledPlugin {
                        manifest,
                        builtin: true,
                        source_url: None,
                        sha256: sha256_hex(&raw),
                        approved_local_exec: false,
                        installed_at: 0,
                    }
                })
                .collect()
        })
        .clone()
}

pub fn is_builtin_id(id: &str) -> bool {
    matches!(
        id,
        "system-speech" | "openai-whisper" | "local-whisper" | "wyoming-local" | "web-speech"
    )
}

// ===== 校验与域名白名单 =====

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

pub fn validate_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 48 {
        bail!("插件 ID 长度需在 1–48 个字符之间");
    }
    if matches!(id, "all" | "multi" | "none") {
        bail!("插件 ID「{id}」为系统保留字，请更换");
    }
    let mut chars = id.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        bail!("插件 ID 必须以小写字母或数字开头");
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        bail!("插件 ID 仅允许小写字母、数字、连字符(-)和下划线(_)");
    }
    Ok(())
}

fn has_inline_event_attr(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 4 < bytes.len() {
        if bytes[i].is_ascii_whitespace() && bytes[i + 1] == b'o' && bytes[i + 2] == b'n' {
            let mut j = i + 3;
            while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                j += 1;
            }
            if j > i + 3 {
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'=' {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// 校验插件清单内嵌的单色 SVG 图标：强制非空、限长、带 `viewBox`，并阻断脚本/外链/实体注入
pub fn validate_icon_svg(raw: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("插件清单必须内置 iconSvg（单色 SVG 图标）");
    }
    if trimmed.len() > MAX_PLUGIN_ICON_SVG_BYTES {
        bail!(
            "插件 iconSvg 体积超过 {}KB 上限",
            MAX_PLUGIN_ICON_SVG_BYTES / 1024
        );
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("<svg ") || lower.starts_with("<svg>")) || !lower.ends_with("</svg>") {
        bail!("插件 iconSvg 必须是完整的 <svg ...>...</svg> 标签");
    }
    if !lower.contains("viewbox=") {
        bail!("插件 iconSvg 必须声明 viewBox 属性以支持多尺寸缩放");
    }
    let scrubbed = lower
        .replace("\"http://www.w3.org/2000/svg\"", "")
        .replace("'http://www.w3.org/2000/svg'", "");
    for forbidden in [
        "<!doctype",
        "<!entity",
        "<script",
        "<foreignobject",
        "<image",
        "<iframe",
        "<object",
        "<embed",
        "<use",
        "<style",
        "<animate",
        "<set",
        "javascript:",
        "data:",
        "http://",
        "https://",
        "file:",
        "xlink:href",
        "href=",
        "url(",
    ] {
        if scrubbed.contains(forbidden) {
            bail!("插件 iconSvg 包含不安全或不支持的内容（{forbidden}）");
        }
    }
    if has_inline_event_attr(&scrubbed) {
        bail!("插件 iconSvg 不能包含事件处理属性");
    }
    Ok(())
}

pub fn validate_manifest(m: &ProviderManifest) -> Result<()> {
    if m.ovpp != 1 {
        bail!("不支持的插件协议版本 ovpp={}（当前仅支持 ovpp=1）", m.ovpp);
    }
    validate_id(&m.id)?;
    if m.name.trim().is_empty() {
        bail!("插件名称（name）不能为空");
    }
    validate_icon_svg(&m.icon_svg)?;
    let mut keys = std::collections::HashSet::new();
    for field in &m.config_schema {
        if field.field_type == ConfigFieldType::Boolean
            && !matches!(field.default.as_str(), "true" | "false")
        {
            bail!(
                "开关字段「{}」的 default 必须是字符串 true 或 false",
                field.label
            );
        }
        if field.key.trim().is_empty() || !keys.insert(&field.key) || field.label.trim().is_empty()
        {
            bail!("字段名和标签不能为空，字段名不能重复");
        }
    }
    match &m.transport {
        TransportSpec::HttpAudio {
            body:
                HttpBody::Multipart {
                    audio_field,
                    fields,
                },
            ..
        } if audio_field.trim().is_empty() || fields.contains_key(audio_field) => {
            bail!("audioField 不能为空或与 fields 重名")
        }
        TransportSpec::HttpAudio {
            body: HttpBody::JsonBase64 { audio_template, .. },
            ..
        }
        | TransportSpec::WsStream {
            audio_mode: WsAudioMode::JsonBase64,
            audio_template: Some(audio_template),
            ..
        } if audio_template.matches("{{audio}}").count() != 1 => {
            bail!("audioTemplate 必须包含且仅包含一个 {{{{audio}}}} 占位符")
        }
        TransportSpec::WebSpeech { .. } if m.id != "web-speech" => {
            bail!("浏览器连接仅供内置插件使用")
        }
        _ => {}
    }
    if let Some(editor) = &m.text_selection {
        editor.validate(&m.permissions.domains)?;
    }
    if m.transport.requires_local_exec() && !m.permissions.local_exec {
        bail!("Wyoming Stdio 插件必须在 permissions.localExec 中显式声明为 true");
    }
    if m.transport.requires_network() && m.permissions.domains.is_empty() {
        bail!("网络插件必须在 permissions.domains 中声明允许访问的域名白名单");
    }
    if let TransportSpec::WyomingStdio { command, .. } = &m.transport
        && command.trim().is_empty()
    {
        bail!("Wyoming Stdio 的 command 不能为空");
    }
    Ok(())
}

/// 校验远程拉取地址（仅允许 HTTPS 或本机回环 HTTP）
pub fn validate_fetch_url(raw: &str) -> Result<Url> {
    crate::util::validate_https_or_loopback_url(raw, "插件地址")
}

/// 严格域名白名单校验：支持精确匹配与 `*.example.com` 通配子域名，拒绝伪造后缀（如 `evil-api.openai.com`）
pub fn check_domain_allowed(host: &str, allowed_domains: &[String]) -> Result<()> {
    let target = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if target.is_empty() {
        bail!("目标主机名为空，已拒绝连接");
    }
    for rule in allowed_domains {
        let r = rule
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if r.is_empty() {
            continue;
        }
        if r == target {
            return Ok(());
        }
        if let Some(suffix) = r.strip_prefix("*.")
            && !suffix.is_empty()
            && target.len() > suffix.len() + 1
            && target.ends_with(suffix)
            && target.as_bytes()[target.len() - suffix.len() - 1] == b'.'
        {
            return Ok(());
        }
    }
    bail!(
        "插件尝试访问未授权域名「{target}」（允许白名单：{}）",
        if allowed_domains.is_empty() {
            "无".to_string()
        } else {
            allowed_domains.join(", ")
        }
    )
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn provider_icons_use_canonical_names_and_transport_fallbacks() {
        assert_eq!(canonical_icon_glyph(Some(" plug "), "cloud"), "puzzle");
        assert_eq!(canonical_icon_glyph(Some("server"), "cloud"), "world");
        assert_eq!(
            canonical_icon_glyph(Some("unknown-brand"), "cloud"),
            "cloud"
        );
        assert_eq!(canonical_icon_glyph(None, "terminal"), "terminal");
    }

    #[test]
    fn plugin_index_icons_default_by_protocol_and_accept_embedded_svg() {
        let sample_svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><circle cx="12" cy="12" r="8"/></svg>"#;
        let mut entry = PluginIndexEntry {
            id: "example".into(),
            name: "Example".into(),
            short_name: String::new(),
            version: "1.0.0".into(),
            protocol: "openai-http".into(),
            icon: None,
            icon_svg: None,
            description: String::new(),
            url: "https://example.com/example.ovp.json".into(),
            sha256: None,
            requires_login: false,
        };

        assert_eq!(entry.icon_glyph(), "cloud");
        assert_eq!(entry.icon_key(), "cloud");

        entry.icon_svg = Some(sample_svg.into());
        let key = entry.icon_key();
        assert!(
            key.starts_with("svg:") && key.ends_with("|cloud"),
            "unexpected key: {key}"
        );
        let hash = key.strip_prefix("svg:").unwrap().split('|').next().unwrap();
        assert_eq!(
            lookup_plugin_svg(hash).unwrap().as_ref(),
            sample_svg.as_bytes()
        );

        entry.icon = Some("bolt".into());
        assert!(entry.icon_key().ends_with("|bolt"));
        entry.icon_svg = None;
        assert_eq!(entry.icon_key(), "bolt");
        entry.icon = Some("unavailable-icon".into());
        assert_eq!(entry.icon_glyph(), "cloud");
    }

    #[test]
    fn manifest_icon_svg_is_required_and_sanitized() {
        let base = builtin_plugins()
            .into_iter()
            .find(|plugin| plugin.manifest.id == "openai-whisper")
            .unwrap()
            .manifest;
        assert!(validate_manifest(&base).is_ok());

        for bad in [
            "",
            "   ",
            "<div>not svg</div>",
            r#"<svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0h10"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><script>alert(1)</script></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><image href="https://evil.test/a.png"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" onload="alert(1)"><circle cx="12" cy="12" r="8"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><foreignObject></foreignObject></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="url(https://evil.test/x)" d="M0 0h1"/></svg>"#,
        ] {
            let mut m = base.clone();
            m.id = "custom-test".into();
            m.icon_svg = bad.into();
            assert!(
                validate_manifest(&m).is_err(),
                "accepted bad iconSvg: {bad}"
            );
        }

        let mut good = base;
        good.id = "custom-test".into();
        good.icon_svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M4 12h16"/></svg>"#.into();
        assert!(validate_manifest(&good).is_ok());
    }

    #[test]
    fn plugin_index_without_icon_keeps_legacy_json_compatible() {
        let entry: PluginIndexEntry = serde_json::from_str(
            r#"{"id":"example","name":"Example","protocol":"openai-http","url":"https://example.com/example.ovp.json"}"#,
        )
        .unwrap();

        assert_eq!(entry.icon_glyph(), "cloud");
        let encoded = serde_json::to_string(&entry).unwrap();
        assert!(!encoded.contains("icon"));
    }

    #[test]
    fn provider_manifest_uses_transport_icon_when_custom_glyph_is_invalid() {
        let mut manifest = builtin_plugins()
            .into_iter()
            .find(|plugin| plugin.manifest.id == "openai-whisper")
            .unwrap()
            .manifest;

        manifest.icon = Some("missing-icon".into());
        assert_eq!(manifest.icon_glyph(), "cloud");
        manifest.icon = Some("plug".into());
        assert_eq!(manifest.icon_glyph(), "puzzle");
    }
}
