use super::Controller;
use super::models::{FinalizedRow, FinalizedState, JevStatus, Msg, RowState};
use super::session::Session;
use crate::settings::MULTI_CHANNEL;
use oddly_core::jev::{self, JevMode, JevPickResult};
use oddly_core::llm::{self, CandidateInput, FusionOutcome};
use oddly_core::local_finalize::{self, Finalization};
use oddly_core::selector::{self, Candidate as SelectorCandidate, SelectorConfig};
use std::time::Duration;

// 多数结果就绪后再收一小批相近时间返回的结果，迟到的单路不延长窗口。
const FUSION_GRACE_MS: u64 = 120;

impl Controller {
    pub(super) fn collect_pick_candidates(&self) -> Vec<CandidateInput> {
        let Session::Pick(pick) = &self.session else {
            return Vec::new();
        };
        pick.rows
            .iter()
            .filter(|r| r.state == RowState::Final && !r.text.trim().is_empty())
            .map(|r| CandidateInput {
                channel_id: r.provider_id.clone(),
                channel_name: r.provider_short.clone(),
                text: r.text.clone(),
                ms: r.ms,
            })
            .collect()
    }

    pub(super) fn prefer_vocabulary_row(
        &self,
        rows: &[usize],
        report: &selector::SelectionReport,
    ) -> Option<usize> {
        let Session::Pick(pick) = &self.session else {
            return None;
        };
        let vocabulary = &self.settings().vocabulary;
        if pick.capture_lost || !vocabulary.terms.iter().any(|t| t.active()) {
            return None;
        }
        let texts: Vec<_> = rows.iter().map(|&i| pick.rows[i].text.as_str()).collect();
        vocabulary.prefer(report, &texts).map(|i| rows[i])
    }

    /// 对当前已定稿的行运行纯本地多路共识 / MBR 评估，返回 `(对应 rows 下标列表, 评估报告)`
    pub(super) fn evaluate_pick_consensus(
        &self,
        allow_high_consensus: bool,
        similarity_threshold: f64,
    ) -> (Vec<usize>, selector::SelectionReport) {
        let settings = self.settings();
        let Session::Pick(pick) = &self.session else {
            return (
                Vec::new(),
                selector::evaluate(&SelectorConfig::default(), &[]),
            );
        };
        let mut final_indices = Vec::new();
        let mut sel_cands = Vec::new();
        for (i, r) in pick.rows.iter().enumerate() {
            if r.state == RowState::Final && !r.text.trim().is_empty() {
                final_indices.push(i);
                sel_cands.push(SelectorCandidate {
                    id: r.provider_id.clone(),
                    name: r.provider_short.clone(),
                    text: r.text.clone(),
                    ms: r.ms,
                    pick_count: settings.pick_count(&r.provider_id),
                });
            }
        }
        let scfg = SelectorConfig {
            allow_high_consensus,
            similarity_threshold,
            min_agree_channels: 2,
        };
        let report = selector::evaluate(&scfg, &sel_cands);
        (final_indices, report)
    }

    pub(super) fn maybe_schedule_post_wait(&mut self) {
        let settings = &self.cached_settings;
        let generation = self.generation;
        let tx = self.tx.clone();
        let Session::Pick(pick) = &mut self.session else {
            return;
        };
        if pick.post_wait_scheduled
            || self.recording
            || pick.choose_pending
            || !pick.any_pending()
            || pick.llm_started
            || pick.jev_started
            || pick.suppress_auto_post_process
        {
            return;
        }
        let ready = pick.final_count();
        let wait_ms = if settings.llm.is_configured() {
            if settings.llm.wait_for_all
                || settings.llm.wait_sources >= 2
                || ready < 2
                || ready <= pick.pending_count()
            {
                return;
            }
            FUSION_GRACE_MS
        } else if ready > 0 && settings.jev.is_active() && settings.jev.mode != JevMode::Edit {
            settings.jev.selection_wait_ms.clamp(500, 5000)
        } else {
            return;
        };
        pick.post_wait_scheduled = true;
        let post_gen = pick.post_process_gen;
        let wait = Duration::from_millis(wait_ms);
        pick.post_process_tasks.push(tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let _ = tx.send(Msg::PostWaitExpired {
                generation,
                post_gen,
            });
        }));
    }

    fn show_manual_choices(&mut self) {
        if let Session::Pick(pick) = &mut self.session {
            pick.expanded = true;
        }
        self.sync_picking_hook();
        self.emit_pick(None);
    }

    fn present_row(&mut self, row: usize) {
        if self.settings().auto_insert() {
            self.commit_row(row, false);
            return;
        }
        if let Session::Pick(pick) = &mut self.session {
            pick.jev_started = true;
            pick.jev_status = JevStatus::Idle;
            if !pick.user_picked && !pick.history_open {
                pick.sel_final = false;
                pick.sel = row;
            }
        }
        self.show_manual_choices();
    }

    fn finalize_locally(
        &mut self,
        active_total: usize,
        settled: bool,
        eval_rows: &[usize],
        report: &selector::SelectionReport,
    ) {
        let preferred = report.recommended_index;
        let mut viable: Vec<_> = report
            .scores
            .iter()
            .filter(|score| !score.is_repetition && !score.is_truncated && !score.is_outlier)
            .map(|score| score.index)
            .collect();
        if let Some(i) = viable.iter().position(|&i| Some(i) == preferred) {
            viable.swap(0, i);
        }
        let decision = if let Session::Pick(pick) = &self.session
            && !pick.capture_lost
            && !pick.user_picked
            && !pick.history_open
        {
            let texts: Vec<_> = viable
                .iter()
                .map(|&i| pick.rows[eval_rows[i]].text.as_str())
                .collect();
            // An unhealthy transcript may hide a real disagreement. Keep the original
            // choices visible when any ready transcript fails the integrity checks.
            if viable.len() == eval_rows.len() {
                local_finalize::finalize(&texts, active_total, settled)
            } else {
                None
            }
        } else {
            None
        };
        match decision {
            Some(Finalization::Original(i)) => {
                self.present_row(eval_rows[viable[i]]);
                return;
            }
            Some(Finalization::Fused {
                text,
                changed_spans,
            }) => {
                if let Session::Pick(pick) = &mut self.session {
                    pick.finalized = Some(FinalizedRow {
                        state: FinalizedState::Ready,
                        text,
                        note: format!("本地合并了 {changed_spans} 处有多数支持的片段"),
                        ms: None,
                        source_provider: None,
                    });
                }
                if self.settings().auto_insert() {
                    self.choose_final(crate::timing::Route::Automatic);
                } else {
                    if let Session::Pick(pick) = &mut self.session {
                        pick.jev_started = true;
                        pick.sel_final = true;
                    }
                    self.show_manual_choices();
                }
                return;
            }
            None if !settled => return,
            None => {}
        }

        let suggestion = self
            .prefer_vocabulary_row(eval_rows, report)
            .or_else(|| preferred.map(|i| eval_rows[i]));
        if let Session::Pick(pick) = &mut self.session {
            // A late channel can break a tie until the user takes over.
            pick.jev_started = !pick.any_pending() || pick.user_picked || pick.history_open;
            pick.jev_status = JevStatus::LowConfidence;
            pick.expanded = true;
            if !pick.user_picked
                && !pick.history_open
                && let Some(row) = suggestion
            {
                pick.sel = row;
                pick.sel_final = false;
            }
        }
        self.sync_picking_hook();
        self.emit_pick(None);
    }

    pub(super) fn maybe_trigger_post_process(&mut self, force_now: bool) {
        if self.recording {
            return;
        }
        let settings = self.settings();
        let llm_configured = settings.llm.is_configured();
        let jev_cfg = settings.jev.clone();
        let jev_active = jev_cfg.is_active();
        let needed_threshold = jev_cfg.selection_threshold;

        let (active_total, pending, final_indices, post_gen) = {
            let Session::Pick(pick) = &self.session else {
                return;
            };
            if pick.llm_started
                || pick.jev_started
                || pick.suppress_auto_post_process
                || pick.choose_pending
            {
                return;
            }
            let active_total = pick
                .rows
                .iter()
                .filter(|r| r.state != RowState::Skip)
                .count();
            let pending = pick.pending_count();
            let final_indices: Vec<usize> = pick
                .rows
                .iter()
                .enumerate()
                .filter(|(_, r)| r.state == RowState::Final && !r.text.trim().is_empty())
                .map(|(i, _)| i)
                .collect();
            (active_total, pending, final_indices, pick.post_process_gen)
        };
        let finished_all = pending == 0;

        // 指定来源数时不再等待多数或额外计时。未凑齐时，全部结束后沿用原有兜底。
        if llm_configured {
            let ready = if settings.llm.wait_sources >= 2 {
                final_indices.len() >= settings.llm.wait_sources
            } else {
                force_now && final_indices.len() > pending
            };
            if !finished_all && (settings.llm.wait_for_all || !ready) {
                return;
            }
            if final_indices.is_empty() {
                if let Session::Pick(pick) = &mut self.session {
                    if let Some(f) = pick.finalized.as_mut() {
                        f.state = FinalizedState::Failed;
                        f.text = "没有可用的渠道结果".into();
                        f.note.clear();
                    }
                    pick.expanded = true;
                }
                self.sync_picking_hook();
                return;
            }
            self.start_llm();
            if !finished_all {
                self.emit_pick(None);
            }
            return;
        }

        // 次选本地定稿或决策模型。两种模式使用各自的触发规则。
        if jev_active {
            let editing = jev_cfg.mode == JevMode::Edit;
            // An editor sees the complete batch, even if another mode would already have a quorum.
            if editing {
                if !finished_all {
                    return;
                }
                if matches!(&self.session, Session::Pick(pick) if pick.capture_lost || pick.user_picked || pick.history_open)
                {
                    self.show_manual_choices();
                    return;
                }
            }
            let local = jev_cfg.mode == JevMode::Local;
            let needed = needed_threshold.needed(active_total);
            let needed = if local { active_total / 2 + 1 } else { needed };
            let ready = finished_all || force_now || final_indices.len() >= needed;
            if !ready {
                return;
            }
            if final_indices.len() < 2 {
                if finished_all && final_indices.len() == 1 {
                    // 已无其他结果可等时保留原有的单条交付行为。
                    self.present_row(final_indices[0]);
                } else if finished_all || force_now {
                    self.show_manual_choices();
                }
                return;
            }

            let (eval_rows, report) = self.evaluate_pick_consensus(
                !local && !editing && jev_cfg.skip_similar,
                if local {
                    0.92
                } else {
                    jev_cfg.similarity_threshold
                },
            );
            if local {
                let expired = matches!(&self.session, Session::Pick(p) if p.jev_status == JevStatus::LowConfidence);
                self.finalize_locally(
                    active_total,
                    finished_all || force_now || expired,
                    &eval_rows,
                    &report,
                );
                return;
            }
            let fallback_row = report
                .recommended_index
                .and_then(|idx| eval_rows.get(idx).copied());

            if editing {
                let Session::Pick(pick) = &self.session else {
                    return;
                };
                // Keep duplicate votes, but never ask the service to choose between identical strings.
                let texts: Vec<_> = eval_rows
                    .iter()
                    .map(|&i| pick.rows[i].text.clone())
                    .collect();
                if texts.iter().all(|s| s == &texts[0]) {
                    self.present_row(eval_rows[0]);
                    return;
                }
                let editors = settings.text_editors(&self.plugins);
                self.start_selection(post_gen, eval_rows, fallback_row, async move {
                    oddly_core::plugin::selection::choose(&editors?, &texts).await
                });
                return;
            }

            // 命中本地精确一致或高共识快速通道 → 0ms 直接上屏，免去模型延迟与 Token
            let votes = match report.decision {
                selector::LocalDecision::ExactConsensus { agree_count, .. } => agree_count,
                selector::LocalDecision::HighConsensus { cluster_size, .. } => cluster_size,
                _ => 0,
            };
            if votes > active_total / 2
                && (jev_cfg.skip_similar || report.model_candidates.len() == 1)
                && let Some((local_idx, _)) = report.direct_pick()
                && let Some(&row_idx) = eval_rows.get(local_idx)
            {
                self.present_row(row_idx);
                return;
            }

            if report.model_candidates.len() < 2 {
                if force_now || finished_all {
                    self.show_manual_choices();
                }
                return;
            }

            // Tier 2：仅将去重且过滤复读幻觉后的候选送往 System One / Jev，避免重复项稀释概率
            let dedup_rows: Vec<usize> = report
                .model_candidates
                .iter()
                .filter_map(|m| eval_rows.get(m.index).copied())
                .collect();
            let texts: Vec<String> = report
                .model_candidates
                .iter()
                .map(|m| m.text.clone())
                .collect();
            if dedup_rows.len() != texts.len() || texts.len() < 2 {
                return;
            }

            self.start_selection(post_gen, dedup_rows, fallback_row, async move {
                jev::pick(&jev_cfg, &texts).await
            });
        }
    }

    pub(super) fn can_retry_llm(&self, session: u64) -> bool {
        matches!(&self.session, Session::Pick(pick)
            if pick.session_id == session && !self.recording && !pick.history_open
                && !pick.choose_pending && !pick.suppress_auto_post_process && !pick.capture_lost
                && matches!(&pick.finalized, Some(f) if f.state == FinalizedState::Failed)
                && pick.final_count() >= 2 && self.settings().llm.is_configured())
    }

    pub(super) fn retry_llm(&mut self, session: u64) {
        if !self.can_retry_llm(session) {
            return;
        }
        let Session::Pick(pick) = &mut self.session else {
            return;
        };
        pick.abort_post_process_tasks();
        self.start_llm();
        self.emit_pick(None);
    }

    fn start_llm(&mut self) {
        let cands = self.collect_pick_candidates();
        let mut cfg = self.settings().llm.clone();
        let generation = self.generation;
        let tx = self.tx.clone();
        let Session::Pick(pick) = &mut self.session else {
            return;
        };
        let post_gen = pick.post_process_gen;
        let pending = pick.pending_count();
        // 不允许部分候选中的少数票因慢路未到而被判为高共识。
        cfg.min_agree_channels = cfg.min_agree_channels.max((cands.len() + pending) / 2 + 1);
        pick.llm_started = true;
        pick.finalized = Some(FinalizedRow {
            state: FinalizedState::Busy,
            text: String::new(),
            note: String::new(),
            ms: None,
            source_provider: None,
        });
        pick.post_process_tasks.push(tokio::spawn(async move {
            let res = llm::fuse(&cfg, &cands, |delta| {
                let _ = tx.send(Msg::LlmDelta {
                    generation,
                    post_gen,
                    text: delta.to_string(),
                });
            })
            .await
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::LlmDone {
                generation,
                post_gen,
                res,
            });
        }));
    }

    fn start_selection(
        &mut self,
        post_gen: u64,
        cand_rows: Vec<usize>,
        fallback_row: Option<usize>,
        decision: impl Future<Output = anyhow::Result<JevPickResult>> + Send + 'static,
    ) {
        let generation = self.generation;
        let tx = self.tx.clone();
        if let Session::Pick(pick) = &mut self.session {
            pick.jev_started = true;
            pick.jev_status = JevStatus::Busy;
            pick.post_process_tasks.push(tokio::spawn(async move {
                let res = decision.await.map_err(|e| format!("{e:#}"));
                let _ = tx.send(Msg::JevDone {
                    generation,
                    post_gen,
                    res,
                    cand_rows,
                    fallback_row,
                });
            }));
        }
    }

    pub(super) fn on_llm_done(&mut self, post_gen: u64, res: Result<FusionOutcome, String>) {
        let auto_insert = self.settings().auto_insert();
        let fallback_row = if res.is_err() {
            let (rows, rep) = self.evaluate_pick_consensus(false, 0.92);
            rep.recommended_index.and_then(|i| rows.get(i).copied())
        } else {
            None
        };
        let should_auto = {
            let Session::Pick(pick) = &mut self.session else {
                return;
            };
            if pick.post_process_gen != post_gen {
                return;
            }
            // 关键：在修改 `sel_final` 之前判断是否允许自动上屏，尊重用户手动选中的单渠道行！
            let allow_auto =
                auto_insert && !pick.user_picked && !pick.history_open && !pick.capture_lost;
            match res {
                Ok(FusionOutcome::Skipped {
                    text,
                    source_channel,
                    note,
                }) => {
                    let src = if source_channel.is_empty() {
                        MULTI_CHANNEL.to_string()
                    } else {
                        source_channel
                    };
                    pick.finalized = Some(FinalizedRow {
                        state: FinalizedState::Skipped,
                        text,
                        note,
                        ms: Some(0),
                        source_provider: Some(src),
                    });
                    if !pick.user_picked {
                        pick.sel_final = true;
                    }
                    allow_auto
                }
                Ok(FusionOutcome::Fused { text, ms, .. }) => {
                    pick.finalized = Some(FinalizedRow {
                        state: FinalizedState::Ready,
                        text,
                        note: String::new(),
                        ms: Some(ms),
                        source_provider: Some(MULTI_CHANNEL.into()),
                    });
                    if !pick.user_picked {
                        pick.sel_final = true;
                    }
                    allow_auto
                }
                Err(e) => {
                    pick.finalized = Some(FinalizedRow {
                        state: FinalizedState::Failed,
                        text: e,
                        note: String::new(),
                        ms: None,
                        source_provider: None,
                    });
                    pick.sel_final = false;
                    if !pick.user_picked
                        && let Some(rec) = fallback_row
                    {
                        pick.sel = rec;
                    }
                    false
                }
            }
        };

        if should_auto {
            self.choose_final(crate::timing::Route::Automatic);
        } else {
            if let Session::Pick(pick) = &mut self.session {
                pick.expanded = true;
            }
            self.sync_picking_hook();
            self.emit_pick(None);
        }
    }

    pub(super) fn on_jev_done(
        &mut self,
        post_gen: u64,
        res: Result<JevPickResult, String>,
        cand_rows: Vec<usize>,
        fallback_row: Option<usize>,
    ) {
        let min_confidence = self.settings().jev.min_confidence;
        let picked_row = {
            let Session::Pick(pick) = &mut self.session else {
                return;
            };
            if pick.post_process_gen != post_gen {
                return;
            }
            match res {
                Ok(choice) => {
                    if pick.user_picked || pick.history_open {
                        pick.jev_status = JevStatus::Idle;
                        pick.expanded = true;
                        None
                    } else if let Some(&row_idx) = cand_rows.get(choice.index) {
                        if choice.is_low_confidence(min_confidence) {
                            // 校准概率偏低或模型显式 abstain：不盲目上屏，高亮推荐项供一键回车确认
                            pick.jev_status = JevStatus::LowConfidence;
                            pick.expanded = true;
                            if !pick.user_picked {
                                pick.sel = row_idx;
                                pick.sel_final = false;
                            }
                            None
                        } else {
                            pick.jev_status = JevStatus::Idle;
                            Some(row_idx)
                        }
                    } else {
                        pick.jev_status = JevStatus::Failed;
                        pick.expanded = true;
                        if !pick.user_picked
                            && let Some(rec) = fallback_row
                        {
                            pick.sel = rec;
                            pick.sel_final = false;
                        }
                        None
                    }
                }
                Err(_) => {
                    pick.jev_status = JevStatus::Failed;
                    pick.expanded = true;
                    if !pick.user_picked
                        && let Some(rec) = fallback_row
                    {
                        pick.sel = rec;
                        pick.sel_final = false;
                    }
                    None
                }
            }
        };

        if let Some(row_idx) = picked_row {
            self.present_row(row_idx);
        } else {
            self.sync_picking_hook();
            self.emit_pick(None);
        }
    }
}
