//! One endpoint, authentication and response policy for all batch transports.
use super::{
    HttpBody, PluginAudio, PluginEngine, TransportSpec, endpoint,
    pool::scoped_http_client,
    template::{AudioTemplate, WAV_HEADER_BYTES, interpolate, json_at},
};
use crate::util::read_response_bounded;
use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use reqwest::{
    Method, RequestBuilder,
    header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
    multipart::{Form, Part},
};
use serde_json::Value;
use std::time::Duration;

const MAX_HTTP_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
// A conservative byte budget leaves room below Whisper's prompt token limit.
const GROQ_PROMPT_BYTES: usize = 180;
const GROQ_MAX_TERMS: usize = 12;

impl PluginEngine {
    fn http_url(&self, url: &str, req_id: &str) -> Result<url::Url> {
        let resolved = interpolate(url, &self.config, req_id);
        endpoint::http(&resolved, &self.plugin.manifest.permissions.domains)
    }

    fn http_request(
        &self,
        method: Method,
        req_id: &str,
        follow_redirects: bool,
    ) -> Result<RequestBuilder> {
        let (url, headers, api_key, content_type) = match &self.plugin.manifest.transport {
            TransportSpec::OpenAiHttp {
                url,
                headers,
                api_key,
                ..
            } => (url, headers, api_key.as_str(), None),
            TransportSpec::HttpAudio {
                url, headers, body, ..
            } => (
                url,
                headers,
                "",
                match body {
                    HttpBody::Wav => Some("audio/wav"),
                    HttpBody::Pcm16 => Some("application/octet-stream"),
                    HttpBody::JsonBase64 { .. } => Some("application/json"),
                    HttpBody::Multipart { .. } => None,
                },
            ),
            _ => unreachable!(),
        };
        let parsed = self.http_url(url, req_id)?;
        let domains = &self.plugin.manifest.permissions.domains;
        let is_post = method == Method::POST;
        let req = scoped_http_client(domains, follow_redirects)?.request(method, parsed);
        let mut configured = HeaderMap::new();
        for (k, v) in headers {
            let val = interpolate(v, &self.config, req_id);
            if !val.is_empty() {
                let name = HeaderName::from_bytes(k.as_bytes()).context("HTTP 请求头名称无效")?;
                if name == CONTENT_TYPE && content_type.is_none() {
                    // reqwest supplies the boundary that matches the serialized body.
                    continue;
                }
                let value = HeaderValue::from_str(&val).context("HTTP 请求头值无效")?;
                configured.insert(name, value);
            }
        }
        if let Some(default) = content_type.filter(|_| is_post)
            && !configured.contains_key(CONTENT_TYPE)
        {
            configured.insert(CONTENT_TYPE, HeaderValue::from_static(default));
        }
        use reqwest::header::AUTHORIZATION;
        if let Some(auth) = configured.get_mut(AUTHORIZATION) {
            auth.set_sensitive(true);
        } else {
            let key = interpolate(api_key, &self.config, req_id);
            if !key.trim().is_empty() {
                let mut auth = HeaderValue::from_str(&format!("Bearer {}", key.trim()))
                    .context("HTTP 认证字段无效")?;
                auth.set_sensitive(true);
                configured.insert(AUTHORIZATION, auth);
            }
        }
        Ok(req.headers(configured))
    }

    pub(super) async fn probe_http(&self, req_id: &str) -> Result<String> {
        let response = self
            .http_request(Method::HEAD, req_id, true)?
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| anyhow!("连接语音接口失败：{}", e.without_url()))?;
        let status = response.status();
        match status.as_u16() {
            401 | 403 => bail!("HTTP {status}，请检查密钥和访问权限"),
            // whisper.cpp registers /inference for POST only and answers HEAD with 404.
            404 if self.plugin.manifest.id == "local-whisper" => {
                Ok("HTTP 404 · 本机服务可达，HEAD 无法确认转写路径。请核对路径并试录。".into())
            }
            405 | 501 => Ok(format!(
                "HTTP {} · 不支持 HEAD，仅确认网络可达",
                status.as_u16()
            )),
            429 => bail!("HTTP 429，服务限流或额度不足"),
            _ if status.is_success() => {
                Ok(format!("HTTP {} · 接口可达，未测试转写", status.as_u16()))
            }
            _ => bail!("语音接口检测失败（HTTP {status}）"),
        }
    }

    pub(super) async fn run_http(&self, audio: PluginAudio, hints: &[String]) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let resolve = |s: &str| interpolate(s, &self.config, &id);
        let personalized = match &self.plugin.manifest.transport {
            TransportSpec::OpenAiHttp {
                url, model, prompt, ..
            } if !hints.is_empty()
                && self.plugin.manifest.id == "groq-whisper"
                && groq_whisper_target(&self.http_url(url, &id)?, &resolve(model)) =>
            {
                groq_prompt(&resolve(prompt), hints)
            }
            _ => None,
        };
        let req = self
            .http_request(Method::POST, &id, personalized.is_none())?
            .timeout(Duration::from_secs(30));
        let Some(wav) = audio.wav().await.map_err(|e| anyhow!(e))? else {
            return Ok(String::new());
        };
        let (request, text_path, error_path) = match &self.plugin.manifest.transport {
            TransportSpec::OpenAiHttp {
                model,
                language,
                prompt,
                text_path,
                ..
            } => {
                let mut form = wav_form("file", wav)?.text("response_format", "json");
                for (name, value) in [
                    ("model", resolve(model)),
                    ("language", resolve(language)),
                    ("prompt", personalized.unwrap_or_else(|| resolve(prompt))),
                ] {
                    if !value.trim().is_empty() {
                        form = form.text(name, value);
                    }
                }
                (req.multipart(form), text_path, "")
            }
            TransportSpec::HttpAudio {
                body,
                text_path,
                error_path,
                ..
            } => {
                let req = match body {
                    HttpBody::Wav => req.body(wav),
                    HttpBody::Pcm16 => req.body(wav.slice(WAV_HEADER_BYTES..)),
                    HttpBody::JsonBase64 {
                        audio_template,
                        raw_pcm,
                    } => {
                        let template = AudioTemplate::compile(audio_template, &self.config, &id)?;
                        let bytes = if *raw_pcm {
                            &wav[WAV_HEADER_BYTES..]
                        } else {
                            &wav
                        };
                        req.body(template.encode(bytes))
                    }
                    HttpBody::Multipart {
                        audio_field,
                        fields,
                    } => {
                        let mut form = wav_form(audio_field, wav)?;
                        for (k, v) in fields {
                            form = form.text(k.clone(), resolve(v));
                        }
                        req.multipart(form)
                    }
                };
                (req, text_path, error_path.as_str())
            }
            _ => unreachable!(),
        };
        let resp = request
            .send()
            .await
            .map_err(|e| anyhow!("请求语音转写接口失败：{}", e.without_url()))?;
        let status = resp.status();
        if !status.is_success() {
            let hint = match status.as_u16() {
                401 | 403 => "请检查密钥和模型访问权限",
                404 => "请核对完整转写地址和模型名称",
                413 => "音频过长，请分段听写",
                429 => "服务限流或额度不足",
                _ => "转写失败，请检查服务和请求参数",
            };
            bail!("HTTP {status}，{hint}");
        }
        let mime = resp
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let bytes = read_response_bounded(resp, MAX_HTTP_RESPONSE_BYTES).await?;
        parse_transcript(&bytes, &mime, text_path, error_path)
    }
}

fn groq_whisper_target(url: &url::Url, model: &str) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("api.groq.com")
        && url.port_or_known_default() == Some(443)
        && url.path() == "/openai/v1/audio/transcriptions"
        && url.query().is_none()
        && matches!(model, "whisper-large-v3" | "whisper-large-v3-turbo")
}

fn groq_prompt(base: &str, hints: &[String]) -> Option<String> {
    let mut prompt = base.trim().to_owned();
    let mut added = 0;
    for hint in hints.iter().map(|s| s.trim()) {
        if hint.is_empty() || hint.contains(|c: char| c.is_control()) {
            continue;
        }
        let separator = if prompt.is_empty() { "" } else { ", " };
        if prompt.len() + separator.len() + hint.len() > GROQ_PROMPT_BYTES {
            continue;
        }
        prompt.push_str(separator);
        prompt.push_str(hint);
        added += 1;
        if added == GROQ_MAX_TERMS {
            break;
        }
    }
    (added > 0).then_some(prompt)
}

fn wav_form(field: &str, wav: Bytes) -> Result<Form> {
    let len = wav.len() as u64;
    let part = Part::stream_with_length(wav, len)
        .file_name("audio.wav")
        .mime_str("audio/wav")?;
    Ok(Form::new().part(field.to_owned(), part))
}

fn parse_transcript(bytes: &[u8], mime: &str, text_path: &str, error_path: &str) -> Result<String> {
    let body = std::str::from_utf8(bytes)
        .context("转写结果不是 UTF-8")?
        .trim_start_matches('\u{feff}')
        .trim();
    if body.is_empty() || mime.contains("html") || body.starts_with('<') {
        bail!("转写接口返回空响应或网页，请检查接口地址");
    }
    if !mime.contains("json") && !body.starts_with(['{', '[']) {
        if mime.is_empty() || mime.starts_with("text/plain") {
            return Ok(body.into());
        }
        bail!("转写接口返回不支持的内容类型");
    }
    let v: Value = serde_json::from_str(body).context("转写接口返回了无效 JSON")?;
    for path in [error_path, "error.message", "error"]
        .into_iter()
        .filter(|s| !s.is_empty())
    {
        if let Some(error) = json_at(&v, path)
            && !error.is_null()
            && error != false
            && error != ""
            && error != 0
        {
            let detail = error
                .as_str()
                .unwrap_or("服务返回错误")
                .chars()
                .take(180)
                .collect::<String>();
            bail!("转写失败，{detail}");
        }
    }
    super::template::collect_json_text(&v, text_path)
        .with_context(|| format!("响应中缺少文本字段「{text_path}」"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_prompts_require_the_official_groq_endpoint_and_supported_models() {
        let official = "https://api.groq.com/openai/v1/audio/transcriptions";
        assert!(groq_whisper_target(
            &url::Url::parse(official).unwrap(),
            "whisper-large-v3-turbo"
        ));
        assert!(!groq_whisper_target(
            &url::Url::parse(official).unwrap(),
            "other-model"
        ));
        for url in [
            "https://api.groq.com.example.org/openai/v1/audio/transcriptions",
            "https://api.groq.com:8443/openai/v1/audio/transcriptions",
            "http://api.groq.com/openai/v1/audio/transcriptions",
            "https://api.groq.com/openai/v1/audio/translations",
            "https://api.groq.com/openai/v1/audio/transcriptions?forward=1",
        ] {
            assert!(!groq_whisper_target(
                &url::Url::parse(url).unwrap(),
                "whisper-large-v3"
            ));
        }
    }

    #[test]
    fn personal_prompt_preserves_configured_text_and_bounds_match_whole_terms() {
        let hints = ["OddlyVoice".into(), "星桥服务".into()];
        assert_eq!(groq_prompt("", &[]), None);
        assert_eq!(
            groq_prompt("  简体中文  ", &hints).as_deref(),
            Some("简体中文, OddlyVoice, 星桥服务")
        );
        let base = "字".repeat(56);
        assert_eq!(
            groq_prompt(&base, &hints),
            Some(format!("{base}, OddlyVoice"))
        );
        assert_eq!(groq_prompt(&"字".repeat(60), &hints), None);
        let hints = (0..30).map(|i| format!("Term{i}")).collect::<Vec<_>>();
        let prompt = groq_prompt("", &hints).unwrap();
        assert_eq!(prompt.split(", ").count(), GROQ_MAX_TERMS);
        assert!(prompt.len() <= GROQ_PROMPT_BYTES);
    }
}
