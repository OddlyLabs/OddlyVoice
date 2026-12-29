use super::endpoint;
use super::manifest::{InstalledPlugin, PluginTestResult, TransportSpec, WsAudioMode};
use super::pool::{
    WarmStdio, get_stdio_slot, has_fresh_warm_tcp, has_fresh_warm_ws, pooled_http_client,
    put_warm_tcp, put_warm_ws, take_warm_tcp, take_warm_ws,
};
use super::template::AudioTemplate;
use super::template::{extract_json_string, interpolate, interpolate_json};
use crate::ws::AbortOnDrop;
use crate::{Audio, AudioFrame, Partial};
use anyhow::{Context, Result, anyhow, bail};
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
const MAX_WYOMING_LINE_BYTES: usize = 256 * 1024;
const MAX_WYOMING_DATA_LEN: usize = 1024 * 1024;
const MAX_WYOMING_PAYLOAD_LEN: usize = 4 * 1024 * 1024;
/// 本地子进程 stderr 尾部诊断缓存上限
const MAX_STDERR_TAIL_BYTES: usize = 2048;

async fn connect_loopback(host: &str, port: u16) -> std::io::Result<TcpStream> {
    // Windows 在 localhost 上可能优先尝试 IPv6，单栈桥接不应等另一地址超时。
    if host.eq_ignore_ascii_case("localhost") {
        let attempts = ["127.0.0.1", "::1"].map(|ip| Box::pin(TcpStream::connect((ip, port))));
        return futures_util::future::select_ok(attempts)
            .await
            .map(|(tcp, _)| tcp);
    }
    TcpStream::connect((host.trim_matches(['[', ']']), port)).await
}

async fn connect_ws(
    parsed: &Url,
    req: tokio_tungstenite::tungstenite::handshake::client::Request,
    timeout_secs: u64,
) -> Result<crate::ws::Ws> {
    // Windows 在回环端口无人监听时可能等两秒才返回拒绝连接，晚于录音队列溢出。
    // 只限制本机 TCP 建连，保留原有的 TLS 和 WebSocket 握手预算。
    let host = parsed.host_str().unwrap_or_default();
    let port = parsed.port_or_known_default().unwrap_or_default();
    let result = if super::is_loopback_host(host) {
        let tcp = tokio::time::timeout(Duration::from_secs(1), connect_loopback(host, port))
            .await
            .map_err(|_| anyhow!("本地语音服务 {host}:{port} 连接超时，请启动桥接服务并核对端口"))?
            .with_context(|| {
                format!("本地语音服务 {host}:{port} 连接失败，请启动桥接服务并核对端口")
            })?;
        tcp.set_nodelay(true)?;
        tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            tokio_tungstenite::client_async_tls(req, tcp),
        )
        .await
    } else {
        tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            tokio_tungstenite::connect_async_with_config(req, None, true),
        )
        .await
    }
    .map_err(|_| anyhow!("连接流式语音服务超时"))?;
    match result {
        Ok((ws, _)) => Ok(ws),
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
            if !v.trim().is_empty() {
                merged.insert(k, v);
            }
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
        let parsed = endpoint::websocket(url_str, &self.plugin.manifest.permissions.domains)?;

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
        let req_id = Uuid::new_v4().to_string();
        let started = Instant::now();
        let detail = match &self.plugin.manifest.transport {
            TransportSpec::OpenAiHttp { .. } | TransportSpec::HttpAudio { .. } => {
                self.probe_http(&req_id).await?
            }
            TransportSpec::WebSpeech { language } => {
                super::browser::probe(self.browser_options(language)).await?
            }
            TransportSpec::WsStream { url, headers, .. } => {
                let (parsed, req) = self.build_ws_request(
                    &interpolate(url, &self.config, &req_id),
                    headers,
                    &req_id,
                )?;
                let mut ws = connect_ws(&parsed, req, 8).await?;
                let _ = tokio::time::timeout(Duration::from_millis(200), ws.close(None)).await;
                "WebSocket 握手成功，未测试转写".into()
            }
            TransportSpec::WyomingTcp { host, port, .. } => {
                let (host, port) = self.wyoming_endpoint(host, port, &req_id)?;
                let (r, mut w) = dial_wyoming_tcp(&host, port).await?.into_split();
                describe_asr(&mut BufReader::new(r), &mut w, "TCP").await?
            }
            TransportSpec::WyomingStdio {
                command, args, env, ..
            } => {
                let mut worker = self.spawn_stdio_child(command, args, env, &req_id)?;
                let res = describe_asr(&mut worker.stdout, &mut worker.stdin, "Stdio").await;
                let _ = worker.child.kill().await;
                attach_stderr_on_err(res, &worker.stderr_tail)?
            }
            TransportSpec::SystemSpeech { language } => {
                crate::system_speech::probe(&interpolate(language, &self.config, &req_id)).await?
            }
        };
        Ok(PluginTestResult {
            provider_id: self.plugin.manifest.id.clone(),
            ms: started.elapsed().as_millis() as u64,
            detail,
        })
    }

    fn wyoming_endpoint(&self, host: &str, port: &str, id: &str) -> Result<(String, u16)> {
        endpoint::wyoming(
            host,
            port,
            &self.config,
            id,
            &self.plugin.manifest.permissions.domains,
        )
    }

    /// 仅预热持久型运行时（`wyoming-stdio` `keepAlive` 常驻子进程与 `openai-http` 连接池/DNS）。
    /// 适用于应用启动或切换启用渠道时提前就绪，避免无意义的短 TTL WS/TCP 临时建连。
    pub async fn prewarm_persistent(&self) {
        match &self.plugin.manifest.transport {
            TransportSpec::OpenAiHttp { .. }
            | TransportSpec::HttpAudio { .. }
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
            TransportSpec::OpenAiHttp { url, .. } | TransportSpec::HttpAudio { url, .. } => {
                let url_str = interpolate(url, &self.config, "");
                let Ok(parsed) =
                    endpoint::http(&url_str, &self.plugin.manifest.permissions.domains)
                else {
                    return;
                };
                let Some(host) = parsed.host_str() else {
                    return;
                };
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
                let Ok((parsed, req)) = self.build_ws_request(&url_str, headers, "") else {
                    return;
                };
                if let Ok(ws) = connect_ws(&parsed, req, 5).await {
                    put_warm_ws(warm_key, self.plugin.manifest.id.clone(), ws);
                }
            }
            TransportSpec::WyomingTcp { host, port, .. } => {
                let Ok((h, p)) = self.wyoming_endpoint(host, port, "") else {
                    return;
                };
                let warm_key = format!("{}\0{h}:{p}", self.plugin.manifest.id);
                if has_fresh_warm_tcp(&warm_key) {
                    return;
                }
                if let Ok(stream) = dial_wyoming_tcp(&h, p).await {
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
                if !alive && let Ok(worker) = self.spawn_stdio_child(command, args, env, "") {
                    *guard = Some(worker);
                }
            }
            TransportSpec::WyomingStdio {
                keep_alive: false, ..
            }
            | TransportSpec::SystemSpeech { .. }
            | TransportSpec::WebSpeech { .. } => {}
        }
    }

    pub(super) async fn run_ws_stream(&self, audio: Audio, partial: Partial) -> Result<String> {
        let TransportSpec::WsStream {
            url: url_tpl,
            headers: headers_tpl,
            start_message,
            audio_mode,
            audio_template,
            chunk_ms,
            end_message,
            type_path,
            partial_type,
            final_type,
            error_type,
            partial_path,
            final_path,
            error_path,
            append_partials,
            commit_on_final,
        } = &self.plugin.manifest.transport
        else {
            unreachable!()
        };
        let (partial_path, final_path, type_path) = (
            partial_path.as_deref(),
            final_path.as_deref(),
            type_path.as_deref(),
        );
        let (append_partials, commit_on_final) = (*append_partials, *commit_on_final);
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

        let tpl = match audio_mode {
            WsAudioMode::BinaryPcm => None,
            WsAudioMode::JsonBase64 => Some(AudioTemplate::compile(
                audio_template
                    .as_deref()
                    .unwrap_or(r#"{"type":"audio","audio":"{{audio}}"}"#),
                &self.config,
                &req_id,
            )?),
        };
        let mut chunks = PcmChunks::new(audio, *chunk_ms);
        let end_msg = end_message
            .as_deref()
            .map(|m| interpolate_json(m, &self.config, &req_id));
        let first = if let Some(start) = start_message {
            Some(Message::Text(interpolate_json(
                start,
                &self.config,
                &req_id,
            )))
        } else if from_warm {
            // Only the first write can be retried. Never replay a partially sent recording.
            chunks.next_ws(tpl.as_ref()).await
        } else {
            None
        };
        let (mut write, mut read) = ws.split();
        if let Some(msg) = first {
            if from_warm {
                if write.send(msg.clone()).await.is_err() {
                    let (_, fresh) = self.build_ws_request(&url_str, headers_tpl, &req_id)?;
                    (write, read) = connect_ws(&parsed, fresh, 10).await?.split();
                    write.send(msg).await?;
                }
            } else {
                write.send(msg).await?;
            }
        }
        let mut sender = AbortOnDrop::new(tokio::spawn(send_ws_audio(write, chunks, tpl, end_msg)));
        let mut committed = String::new();
        let mut latest = String::new();
        let mut final_out: Option<String> = None;
        let mut saw_final = false;
        let mut final_deadline: Option<tokio::time::Instant> = None;
        loop {
            let next = if let Some(deadline) = final_deadline {
                match tokio::time::timeout_at(deadline, read.next()).await {
                    Ok(next) => next,
                    Err(_) if commit_on_final && !committed.is_empty() && latest.is_empty() => {
                        break;
                    }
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
                Message::Close(Some(frame)) if !matches!(u16::from(frame.code), 1000 | 1001) => {
                    bail!("流式服务异常关闭（{}）", frame.code)
                }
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
                {
                    let t = super::template::json_at(&v, fp)
                        .and_then(Value::as_str)
                        .context("WebSocket 最终结果缺少文本")?
                        .to_owned();
                    saw_final = true;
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
                        let merged =
                            if append_partials && !latest.is_empty() && !t.starts_with(&latest) {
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
            } else if let Some(err) = extract_json_string(&v, error_path)
                .filter(|e| !e.is_empty() && e != "false" && e != "0")
            {
                bail!("流式服务错误：{err}");
            } else if type_path.is_none()
                && let Some(pp) = partial_path.or(final_path)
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
            tokio::time::timeout(Duration::from_millis(500), &mut sender)
                .await
                .context("WebSocket 在音频发送完成前结束")?
                .context("WebSocket 发送任务异常退出")??;
        }
        if type_path.is_some()
            && final_path.is_some()
            && (!saw_final || (commit_on_final && !latest.trim().is_empty()))
        {
            bail!("WebSocket 在返回最终识别结果前断开连接");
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
        let (host, port) = self.wyoming_endpoint(host_tpl, port_tpl, &req_id)?;

        let name = interpolate(name_tpl, &self.config, &req_id);
        let lang = interpolate(lang_tpl, &self.config, &req_id);
        let warm_key = format!("{}\0{host}:{port}", self.plugin.manifest.id);

        let (mut stream, from_warm) = if let Some(s) = take_warm_tcp(&warm_key) {
            (s, true)
        } else {
            let s = dial_wyoming_tcp(&host, port).await?;
            (s, false)
        };

        let header_bytes = build_wyoming_start_bytes(&name, &lang);
        if let Err(e) = stream.write_all(&header_bytes).await {
            if from_warm {
                stream = dial_wyoming_tcp(&host, port).await?;
                stream.write_all(&header_bytes).await?;
            } else {
                return Err(e.into());
            }
        }
        stream.flush().await?;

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

        let effective_keep_alive = keep_alive && !Self::stdio_uses_uuid(command, args_tpl, env_tpl);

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
        if slot.evicted.load(Ordering::Acquire) {
            bail!("本地插件配置已变更，请重试");
        }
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

pub(super) fn append_i16_le(buf: &mut Vec<u8>, samples: &[i16]) {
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

/// Transport packets need not align with the recorder's 20 ms frame boundaries.
/// Hold at most one source frame and one packet; never drain the realtime queue
/// into an oversized "first" packet on a prewarmed connection.
struct PcmChunks {
    audio: Audio,
    frame: AudioFrame,
    offset: usize,
    bytes: usize,
}
impl PcmChunks {
    fn new(audio: Audio, ms: u32) -> Self {
        Self {
            audio,
            frame: Arc::from([]),
            offset: 0,
            bytes: ms.clamp(20, 500) as usize * 32,
        }
    }
    async fn fill(&mut self, buf: &mut Vec<u8>) -> bool {
        buf.clear();
        while buf.len() < self.bytes {
            if self.offset == self.frame.len() {
                let Some(frame) = self.audio.recv().await else {
                    break;
                };
                self.frame = frame;
                self.offset = 0;
            }
            let end = (self.offset + (self.bytes - buf.len()) / 2).min(self.frame.len());
            append_i16_le(buf, &self.frame[self.offset..end]);
            self.offset = end;
        }
        !buf.is_empty()
    }
    async fn next_ws(&mut self, tpl: Option<&AudioTemplate>) -> Option<Message> {
        let mut buf = Vec::with_capacity(self.bytes);
        self.fill(&mut buf).await.then(|| match tpl {
            Some(t) => Message::Text(t.encode(&buf)),
            None => Message::Binary(buf),
        })
    }
}

async fn send_ws_audio<S>(
    mut write: S,
    mut chunks: PcmChunks,
    tpl: Option<AudioTemplate>,
    end_msg: Option<String>,
) -> Result<()>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    let mut buf = Vec::with_capacity(chunks.bytes);
    while chunks.fill(&mut buf).await {
        let stage = if buf.len() < chunks.bytes {
            "尾帧"
        } else {
            "音频"
        };
        let msg = match &tpl {
            Some(t) => Message::Text(t.encode(&buf)),
            None => Message::Binary(std::mem::replace(
                &mut buf,
                Vec::with_capacity(chunks.bytes),
            )),
        };
        write
            .send(msg)
            .await
            .map_err(|e| anyhow!("WebSocket {stage}发送失败：{e}"))?;
    }
    if let Some(end) = end_msg {
        write
            .send(Message::Text(end))
            .await
            .map_err(|e| anyhow!("WebSocket 结束消息发送失败：{e}"))?;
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
    audio: Audio,
    partial: Partial,
    chunk_ms: u32,
    return_writer: bool,
) -> (Result<String>, Option<W>, bool)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut chunks = PcmChunks::new(audio, chunk_ms);
    let mut sender = AbortOnDrop::new(tokio::spawn(async move {
        let mut buf = Vec::with_capacity(chunks.bytes);
        let mut wire = Vec::with_capacity(chunks.bytes + 128);
        while chunks.fill(&mut buf).await {
            write_wyoming_audio_chunk(&mut writer, &buf, &mut wire)
                .await
                .context("Wyoming 音频发送失败")?;
        }
        writer
            .write_all(b"{\"type\":\"audio-stop\"}\n")
            .await
            .context("Wyoming 结束消息发送失败")?;
        writer.flush().await.context("Wyoming 音频刷新失败")?;
        Ok::<_, anyhow::Error>(writer)
    }));
    let mut transcript = WyomingTranscript::default();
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
        let (hdr, data) = match incoming {
            Ok(msg) => msg,
            Err(e) => break Err(e),
        };
        if let Some(result) = transcript.event(&hdr, &data, &partial) {
            if result.is_err() {
                break result;
            }
            if final_deadline.is_none() {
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
    (
        result,
        reclaimed.filter(|_| return_writer && protocol_clean),
        protocol_clean,
    )
}

async fn describe_asr<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut BufReader<R>,
    writer: &mut W,
    transport: &str,
) -> Result<String> {
    tokio::time::timeout(Duration::from_secs(8), async {
        writer.write_all(b"{\"type\":\"describe\"}\n").await?;
        writer.flush().await?;
        let (header, data) = read_wyoming_message(reader).await?;
        if header["type"] == "error" {
            bail!(
                "{}",
                data["text"].as_str().unwrap_or("Wyoming 服务端返回错误")
            );
        }
        if header["type"] != "info" {
            bail!("未收到 Wyoming info 响应");
        }
        let name = data["asr"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|a| {
                if a["installed"] == false {
                    return None;
                }
                a["name"].as_str().filter(|n| !n.trim().is_empty())
            })
            .context("Wyoming 服务未提供可用的语音识别引擎")?;
        Ok(format!("Wyoming {transport} · {name}（未发送语音）"))
    })
    .await
    .context("等待 Wyoming info 超时，请检查服务或模型启动状态")?
}

async fn read_wyoming_message<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<(Value, Value)> {
    let mut line = String::new();
    if read_line_bounded(reader, &mut line, MAX_WYOMING_LINE_BYTES).await? == 0 {
        bail!("Wyoming 在返回最终识别结果前断开连接");
    }
    let mut hdr: Value = serde_json::from_str(line.trim()).context("Wyoming 消息头无效")?;
    let length = |key: &str| -> Result<u64> {
        match hdr.get(key) {
            None | Some(Value::Null) => Ok(0),
            Some(n) => n.as_u64().context("Wyoming 消息长度无效"),
        }
    };
    let data_len = length("data_length")?;
    let payload_len = length("payload_length")?;
    if data_len > MAX_WYOMING_DATA_LEN as u64 || payload_len > MAX_WYOMING_PAYLOAD_LEN as u64 {
        bail!("Wyoming 响应长度超过安全上限");
    }
    let mut data = hdr.get_mut("data").map(Value::take).unwrap_or_default();
    if data_len > 0 {
        let mut bytes = vec![0; data_len as usize];
        reader.read_exact(&mut bytes).await?;
        let more: serde_json::Map<String, Value> =
            serde_json::from_slice(&bytes).context("Wyoming 数据无效")?;
        if let Some(inline) = data.as_object_mut() {
            inline.extend(more);
        } else {
            data = Value::Object(more);
        }
    }
    if payload_len > 0
        && tokio::io::copy(&mut reader.take(payload_len), &mut tokio::io::sink()).await?
            != payload_len
    {
        bail!("Wyoming 负载流提前结束");
    }
    Ok((hdr, data))
}

#[derive(Default)]
struct WyomingTranscript {
    streaming: bool,
    latest: String,
    final_text: Option<String>,
}

impl WyomingTranscript {
    fn event(
        &mut self,
        hdr: &Value,
        data_val: &Value,
        partial: &Partial,
    ) -> Option<Result<String>> {
        let text = data_val.get("text").and_then(Value::as_str);
        match hdr.get("type").and_then(Value::as_str)? {
            "transcript-start" => {
                self.streaming = true;
                self.latest.clear();
                self.final_text = None;
                None
            }
            "transcript-chunk" => {
                if let Some(t) = text.filter(|t| *t != self.latest) {
                    self.latest.clear();
                    self.latest.push_str(t);
                    partial(&self.latest);
                }
                None
            }
            "transcript" => match text {
                Some(t) if self.streaming => {
                    // The streaming protocol sends a compatibility transcript before stop.
                    self.final_text = Some(t.trim().to_owned());
                    None
                }
                _ => Some(
                    text.map(|t| t.trim().to_owned())
                        .context("Wyoming 最终结果缺少 text"),
                ),
            },
            "transcript-stop" if self.streaming => {
                Some(self.final_text.take().context("Wyoming 流缺少最终结果"))
            }
            "error" => Some(Err(anyhow!("{}", text.unwrap_or("Wyoming 服务端返回错误")))),
            _ => None,
        }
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
    async fn localhost_supports_an_ipv4_only_bridge() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let tcp = tokio::time::timeout(
            Duration::from_secs(1),
            connect_loopback("localhost", addr.port()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(tcp.peer_addr().unwrap(), addr);
    }

    #[tokio::test]
    async fn wyoming_probe_surfaces_adapter_error() {
        let mut input = &b"{\"type\":\"error\",\"data\":{\"text\":\"login required\"}}\n"[..];
        let err = describe_asr(
            &mut BufReader::new(&mut input),
            &mut tokio::io::sink(),
            "Stdio",
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), "login required");
    }

    #[tokio::test]
    async fn missing_local_bridge_reports_endpoint_before_audio_overflows() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let url = Url::parse(&format!("ws://{addr}/stream")).unwrap();
        let req = url.as_str().into_client_request().unwrap();
        let budget = Duration::from_millis(20 * crate::AUDIO_QUEUE_FRAMES as u64);
        let error = tokio::time::timeout(budget, connect_ws(&url, req, 10))
            .await
            .unwrap()
            .unwrap_err()
            .to_string();
        assert!(error.contains(&addr.to_string()) && error.contains("启动桥接服务"));
    }

    #[tokio::test]
    async fn wyoming_stream_stops_before_reusing_the_writer() {
        let (client, server) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(client);
        let mut reader = BufReader::new(r);
        let worker = tokio::spawn(async move {
            let mut server = BufReader::new(server);
            for text in ["first", "second"] {
                let mut line = String::new();
                tokio::io::AsyncBufReadExt::read_line(&mut server, &mut line)
                    .await
                    .unwrap();
                assert!(line.contains("audio-stop"));
                let wire = format!(
                    "{{\"type\":\"transcript-start\"}}\n{{\"type\":\"transcript-chunk\",\"data\":{{\"text\":\"incorrect\"}}}}\n{{\"type\":\"transcript-chunk\",\"data\":{{\"text\":\"corrected\"}}}}\n{{\"type\":\"transcript\",\"data\":{{\"text\":\"{text}\"}}}}\n{{\"type\":\"transcript-stop\"}}\n"
                );
                server.get_mut().write_all(wire.as_bytes()).await.unwrap();
            }
        });
        let mut w = Some(w);
        for expected in ["first", "second"] {
            let (tx, rx, _) = crate::audio_channel();
            drop(tx);
            let partials = Arc::new(Mutex::new(Vec::new()));
            let seen = partials.clone();
            let (result, writer, clean) = run_wyoming_io(
                &mut reader,
                w.take().unwrap(),
                rx,
                Box::new(move |text| seen.lock().unwrap().push(text.to_owned())),
                40,
                true,
            )
            .await;
            assert_eq!(result.unwrap(), expected);
            assert_eq!(*partials.lock().unwrap(), ["incorrect", "corrected"]);
            assert!(clean);
            w = writer;
        }
        worker.await.unwrap();
    }
    #[tokio::test]
    async fn ws_failed_audio_tail_and_end_are_errors() {
        for (samples, end, reason) in [
            (320, None, "音频"),
            (1, None, "尾帧"),
            (0, Some("end".to_string()), "结束消息"),
        ] {
            let (tx, rx) = tokio::sync::mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
            if samples != 0 {
                tx.try_send(Arc::from(vec![0i16; samples])).unwrap();
            }
            drop(tx);
            let sink = futures_util::sink::unfold((), |(), _: Message| {
                std::future::ready(Err::<(), _>("disconnected"))
            });
            let err = send_ws_audio(Box::pin(sink), PcmChunks::new(rx, 20), None, end)
                .await
                .unwrap_err();
            assert!(err.to_string().contains(reason));
        }
    }
    #[tokio::test]
    async fn wyoming_write_failure_interrupts_a_pending_read() {
        let (cw, sw) = tokio::io::duplex(4);
        drop(sw);
        let (cr, _sr) = tokio::io::duplex(4);
        let mut r = BufReader::new(cr);
        let (tx, rx) = tokio::sync::mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
        drop(tx);
        let (res, writer, clean) = tokio::time::timeout(
            Duration::from_secs(2),
            run_wyoming_io(&mut r, cw, rx, Box::new(|_| {}), 20, true),
        )
        .await
        .unwrap();
        assert!(res.unwrap_err().to_string().contains("结束消息"));
        assert!(!clean && writer.is_none());
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn blank_value_keeps_manifest_default() {
        let plugin = crate::plugin::builtin_plugins().remove(1);
        let default = plugin.manifest.default_config();
        let engine = PluginEngine::new(plugin, BTreeMap::from([("baseUrl".into(), "  ".into())]));
        assert_eq!(engine.config["baseUrl"], default["baseUrl"]);
    }
}
