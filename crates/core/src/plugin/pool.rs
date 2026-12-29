use super::manifest::{USER_AGENT, check_domain_allowed};
use crate::util::redirect_is_allowed;
use crate::ws::Ws;
use anyhow::Result;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::BufReader;
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStdin, ChildStdout};

const WS_WARM_TTL: Duration = Duration::from_secs(6);
const TCP_WARM_TTL: Duration = Duration::from_secs(8);

fn normalized_domain_key(allowed_domains: &[String]) -> Vec<String> {
    let mut key: Vec<String> = allowed_domains
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    key.sort();
    key.dedup();
    key
}

fn plugin_redirect_allowed(
    previous: &[url::Url],
    target: &url::Url,
    allowed: &[String],
) -> std::result::Result<(), String> {
    if previous.len() >= 4 {
        return Err("重定向次数过多".into());
    }
    if !redirect_is_allowed(previous, target) {
        return Err("已拦截不安全的非 HTTPS 重定向".into());
    }
    let h = target.host_str().unwrap_or("");
    check_domain_allowed(h, allowed).map_err(|e| e.to_string())
}

/// 按插件域名白名单复用的 HTTP/2 + Keep-Alive 连接池；
/// 每一跳重定向同时强制校验 HTTPS/本机回环协议（禁止外部 HTTPS 降级重定向至本机 HTTP）与域名白名单。
pub(crate) fn pooled_http_client(allowed_domains: &[String]) -> Result<reqwest::Client> {
    scoped_http_client(allowed_domains, true)
}

pub(super) fn scoped_http_client(
    allowed_domains: &[String],
    follow_redirects: bool,
) -> Result<reqwest::Client> {
    type ClientPool = Mutex<HashMap<(Vec<String>, bool), reqwest::Client>>;
    static POOL: OnceLock<ClientPool> = OnceLock::new();
    let pool = POOL.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (normalized_domain_key(allowed_domains), follow_redirects);
    {
        let g = pool.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = g.get(&key) {
            return Ok(c.clone());
        }
    }
    let allowed = allowed_domains.to_vec();
    let redirects = if follow_redirects {
        reqwest::redirect::Policy::custom(move |attempt| {
            match plugin_redirect_allowed(attempt.previous(), attempt.url(), &allowed) {
                Ok(()) => attempt.follow(),
                Err(e) => attempt.error(e),
            }
        })
    } else {
        reqwest::redirect::Policy::none()
    };
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .tcp_nodelay(true)
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(8)
        .redirect(redirects)
        .build()?;
    let mut g = pool.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= 64 {
        g.clear();
    }
    g.insert(key, client.clone());
    Ok(client)
}

struct WarmWs {
    plugin_id: String,
    ws: Ws,
    created: Instant,
}

struct WarmTcp {
    plugin_id: String,
    stream: TcpStream,
    created: Instant,
}

pub(crate) struct WarmStdio {
    pub signature: String,
    pub child: Child,
    pub stdin: ChildStdin,
    pub stdout: BufReader<ChildStdout>,
    pub stderr_tail: Arc<Mutex<String>>,
}

pub(crate) struct StdioSlot {
    pub inner: tokio::sync::Mutex<Option<WarmStdio>>,
    pub evicted: AtomicBool,
}

impl StdioSlot {
    fn new() -> Self {
        Self {
            inner: tokio::sync::Mutex::new(None),
            evicted: AtomicBool::new(false),
        }
    }
}

fn warm_ws_pool() -> &'static Mutex<HashMap<String, WarmWs>> {
    static POOL: OnceLock<Mutex<HashMap<String, WarmWs>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn warm_tcp_pool() -> &'static Mutex<HashMap<String, WarmTcp>> {
    static POOL: OnceLock<Mutex<HashMap<String, WarmTcp>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn warm_stdio_pool() -> &'static Mutex<HashMap<String, Arc<StdioSlot>>> {
    static POOL: OnceLock<Mutex<HashMap<String, Arc<StdioSlot>>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn get_stdio_slot(plugin_id: &str) -> Arc<StdioSlot> {
    let mut g = warm_stdio_pool().lock().unwrap_or_else(|e| e.into_inner());
    g.entry(plugin_id.to_string())
        .or_insert_with(|| Arc::new(StdioSlot::new()))
        .clone()
}

pub(crate) fn take_warm_ws(key: &str) -> Option<Ws> {
    let mut g = warm_ws_pool().lock().unwrap_or_else(|e| e.into_inner());
    let entry = g.remove(key)?;
    if entry.created.elapsed() <= WS_WARM_TTL {
        Some(entry.ws)
    } else {
        None
    }
}

pub(crate) fn put_warm_ws(key: String, plugin_id: String, ws: Ws) {
    let created = Instant::now();
    {
        let mut g = warm_ws_pool().lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|_, v| v.created.elapsed() <= WS_WARM_TTL);
        g.insert(
            key.clone(),
            WarmWs {
                plugin_id,
                ws,
                created,
            },
        );
    }
    tokio::spawn(async move {
        tokio::time::sleep(WS_WARM_TTL + Duration::from_secs(1)).await;
        let mut g = warm_ws_pool().lock().unwrap_or_else(|e| e.into_inner());
        if g.get(&key).is_some_and(|v| v.created == created) {
            g.remove(&key);
        }
    });
}

pub(crate) fn has_fresh_warm_ws(key: &str) -> bool {
    let g = warm_ws_pool().lock().unwrap_or_else(|e| e.into_inner());
    g.get(key)
        .is_some_and(|v| v.created.elapsed() <= WS_WARM_TTL)
}

pub(crate) fn take_warm_tcp(key: &str) -> Option<TcpStream> {
    let mut g = warm_tcp_pool().lock().unwrap_or_else(|e| e.into_inner());
    let entry = g.remove(key)?;
    if entry.created.elapsed() <= TCP_WARM_TTL {
        Some(entry.stream)
    } else {
        None
    }
}

pub(crate) fn put_warm_tcp(key: String, plugin_id: String, stream: TcpStream) {
    let created = Instant::now();
    {
        let mut g = warm_tcp_pool().lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|_, v| v.created.elapsed() <= TCP_WARM_TTL);
        g.insert(
            key.clone(),
            WarmTcp {
                plugin_id,
                stream,
                created,
            },
        );
    }
    tokio::spawn(async move {
        tokio::time::sleep(TCP_WARM_TTL + Duration::from_secs(1)).await;
        let mut g = warm_tcp_pool().lock().unwrap_or_else(|e| e.into_inner());
        if g.get(&key).is_some_and(|v| v.created == created) {
            g.remove(&key);
        }
    });
}

pub(crate) fn has_fresh_warm_tcp(key: &str) -> bool {
    let g = warm_tcp_pool().lock().unwrap_or_else(|e| e.into_inner());
    g.get(key)
        .is_some_and(|v| v.created.elapsed() <= TCP_WARM_TTL)
}

/// 清理指定插件的预热连接与常驻子进程（卸载或配置变更时调用）
pub fn evict_plugin_runtime(plugin_id: &str) {
    warm_ws_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|_, v| v.plugin_id != plugin_id);
    warm_tcp_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|_, v| v.plugin_id != plugin_id);
    if let Some(slot) = warm_stdio_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(plugin_id)
    {
        slot.evicted.store(true, Ordering::Release);
        if let Ok(mut g) = slot.inner.try_lock() {
            g.take();
        }
    }
}

/// 应用退出时清理全部预热连接与常驻子进程，防止静态全局槽中滞留孤儿进程
pub fn shutdown_all_plugin_runtimes() {
    super::browser::disconnect();
    warm_ws_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    warm_tcp_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    let slots: Vec<Arc<StdioSlot>> = warm_stdio_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain()
        .map(|(_, v)| v)
        .collect();
    for slot in slots {
        slot.evicted.store(true, Ordering::Release);
        if let Ok(mut g) = slot.inner.try_lock() {
            g.take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use url::Url;

    #[test]
    fn plugin_redirect_blocks_remote_https_to_loopback_http_even_when_allowlisted() {
        let allowed = vec!["api.example.com".into(), "127.0.0.1".into()];
        let remote = [Url::parse("https://api.example.com/v1/audio").unwrap()];
        let local_target = Url::parse("http://127.0.0.1:8080/internal").unwrap();
        assert!(plugin_redirect_allowed(&remote, &local_target, &allowed).is_err());

        let local_origin = [Url::parse("http://127.0.0.1:8080/start").unwrap()];
        assert!(plugin_redirect_allowed(&local_origin, &local_target, &allowed).is_ok());

        let remote_https_target = Url::parse("https://api.example.com/v2/audio").unwrap();
        assert!(plugin_redirect_allowed(&remote, &remote_https_target, &allowed).is_ok());
    }
}
