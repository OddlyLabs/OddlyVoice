// Modified by OddlyLabs in 2026. See THIRD_PARTY_NOTICES.md for upstream provenance.
use super::Controller;
use super::models::{FinalizedState, PickHistoryView, PickModel, Row, RowState, UiEvent};
use super::session::Session;
use crate::settings::MULTI_CHANNEL;
use crate::timing::Route;
use oddly_platform::Special;

impl Controller {
    pub(super) fn order_candidate_rows(&self, rows: &mut [Row]) {
        let settings = self.settings();
        if settings.auto_sort_channels {
            rows.sort_by_key(|row| {
                (
                    row.state == RowState::Skip,
                    std::cmp::Reverse(settings.pick_count(&row.provider_id)),
                )
            });
        }
    }

    pub(super) fn pick_key(&mut self, k: Special) {
        let Session::Pick(pick) = &mut self.session else {
            return;
        };
        if k == Special::Digit(0) {
            return;
        }
        if matches!(k, Special::Up | Special::Down | Special::Tab) {
            pick.choose_pending = false;
        }
        let history_open = pick.history_open;
        if history_open {
            let n = self.history.len();
            match k {
                Special::Tab | Special::Escape => {
                    if let Session::Pick(pick) = &mut self.session {
                        pick.history_open = false;
                    }
                    self.emit_pick(None);
                }
                Special::Up | Special::Down if n > 0 => {
                    if let Session::Pick(pick) = &mut self.session {
                        pick.history_sel = if k == Special::Down {
                            (pick.history_sel + 1) % n
                        } else {
                            (pick.history_sel + n - 1) % n
                        };
                    }
                    self.emit_pick(None);
                }
                Special::Digit(d) => {
                    let i = d as usize - 1;
                    if i < n {
                        self.choose_history_item(i);
                    }
                }
                Special::Enter if n > 0 => {
                    let sel = match &self.session {
                        Session::Pick(p) => p.history_sel.min(n - 1),
                        _ => return,
                    };
                    self.choose_history_item(sel);
                }
                _ => {}
            }
            return;
        }

        if k == Special::Tab {
            if let Session::Pick(pick) = &mut self.session {
                pick.user_picked = true;
                pick.history_open = true;
                pick.history_sel = 0;
                pick.expanded = true;
            }
            self.sync_picking_hook();
            self.emit_pick(None);
            return;
        }

        let (n, has_selectable_final, cur_sel_final, cur_sel) = {
            let Session::Pick(pick) = &self.session else {
                return;
            };
            let has_fin = pick.finalized.as_ref().is_some_and(|f| {
                matches!(f.state, FinalizedState::Ready | FinalizedState::Skipped)
            });
            (pick.rows.len(), has_fin, pick.sel_final, pick.sel)
        };

        if n == 0 {
            if k == Special::Escape {
                self.abort(None);
            }
            return;
        }

        match k {
            Special::Up | Special::Down => {
                if let Session::Pick(pick) = &mut self.session {
                    if has_selectable_final {
                        if pick.sel_final {
                            pick.sel_final = false;
                            pick.sel = if k == Special::Down { 0 } else { n - 1 };
                        } else if (k == Special::Up && pick.sel == 0)
                            || (k == Special::Down && pick.sel + 1 == n)
                        {
                            pick.sel_final = true;
                        } else {
                            pick.sel = if k == Special::Down {
                                (pick.sel + 1) % n
                            } else {
                                (pick.sel + n - 1) % n
                            };
                        }
                    } else {
                        pick.sel = if k == Special::Down {
                            (pick.sel + 1) % n
                        } else {
                            (pick.sel + n - 1) % n
                        };
                    }
                    pick.user_picked = true;
                }
                self.emit_pick(None);
            }
            Special::Digit(digit) => {
                let Some(i) = usize::from(digit).checked_sub(1).filter(|&index| index < n) else {
                    return;
                };
                if !cur_sel_final && cur_sel == i {
                    self.choose(i);
                } else {
                    if let Session::Pick(pick) = &mut self.session {
                        pick.sel_final = false;
                        pick.sel = i;
                        pick.user_picked = true;
                        pick.choose_pending = false;
                        pick.sel_remembered = true;
                    }
                    self.emit_pick(None);
                }
            }
            Special::Enter => {
                if cur_sel_final && has_selectable_final {
                    self.choose_final(Route::Manual);
                } else {
                    self.choose(cur_sel);
                }
            }
            Special::Escape => self.abort(None),
            Special::Tab => unreachable!(),
        }
    }

    pub(super) fn choose_final(&mut self, route: Route) {
        let (raw_text, ch, front, is_draft) = {
            let Session::Pick(pick) = &mut self.session else {
                return;
            };
            let Some(f) = &pick.finalized else {
                return;
            };
            if !matches!(f.state, FinalizedState::Ready | FinalizedState::Skipped) {
                return;
            }
            let ch = f
                .source_provider
                .clone()
                .unwrap_or_else(|| MULTI_CHANNEL.to_string());
            (f.text.clone(), ch, pick.front.take(), pick.draft)
        };
        let text = self.prepare_output_text(&raw_text);
        self.cancel();
        self.deliver_text(&text, &ch, front, is_draft, Some(route));
    }

    pub(super) fn choose_history_item(&mut self, i: usize) {
        let Some(item) = self.history.get(i).cloned() else {
            return;
        };
        let (front, is_draft) = match &mut self.session {
            Session::Pick(pick) => (pick.front.take(), pick.draft),
            _ => return,
        };
        self.cancel();
        self.deliver_text(&item.text, &item.provider_id, front, is_draft, None);
    }

    pub(super) fn choose(&mut self, i: usize) {
        let action = {
            let Session::Pick(pick) = &mut self.session else {
                return;
            };
            let Some(r) = pick.rows.get(i) else { return };
            match r.state {
                RowState::Listen | RowState::Wait => {
                    // 手动锁定后，取消已发起的优选和等待计时器，使已入队的旧回调失效。
                    pick.abort_post_process_tasks();
                    pick.sel_final = false;
                    pick.sel = i;
                    pick.user_picked = true;
                    pick.choose_pending = true;
                    0u8 // pending -> end without hover_release override
                }
                RowState::Final => 1u8,
                RowState::Error | RowState::Skip => {
                    pick.sel_final = false;
                    pick.sel = i;
                    pick.user_picked = true;
                    pick.choose_pending = false;
                    2u8 // shake
                }
            }
        };

        match action {
            0 => {
                // 用户显式选中仍在转写的行：传入 allow_hover_release=false，防止 end() 用 hovered_target 覆盖用户选择
                self.end_inner(false);
                if matches!(self.session, Session::Pick(_)) {
                    self.emit_pick(None);
                }
            }
            2 => {
                self.emit_pick(Some(i));
            }
            _ => self.commit_row(i, true),
        }
    }

    /// 智能优选和失败回退沿用上次选中逻辑，只有用户确认的有效候选参与排名。
    pub(super) fn commit_row(&mut self, i: usize, explicitly_chosen: bool) {
        let Session::Pick(pick) = &mut self.session else {
            return;
        };
        if !explicitly_chosen && (pick.user_picked || pick.history_open) {
            pick.expanded = true;
            self.sync_picking_hook();
            self.emit_pick(None);
            return;
        }
        let Some(row) = pick.rows.get(i).filter(|r| r.state == RowState::Final) else {
            return;
        };
        let pid = row.provider_id.clone();
        let raw_text = row.text.clone();
        let alternatives: Vec<String> = if explicitly_chosen
            && !pick.capture_lost
            && self.cached_settings.vocabulary.learn_from_choices
        {
            pick.rows
                .iter()
                .enumerate()
                .filter(|(j, r)| *j != i && r.state == RowState::Final && !r.text.trim().is_empty())
                .map(|(_, r)| r.text.clone())
                .collect()
        } else {
            Vec::new()
        };
        let front = pick.front.take();
        let is_draft = pick.draft;
        let text = self.prepare_output_text(&raw_text);
        self.save_settings_mut(|s| {
            s.last_pick = Some(pid.clone());
            if explicitly_chosen && !text.trim().is_empty() {
                s.record_pick(&pid);
                let alternatives: Vec<_> = alternatives.iter().map(String::as_str).collect();
                s.vocabulary.observe_choice(&raw_text, &alternatives);
            }
        });
        self.cancel();
        let route = if explicitly_chosen {
            Route::Manual
        } else {
            Route::Automatic
        };
        self.deliver_text(&text, &pid, front, is_draft, Some(route));
    }

    pub(super) fn emit_pick(&mut self, shake_row: Option<usize>) {
        self.partial_dirty = false;
        let Session::Pick(pick) = &self.session else {
            return;
        };
        let s = self.settings();
        let history = pick.history_open.then(|| PickHistoryView {
            enabled: s.history_enabled,
            items: self.history.snapshot(),
            sel: pick.history_sel,
        });
        let _ = self.ui_tx.send(UiEvent::Pick(PickModel {
            session: pick.session_id,
            visible: true,
            expanded: pick.expanded,
            recording: self.recording,
            draft: pick.draft,
            hover_release: pick.hover_release,
            hover_anchor: pick.hover_anchor,
            hovered: pick.hovered_target,
            locked_pending: pick.choose_pending,
            can_retry_llm: self.can_retry_llm(pick.session_id),
            hold_key_name: s.hold_name(),
            rows: pick.rows.clone(),
            sel: pick.sel,
            sel_final: pick.sel_final,
            finalized: pick.finalized.clone(),
            jev: pick.jev_status,
            history,
            shake_row,
            caret: pick.caret,
        }));
    }

    pub(super) fn emit_pick_hidden(&self, session_id: u64) {
        let _ = self.ui_tx.send(UiEvent::Pick(PickModel {
            session: session_id,
            visible: false,
            ..Default::default()
        }));
    }
}
