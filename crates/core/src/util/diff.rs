/// 单次 LCS 字符上限，超过后降级为 O(N+M) 前后缀差异，防止超长文本在 UI 线程触发巨额 DP 分配
const MAX_LCS_CHARS: usize = 600;

/// 计算草稿与定稿之间的差异分段（用于候选框/对比页高亮修订过的字）
/// 返回 `(文本片段, 是否修订高亮)`
pub fn diff_segments(draft: &str, final_text: &str) -> Vec<(String, bool)> {
    if draft.is_empty() || draft == final_text {
        return vec![(final_text.to_string(), false)];
    }
    let prefix = draft
        .bytes()
        .zip(final_text.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let prefix = final_text.floor_char_boundary(prefix);
    let (a, b) = (&draft[prefix..], &final_text[prefix..]);
    if draft.chars().count() > MAX_LCS_CHARS || final_text.chars().count() > MAX_LCS_CHARS {
        let same = a
            .bytes()
            .rev()
            .zip(b.bytes().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let end = final_text.ceil_char_boundary(final_text.len() - same);
        let mut segs: Vec<(String, bool)> = Vec::with_capacity(3);
        if prefix > 0 {
            segs.push((final_text[..prefix].into(), false));
        }
        if prefix < end {
            segs.push((final_text[prefix..end].into(), true));
        }
        if end < final_text.len() || segs.is_empty() {
            segs.push((final_text[end..].into(), false));
        }
        return segs;
    }

    // LCS 回溯总是先消费相等的前缀。不能无条件裁剪后缀，重复字符会改变高亮位置。
    let unchanged = || {
        if final_text.is_empty() {
            Vec::new()
        } else {
            vec![(final_text.to_owned(), false)]
        }
    };
    let mut left = a.chars();
    let mut right = b.chars();
    let Some(inserted) = right.next() else {
        return unchanged();
    };
    left.next();
    if left.as_str() == b {
        return vec![(final_text.into(), false)];
    }
    if left.as_str() == right.as_str() || a == right.as_str() {
        // 单字替换时旧规则平局先删草稿字，随后贪心匹配。若新字连续出现，高亮最后一个。
        let end = final_text.len() - b.trim_start_matches(inserted).len();
        let start = end - inserted.len_utf8();
        if ignored(inserted) {
            return unchanged();
        }
        let mut segs = Vec::with_capacity(3);
        if start > 0 {
            segs.push((final_text[..start].into(), false));
        }
        segs.push((inserted.to_string(), true));
        if end < final_text.len() {
            segs.push((final_text[end..].into(), false));
        }
        return segs;
    }
    let a: Vec<_> = a.chars().collect();
    let b: Vec<_> = b.chars().collect();
    let (n, m) = (a.len(), b.len());
    // 扁平化一维 DP 表，消除 n+1 次堆分配与指针跳转
    let stride = m + 1;
    let mut dp = vec![0u16; (n + 1) * stride];
    for i in (0..n).rev() {
        let row = i * stride;
        let next_row = (i + 1) * stride;
        for j in (0..m).rev() {
            dp[row + j] = if a[i] == b[j] {
                dp[next_row + j + 1] + 1
            } else {
                dp[next_row + j].max(dp[row + j + 1])
            };
        }
    }
    let mut matched = vec![false; m];
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            matched[j] = true;
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    let mut segs: Vec<(String, bool)> = Vec::with_capacity(3);
    if prefix > 0 {
        segs.push((final_text[..prefix].into(), false));
    }
    for (idx, &ch) in b.iter().enumerate() {
        let changed = !matched[idx] && !ignored(ch);
        if let Some((last_text, last_chg)) = segs.last_mut()
            && *last_chg == changed
        {
            last_text.push(ch);
            continue;
        }
        segs.push((ch.to_string(), changed));
    }
    segs
}

fn ignored(c: char) -> bool {
    matches!(c, '，' | '。' | '、' | ',' | '.' | ' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    // 独立的递归定义，仅用于小输入，平局时和原始回溯一样先删除草稿字符。
    fn reference(a: &[char], b: &[char]) -> Vec<bool> {
        let (Some((&x, ax)), Some((&y, by))) = (a.split_first(), b.split_first()) else {
            return vec![false; b.len()];
        };
        if x == y {
            let mut tail = reference(ax, by);
            tail.insert(0, true);
            return tail;
        }
        let deletion = reference(ax, b);
        let mut insertion = reference(a, by);
        if deletion.iter().filter(|&&p| p).count() >= insertion.iter().filter(|&&p| p).count() {
            deletion
        } else {
            insertion.insert(0, false);
            insertion
        }
    }

    #[test]
    fn highlights_match_recursive_lcs_including_ties_and_utf8_boundaries() {
        let words: Vec<String> = (0..121)
            .map(|mut i| {
                let mut word = String::new();
                while i > 0 {
                    i -= 1;
                    word.push(['中', '丰', '🍎'][i % 3]);
                    i /= 3;
                }
                word
            })
            .collect();
        for a in &words {
            for b in &words {
                let diff = diff_segments(a, b);
                assert_eq!(diff.iter().map(|(s, _)| s.as_str()).collect::<String>(), *b);
                assert!(diff.windows(2).all(|w| w[0].1 != w[1].1));
                if !a.is_empty() {
                    let flags: Vec<_> = diff
                        .iter()
                        .flat_map(|(s, changed)| s.chars().map(move |_| !changed))
                        .collect();
                    assert_eq!(
                        flags,
                        reference(
                            &a.chars().collect::<Vec<_>>(),
                            &b.chars().collect::<Vec<_>>()
                        ),
                        "{a:?} => {b:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn long_fallback_never_slices_inside_a_character() {
        for n in [599, 600, 601, 1200] {
            let prefix = "🍎".repeat(n);
            for (old, new) in [("中", "丰"), ("中", "丮"), ("🍏", "🍎"), ("é", "Ω")] {
                let segs = diff_segments(&format!("{prefix}{old}末"), &format!("{prefix}{new}末"));
                assert_eq!(
                    segs,
                    [
                        (prefix.clone(), false),
                        (new.into(), true),
                        ("末".into(), false)
                    ]
                );
            }
        }
    }
}
