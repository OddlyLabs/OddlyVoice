use serde_json::Value;
use std::collections::BTreeMap;

/// 单遍模板插值：支持 `{{uuid}}` 和 `{{config.<key>}}`，未填写的可选 config 占位符替换为空字符串。
/// 单遍扫描确保用户配置值内若包含 `{{config.other}}` 或 `{{uuid}}` 不会被二次展开（杜绝二阶模板注入）。
pub(crate) fn interpolate(
    template: &str,
    cfg: &BTreeMap<String, String>,
    req_uuid: &str,
) -> String {
    interpolate_inner(template, cfg, req_uuid, false)
}

/// JSON 安全单遍模板插值：当占位符处于 JSON 字符串字面量引号内时自动转义控制字符与引号，
/// 防止配置值破坏 JSON 结构或注入额外字段。
pub(crate) fn interpolate_json(
    template: &str,
    cfg: &BTreeMap<String, String>,
    req_uuid: &str,
) -> String {
    interpolate_inner(template, cfg, req_uuid, true)
}

fn push_json_escaped(out: &mut String, s: &str) {
    if let Ok(quoted) = serde_json::to_string(s)
        && quoted.len() >= 2
    {
        out.push_str(&quoted[1..quoted.len() - 1]);
    } else {
        out.push_str(s);
    }
}

fn interpolate_inner(
    template: &str,
    cfg: &BTreeMap<String, String>,
    req_uuid: &str,
    json_aware: bool,
) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    let mut in_json_string = false;
    let mut escaped = false;

    let track_json_state = |chunk: &str, in_str: &mut bool, esc: &mut bool| {
        if !json_aware {
            return;
        }
        for b in chunk.bytes() {
            if *esc {
                *esc = false;
                continue;
            }
            match b {
                b'\\' if *in_str => *esc = true,
                b'"' => *in_str = !*in_str,
                _ => {}
            }
        }
    };

    while let Some(start) = rest.find("{{") {
        let prefix = &rest[..start];
        out.push_str(prefix);
        track_json_state(prefix, &mut in_json_string, &mut escaped);

        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let token = &after_open[..end];
        if token == "uuid" {
            if json_aware && in_json_string {
                push_json_escaped(&mut out, req_uuid);
            } else {
                out.push_str(req_uuid);
            }
        } else if let Some(key) = token.strip_prefix("config.") {
            if let Some(val) = cfg.get(key) {
                if json_aware && in_json_string {
                    push_json_escaped(&mut out, val);
                } else {
                    out.push_str(val);
                }
            }
        } else {
            // 保留未知占位符（例如 audioTemplate 中的 {{audio}}）
            let raw_tag = &rest[start..start + 2 + end + 2];
            out.push_str(raw_tag);
            track_json_state(raw_tag, &mut in_json_string, &mut escaped);
        }
        rest = &after_open[end + 2..];
    }
    out.push_str(rest);
    out
}

/// 极简 JSON 路径提取（支持 `text`、`results.0.transcript`、`$.data.text`）
pub fn extract_json_string(val: &Value, path: &str) -> Option<String> {
    let cur = json_at(val, path)?;
    match cur {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub(super) fn json_at<'a>(val: &'a Value, path: &str) -> Option<&'a Value> {
    path_segments(path).try_fold(val, child_at)
}

fn path_segments(path: &str) -> impl Iterator<Item = &str> + Clone {
    path.trim()
        .trim_start_matches("$.")
        .trim_start_matches('$')
        .split('.')
        .filter(|segment| !segment.is_empty())
}

fn child_at<'a>(val: &'a Value, key: &str) -> Option<&'a Value> {
    if val.is_array() {
        val.get(key.parse::<usize>().ok()?)
    } else {
        val.get(key)
    }
}

/// A wildcard selects array elements in wire order. Only string leaves are
/// transcripts. Ignore absent leaves, but distinguish an empty string from a bad path.
pub(super) fn collect_json_text(value: &Value, path: &str) -> Option<String> {
    fn visit<'a>(value: &'a Value, path: &[&str], out: &mut Vec<&'a str>) {
        match path.split_first() {
            Some((&"*", tail)) => {
                if let Some(items) = value.as_array() {
                    for item in items {
                        visit(item, tail, out);
                    }
                }
            }
            Some((key, tail)) => {
                if let Some(next) = child_at(value, key) {
                    visit(next, tail, out);
                }
            }
            None => out.extend(value.as_str().map(str::trim)),
        }
    }
    let segments: Vec<_> = path_segments(path).collect();
    let mut leaves = Vec::new();
    visit(value, &segments, &mut leaves);
    if leaves.is_empty() {
        return None;
    }
    leaves.retain(|s| !s.is_empty());
    Some(leaves.join(" "))
}

/// Compile the audio slot once, before streaming. Configuration values are never
/// rescanned for audio placeholders and each frame needs only its final allocation.
#[derive(Debug)]
pub(super) struct AudioTemplate {
    prefix: String,
    suffix: String,
}
impl AudioTemplate {
    pub fn compile(
        tpl: &str,
        cfg: &BTreeMap<String, String>,
        req_id: &str,
    ) -> anyhow::Result<Self> {
        let (before, after) = tpl
            .split_once("{{audio}}")
            .ok_or_else(|| anyhow::anyhow!("缺少音频占位符"))?;
        if after.contains("{{audio}}") {
            anyhow::bail!("音频占位符只能出现一次");
        }
        let marker = uuid::Uuid::new_v4().simple().to_string();
        let rendered = interpolate_json(&format!("{before}{marker}{after}"), cfg, req_id);
        let json: Value = serde_json::from_str(&rendered).map_err(|_| {
            anyhow::anyhow!("audioTemplate 必须是有效 JSON，音频占位符需放在引号内")
        })?;
        if !json.is_object() {
            anyhow::bail!("audioTemplate 必须为 JSON 对象");
        }
        let (prefix, suffix) = rendered
            .split_once(&marker)
            .ok_or_else(|| anyhow::anyhow!("无效的音频模板"))?;
        Ok(Self {
            prefix: prefix.into(),
            suffix: suffix.into(),
        })
    }
    pub fn encode(&self, audio: &[u8]) -> String {
        use base64::Engine;
        let mut s = String::with_capacity(
            self.prefix.len() + self.suffix.len() + audio.len().div_ceil(3) * 4,
        );
        s.push_str(&self.prefix);
        base64::engine::general_purpose::STANDARD.encode_string(audio, &mut s);
        s.push_str(&self.suffix);
        s
    }
}

pub(super) const WAV_HEADER_BYTES: usize = 44;

/// 零逐样本 I/O 开销的 16kHz Mono PCM16 WAV 封装
pub fn encode_wav_16k_mono(samples: &[i16]) -> Vec<u8> {
    let mut wav = WavBuffer::new(samples.len());
    wav.push(samples);
    wav.finish()
}

/// 直接将各帧追加到最终的 WAV 缓冲区，停录时只回填长度。
pub(super) struct WavBuffer(Vec<u8>);

impl WavBuffer {
    pub(super) fn new(samples: usize) -> Self {
        let mut out = Vec::with_capacity(WAV_HEADER_BYTES + samples * 2);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&16_000u32.to_le_bytes()); // sample rate
        out.extend_from_slice(&32_000u32.to_le_bytes()); // byte rate = 16000 * 1 * 2
        out.extend_from_slice(&2u16.to_le_bytes()); // block align
        out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        out.extend_from_slice(b"data");
        out.extend_from_slice(&0u32.to_le_bytes());
        Self(out)
    }

    pub(super) fn push(&mut self, samples: &[i16]) {
        self.0.reserve(samples.len() * 2);
        for &s in samples {
            self.0.extend_from_slice(&s.to_le_bytes());
        }
    }

    pub(super) fn finish(mut self) -> Vec<u8> {
        let data_bytes = (self.0.len() - WAV_HEADER_BYTES).min(u32::MAX as usize) as u32;
        self.0[4..8].copy_from_slice(&36u32.saturating_add(data_bytes).to_le_bytes());
        self.0[40..44].copy_from_slice(&data_bytes.to_le_bytes());
        self.0
    }
}
