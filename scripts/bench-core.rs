//! rustc --edition 2024 -O scripts/bench-core.rs -o target/bench-core.exe
#![allow(dead_code)]
#[path = "../crates/core/src/util/diff.rs"]
mod diff;
#[path = "../crates/core/src/selector.rs"]
mod selector;

use selector::{Candidate, SelectorConfig, evaluate, slice_similarity};
use std::hint::black_box;
use std::time::{Duration, Instant};

fn measure<T>(name: &str, mut run: impl FnMut() -> T) {
    let batch = |times: usize, run: &mut dyn FnMut() -> T| {
        let start = Instant::now();
        for _ in 0..times {
            black_box(run());
        }
        start.elapsed()
    };
    let mut times = 1;
    while batch(times, &mut run) < Duration::from_millis(4) {
        times *= 2;
    }
    let mut samples = [0; 11];
    for sample in &mut samples {
        *sample = batch(times, &mut run).as_nanos() / times as u128;
    }
    samples.sort_unstable();
    println!(
        "{name:<24} {:>10} ns  [p10 {:>10}, p90 {:>10}]  n={times}",
        samples[5], samples[1], samples[9]
    );
}

fn main() {
    // Deterministic Chinese text. Vary the distance separately from length.
    for (case, n, edits, count) in [
        ("short", 24, 2, 3),
        ("medium", 200, 6, 4),
        ("agree", 800, 0, 6),
        ("sparse", 800, 2, 6),
        ("mixed", 800, 24, 6),
        ("dense", 800, 800, 6),
        ("long", 1200, 2, 6),
    ] {
        let rows: Vec<_> = (0..count)
            .map(|k| Candidate {
                id: k.to_string(),
                name: k.to_string(),
                ms: Some(250),
                pick_count: 0,
                text: (0..n)
                    .map(|i| {
                        let change = edits > 0
                            && (i == 0
                                || i * (edits - 1) / (n - 1) != (i - 1) * (edits - 1) / (n - 1));
                        char::from_u32(0x4e00 + (i * 37 % 577) + if change { k * 600 } else { 0 })
                            .unwrap()
                    })
                    .collect(),
            })
            .collect();
        let a: Vec<_> = rows[0].text.chars().collect();
        let b: Vec<_> = rows[1].text.chars().collect();
        if case == "sparse" {
            measure("normalize/800", || {
                selector::normalize_text(black_box(&rows[0].text))
            });
            measure("repetition/800", || {
                selector::detect_repetition(black_box(&a))
            });
            measure("single/800", || {
                evaluate(&SelectorConfig::default(), black_box(&rows[..1]))
            });
        }
        println!("similarity {case} {:.9}", slice_similarity(&a, &b));
        measure(&format!("pair/{case}"), || {
            slice_similarity(black_box(&a), black_box(&b))
        });
        measure(&format!("select/{case}"), || {
            evaluate(&SelectorConfig::default(), black_box(&rows))
        });
    }
    let spoken: Vec<_> = [
        "明天下午三点在会议室开会，记得把 GitHub 上的 API 文档发给小王。",
        "明天下午三点在会议室开会，记得把 Github 上的 api 文档发给小王",
        "明天下午四点在会议室开会，记得把 GitHub 上的 API 文档发给小黄。",
        "明天下午三点在会议室开会，记得把 GitHub 上的 API 文档发给小王！",
    ]
    .into_iter()
    .enumerate()
    .map(|(i, text)| Candidate {
        id: i.to_string(),
        name: i.to_string(),
        text: text.into(),
        ms: Some(200),
        pick_count: 0,
    })
    .collect();
    measure("select/spoken", || {
        evaluate(&SelectorConfig::default(), black_box(&spoken))
    });
    for (name, n, k) in [
        ("short", 24, 20),
        ("tail", 600, 599),
        ("middle", 600, 300),
        ("head", 600, 0),
        ("long", 1200, 600),
    ] {
        let a = "今天一起讨论语音识别的项目进度和后续安排"
            .chars()
            .cycle()
            .take(n)
            .collect::<String>();
        let mut b = a.clone();
        b.replace_range(k * 3..k * 3 + 3, "改");
        measure(&format!("diff/{name}"), || {
            diff::diff_segments(black_box(&a), black_box(&b))
        });
    }
}
