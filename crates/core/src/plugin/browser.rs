//! A single, explicitly paired browser tab. No always-on HTTP server, microphone
//! permissions or persistent pairing credentials. Only a selected channel gets frames.
use crate::{Audio, Partial, ws::AbortOnDrop};
use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    time::{Instant, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
        protocol::WebSocketConfig,
    },
};
use uuid::Uuid;

type Socket = WebSocketStream<TcpStream>;
type Reply = oneshot::Sender<Result<String>>;
pub(super) struct Options {
    language: String,
    local_only: bool,
}
impl super::PluginEngine {
    pub(super) fn browser_options(&self, language: &str) -> Options {
        Options {
            language: super::template::interpolate(language, &self.config, ""),
            local_only: self.config.get("localOnly").is_some_and(|v| v == "true"),
        }
    }
}
enum Job {
    Probe(Options, Reply),
    Dictate {
        audio: Audio,
        partial: Partial,
        options: Options,
        reply: Reply,
    },
}
struct Tab {
    active: Arc<AtomicBool>,
    jobs: mpsc::Sender<Job>,
    _task: AbortOnDrop<()>,
}
static TAB: Mutex<Option<Tab>> = Mutex::new(None);

pub fn connected() -> bool {
    current().is_some()
}

fn current() -> Option<mpsc::Sender<Job>> {
    let guard = TAB.lock().unwrap_or_else(|e| e.into_inner());
    let tab = guard.as_ref()?;
    (tab.active.load(Ordering::Acquire) && !tab.jobs.is_closed()).then(|| tab.jobs.clone())
}

pub fn disconnect() {
    TAB.lock().unwrap_or_else(|e| e.into_inner()).take();
}

/// The caller opens this URL only after a user gesture. A new attempt invalidates
/// the previous URL and drops the previous tab, including any outstanding job.
pub fn pair(changed: impl Fn() + Send + Sync + 'static) -> Result<String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let listener = TcpListener::from_std(listener)?;
    let origin = format!("http://{}", listener.local_addr()?);
    let token = Uuid::new_v4().simple().to_string();
    let url = format!("{origin}/#{token}");
    let (jobs, mut rx) = mpsc::channel(1);
    let active = Arc::new(AtomicBool::new(false));
    let ready = active.clone();
    let task = tokio::spawn(async move {
        if let Ok(Ok(mut socket)) = timeout(
            Duration::from_secs(120),
            accept_tab(listener, &origin, &token),
        )
        .await
        {
            ready.store(true, Ordering::Release);
            changed();
            loop {
                tokio::select! {
                    msg=socket.next()=>if !matches!(msg,Some(Ok(Message::Pong(_) | Message::Ping(_) | Message::Text(_)))){break;},
                    job=rx.recv()=>match job{
                        None=>break,
                        Some(Job::Probe(options,reply))=>{
                            if reply.is_closed(){continue;}
                            let outcome=check(&mut socket,&options).await;
                            let broken=matches!(outcome,Err(CheckError::Disconnected(_)));
                            let _=reply.send(outcome.map_err(CheckError::into_error));
                            if broken {break;}
                        }
                        Some(Job::Dictate{audio,partial,options,mut reply})=>{
                            if reply.is_closed(){continue;}
                            let (result, mut broken)=tokio::select!{
                                biased;
                                _=reply.closed()=>(Err(anyhow!("本次听写已取消")),false),
                                r=dictate(&mut socket,audio,partial,options)=>r,
                            };
                            if !broken
                                && result.is_err()
                                && send(&mut socket,Message::Text(r#"{"type":"abort"}"#.into())).await.is_err()
                            {
                                broken = true;
                            }
                            let _=reply.send(result);
                            if broken {break;}
                        }
                    }
                }
            }
        }
        ready.store(false, Ordering::Release);
        changed();
    });
    *TAB.lock().unwrap_or_else(|e| e.into_inner()) = Some(Tab {
        active,
        jobs,
        _task: AbortOnDrop::new(task),
    });
    Ok(url)
}

async fn accept_tab(listener: TcpListener, origin: &str, token: &str) -> Result<Socket> {
    // Browsers may open speculative connections or request a favicon first.
    let mut pending = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            stream=listener.accept(), if pending.len()<8=>{
                let (socket,_)=stream?;
                let origin=origin.to_owned();
                let path=format!("/pair/{token}");
                pending.spawn(async move{
                    timeout(Duration::from_secs(5),handshake(socket,&origin,&path)).await.ok()?.ok()
                });
            }
            result=pending.join_next(), if !pending.is_empty()=>{
                if let Some(Ok(Some(socket)))=result{return Ok(socket);}
            }
        }
    }
}

async fn handshake(mut sock: TcpStream, origin: &str, path: &str) -> Result<Socket> {
    sock.set_nodelay(true)?;
    let mut prefix = [0; 6];
    let mut prev_len = 0;
    let mut stalled = 0u8;
    loop {
        let n = sock.peek(&mut prefix).await?;
        if n == 0 {
            bail!("空连接");
        }
        if n >= prefix.len() {
            break;
        }
        if n == prev_len {
            stalled += 1;
            if stalled >= 20 {
                bail!("连接头不完整");
            }
        } else {
            prev_len = n;
            stalled = 0;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if &prefix == b"GET / " {
        let mut request = Vec::with_capacity(1024);
        let mut bytes = [0; 1024];
        while !request.ends_with(b"\r\n\r\n") && request.len() < 16384 {
            let n = sock.read(&mut bytes).await?;
            if n == 0 {
                bail!("连接已关闭");
            }
            request.extend_from_slice(&bytes[..n]);
        }
        let page = include_str!("browser.html");
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nPermissions-Policy: microphone=()\r\nContent-Security-Policy: default-src 'none'; frame-ancestors 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src ws://{}\r\nConnection: close\r\n\r\n",
            page.len(),
            sock.local_addr()?
        );
        sock.write_all(head.as_bytes()).await?;
        sock.write_all(page.as_bytes()).await?;
        sock.shutdown().await?;
        bail!("已发送配对页面");
    }
    #[allow(clippy::result_large_err)]
    let verify = |req: &Request, res: Response| -> std::result::Result<Response, ErrorResponse> {
        if req.uri().path() == path
            && req.headers().get("origin").and_then(|v| v.to_str().ok()) == Some(origin)
        {
            Ok(res)
        } else {
            Err(Response::builder().status(403).body(None).unwrap())
        }
    };
    let config = WebSocketConfig {
        max_message_size: Some(256 * 1024),
        max_frame_size: Some(256 * 1024),
        ..Default::default()
    };
    let mut ws = accept_hdr_async_with_config(sock, verify, Some(config)).await?;
    if ws.next().await.transpose()? != Some(Message::Text("ready".into())) {
        bail!("浏览器未就绪");
    }
    Ok(ws)
}

async fn submit(job: impl FnOnce(Reply) -> Job) -> Result<String> {
    let (reply, rx) = oneshot::channel();
    current()
        .context("请先在插件配置中连接浏览器")?
        .try_send(job(reply))
        .map_err(|_| anyhow!("浏览器正在听写或已断开"))?;
    rx.await.context("浏览器连接已断开")?
}
pub(super) async fn probe(options: Options) -> Result<String> {
    timeout(
        Duration::from_secs(4),
        submit(|reply| Job::Probe(options, reply)),
    )
    .await
    .context("等待浏览器超时")?
}
pub(super) async fn run(audio: Audio, partial: Partial, options: Options) -> Result<String> {
    submit(|reply| Job::Dictate {
        audio,
        partial,
        options,
        reply,
    })
    .await
}

enum CheckError {
    /// 浏览器仍在线，只是请求的离线语音包尚未就绪（保留配对连接以便用户直接点击下载）
    LocalUnavailable(String),
    /// WebSocket 断连、协议错误或超时，必须立即断开配对状态
    Disconnected(anyhow::Error),
}

impl CheckError {
    fn into_error(self) -> anyhow::Error {
        match self {
            Self::LocalUnavailable(msg) => anyhow!(msg),
            Self::Disconnected(err) => err,
        }
    }
}

async fn check(ws: &mut Socket, options: &Options) -> std::result::Result<String, CheckError> {
    match timeout(Duration::from_secs(3), ping(ws, options)).await {
        Ok(res) => res,
        Err(_) => Err(CheckError::Disconnected(anyhow!("浏览器未响应"))),
    }
}

async fn ping(ws: &mut Socket, options: &Options) -> std::result::Result<String, CheckError> {
    let id = Uuid::new_v4().simple().to_string();
    let msg = if options.local_only {
        json!({"type":"checkLocal","id":id,"language":options.language})
    } else {
        json!({"type":"ping"})
    };
    send(ws, Message::Text(msg.to_string()))
        .await
        .map_err(CheckError::Disconnected)?;
    while let Some(m) = ws.next().await {
        match m.map_err(|e| CheckError::Disconnected(e.into()))? {
            Message::Text(t) if t == "pong" && !options.local_only => {
                return Ok("浏览器音轨已连接，未测试转写".into());
            }
            Message::Text(t) if options.local_only => {
                let Ok(v) = serde_json::from_str::<Value>(&t) else {
                    continue;
                };
                if v["id"] != id {
                    continue;
                }
                if v["type"] == "localReady" {
                    return Ok(format!(
                        "浏览器离线包 {} 已就绪，未测试转写",
                        options.language
                    ));
                }
                return Err(CheckError::LocalUnavailable(
                    v["text"]
                        .as_str()
                        .unwrap_or("浏览器离线识别不可用")
                        .to_owned(),
                ));
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    Err(CheckError::Disconnected(anyhow!("浏览器已断开")))
}

async fn send(ws: &mut Socket, msg: Message) -> Result<()> {
    timeout(Duration::from_secs(3), ws.send(msg))
        .await
        .context("浏览器接收超时")??;
    Ok(())
}

async fn dictate(
    ws: &mut Socket,
    audio: Audio,
    partial: Partial,
    options: Options,
) -> (Result<String>, bool) {
    // Do not forward any audio until this language has an installed local pack.
    if options.local_only
        && let Err(err) = check(ws, &options).await
    {
        let broken = matches!(err, CheckError::Disconnected(_));
        return (Err(err.into_error()), broken);
    }
    (dictate_session(ws, audio, partial, options).await, false)
}

async fn dictate_session(
    ws: &mut Socket,
    mut audio: Audio,
    partial: Partial,
    options: Options,
) -> Result<String> {
    let id = Uuid::new_v4().simple().to_string();
    send(
        ws,
        Message::Text(json!({"id":id,"type":"start","language":options.language,"localOnly":options.local_only}).to_string()),
    )
    .await?;
    let mut stop = None;
    loop {
        tokio::select! {
            frame=audio.recv(),if stop.is_none()=>{
                if let Some(samples)=frame{
                    let mut pcm=Vec::with_capacity(samples.len()*2);
                    super::transports::append_i16_le(&mut pcm,&samples);
                    send(ws,Message::Binary(pcm)).await?;
                }else{
                    send(ws,Message::Text(r#"{"type":"stop"}"#.into())).await?;
                    stop=Some(Instant::now()+Duration::from_secs(15));
                }
            }
            _=tokio::time::sleep_until(stop.unwrap_or_else(Instant::now)),if stop.is_some()=>bail!("等待浏览器定稿超时"),
            msg=ws.next()=>{
                let msg=msg.context("浏览器连接已关闭")??;
                if msg.is_close(){bail!("浏览器连接已关闭");}
                let Message::Text(s)=msg else{continue};
                let v:Value=serde_json::from_str(&s)?;
                if v["id"]!=id {continue;}
                let t=v["text"].as_str().context("浏览器响应缺少文本")?;
                match v["type"].as_str(){
                    Some("partial")=>partial(&transcript(t,&options.language)),
                    Some("final") if stop.is_some()=>return Ok(transcript(t,&options.language).into_owned()),
                    Some("error")=>bail!("浏览器识别失败，{t}"),
                    _=>bail!("浏览器提前结束了识别")
                }
            }
        }
    }
}

fn transcript<'a>(text: &'a str, language: &str) -> std::borrow::Cow<'a, str> {
    let text = text.trim();
    if !language
        .split('-')
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("zh"))
        || !text.contains(char::is_whitespace)
    {
        return text.into();
    }
    fn han(c: char) -> bool {
        matches!(c, '㐀'..='䶿' | '一'..='鿿' | '豈'..='﫿' | '𠀀'..='𲎯')
    }
    let mut out = String::with_capacity(text.len());
    let mut last = None;
    let mut start = 0;
    for (i, c) in text.char_indices().filter(|(_, c)| !c.is_whitespace()) {
        if !(last.is_some_and(han) && han(c)) {
            out.push_str(&text[start..i]);
        }
        out.push(c);
        start = i + c.len_utf8();
        last = Some(c);
    }
    out.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::HeaderValue};

    #[test]
    fn chinese_token_spacing_preserves_spaces_between_english_words() {
        assert_eq!(
            transcript(" 语 音 Voice Control 測 試 ", "ZH-TW"),
            "语音 Voice Control 測試"
        );
        assert_eq!(transcript("你好　𠮷 野", "zh-CN"), "你好𠮷野");
        assert_eq!(transcript(" 漢 字 ", "ja-JP"), "漢 字");
        assert_eq!(transcript(" separate words ", "en-US"), "separate words");
    }
    #[tokio::test]
    async fn local_probe_keeps_alive_on_missing_pack_and_disconnects_on_broken_socket() {
        let (tx, mut changes) = mpsc::unbounded_channel();
        let url = pair(move || {
            let _ = tx.send(connected());
        })
        .unwrap();
        let (origin, token) = url.split_once("/#").unwrap();
        let host_port = origin.strip_prefix("http://").unwrap();

        // 1. 截断或空 TCP 探测应快速失败，不影响真正浏览器完成配对
        {
            let mut probe_sock = TcpStream::connect(host_port).await.unwrap();
            probe_sock.write_all(b"GET").await.unwrap();
            probe_sock.shutdown().await.unwrap();
        }

        let ws_url = format!("ws://{host_port}/pair/{token}");
        let mut req = ws_url.into_client_request().unwrap();
        req.headers_mut()
            .insert("Origin", HeaderValue::from_str(origin).unwrap());
        let (mut client, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        client.send(Message::Text("ready".into())).await.unwrap();
        assert_eq!(
            timeout(Duration::from_secs(2), changes.recv())
                .await
                .unwrap(),
            Some(true)
        );
        assert!(connected());

        // 2. 离线包未安装时返回明确提示，但保持浏览器连接在线以便用户在配对页点击下载
        let local_opts = Options {
            language: "zh-CN".into(),
            local_only: true,
        };
        let peer = tokio::spawn(async move {
            let Some(Ok(Message::Text(raw))) = client.next().await else {
                panic!("expected checkLocal message");
            };
            let v: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(v["type"], "checkLocal");
            client
                .send(Message::Text(
                    json!({"id": v["id"], "type": "error", "text": "请下载 zh-CN 离线包"})
                        .to_string(),
                ))
                .await
                .unwrap();
            client
        });
        let err = probe(local_opts).await.unwrap_err();
        assert!(err.to_string().contains("请下载 zh-CN 离线包"));
        let client = peer.await.unwrap();
        assert!(
            connected(),
            "local pack error must not disconnect a healthy browser tab"
        );

        // 3. 当对端实际关闭连接时，即使 local_only 为 true 也必须立即断开并通知 UI
        drop(client);
        let _ = probe(Options {
            language: "zh-CN".into(),
            local_only: true,
        })
        .await;
        assert_eq!(
            timeout(Duration::from_secs(2), changes.recv())
                .await
                .unwrap(),
            Some(false)
        );
        assert!(!connected());
        disconnect();
    }
}
