use super::manifest::{
    InstalledPlugin, PluginTestResult, TransportSpec, WsAudioMode, check_domain_allowed,
};
use super::pool::{
    WarmStdio, get_stdio_slot, has_fresh_warm_tcp, has_fresh_warm_ws, pooled_http_client,
    put_warm_tcp, put_warm_ws, take_warm_tcp, take_warm_ws,
};
use super::registry::read_response_bounded;
use super::template::{extract_json_string, interpolate, interpolate_json};
use crate::util::{validate_https_or_loopback_url, validate_wss_or_loopback_url};
use crate::ws::AbortOnDrop;
use crate::{Audio, Partial};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{
    Message, client::IntoClientRequest, http::HeaderName, http::HeaderValue,
};
use url::Url;
use uuid::Uuid;

/// 录音进行中允许对端静默的最大等待时长（兼容仅在停录后一次性输出的非流式模型）
const STREAM_ACTIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// 录音结束（已发送 audio-stop / endMessage）后的定稿最大等待时长
const STREAM_FINAL_TIMEOUT: Duration = Duration::from_secs(15);
/// HTTP 转写接口响应体上限（2 MiB）
const MAX_HTTP_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Wyoming 协议帧安全上限（防止恶意或损坏服务端通过巨型 length 字段触发 OOM）
const MAX_WYOMING_LINE_BYTES: usize = 256 * 1024;
const MAX_WYOMING_DATA_LEN: usize = 1024 * 1024;
const MAX_WYOMING_PAYLOAD_LEN: usize = 4 * 1024 * 1024;
/// 本地子进程 stderr 尾部诊断缓存上限
const MAX_STDERR_TAIL_BYTES: usize = 2048;

async fn connect_ws(
    parsed: &Url,
    req: tokio_tungstenite::tungstenite::handshake::client::Request,
    timeout_secs: u64,
) -> Result<crate::ws::Ws> {
    let result = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        tokio_tungstenite::connect_async_with_config(req, None, true),
    )
    .await
    .map_err(|_| anyhow!("连接流式语音服务超时"))?;
    match result {
        Ok((ws, _)) => Ok(ws),
        Err(tokio_tungstenite::tungstenite::Error::Io(err))
            if err.kind() == std::io::ErrorKind::ConnectionRefused
                && parsed.host_str().is_some_and(super::is_loopback_host) =>
        {
            let host = parsed.host_str().unwrap_or_default();
            let port = parsed.port_or_known_default().unwrap_or_default();
            bail!(
                "本地语音服务 {host}:{port} 拒绝连接，请启动桥接服务并核对端口，或导入支持自动启动的 Stdio 插件"
            );
        }
        Err(e) => bail!("连接流式语音服务失败：{e}"),
    }
}

pub struct PluginEngine {
    pub(super) plugin: InstalledPlugin,
    pub(super) config: BTreeMap<String, String>,
}

impl PluginEngine {
    pub fn new(plugin: InstalledPlugin, user_config: BTreeMap<String, String>) -> Self {
        let mut merged = plugin.manifest.default_config();
        for (k, v) in user_config {
            merged.insert(k, v);
        }
        Self {
            plugin,
            config: merged,
        }
    }

    /// 必须在插值之前检查原始模板是否含 `{{uuid}}`，否则插值后的 URL 永远匹配不到 `{{uuid}}`
    pub(crate) fn ws_warm_key(
        &self,
        url_tpl: &str,
        resolved_url: &str,
        headers_tpl: &BTreeMap<String, String>,
    ) -> Option<String> {
        if url_tpl.contains("{{uuid}}") || headers_tpl.values().any(|v| v.contains("{{uuid}}")) {
            return None;
        }
        let mut key = format!("{}\0{}", self.plugin.manifest.id, resolved_url.trim());
        for (hk, hv) in headers_tpl {
            let val = interpolate(hv, &self.config, "");
            if !val.is_empty() {
                key.push('\0');
                key.push_str(hk);
                key.push('=');
                key.push_str(&val);
            }
        }
        Some(key)
    }

    pub(crate) fn build_ws_request(
        &self,
        url_str: &str,
        headers_tpl: &BTreeMap<String, String>,
        req_id: &str,
    ) -> Result<(
        Url,
        tokio_tungstenite::tungstenite::handshake::client::Request,
    )> {
        let parsed = validate_wss_or_loopback_url(url_str)?;
        let host = parsed.host_str().unwrap_or("");
        check_domain_allowed(host, &self.plugin.manifest.permissions.domains)?;

        let mut req = parsed.as_str().into_client_request()?;
        for (hk, hv) in headers_tpl {
            let val = interpolate(hv, &self.config, req_id);
            if !val.is_empty() {
                req.headers_mut().insert(
                    HeaderName::from_bytes(hk.as_bytes())?,
                    HeaderValue::from_str(&val)?,
                );
            }
        }
        Ok((parsed, req))
    }

    pub(crate) fn stdio_uses_uuid(
        command_tpl: &str,
        args_tpl: &[String],
        env_tpl: &BTreeMap<String, String>,
    ) -> bool {
        command_tpl.contains("{{uuid}}")
            || args_tpl.iter().any(|a| a.contains("{{uuid}}"))
            || env_tpl.values().any(|v| v.contains("{{uuid}}"))
    }

    pub(crate) fn stdio_signature(
        &self,
        command_tpl: &str,
        args_tpl: &[String],
        env_tpl: &BTreeMap<String, String>,
    ) -> String {
        let mut sig = interpolate(command_tpl, &self.config, "");
        for a in args_tpl {
            sig.push('\0');
            sig.push_str(&interpolate(a, &self.config, ""));
        }
        for (k, v) in env_tpl {
            sig.push('\0');
            sig.push_str(k);
            sig.push('=');
            sig.push_str(&interpolate(v, &self.config, ""));
        }
        sig
    }

    pub(crate) fn spawn_stdio_child(
        &self,
        command_tpl: &str,
        args_tpl: &[String],
        env_tpl: &BTreeMap<String, String>,
        req_id: &str,
    ) -> Result<WarmStdio> {
        if !self.plugin.manifest.permissions.local_exec || !self.plugin.approved_local_exec {
            bail!("未授权执行本地命令（Wyoming Stdio），请重新安装并确认授权");
        }
        let command = interpolate(command_tpl, &self.config, req_id);
        let command = command.trim();
        if command.is_empty() {
            bail!("本地 Wyoming 插件命令解析为空，请检查配置");
        }
        let mut sig = command.to_string();
        let mut cmd = tokio::process::Command::new(command);
        for a in args_tpl {
            let v = interpolate(a, &self.config, req_id);
            sig.push('\0');
            sig.push_str(&v);
            cmd.arg(v);
        }
        for (k, v) in env_tpl {
            let val = interpolate(v, &self.config, req_id);
            sig.push('\0');
            sig.push_str(k);
            sig.push('=');
            sig.push_str(&val);
            cmd.env(k, val);
        }
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动本地 Wyoming 插件失败：{command}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("无法获取子进程 stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("无法获取子进程 stdout"))?;
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(mut stderr) = child.stderr.take() {
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 512];
                while let Ok(n) = stderr.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    let mut g = tail.lock().unwrap_or_else(|e| e.into_inner());
                    g.push_str(&chunk);
                    if g.len() > MAX_STDERR_TAIL_BYTES {
                        let excess = g.len() - MAX_STDERR_TAIL_BYTES;
                        let mut cut = excess;
                        while cut < g.len() && !g.is_char_boundary(cut) {
                            cut += 1;
                        }
                        g.drain(..cut);
                    }
                }
            });
        }
        Ok(WarmStdio {
            signature: sig,
            child,
            stdin,
            stdout: BufReader::new(stdout),
            stderr_tail,
        })
    }

    /// 实测插件连通性与握手延迟（用于设置页「测试连接」按钮）
    pub async fn test_connection(&self) -> Result<PluginTestResult> {
        if let Some(missing) = self.plugin.manifest.missing_required_field(&self.config) {
            bail!("{missing}，请先补全配置后再测试");
        }
        let pid = self.plugin.manifest.id.clone();
        let req_id = Uuid::new_v4().to_string();
        let t0 = Instant::now();
        match &self.plugin.manifest.transport {
            TransportSpec::OpenAiHttp {
                url,
                api_key,
                headers,
                ..
            } => {
                let url_str = interpolate(url, &self.config, &req_id);
                let parsed = validate_https_or_loopback_url(&url_str, "语音转写接口")?;
                let host = parsed.host_str().unwrap_or("");
                check_domain_allowed(host, &self.plugin.manifest.permissions.domains)?;
                let client = pooled_http_client(&self.plugin.manifest.permissions.domains)?;
                let mut req = client.head(parsed).timeout(Duration::from_secs(8));
                let key = interpolate(api_key, &self.config, &req_id);
                if !key.trim().is_empty() {
                    req = req.bearer_auth(key.trim());
                }
                for (hk, hv) in headers {
                    let val = interpolate(hv, &self.config, &req_id);
                    if !val.is_empty() {
                        req = req.header(hk.as_str(), val);
                    }
                }
                let resp = req
                    .send()
                    .await
                    .map_err(|e| anyhow!("连接语音接口失败：{}", e.without_url()))?;
                let status = resp.status();
                let ms = t0.elapsed().as_millis() as u64;
                if status.as_u16() == 401 || status.as_u16() == 403 {
                    bail!(
                        "网络已连通（{ms}ms），但鉴权被拒（HTTP {}），请检查 API Key",
                        status.as_u16()
                    );
                }
                Ok(PluginTestResult {
                    provider_id: pid,
                    ms,
                    detail: format!("HTTP/TLS 连接池已就绪（HTTP {}）", status.as_u16()),
                })
            }
            TransportSpec::WsStream { url, headers, .. } => {
                let url_str = interpolate(url, &self.config, &req_id);
                let (parsed, req) = self.build_ws_request(&url_str, headers, &req_id)?;
                let mut ws = connect_ws(&parsed, req, 8).await?;
                let ms = t0.elapsed().as_millis() as u64;
                let _ = ws.close(None).await;
                Ok(PluginTestResult {
                    provider_id: pid,
                    ms,
                    detail: "流式 WebSocket 握手成功".into(),
                })
            }
            TransportSpec::WyomingTcp { host, port, .. } => {
                let h = interpolate(host, &self.config, &req_id);
                let p_str = interpolate(port, &self.config, &req_id);
                let p: u16 = p_str
                    .trim()
                    .parse()
                    .context("Wyoming 端口必须是有效数字")?;
                check_domain_allowed(&h, &self.plugin.manifest.permissions.domains)?;
                let stream = dial_wyoming_tcp(h.trim(), p).await?;
                let (r, mut w) = stream.into_split();
                let _ = w.write_all(b"{\"type\":\"describe\"}\n").await;
                let _ = w.flush().await;
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                let mut detail = format!("Wyoming TCP 已连通（{}:{p}）", h.trim());
                if let Ok(Ok(n)) = tokio::time::timeout(
                    Duration::from_millis(1200),
                    read_line_bounded(&mut reader, &mut line, MAX_WYOMING_LINE_BYTES),
                )
                .await
                    && n > 0
                    && let Ok(v) = serde_json::from_str::<Value>(line.trim())
                    && let Some(asr_name) = extract_json_string(&v, "data.asr.0.name")
                        .or_else(|| extract_json_string(&v, "version"))
                {
                    detail = format!("Wyoming 服务已响应（{asr_name}）");
                }
                let ms = t0.elapsed().as_millis() as u64;
                Ok(PluginTestResult {
                    provider_id: pid,
                    ms,
                    detail,
                })
            }
            TransportSpec::WyomingStdio {
                command, args, env, ..
            } => {
                let mut worker = self.spawn_stdio_child(command, args, env, &req_id)?;
                worker
                    .stdin
                    .write_all(b"{\"type\":\"describe\"}\n")
                    .await
                    .context("写入 Wyoming 探测请求失败")?;
                worker.stdin.flush().await?;
                let mut line = String::new();
                let detail = match tokio::time::timeout(
                    Duration::from_millis(1200),
                    read_line_bounded(&mut worker.stdout, &mut line, MAX_WYOMING_LINE_BYTES),
                )
                .await
                {
                    Ok(Ok(0)) => bail!(
                        "本地插件在握手前关闭了输出{}",
                        format_stderr_suffix(&worker.stderr_tail)
                    ),
                    Ok(Err(e)) => return Err(e),
                    Ok(Ok(_)) => {
                        let info: Value = serde_json::from_str(line.trim())
                            .context("本地插件未返回有效的 Wyoming 消息")?;
                        if info["type"] != "info" {
                            bail!("本地插件未返回 Wyoming info 响应，请检查插件配置");
                        }
                        match extract_json_string(&info, "data.asr.0.name") {
                            Some(name) => format!("Wyoming Stdio 服务已响应（{name}）"),
                            None => "Wyoming Stdio 服务已响应".into(),
                        }
                    }
                    Err(_) => {
                        if let Some(status) = worker.child.try_wait()? {
                            bail!(
                                "本地插件进程已退出（{status}）{}",
                                format_stderr_suffix(&worker.stderr_tail)
                            );
                        }
                        // 部分大型本地模型启动耗时较长，不把进程存活称为协议握手成功。
                        "本地进程已启动，尚未收到 Wyoming info 响应".into()
                    }
                };
                let ms = t0.elapsed().as_millis() as u64;
                let _ = worker.child.kill().await;
                Ok(PluginTestResult {
                    provider_id: pid,
                    ms,
                    detail,
                })
            }
            TransportSpec::SystemSpeech { language } => {
                let lang = interpolate(language, &self.config, &req_id);
                let detail = crate::system_speech::probe(&lang).await?;
                let ms = t0.elapsed().as_millis() as u64;
                Ok(PluginTestResult {
                    provider_id: pid,
                    ms,
                    detail,
                })
            }
        }
    }

    /// 仅预热持久型运行时（`wyoming-stdio` `keepAlive` 常驻子进程与 `openai-http` 连接池/DNS）。
    /// 适用于应用启动或切换启用渠道时提前就绪，避免无意义的短 TTL WS/TCP 临时建连。
    pub async fn prewarm_persistent(&self) {
        if self
            .plugin
            .manifest
            .missing_required_field(&self.config)
            .is_some()
        {
            return;
        }
        match &self.plugin.manifest.transport {
            TransportSpec::OpenAiHttp { .. }
            | TransportSpec::WyomingStdio {
                keep_alive: true, ..
            } => {
                <Self as crate::Engine>::prewarm(self).await;
            }
            _ => {}
        }
    }

    pub(super) async fn prewarm_inner(&self) {
        if self
            .plugin
            .manifest
            .missing_required_field(&self.config)
            .is_some()
        {
            return;
        }
        match &self.plugin.manifest.transport {
            TransportSpec::OpenAiHttp { url, .. } => {
                let url_str = interpolate(url, &self.config, "");
                let Ok(parsed) = validate_https_or_loopback_url(&url_str, "语音转写接口") else {
                    return;
                };
                let Some(host) = parsed.host_str() else {
                    return;
                };
                if check_domain_allowed(host, &self.plugin.manifest.permissions.domains).is_err() {
                    return;
                }
                let _ = pooled_http_client(&self.plugin.manifest.permissions.domains);
                if let Some(port) = parsed.port_or_known_default() {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(2),
                        tokio::net::lookup_host((host, port)),
                    )
                    .await;
                }
            }
            TransportSpec::WsStream { url, headers, .. } => {
                let url_str = interpolate(url, &self.config, "");
                let Some(warm_key) = self.ws_warm_key(url, &url_str, headers) else {
                    return;
                };
                if has_fresh_warm_ws(&warm_key) {
                    return;
                }
                let Ok((_, req)) = self.build_ws_request(&url_str, headers, "") else {
                    return;
                };
                if let Ok(Ok((ws, _))) = tokio::time::timeout(
                    Duration::from_secs(5),
                    tokio_tungstenite::connect_async_with_config(req, None, true),
                )
                .await
                {
                    put_warm_ws(warm_key, self.plugin.manifest.id.clone(), ws);
                }
            }
            TransportSpec::WyomingTcp { host, port, .. } => {
                let h = interpolate(host, &self.config, "");
                let p_str = interpolate(port, &self.config, "");
                let Ok(p) = p_str.trim().parse::<u16>() else {
                    return;
                };
                if check_domain_allowed(&h, &self.plugin.manifest.permissions.domains).is_err() {
                    return;
                }
                let warm_key = format!("{}\0{}:{p}", self.plugin.manifest.id, h.trim());
                if has_fresh_warm_tcp(&warm_key) {
                    return;
                }
                if let Ok(stream) = dial_wyoming_tcp(h.trim(), p).await {
                    put_warm_tcp(warm_key, self.plugin.manifest.id.clone(), stream);
                }
            }
            TransportSpec::WyomingStdio {
                command,
                args,
                env,
                keep_alive: true,
                ..
            } => {
                if !self.plugin.manifest.permissions.local_exec
                    || !self.plugin.approved_local_exec
                    || Self::stdio_uses_uuid(command, args, env)
                {
                    return;
                }
                let slot = get_stdio_slot(&self.plugin.manifest.id);
                if slot.evicted.load(Ordering::Acquire) {
                    return;
                }
                let Ok(mut guard) = slot.inner.try_lock() else {
                    return;
                };
                let expected = self.stdio_signature(command, args, env);
                let alive = guard.as_mut().is_some_and(|w| {
                    w.signature == expected && matches!(w.child.try_wait(), Ok(None))
                });
                if !alive
                    && let Ok(worker) = self.spawn_stdio_child(command, args, env, "")
                {
                    *guard = Some(worker);
                }
            }
            TransportSpec::WyomingStdio {
                keep_alive: false, ..
            }
            | TransportSpec::SystemSpeech { .. } => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_openai_http(
        &self,
        audio: super::PluginAudio,
        url_tpl: &str,
        api_key_tpl: &str,
        model_tpl: &str,
        language_tpl: &str,
        prompt_tpl: &str,
        extra_headers: &BTreeMap<String, String>,
        text_path: &str,
    ) -> Result<String> {
        let req_id = Uuid::new_v4().to_string();
        let url_str = interpolate(url_tpl, &self.config, &req_id);
        let parsed = validate_https_or_loopback_url(&url_str, "语音转写接口")?;
        let host = parsed.host_str().unwrap_or("");
        check_domain_allowed(host, &self.plugin.manifest.permissions.domains)?;

        // 提前获取并初始化复用连接池，在录音期间即可完成客户端就绪
        let client = pooled_http_client(&self.plugin.manifest.permissions.domains)?;

        let Some(wav) = audio.wav().await else {
            return Ok(String::new());
        };
        let len = wav.len() as u64;
        let file_part = reqwest::multipart::Part::stream_with_length(wav, len)
            .file_name("audio.wav")
            .mime_str("audio/wav")?;
        let mut form = reqwest::multipart::Form::new().part("file", file_part);

        let model = interpolate(model_tpl, &self.config, &req_id);
        if !model.trim().is_empty() {
            form = form.text("model", model);
        }
        let lang = interpolate(language_tpl, &self.config, &req_id);
        if !lang.trim().is_empty() {
            form = form.text("language", lang);
        }
        let prompt = interpolate(prompt_tpl, &self.config, &req_id);
        if !prompt.trim().is_empty() {
            form = form.text("prompt", prompt);
        }
        form = form.text("response_format", "json");

        let mut req = client
            .post(parsed)
            .timeout(Duration::from_secs(30))
            .multipart(form);
        let key = interpolate(api_key_tpl, &self.config, &req_id);
        if !key.trim().is_empty() {
            req = req.bearer_auth(key.trim());
        }
        for (hk, hv) in extra_headers {
            let val = interpolate(hv, &self.config, &req_id);
            if !val.is_empty() {
                req = req.header(hk.as_str(), val);
            }
        }

        let resp = req
            .send()
            .await
            .map_err(|e| anyhow!("请求语音转写接口失败：{}", e.without_url()))?;
        let status = resp.status();
        let body_bytes = read_response_bounded(resp, MAX_HTTP_RESPONSE_BYTES).await?;
        let body = String::from_utf8_lossy(&body_bytes);
        if !status.is_success() {
            let snippet: String = body.chars().take(180).collect();
            bail!("HTTP {status}：{snippet}");
        }
        if let Ok(v) = serde_json::from_str::<Value>(&body) {
            if let Some(t) = extract_json_string(&v, text_path) {
                return Ok(t.trim().to_string());
            }
            if let Some(err) = extract_json_string(&v, "error.message")
                .or_else(|| extract_json_string(&v, "error"))
            {
                bail!("{err}");
            }
            bail!("响应中未找到字段「{text_path}」");
        }
        Ok(body.trim().to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_ws_stream(
        &self,
        mut audio: Audio,
        partial: Partial,
        url_tpl: &str,
        headers_tpl: &BTreeMap<String, String>,
        start_message: Option<&str>,
        audio_mode: &WsAudioMode,
        audio_template: Option<&str>,
        chunk_ms: u32,
        end_message: Option<&str>,
        type_path: Option<&str>,
        partial_type: &str,
        final_type: &str,
        error_type: &str,
        partial_path: Option<&str>,
        final_path: Option<&str>,
        error_path: &str,
        append_partials: bool,
        commit_on_final: bool,
    ) -> Result<String> {
        let req_id = Uuid::new_v4().to_string();
        let url_str = interpolate(url_tpl, &self.config, &req_id);
        let warm_key = self.ws_warm_key(url_tpl, &url_str, headers_tpl);
        let (parsed, req) = self.build_ws_request(&url_str, headers_tpl, &req_id)?;

        let mut from_warm = false;
        let ws = if let Some(w) = warm_key.as_deref().and_then(take_warm_ws) {
            from_warm = true;
            w
        } else {
            connect_ws(&parsed, req, 10).await?
        };

        let samples_per_chunk = ((chunk_ms.clamp(20, 500) as usize) * 16).max(320);
        let chunk_bytes = samples_per_chunk * 2;
        let mode = audio_mode.clone();
        let tpl = audio_template.map(String::from);
        let end_msg = end_message.map(|m| interpolate_json(m, &self.config, &req_id));
        let mut b64_scratch = String::new();

        let (mut write, mut read) = ws.split();
        if let Some(start) = start_message {
            let msg = interpolate_json(start, &self.config, &req_id);
            if let Err(e) = write.send(Message::Text(msg.clone())).await {
                if from_warm {
                    // 预热连接已被对端提前关闭：静默回退到全新连接
                    let (_, fresh_req) = self.build_ws_request(&url_str, headers_tpl, &req_id)?;
                    let fresh_ws = connect_ws(&parsed, fresh_req, 10).await?;
                    let (mut nw, nr) = fresh_ws.split();
                    nw.send(Message::Text(msg)).await?;
                    write = nw;
                    read = nr;
                } else {
                    return Err(e.into());
                }
            }
        } else if from_warm {
            // 无 start_message 时同样在首包音频写入失败时静默回退全新连接，防止半开预热 WS 直接丢弃听写
            let mut first_buf: Vec<u8> = Vec::with_capacity(chunk_bytes);
            if let Some(frame) = audio.recv().await {
                append_i16_le(&mut first_buf, &frame);
                while first_buf.len() < chunk_bytes {
                    match audio.try_recv() {
                        Ok(more) => append_i16_le(&mut first_buf, &more),
                        Err(_) => break,
                    }
                }
                if !first_buf.is_empty()
                    && send_ws_audio_chunk(
                        &mut write,
                        &mode,
                        tpl.as_deref(),
                        &first_buf,
                        &mut b64_scratch,
                    )
                    .await
                    .is_err()
                {
                    let (_, fresh_req) = self.build_ws_request(&url_str, headers_tpl, &req_id)?;
                    let fresh_ws = connect_ws(&parsed, fresh_req, 10).await?;
                    let (mut nw, nr) = fresh_ws.split();
                    send_ws_audio_chunk(
                        &mut nw,
                        &mode,
                        tpl.as_deref(),
                        &first_buf,
                        &mut b64_scratch,
                    )
                    .await?;
                    write = nw;
                    read = nr;
                }
            }
        }

        let mut sender = AbortOnDrop(tokio::spawn(send_ws_audio(
            write, audio, chunk_bytes, mode, tpl, end_msg, b64_scratch,
        )));
        let mut committed = String::new();
        let mut latest = String::new();
        let mut final_out: Option<String> = None;
        let mut final_deadline: Option<tokio::time::Instant> = None;
        loop {
            let next = if let Some(deadline) = final_deadline {
                match tokio::time::timeout_at(deadline, read.next()).await {
                    Ok(next) => next,
                    Err(_) if commit_on_final && !committed.is_empty() && latest.is_empty() => break,
                    Err(_) => bail!("等待 WebSocket 最终识别结果超时"),
                }
            } else {
                tokio::select! {
                    biased;
                    sent = &mut sender => {
                        sent.context("WebSocket 发送任务异常退出")??;
                        final_deadline = Some(tokio::time::Instant::now() + STREAM_FINAL_TIMEOUT);
                        continue;
                    }
                    msg = tokio::time::timeout(STREAM_ACTIVE_IDLE_TIMEOUT,read.next()) => {
                        msg.context("等待 WebSocket 响应超时")?
                    }
                }
            };
            let Some(msg) = next else { break };
            let msg = msg.context("WebSocket 接收异常")?;
            let text = match msg {
                Message::Text(t) => t,
                Message::Binary(b) => String::from_utf8_lossy(&b).to_string(),
                Message::Close(_) => break,
                _ => continue,
            };
            let Ok(v) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let kind = type_path.and_then(|tp| extract_json_string(&v, tp));
            if let Some(k) = kind.as_deref() {
                if k == error_type {
                    let err = extract_json_string(&v, error_path)
                        .unwrap_or_else(|| "服务端返回错误".into());
                    bail!("{err}");
                }
                if k == final_type
                    && let Some(fp) = final_path
                    && let Some(t) = extract_json_string(&v, fp)
                {
                    if commit_on_final {
                        let t_trim = t.trim();
                        if !t_trim.is_empty() {
                            append_segment(&mut committed, t_trim);
                        }
                        latest.clear();
                        if !committed.is_empty() {
                            partial(&committed);
                        }
                    } else {
                        let merged = if append_partials
                            && !latest.is_empty()
                            && !t.starts_with(&latest)
                        {
                            format!("{latest}{t}")
                        } else {
                            t
                        };
                        final_out = Some(merged);
                        break;
                    }
                }
                if k == partial_type
                    && let Some(pp) = partial_path
                    && let Some(t) = extract_json_string(&v, pp)
                {
                    if commit_on_final {
                        latest = t;
                        let combined = join_segments(&committed, &latest);
                        if !combined.is_empty() {
                            partial(&combined);
                        }
                    } else {
                        if append_partials {
                            latest.push_str(&t);
                        } else {
                            latest = t;
                        }
                        partial(&latest);
                    }
                }
            } else if let Some(pp) = partial_path.or(final_path)
                && let Some(t) = extract_json_string(&v, pp)
                && !t.is_empty()
            {
                if append_partials {
                    latest.push_str(&t);
                } else {
                    latest = t;
                }
                partial(&latest);
            }
        }
        // The response can become readable just before the final write completes.
        // A final frame or close must never mask a failed write.
        if final_deadline.is_none() {
            tokio::time::timeout(Duration::from_millis(500), &mut sender).await
                .context("WebSocket 在音频发送完成前结束")?
                .context("WebSocket 发送任务异常退出")??;
        }
        let fallback = if commit_on_final {
            join_segments(&committed, &latest)
        } else {
            latest
        };
        Ok(final_out.unwrap_or(fallback).trim().to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_wyoming_tcp(
        &self,
        audio: Audio,
        partial: Partial,
        host_tpl: &str,
        port_tpl: &str,
        name_tpl: &str,
        lang_tpl: &str,
        chunk_ms: u32,
    ) -> Result<String> {
        let req_id = Uuid::new_v4().to_string();
        let host = interpolate(host_tpl, &self.config, &req_id);
        let port_str = interpolate(port_tpl, &self.config, &req_id);
        let port: u16 = port_str
            .trim()
            .parse()
            .context("Wyoming 端口必须是有效数字")?;
        check_domain_allowed(&host, &self.plugin.manifest.permissions.domains)?;

        let name = interpolate(name_tpl, &self.config, &req_id);
        let lang = interpolate(lang_tpl, &self.config, &req_id);
        let warm_key = format!("{}\0{}:{port}", self.plugin.manifest.id, host.trim());

        let (mut stream, from_warm) = if let Some(s) = take_warm_tcp(&warm_key) {
            (s, true)
        } else {
            let s = dial_wyoming_tcp(host.trim(), port).await?;
            (s, false)
        };

        let header_bytes = build_wyoming_start_bytes(&name, &lang);
        if let Err(e) = stream.write_all(&header_bytes).await {
            if from_warm {
                stream = dial_wyoming_tcp(host.trim(), port).await?;
                stream.write_all(&header_bytes).await?;
            } else {
                return Err(e.into());
            }
        }
        let _ = stream.flush().await;

        let (r, w) = stream.into_split();
        let mut reader = BufReader::new(r);
        let (res, _, _) = run_wyoming_io(&mut reader, w, audio, partial, chunk_ms, false).await;
        res
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_wyoming_stdio(
        &self,
        audio: Audio,
        partial: Partial,
        command: &str,
        args_tpl: &[String],
        env_tpl: &BTreeMap<String, String>,
        name_tpl: &str,
        lang_tpl: &str,
        chunk_ms: u32,
        keep_alive: bool,
    ) -> Result<String> {
        if !self.plugin.manifest.permissions.local_exec || !self.plugin.approved_local_exec {
            bail!("未授权执行本地命令（Wyoming Stdio），请重新安装并确认授权");
        }
        let req_id = Uuid::new_v4().to_string();
        let name = interpolate(name_tpl, &self.config, &req_id);
        let lang = interpolate(lang_tpl, &self.config, &req_id);
        let header_bytes = build_wyoming_start_bytes(&name, &lang);

        let effective_keep_alive =
            keep_alive && !Self::stdio_uses_uuid(command, args_tpl, env_tpl);

        if !effective_keep_alive {
            let mut worker = self.spawn_stdio_child(command, args_tpl, env_tpl, &req_id)?;
            if let Err(e) = worker.stdin.write_all(&header_bytes).await {
                let extra = format_stderr_suffix(&worker.stderr_tail);
                let _ = worker.child.kill().await;
                bail!("写入本地插件失败：{e}{extra}");
            }
            if let Err(e) = worker.stdin.flush().await {
                let extra = format_stderr_suffix(&worker.stderr_tail);
                let _ = worker.child.kill().await;
                bail!("刷新本地插件输入失败：{e}{extra}");
            }
            let (res, _, _) = run_wyoming_io(
                &mut worker.stdout,
                worker.stdin,
                audio,
                partial,
                chunk_ms,
                false,
            )
            .await;
            let _ = worker.child.kill().await;
            return attach_stderr_on_err(res, &worker.stderr_tail);
        }

        // keepAlive 模式：复用常驻子进程，彻底免除 Python / 本地模型冷启动
        let slot = get_stdio_slot(&self.plugin.manifest.id);
        let mut guard = slot.inner.lock().await;
        let expected_sig = self.stdio_signature(command, args_tpl, env_tpl);

        let mut worker = match guard.take() {
            Some(mut w) => {
                if w.signature == expected_sig && matches!(w.child.try_wait(), Ok(None)) {
                    w
                } else {
                    let _ = w.child.kill().await;
                    self.spawn_stdio_child(command, args_tpl, env_tpl, &req_id)?
                }
            }
            None => self.spawn_stdio_child(command, args_tpl, env_tpl, &req_id)?,
        };

        if worker.stdin.write_all(&header_bytes).await.is_err()
            || worker.stdin.flush().await.is_err()
        {
            let _ = worker.child.kill().await;
            worker = self.spawn_stdio_child(command, args_tpl, env_tpl, &req_id)?;
            if let Err(e) = worker.stdin.write_all(&header_bytes).await {
                let extra = format_stderr_suffix(&worker.stderr_tail);
                let _ = worker.child.kill().await;
                bail!("写入常驻插件失败：{e}{extra}");
            }
            if let Err(e) = worker.stdin.flush().await {
                let extra = format_stderr_suffix(&worker.stderr_tail);
                let _ = worker.child.kill().await;
                bail!("刷新常驻插件输入失败：{e}{extra}");
            }
        }

        let (res, returned_stdin, protocol_clean) = run_wyoming_io(
            &mut worker.stdout,
            worker.stdin,
            audio,
            partial,
            chunk_ms,
            true,
        )
        .await;

        let res = attach_stderr_on_err(res, &worker.stderr_tail);

        // 只要本轮 Wyoming 协议完整对齐（含服务端正常返回 error 如“未检测到语音”），且管道已收回、子进程存活且未被驱逐，
        // 就继续保留常驻子进程，避免一次静音触发冷重启与上游重新握手。
        if protocol_clean
            && !slot.evicted.load(Ordering::Acquire)
            && let Some(stdin) = returned_stdin
            && matches!(worker.child.try_wait(), Ok(None))
        {
            *guard = Some(WarmStdio {
                signature: worker.signature,
                child: worker.child,
                stdin,
                stdout: worker.stdout,
                stderr_tail: worker.stderr_tail,
            });
            return res;
        }
        let _ = worker.child.kill().await;
        res
    }
}

fn format_stderr_suffix(stderr_tail: &Arc<Mutex<String>>) -> String {
    let g = stderr_tail.lock().unwrap_or_else(|e| e.into_inner());
    let trimmed = g.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        let last_line = trimmed.lines().rev().take(3).collect::<Vec<_>>();
        let joined: String = last_line.into_iter().rev().collect::<Vec<_>>().join(" | ");
        let preview: String = joined.chars().take(240).collect();
        format!("（stderr: {preview}）")
    }
}

fn attach_stderr_on_err(res: Result<String>, stderr_tail: &Arc<Mutex<String>>) -> Result<String> {
    match res {
        Ok(v) => Ok(v),
        Err(e) => {
            let suffix = format_stderr_suffix(stderr_tail);
            if suffix.is_empty() {
                Err(e)
            } else {
                Err(anyhow!("{e:#}{suffix}"))
            }
        }
    }
}

fn append_i16_le(buf: &mut Vec<u8>, samples: &[i16]) {
    buf.reserve(samples.len() * 2);
    for &s in samples {
        buf.extend_from_slice(&s.to_le_bytes());
    }
}

async fn dial_wyoming_tcp(host: &str, port: u16) -> Result<TcpStream> {
    let stream = tokio::time::timeout(Duration::from_secs(6), TcpStream::connect((host, port)))
        .await
        .map_err(|_| anyhow!("连接 Wyoming 服务超时（{host}:{port}）"))?
        .with_context(|| format!("连接 Wyoming 服务失败（{host}:{port}）"))?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

fn append_segment(committed: &mut String, seg: &str) {
    if committed.is_empty() {
        committed.push_str(seg);
        return;
    }
    let last_ascii = committed
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    let first_ascii = seg
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    if last_ascii && first_ascii {
        committed.push(' ');
    }
    committed.push_str(seg);
}

fn join_segments(committed: &str, partial: &str) -> String {
    let p = partial.trim();
    if committed.is_empty() {
        return p.to_string();
    }
    if p.is_empty() {
        return committed.to_string();
    }
    let mut out = committed.to_string();
    append_segment(&mut out, p);
    out
}

async fn send_ws_audio<S>(
    mut write: S, mut audio: Audio, chunk_bytes: usize, mode: WsAudioMode,
    tpl: Option<String>, end_msg: Option<String>, mut scratch: String,
) -> Result<()>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    let mut buf = Vec::with_capacity(chunk_bytes);
    while let Some(frame) = audio.recv().await {
        append_i16_le(&mut buf, &frame);
        if buf.len() < chunk_bytes { continue; }
        if matches!(mode, WsAudioMode::BinaryPcm) {
            let chunk=std::mem::replace(&mut buf, Vec::with_capacity(chunk_bytes));
            write.send(Message::Binary(chunk)).await.map_err(|e| anyhow!("WebSocket 音频发送失败：{e}"))?;
        } else {
            send_ws_audio_chunk(&mut write, &mode, tpl.as_deref(), &buf, &mut scratch)
                .await.context("WebSocket 音频发送失败")?;
            buf.clear();
        }
    }
    if !buf.is_empty() {
        send_ws_audio_chunk(&mut write,&mode,tpl.as_deref(),&buf,&mut scratch)
            .await.context("WebSocket 尾帧发送失败")?;
    }
    if let Some(end) = end_msg {
        write.send(Message::Text(end)).await.map_err(|e| anyhow!("WebSocket 结束消息发送失败：{e}"))?;
    }
    Ok(())
}

async fn send_ws_audio_chunk<S>(
    write: &mut S,
    mode: &WsAudioMode,
    tpl: Option<&str>,
    pcm_bytes: &[u8],
    b64_scratch: &mut String,
) -> Result<()>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    match mode {
        WsAudioMode::BinaryPcm => {
            write
                .send(Message::Binary(pcm_bytes.to_vec()))
                .await
                .map_err(|e| anyhow!("{e}"))?;
        }
        WsAudioMode::JsonBase64 => {
            b64_scratch.clear();
            base64::engine::general_purpose::STANDARD.encode_string(pcm_bytes, b64_scratch);
            let frame = tpl
                .unwrap_or(r#"{"type":"audio","audio":"{{audio}}"}"#)
                .replace("{{audio}}", b64_scratch);
            write
                .send(Message::Text(frame))
                .await
                .map_err(|e| anyhow!("{e}"))?;
        }
    }
    Ok(())
}

fn build_wyoming_start_bytes(name: &str, language: &str) -> Vec<u8> {
    let mut transcribe_data = serde_json::Map::new();
    if !name.trim().is_empty() {
        transcribe_data.insert("name".into(), Value::String(name.trim().into()));
    }
    if !language.trim().is_empty() {
        transcribe_data.insert("language".into(), Value::String(language.trim().into()));
    }
    let transcribe = json!({ "type": "transcribe", "data": transcribe_data });
    let audio_start = json!({
        "type": "audio-start",
        "data": { "rate": 16000, "width": 2, "channels": 1 }
    });
    format!("{transcribe}\n{audio_start}\n").into_bytes()
}

/// 读取带长度上限的单行 UTF-8 文本，防止无换行恶意流造成无限内存增长
async fn read_line_bounded<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    out: &mut String,
    max_bytes: usize,
) -> Result<usize> {
    out.clear();
    let mut raw = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if raw.len().saturating_add(take) > max_bytes {
                bail!("Wyoming 协议头行超过 {max_bytes} 字节上限");
            }
            raw.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let avail_len = available.len();
        if raw.len().saturating_add(avail_len) > max_bytes {
            bail!("Wyoming 协议头行超过 {max_bytes} 字节上限");
        }
        raw.extend_from_slice(available);
        reader.consume(avail_len);
    }
    let n = raw.len();
    *out = String::from_utf8_lossy(&raw).into_owned();
    Ok(n)
}

/// 标准 Wyoming 协议全双工读写会话（支持 TCP 与常驻 Stdio 共用）
/// 返回 `(识别结果, 回收的 writer, 协议是否干净结束)`
pub(crate) async fn run_wyoming_io<R, W>(
    reader: &mut BufReader<R>,
    mut writer: W,
    mut audio: Audio,
    partial: Partial,
    chunk_ms: u32,
    return_writer: bool,
) -> (Result<String>, Option<W>, bool)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let chunk_bytes = (((chunk_ms.clamp(20, 500) as usize) * 16).max(320)) * 2;
    let mut sender = AbortOnDrop(tokio::spawn(async move {
        let mut buf = Vec::with_capacity(chunk_bytes);
        let mut wire = Vec::with_capacity(chunk_bytes + 128);
        while let Some(frame) = audio.recv().await {
            append_i16_le(&mut buf, &frame);
            if buf.len() >= chunk_bytes {
                write_wyoming_audio_chunk(&mut writer,&buf,&mut wire).await.context("Wyoming 音频发送失败")?;
                buf.clear();
            }
        }
        if !buf.is_empty() {
            write_wyoming_audio_chunk(&mut writer,&buf,&mut wire).await.context("Wyoming 尾帧发送失败")?;
        }
        writer.write_all(b"{\"type\":\"audio-stop\"}\n").await.context("Wyoming 结束消息发送失败")?;
        writer.flush().await.context("Wyoming 音频刷新失败")?;
        Ok::<_, anyhow::Error>(writer)
    }));
    let mut latest = String::new();
    let mut protocol_clean = false;
    let mut final_deadline = None;
    let mut reclaimed = None;
    let result: Result<String> = loop {
        // Keep the partially read header / payload alive when the writer completes.
        let message = read_wyoming_message(reader);
        tokio::pin!(message);
        let active = tokio::time::Instant::now() + STREAM_ACTIVE_IDLE_TIMEOUT;
        let incoming = loop {
            tokio::select! {
                biased;
                sent = &mut sender, if final_deadline.is_none() => {
                    match sent {
                        Ok(Ok(w)) => reclaimed = Some(w),
                        Ok(Err(e)) => break Err(e),
                        Err(_) => break Err(anyhow!("Wyoming 发送任务异常退出")),
                    }
                    final_deadline = Some(tokio::time::Instant::now()+STREAM_FINAL_TIMEOUT);
                }
                _ = tokio::time::sleep_until(final_deadline.unwrap_or(active)) => break Err(anyhow!("等待 Wyoming 响应超时")),
                data = &mut message => break data,
            }
        };
        let (hdr, data) = match incoming { Ok(msg)=>msg, Err(e)=>break Err(e) };
        if let Some(result) = wyoming_event(&hdr, &data, &mut latest, &partial) {
            if final_deadline.is_none() {
                if result.is_err() { break result; }
                match tokio::time::timeout(Duration::from_millis(500), &mut sender).await {
                    Ok(Ok(Ok(w))) => reclaimed = Some(w),
                    Ok(Ok(Err(e))) => break Err(e),
                    _ => break Err(anyhow!("Wyoming 在音频发送完成前结束")),
                }
            }
            protocol_clean = true;
            break result;
        }
    };
    (result, reclaimed.filter(|_| return_writer && protocol_clean), protocol_clean)
}

async fn read_wyoming_message<R: AsyncRead + Unpin>(reader:&mut BufReader<R>)->Result<(Value, Value)> {
    let mut line = String::new();
    if read_line_bounded(reader,&mut line,MAX_WYOMING_LINE_BYTES).await? == 0 {
        bail!("Wyoming 在返回最终识别结果前断开连接");
    }
    let hdr:Value = serde_json::from_str(line.trim()).context("Wyoming 消息头无效")?;
    let data_len=hdr.get("data_length").and_then(Value::as_u64).unwrap_or(0);
    let payload_len=hdr.get("payload_length").and_then(Value::as_u64).unwrap_or(0);
    if data_len>MAX_WYOMING_DATA_LEN as u64 || payload_len>MAX_WYOMING_PAYLOAD_LEN as u64 {
        bail!("Wyoming 响应长度超过安全上限");
    }
    let data=if data_len>0 {
        let mut bytes=vec![0;data_len as usize];
        reader.read_exact(&mut bytes).await?;
        serde_json::from_slice(&bytes).context("Wyoming 数据无效")?
    }else{hdr.get("data").cloned().unwrap_or(Value::Null)};
    if payload_len>0 && tokio::io::copy(&mut reader.take(payload_len),&mut tokio::io::sink()).await?!=payload_len {
        bail!("Wyoming 负载流提前结束");
    }
    Ok((hdr,data))
}

fn wyoming_event(hdr:&Value,data_val:&Value, latest:&mut String, partial:&Partial)->Option<Result<String>> {
    let text=data_val.get("text").and_then(Value::as_str);
    match hdr.get("type").and_then(Value::as_str)? {
        "transcript-chunk" => {
            if let Some(t)=text { *latest=t.to_owned(); partial(latest); }
            None
        }
        "transcript" => Some(Ok(text.unwrap_or(latest).trim().to_string())),
        "error" => Some(Err(anyhow!("{}",text.unwrap_or("Wyoming 服务端返回错误")))),
        _ => None,
    }
}

/// 合并写入 JSON 帧头与 PCM 负载（零临时堆分配，避免拆包触发 Nagle/Delayed-ACK 延迟）
async fn write_wyoming_audio_chunk<W: AsyncWrite + Unpin>(
    w: &mut W,
    pcm: &[u8],
    wire: &mut Vec<u8>,
) -> Result<()> {
    wire.clear();
    let _ = writeln!(
        wire,
        "{{\"type\":\"audio-chunk\",\"data\":{{\"rate\":16000,\"width\":2,\"channels\":1}},\"payload_length\":{}}}",
        pcm.len()
    );
    wire.extend_from_slice(pcm);
    w.write_all(wire).await?;
    w.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn ws_failed_audio_tail_and_end_are_errors() {
        for (samples,end,reason) in [(320,None,"音频"),(1,None,"尾帧"),(0,Some("end".to_string()),"结束消息")] {
            let (tx,rx)=tokio::sync::mpsc::unbounded_channel();
            if samples!=0 { tx.send(Arc::from(vec![0i16;samples])).unwrap(); }
            drop(tx);
            let sink = futures_util::sink::unfold((),|(),_:Message|std::future::ready(Err::<(),_>("disconnected")));
            let err=send_ws_audio(Box::pin(sink), rx,640,WsAudioMode::BinaryPcm,None,end,String::new()).await.unwrap_err();
            assert!(err.to_string().contains(reason));
        }
    }
    #[tokio::test]
    async fn wyoming_write_failure_interrupts_a_pending_read() {
        let (cw,sw)=tokio::io::duplex(4);drop(sw);
        let (cr,_sr)=tokio::io::duplex(4);
        let mut r=BufReader::new(cr);
        let (tx,rx)=tokio::sync::mpsc::unbounded_channel();drop(tx);
        let (res,writer,clean)=tokio::time::timeout(Duration::from_secs(2),run_wyoming_io(&mut r,cw,rx,Box::new(|_|{}),20,true)).await.unwrap();
        assert!(res.unwrap_err().to_string().contains("结束消息"));
        assert!(!clean && writer.is_none());
    }
}
