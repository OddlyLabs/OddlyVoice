use super::manifest::{
    InstalledPlugin, LocalBatchImportResult, MAX_MANIFEST_BYTES, PendingPluginImport, PluginIndex,
    PluginIndexEntry, ProviderManifest, SmartUrlPayload, is_builtin_id, sha256_hex, validate_id,
    validate_manifest,
};
use super::pool::evict_plugin_runtime;
use crate::util::{
    data_dir, now_ms, read_response_bounded, shared_https_client, write_file_atomic,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use url::Url;

const MAX_BATCH_IMPORT_FILES: usize = 256;

/// 持久化在 `plugins/registry.json` 中的用户插件元信息
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegistryMetaFile {
    #[serde(default)]
    entries: BTreeMap<String, InstalledMeta>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstalledMeta {
    #[serde(default)]
    source_url: Option<String>,
    #[serde(default)]
    sha256: String,
    /// 实际落盘 `.ovp.json` 文件字节的 SHA-256，用于在加载时校验磁盘清单未被篡改
    #[serde(default)]
    disk_sha256: String,
    #[serde(default)]
    approved_local_exec: bool,
    #[serde(default)]
    installed_at: u64,
}

pub fn plugins_dir() -> PathBuf {
    let dir = data_dir().join("plugins");
    if !dir.exists() {
        let _ = std::fs::create_dir_all(&dir);
    }
    dir
}

pub(crate) fn strip_utf8_bom(raw: &[u8]) -> &[u8] {
    raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw)
}

fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)
        .with_context(|| format!("打开本地文件失败：{}", path.display()))?;
    // 写入方可在 metadata 和 read 间扩展文件，直接限制实际读取字节数。
    let mut raw = Vec::new();
    file.take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut raw)
        .with_context(|| format!("读取本地文件失败：{}", path.display()))?;
    if raw.len() > max_bytes {
        bail!("文件体积超过 {}KB 上限", max_bytes / 1024);
    }
    Ok(raw)
}

async fn read_file_bounded_async(path: &Path, max_bytes: usize) -> Result<Vec<u8>> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || read_file_bounded(&path, max_bytes)).await?
}

/// 识别用户输入的本地文件路径（支持裸路径、Windows「复制文件地址」带引号路径以及 `file://` URI）
pub fn resolve_local_input_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'').trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return None;
    }
    if lower.starts_with("file://") {
        if let Ok(u) = Url::parse(trimmed)
            && let Ok(p) = u.to_file_path()
        {
            return Some(p);
        }
        return None;
    }
    let p = PathBuf::from(trimmed);
    let looks_windows_drive = trimmed.len() >= 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':';
    if p.exists()
        || looks_windows_drive
        || trimmed.starts_with("\\\\")
        || trimmed.starts_with('/')
        || trimmed.starts_with("./")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("../")
        || trimmed.starts_with("..\\")
        || lower.ends_with(".ovp.json")
        || lower.ends_with(".json")
    {
        return Some(p);
    }
    None
}

fn resolve_index_entry_urls(idx: &mut PluginIndex, base_dir: &Path) {
    for entry in &mut idx.plugins {
        let u = entry.url.trim();
        let lower = u.to_ascii_lowercase();
        if !u.is_empty()
            && !lower.starts_with("http://")
            && !lower.starts_with("https://")
            && !lower.starts_with("file://")
        {
            let p = Path::new(u);
            if !p.is_absolute() {
                entry.url = base_dir.join(p).to_string_lossy().into_owned();
            }
        }
        if let Some(svg) = entry.icon_svg.as_deref()
            && super::manifest::validate_icon_svg(svg).is_err()
        {
            entry.icon_svg = None;
        }
    }
}

fn reject_local_path_in_remote_source(raw: &str, label: &str) -> Result<()> {
    let lower = raw.to_ascii_lowercase();
    let looks_windows_drive =
        raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':';
    if lower.starts_with("file:") || raw.starts_with('\\') || looks_windows_drive {
        bail!("{label}不能指向本地文件或 UNC 路径");
    }
    Ok(())
}

fn resolve_remote_url_against_base(base_url: &Url, raw: &str, label: &str) -> Result<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("{label}缺少 URL");
    }
    reject_local_path_in_remote_source(trimmed, label)?;
    let local_http_base = base_url.scheme() == "http"
        && base_url
            .host_str()
            .is_some_and(crate::util::is_loopback_host);
    let joined = base_url
        .join(trimmed)
        .with_context(|| format!("{label} URL 无效"))?;
    if joined.scheme() != "https"
        && !(local_http_base
            && joined.scheme() == "http"
            && joined.host_str().is_some_and(crate::util::is_loopback_host))
    {
        bail!("{label}必须使用 HTTPS，只有本机开发源可以使用回环 HTTP");
    }
    super::manifest::validate_fetch_url(joined.as_str())
        .with_context(|| format!("{label}必须是 HTTPS 或本机回环 HTTP"))
}

fn resolve_remote_index_entry_urls(idx: &mut PluginIndex, base_url: &Url) -> Result<()> {
    for entry in &mut idx.plugins {
        let entry_label = format!("插件源条目「{}」", entry.name);
        let validated = resolve_remote_url_against_base(base_url, &entry.url, &entry_label)?;
        entry.url = validated.to_string();
        if let Some(svg) = entry.icon_svg.as_deref() {
            if svg.trim().is_empty() {
                entry.icon_svg = None;
            } else {
                super::manifest::validate_icon_svg(svg)
                    .with_context(|| format!("插件源条目「{}」内嵌图标无效", entry.name))?;
            }
        }
    }
    Ok(())
}

fn registry_meta_path() -> PathBuf {
    plugins_dir().join("registry.json")
}

fn load_registry_meta() -> RegistryMetaFile {
    let path = registry_meta_path();
    let Ok(s) = std::fs::read_to_string(&path) else {
        return RegistryMetaFile::default();
    };
    match serde_json::from_str(&s) {
        Ok(meta) => meta,
        Err(e) => {
            eprintln!("[plugin] failed to parse {}: {e}", path.display());
            RegistryMetaFile::default()
        }
    }
}

fn save_registry_meta(meta: &RegistryMetaFile) -> Result<()> {
    let path = registry_meta_path();
    let body = serde_json::to_string_pretty(meta)?;
    write_file_atomic(&path, body.as_bytes())
        .with_context(|| format!("写入插件注册表失败：{}", path.display()))
}

/// 加载全部内置标准模板 + 用户已安装插件（对 `approved_local_exec` 强制校验磁盘清单哈希完整性）
pub fn load_all_plugins() -> Vec<InstalledPlugin> {
    let mut out = super::manifest::builtin_plugins();
    let meta_file = load_registry_meta();
    let dir = plugins_dir();
    let mut user_plugins = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !fname.ends_with(".ovp.json") {
                continue;
            }
            let raw = match read_file_bounded(&p, MAX_MANIFEST_BYTES) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("[plugin] skipping {}: {e:#}", p.display());
                    continue;
                }
            };
            let manifest = match serde_json::from_slice::<ProviderManifest>(strip_utf8_bom(&raw)) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("[plugin] corrupted manifest {}: {e}", p.display());
                    continue;
                }
            };
            if is_builtin_id(&manifest.id) {
                eprintln!(
                    "[plugin] ignoring {} because id '{}' collides with builtin",
                    p.display(),
                    manifest.id
                );
                continue;
            }
            if let Err(e) = validate_manifest(&manifest) {
                eprintln!("[plugin] invalid manifest {}: {e:#}", p.display());
                continue;
            }

            let disk_sha = sha256_hex(&raw);
            let m = meta_file.entries.get(&manifest.id);
            let expected_disk_sha = m.and_then(|x| {
                if !x.disk_sha256.trim().is_empty() {
                    Some(x.disk_sha256.as_str())
                } else if !x.sha256.trim().is_empty() {
                    Some(x.sha256.as_str())
                } else {
                    None
                }
            });
            let integrity_ok =
                expected_disk_sha.is_some_and(|exp| exp.eq_ignore_ascii_case(&disk_sha));
            let approved_local_exec = if m.is_some_and(|x| x.approved_local_exec) {
                if integrity_ok {
                    true
                } else {
                    eprintln!(
                        "[plugin] manifest '{}' on disk does not match recorded sha256; revoking localExec approval",
                        manifest.id
                    );
                    false
                }
            } else {
                false
            };

            user_plugins.push(InstalledPlugin {
                sha256: m
                    .map(|x| x.sha256.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(disk_sha),
                source_url: m.and_then(|x| x.source_url.clone()),
                approved_local_exec,
                installed_at: m.map_or(0, |x| x.installed_at),
                builtin: false,
                manifest,
            });
        }
    }
    user_plugins.sort_by(|a, b| {
        a.installed_at
            .cmp(&b.installed_at)
            .then_with(|| a.manifest.id.cmp(&b.manifest.id))
    });
    out.extend(user_plugins);
    out
}

/// Build an independent OpenAI-compatible profile without contacting the endpoint.
/// Its host is fixed by the manifest that the user reviews before installation.
pub fn preview_compatible_endpoint(raw_url: &str) -> Result<PendingPluginImport> {
    use super::{ConfigFieldType, TransportSpec, builtin_plugins};
    let url = crate::util::validate_https_or_loopback_url(raw_url, "语音转写接口")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("请输入不含凭据、查询参数或片段的转写地址。带参数的服务可通过插件清单接入。");
    }
    if url.path() == "/" {
        bail!("请输入包含转写路径的完整地址");
    }
    let host = url.host_str().context("语音转写地址缺少主机名")?;
    let mut m = builtin_plugins()
        .into_iter()
        .find(|p| p.manifest.id == "openai-whisper")
        .expect("built-in OpenAI transport template")
        .manifest;
    m.id = format!("asr-{}", uuid::Uuid::new_v4().simple());
    let name = url
        .port()
        .map_or_else(|| host.to_string(), |port| format!("{host}:{port}"));
    m.name = name.clone();
    m.short_name = name;
    m.description = format!("转写地址 {}", url.path());
    m.homepage = None;
    m.tags.clear();
    m.permissions.domains = vec![host.to_owned()];
    m.config_schema.retain(|field| field.key != "baseUrl");
    for field in &mut m.config_schema {
        field.required = false;
        field.default.clear();
        field.placeholder = match field.field_type {
            ConfigFieldType::Secret => "服务要求时填写",
            _ if field.key == "model" => "例如 whisper-1",
            _ => "自动识别（如服务支持）",
        }
        .into();
    }
    if let TransportSpec::OpenAiHttp { url: endpoint, .. } = &mut m.transport {
        *endpoint = url.into();
    }
    preview_manifest_bytes(&serde_json::to_vec(&m)?, None, "自定义接口".into(), None)
}

pub fn preview_manifest_bytes(
    raw: &[u8],
    source_url: Option<String>,
    source_label: String,
    expected_sha256: Option<&str>,
) -> Result<PendingPluginImport> {
    if raw.len() > MAX_MANIFEST_BYTES {
        bail!("插件清单体积超过 512KB 上限");
    }
    let sha = sha256_hex(raw);
    if let Some(exp) = expected_sha256.map(str::trim).filter(|s| !s.is_empty())
        && !sha.eq_ignore_ascii_case(exp)
    {
        bail!("插件 SHA-256 校验失败（期望 {exp}，实际 {sha}）");
    }
    let text = std::str::from_utf8(strip_utf8_bom(raw)).context("插件清单不是有效的 UTF-8 文本")?;
    let manifest: ProviderManifest =
        serde_json::from_str(text).context("无法解析 .ovp.json 插件清单格式")?;
    validate_manifest(&manifest)?;
    if is_builtin_id(&manifest.id) {
        bail!("插件 ID「{}」与内置模板冲突，请修改插件 ID", manifest.id);
    }
    let pretty = serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| text.to_string());
    let already_installed = plugins_dir()
        .join(format!("{}.ovp.json", manifest.id))
        .is_file();
    Ok(PendingPluginImport {
        manifest,
        source_url,
        source_label,
        raw_json: pretty,
        sha256: sha,
        already_installed,
    })
}

fn local_label(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("本地文件")
        .to_owned()
}

pub fn preview_file(path: &Path) -> Result<PendingPluginImport> {
    let raw = read_file_bounded(path, MAX_MANIFEST_BYTES)?;
    let label = local_label(path);
    preview_manifest_bytes(&raw, None, label, None)
}

fn parse_local_smart_bytes(path: &Path, raw: &[u8]) -> Result<SmartUrlPayload> {
    let clean = strip_utf8_bom(raw);
    let v: Value = serde_json::from_slice(clean)
        .with_context(|| format!("不是有效的 JSON 文件：{}", path.display()))?;
    if v.get("ovppIndex").is_some() {
        let mut idx: PluginIndex =
            serde_json::from_value(v).context("解析本地插件源目录 JSON 失败")?;
        if idx.ovpp_index != 1 {
            bail!("不支持的插件源版本 ovppIndex={}", idx.ovpp_index);
        }
        if let Some(parent) = path.parent() {
            resolve_index_entry_urls(&mut idx, parent);
        }
        return Ok(SmartUrlPayload::Index(idx));
    }
    let label = local_label(path);
    let pending = preview_manifest_bytes(raw, None, label, None)?;
    Ok(SmartUrlPayload::Single(Box::new(pending)))
}

/// 智能加载本地文件：自动区分单个 `.ovp.json` 插件与本地 `index.json` 插件源目录
pub fn load_local_smart(path: &Path) -> Result<SmartUrlPayload> {
    let raw = read_file_bounded(path, MAX_MANIFEST_BYTES)?;
    parse_local_smart_bytes(path, &raw)
}

async fn load_local_smart_async(path: &Path) -> Result<SmartUrlPayload> {
    let raw = read_file_bounded_async(path, MAX_MANIFEST_BYTES).await?;
    parse_local_smart_bytes(path, &raw)
}

/// 导入用户选择的本地文件或拖拽的文件/文件夹：
/// - 单个 `.ovp.json`：进入安全审查预览（`pending_review`），供用户核对域名/命令后确认安装；
/// - 本地 `index.json`：识别为本地插件源（`local_indices`）并自动解析相对路径；
/// - 多个 `.ovp.json` 或文件夹：安全网络插件直接安装，需 `localExec` 的插件放入 `pending_review` 逐个审查。
pub fn import_local_paths(paths: &[PathBuf]) -> LocalBatchImportResult {
    let mut out = LocalBatchImportResult::default();
    let mut files: Vec<PathBuf> = Vec::new();
    for p in paths {
        if p.is_dir() {
            match std::fs::read_dir(p) {
                Ok(rd) => {
                    let remaining = MAX_BATCH_IMPORT_FILES.saturating_sub(files.len());
                    let mut dir_files: Vec<PathBuf> =
                        rd.filter_map(std::result::Result::ok)
                            .map(|e| e.path())
                            .filter(|fp| {
                                fp.is_file()
                                    && fp.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                                        n.to_ascii_lowercase().ends_with(".ovp.json")
                                    })
                            })
                            .take(remaining.saturating_add(1))
                            .collect();
                    dir_files.sort();
                    if dir_files.is_empty() {
                        out.errors
                            .push(format!("文件夹「{}」内未找到 .ovp.json 文件", p.display()));
                    } else {
                        if dir_files.len() > remaining {
                            out.errors.push(format!(
                            "批量导入最多处理 {MAX_BATCH_IMPORT_FILES} 个文件，已跳过文件夹「{}」中的部分文件",
                            p.display()
                        ));
                        }
                        files.extend(dir_files.into_iter().take(remaining));
                    }
                }
                Err(e) => out
                    .errors
                    .push(format!("无法读取文件夹「{}」：{e}", p.display())),
            }
        } else if p.is_file() {
            if files.len() < MAX_BATCH_IMPORT_FILES {
                files.push(p.clone());
            } else {
                out.errors.push(format!(
                    "批量导入最多处理 {MAX_BATCH_IMPORT_FILES} 个文件，已跳过「{}」",
                    p.display()
                ));
            }
        } else {
            out.errors.push(format!("找不到本地文件：{}", p.display()));
        }
    }
    files.sort();
    files.dedup();
    let single_mode = files.len() == 1;
    for path in files {
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("本地文件")
            .to_string();
        match load_local_smart(&path) {
            Ok(SmartUrlPayload::Index(idx)) => {
                out.local_indices
                    .push((path.to_string_lossy().into_owned(), idx));
            }
            Ok(SmartUrlPayload::Single(pending)) => {
                if single_mode || pending.manifest.transport.requires_local_exec() {
                    out.pending_review.push(*pending);
                } else {
                    match install_plugin(&pending, false) {
                        Ok(p) => out.installed.push(p),
                        Err(e) => out.errors.push(format!("「{fname}」安装失败：{e:#}")),
                    }
                }
            }
            Err(e) => {
                out.errors.push(format!("「{fname}」解析失败：{e:#}"));
            }
        }
    }
    out
}

async fn fetch_remote_bytes(url: &str, action: &str) -> Result<(Url, Vec<u8>)> {
    let parsed = super::manifest::validate_fetch_url(url)?;
    let resp = shared_https_client()
        .get(parsed.clone())
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| e.without_url())
        .with_context(|| format!("{action}失败"))?;
    if !resp.status().is_success() {
        bail!("{action}失败：HTTP {}", resp.status());
    }
    Ok((
        parsed,
        read_response_bounded(resp, MAX_MANIFEST_BYTES).await?,
    ))
}

pub async fn preview_url(url: &str, expected_sha256: Option<&str>) -> Result<PendingPluginImport> {
    if let Some(local_path) = resolve_local_input_path(url) {
        let raw = read_file_bounded_async(&local_path, MAX_MANIFEST_BYTES).await?;
        let label = local_label(&local_path);
        return preview_manifest_bytes(&raw, None, label, expected_sha256);
    }
    let (parsed, bytes) = fetch_remote_bytes(url, "下载插件清单").await?;
    preview_manifest_bytes(
        &bytes,
        Some(parsed.to_string()),
        parsed.to_string(),
        expected_sha256,
    )
}

/// 智能拉取任意插件或插件源（支持 HTTPS / 本机回环 URL 以及本地文件路径）
pub async fn fetch_smart_url(url: &str) -> Result<SmartUrlPayload> {
    if let Some(local_path) = resolve_local_input_path(url) {
        return load_local_smart_async(&local_path).await;
    }
    let (parsed, bytes) = fetch_remote_bytes(url, "拉取远程地址").await?;
    let v: Value =
        serde_json::from_slice(strip_utf8_bom(&bytes)).context("返回内容不是有效的 JSON")?;
    if v.get("ovppIndex").is_some() {
        let mut idx: PluginIndex = serde_json::from_value(v).context("解析插件源目录 JSON 失败")?;
        if idx.ovpp_index != 1 {
            bail!("不支持的插件源版本 ovppIndex={}", idx.ovpp_index);
        }
        resolve_remote_index_entry_urls(&mut idx, &parsed)?;
        return Ok(SmartUrlPayload::Index(idx));
    }
    let pending =
        preview_manifest_bytes(&bytes, Some(parsed.to_string()), parsed.to_string(), None)?;
    Ok(SmartUrlPayload::Single(Box::new(pending)))
}

pub async fn fetch_index(url: &str) -> Result<PluginIndex> {
    if let Some(local_path) = resolve_local_input_path(url) {
        match load_local_smart_async(&local_path).await? {
            SmartUrlPayload::Index(idx) => return Ok(idx),
            SmartUrlPayload::Single(_) => {
                bail!("该本地文件是单个插件清单，不是 index.json 插件源")
            }
        }
    }
    let (parsed, bytes) = fetch_remote_bytes(url, "拉取插件源目录").await?;
    let mut idx: PluginIndex =
        serde_json::from_slice(strip_utf8_bom(&bytes)).context("解析插件源 JSON 失败")?;
    if idx.ovpp_index != 1 {
        bail!("不支持的插件源版本 ovppIndex={}", idx.ovpp_index);
    }
    resolve_remote_index_entry_urls(&mut idx, &parsed)?;
    Ok(idx)
}

/// 校验订阅 ID 与下载到的清单相符，单项导入与批量安装共用。
pub async fn preview_index_entry(entry: &PluginIndexEntry) -> Result<PendingPluginImport> {
    let pending = preview_url(&entry.url, entry.sha256.as_deref()).await?;
    if pending.manifest.id != entry.id {
        bail!(
            "订阅项 ID「{}」与清单 ID「{}」不匹配",
            entry.id,
            pending.manifest.id
        );
    }
    Ok(pending)
}

/// 批量拉取并安装插件源条目（跳过需要 localExec 的本地命令插件以保障安全）
pub async fn install_from_index_entries(
    entries: Vec<PluginIndexEntry>,
) -> (Vec<InstalledPlugin>, Vec<String>) {
    let mut installed = Vec::new();
    let mut errors = Vec::new();
    for entry in entries {
        match preview_index_entry(&entry).await {
            Ok(pending) => {
                if pending.manifest.transport.requires_local_exec() {
                    errors.push(format!("「{}」需本地执行授权，请单独审查安装", entry.name));
                    continue;
                }
                let res = tokio::task::spawn_blocking(move || install_plugin(&pending, false))
                    .await
                    .map_err(|_| anyhow::anyhow!("插件安装任务异常退出"))
                    .and_then(|r| r);
                match res {
                    Ok(p) => installed.push(p),
                    Err(e) => errors.push(format!("「{}」安装失败：{e:#}", entry.name)),
                }
            }
            Err(e) => errors.push(format!("「{}」拉取失败：{e:#}", entry.name)),
        }
    }
    (installed, errors)
}

pub fn install_plugin(
    pending: &PendingPluginImport,
    approved_local_exec: bool,
) -> Result<InstalledPlugin> {
    validate_manifest(&pending.manifest)?;
    if is_builtin_id(&pending.manifest.id) {
        bail!("不能覆盖内置模板「{}」", pending.manifest.id);
    }
    if pending.manifest.transport.requires_local_exec() && !approved_local_exec {
        bail!("此插件请求执行本地命令，需勾选授权后才能安装");
    }
    let path = plugins_dir().join(format!("{}.ovp.json", pending.manifest.id));
    let disk_bytes = pending.raw_json.as_bytes();
    let disk_sha256 = sha256_hex(disk_bytes);
    write_file_atomic(&path, disk_bytes)
        .with_context(|| format!("保存插件清单失败：{}", path.display()))?;
    let now = now_ms();
    let mut meta = load_registry_meta();
    meta.entries.insert(
        pending.manifest.id.clone(),
        InstalledMeta {
            source_url: pending.source_url.clone(),
            sha256: pending.sha256.clone(),
            disk_sha256,
            approved_local_exec,
            installed_at: now,
        },
    );
    save_registry_meta(&meta)?;
    Ok(InstalledPlugin {
        manifest: pending.manifest.clone(),
        builtin: false,
        source_url: pending.source_url.clone(),
        sha256: pending.sha256.clone(),
        approved_local_exec,
        installed_at: now,
    })
}

pub fn uninstall_plugin(id: &str) -> Result<()> {
    validate_id(id)?;
    if is_builtin_id(id) {
        bail!("内置标准模板不可卸载");
    }
    evict_plugin_runtime(id);
    let path = plugins_dir().join(format!("{id}.ovp.json"));
    if path.is_file() {
        std::fs::remove_file(&path)
            .with_context(|| format!("删除插件清单失败：{}", path.display()))?;
    }
    // 顺带清理早期版本遗留的外部 .icon 缓存文件
    let legacy_icon = plugins_dir().join(format!("{id}.icon"));
    if legacy_icon.is_file() {
        let _ = std::fs::remove_file(&legacy_icon);
    }
    let mut meta = load_registry_meta();
    meta.entries.remove(id);
    save_registry_meta(&meta)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn subscription_checks_id_before_single_or_batch_install() {
        let mut manifest = crate::plugin::builtin_plugins().remove(1).manifest;
        manifest.id = "test-plugin".into();
        let path = std::env::temp_dir().join(format!("ov-{}.json", uuid::Uuid::new_v4()));
        std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let mut entry = index_with(path.to_str().unwrap()).plugins.remove(0);
        preview_index_entry(&entry).await.unwrap();
        entry.id = "different-id".into();
        assert!(
            preview_index_entry(&entry)
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("不匹配")
        );
        let (installed, errors) = install_from_index_entries(vec![entry]).await;
        std::fs::remove_file(path).unwrap();
        assert!(installed.is_empty());
        assert_eq!(errors.len(), 1);
    }

    fn index_with(url: &str) -> PluginIndex {
        PluginIndex {
            ovpp_index: 1,
            name: "test".into(),
            description: String::new(),
            plugins: vec![PluginIndexEntry {
                id: "test-plugin".into(),
                name: "Test plugin".into(),
                short_name: String::new(),
                version: "1.0.0".into(),
                protocol: String::new(),
                icon: None,
                icon_svg: None,
                description: String::new(),
                url: url.into(),
                sha256: None,
                requires_login: false,
            }],
        }
    }

    #[test]
    fn remote_index_rejects_local_file_urls() {
        for raw in [
            "file://server/share/plugin.json",
            r"C:\secret\plugin.json",
            r"\server\share\plugin.json",
        ] {
            let mut idx = index_with(raw);
            assert!(
                resolve_remote_index_entry_urls(
                    &mut idx,
                    &Url::parse("https://example.com/index.json").unwrap()
                )
                .is_err(),
                "accepted local path: {raw}"
            );
        }
    }

    #[test]
    fn remote_index_resolves_relative_https_url() {
        let mut idx = index_with("plugins/test.json");
        resolve_remote_index_entry_urls(
            &mut idx,
            &Url::parse("https://example.com/catalog/index.json").unwrap(),
        )
        .unwrap();
        assert_eq!(
            idx.plugins[0].url,
            "https://example.com/catalog/plugins/test.json"
        );
    }

    #[test]
    fn remote_index_cannot_point_at_local_http_services() {
        for raw in [
            "http://127.0.0.1:8765/plugin.json",
            "http://localhost/plugin.json",
        ] {
            let mut idx = index_with(raw);
            assert!(
                resolve_remote_index_entry_urls(
                    &mut idx,
                    &Url::parse("https://example.com/index.json").unwrap()
                )
                .is_err(),
                "accepted loopback HTTP from remote index: {raw}"
            );
        }
    }

    #[test]
    fn local_http_index_can_resolve_loopback_entries() {
        let mut idx = index_with("plugins/test.json");
        resolve_remote_index_entry_urls(
            &mut idx,
            &Url::parse("http://127.0.0.1:8765/catalog/index.json").unwrap(),
        )
        .unwrap();
        assert_eq!(
            idx.plugins[0].url,
            "http://127.0.0.1:8765/catalog/plugins/test.json"
        );
    }

    #[test]
    fn remote_index_validates_optional_embedded_icon_svg() {
        let mut bad = index_with("plugins/test.json");
        bad.plugins[0].icon_svg = Some(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><script>alert(1)</script></svg>"#
                .into(),
        );
        assert!(
            resolve_remote_index_entry_urls(
                &mut bad,
                &Url::parse("https://example.com/catalog/index.json").unwrap()
            )
            .is_err()
        );

        let mut good = index_with("plugins/test.json");
        good.plugins[0].icon_svg = Some(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><circle cx="12" cy="12" r="8"/></svg>"#
                .into(),
        );
        resolve_remote_index_entry_urls(
            &mut good,
            &Url::parse("https://example.com/catalog/index.json").unwrap(),
        )
        .unwrap();
        assert!(good.plugins[0].icon_svg.is_some());
    }

    #[tokio::test]
    async fn local_manifest_limits_are_identical_on_both_read_paths() {
        let path = std::env::temp_dir().join(format!("oddly-read-{}.json", uuid::Uuid::new_v4()));
        for size in [0, 1, 1023, 1024, 1025, 4096] {
            let bytes = vec![42; size];
            std::fs::write(&path, &bytes).unwrap();
            for result in [
                read_file_bounded(&path, 1024),
                read_file_bounded_async(&path, 1024).await,
            ] {
                if size <= 1024 {
                    assert_eq!(result.unwrap(), bytes);
                } else {
                    assert!(result.is_err());
                }
            }
        }
        std::fs::remove_file(&path).unwrap();
    }
}
