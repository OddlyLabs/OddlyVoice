use super::Controller;
use super::models::{FinalizedRow, FinalizedState, JevStatus, Msg, RowState};
use super::session::Session;
use crate::settings::MULTI_CHANNEL;
use oddly_core::jev::{self, JevMode, JevPickResult};
use oddly_core::llm::{self, CandidateInput, FusionOutcome};
use oddly_core::selector::{self, Candidate as SelectorCandidate, SelectorConfig};
use std::time::Duration;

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

    pub(super) fn maybe_schedule_jev_wait(&mut self) {
        let llm_configured = self.settings().llm.is_configured();
        let jev_active = self.settings().jev.is_active();
        let wait_ms = self.settings().jev.selection_wait_ms.clamp(500, 5000);
        if llm_configured || !jev_active {
            return;
        }
        let generation = self.generation;
        let tx = self.tx.clone();
        let Session::Pick(pick) = &mut self.session else {
            return;
        };
        if pick.jev_wait_scheduled
            || pick.llm_started
            || pick.jev_started
            || pick.suppress_auto_post_process
        {
            return;
        }
        let has_final = pick.rows.iter().any(|r| r.state == RowState::Final);
        if !has_final {
            return;
        }
        pick.jev_wait_scheduled = true;
        let post_gen = pick.post_process_gen;
        let wait = Duration::from_millis(wait_ms);
        pick.post_process_tasks.push(tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let _ = tx.send(Msg::JevWaitExpired {
                generation,
                post_gen,
            });
        }));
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

        let (active_total, finished_all, final_indices, post_gen) = {
            let Session::Pick(pick) = &self.session else {
                return;
            };
            if pick.llm_started || pick.jev_started || pick.suppress_auto_post_process {
                return;
            }
            let active_total = pick
                .rows
                .iter()
                .filter(|r| r.state != RowState::Skip)
                .count();
            let finished_all = !pick.any_pending();
            let final_indices: Vec<usize> = pick
                .rows
                .iter()
                .enumerate()
                .filter(|(_, r)| r.state == RowState::Final && !r.text.trim().is_empty())
                .map(|(i, _)| i)
                .collect();
            (active_total, finished_all, final_indices, pick.post_process_gen)
        };

        // 优先使用 LLM 融合定稿（全部渠道结束后触发）
        if llm_configured {
            if !finished_all {
                return;
            }
            if final_indices.is_empty() {
                if let Session::Pick(pick) = &mut self.session {
                    if let Some(f) = pick.finalized.as_mut() {
                        f.state = FinalizedState::Failed;
                        f.note = "没有可用的渠道结果".into();
                    }
                    pick.expanded = true;
                }
                self.sync_picking_hook();
                return;
            }
            let cands = self.collect_pick_candidates();
            let cfg = settings.llm.clone();
            let generation = self.generation;
            let tx = self.tx.clone();
            if let Session::Pick(pick) = &mut self.session {
                pick.llm_started = true;
                if let Some(f) = pick.finalized.as_mut() {
                    f.state = FinalizedState::Busy;
                    f.text.clear();
                    f.note.clear();
                }
                pick.post_process_tasks.push(tokio::spawn(async move {
                    let dtx = tx.clone();
                    let res = llm::fuse(&cfg, &cands, move |delta| {
                        let _ = dtx.send(Msg::LlmDelta {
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
            return;
        }

        // 次选智能选择（纯本地共识 / System One / Jev / OpenAI Decisions）
        if jev_active {
            let needed = needed_threshold.needed(active_total);
            let ready = finished_all || force_now || final_indices.len() >= needed;
            if !ready {
                return;
            }
            if final_indices.len() < 2 {
                // 仅 1 条有效结果：自动选中或展开（commit_row 会将 session 切换至 Idle）
                if final_indices.len() == 1 && finished_all {
                    self.commit_row(final_indices[0], false);
                } else if finished_all {
                    if let Session::Pick(pick) = &mut self.session {
                        pick.expanded = true;
                    }
                    self.sync_picking_hook();
                }
                return;
            }

            // Tier 0 + Tier 1：本地规范化去重、防复读/防截断与 MBR 共识评估（< 0.2ms）
            let (eval_rows, report) =
                self.evaluate_pick_consensus(jev_cfg.skip_similar, jev_cfg.similarity_threshold);
            let fallback_row = report
                .recommended_index
                .and_then(|idx| eval_rows.get(idx).copied());

            // 命中本地精确一致或高共识快速通道 → 0ms 直接上屏，免去模型延迟与 Token
            if jev_cfg.skip_similar
                && let Some((local_idx, _)) = report.direct_pick()
                && let Some(&row_idx) = eval_rows.get(local_idx)
            {
                self.commit_row(row_idx, false);
                return;
            }

            // 纯本地离线模式：若仍有渠道在路上且未到等待上限，继续等更多票数形成共识；否则展开并高亮 MBR 推荐
            if jev_cfg.mode == JevMode::Local {
                if !finished_all && !force_now {
                    return;
                }
                if let Session::Pick(pick) = &mut self.session {
                    pick.jev_started = true;
                    pick.jev_status = JevStatus::LowConfidence;
                    pick.expanded = true;
                    if !pick.user_picked
                        && let Some(rec) = fallback_row
                    {
                        pick.sel = rec;
                        pick.sel_final = false;
                    }
                }
                self.sync_picking_hook();
                self.emit_pick(None);
                return;
            }

            // 归一化去重后仅剩 1 条唯一语义候选（如全路完全相同，即使关闭了 skip_similar 也无需送远端）
            if report.model_candidates.len() < 2 {
                if let Some(first) = report.model_candidates.first()
                    && let Some(&row_idx) = eval_rows.get(first.index)
                {
                    self.commit_row(row_idx, false);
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

            let generation = self.generation;
            let tx = self.tx.clone();
            if let Session::Pick(pick) = &mut self.session {
                pick.jev_started = true;
                pick.jev_status = JevStatus::Busy;
                pick.post_process_tasks.push(tokio::spawn(async move {
                    let res = jev::pick(&jev_cfg, &texts)
                        .await
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::JevDone {
                        generation,
                        post_gen,
                        res,
                        cand_rows: dedup_rows,
                        fallback_row,
                    });
                }));
            }
        }
    }

    pub(super) fn on_llm_done(&mut self, post_gen: u64, res: Result<FusionOutcome, String>) {
        let auto_insert = self.settings().llm.auto_insert;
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
            let allow_auto = auto_insert && (!pick.user_picked || pick.sel_final);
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
                        text: format!("LLM 定稿失败：{e}"),
                        note: e,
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
            self.choose_final();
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
                    if let Some(&row_idx) = cand_rows.get(choice.index) {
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
            self.commit_row(row_idx, false);
        } else {
            self.sync_picking_hook();
            self.emit_pick(None);
        }
    }
}
