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
use std::collections::{BTreeMap, HashSet};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;
use url::Url;

const MAX_BATCH_IMPORT_FILES: usize = 256;
const MAX_ZIP_BYTES: usize = 32 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 4096;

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

fn read_bounded(reader: impl Read, max_bytes: usize) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    reader
        .take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut raw)?;
    if raw.len() > max_bytes {
        bail!("文件体积超过 {}KB 上限", max_bytes / 1024);
    }
    Ok(raw)
}

fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("打开本地文件失败：{}", path.display()))?;
    read_bounded(file, max_bytes).with_context(|| format!("读取本地文件失败：{}", path.display()))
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

fn is_manifest_filename(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".ovp.json")
}

fn queue_local_preview(
    pending: PendingPluginImport,
    seen_ids: &mut HashSet<String>,
    out: &mut LocalBatchImportResult,
) {
    if seen_ids.insert(pending.manifest.id.clone()) {
        out.pending_review.push(pending);
    } else {
        out.errors.push(format!(
            "「{}」的插件 ID「{}」重复，已跳过",
            pending.source_label, pending.manifest.id
        ));
    }
}

fn import_zip_manifests(
    path: &Path,
    label: &str,
    remaining: &mut usize,
    seen_ids: &mut HashSet<String>,
    out: &mut LocalBatchImportResult,
) -> Result<()> {
    let raw = read_file_bounded(path, MAX_ZIP_BYTES)?;
    let mut archive = zip::ZipArchive::new(Cursor::new(raw)).context("无法打开 ZIP 压缩包")?;
    if archive.len() > MAX_ZIP_ENTRIES {
        bail!("ZIP 文件条目超过 {MAX_ZIP_ENTRIES} 个");
    }

    // 只在内存中读取清单，不解压其他文件，也不将包内路径用于磁盘操作。
    let mut found_manifest = false;
    for index in 0..archive.len() {
        let name = match archive.name_for_index(index) {
            Some(Ok(name)) => name,
            Some(Err(e)) => {
                out.errors.push(format!(
                    "「{label}」中第 {} 个条目的名称无效：{e}",
                    index + 1
                ));
                continue;
            }
            None => break,
        };
        let filename = name.rsplit(['/', '\\']).next().unwrap_or_default();
        if !is_manifest_filename(filename)
            || filename.starts_with("._")
            || name.split(['/', '\\']).any(|part| part == "__MACOSX")
        {
            continue;
        }
        found_manifest = true;
        if *remaining == 0 {
            bail!("批量导入最多处理 {MAX_BATCH_IMPORT_FILES} 个文件，已跳过包中剩余清单");
        }
        *remaining -= 1;
        let entry_label = format!("{label} / {name}");
        let preview = (|| {
            let entry = archive.by_index(index).context("无法读取 ZIP 条目")?;
            if !entry.is_file() || entry.enclosed_name().is_none() {
                bail!("ZIP 条目不是路径有效的普通文件");
            }
            let size = entry.size();
            if size > MAX_MANIFEST_BYTES as u64 {
                bail!("插件清单体积超过 {}KB 上限", MAX_MANIFEST_BYTES / 1024);
            }
            let raw = read_bounded(entry, MAX_MANIFEST_BYTES)?;
            if raw.len() as u64 != size {
                bail!("ZIP 条目解压后的大小与声明不符");
            }
            preview_manifest_bytes(&raw, None, entry_label.clone(), None)
        })();
        match preview {
            Ok(pending) => queue_local_preview(pending, seen_ids, out),
            Err(e) => out.errors.push(format!("「{entry_label}」解析失败：{e:#}")),
        }
    }
    if !found_manifest {
        bail!("ZIP 压缩包内未找到 .ovp.json 文件");
    }
    Ok(())
}

/// 解析用户选择或拖入的文件。普通清单和 ZIP 包内的清单进入同一个安装确认列表。
pub fn import_local_paths(paths: &[PathBuf]) -> LocalBatchImportResult {
    let mut out = LocalBatchImportResult::default();
    let mut files: Vec<PathBuf> = Vec::new();
    for p in paths {
        if p.is_dir() {
            match std::fs::read_dir(p) {
                Ok(rd) => {
                    let remaining = MAX_BATCH_IMPORT_FILES.saturating_sub(files.len());
                    let mut dir_files: Vec<PathBuf> = rd
                        .filter_map(std::result::Result::ok)
                        .map(|e| e.path())
                        .filter(|fp| {
                            fp.is_file()
                                && fp
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .is_some_and(is_manifest_filename)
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
    let mut seen_ids = HashSet::new();
    // 为独立文件预留名额，其余名额由所有 ZIP 压缩包共享。
    let is_zip = |path: &Path| {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    };
    let mut remaining = MAX_BATCH_IMPORT_FILES - files.iter().filter(|path| !is_zip(path)).count();
    for path in files {
        let fname = local_label(&path);
        if is_zip(&path) {
            if let Err(e) =
                import_zip_manifests(&path, &fname, &mut remaining, &mut seen_ids, &mut out)
            {
                out.errors.push(format!("「{fname}」解析失败：{e:#}"));
            }
            continue;
        }
        match load_local_smart(&path) {
            Ok(SmartUrlPayload::Index(idx)) => {
                out.local_indices
                    .push((path.to_string_lossy().into_owned(), idx));
            }
            Ok(SmartUrlPayload::Single(pending)) => {
                queue_local_preview(*pending, &mut seen_ids, &mut out);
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
    use std::io::Write;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    fn zip_manifest(id: &str) -> Vec<u8> {
        let mut manifest = crate::plugin::builtin_plugins().remove(1).manifest;
        manifest.id = id.into();
        serde_json::to_vec(&manifest).unwrap()
    }

    fn zip_fixture(entries: &[(&str, &[u8])]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("ov-{}.ZIP", uuid::Uuid::new_v4()));
        let mut zip = ZipWriter::new(std::fs::File::create(&path).unwrap());
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, bytes) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    #[test]
    fn zip_import_previews_root_and_nested_manifests_and_ignores_attachments() {
        let root = zip_manifest("zip-root");
        let nested = zip_manifest("zip-nested");
        let path = zip_fixture(&[
            ("root.ovp.json", &root),
            ("子目录/nested.OVP.JSON", &nested),
            ("index.json", br#"{"ovppIndex":1}"#),
            ("script.ps1", b"unused"),
            ("__MACOSX/._root.ovp.json", b"metadata"),
        ]);

        let result = import_local_paths(std::slice::from_ref(&path));
        std::fs::remove_file(&path).unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert!(result.local_indices.is_empty());
        assert_eq!(result.pending_review.len(), 2);
        for (pending, (id, name)) in result.pending_review.iter().zip([
            ("zip-root", "root.ovp.json"),
            ("zip-nested", "子目录/nested.OVP.JSON"),
        ]) {
            assert_eq!(pending.manifest.id, id);
            assert_eq!(
                pending.source_label,
                format!("{} / {name}", local_label(&path))
            );
        }
    }

    #[test]
    fn zip_import_reports_invalid_entries_and_deduplicates_with_loose_files() {
        let valid = zip_manifest("zip-unique");
        let unsafe_entry = zip_manifest("zip-unsafe");
        let duplicate = zip_manifest("zip-duplicate");
        let oversize = vec![b' '; MAX_MANIFEST_BYTES + 1];
        let archive = zip_fixture(&[
            ("bad.ovp.json", b"invalid JSON"),
            ("too-large.ovp.json", &oversize),
            ("../outside.ovp.json", &unsafe_entry),
            ("duplicate.ovp.json", &duplicate),
            ("valid.ovp.json", &valid),
        ]);
        let standalone = archive.with_extension("ovp.json");
        std::fs::write(&standalone, duplicate).unwrap();

        let result = import_local_paths(&[archive.clone(), standalone.clone()]);
        std::fs::remove_file(archive).unwrap();
        std::fs::remove_file(standalone).unwrap();
        assert_eq!(result.pending_review.len(), 2);
        assert_eq!(result.errors.len(), 4, "{:?}", result.errors);
        for expected in ["bad.ovp.json", "512KB", "../outside.ovp.json", "重复"] {
            assert!(result.errors.iter().any(|err| err.contains(expected)));
        }
    }

    #[test]
    fn zip_import_reports_empty_or_corrupt_archive() {
        let empty = zip_fixture(&[("readme.txt", b"no manifests")]);
        let corrupt = empty.with_extension("broken.zip");
        std::fs::write(&corrupt, b"invalid ZIP").unwrap();

        let result = import_local_paths(&[empty.clone(), corrupt.clone()]);
        std::fs::remove_file(empty).unwrap();
        std::fs::remove_file(corrupt).unwrap();
        assert!(result.pending_review.is_empty());
        assert_eq!(result.errors.len(), 2);
        assert!(
            result
                .errors
                .iter()
                .any(|err| err.contains("未找到 .ovp.json"))
        );
        assert!(result.errors.iter().any(|err| err.contains("无法打开 ZIP")));
    }

    #[test]
    fn zip_import_shares_the_batch_limit_and_keeps_loose_files() {
        let manifests: Vec<_> = (0..MAX_BATCH_IMPORT_FILES)
            .map(|i| {
                (
                    format!("{i}.ovp.json"),
                    zip_manifest(&format!("zip-batch-{i}")),
                )
            })
            .collect();
        let entries: Vec<_> = manifests
            .iter()
            .map(|(name, raw)| (name.as_str(), raw.as_slice()))
            .collect();
        let archive = zip_fixture(&entries);
        let standalone = archive.with_extension("ovp.json");
        std::fs::write(&standalone, zip_manifest("loose-batch")).unwrap();

        let result = import_local_paths(&[archive.clone(), standalone.clone()]);
        std::fs::remove_file(archive).unwrap();
        std::fs::remove_file(standalone).unwrap();
        assert_eq!(result.pending_review.len(), MAX_BATCH_IMPORT_FILES);
        assert!(
            result
                .pending_review
                .iter()
                .any(|item| item.manifest.id == "loose-batch")
        );
        assert_eq!(result.errors.len(), 1);
        assert!(result.errors[0].contains("已跳过包中剩余清单"));
    }

    #[test]
    fn local_multi_file_import_queues_one_review_batch() {
        let dir = std::env::temp_dir().join(format!("ov-batch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut paths = Vec::new();
        for (id, name) in [("batch-one", "Batch One"), ("batch-two", "Batch Two")] {
            let mut manifest = crate::plugin::builtin_plugins().remove(1).manifest;
            manifest.id = id.into();
            manifest.name = name.into();
            let path = dir.join(format!("{id}.ovp.json"));
            std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
            paths.push(path);
        }

        let result = import_local_paths(&paths);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(result.pending_review.len(), 2);
        assert!(result.errors.is_empty());
    }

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
