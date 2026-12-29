//! 按需下载与动态加载字体包（不内嵌于可执行文件，显著减小安装包体积）：
//! - 支持 MiSans（小米官方 CDN）、HarmonyOS Sans（华为官方 CDN）、OPPO Sans（jsDelivr / GitHub 镜像）
//! - 对官方 ZIP 包使用 HTTP Range 精准读取 Central Directory 并仅拉取所需 3 个字重，节省约 70% 流量
//! - 严格检查 HTTP 206、防 ZIP 炸弹上限、CRC-32 + 尺寸 + TrueType/OpenType 魔数校验，并全部在后台阻塞线程池解压与原子落盘
use anyhow::{Context as _, Result, anyhow, bail};
use flate2::Crc;
use flate2::read::DeflateDecoder;
use futures_util::StreamExt as _;
use gpui_kit::App;
use oddly_core::util::{data_dir, shared_https_client, write_file_atomic};
use std::borrow::Cow;
use std::collections::HashSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const MAX_CD_BYTES: u64 = 2 * 1024 * 1024;
const MAX_FONT_FILE_BYTES: u64 = 40 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum FontDownloadState {
    Downloading { progress: f32, detail: String },
    Error(String),
}

#[derive(Clone, Copy, Debug)]
pub enum FontSource {
    /// 官方 ZIP 压缩包：通过 HTTP Range 精准提取指定文件名的 .ttf 条目
    ZipRange {
        url: &'static str,
        /// `(ZIP 内路径后缀匹配, 本地保存文件名)`
        entries: &'static [(&'static str, &'static str)],
    },
    /// 直链 TTF：每个字重支持主/备多镜像 URL
    DirectFiles {
        /// `(本地保存文件名, 候选下载 URL 列表)`
        files: &'static [(&'static str, &'static [&'static str])],
    },
}

#[derive(Clone, Copy, Debug)]
pub struct FontPack {
    pub id: &'static str,
    pub display_name: &'static str,
    pub family_name: &'static str,
    pub vendor_desc: &'static str,
    pub size_hint: &'static str,
    pub weights_hint: &'static str,
    pub source: FontSource,
}

pub const FONT_PACKS: &[FontPack] = &[
    FontPack {
        id: "misans",
        display_name: "MiSans",
        family_name: "MiSans",
        vendor_desc: "小米官方开源免费字体，笔画利落、中英文混排清晰",
        size_hint: "约 15 MB",
        weights_hint: "Regular 400 · Medium 500 · Semibold 600",
        source: FontSource::ZipRange {
            url: "https://cdn.cnbj1.fds.api.mi-img.com/vipmlmodel/font/MiSans/MiSans.zip",
            entries: &[
                ("MiSans-Regular.ttf", "MiSans-Regular.ttf"),
                ("MiSans-Medium.ttf", "MiSans-Medium.ttf"),
                ("MiSans-Semibold.ttf", "MiSans-Semibold.ttf"),
            ],
        },
    },
    FontPack {
        id: "harmonyos",
        display_name: "HarmonyOS Sans",
        family_name: "HarmonyOS Sans SC",
        vendor_desc: "华为鸿蒙官方字体，字形舒展均衡、长文阅读舒适",
        size_hint: "约 16 MB",
        weights_hint: "Regular 400 · Medium 500 · Bold 700",
        source: FontSource::ZipRange {
            url: "https://developer.huawei.com/images/download/general/HarmonyOS-Sans.zip",
            entries: &[
                (
                    "HarmonyOS_Sans_SC_Regular.ttf",
                    "HarmonyOS_Sans_SC_Regular.ttf",
                ),
                (
                    "HarmonyOS_Sans_SC_Medium.ttf",
                    "HarmonyOS_Sans_SC_Medium.ttf",
                ),
                ("HarmonyOS_Sans_SC_Bold.ttf", "HarmonyOS_Sans_SC_Bold.ttf"),
            ],
        },
    },
    FontPack {
        id: "opposans",
        display_name: "OPPO Sans",
        family_name: "OPPO Sans",
        vendor_desc: "OPPO 官方免费商用字体，现代几何感强、数字精致",
        size_hint: "约 30 MB",
        weights_hint: "Regular 400 · Medium 500 · Bold 700",
        source: FontSource::DirectFiles {
            files: &[
                (
                    "OPPOSans-Regular.ttf",
                    &[
                        "https://cdn.jsdelivr.net/gh/kelsuita/OPPOSans-Android11@main/system/fonts/OPPOSans-Regular.ttf",
                        "https://raw.githubusercontent.com/kelsuita/OPPOSans-Android11/main/system/fonts/OPPOSans-Regular.ttf",
                    ],
                ),
                (
                    "OPPOSans-Medium.ttf",
                    &[
                        "https://cdn.jsdelivr.net/gh/kelsuita/OPPOSans-Android11@main/system/fonts/OPPOSans-Medium.ttf",
                        "https://raw.githubusercontent.com/kelsuita/OPPOSans-Android11/main/system/fonts/OPPOSans-Medium.ttf",
                    ],
                ),
                (
                    "OPPOSans-Bold.ttf",
                    &[
                        "https://cdn.jsdelivr.net/gh/kelsuita/OPPOSans-Android11@main/system/fonts/OPPOSans-Bold.ttf",
                        "https://raw.githubusercontent.com/kelsuita/OPPOSans-Android11/main/system/fonts/OPPOSans-Bold.ttf",
                    ],
                ),
            ],
        },
    },
];

static LOADED_PACKS: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();

fn loaded_packs() -> &'static Mutex<HashSet<&'static str>> {
    LOADED_PACKS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn find_pack(id: &str) -> Option<&'static FontPack> {
    FONT_PACKS.iter().find(|p| p.id == id)
}

pub fn is_valid_font_id(id: &str) -> bool {
    id == "system" || find_pack(id).is_some()
}

pub fn font_display_name(id: &str) -> &'static str {
    find_pack(id).map(|p| p.display_name).unwrap_or("系统字体")
}

pub fn fonts_root_dir() -> PathBuf {
    data_dir().join("fonts")
}

pub fn pack_dir(id: &str) -> PathBuf {
    fonts_root_dir().join(id)
}

fn expected_filenames(pack: &FontPack) -> Vec<&'static str> {
    match pack.source {
        FontSource::ZipRange { entries, .. } => entries.iter().map(|(_, local)| *local).collect(),
        FontSource::DirectFiles { files } => files.iter().map(|(local, _)| *local).collect(),
    }
}

/// 检查字体包是否已完整下载到本地数据目录
pub fn is_pack_downloaded(id: &str) -> bool {
    let Some(pack) = find_pack(id) else {
        return false;
    };
    let dir = pack_dir(id);
    expected_filenames(pack).into_iter().all(|name| {
        std::fs::metadata(dir.join(name))
            .map(|m| m.is_file() && m.len() > 100_000)
            .unwrap_or(false)
    })
}

/// 检查指定字体是否已安装在操作系统中（或已动态注册到 GPUI）
pub fn is_family_available_in_gpui(family_name: &str, cx: &App) -> bool {
    cx.text_system()
        .all_font_names()
        .iter()
        .any(|name| name.eq_ignore_ascii_case(family_name))
}

/// 校验 TrueType / OpenType 字体文件魔数
pub fn is_valid_font_bytes(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    matches!(
        &bytes[..4],
        [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" | b"ttcf"
    )
}

/// 从磁盘读取已下载字体包的原始字节（可在后台阻塞线程执行，不阻塞 GPUI UI 线程）
pub fn read_pack_blobs(id: &str) -> Option<Vec<Cow<'static, [u8]>>> {
    let pack = find_pack(id)?;
    let dir = pack_dir(id);
    let mut blobs: Vec<Cow<'static, [u8]>> = Vec::new();
    for name in expected_filenames(pack) {
        let path = dir.join(name);
        let bytes = std::fs::read(&path).ok()?;
        if !is_valid_font_bytes(&bytes) {
            return None;
        }
        blobs.push(Cow::Owned(bytes));
    }
    (!blobs.is_empty()).then_some(blobs)
}

/// 查询指定字体包是否已经注册到当前进程 GPUI 文本系统
pub fn is_pack_loaded(id: &str) -> bool {
    find_pack(id).is_some_and(|pack| {
        loaded_packs()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(pack.id)
    })
}

/// 将已读取的字体字节注册到 GPUI（自动去重避免重复注册）
pub fn register_pack_blobs(id: &str, blobs: Vec<Cow<'static, [u8]>>, cx: &mut App) -> Result<bool> {
    let Some(pack) = find_pack(id) else {
        return Ok(false);
    };
    if loaded_packs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(pack.id)
    {
        return Ok(true);
    }
    if blobs.is_empty() {
        return Ok(false);
    }
    cx.text_system()
        .add_fonts(blobs)
        .with_context(|| format!("注册字体 {} 失败", pack.display_name))?;
    loaded_packs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(pack.id);
    Ok(true)
}

/// 将单个已下载字体包注册到 GPUI 文本系统（支持运行时热加载且幂等去重）
pub fn load_pack_into_gpui(id: &str, cx: &mut App) -> Result<bool> {
    let Some(pack) = find_pack(id) else {
        return Ok(false);
    };
    if loaded_packs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(pack.id)
    {
        return Ok(true);
    }
    let Some(blobs) = read_pack_blobs(pack.id) else {
        return Ok(false);
    };
    register_pack_blobs(pack.id, blobs, cx)
}

/// 启动时仅同步加载当前激活的已下载字体包（其余已下载字体包交由后台异步加载，显著加快冷启动）
pub fn load_active_font_sync(active_id: &str, cx: &mut App) {
    if active_id != "system"
        && is_pack_downloaded(active_id)
        && let Err(err) = load_pack_into_gpui(active_id, cx)
    {
        eprintln!(
            "加载已下载字体 {} 失败：{err:#}",
            font_display_name(active_id)
        );
    }
}

/// 删除已下载的本地字体包以释放磁盘空间（强制校验内置白名单 ID，杜绝路径穿越）
pub fn remove_pack(id: &str) -> Result<()> {
    let pack = find_pack(id).ok_or_else(|| anyhow!("未知字体包：{id}"))?;
    let dir = pack_dir(pack.id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("删除字体目录 {} 失败", dir.display()))?;
    }
    loaded_packs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(pack.id);
    Ok(())
}

/// 异步下载并校验指定字体包，实时通过 `on_progress(0.0..=1.0, detail)` 汇报进度
pub async fn download_pack<F>(id: &str, mut on_progress: F) -> Result<()>
where
    F: FnMut(f32, String) + Send,
{
    let pack = find_pack(id).ok_or_else(|| anyhow!("未知字体包：{id}"))?;
    let dir = pack_dir(pack.id);
    let staging = fonts_root_dir().join(format!(".{}.staging-{}", pack.id, std::process::id()));
    let _ = tokio::fs::remove_dir_all(&staging).await;
    tokio::fs::create_dir_all(&staging)
        .await
        .with_context(|| format!("创建字体暂存目录 {} 失败", staging.display()))?;

    let client = shared_https_client();
    let res = match pack.source {
        FontSource::ZipRange { url, entries } => {
            download_zip_range_pack(client, url, entries, &staging, &mut on_progress).await
        }
        FontSource::DirectFiles { files } => {
            download_direct_files_pack(client, files, &staging, &mut on_progress).await
        }
    };

    if let Err(err) = res {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(err);
    }

    // 所有字重校验完毕后一次性原子落入目标目录，防止半截损坏字体包残留
    let expected = expected_filenames(pack);
    let staging_mv = staging.clone();
    let dir_mv = dir.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        std::fs::create_dir_all(&dir_mv)
            .with_context(|| format!("创建字体目录 {} 失败", dir_mv.display()))?;
        for name in expected {
            let src = staging_mv.join(name);
            let dst = dir_mv.join(name);
            let bytes = std::fs::read(&src)?;
            write_file_atomic(&dst, &bytes)?;
        }
        let _ = std::fs::remove_dir_all(&staging_mv);
        Ok(())
    })
    .await
    .context("字体安装线程异常")??;

    // 新包覆盖磁盘后允许重新注册到 GPUI
    loaded_packs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(pack.id);
    on_progress(1.0, "字体安装完成".into());
    Ok(())
}

#[derive(Debug, Clone)]
struct ZipCdEntry {
    name: String,
    compression_method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

fn find_eocd(tail: &[u8]) -> Option<(u64, u64)> {
    // End of Central Directory signature: PK\x05\x06 (22+ bytes)
    if tail.len() < 22 {
        return None;
    }
    for pos in (0..=tail.len() - 22).rev() {
        if &tail[pos..pos + 4] == b"PK\x05\x06" {
            let cd_size = u32::from_le_bytes(tail[pos + 12..pos + 16].try_into().ok()?) as u64;
            let cd_off = u32::from_le_bytes(tail[pos + 16..pos + 20].try_into().ok()?) as u64;
            return Some((cd_size, cd_off));
        }
    }
    None
}

fn parse_central_directory(cd: &[u8]) -> Vec<ZipCdEntry> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos.saturating_add(46) <= cd.len() && &cd[pos..pos + 4] == b"PK\x01\x02" {
        let compression_method = u16::from_le_bytes([cd[pos + 10], cd[pos + 11]]);
        let crc32 = u32::from_le_bytes([cd[pos + 16], cd[pos + 17], cd[pos + 18], cd[pos + 19]]);
        let compressed_size =
            u32::from_le_bytes([cd[pos + 20], cd[pos + 21], cd[pos + 22], cd[pos + 23]]) as u64;
        let uncompressed_size =
            u32::from_le_bytes([cd[pos + 24], cd[pos + 25], cd[pos + 26], cd[pos + 27]]) as u64;
        let fn_len = u16::from_le_bytes([cd[pos + 28], cd[pos + 29]]) as usize;
        let ex_len = u16::from_le_bytes([cd[pos + 30], cd[pos + 31]]) as usize;
        let cm_len = u16::from_le_bytes([cd[pos + 32], cd[pos + 33]]) as usize;
        let local_header_offset =
            u32::from_le_bytes([cd[pos + 42], cd[pos + 43], cd[pos + 44], cd[pos + 45]]) as u64;
        let Some(name_end) = pos.checked_add(46).and_then(|p| p.checked_add(fn_len)) else {
            break;
        };
        if name_end > cd.len() {
            break;
        }
        let name = String::from_utf8_lossy(&cd[pos + 46..name_end]).into_owned();
        out.push(ZipCdEntry {
            name,
            compression_method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });
        let Some(next_pos) = name_end
            .checked_add(ex_len)
            .and_then(|p| p.checked_add(cm_len))
        else {
            break;
        };
        pos = next_pos;
    }
    out
}

async fn fetch_range_bytes(
    client: &reqwest::Client,
    url: &str,
    start: u64,
    end_inclusive: u64,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    if end_inclusive < start {
        bail!("无效的 HTTP Range 区间");
    }
    let expected = end_inclusive
        .checked_sub(start)
        .and_then(|d| d.checked_add(1))
        .ok_or_else(|| anyhow!("Range 长度溢出"))?;
    if expected > max_bytes {
        bail!("字体分片大小超出安全上限");
    }
    let resp = client
        .get(url)
        .header(
            reqwest::header::RANGE,
            format!("bytes={start}-{end_inclusive}"),
        )
        .timeout(Duration::from_secs(45))
        .send()
        .await
        .context("请求字体包分片失败")?;
    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        bail!(
            "字体服务器不支持分片请求（期望 HTTP 206，收到 {}）",
            resp.status()
        );
    }
    let mut out = Vec::with_capacity(expected.min(2 * 1024 * 1024) as usize);
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("读取分片数据失败")?;
        if (out.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
            bail!("分片响应超出安全上限");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn download_zip_range_pack<F>(
    client: &reqwest::Client,
    url: &str,
    entries: &[(&str, &str)],
    dir: &Path,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(f32, String) + Send,
{
    on_progress(0.02, "正在读取官方字体索引…".into());
    let head = client
        .head(url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .context("连接官方字体服务器失败")?;
    if !head.status().is_success() {
        bail!("字体服务器返回 {}", head.status());
    }
    let total_zip_len = head
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n >= 22)
        .ok_or_else(|| anyhow!("无法获取有效的字体包总大小"))?;

    let tail_len = total_zip_len.min(65_536);
    let tail_start = total_zip_len
        .checked_sub(tail_len)
        .ok_or_else(|| anyhow!("字体包尾部偏移计算异常"))?;
    let tail_end = total_zip_len
        .checked_sub(1)
        .ok_or_else(|| anyhow!("字体包长度无效"))?;
    let tail = fetch_range_bytes(client, url, tail_start, tail_end, 65_536).await?;
    let (cd_size, cd_off) = find_eocd(&tail).ok_or_else(|| anyhow!("官方字体包索引解析失败"))?;
    if cd_size == 0 || cd_size > MAX_CD_BYTES {
        bail!("官方字体包目录索引大小异常（{cd_size} 字节）");
    }
    let cd_end = cd_off
        .checked_add(cd_size)
        .and_then(|v| v.checked_sub(1))
        .ok_or_else(|| anyhow!("ZIP Central Directory 偏移溢出"))?;
    if cd_end >= total_zip_len {
        bail!("ZIP Central Directory 超出文件边界");
    }
    let cd_bytes = fetch_range_bytes(client, url, cd_off, cd_end, MAX_CD_BYTES).await?;
    let all_entries = parse_central_directory(&cd_bytes);

    let mut targets: Vec<(&str, ZipCdEntry)> = Vec::with_capacity(entries.len());
    for &(suffix, local_name) in entries {
        let found = all_entries
            .iter()
            .find(|e| !e.name.contains("__MACOSX") && e.name.ends_with(suffix))
            .cloned()
            .ok_or_else(|| anyhow!("字体包中未找到 {suffix}"))?;
        if found.compressed_size == 0 || found.compressed_size > MAX_FONT_FILE_BYTES {
            bail!("字体条目 {local_name} 压缩大小超出安全上限");
        }
        if found.uncompressed_size > MAX_FONT_FILE_BYTES {
            bail!("字体条目 {local_name} 解压大小超出安全上限");
        }
        targets.push((local_name, found));
    }

    let total_download: u64 = targets
        .iter()
        .map(|(_, e)| e.compressed_size)
        .sum::<u64>()
        .max(1);
    let mut downloaded_done: u64 = 0;

    for (idx, (local_name, entry)) in targets.iter().enumerate() {
        let label = format!("正在下载 ({}/{}) {local_name}", idx + 1, targets.len());
        on_progress(
            (0.05 + 0.90 * (downloaded_done as f32 / total_download as f32)).min(0.95),
            label.clone(),
        );

        let lfh_end = entry
            .local_header_offset
            .checked_add(29)
            .ok_or_else(|| anyhow!("字体条目 {local_name} 偏移溢出"))?;
        let lfh = fetch_range_bytes(client, url, entry.local_header_offset, lfh_end, 64).await?;
        if lfh.len() < 30 || &lfh[..4] != b"PK\x03\x04" {
            bail!("字体条目 {local_name} 文件头无效");
        }
        let fn_len = u16::from_le_bytes([lfh[26], lfh[27]]) as u64;
        let ex_len = u16::from_le_bytes([lfh[28], lfh[29]]) as u64;
        let data_start = entry
            .local_header_offset
            .checked_add(30)
            .and_then(|v| v.checked_add(fn_len))
            .and_then(|v| v.checked_add(ex_len))
            .ok_or_else(|| anyhow!("字体条目 {local_name} 数据偏移溢出"))?;
        let data_end = data_start
            .checked_add(entry.compressed_size)
            .and_then(|v| v.checked_sub(1))
            .ok_or_else(|| anyhow!("字体条目 {local_name} 数据长度溢出"))?;
        if data_end >= total_zip_len {
            bail!("字体条目 {local_name} 数据范围超出 ZIP 边界");
        }

        let resp = client
            .get(url)
            .header(
                reqwest::header::RANGE,
                format!("bytes={data_start}-{data_end}"),
            )
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .with_context(|| format!("下载 {local_name} 失败"))?;
        if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            bail!("下载 {local_name} 期望 HTTP 206，收到 {}", resp.status());
        }

        let mut comp_buf = Vec::with_capacity(entry.compressed_size as usize);
        let mut stream = resp.bytes_stream();
        let mut last_report = 0usize;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.with_context(|| format!("接收 {local_name} 数据流失败"))?;
            if (comp_buf.len() as u64).saturating_add(chunk.len() as u64) > MAX_FONT_FILE_BYTES {
                bail!("{local_name} 响应大小超出安全上限");
            }
            comp_buf.extend_from_slice(&chunk);
            if comp_buf.len() - last_report >= 128 * 1024 {
                last_report = comp_buf.len();
                let cur = downloaded_done + comp_buf.len() as u64;
                on_progress(
                    (0.05 + 0.90 * (cur as f32 / total_download as f32)).min(0.96),
                    label.clone(),
                );
            }
        }
        if comp_buf.len() as u64 != entry.compressed_size {
            bail!(
                "{local_name} 下载字节数不完整（期望 {}，实际 {}）",
                entry.compressed_size,
                comp_buf.len()
            );
        }
        downloaded_done += entry.compressed_size;

        on_progress(
            (0.05 + 0.90 * (downloaded_done as f32 / total_download as f32)).min(0.97),
            format!("正在解压校验 {local_name}…"),
        );

        let dst_path = dir.join(local_name);
        let entry_owned = entry.clone();
        let local_name_owned = (*local_name).to_string();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let raw_ttf = match entry_owned.compression_method {
                0 => comp_buf,
                8 => {
                    let mut dec = DeflateDecoder::new(&comp_buf[..]).take(MAX_FONT_FILE_BYTES + 1);
                    let mut out = Vec::with_capacity(
                        (entry_owned.uncompressed_size as usize).min(20_000_000),
                    );
                    dec.read_to_end(&mut out)
                        .with_context(|| format!("解压 {local_name_owned} 失败"))?;
                    if out.len() as u64 > MAX_FONT_FILE_BYTES {
                        bail!("{local_name_owned} 解压后体积超出安全上限（疑似 ZIP 炸弹）");
                    }
                    out
                }
                m => bail!("不支持的 ZIP 压缩方式：{m}"),
            };
            if entry_owned.uncompressed_size > 0
                && raw_ttf.len() as u64 != entry_owned.uncompressed_size
            {
                bail!(
                    "{local_name_owned} 解压长度不匹配（期望 {}，实际 {}）",
                    entry_owned.uncompressed_size,
                    raw_ttf.len()
                );
            }
            if entry_owned.crc32 != 0 {
                let mut crc = Crc::new();
                crc.update(&raw_ttf);
                if crc.sum() != entry_owned.crc32 {
                    bail!("{local_name_owned} CRC-32 完整性校验失败");
                }
            }
            if !is_valid_font_bytes(&raw_ttf) {
                bail!("{local_name_owned} 不是有效的 TrueType/OpenType 字体文件");
            }
            write_file_atomic(&dst_path, &raw_ttf)
                .with_context(|| format!("写入字体文件 {} 失败", dst_path.display()))
        })
        .await
        .context("字体解压线程异常")??;
    }

    Ok(())
}

async fn download_direct_files_pack<F>(
    client: &reqwest::Client,
    files: &[(&str, &[&str])],
    dir: &Path,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(f32, String) + Send,
{
    let total_files = files.len().max(1) as f32;
    for (idx, (local_name, urls)) in files.iter().enumerate() {
        let base_p = idx as f32 / total_files;
        let span_p = 1.0 / total_files;
        let label = format!("正在下载 ({}/{}) {local_name}", idx + 1, files.len());
        on_progress(base_p + 0.02 * span_p, label.clone());

        let mut last_err: Option<anyhow::Error> = None;
        let mut ok_bytes: Option<Vec<u8>> = None;

        for &url in *urls {
            match download_single_file_streaming(client, url, |frac| {
                on_progress(base_p + span_p * (0.04 + 0.92 * frac), label.clone());
            })
            .await
            {
                Ok(bytes) if is_valid_font_bytes(&bytes) => {
                    ok_bytes = Some(bytes);
                    break;
                }
                Ok(_) => {
                    last_err = Some(anyhow!("{local_name} 文件头校验失败"));
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }

        let bytes = ok_bytes.ok_or_else(|| {
            last_err.unwrap_or_else(|| anyhow!("下载 {local_name} 失败，所有镜像均不可用"))
        })?;
        let dst = dir.join(local_name);
        tokio::task::spawn_blocking(move || {
            write_file_atomic(&dst, &bytes)
                .with_context(|| format!("写入字体文件 {} 失败", dst.display()))
        })
        .await
        .context("字体写入线程异常")??;
    }
    Ok(())
}

async fn download_single_file_streaming<F>(
    client: &reqwest::Client,
    url: &str,
    mut on_frac: F,
) -> Result<Vec<u8>>
where
    F: FnMut(f32),
{
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .context("连接字体镜像失败")?;
    if !resp.status().is_success() {
        bail!("HTTP {}", resp.status());
    }
    if let Some(cl) = resp.content_length()
        && cl > MAX_FONT_FILE_BYTES
    {
        bail!("字体文件体积超出安全上限");
    }
    let total = resp.content_length().unwrap_or(10_500_000).max(1) as f32;
    let mut buf = Vec::new();
    let mut stream = resp.bytes_stream();
    let mut last_report = 0usize;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("读取字体数据流失败")?;
        if (buf.len() as u64).saturating_add(chunk.len() as u64) > MAX_FONT_FILE_BYTES {
            bail!("字体文件体积超出安全上限");
        }
        buf.extend_from_slice(&chunk);
        if buf.len() - last_report >= 128 * 1024 {
            last_report = buf.len();
            on_frac((buf.len() as f32 / total).clamp(0.0, 0.99));
        }
    }
    on_frac(1.0);
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_pack_catalog_covers_three_families() {
        assert!(is_valid_font_id("system"));
        assert!(is_valid_font_id("misans"));
        assert!(is_valid_font_id("harmonyos"));
        assert!(is_valid_font_id("opposans"));
        assert!(!is_valid_font_id("unknown"));

        assert_eq!(find_pack("misans").unwrap().family_name, "MiSans");
        assert_eq!(
            find_pack("harmonyos").unwrap().family_name,
            "HarmonyOS Sans SC"
        );
        assert_eq!(find_pack("opposans").unwrap().family_name, "OPPO Sans");
    }

    #[test]
    fn valid_font_magic_headers_are_detected() {
        let mut ttf = vec![0u8; 32];
        ttf[..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        assert!(is_valid_font_bytes(&ttf));

        let mut otf = vec![0u8; 32];
        otf[..4].copy_from_slice(b"OTTO");
        assert!(is_valid_font_bytes(&otf));

        assert!(!is_valid_font_bytes(b"<!DOCTYPE html>"));
        assert!(!is_valid_font_bytes(b"short"));
    }

    #[test]
    fn remove_pack_rejects_unknown_or_traversal_ids() {
        assert!(remove_pack("../settings").is_err());
        assert!(remove_pack("unknown").is_err());
    }
}
