//! 纯本地多路 ASR 候选优选与共识评估引擎（零外部依赖）：
//! - 文本规范化（全角→半角、去空白/标点、大小写归一化）
//! - 复读幻觉检测（Whisper 循环复读）与孤立超长异常检测
//! - 防 VAD 提前截断保护（基于可信最大长度，不被幻觉超长文本污染）
//! - 语义去重聚类与组内代表优选（标点自然度 + 英文大小写/缩写保留 + 历史采纳平滑先验）
//! - Minimum Bayes Risk (MBR) 加权跨引擎一致性打分与高共识快速直出通道
use std::collections::HashMap;

const MAX_SIM_CHARS: usize = 800;

/// 单条候选转写输入
#[derive(Clone, Debug)]
pub struct Candidate {
    pub id: String,
    pub name: String,
    pub text: String,
    pub ms: Option<u64>,
    /// 该渠道的历史用户手动采纳次数（用于温和先验与平局决胜）
    pub pick_count: u64,
}

/// 本地共识评估配置
#[derive(Clone, Debug)]
pub struct SelectorConfig {
    /// 是否允许高相似度集群直接本地拍板（跳过远程决策模型/LLM）
    pub allow_high_consensus: bool,
    /// 高共识相似度阈值（0.80..=1.0）
    pub similarity_threshold: f64,
    /// 高共识所需最少一致渠道数（2..=10；还须严格过半）
    pub min_agree_channels: usize,
}

impl Default for SelectorConfig {
    fn default() -> Self {
        Self {
            allow_high_consensus: true,
            similarity_threshold: 0.92,
            min_agree_channels: 2,
        }
    }
}

/// 归一化去重后送往远程决策模型（System One / Jev）的精简候选项
#[derive(Clone, Debug, PartialEq)]
pub struct ModelCandidate {
    /// 对应输入 `candidates` 中的最佳代表下标
    pub index: usize,
    pub text: String,
    /// 归一化完全一致的渠道票数
    pub votes: usize,
    pub mbr_score: f64,
}

/// 本地评估决策结果
#[derive(Clone, Debug, PartialEq)]
pub enum LocalDecision {
    /// 无有效候选
    Empty,
    /// 仅 1 条有效候选
    Single { index: usize, note: String },
    /// 所有有效渠道归一化语义完全一致（直接采纳组内最优代表）
    ExactConsensus {
        index: usize,
        agree_count: usize,
        total: usize,
        note: String,
    },
    /// 多路高度一致且通过防截断/防复读检验（本地快速通道）
    HighConsensus {
        index: usize,
        cluster_size: usize,
        total: usize,
        agreement: f64,
        note: String,
    },
    /// 候选存在实质分歧，建议交由 System One 决策模型 / LLM 融合或人工挑选
    Ambiguous {
        /// 本地 MBR 综合得分最高的推荐下标（可用于面板默认高亮或远程失败回退）
        recommended_index: usize,
        agreement: f64,
        margin: f64,
    },
}

/// 单条候选的诊断与打分详情
#[derive(Clone, Debug)]
pub struct CandidateScore {
    pub index: usize,
    pub mbr_score: f64,
    pub support: f64,
    pub quality: f64,
    pub is_truncated: bool,
    pub is_repetition: bool,
    pub is_outlier: bool,
}

/// 完整的本地多路评估报告
#[derive(Clone, Debug)]
pub struct SelectionReport {
    pub decision: LocalDecision,
    /// 本地综合推荐的最佳原始候选下标（仅在输入非空时为 Some）
    pub recommended_index: Option<usize>,
    /// 跨渠道平均两两编辑相似度（0.0..=1.0）
    pub agreement: f64,
    /// 去重（并过滤纯复读幻觉）后的模型候选列表，避免重复项稀释概率
    pub model_candidates: Vec<ModelCandidate>,
    pub scores: Vec<CandidateScore>,
}

impl SelectionReport {
    /// 若本地已直接拍板，返回 `(原始候选下标, 原因说明)`
    pub fn direct_pick(&self) -> Option<(usize, &str)> {
        match &self.decision {
            LocalDecision::Single { index, note }
            | LocalDecision::ExactConsensus { index, note, .. }
            | LocalDecision::HighConsensus { index, note, .. } => Some((*index, note.as_str())),
            LocalDecision::Empty | LocalDecision::Ambiguous { .. } => None,
        }
    }
}

/// 将全角 ASCII 转为半角，保留其他 Unicode 字符
fn fold_fullwidth(c: char) -> char {
    match c as u32 {
        0x3000 => ' ',
        0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    }
}

fn is_ignorable_punct(c: char) -> bool {
    matches!(
        c,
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
            | '•'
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
            | '<'
            | '>'
            | '-'
            | '_'
            | '/'
            | '\\'
            | '|'
            | '~'
            | '`'
    )
}

/// 归一化字符序列：全角→半角、去空白与标点、统一小写
pub fn normalize_text(s: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(s.chars().count());
    for c in s.chars().map(fold_fullwidth) {
        // 基本汉字区没有大小写、空白或需过滤的标点。其它文字仍按 Unicode 规则展开。
        if ('\u{4e00}'..='\u{9fff}').contains(&c) {
            out.push(c);
        } else if !c.is_whitespace() && !is_ignorable_punct(c) {
            if c.is_ascii() {
                out.push(c.to_ascii_lowercase());
            } else {
                out.extend(c.to_lowercase());
            }
        }
    }
    out
}

/// 两端已裁去相同字符。对角线 k = x - y 上只保留 d 次编辑可达的最远 x。
/// 删除、替换、插入分别来自 k-1、k、k+1，再沿相同字符前进。首次到达终点即最短距离。
fn sparse_distance(a: &[char], b: &[char]) -> Option<usize> {
    const LIMIT: usize = 32;
    if a.len().abs_diff(b.len()) > LIMIT {
        return None;
    }
    let mut front = [0isize; 2 * LIMIT + 3];
    let target = a.len() as isize - b.len() as isize;
    for d in 1..=LIMIT as isize {
        let mut left = -1;
        for k in -d..=d {
            let j = (LIMIT as isize + 1 + k) as usize;
            let mid = if k.abs() < d { front[j] } else { -1 };
            let right = if k < d { front[j + 1] } else { -1 };
            let mut x = (left.max(mid) + 1).max(right) as usize;
            left = mid;
            let mut y = (x as isize - k) as usize;
            while x < a.len() && y < b.len() && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            if k == target && x >= a.len() {
                return Some(d as usize);
            }
            front[j] = x as isize;
        }
    }
    None
}

/// 字符级编辑距离相似度（0.0..=1.0）。裁切后最长不超过 800 字，或编辑不超过 32 次时精确。
/// 超过两项预算只返回由共同前后缀保证的下界。分母始终使用原始最大长度。
pub fn slice_similarity(ca: &[char], cb: &[char]) -> f64 {
    let max_len = ca.len().max(cb.len());
    if max_len == 0 || ca == cb {
        return 1.0;
    }
    // 去掉两端相同的部分不会改变编辑距离。保留原分母，限制剩余矩阵成本。
    let prefix = ca.iter().zip(cb).take_while(|(x, y)| x == y).count();
    let (ca, cb) = (&ca[prefix..], &cb[prefix..]);
    let suffix = ca
        .iter()
        .rev()
        .zip(cb.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (ca, cb) = (&ca[..ca.len() - suffix], &cb[..cb.len() - suffix]);
    if ca.is_empty() || cb.is_empty() {
        return (prefix + suffix) as f64 / max_len as f64;
    }
    if let Some(distance) = sparse_distance(ca, cb) {
        return 1.0 - distance as f64 / max_len as f64;
    }
    if ca.len().max(cb.len()) > MAX_SIM_CHARS {
        // 超出计算预算时给出保守下界，避免高估一致性。
        return (prefix + suffix) as f64 / max_len as f64;
    }
    1.0 - dense_distance(ca, cb) as f64 / max_len as f64
}

/// 剩余差异较大时用 Myers 位向量并行更新 64 个单元。只处理裁切后 ≤800 字的输入。
/// 正、负向量分别记录相邻行距离的 +1 和 -1。跨块传递加法进位和水平差分的移位位。
fn dense_distance(a: &[char], b: &[char]) -> usize {
    const BLOCKS: usize = MAX_SIM_CHARS.div_ceil(64);
    let (pattern, text) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let blocks = pattern.len().div_ceil(64);
    let mut masks = HashMap::with_capacity(pattern.len());
    for (i, &c) in pattern.iter().enumerate() {
        masks.entry(c).or_insert([0u64; BLOCKS])[i / 64] |= 1 << (i % 64);
    }
    let last = 1u64 << ((pattern.len() - 1) % 64);
    let mut score = pattern.len();
    let mut positive = [u64::MAX; BLOCKS];
    let mut negative = [0u64; BLOCKS];
    for c in text {
        let eq = masks.get(c).unwrap_or(&[0; BLOCKS]);
        let (mut carry, mut plus, mut minus) = (false, 1, 0);
        for i in 0..blocks {
            let (p, n) = (positive[i], negative[i]);
            let vertical = eq[i] | n;
            let (sum, overflow) = (eq[i] & p).carrying_add(p, carry);
            carry = overflow;
            let horizontal = (sum ^ p) | eq[i];
            let hp = n | !(horizontal | p);
            let hn = p & horizontal;
            if i + 1 == blocks {
                score += usize::from(hp & last != 0);
                score -= usize::from(hn & last != 0);
            }
            let shifted_p = (hp << 1) | plus;
            let shifted_n = (hn << 1) | minus;
            plus = hp >> 63;
            minus = hn >> 63;
            positive[i] = shifted_n | !(vertical | shifted_p);
            negative[i] = shifted_p & vertical;
        }
    }
    score
}

/// 归一化编辑距离相似度（0.0..=1.0）
pub fn text_similarity(a: &str, b: &str) -> f64 {
    let ca = normalize_text(a);
    let cb = normalize_text(b);
    slice_similarity(&ca, &cb)
}

/// 检测 Whisper 等引擎常见的循环复读幻觉，返回 `(是否判定为复读, 惩罚系数 0.25..=1.0)`
pub fn detect_repetition(norm: &[char]) -> (bool, f64) {
    let len = norm.len();
    if len < 10 {
        return (false, 1.0);
    }

    // 1. 连续单字符刷屏（排除纯数字 0-9，避免误伤大数字如 1000000）
    let mut max_char_run = 1usize;
    let mut cur_run = 1usize;
    for i in 1..len {
        if norm[i] == norm[i - 1] && !norm[i].is_ascii_digit() {
            cur_run += 1;
            max_char_run = max_char_run.max(cur_run);
        } else {
            cur_run = 1;
        }
    }
    if max_char_run >= 6 && (max_char_run as f64 / len as f64) >= 0.40 {
        return (true, 0.25);
    }

    // 2. 周期 2..=12 的连续块复读（重复 >= 3 次且覆盖文本主体）
    let max_period = 12.min(len / 3);
    let mut worst_covered = 0usize;
    for p in 2..=max_period {
        // 触发惩罚至少要覆盖 45% 且重复三次。去掉最后一块，仍有连续 ≥30%
        // 的位置满足 norm[i] == norm[i+p]，必命中步长 floor(len/4) 的采样点。
        if len >= 64
            && !(0..len - p)
                .step_by(len / 4)
                .any(|i| norm[i] == norm[i + p])
        {
            continue;
        }
        let mut i = 0;
        while i + p * 3 <= len {
            // 周期成立的必要条件，先排除首字不同的绝大多数位置。
            if norm[i] != norm[i + p] || norm[i] != norm[i + p * 2] {
                i += 1;
                continue;
            }
            let pat = &norm[i..i + p];
            let mut reps = 1usize;
            while i + (reps + 1) * p <= len && &norm[i + reps * p..i + (reps + 1) * p] == pat {
                reps += 1;
            }
            if reps >= 3 {
                let covered = reps * p;
                worst_covered = worst_covered.max(covered);
                i += covered;
            } else {
                i += 1;
            }
        }
    }

    let ratio = worst_covered as f64 / len as f64;
    if worst_covered >= 9 && (ratio >= 0.55 || (worst_covered >= 12 && ratio >= 0.45)) {
        let penalty = (1.0 - ratio * 0.8).clamp(0.25, 0.55);
        return (true, penalty);
    }

    (false, 1.0)
}

/// 文本排版与表达质量微调分（仅用于同义组内代表优选和近分决胜，范围约 0.0..=1.5）
fn text_quality_score(text: &str, norm_len: usize, pick_count: u64, ms: Option<u64>) -> f64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0.0;
    }

    let mut score = 0.0f64;

    // 1. 标点自然度：较长句有适度标点优于裸奔无标点，但惩罚标点刷屏
    let mut punct_count = 0;
    let mut has_clause = false;
    let mut has_letters = false;
    for c in trimmed.chars().map(fold_fullwidth) {
        if ('\u{4e00}'..='\u{9fff}').contains(&c) {
            continue;
        }
        has_letters |= c.is_ascii_alphabetic();
        punct_count += usize::from(is_ignorable_punct(c));
        has_clause |= matches!(c, '、' | ',' | ';' | ':');
    }
    let punct_ratio = punct_count as f64 / trimmed.chars().count() as f64;
    let has_terminal = matches!(
        trimmed.chars().next_back().map(fold_fullwidth),
        Some('。' | '.' | '!' | '?')
    );

    if punct_ratio > 0.35 && punct_count >= 4 {
        score -= 0.4;
    } else if norm_len >= 6 {
        if has_terminal {
            score += 0.35;
        }
        if norm_len >= 12 && has_clause {
            score += 0.25;
        }
    } else if has_terminal {
        score += 0.12;
    }

    // 2. 专有名词 / 英文缩写大小写保留（如 PPT / GitHub / API / iOS 优于全小写 ppt / github）
    let mut ascii_words = 0usize;
    let mut styled_words = 0usize;
    let mut all_caps_long = 0usize;
    if has_letters {
        for token in trimmed.split(|c: char| !c.is_ascii_alphanumeric()) {
            let (mut upper, mut letters) = (0, 0);
            for b in token.bytes() {
                letters += usize::from(b.is_ascii_alphabetic());
                upper += usize::from(b.is_ascii_uppercase());
            }
            if letters < 2 {
                continue;
            }
            ascii_words += 1;
            if upper > 0 && (upper < letters || letters <= 5) {
                styled_words += 1;
            } else if upper == letters && letters > 6 {
                all_caps_long += 1;
            }
        }
    }
    if ascii_words > 0 {
        if styled_words > 0 {
            score += 0.30 * (styled_words as f64 / ascii_words as f64).min(1.0);
        }
        if all_caps_long > 0 && all_caps_long == ascii_words {
            score -= 0.15;
        }
    }

    // 3. 历史用户采纳偏好（对数平滑，不压过实质一致性）
    score += (0.12 * (pick_count as f64).ln_1p()).min(0.45);

    // 4. 极轻量响应速度决胜（越快微幅加分）
    if let Some(m) = ms {
        score += 0.05 / (1.0 + (m as f64) / 1000.0);
    }

    score
}

fn is_prefix_truncation(shorter: &[char], longer: &[char]) -> bool {
    if shorter.len() < 2 || longer.len() <= shorter.len() {
        return false;
    }
    if (shorter.len() as f64) >= (longer.len() as f64) * 0.85 {
        return false;
    }
    let common_prefix = shorter
        .iter()
        .zip(longer.iter())
        .take_while(|(a, b)| a == b)
        .count();
    (common_prefix as f64) >= (shorter.len() as f64) * 0.85
}

/// 评估多路 ASR 候选并生成本地优选决策 + 去重后的模型输入
pub fn evaluate(cfg: &SelectorConfig, candidates: &[Candidate]) -> SelectionReport {
    let n = candidates.len();
    if n == 0 {
        return SelectionReport {
            decision: LocalDecision::Empty,
            recommended_index: None,
            agreement: 0.0,
            model_candidates: Vec::new(),
            scores: Vec::new(),
        };
    }

    if n == 1 {
        let c = &candidates[0];
        let norm = normalize_text(&c.text);
        let (is_rep, rep_pen) = detect_repetition(&norm);
        let q = text_quality_score(&c.text, norm.len(), c.pick_count, c.ms);
        return SelectionReport {
            decision: LocalDecision::Single {
                index: 0,
                note: format!("仅 1 路有效定稿（{}），直接采用", c.name),
            },
            recommended_index: Some(0),
            agreement: 1.0,
            model_candidates: vec![ModelCandidate {
                index: 0,
                text: c.text.clone(),
                votes: 1,
                mbr_score: rep_pen,
            }],
            scores: vec![CandidateScore {
                index: 0,
                mbr_score: rep_pen,
                support: 1.0,
                quality: q,
                is_truncated: false,
                is_repetition: is_rep,
                is_outlier: false,
            }],
        };
    }

    // 1. 归一化 & 复读检测 & 基础文本质量
    let normed: Vec<Vec<char>> = candidates.iter().map(|c| normalize_text(&c.text)).collect();
    let rep_info: Vec<(bool, f64)> = normed.iter().map(|v| detect_repetition(v)).collect();
    let qualities: Vec<f64> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| text_quality_score(&c.text, normed[i].len(), c.pick_count, c.ms))
        .collect();

    // 2. 对称两两相似度矩阵与跨渠道支持度
    let mut sim = vec![0.0f64; n * n];
    let mut pair_sum = 0.0f64;
    let mut pair_cnt = 0usize;
    for i in 0..n {
        sim[i * n + i] = 1.0;
        for j in (i + 1)..n {
            let s = slice_similarity(&normed[i], &normed[j]);
            sim[i * n + j] = s;
            sim[j * n + i] = s;
            pair_sum += s;
            pair_cnt += 1;
        }
    }
    let agreement = if pair_cnt > 0 {
        pair_sum / pair_cnt as f64
    } else {
        1.0
    };
    let support: Vec<f64> = (0..n)
        .map(|i| {
            (0..n)
                .filter(|&j| j != i)
                .map(|j| sim[i * n + j])
                .fold(0.0f64, f64::max)
        })
        .collect();

    // 3. 孤立超长异常检测（避免单路幻觉超长文本破坏防截断参考长度）
    let mut sorted_lens: Vec<usize> = normed.iter().map(Vec::len).collect();
    sorted_lens.sort_unstable();
    let median_len = sorted_lens[n / 2] as f64;
    let supported_count = support.iter().filter(|&&s| s >= 0.60).count();
    let is_outlier: Vec<bool> = (0..n)
        .map(|i| {
            let len_i = normed[i].len();
            n >= 3
                && supported_count >= 2
                && len_i >= 8
                && support[i] < 0.28
                && (len_i as f64) > (median_len * 1.85).max(median_len + 8.0)
        })
        .collect();

    // 4. 可信最大长度 & 防 VAD 截断标记
    let trusted_max_len = (0..n)
        .filter(|&i| !rep_info[i].0 && !is_outlier[i])
        .map(|i| normed[i].len())
        .max()
        .unwrap_or_else(|| normed.iter().map(Vec::len).max().unwrap_or(0));

    let is_truncated: Vec<bool> = (0..n)
        .map(|i| {
            let len_i = normed[i].len();
            let short_vs_max =
                trusted_max_len > 4 && (len_i as f64) < (trusted_max_len as f64) * 0.80;
            let prefix_of_trusted = (0..n).any(|j| {
                j != i
                    && !rep_info[j].0
                    && !is_outlier[j]
                    && is_prefix_truncation(&normed[i], &normed[j])
            });
            short_vs_max || prefix_of_trusted
        })
        .collect();

    // 5. Minimum Bayes Risk (MBR) 加权期望相似度打分
    let weights: Vec<f64> = (0..n)
        .map(|i| {
            let prior = (1.0 + 0.10 * (candidates[i].pick_count as f64).ln_1p()).min(1.35);
            let reliability = if rep_info[i].0 || is_outlier[i] {
                0.20
            } else if is_truncated[i] {
                0.70
            } else {
                1.0
            };
            prior * reliability
        })
        .collect();
    let total_weight: f64 = weights.iter().sum::<f64>().max(1e-6);

    let scores: Vec<CandidateScore> = (0..n)
        .map(|i| {
            let expected_sim: f64 =
                (0..n).map(|j| weights[j] * sim[i * n + j]).sum::<f64>() / total_weight;
            let len_factor = if is_truncated[i] && trusted_max_len > 0 {
                (normed[i].len() as f64 / trusted_max_len as f64).clamp(0.45, 0.85)
            } else {
                1.0
            };
            let outlier_factor = if is_outlier[i] { 0.35 } else { 1.0 };
            let mbr_score =
                expected_sim * len_factor * rep_info[i].1 * outlier_factor + 0.03 * qualities[i];
            CandidateScore {
                index: i,
                mbr_score,
                support: support[i],
                quality: qualities[i],
                is_truncated: is_truncated[i],
                is_repetition: rep_info[i].0,
                is_outlier: is_outlier[i],
            }
        })
        .collect();

    // 按首次出现顺序存组。直接借用归一化切片，不再为每组编码、复制和重查字符串。
    let mut by_text = HashMap::new();
    let mut groups = Vec::<(usize, usize, f64)>::new(); // 代表、票数、最高分
    let mut group_of = Vec::with_capacity(n);
    for (i, text) in normed.iter().enumerate() {
        let id = *by_text.entry(text.as_slice()).or_insert_with(|| {
            groups.push((i, 0, scores[i].mbr_score));
            groups.len() - 1
        });
        group_of.push(id);
        let (rep, votes, best) = &mut groups[id];
        *votes += 1;
        *best = best.max(scores[i].mbr_score);
        if i != *rep
            && qualities[i]
                .total_cmp(&qualities[*rep])
                .then_with(|| {
                    candidates[i]
                        .text
                        .chars()
                        .count()
                        .cmp(&candidates[*rep].text.chars().count())
                })
                .is_gt()
        {
            *rep = i;
        }
    }

    // 计算全局推荐下标。先尊重归一化文本组的票数，再用 MBR 和质量挑代表，
    // 避免单条较长候选凭轻微相似度优势压过多个渠道的相同结果。
    let mut ranked_groups: Vec<usize> = (0..groups.len()).collect();
    ranked_groups.sort_by(|&ga, &gb| {
        let (ra, ma, sa) = &groups[ga];
        let (rb, mb, sb) = &groups[gb];
        let invalid = |rep: usize| rep_info[rep].0 || is_outlier[rep];
        invalid(*ra)
            .cmp(&invalid(*rb))
            .then_with(|| mb.cmp(ma))
            .then_with(|| sb.total_cmp(sa))
            .then_with(|| qualities[*rb].total_cmp(&qualities[*ra]))
            .then_with(|| ra.cmp(rb))
    });
    let recommended_index = groups[ranked_groups[0]].0;
    let margin = if ranked_groups.len() >= 2 {
        (groups[ranked_groups[0]].2 - groups[ranked_groups[1]].2).max(0.0)
    } else {
        1.0
    };

    // 构造给下游 System One 模型的去重候选列表（保留原顺序，必要时剔除纯复读幻觉）
    let clean_group_count = groups
        .iter()
        .filter(|(rep, _, _)| !rep_info[*rep].0 && !is_outlier[*rep])
        .count();
    let model_candidates: Vec<ModelCandidate> = groups
        .iter()
        .filter(|(rep, _, _)| clean_group_count < 2 || (!rep_info[*rep].0 && !is_outlier[*rep]))
        .map(|(rep, members, mbr)| ModelCandidate {
            index: *rep,
            text: candidates[*rep].text.clone(),
            votes: *members,
            mbr_score: *mbr,
        })
        .collect();

    // 7. 精确一致快速直出：所有有效渠道归一化完全一致时直接采纳最优代表
    if groups.len() == 1 {
        let rep = groups[0].0;
        let note = format!(
            "{n}/{n} 路结果完全一致，采用「{}」，已省去模型耗时",
            candidates[rep].name
        );
        return SelectionReport {
            decision: LocalDecision::ExactConsensus {
                index: rep,
                agree_count: n,
                total: n,
                note,
            },
            recommended_index: Some(rep),
            agreement: 1.0,
            model_candidates,
            scores,
        };
    }

    // 8. 高共识聚类快速直出（仅在允许跳过且存在可靠多数派时触发）
    //    关键保护：当仅 2 路候选且并非完全一致时，不存在多数派决胜，绝不靠相似度盲猜同音字！
    // 两个重复出现的结论票数相同，即使只差一个字，也不能靠相似度打破平局。
    let most_votes = groups.iter().map(|g| g.1).max().unwrap_or(0);
    let tied = most_votes >= 2 && groups.iter().filter(|g| g.1 == most_votes).count() > 1;
    if cfg.allow_high_consensus && n >= 3 && !tied {
        let min_agree = cfg.min_agree_channels.clamp(2, 10);
        let required = min_agree.max(n / 2 + 1);
        if n >= required {
            let threshold = cfg.similarity_threshold.clamp(0.80, 1.0);
            let mut best_cluster: Option<(usize, usize, f64)> = None;
            for i in 0..n {
                if is_truncated[i] || rep_info[i].0 || is_outlier[i] {
                    continue;
                }
                // 严格多数已就同一文本达成一致时，历史偏好和标点只能在该组内决胜。
                // 多数本身若被截断、复读或离群，宁可交还手选。
                let votes = groups[group_of[i]].1;
                if most_votes > n / 2 && votes != most_votes {
                    continue;
                }
                let cluster_size = sim[i * n..(i + 1) * n]
                    .iter()
                    .filter(|&&s| s >= threshold)
                    .count();
                if cluster_size < required || (votes < 2 && cluster_size < 3) {
                    continue;
                }
                let score_i = scores[i].mbr_score;
                let better = match best_cluster {
                    None => true,
                    Some((bi, bc, bs)) => {
                        cluster_size > bc
                            || (cluster_size == bc && (score_i - bs) > 1e-4)
                            || (cluster_size == bc
                                && (score_i - bs).abs() <= 1e-4
                                && qualities[i] > qualities[bi])
                    }
                };
                if better {
                    best_cluster = Some((i, cluster_size, score_i));
                }
            }

            if let Some((idx, cluster_size, _)) = best_cluster {
                // 若获胜中心所在精确同义组有更佳标点/大小写代表，选用该代表
                let chosen = groups[group_of[idx]].0;
                let note = format!(
                    "{cluster_size}/{n} 路高度一致，采用「{}」，已省去模型耗时",
                    candidates[chosen].name
                );
                return SelectionReport {
                    decision: LocalDecision::HighConsensus {
                        index: chosen,
                        cluster_size,
                        total: n,
                        agreement,
                        note,
                    },
                    recommended_index: Some(chosen),
                    agreement,
                    model_candidates,
                    scores,
                };
            }
        }
    }

    SelectionReport {
        decision: LocalDecision::Ambiguous {
            recommended_index,
            agreement,
            margin,
        },
        recommended_index: Some(recommended_index),
        agreement,
        model_candidates,
        scores,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(id: &str, name: &str, text: &str) -> Candidate {
        Candidate {
            id: id.into(),
            name: name.into(),
            text: text.into(),
            ms: Some(300),
            pick_count: 0,
        }
    }

    #[test]
    fn balanced_votes_and_majorities_are_order_independent() {
        for n in [3usize, 4, 6] {
            for mask in 1usize..(1 << n) - 1 {
                let a = "今天下午三点开会";
                let b = "明天上午九点出发";
                let rows: Vec<_> = (0..n)
                    .map(|i| {
                        cand(
                            &i.to_string(),
                            "test",
                            if mask & (1 << i) == 0 { a } else { b },
                        )
                    })
                    .collect();
                let report = evaluate(&SelectorConfig::default(), &rows);
                let votes = mask.count_ones() as usize;
                if votes * 2 == n {
                    assert!(matches!(report.decision, LocalDecision::Ambiguous { .. }));
                } else {
                    let (winner, _) = report.direct_pick().expect("strict majority");
                    assert_eq!(rows[winner].text, if votes * 2 > n { b } else { a });
                }
            }
        }
    }

    #[test]
    fn close_but_tied_texts_still_require_a_choice() {
        let rows = ["三", "四", "三", "四"].map(|hour| {
            cand(
                hour,
                "test",
                &format!("今天下午{hour}点在公司一楼会议室讨论本季度的计划"),
            )
        });
        assert!(
            evaluate(&SelectorConfig::default(), &rows)
                .direct_pick()
                .is_none()
        );
    }

    #[test]
    fn one_edit_has_no_length_cliff() {
        for n in [799, 800, 801, 1200] {
            let a = vec!['甲'; n];
            for pos in [0, n / 2, n - 1] {
                let mut b = a.clone();
                b[pos] = '乙';
                assert!((slice_similarity(&a, &b) - (1.0 - 1.0 / n as f64)).abs() < 1e-12);
            }
            assert_eq!(slice_similarity(&a, &[]), 0.0);
        }
    }

    #[test]
    fn exact_consensus_picks_best_punctuated_and_cased_representative() {
        let cands = vec![
            cand("a", "渠道A", "今天下午三点开会记得带上ppt"),
            cand("b", "渠道B", "今天下午三点开会，记得带上 PPT。"),
            cand("c", "渠道C", "今天下午三点开会，记得带上ppt"),
        ];
        let rep = evaluate(&SelectorConfig::default(), &cands);
        match rep.decision {
            LocalDecision::ExactConsensus {
                index,
                agree_count,
                total,
                ..
            } => {
                assert_eq!(index, 1, "应选用标点与大写 PPT 更佳的渠道B");
                assert_eq!((agree_count, total), (3, 3));
            }
            other => panic!("expected ExactConsensus, got {other:?}"),
        }
        assert_eq!(rep.model_candidates.len(), 1);
        assert_eq!(rep.model_candidates[0].votes, 3);
    }

    #[test]
    fn repeated_exact_consensus_is_recommended_over_single_similar_long_candidate() {
        let majority = "测试现在本地处理效果怎么样？";
        let rows = [
            cand("a", "讯飞", majority),
            cand("b", "微信", majority),
            cand("c", "千问", "测试现在本地处理效果怎么样"),
            cand("d", "百度", "Sorcerersness本地处理效果"),
            cand("e", "系统语音", "梁"),
            cand("f", "豆包", "测试一下 NAS 本地处理效果怎么样？"),
        ];
        let report = evaluate(&SelectorConfig::default(), &rows);
        assert_eq!(rows[report.recommended_index.unwrap()].text, majority);
    }

    #[test]
    fn repeated_hallucination_does_not_win_the_manual_recommendation_by_votes() {
        let repetition = "语音语音语音语音语音语音语音语音语音语音";
        let rows = [
            cand("a", "甲", repetition),
            cand("b", "乙", repetition),
            cand("c", "丙", "请检查语音设置"),
        ];
        let report = evaluate(&SelectorConfig::default(), &rows);
        assert!(report.scores[0].is_repetition && report.scores[1].is_repetition);
        assert_eq!(report.recommended_index, Some(2));
    }

    #[test]
    fn two_channels_with_single_homophone_diff_stay_ambiguous() {
        // 长句单字同音错误（开会 vs 开灰）：相似度 > 0.92，但仅 2 路无多数派，绝不能瞎猜跳过模型！
        let cands = vec![
            cand("a", "渠道A", "今天下午三点记得去会议室开会"),
            cand("b", "渠道B", "今天下午三点记得去会议室开灰"),
        ];
        let rep = evaluate(&SelectorConfig::default(), &cands);
        assert!(
            matches!(rep.decision, LocalDecision::Ambiguous { .. }),
            "2 路单字分歧应交模型裁决而非盲目跳过: {:?}",
            rep.decision
        );
        assert_eq!(rep.model_candidates.len(), 2);
    }

    #[test]
    fn three_channels_majority_resolves_homophone_and_skips_model() {
        let cands = vec![
            cand("a", "渠道A", "今天下午三点记得去会议室开会"),
            cand("b", "渠道B", "今天下午三点记得去会议室开会。"),
            cand("c", "渠道C", "今天下午三点记得去会议室开灰。"),
        ];
        let rep = evaluate(&SelectorConfig::default(), &cands);
        match rep.decision {
            LocalDecision::HighConsensus { index, .. } => {
                assert_eq!(index, 1, "应选与多数一致且带标点的渠道B");
            }
            other => panic!("expected HighConsensus, got {other:?}"),
        }
    }

    #[test]
    fn repetition_hallucination_is_penalized_and_filtered_from_model_inputs() {
        let cands = vec![
            cand("a", "渠道A", "今天天气不错"),
            cand("b", "渠道B", "今天天气真不错"),
            cand("c", "渠道C", "谢谢大家谢谢大家谢谢大家谢谢大家谢谢大家"),
        ];
        let rep = evaluate(&SelectorConfig::default(), &cands);
        assert!(rep.scores[2].is_repetition);
        assert_ne!(rep.recommended_index, Some(2));
        // 复读幻觉不应混入模型候选干扰决策
        assert_eq!(rep.model_candidates.len(), 2);
        assert!(rep.model_candidates.iter().all(|m| m.index != 2));
    }

    #[test]
    fn isolated_long_outlier_does_not_poison_truncation_guard() {
        let cands = vec![
            cand("a", "渠道A", "好的收到"),
            cand("b", "渠道B", "好的，收到。"),
            cand("c", "渠道C", "好的收到。"),
            cand(
                "d",
                "异常引擎",
                "本视频由热心网友免费提供字幕感谢大家的观看和订阅转发",
            ),
        ];
        let rep = evaluate(&SelectorConfig::default(), &cands);
        assert!(rep.scores[3].is_outlier);
        assert!(!rep.scores[0].is_truncated);
        match rep.decision {
            LocalDecision::HighConsensus {
                index,
                cluster_size,
                ..
            } => {
                assert_eq!(cluster_size, 3);
                assert_eq!(
                    index, 1,
                    "孤立超长幻觉不得阻止 3 路共识直出，且应选中标点最好的渠道B"
                );
            }
            other => panic!("expected HighConsensus, got {other:?}"),
        }
    }

    #[test]
    fn vad_truncated_prefix_is_never_chosen_as_consensus_winner() {
        let cands = vec![
            cand("a", "渠道A", "今天下午三点开会"),
            cand("b", "渠道B", "今天下午三点开会"),
            cand("c", "渠道C", "今天下午三点开会记得带上电脑和充电器"),
        ];
        let rep = evaluate(&SelectorConfig::default(), &cands);
        assert!(rep.scores[0].is_truncated);
        assert!(rep.scores[1].is_truncated);
        assert!(!rep.scores[2].is_truncated);
        assert!(
            matches!(rep.decision, LocalDecision::Ambiguous { .. }),
            "前缀截断不应压过完整长句直接跳过: {:?}",
            rep.decision
        );
    }

    #[test]
    fn deduplication_collapses_identical_candidates_for_model() {
        let cands = vec![
            cand("a", "渠道A", "部署到 GitHub 仓库。"),
            cand("b", "渠道B", "部署到github仓库"),
            cand("c", "渠道C", "部署到 GitHub 仓库"),
            cand("d", "渠道D", "部署到吉他仓库。"),
        ];
        let cfg = SelectorConfig {
            allow_high_consensus: false,
            ..SelectorConfig::default()
        };
        let rep = evaluate(&cfg, &cands);
        assert_eq!(rep.model_candidates.len(), 2);
        assert_eq!(rep.model_candidates[0].index, 0);
        assert_eq!(rep.model_candidates[0].votes, 3);
        assert_eq!(rep.model_candidates[1].index, 3);
        assert_eq!(rep.model_candidates[1].votes, 1);
    }

    #[test]
    fn distant_edits_have_no_length_cliff() {
        for n in [799, 800, 801, 1200, 8192] {
            let a = vec!['甲'; n];
            let mut b = a.clone();
            b[0] = '乙';
            b[n - 1] = '丙';
            assert_eq!(slice_similarity(&a, &b), 1.0 - 2.0 / n as f64, "n={n}");
        }
    }

    #[test]
    fn persisted_pick_counts_cannot_overflow_or_poison_scores() {
        let mut rows = [
            cand("a", "A", "今天下午开会"),
            cand("b", "B", "明天上午出发"),
        ];
        for count in [0, 1, 10_000, u64::MAX - 1, u64::MAX] {
            rows[0].pick_count = count;
            for n in 1..=2 {
                let r = evaluate(&SelectorConfig::default(), &rows[..n]);
                assert!(
                    r.scores
                        .iter()
                        .all(|s| s.quality.is_finite() && s.mbr_score.is_finite())
                );
            }
        }
    }

    #[test]
    fn strict_majority_cannot_be_overruled_by_styling_or_prior_votes() {
        for n in [3usize, 4, 5, 6] {
            for mask in 1usize..(1 << n) - 1 {
                if mask.count_ones() as usize * 2 >= n {
                    continue;
                }
                let majority = "今天下午三点在公司一楼会议室讨论本季度的计划";
                let rows: Vec<_> = (0..n)
                    .map(|i| {
                        let mut row = cand(&i.to_string(), "test", majority);
                        if mask & (1 << i) != 0 {
                            row.text = "今天下午四点，在公司一楼会议室讨论本季度的计划。".into();
                            row.pick_count = 10000;
                        }
                        row
                    })
                    .collect();
                let report = evaluate(&SelectorConfig::default(), &rows);
                let (winner, _) = report.direct_pick().expect("intact strict majority");
                assert_eq!(rows[winner].text, majority, "n={n}, mask={mask}");
            }
        }
    }

    fn reference_distance(a: &[char], b: &[char]) -> usize {
        let mut row: Vec<_> = (0..=b.len()).collect();
        for (i, x) in a.iter().enumerate() {
            let mut diagonal = row[0];
            row[0] = i + 1;
            for (j, y) in b.iter().enumerate() {
                let old = row[j + 1];
                row[j + 1] = (old + 1)
                    .min(row[j] + 1)
                    .min(diagonal + usize::from(x != y));
                diagonal = old;
            }
        }
        row[b.len()]
    }

    #[test]
    fn both_distance_algorithms_match_full_matrix_across_word_boundaries() {
        let mut state = 17u64;
        let mut word = |n| {
            (0..n)
                .map(|_| {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    ['中', '🍎', 'x', 'é'][(state >> 62) as usize]
                })
                .collect::<Vec<_>>()
        };
        for n in [
            1usize, 2, 3, 7, 31, 32, 33, 63, 64, 65, 127, 128, 129, 257, 799, 800,
        ] {
            let a = word(n);
            for m in [1, n.saturating_sub(1).max(1), n, (n + 1).min(800)] {
                let b = word(m);
                let d = reference_distance(&a, &b);
                assert_eq!(dense_distance(&a, &b), d, "n={n}, m={m}");
                let exact = 1.0 - d as f64 / n.max(m) as f64;
                assert!(
                    (slice_similarity(&a, &b) - exact).abs() < 1e-12,
                    "n={n},m={m}"
                );
                assert_eq!(slice_similarity(&a, &b), slice_similarity(&b, &a));
            }
        }
        for n in [63, 64, 65, 128, 799, 800] {
            let a = vec!['甲'; n];
            let b = vec!['甲'; n - 1];
            assert_eq!(dense_distance(&a, &b), 1);
        }
    }

    #[test]
    fn every_short_edit_script_matches_reference() {
        let words: Vec<Vec<_>> = (1..128usize)
            .map(|v| {
                (0..v.ilog2())
                    .map(|i| if (v >> i) & 1 == 1 { '甲' } else { '🍎' })
                    .collect()
            })
            .collect();
        for a in &words {
            for b in &words {
                let d = reference_distance(a, b);
                let want = 1.0 - d as f64 / a.len().max(b.len()).max(1) as f64;
                assert!((slice_similarity(a, b) - want).abs() < 1e-12, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn normalization_matches_unicode_rule_for_every_scalar() {
        let chars: String = (0..=char::MAX as u32).filter_map(char::from_u32).collect();
        let expected = chars
            .chars()
            .map(fold_fullwidth)
            .filter(|&c| !c.is_whitespace() && !is_ignorable_punct(c))
            .flat_map(char::to_lowercase);
        assert!(normalize_text(&chars).into_iter().eq(expected));
    }

    #[test]
    fn repetitive_blocks_are_found_at_every_offset_and_period() {
        for n in [64, 65, 95, 100, 127, 128, 255, 800] {
            for p in 2..=12 {
                let block = n * 45 / 100 / p * p + p;
                for offset in 0..=n - block {
                    let mut text: Vec<_> = (0..n)
                        .map(|i| char::from_u32(0x4e00 + i as u32).unwrap())
                        .collect();
                    for i in 0..block {
                        text[offset + i] = char::from_u32(65 + (i % p) as u32).unwrap();
                    }
                    assert!(detect_repetition(&text).0, "n={n} p={p} offset={offset}");
                }
            }
        }
    }
}
