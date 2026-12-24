//! Windows 单 .exe 应用内更新引擎：
//! - 支持自定义 JSON 清单（`latest.json`）与 GitHub Releases API 自动解析
//! - 复用共享 HTTPS 客户端（禁止非回环 HTTP 重定向降级），流式下载至 `%APPDATA%\OddlyVoice\updates\`，上限校验 + SHA-256 + Windows PE (`MZ`) 校验
//! - 一键重启更新：以无黑窗 PowerShell 子进程通过环境变量传递路径（杜绝批处理注入），等待当前 PID 退出后同卷暂存原子替换（保留 `.old` 回滚备份），再拉起新版 `.exe`
//! - 每次启动自动清理上次遗留的 `.old` 备份、残留 `.part` 文件与旧版安装包
use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use oddly_core::util::{build_https_client, data_dir, validate_https_or_loopback_url};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

/// 默认更新清单地址（绑定 OddlyLabs/OddlyVoice；测试或内网场景可用环境变量 `ODDLYVOICE_UPDATE_URL` 覆盖）
pub const DEFAULT_UPDATE_URL: &str = match option_env!("ODDLYVOICE_RELEASE_MANIFEST") {
    Some(url) => url,
    None => "https://github.com/OddlyLabs/OddlyVoice/releases/latest/download/latest.json",
};

/// 当 `latest.json` 不可用时自动回退至绑定的 GitHub Releases API
pub const DEFAULT_GITHUB_API_URL: &str =
    "https://api.github.com/repos/OddlyLabs/OddlyVoice/releases/latest";

const MAX_MANIFEST_BYTES: usize = 512 * 1024;
const MAX_UPDATE_EXE_BYTES: u64 = 250 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayUpdateMenu {
    pub label: String,
    pub clickable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseInfo {
    pub version: String,
    pub download_url: String,
    pub sha256: Option<String>,
    pub notes: String,
    pub pub_date: String,
    pub asset_name: String,
    pub size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(ReleaseInfo),
    Downloading {
        info: ReleaseInfo,
        progress: f32,
        downloaded: u64,
        total: Option<u64>,
    },
    Ready {
        info: ReleaseInfo,
        file: PathBuf,
    },
    Applying {
        version: String,
    },
    Error(String),
}

impl UpdateState {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading { .. } | Self::Applying { .. }
        )
    }

    pub fn has_actionable_update(&self) -> bool {
        matches!(self, Self::Available(_) | Self::Ready { .. })
    }

    pub fn tray_menu(&self) -> Option<TrayUpdateMenu> {
        match self {
            Self::Available(info) => Some(TrayUpdateMenu {
                label: format!("下载更新 v{}", info.version),
                clickable: true,
            }),
            Self::Downloading { info, progress, .. } => Some(TrayUpdateMenu {
                label: format!("正在下载 v{} ({:.0}%)…", info.version, progress * 100.),
                clickable: false,
            }),
            Self::Ready { info, .. } => Some(TrayUpdateMenu {
                label: format!("立即重启更新到 v{}", info.version),
                clickable: true,
            }),
            Self::Applying { version } => Some(TrayUpdateMenu {
                label: format!("正在应用 v{version}…"),
                clickable: false,
            }),
            _ => None,
        }
    }
}

static STATE: LazyLock<Mutex<UpdateState>> = LazyLock::new(|| Mutex::new(UpdateState::Idle));

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn status() -> UpdateState {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_state(next: UpdateState, emit: &(impl Fn(UpdateState) + Send + Sync + ?Sized)) {
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = next.clone();
    emit(next);
}

/// 一次只允许一个检查、下载或替换任务，并拒绝过期界面上的操作。
fn transition_if(next: UpdateState, allow: impl FnOnce(&UpdateState) -> bool) -> Option<UpdateState> {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_busy() || !allow(&g) {
        return None;
    }
    Some(std::mem::replace(&mut *g, next))
}

fn try_transition_busy(
    next: UpdateState,
    emit: &(impl Fn(UpdateState) + Send + Sync + ?Sized),
    emit_now: bool,
) -> bool {
    if transition_if(next.clone(), |_| true).is_none() {
        return false;
    }
    if emit_now {
        emit(next);
    }
    true
}

pub fn effective_endpoint() -> String {
    if let Ok(v) = std::env::var("ODDLYVOICE_UPDATE_URL") {
        let t = v.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    DEFAULT_UPDATE_URL.to_string()
}

/// 启动时清理上次更新留下的 `.old` 可执行备份、临时 `.part`、遗留脚本与旧版安装包
pub fn cleanup_after_restart() {
    if let Ok(exe) = std::env::current_exe() {
        let backup = backup_path(&exe);
        if backup.is_file() {
            let _ = std::fs::remove_file(&backup);
        }
        let sibling_new = sibling_staging_path(&exe);
        if sibling_new.is_file() {
            let _ = std::fs::remove_file(&sibling_new);
        }
    }
    let dir = data_dir().join("updates");
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let cur = current_version();
        for entry in rd.flatten() {
            let p = entry.path();
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == "apply_update.cmd" || name.ends_with(".part") {
                let _ = std::fs::remove_file(&p);
                continue;
            }
            if let Some(ver) = name
                .strip_prefix("OddlyVoice-")
                .and_then(|s| s.strip_suffix(".exe"))
                && !is_newer(ver, cur)
            {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

fn backup_path(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

fn sibling_staging_path(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(".new");
    PathBuf::from(os)
}

fn updates_dir() -> PathBuf {
    #[cfg(test)]
    let dir = std::env::current_exe()
        .unwrap()
        .with_extension("test-data")
        .join("updates");
    #[cfg(not(test))]
    let dir = data_dir().join("updates");
    if !dir.exists() {
        let _ = std::fs::create_dir_all(&dir);
    }
    dir
}

pub fn parse_semver(raw: &str) -> Option<Version> {
    let cleaned = raw.trim().trim_start_matches(['v', 'V']);
    Version::parse(cleaned).ok().or_else(|| {
        // 兼容两段式版本号（如 1.2 -> 1.2.0）
        let parts: Vec<&str> = cleaned.split('.').collect();
        if parts.len() == 2 {
            Version::parse(&format!("{}.{}.0", parts[0], parts[1])).ok()
        } else {
            None
        }
    })
}

/// 严格语义化版本比较：任一侧不是合法 SemVer 时返回 `false`，避免非标准标签触发误更新或降级循环
pub fn is_newer(remote: &str, current: &str) -> bool {
    matches!(
        (parse_semver(remote), parse_semver(current)),
        (Some(r), Some(c)) if r.cmp_precedence(&c).is_gt()
    )
}

// ===== 更新清单解析（同时兼容自定义 latest.json 与 GitHub Releases API） =====

#[derive(Deserialize)]
struct CustomManifest {
    version: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    pub_date: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    platforms: std::collections::HashMap<String, PlatformEntry>,
}

#[derive(Deserialize)]
struct PlatformEntry {
    url: String,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    digest: Option<String>,
}

pub fn parse_release_payload(body: &str) -> Result<ReleaseInfo> {
    // 1. 优先尝试标准单文件更新清单 latest.json
    if let Ok(m) = serde_json::from_str::<CustomManifest>(body) {
        let ver = m.version.trim().trim_start_matches(['v', 'V']).to_string();
        if ver.is_empty() {
            bail!("更新清单缺少有效 version 字段");
        }
        let plat_key = if cfg!(target_arch = "aarch64") {
            "windows-aarch64"
        } else {
            "windows-x86_64"
        };
        if let Some(p) = m
            .platforms
            .get(plat_key)
            .or_else(|| m.platforms.get("windows"))
        {
            if p.url.trim().is_empty() {
                bail!("更新清单中的下载地址为空");
            }
            let name = asset_name_from_url(&p.url, &ver);
            return Ok(ReleaseInfo {
                version: ver,
                download_url: p.url.trim().to_string(),
                sha256: normalize_sha256(p.sha256.as_deref()),
                notes: m.notes,
                pub_date: m.pub_date,
                asset_name: name,
                size: p.size,
            });
        }
        if let Some(url) = m.url {
            let trimmed_url = url.trim().to_string();
            if trimmed_url.is_empty() {
                bail!("更新清单中的下载地址为空");
            }
            let name = asset_name_from_url(&trimmed_url, &ver);
            return Ok(ReleaseInfo {
                version: ver,
                download_url: trimmed_url,
                sha256: normalize_sha256(m.sha256.as_deref()),
                notes: m.notes,
                pub_date: m.pub_date,
                asset_name: name,
                size: m.size,
            });
        }
    }

    // 2. 回退解析 GitHub Releases API JSON
    if let Ok(gh) = serde_json::from_str::<GithubRelease>(body) {
        let version = gh
            .tag_name
            .trim()
            .trim_start_matches(['v', 'V'])
            .to_string();
        if version.is_empty() {
            bail!("GitHub Release 缺少有效 tag_name");
        }
        let asset = select_windows_exe_asset(&gh.assets, cfg!(target_arch = "aarch64"))
            .ok_or_else(|| anyhow!("Release v{version} 未包含适配当前架构的 Windows 单文件 .exe 资产"))?;
        if asset.browser_download_url.trim().is_empty() {
            bail!("Release 资产缺少下载地址");
        }
        return Ok(ReleaseInfo {
            version,
            download_url: asset.browser_download_url.trim().to_string(),
            sha256: normalize_sha256(asset.digest.as_deref()),
            notes: gh.body.unwrap_or_default(),
            pub_date: gh.published_at.unwrap_or_default(),
            asset_name: asset.name.clone(),
            size: asset.size,
        });
    }

    bail!("无法识别的更新清单格式（需为 latest.json 或 GitHub Releases API）")
}

fn select_windows_exe_asset(assets: &[GithubAsset], is_arm64: bool) -> Option<&GithubAsset> {
    let exe_assets: Vec<&GithubAsset> = assets
        .iter()
        .filter(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
        .collect();
    if exe_assets.is_empty() {
        return None;
    }
    let is_portable = |name_lower: &str| !name_lower.contains("setup") && !name_lower.contains("installer");
    let matches_target_arch = |n: &str| {
        if is_arm64 {
            n.contains("arm64") || n.contains("aarch64")
        } else {
            n.contains("x64") || n.contains("x86_64") || n.contains("amd64")
        }
    };
    let matches_other_arch = |n: &str| {
        if is_arm64 {
            n.contains("x64") || n.contains("x86_64") || n.contains("amd64")
        } else {
            n.contains("arm64") || n.contains("aarch64")
        }
    };
    // 1. 优先精确匹配目标架构的便携 .exe
    exe_assets
        .iter()
        .copied()
        .find(|a| {
            let n = a.name.to_ascii_lowercase();
            is_portable(&n) && matches_target_arch(&n)
        })
        // 2. 次选通用便携 .exe（不带其他架构标签）
        .or_else(|| {
            exe_assets.iter().copied().find(|a| {
                let n = a.name.to_ascii_lowercase();
                is_portable(&n) && !matches_other_arch(&n)
            })
        })
}

fn asset_name_from_url(url: &str, version: &str) -> String {
    url.rsplit('/')
        .next()
        .and_then(|s| s.split('?').next())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("OddlyVoice-{version}.exe"))
}

fn normalize_sha256(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    let hex_part = s
        .strip_prefix("sha256:")
        .or_else(|| s.strip_prefix("SHA256:"))
        .unwrap_or(s)
        .trim();
    if hex_part.len() == 64 && hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(hex_part.to_ascii_lowercase())
    } else {
        None
    }
}

fn validate_url(raw: &str) -> Result<reqwest::Url> {
    validate_https_or_loopback_url(raw, "更新地址")
}

enum FetchError {
    NotFound(String),
    Other(anyhow::Error),
}

impl FetchError {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::NotFound(msg) => anyhow!(msg),
            Self::Other(err) => err,
        }
    }
}

async fn fetch_text(client: &reqwest::Client, endpoint: &str) -> std::result::Result<String, FetchError> {
    let url = validate_url(endpoint).map_err(FetchError::Other)?;
    let resp = client
        .get(url)
        .header("Accept", "application/vnd.github+json, application/json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .context("连接更新服务器失败")
        .map_err(FetchError::Other)?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(FetchError::NotFound(
            "找不到更新清单（404），请确认仓库 OddlyLabs/OddlyVoice 为公开状态且已发布正式版 Release"
                .into(),
        ));
    }
    if !status.is_success() {
        return Err(FetchError::Other(anyhow!("更新服务器返回 HTTP {status}")));
    }
    if let Some(cl) = resp.content_length()
        && cl > MAX_MANIFEST_BYTES as u64
    {
        return Err(FetchError::Other(anyhow!("更新清单体积超过安全上限")));
    }
    let mut buf = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("读取更新清单失败").map_err(FetchError::Other)?;
        if buf.len().saturating_add(chunk.len()) > MAX_MANIFEST_BYTES {
            return Err(FetchError::Other(anyhow!("更新清单体积超过安全上限")));
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf)
        .context("更新清单不是有效的 UTF-8 文本")
        .map_err(FetchError::Other)
}

async fn fetch_single(
    client: &reqwest::Client,
    endpoint: &str,
) -> std::result::Result<ReleaseInfo, FetchError> {
    let text = fetch_text(client, endpoint).await?;
    let mut info = parse_release_payload(&text).map_err(FetchError::Other)?;
    // 若通过 GitHub Releases API 获取且 .exe 资产缺少 digest，尝试从同版本的 latest.json 资产补齐 SHA-256
    if info.sha256.is_none()
        && let Ok(gh) = serde_json::from_str::<GithubRelease>(&text)
        && let Some(manifest_asset) = gh
            .assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("latest.json"))
        && let Ok(manifest_text) = fetch_text(client, &manifest_asset.browser_download_url).await
        && let Ok(manifest_info) = parse_release_payload(&manifest_text)
        && manifest_info.version == info.version
        && manifest_info.sha256.is_some()
    {
        info.sha256 = manifest_info.sha256;
        if info.size.is_none() {
            info.size = manifest_info.size;
        }
    }
    validate_release_info(&info).map_err(FetchError::Other)?;
    Ok(info)
}

fn validate_release_info(info: &ReleaseInfo) -> Result<()> {
    if parse_semver(&info.version).is_none() {
        bail!("更新清单中的版本号无效");
    }
    if is_newer(&info.version, current_version()) {
        validate_url(&info.download_url)?;
        if info.sha256.is_none() {
            bail!("更新清单缺少有效的 SHA-256，已停止下载");
        }
        if info
            .size
            .is_some_and(|size| !(64..=MAX_UPDATE_EXE_BYTES).contains(&size))
        {
            bail!("更新清单中的文件大小无效");
        }
    }
    Ok(())
}

async fn fetch_latest_with_fallback(primary: &str, fallback: Option<&str>) -> Result<ReleaseInfo> {
    // 每次检查新建客户端以感知用户启动后开启/切换的 Windows 系统代理
    let client = build_https_client();
    match fetch_single(&client, primary).await {
        Ok(info) => Ok(info),
        Err(primary_err) => {
            if let Some(fb) = fallback {
                match fetch_single(&client, fb).await {
                    Ok(info) => return Ok(info),
                    Err(fb_err) => {
                        return match (primary_err, fb_err) {
                            (FetchError::NotFound(msg), FetchError::NotFound(_)) => Err(anyhow!(msg)),
                            (p, f) => Err(anyhow!(
                                "{}（备用接口：{}）",
                                p.into_anyhow(),
                                f.into_anyhow()
                            )),
                        };
                    }
                }
            }
            Err(primary_err.into_anyhow())
        }
    }
}

pub async fn fetch_latest(endpoint: &str) -> Result<ReleaseInfo> {
    let fallback = (endpoint == DEFAULT_UPDATE_URL).then_some(DEFAULT_GITHUB_API_URL);
    fetch_latest_with_fallback(endpoint, fallback).await
}

async fn check_once(
    endpoint: String,
    manual: bool,
    auto_download: bool,
    emit: Arc<dyn Fn(UpdateState) + Send + Sync>,
) -> bool {
    let previous = status();
    if !try_transition_busy(UpdateState::Checking, &*emit, manual) {
        return true;
    }
    match fetch_latest(&endpoint).await {
        Ok(info) => {
            if is_newer(&info.version, current_version()) {
                // 检查本地是否已下载并校验好同一版本（在 blocking 线程池流式校验）
                let staged = staged_exe_path(&info.version);
                let staged_chk = staged.clone();
                let sha_chk = info.sha256.clone();
                let valid_cached = tokio::task::spawn_blocking(move || {
                    staged_chk.is_file()
                        && verify_downloaded_exe(&staged_chk, sha_chk.as_deref()).is_ok()
                })
                .await
                .unwrap_or(false);
                if valid_cached {
                    set_state(UpdateState::Ready { info, file: staged }, &*emit);
                    return true;
                }
                if auto_download {
                    // 从 Checking 原子直转 Downloading，避免中间落回非忙态导致并发竞态
                    run_download(info, manual, emit).await;
                } else {
                    set_state(UpdateState::Available(info), &*emit);
                }
            } else {
                set_state(UpdateState::UpToDate, &*emit);
            }
            true
        }
        Err(e) => {
            crate::diagnostics::record(crate::diagnostics::Event::UpdateCheckFailed);
            if matches!(previous, UpdateState::Ready { .. } | UpdateState::Available(_)) {
                set_state(previous, &*emit);
            } else if manual {
                set_state(UpdateState::Error(format!("{e:#}")), &*emit);
            } else {
                // 后台自动检查失败时恢复 Idle，避免状态永久停留在 Checking
                set_state(UpdateState::Idle, &*emit);
            }
            false
        }
    }
}

/// 检查更新；若 `auto_download` 为 true 且发现新版，直接开始后台静默下载
pub fn check(
    endpoint: String,
    manual: bool,
    auto_download: bool,
    emit: impl Fn(UpdateState) + Send + Sync + 'static,
) {
    let emit: Arc<dyn Fn(UpdateState) + Send + Sync> = Arc::new(emit);
    tokio::spawn(async move {
        let _ = check_once(endpoint, manual, auto_download, emit).await;
    });
}

/// 下载当前已发现的新版本（或直接按指定 ReleaseInfo 下载）
pub fn download(info: ReleaseInfo, emit: impl Fn(UpdateState) + Send + Sync + 'static) {
    let emit: Arc<dyn Fn(UpdateState) + Send + Sync> = Arc::new(emit);
    let initial = UpdateState::Downloading {
        info: info.clone(),
        progress: 0.0,
        downloaded: 0,
        total: info.size,
    };
    if transition_if(initial.clone(), |state| {
        matches!(state, UpdateState::Available(available)
            if available.version == info.version && available.download_url == info.download_url)
    })
    .is_none()
    {
        return;
    }
    emit(initial);
    tokio::spawn(async move {
        match download_to_stage(&info, &emit).await {
            Ok(file) => set_state(UpdateState::Ready { info, file }, &*emit),
            Err(e) => {
                crate::diagnostics::record(crate::diagnostics::Event::UpdateDownloadFailed);
                set_state(UpdateState::Error(format!("下载更新失败：{e:#}")), &*emit);
            }
        }
    });
}

fn staged_exe_path(version: &str) -> PathBuf {
    let safe: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    updates_dir().join(format!("OddlyVoice-{safe}.exe"))
}

async fn run_download(
    info: ReleaseInfo,
    manual: bool,
    emit: Arc<dyn Fn(UpdateState) + Send + Sync>,
) {
    set_state(
        UpdateState::Downloading {
            info: info.clone(),
            progress: 0.0,
            downloaded: 0,
            total: info.size,
        },
        &*emit,
    );
    match download_to_stage(&info, &emit).await {
        Ok(file) => set_state(UpdateState::Ready { info, file }, &*emit),
        Err(e) => {
            crate::diagnostics::record(crate::diagnostics::Event::UpdateDownloadFailed);
            if manual {
                set_state(UpdateState::Error(format!("下载更新失败：{e:#}")), &*emit);
            } else {
                // 静默自动下载失败时保留「发现新版本」状态，方便用户手动点击下载或重试
                set_state(UpdateState::Available(info), &*emit);
            }
        }
    }
}

struct RemoveOnDrop(Option<PathBuf>);

impl RemoveOnDrop {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

async fn download_to_stage(
    info: &ReleaseInfo,
    emit: &Arc<dyn Fn(UpdateState) + Send + Sync>,
) -> Result<PathBuf> {
    let url = validate_url(&info.download_url)?;
    let resp = build_https_client()
        .get(url)
        .timeout(Duration::from_secs(600))
        .send()
        .await
        .context("请求更新安装包失败")?;
    if !resp.status().is_success() {
        bail!("下载返回 HTTP {}", resp.status());
    }
    let total = resp.content_length().or(info.size);
    if let Some(t) = total
        && t > MAX_UPDATE_EXE_BYTES
    {
        bail!("更新包体积超过 250MB 安全上限");
    }
    let target = staged_exe_path(&info.version);
    let part = target.with_extension("exe.part");
    let mut part_guard = RemoveOnDrop::new(part.clone());

    let mut file = tokio::fs::File::create(&part)
        .await
        .context("创建临时更新文件失败")?;
    let mut hasher = Sha256::new();
    let mut stream = resp.bytes_stream();
    let mut downloaded = 0u64;
    let mut last_tick = Instant::now();
    let mut first_two = [0u8; 2];
    let mut header_seen = 0usize;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("下载流中断")?;
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if downloaded > MAX_UPDATE_EXE_BYTES {
            bail!("更新包体积超过 250MB 安全上限");
        }
        if header_seen < 2 {
            let need = (2 - header_seen).min(chunk.len());
            first_two[header_seen..header_seen + need].copy_from_slice(&chunk[..need]);
            header_seen += need;
        }
        file.write_all(&chunk).await.context("写入更新文件失败")?;
        hasher.update(&chunk);
        if last_tick.elapsed() >= Duration::from_millis(150) {
            last_tick = Instant::now();
            let progress = total
                .filter(|t| *t > 0)
                .map(|t| (downloaded as f32 / t as f32).clamp(0.0, 0.99))
                .unwrap_or(0.0);
            set_state(
                UpdateState::Downloading {
                    info: info.clone(),
                    progress,
                    downloaded,
                    total,
                },
                &**emit,
            );
        }
    }
    file.flush().await?;
    file.sync_all().await?;
    drop(file);

    if header_seen < 2 || &first_two != b"MZ" {
        bail!("下载的文件不是有效的 Windows 可执行程序（缺少 MZ 头）");
    }

    if let Some(expected) = info.sha256.as_deref() {
        let actual = hex::encode(hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            bail!("SHA-256 校验失败（期望 {expected}，实际 {actual}）");
        }
    }

    if target.exists() {
        let _ = tokio::fs::remove_file(&target).await;
    }
    tokio::fs::rename(&part, &target)
        .await
        .context("移动更新文件失败")?;
    part_guard.disarm();
    Ok(target)
}

/// 64KB 流式校验缓存的可执行文件（PE 头 + 可选 SHA-256），绝不一次性读入整个大文件
fn verify_downloaded_exe(path: &Path, expected_sha256: Option<&str>) -> Result<()> {
    let meta = std::fs::metadata(path).context("无法读取更新文件信息")?;
    if meta.len() < 64 || meta.len() > MAX_UPDATE_EXE_BYTES {
        bail!("本地缓存更新包大小异常");
    }
    let mut f = std::fs::File::open(path).context("无法打开更新文件")?;
    let mut buf = [0u8; 64 * 1024];
    let mut hasher = expected_sha256.map(|_| Sha256::new());
    let mut first = true;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if first {
            first = false;
            if n < 2 || &buf[..2] != b"MZ" {
                bail!("本地缓存更新包损坏（缺少 MZ 头）");
            }
        }
        if let Some(h) = hasher.as_mut() {
            h.update(&buf[..n]);
        } else {
            break;
        }
    }
    if let (Some(expected), Some(h)) = (expected_sha256, hasher) {
        let actual = hex::encode(h.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            bail!("本地缓存 SHA-256 不匹配");
        }
    }
    Ok(())
}

/// 一键应用已就绪的新版本 .exe 并重启应用（调用成功后调用方应立即退出当前进程）
pub fn apply_ready_and_restart(
    staged_exe: &Path,
    version: &str,
    emit: &(impl Fn(UpdateState) + Send + Sync),
) -> Result<()> {
    let prev_state = transition_if(
        UpdateState::Applying {
            version: version.to_string(),
        },
        |state| matches!(state, UpdateState::Ready { .. }),
    )
    .ok_or_else(|| anyhow!("当前没有就绪的更新可应用"))?;
    let expected_sha = match &prev_state {
        UpdateState::Ready { info, .. } => info.sha256.clone(),
        _ => None,
    };
    emit(UpdateState::Applying {
        version: version.to_string(),
    });

    if !staged_exe.is_file() {
        set_state(prev_state, emit);
        bail!("未找到已下载的更新文件：{}", staged_exe.display());
    }
    if let Err(err) = verify_downloaded_exe(staged_exe, expected_sha.as_deref()) {
        set_state(prev_state, emit);
        return Err(err);
    }
    let current_exe = match std::env::current_exe().context("无法获取当前程序路径") {
        Ok(p) => p,
        Err(err) => {
            set_state(prev_state, emit);
            return Err(err);
        }
    };

    #[cfg(windows)]
    {
        if let Err(err) = spawn_windows_self_replace(&current_exe, staged_exe) {
            // 启动失败时还原状态，避免永久卡在 Applying
            set_state(prev_state, emit);
            return Err(err);
        }
        // 同步释放系统音量压低与单实例互斥锁，让新进程能够无缝接管
        oddly_platform::volume_restore_sync();
        oddly_platform::release_single_instance();
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = current_exe;
        set_state(prev_state, emit);
        bail!("当前平台暂不支持单 .exe 热替换重启")
    }
}

/// 静态无插值 PowerShell 自替换脚本（所有路径严格经由环境变量读取，杜绝任何路径字符命令注入）
#[cfg(windows)]
const SELF_REPLACE_PS1: &str = r#"
$ErrorActionPreference = 'Stop'
$targetPid = [int]$env:OV_PID
$cur = $env:OV_CUR
$new = $env:OV_NEW
$bak = $env:OV_BAK
$sib = "$cur.new"

for ($i = 0; $i -lt 120; $i++) {
    if (-not (Get-Process -Id $targetPid -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 250
}
Start-Sleep -Milliseconds 250

try {
    Copy-Item -LiteralPath $new -Destination $sib -Force
    $replaced = $false
    for ($try = 0; $try -lt 20; $try++) {
        try {
            if (Test-Path -LiteralPath $bak) {
                Remove-Item -LiteralPath $bak -Force -ErrorAction SilentlyContinue
            }
            Move-Item -LiteralPath $cur -Destination $bak -Force
            Move-Item -LiteralPath $sib -Destination $cur -Force
            $replaced = $true
            break
        } catch {
            if ((Test-Path -LiteralPath $bak) -and (-not (Test-Path -LiteralPath $cur))) {
                Move-Item -LiteralPath $bak -Destination $cur -Force -ErrorAction SilentlyContinue
            }
            Start-Sleep -Milliseconds 300
        }
    }
    if ($replaced) {
        Remove-Item -LiteralPath $new -Force -ErrorAction SilentlyContinue
    } else {
        Remove-Item -LiteralPath $sib -Force -ErrorAction SilentlyContinue
    }
} finally {
    if (Test-Path -LiteralPath $cur) {
        $dir = Split-Path -Parent $cur
        if ($dir) {
            Start-Process -FilePath $cur -WorkingDirectory $dir
        } else {
            Start-Process -FilePath $cur
        }
    }
}
"#;

/// 启动无黑窗 PowerShell 替换进程：先检查安装目录可写性，再等待旧 PID 释放句柄 -> 同卷原子替换 -> 拉起新版
#[cfg(windows)]
fn spawn_windows_self_replace(current_exe: &Path, staged_exe: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // 退出前先校验目标目录可写（避免安装于只读目录如 Program Files 时静默退出却更新失败）
    let probe = current_exe.with_extension(format!("upd-probe-{}.tmp", std::process::id()));
    std::fs::File::create(&probe)
        .with_context(|| {
            format!(
                "当前程序所在目录无写入权限，无法原地热更新：{}",
                current_exe
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            )
        })?;
    let _ = std::fs::remove_file(&probe);

    let pid = std::process::id().to_string();
    let backup = backup_path(current_exe);
    let system_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let ps_exe = system_root
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");

    std::process::Command::new(ps_exe)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-Command",
            SELF_REPLACE_PS1,
        ])
        .env("OV_PID", pid)
        .env("OV_CUR", current_exe)
        .env("OV_NEW", staged_exe)
        .env("OV_BAK", backup)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("启动后台自更新进程失败")?;
    Ok(())
}

/// 后台定时检查器：应用启动 8 秒后检查一次（开机网络/代理未就绪时自动退避重试），之后每 6 小时检查一次
pub fn start_scheduler(
    settings: Arc<std::sync::RwLock<crate::settings::Settings>>,
    emit: impl Fn(UpdateState) + Send + Sync + Clone + 'static,
) {
    tokio::spawn(async move {
        let emit: Arc<dyn Fn(UpdateState) + Send + Sync> = Arc::new(emit);
        tokio::time::sleep(Duration::from_secs(8)).await;
        let mut retry_attempt = 0u32;
        loop {
            let (enabled, auto_dl) = {
                let g = settings.read().unwrap_or_else(|e| e.into_inner());
                (g.auto_check_update, g.auto_download_update)
            };
            let wait = if enabled {
                let ok = check_once(effective_endpoint(), false, auto_dl, emit.clone()).await;
                if ok {
                    retry_attempt = 0;
                    Duration::from_secs(6 * 3600)
                } else {
                    retry_attempt = retry_attempt.saturating_add(1);
                    match retry_attempt {
                        1 => Duration::from_secs(30),
                        2 => Duration::from_secs(120),
                        _ => {
                            retry_attempt = 0;
                            Duration::from_secs(6 * 3600)
                        }
                    }
                }
            } else {
                retry_attempt = 0;
                Duration::from_secs(6 * 3600)
            };
            tokio::time::sleep(wait).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_prerelease_and_invalid_tags() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(is_newer("1.0", "0.9.9"));
        // 非法版本标签绝不误判为新版本
        assert!(!is_newer("nightly-2026", "0.1.0"));
        assert!(!is_newer("", "0.1.0"));
    }

    #[test]
    fn parses_custom_latest_json_manifest() {
        let json = r#"{
            "version": "v0.2.0",
            "notes": "修复悬浮栏透明度与自更新",
            "pub_date": "2026-12-19",
            "platforms": {
                "windows-x86_64": {
                    "url": "https://example.com/OddlyVoice-0.2.0-x64.exe",
                    "sha256": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                    "size": 12345678
                }
            }
        }"#;
        let info = parse_release_payload(json).unwrap();
        assert_eq!(info.version, "0.2.0");
        assert_eq!(info.asset_name, "OddlyVoice-0.2.0-x64.exe");
        assert_eq!(
            info.sha256.as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(info.size, Some(12345678));
    }

    #[test]
    fn parses_github_release_and_prefers_portable_exe_per_arch() {
        let json = r#"{
            "tag_name": "v0.3.1",
            "body": "新增单文件热更新",
            "published_at": "2026-12-19T00:00:00Z",
            "assets": [
                { "name": "OddlyVoice-Setup.exe", "browser_download_url": "https://github.com/OddlyLabs/OddlyVoice/releases/download/v0.3.1/OddlyVoice-Setup.exe" },
                { "name": "OddlyVoice-0.3.1-win-x64.exe", "browser_download_url": "https://github.com/OddlyLabs/OddlyVoice/releases/download/v0.3.1/OddlyVoice-0.3.1-win-x64.exe", "size": 18000000 },
                { "name": "OddlyVoice-0.3.1-win-arm64.exe", "browser_download_url": "https://github.com/OddlyLabs/OddlyVoice/releases/download/v0.3.1/OddlyVoice-0.3.1-win-arm64.exe", "size": 17000000 }
            ]
        }"#;
        let info = parse_release_payload(json).unwrap();
        assert_eq!(info.version, "0.3.1");
        assert_eq!(info.asset_name, "OddlyVoice-0.3.1-win-x64.exe");
        assert_eq!(info.size, Some(18000000));

        // 验证 ARM64 不会误选 x64 资产
        let gh: GithubRelease = serde_json::from_str(json).unwrap();
        let arm = select_windows_exe_asset(&gh.assets, true).unwrap();
        assert_eq!(arm.name, "OddlyVoice-0.3.1-win-arm64.exe");
    }

    #[test]
    fn rejects_non_https_remote_and_allows_ipv6_loopback_update_urls() {
        assert!(validate_url("https://example.com/latest.json").is_ok());
        assert!(validate_url("http://127.0.0.1:8080/latest.json").is_ok());
        assert!(validate_url("http://[::1]:8080/latest.json").is_ok());
        assert!(validate_url("http://example.com/latest.json").is_err());
    }

    #[tokio::test]
    async fn fetch_falls_back_from_404_manifest_to_github_api_and_downloads_verified_exe() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let mut payload = vec![0u8; 256];
        payload[0] = b'M';
        payload[1] = b'Z';
        let sha = hex::encode(Sha256::digest(&payload));
        let payload = Arc::new(payload);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{}", addr);

        let api_body = format!(
            r#"{{
                "tag_name": "v99.0.0",
                "body": "test release",
                "published_at": "2026-12-24T00:00:00Z",
                "assets": [
                    {{
                        "name": "OddlyVoice-99.0.0-win-x64.exe",
                        "browser_download_url": "{base}/OddlyVoice-99.0.0-win-x64.exe",
                        "size": {},
                        "digest": "sha256:{sha}"
                    }},
                    {{
                        "name": "OddlyVoice-99.0.0-win-arm64.exe",
                        "browser_download_url": "{base}/OddlyVoice-99.0.0-win-arm64.exe",
                        "size": {},
                        "digest": "sha256:{sha}"
                    }}
                ]
            }}"#,
            payload.len(),
            payload.len()
        );

        let server_payload = payload.clone();
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, ctype, body): (&str, &str, Vec<u8>) = match path {
                    "/latest.json" | "/missing" => {
                        ("404 Not Found", "text/plain", b"Not Found".to_vec())
                    }
                    "/api/latest" => (
                        "200 OK",
                        "application/json",
                        api_body.as_bytes().to_vec(),
                    ),
                    "/OddlyVoice-99.0.0-win-x64.exe" | "/OddlyVoice-99.0.0-win-arm64.exe" => (
                        "200 OK",
                        "application/octet-stream",
                        server_payload.as_ref().clone(),
                    ),
                    _ => ("404 Not Found", "text/plain", b"Not Found".to_vec()),
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            }
        });

        // 1. Primary 404 -> fallback to GitHub Releases API succeeds
        let info = fetch_latest_with_fallback(
            &format!("{base}/latest.json"),
            Some(&format!("{base}/api/latest")),
        )
        .await
        .expect("fallback should succeed");
        assert_eq!(info.version, "99.0.0");
        assert_eq!(info.sha256.as_deref(), Some(sha.as_str()));

        // 2. Download & verify PE MZ header + SHA-256
        let emit: Arc<dyn Fn(UpdateState) + Send + Sync> = Arc::new(|_| {});
        let staged = download_to_stage(&info, &emit)
            .await
            .expect("download should succeed");
        assert!(staged.is_file());
        verify_downloaded_exe(&staged, info.sha256.as_deref()).unwrap();
        let _ = std::fs::remove_file(&staged);

        // 3. Both primary and fallback 404 -> descriptive 404 message
        let err = fetch_latest_with_fallback(
            &format!("{base}/missing"),
            Some(&format!("{base}/missing")),
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("404"));

        server.abort();
    }
}
