//! 纯本地多路 ASR 候选优选与共识评估引擎（零外部依赖、亚毫秒级）：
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
    /// 高共识所需最少一致渠道数（2..=10；n >= 4 时至少过半）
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
    /// 所有有效渠道归一化语义完全一致（0ms 直接采纳组内最优代表）
    ExactConsensus {
        index: usize,
        agree_count: usize,
        total: usize,
        note: String,
    },
    /// 多路高度一致且通过防截断/防复读检验（0ms 本地快速通道）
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
    s.chars()
        .map(fold_fullwidth)
        .filter(|&c| !c.is_whitespace() && !is_ignorable_punct(c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// 字符级编辑距离相似度（0.0..=1.0）
pub fn slice_similarity(ca: &[char], cb: &[char]) -> f64 {
    if ca.is_empty() && cb.is_empty() {
        return 1.0;
    }
    let max_len = ca.len().max(cb.len());
    if max_len == 0 {
        return 1.0;
    }
    if ca.len() > MAX_SIM_CHARS || cb.len() > MAX_SIM_CHARS {
        let prefix = ca.iter().zip(cb).take_while(|(x, y)| x == y).count();
        return prefix as f64 / max_len as f64;
    }
    let mut prev: Vec<usize> = (0..=cb.len()).collect();
    let mut curr = vec![0usize; cb.len() + 1];
    for (i, &ac) in ca.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in cb.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    1.0 - (prev[cb.len()] as f64 / max_len as f64)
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
        let mut i = 0;
        while i + p * 3 <= len {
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
    let total_chars = trimmed.chars().count().max(1);
    let punct_count = trimmed
        .chars()
        .map(fold_fullwidth)
        .filter(|&c| is_ignorable_punct(c))
        .count();
    let punct_ratio = punct_count as f64 / total_chars as f64;

    let last_char = trimmed.chars().last().map(fold_fullwidth);
    let has_terminal = matches!(last_char, Some('。' | '！' | '？' | '.' | '!' | '?'));
    let has_clause = trimmed
        .chars()
        .any(|c| matches!(fold_fullwidth(c), '，' | '、' | '；' | '：' | ',' | ';' | ':'));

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
    for token in trimmed.split(|c: char| !c.is_ascii_alphanumeric()) {
        let alpha: Vec<char> = token.chars().filter(|c| c.is_ascii_alphabetic()).collect();
        if alpha.len() < 2 {
            continue;
        }
        ascii_words += 1;
        let upper = alpha.iter().filter(|c| c.is_ascii_uppercase()).count();
        let lower = alpha.len() - upper;
        if upper > 0 && lower > 0 {
            // 驼峰 / 首字母大写 / 混合大小写（GitHub / iOS / Rust）
            styled_words += 1;
        } else if upper == alpha.len() && alpha.len() <= 5 {
            // 常见技术缩写（PPT / API / SQL / LLM / JSON）
            styled_words += 1;
        } else if upper == alpha.len() && alpha.len() > 6 {
            all_caps_long += 1;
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
    score += (0.12 * ((1 + pick_count) as f64).ln()).min(0.45);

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
    let normed: Vec<Vec<char>> = candidates
        .iter()
        .map(|c| normalize_text(&c.text))
        .collect();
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
            let prior = (1.0 + 0.10 * ((1 + candidates[i].pick_count) as f64).ln()).min(1.35);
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
            let expected_sim: f64 = (0..n)
                .map(|j| weights[j] * sim[i * n + j])
                .sum::<f64>()
                / total_weight;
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

    // 6. 归一化精确去重聚类，并在每组内按质量分挑选最优代表原文
    let mut group_map: HashMap<String, Vec<usize>> = HashMap::new();
    let mut group_order: Vec<String> = Vec::new();
    for (i, nv) in normed.iter().enumerate() {
        let key: String = nv.iter().collect();
        if let Some(list) = group_map.get_mut(&key) {
            list.push(i);
        } else {
            group_order.push(key.clone());
            group_map.insert(key, vec![i]);
        }
    }

    let mut groups: Vec<(usize, Vec<usize>, f64)> = Vec::with_capacity(group_order.len());
    for key in &group_order {
        let members = group_map.remove(key).unwrap_or_default();
        let rep = *members
            .iter()
            .max_by(|&&a, &&b| {
                qualities[a]
                    .total_cmp(&qualities[b])
                    .then_with(|| candidates[a].text.chars().count().cmp(&candidates[b].text.chars().count()))
                    .then_with(|| b.cmp(&a))
            })
            .unwrap();
        let best_mbr = members
            .iter()
            .map(|&idx| scores[idx].mbr_score)
            .fold(f64::NEG_INFINITY, f64::max);
        groups.push((rep, members, best_mbr));
    }

    // 计算全局推荐下标（最高 MBR 得分；同一归一化组内统一采用组代表，避免选中缺标点版本）
    let mut ranked_groups: Vec<usize> = (0..groups.len()).collect();
    ranked_groups.sort_by(|&ga, &gb| {
        let (ra, ma, sa) = &groups[ga];
        let (rb, mb, sb) = &groups[gb];
        sb.total_cmp(sa)
            .then_with(|| mb.len().cmp(&ma.len()))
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
            votes: members.len(),
            mbr_score: *mbr,
        })
        .collect();

    // 7. 精确一致快速直出：所有有效渠道归一化完全一致 → 0ms 直接采纳最优代表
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
    if cfg.allow_high_consensus && n >= 3 {
        let min_agree = cfg.min_agree_channels.clamp(2, 10);
        let required = if n >= 4 {
            min_agree.max(n.div_ceil(2))
        } else {
            min_agree
        };
        if n >= required {
            let threshold = cfg.similarity_threshold.clamp(0.80, 1.0);
            let mut best_cluster: Option<(usize, usize, f64)> = None;
            for i in 0..n {
                if is_truncated[i] || rep_info[i].0 || is_outlier[i] {
                    continue;
                }
                let cluster_members: Vec<usize> = (0..n)
                    .filter(|&j| sim[i * n + j] >= threshold)
                    .collect();
                let cluster_size = cluster_members.len();
                if cluster_size < required {
                    continue;
                }
                // 组内必须至少有 2 路完全一致，或至少 3 路高相似相互印证，避免 2 路单字分歧误判
                let exact_peers = cluster_members
                    .iter()
                    .filter(|&&j| normed[j] == normed[i])
                    .count();
                if exact_peers < 2 && cluster_size < 3 {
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
                let chosen = groups
                    .iter()
                    .find(|(_, members, _)| members.contains(&idx))
                    .map(|(rep, _, _)| *rep)
                    .unwrap_or(idx);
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
            cand("a", "豆包", "今天下午三点记得去会议室开会"),
            cand("b", "微信", "今天下午三点记得去会议室开会。"),
            cand("c", "讯飞", "今天下午三点记得去会议室开灰。"),
        ];
        let rep = evaluate(&SelectorConfig::default(), &cands);
        match rep.decision {
            LocalDecision::HighConsensus { index, .. } => {
                assert_eq!(index, 1, "应选多数派且带标点的微信结果，而非出错的讯飞");
            }
            other => panic!("expected HighConsensus, got {other:?}"),
        }
    }

    #[test]
    fn repetition_hallucination_is_penalized_and_filtered_from_model_inputs() {
        let cands = vec![
            cand("a", "豆包", "今天天气不错"),
            cand("b", "微信", "今天天气真不错"),
            cand(
                "c",
                "Whisper",
                "谢谢大家谢谢大家谢谢大家谢谢大家谢谢大家",
            ),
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
            cand("a", "豆包", "好的收到"),
            cand("b", "微信", "好的，收到。"),
            cand("c", "千问", "好的收到。"),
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
                assert_eq!(index, 1, "孤立超长幻觉不得阻止 3 路共识直出，且应选中标点最好的渠道B");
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
            cand("a", "豆包", "部署到 GitHub 仓库。"),
            cand("b", "微信", "部署到github仓库"),
            cand("c", "千问", "部署到 GitHub 仓库"),
            cand("d", "讯飞", "部署到吉他仓库。"),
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
}
