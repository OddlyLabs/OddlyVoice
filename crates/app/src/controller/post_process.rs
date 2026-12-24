use super::Controller;
use super::models::{FinalizedRow, FinalizedState, JevStatus, Msg, RowState};
use super::session::Session;
use crate::settings::MULTI_CHANNEL;
use oddly_core::jev::{self, JevPickResult};
use oddly_core::llm::{self, CandidateInput, FusionOutcome};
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
        let llm_configured = self.settings().llm.is_configured();
        let jev_active = self.settings().jev.is_active();
        let needed_threshold = self.settings().jev.selection_threshold;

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
            let cfg = self.settings().llm.clone();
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

        // 次选 Jev / OpenAI Decisions 智能选择
        if jev_active {
            let needed = needed_threshold.needed(active_total);
            let ready = finished_all || force_now || final_indices.len() >= needed;
            if !ready {
                return;
            }
            if final_indices.len() < 2 {
                // 仅 1 条有效结果：自动选中或展开（choose 会将 session 切换至 Idle）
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
            let cfg = self.settings().jev.clone();
            let generation = self.generation;
            let tx = self.tx.clone();
            if let Session::Pick(pick) = &mut self.session {
                pick.jev_started = true;
                pick.jev_status = JevStatus::Busy;
                let texts: Vec<String> = final_indices
                    .iter()
                    .map(|&i| pick.rows[i].text.clone())
                    .collect();
                pick.post_process_tasks.push(tokio::spawn(async move {
                    let res = jev::pick(&cfg, &texts)
                        .await
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::JevDone {
                        generation,
                        post_gen,
                        res,
                        cand_rows: final_indices,
                    });
                }));
            }
        }
    }

    pub(super) fn on_llm_done(&mut self, post_gen: u64, res: Result<FusionOutcome, String>) {
        let auto_insert = self.settings().llm.auto_insert;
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
    ) {
        let picked_row = {
            let Session::Pick(pick) = &mut self.session else {
                return;
            };
            if pick.post_process_gen != post_gen {
                return;
            }
            match res {
                Ok(choice) => {
                    pick.jev_status = JevStatus::Idle;
                    if let Some(&row_idx) = cand_rows.get(choice.index) {
                        Some(row_idx)
                    } else {
                        pick.jev_status = JevStatus::Failed;
                        pick.expanded = true;
                        None
                    }
                }
                Err(_) => {
                    pick.jev_status = JevStatus::Failed;
                    pick.expanded = true;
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
