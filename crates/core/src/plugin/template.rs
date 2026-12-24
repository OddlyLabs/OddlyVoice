use serde_json::Value;
use std::collections::BTreeMap;

/// 单遍模板插值：支持 `{{uuid}}` 和 `{{config.<key>}}`，未填写的可选 config 占位符替换为空字符串。
/// 单遍扫描确保用户配置值内若包含 `{{config.other}}` 或 `{{uuid}}` 不会被二次展开（杜绝二阶模板注入）。
pub(crate) fn interpolate(template: &str, cfg: &BTreeMap<String, String>, req_uuid: &str) -> String {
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
    let trimmed = path.trim().trim_start_matches("$.").trim_start_matches('$');
    if trimmed.is_empty() {
        return val.as_str().map(String::from);
    }
    let mut cur = val;
    for seg in trimmed.split('.') {
        if seg.is_empty() {
            continue;
        }
        cur = if let Ok(idx) = seg.parse::<usize>() {
            cur.get(idx)?
        } else {
            cur.get(seg)?
        };
    }
    match cur {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "true".into() } else { "false".into() }),
        _ => None,
    }
}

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
        let mut out = Vec::with_capacity(44 + samples * 2);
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
        let data_bytes = (self.0.len() - 44).min(u32::MAX as usize) as u32;
        self.0[4..8].copy_from_slice(&36u32.saturating_add(data_bytes).to_le_bytes());
        self.0[40..44].copy_from_slice(&data_bytes.to_le_bytes());
        self.0
    }
}
