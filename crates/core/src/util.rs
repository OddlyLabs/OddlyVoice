// Modified by OddlyLabs in 2026. See THIRD_PARTY_NOTICES.md for upstream provenance.
use anyhow::{Context, Result, bail};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;
use url::Url;

pub(crate) async fn read_response_bounded(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    if let Some(cl) = resp.content_length()
        && cl > max_bytes as u64
    {
        bail!("响应体积超过 {}KB 上限", max_bytes / 1024);
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.context("读取响应体失败")? {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            bail!("响应体积超过 {}KB 上限", max_bytes / 1024);
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// 错误提示只读取前 64 KiB，刚好达到限制时也不再等待下一块。
pub(crate) async fn read_error_body_bounded(mut resp: reqwest::Response) -> String {
    const LIMIT: usize = 64 * 1024;
    let mut bytes = Vec::with_capacity(4096);
    while bytes.len() < LIMIT
        && let Ok(Some(chunk)) = resp.chunk().await
    {
        bytes.extend_from_slice(&chunk[..chunk.len().min(LIMIT - bytes.len())]);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

fn initialized_dir(path: PathBuf) -> PathBuf {
    if let Err(error) = std::fs::create_dir_all(&path) {
        eprintln!("无法创建应用数据目录 {error}");
    }
    path
}
/// The first call wins. A late override must not create unused directories.
pub fn set_data_dir(dir: PathBuf) {
    DATA_DIR.get_or_init(|| initialized_dir(dir));
}
fn root_dir() -> &'static Path {
    DATA_DIR
        .get_or_init(|| {
            initialized_dir(
                dirs::data_dir()
                    .unwrap_or_else(std::env::temp_dir)
                    .join("OddlyVoice"),
            )
        })
        .as_path()
}
pub fn data_dir() -> PathBuf {
    root_dir().to_owned()
}
pub fn data_file(name: &str) -> PathBuf {
    root_dir().join(name)
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn is_loopback_host(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    matches!(h.as_str(), "localhost" | "127.0.0.1" | "::1")
}

pub(crate) fn redirect_is_allowed(previous: &[Url], target: &Url) -> bool {
    if target.scheme() == "https" {
        return true;
    }
    if target.scheme() != "http" || !target.host_str().is_some_and(is_loopback_host) {
        return false;
    }
    previous.first().is_some_and(|initial| {
        initial.scheme() == "http" && initial.host_str().is_some_and(is_loopback_host)
    })
}

/// 校验远程 HTTP(S) URL：远程必须为 `https://`，仅本机回环允许 `http://`
pub fn validate_https_or_loopback_url(raw: &str, label: &str) -> Result<Url> {
    let u = Url::parse(raw.trim()).with_context(|| format!("无效的{label} URL"))?;
    let host = u.host_str().unwrap_or("");
    match u.scheme() {
        "https" => Ok(u),
        "http" if is_loopback_host(host) => Ok(u),
        other => bail!(
            "出于安全考虑，远程{label}必须使用 https://（收到 {other}://，仅本机 localhost/127.0.0.1 允许 http://）"
        ),
    }
}

/// 校验远程 WebSocket URL：远程必须为 `wss://`，仅本机回环允许 `ws://`
pub fn validate_wss_or_loopback_url(raw: &str) -> Result<Url> {
    let u = Url::parse(raw.trim()).context("无效的 WebSocket 地址")?;
    let host = u.host_str().unwrap_or("");
    match u.scheme() {
        "wss" => Ok(u),
        "ws" if is_loopback_host(host) => Ok(u),
        other => bail!(
            "出于安全考虑，远程流式语音地址必须使用 wss://（收到 {other}://，仅本机回环允许 ws://）"
        ),
    }
}

/// 构建带安全重定向策略与实时系统代理感知的 HTTPS 客户端
pub fn build_https_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("OddlyVoice-OVPP/1.0")
        .tcp_nodelay(true)
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(8)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 8 {
                return attempt.error("重定向次数过多");
            }
            if redirect_is_allowed(attempt.previous(), attempt.url()) {
                attempt.follow()
            } else {
                attempt.error("已拦截不安全的重定向目标")
            }
        }))
        .build()
        .expect("failed to build shared HTTPS client")
}

/// 进程级共享 HTTPS 客户端（复用连接池 + 强制重定向不降级为非回环 HTTP）
pub fn shared_https_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(build_https_client)
}

#[cfg(test)]
mod redirect_tests {
    use super::*;

    fn url(raw: &str) -> Url {
        Url::parse(raw).unwrap()
    }

    #[test]
    fn remote_https_cannot_redirect_to_local_http() {
        let previous = [url("https://catalog.example/index.json")];
        assert!(!redirect_is_allowed(
            &previous,
            &url("http://127.0.0.1:8765/private")
        ));
    }

    #[test]
    fn direct_loopback_http_can_redirect_within_loopback() {
        let previous = [url("http://localhost:8765/index.json")];
        assert!(redirect_is_allowed(
            &previous,
            &url("http://127.0.0.1:8765/plugins.json")
        ));
        assert!(!redirect_is_allowed(
            &previous,
            &url("http://example.com/plugins.json")
        ));
    }
}

/// 原子写盘（独立临时文件 + `sync_all` + 重试替换），绝不直接非原子覆写截断原文件
pub fn write_file_atomic(dst: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(parent) = dst.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.{}.{}.{seq}.tmp",
        dst.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id(),
        now_ms()
    );
    let tmp = dst.with_file_name(tmp_name);
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    let mut last_err = None;
    for attempt in 0..5 {
        match std::fs::rename(&tmp, dst) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(15 * (attempt + 1)));
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last_err.unwrap_or_else(|| std::io::Error::other("atomic rename failed")))
}

/// 上屏前去除标点：删除中英文标点，但保留小数点、千分位逗号、时间冒号和 URL 中的符号
pub fn strip_punctuation(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    // 识别 URL 区间（http:// / https:// / www.），区间内原样保留
    let mut protected = vec![false; input.len()];
    for scheme in ["https://", "http://", "www."] {
        let mut start = 0;
        while let Some(pos) = input[start..].find(scheme) {
            let abs = start + pos;
            let mut end = abs + scheme.len();
            for (rel, ch) in input[end..].char_indices() {
                if ch.is_whitespace()
                    || matches!(
                        ch,
                        '，' | '。'
                            | '！'
                            | '？'
                            | '；'
                            | '、'
                            | '）'
                            | ')'
                            | '」'
                            | '』'
                            | '"'
                            | '\''
                    )
                {
                    break;
                }
                end = abs + scheme.len() + rel + ch.len_utf8();
            }
            for flag in &mut protected[abs..end] {
                *flag = true;
            }
            start = end;
        }
    }

    let chars: Vec<(usize, char)> = input.char_indices().collect();
    let mut out = String::with_capacity(input.len());

    for (idx, &(byte_pos, ch)) in chars.iter().enumerate() {
        if protected[byte_pos] {
            out.push(ch);
            continue;
        }
        let prev = idx.checked_sub(1).map(|i| chars[i].1);
        let next = chars.get(idx + 1).map(|&(_, c)| c);
        let between_digits =
            prev.is_some_and(|c| c.is_ascii_digit()) && next.is_some_and(|c| c.is_ascii_digit());

        // 小数点 / 千分位逗号 / 时间冒号在数字之间保留
        if matches!(ch, '.' | ',' | ':') && between_digits {
            out.push(ch);
            continue;
        }
        // 去除常见中英文标点
        if matches!(
            ch,
            '，' | '。'
                | '、'
                | '；'
                | '：'
                | '！'
                | '？'
                | '…'
                | '—'
                | '～'
                | '·'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '「'
                | '」'
                | '『'
                | '』'
                | '“'
                | '”'
                | '‘'
                | '’'
                | ','
                | '.'
                | ';'
                | ':'
                | '!'
                | '?'
                | '"'
                | '\''
                | '('
                | ')'
                | '['
                | ']'
        ) {
            continue;
        }
        out.push(ch);
    }

    out.trim().to_string()
}

mod diff;
pub use diff::diff_segments;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_punctuation_preserves_numbers_time_and_urls() {
        assert_eq!(strip_punctuation("你好，世界！"), "你好世界");
        assert_eq!(
            strip_punctuation("价格是 1,234.56 元，下午 14:30 开会。"),
            "价格是 1,234.56 元下午 14:30 开会"
        );
        assert_eq!(
            strip_punctuation("请打开 https://example.com/a.b?x=1，看看！"),
            "请打开 https://example.com/a.b?x=1看看"
        );
    }

    #[test]
    fn diff_segments_highlights_revisions() {
        let segs = diff_segments("今天下午三点开灰", "今天下午三点开会");
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0], ("今天下午三点开".into(), false));
        assert_eq!(segs[1], ("会".into(), true));
    }

    #[test]
    fn diff_segments_handles_very_long_text_without_quadratic_blowup() {
        let prefix = "测试".repeat(350);
        let a = format!("{prefix}错别字尾声");
        let b = format!("{prefix}正确词尾声");
        let segs = diff_segments(&a, &b);
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0], (prefix, false));
        assert_eq!(segs[1], ("正确词".into(), true));
        assert_eq!(segs[2], ("尾声".into(), false));
    }
}
