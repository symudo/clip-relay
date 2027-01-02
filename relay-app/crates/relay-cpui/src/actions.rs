use crate::filter::ListNavStep;
use crate::worker::{
    persist_pinned_async, persist_unchecked_async, spawn_copy_native, spawn_delete_item,
    spawn_export_ai, spawn_ingest_clipboard, spawn_ingest_paths, spawn_load_full_text_for_edit,
    spawn_load_item_detail, spawn_load_preview, spawn_save_inline_edit, spawn_save_item,
    spawn_save_settings, spawn_set_item_tags,
};
use crate::ClipRelayApp;
use cpui::{Key, Shortcut, Ui};
use relay_core::clipboard::parse_excluded_apps_input;
use relay_core::storage::{normalize_tags, ItemKind, RelaySettings};
use relay_ui_common::{PendingToast, ThemeChoice};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) const PENDING_DELETE_UNDO_WINDOW: Duration = Duration::from_secs(10);
pub(crate) const PENDING_DELETE_EXTEND_STEP: Duration = Duration::from_secs(10);
pub(crate) const PENDING_DELETE_MAX_EXTENSIONS: u8 = 10;
pub(crate) const PENDING_DELETE_HARD_CAP: Duration = Duration::from_secs(120);

pub(crate) struct InlineEditState {
    pub(crate) item_id: String,
    pub(crate) is_text_item: bool,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) original_body: String,
    pub(crate) body_editable: bool,
    pub(crate) body_unavailable_reason: Option<String>,
    pub(crate) body_loading: bool,
    pub(crate) body_load_seq: u64,
    pub(crate) was_redacted_on_open: bool,
    pub(crate) saving: bool,
    pub(crate) focus_title_requested: bool,
}

impl ClipRelayApp {
    pub(crate) fn sync_archive_cache_for_selection(&self) {
        let active_sha = self
            .selected_item()
            .filter(|it| matches!(it.kind, ItemKind::Archive | ItemKind::Code))
            .map(|it| it.blob_sha256.as_str());
        self.core.archive_cache.retain_sha256(active_sha);
    }

    pub(crate) fn select_item(&mut self, id: String) {
        if self.selected_id.as_deref() == Some(id.as_str()) {
            return;
        }
        self.inline_edit = None;
        self.tag_input_open = false;
        self.tag_input_value.clear();
        self.selected_id = Some(id.clone());
        self.settings.selected_item_id = Some(id);
        self.collapsed_dirs.clear();
        self.tree_filter.clear();
        self.tree_version = self.tree_version.wrapping_add(1);
        self.active_preview = None;
        self.sync_archive_cache_for_selection();
        self.save_settings_async(false);
        self.request_default_preview_for_selected();
    }

    pub(crate) fn start_inline_edit_for_selected(&mut self) {
        let Some(item_id) = self.selected_id.clone() else {
            return;
        };
        let Some(item) = self.items.iter().find(|it| it.id == item_id).cloned() else {
            return;
        };
        let is_text_item = item.kind == ItemKind::Text;
        let was_redacted_on_open = is_text_item && self.core.is_item_redacted(&item.id);
        self.inline_edit_seq = self.inline_edit_seq.wrapping_add(1);
        let seq = self.inline_edit_seq;
        self.inline_edit = Some(InlineEditState {
            item_id: item.id.clone(),
            is_text_item,
            title: item.title,
            body: String::new(),
            original_body: String::new(),
            body_editable: false,
            body_unavailable_reason: None,
            body_loading: is_text_item,
            body_load_seq: seq,
            was_redacted_on_open,
            saving: false,
            focus_title_requested: true,
        });
        if is_text_item {
            spawn_load_full_text_for_edit(
                Arc::clone(&self.core),
                seq,
                item.id,
                self.tx.clone(),
                self.waker.clone(),
            );
        }
    }

    pub(crate) fn cancel_inline_edit(&mut self) {
        if self.inline_edit.as_ref().is_some_and(|e| e.saving) {
            return;
        }
        self.inline_edit = None;
    }

    pub(crate) fn save_inline_edit(&mut self) {
        let (seq, item_id, trimmed_title, new_text) = {
            let Some(edit) = self.inline_edit.as_mut() else {
                return;
            };
            if edit.saving {
                return;
            }
            if edit.is_text_item && edit.body_loading {
                self.status_text = "正在加载完整未截断正文，请稍候再保存".to_string();
                self.status_is_error = false;
                return;
            }
            let trimmed_title = edit.title.trim().to_string();
            if trimmed_title.is_empty() {
                self.status_text = "标题不能为空".to_string();
                self.status_is_error = true;
                self.pending_toasts.push(PendingToast {
                    text: "标题不能为空".to_string(),
                    is_error: true,
                });
                return;
            }
            let new_text =
                if edit.is_text_item && edit.body_editable && edit.body != edit.original_body {
                    Some(edit.body.clone())
                } else {
                    None
                };
            edit.saving = true;
            (edit.body_load_seq, edit.item_id.clone(), trimmed_title, new_text)
        };
        self.busy_count += 1;
        spawn_save_inline_edit(
            Arc::clone(&self.core),
            seq,
            item_id,
            trimmed_title,
            new_text,
            self.settings.exclude_sensitive_by_default,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    pub(crate) fn add_tags_to_item(&mut self, item_id: &str, raw_input: &str) {
        let Some(item) = self.items.iter().find(|it| it.id == item_id) else {
            return;
        };
        let mut next_tags = item.tags.clone();
        for token in raw_input.split(|c: char| c.is_whitespace() || c == ',' || c == '，') {
            let cleaned = token.trim().trim_start_matches('#').trim();
            if !cleaned.is_empty() {
                next_tags.push(cleaned.to_string());
            }
        }
        let normalized = normalize_tags(&next_tags);
        if normalized == item.tags {
            return;
        }
        self.busy_count += 1;
        spawn_set_item_tags(
            Arc::clone(&self.core),
            item_id.to_string(),
            normalized,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    pub(crate) fn remove_tag_from_item(&mut self, item_id: &str, tag_to_remove: &str) {
        let Some(item) = self.items.iter().find(|it| it.id == item_id) else {
            return;
        };
        let next_tags: Vec<String> = item
            .tags
            .iter()
            .filter(|t| t.as_str() != tag_to_remove)
            .cloned()
            .collect();
        if next_tags.len() == item.tags.len() {
            return;
        }
        self.busy_count += 1;
        spawn_set_item_tags(
            Arc::clone(&self.core),
            item_id.to_string(),
            next_tags,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    pub(crate) fn step_selection(&mut self, step: ListNavStep) {
        self.ensure_filtered_cache();
        let len = self.cached_filtered_indices.len();
        if len == 0 {
            return;
        }
        let current_pos = self.selected_id.as_deref().and_then(|sel| {
            self.cached_filtered_indices
                .iter()
                .position(|&idx| self.items[idx].id == sel)
        });
        let next_pos = match step {
            ListNavStep::Down => current_pos.map_or(0, |pos| (pos + 1).min(len - 1)),
            ListNavStep::Up => current_pos.map_or(len - 1, |pos| pos.saturating_sub(1)),
            ListNavStep::Home => 0,
            ListNavStep::End => len - 1,
        };
        let next_id = self.items[self.cached_filtered_indices[next_pos]]
            .id
            .clone();
        self.select_item(next_id);
        self.scroll_to_selected = true;
    }

    pub(crate) fn active_filtered_selected_id(&mut self) -> Option<String> {
        self.ensure_filtered_cache();
        let sel = self.selected_id.as_deref()?;
        self.cached_filtered_indices
            .iter()
            .any(|&idx| self.items[idx].id == sel)
            .then(|| sel.to_string())
    }

    pub(crate) fn toggle_selected_checked(&mut self) {
        let Some(id) = self.active_filtered_selected_id() else {
            return;
        };
        if !self.checked_ids.remove(&id) {
            self.checked_ids.insert(id);
        }
    }

    pub(crate) fn delete_selected_item(&mut self) {
        let Some(id) = self.active_filtered_selected_id() else {
            return;
        };
        self.schedule_delete(id);
    }

    pub(crate) fn is_search_settling(&self) -> bool {
        self.search_debounce.has_pending()
            || (!self.search_query.trim().is_empty() && self.search_match_ids.is_none())
    }

    pub(crate) fn trigger_keyboard_export(&mut self, direct_paste: bool) {
        self.ensure_filtered_cache();
        if direct_paste && self.is_search_settling() {
            if self.search_debounce.has_pending() {
                self.dispatch_search_query();
            }
            return;
        }
        if self.cached_filtered_indices.is_empty() {
            if self.search_debounce.has_pending() {
                self.dispatch_search_query();
            }
            return;
        }
        if self.checked_ids.is_empty() && self.active_filtered_selected_id().is_none() {
            let first_id = self.items[self.cached_filtered_indices[0]].id.clone();
            self.select_item(first_id);
            self.scroll_to_selected = true;
        }
        self.trigger_export_ai_with_paste(None, direct_paste);
    }

    pub(crate) fn trigger_keyboard_native_copy(&mut self, direct_paste: bool) {
        self.ensure_filtered_cache();
        if direct_paste && self.is_search_settling() {
            if self.search_debounce.has_pending() {
                self.dispatch_search_query();
            }
            return;
        }
        if self.cached_filtered_indices.is_empty() {
            if self.search_debounce.has_pending() {
                self.dispatch_search_query();
            }
            return;
        }
        let target_id = if let Some(id) = self.active_filtered_selected_id() {
            id
        } else {
            let first_id = self.items[self.cached_filtered_indices[0]].id.clone();
            self.select_item(first_id.clone());
            self.scroll_to_selected = true;
            first_id
        };
        self.trigger_copy_native(target_id, direct_paste);
    }

    pub(crate) fn trigger_copy_native(&mut self, item_id: String, direct_paste: bool) {
        #[cfg(test)]
        if let Some(log) = &mut self.test_native_copy_log {
            log.push((item_id, direct_paste));
            self.status_text = "测试桩：已捕获原生复制请求".to_string();
            self.status_is_error = false;
            return;
        }
        self.busy_count += 1;
        spawn_copy_native(
            Arc::clone(&self.core),
            item_id,
            direct_paste,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    pub(crate) fn request_preview(&mut self, item_id: String, entry_path: String) {
        self.preview_seq = self.preview_seq.wrapping_add(1);
        let seq = self.preview_seq;
        spawn_load_preview(
            Arc::clone(&self.core),
            seq,
            item_id,
            entry_path,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    pub(crate) fn request_item_detail(&mut self, item_id: String) {
        self.detail_seq = self.detail_seq.wrapping_add(1);
        let seq = self.detail_seq;
        self.detail_loading_id = Some(item_id.clone());
        spawn_load_item_detail(
            Arc::clone(&self.core),
            seq,
            item_id,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    pub(crate) fn request_default_preview_for_selected(&mut self) {
        let Some(item) = self.selected_item().cloned() else {
            self.detail_seq = self.detail_seq.wrapping_add(1);
            self.detail_loading_id = None;
            self.active_preview = None;
            return;
        };
        match item.kind {
            ItemKind::Image => {
                self.detail_seq = self.detail_seq.wrapping_add(1);
                self.detail_loading_id = None;
                self.request_preview(item.id, item.title);
            }
            ItemKind::Text => {
                self.request_preview(item.id.clone(), "text".to_string());
                if !self.detail_cache.contains_key(&item.id) {
                    self.request_item_detail(item.id);
                }
            }
            ItemKind::Archive | ItemKind::Code => {
                if let Some(detail) = self.detail_cache.get(&item.id) {
                    self.detail_seq = self.detail_seq.wrapping_add(1);
                    self.detail_loading_id = None;
                    if let Some(first) = detail.manifest.first() {
                        let first_path = first.path.clone();
                        self.request_preview(item.id, first_path);
                    } else {
                        self.active_preview = None;
                    }
                } else {
                    self.active_preview = None;
                    self.request_item_detail(item.id);
                }
            }
            ItemKind::File => {
                self.detail_seq = self.detail_seq.wrapping_add(1);
                self.detail_loading_id = None;
                self.active_preview = None;
            }
        }
    }

    pub(crate) fn trigger_paste_ingest(&mut self) {
        self.busy_count += 1;
        self.status_text = "正在读取剪贴板并入库…".to_string();
        self.status_is_error = false;
        spawn_ingest_clipboard(Arc::clone(&self.core), self.tx.clone(), self.waker.clone());
    }

    pub(crate) fn trigger_ingest_paths(&mut self, paths: Vec<std::path::PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.busy_count += 1;
        self.status_text = format!("正在打包入库 {} 项…", paths.len());
        self.status_is_error = false;
        spawn_ingest_paths(
            Arc::clone(&self.core),
            paths,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    pub(crate) fn trigger_export_ai(&mut self, explicit_ids: Option<Vec<String>>) {
        self.trigger_export_ai_with_paste(explicit_ids, false);
    }

    pub(crate) fn trigger_export_ai_with_paste(
        &mut self,
        explicit_ids: Option<Vec<String>>,
        direct_paste: bool,
    ) {
        let ids = if let Some(list) = explicit_ids {
            list
        } else if !self.checked_ids.is_empty() {
            self.items
                .iter()
                .filter(|it| self.checked_ids.contains(&it.id))
                .map(|it| it.id.clone())
                .collect()
        } else if let Some(sel) = &self.selected_id {
            vec![sel.clone()]
        } else if let Some(first) = self.items.first() {
            vec![first.id.clone()]
        } else {
            Vec::new()
        };

        if ids.is_empty() {
            self.status_text = "请先粘贴或拖入至少 1 条记录".to_string();
            self.status_is_error = true;
            self.pending_toasts.push(PendingToast {
                text: self.status_text.clone(),
                is_error: true,
            });
            return;
        }

        #[cfg(test)]
        if let Some(log) = &mut self.test_export_log {
            log.push(ids);
            if let Some(dp_log) = &mut self.test_export_direct_paste_log {
                dp_log.push(direct_paste);
            }
            self.status_text = "测试桩：已捕获导出请求".to_string();
            self.status_is_error = false;
            return;
        }

        self.busy_count += 1;
        self.status_text = if ids.len() > 1 {
            format!("正在合并打包 {} 项并写入剪贴板…", ids.len())
        } else {
            "正在编码并写入剪贴板…".to_string()
        };
        self.status_is_error = false;
        spawn_export_ai(
            Arc::clone(&self.core),
            ids,
            direct_paste,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    pub(crate) fn current_persisted_settings(&self) -> RelaySettings {
        let mut s = self.settings.clone();
        if let Some((w, h)) = self.latest_normal_size {
            s.window_width = w;
            s.window_height = h;
        }
        s.sidebar_width = self.sidebar_width.clamp(256.0, 460.0);
        s.tree_pane_height = self.tree_pane_height.clamp(130.0, 520.0);
        s.preview_word_wrap = self.preview_word_wrap;
        s.font_scale_preset = self.font_scale.as_str().to_string();
        s.theme_mode = Some(self.theme_choice.as_str().to_string());
        s.dark_mode = self.theme_choice != ThemeChoice::Light;
        s.filter_kind = self.filter_kind.as_str().to_string();
        s.selected_item_id = self.selected_id.clone();
        s.max_archive_mb = self.set_max_archive_mb.clamp(5, 500) as usize;
        s.chunk_size_mb = self.set_chunk_size_mb.min(5000) as usize;
        s.max_items = self.set_max_items.clamp(10, 5000) as usize;
        s.max_total_mb = self.set_max_total_mb.clamp(50, 20_000) as usize;
        s.excluded_apps = parse_excluded_apps_input(&self.set_excluded_apps_input);
        s
    }

    pub(crate) fn save_settings_async(&mut self, enforce_retention: bool) {
        let s = self.current_persisted_settings();
        self.settings = s.clone();
        spawn_save_settings(
            Arc::clone(&self.core),
            s,
            enforce_retention,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    pub(crate) fn flush_pending_excluded_apps_if_dirty(&mut self) {
        if parse_excluded_apps_input(&self.set_excluded_apps_input) != self.settings.excluded_apps {
            self.save_settings_async(false);
        }
    }

    pub(crate) fn update_unchecked(&mut self, item_id: &str, next: Vec<String>) {
        if let Some(detail) = self.detail_cache.get_mut(item_id) {
            let detail = Arc::make_mut(detail);
            let prev = detail.unchecked_paths.clone();
            detail.unchecked_paths = next.clone();
            self.tree_version = self.tree_version.wrapping_add(1);
            self.next_mutation_seq = self.next_mutation_seq.wrapping_add(1);
            let seq = self.next_mutation_seq;
            self.unchecked_mutation_seq.insert(item_id.to_string(), seq);
            persist_unchecked_async(
                Arc::clone(&self.core),
                item_id.to_string(),
                next,
                prev,
                seq,
                self.tx.clone(),
                self.waker.clone(),
            );
        }
    }

    pub(crate) fn toggle_pin(&mut self, item_id: &str) {
        if let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) {
            let prev = item.pinned;
            let next = !prev;
            item.pinned = next;
            self.stats.pinned_items = self.items.iter().filter(|it| it.pinned).count();
            self.items.sort_by(|a, b| {
                b.pinned
                    .cmp(&a.pinned)
                    .then_with(|| b.updated_at.cmp(&a.updated_at))
            });
            self.items_version = self.items_version.wrapping_add(1);
            self.next_mutation_seq = self.next_mutation_seq.wrapping_add(1);
            let seq = self.next_mutation_seq;
            self.pin_mutation_seq.insert(item_id.to_string(), seq);
            persist_pinned_async(
                Arc::clone(&self.core),
                item_id.to_string(),
                next,
                prev,
                seq,
                self.tx.clone(),
                self.waker.clone(),
            );
        }
    }

    pub(crate) fn reset_pending_delete_timer_state(&mut self) {
        self.pending_delete_window = PENDING_DELETE_UNDO_WINDOW;
        self.pending_delete_extensions = 0;
        self.pending_delete_hovered = false;
        self.pending_delete_hover_since = None;
        self.pending_delete_paused_accum = Duration::ZERO;
        self.pending_delete_active.store(false, Ordering::SeqCst);
    }

    pub(crate) fn pending_delete_remaining(&self, started: Instant) -> Duration {
        let total_elapsed = started.elapsed();
        let hard_remaining = PENDING_DELETE_HARD_CAP.saturating_sub(total_elapsed);
        let live_pause = self
            .pending_delete_hover_since
            .map(|t| t.elapsed())
            .unwrap_or(Duration::ZERO);
        let effective_elapsed =
            total_elapsed.saturating_sub(self.pending_delete_paused_accum.saturating_add(live_pause));
        let window_remaining = self.pending_delete_window.saturating_sub(effective_elapsed);
        window_remaining.min(hard_remaining)
    }

    pub(crate) fn extend_pending_delete(&mut self) {
        if self.pending_delete.is_some()
            && self.pending_delete_extensions < PENDING_DELETE_MAX_EXTENSIONS
        {
            self.pending_delete_extensions += 1;
            self.pending_delete_window = self
                .pending_delete_window
                .saturating_add(PENDING_DELETE_EXTEND_STEP)
                .min(PENDING_DELETE_HARD_CAP);
        }
    }

    pub(crate) fn check_pending_delete_expiry(&mut self) {
        let Some((_, started)) = self.pending_delete else {
            return;
        };
        let total_elapsed = started.elapsed();
        if total_elapsed >= PENDING_DELETE_HARD_CAP {
            self.flush_pending_delete();
            return;
        }
        if self.pending_delete_hovered {
            if let Some(prev) = self.pending_delete_hover_since.replace(Instant::now()) {
                self.pending_delete_paused_accum = self
                    .pending_delete_paused_accum
                    .saturating_add(prev.elapsed());
            }
            return;
        } else if let Some(prev) = self.pending_delete_hover_since.take() {
            self.pending_delete_paused_accum = self
                .pending_delete_paused_accum
                .saturating_add(prev.elapsed());
        }
        let effective_elapsed = total_elapsed.saturating_sub(self.pending_delete_paused_accum);
        if effective_elapsed >= self.pending_delete_window {
            self.flush_pending_delete();
        }
    }

    pub(crate) fn spawn_pending_delete_ticker(&self) {
        let Some(waker) = self.waker.clone() else {
            return;
        };
        if self
            .pending_delete_ticker_running
            .swap(true, Ordering::SeqCst)
        {
            return;
        }
        let active = Arc::clone(&self.pending_delete_active);
        let running = Arc::clone(&self.pending_delete_ticker_running);
        let generation = Arc::clone(&self.pending_delete_generation);
        let max_ticks = PENDING_DELETE_HARD_CAP.as_secs() + 2;
        std::thread::spawn(move || {
            run_pending_delete_ticker_loop(
                active,
                running,
                generation,
                Duration::from_secs(1),
                max_ticks,
                move || waker.wake(),
            );
        });
    }

    pub(crate) fn schedule_delete(&mut self, id: String) {
        let Some(target) = self.items.iter().find(|it| it.id == id) else {
            return;
        };
        if target.pinned {
            let msg = "已置顶条目受保护，请先取消置顶后再删除".to_string();
            self.status_text = msg.clone();
            self.status_is_error = true;
            self.pending_toasts.push(PendingToast {
                text: msg,
                is_error: true,
            });
            return;
        }
        let title = target.title.clone();
        let deleted_sha = target.blob_sha256.clone();
        self.flush_pending_delete();
        self.core.archive_cache.evict_sha256(&deleted_sha);
        self.checked_ids.remove(&id);
        self.multipart = None;
        self.reset_pending_delete_timer_state();
        self.pending_delete = Some((id.clone(), Instant::now()));
        self.pending_delete_generation
            .fetch_add(1, Ordering::SeqCst);
        self.pending_delete_active.store(true, Ordering::SeqCst);
        self.items_version = self.items_version.wrapping_add(1);

        if self.selected_id.as_deref() == Some(id.as_str()) {
            self.selected_id = self
                .items
                .iter()
                .find(|it| it.id != id)
                .map(|it| it.id.clone());
            self.settings.selected_item_id = self.selected_id.clone();
            self.collapsed_dirs.clear();
            self.tree_filter.clear();
            self.tree_version = self.tree_version.wrapping_add(1);
            self.active_preview = None;
            self.sync_archive_cache_for_selection();
            self.request_default_preview_for_selected();
        }

        self.status_text = format!(
            "已删除「{title}」（{} 秒内可撤销，悬停暂停或按 Ctrl+Z 恢复）",
            PENDING_DELETE_UNDO_WINDOW.as_secs()
        );
        self.status_is_error = false;
        self.spawn_pending_delete_ticker();
    }

    pub(crate) fn undo_pending_delete(&mut self) {
        let Some((id, _)) = self.pending_delete.take() else {
            return;
        };
        self.reset_pending_delete_timer_state();
        self.items_version = self.items_version.wrapping_add(1);
        if self.selected_id.is_none() && self.items.iter().any(|it| it.id == id) {
            self.selected_id = Some(id.clone());
            self.settings.selected_item_id = Some(id);
            self.request_default_preview_for_selected();
        }
        self.status_text = "已撤销删除".to_string();
        self.status_is_error = false;
        self.pending_toasts.push(PendingToast {
            text: "已撤销删除".to_string(),
            is_error: false,
        });
    }

    pub(crate) fn flush_pending_delete(&mut self) {
        let Some((id, _)) = self.pending_delete.take() else {
            return;
        };
        self.reset_pending_delete_timer_state();
        self.items_version = self.items_version.wrapping_add(1);
        self.busy_count += 1;
        spawn_delete_item(
            Arc::clone(&self.core),
            id,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    pub(crate) fn flush_pending_delete_sync(&mut self) {
        let Some((id, _)) = self.pending_delete.take() else {
            return;
        };
        self.reset_pending_delete_timer_state();
        self.items_version = self.items_version.wrapping_add(1);
        let _ = self.core.with_db(|db| {
            let deleted_sha = db
                .get_item_blob_ref(&id)
                .ok()
                .flatten()
                .map(|r| r.blob_sha256);
            db.delete_item(&id)?;
            if let Some(sha) = deleted_sha {
                self.core.archive_cache.evict_sha256(&sha);
            }
            Ok(())
        });
    }

    pub(crate) fn handle_file_drop_and_dialogs(&mut self, ui: &mut Ui<'_>) {
        // Handle OS file drag-and-drop
        let dropped: Vec<std::path::PathBuf> = ui.dropped_files().to_vec();
        if !dropped.is_empty() {
            self.trigger_ingest_paths(dropped);
        }

        // Handle asynchronous native file dialog results
        if let Some(paths) = ui.file_dialog_result("pick-folder").map(|s| s.to_vec()) {
            self.trigger_ingest_paths(paths);
        }
        if let Some(paths) = ui.file_dialog_result("pick-files").map(|s| s.to_vec()) {
            self.trigger_ingest_paths(paths);
        }
        if let Some([target]) = ui.file_dialog_result("save-item") {
            let target_path = target.clone();
            if let Some(item_id) = self.pending_save_item_id.take() {
                self.busy_count += 1;
                spawn_save_item(
                    Arc::clone(&self.core),
                    item_id,
                    target_path,
                    self.tx.clone(),
                    self.waker.clone(),
                );
            }
        }
    }

    pub(crate) fn handle_global_shortcuts(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: bool,
        search_input_focused: bool,
        hotkey_recording_this_frame: bool,
    ) {
        // Global shortcuts (never hijack active text/number inputs, open modals, or hotkey recording)
        let dialog_open = ui.is_dialog_open("settings") || ui.is_dialog_open("confirm-clear");
        if !dialog_open && !self.hotkey_recording && !hotkey_recording_this_frame {
            let shift_enter_pressed = ui.shortcut_pressed(Shortcut::new(Key::Enter).shift())
                || (search_input_focused
                    && ui
                        .input()
                        .shortcuts
                        .contains(&Shortcut::new(Key::Enter).shift()));
            if self.inline_edit.is_some() {
                if ui.shortcut_pressed(Shortcut::command('s')) {
                    self.save_inline_edit();
                } else if ui.take_key(Key::Escape) {
                    self.cancel_inline_edit();
                }
            } else if ui.shortcut_pressed(Shortcut::command('f')) {
                self.focus_search_requested = true;
            } else if !any_input_focused
                && self.pending_delete.is_some()
                && ui.shortcut_pressed(Shortcut::command('z'))
            {
                self.undo_pending_delete();
            } else if !any_input_focused && ui.take_key(Key::F2) {
                self.start_inline_edit_for_selected();
            } else if !any_input_focused && ui.shortcut_pressed(Shortcut::command('c')) {
                self.trigger_keyboard_export(false);
            } else if !any_input_focused && ui.shortcut_pressed(Shortcut::command('v')) {
                self.trigger_paste_ingest();
            } else if (!any_input_focused || search_input_focused) && ui.take_key(Key::Up) {
                self.step_selection(ListNavStep::Up);
            } else if (!any_input_focused || search_input_focused) && ui.take_key(Key::Down) {
                self.step_selection(ListNavStep::Down);
            } else if !any_input_focused && ui.take_key(Key::Home) {
                self.step_selection(ListNavStep::Home);
            } else if !any_input_focused && ui.take_key(Key::End) {
                self.step_selection(ListNavStep::End);
            } else if !any_input_focused && ui.take_key(Key::Space) {
                self.toggle_selected_checked();
            } else if !any_input_focused && ui.take_key(Key::Delete) {
                self.delete_selected_item();
            } else if (!any_input_focused || search_input_focused) && shift_enter_pressed {
                let _ = ui.take_key(Key::Enter);
                self.trigger_keyboard_native_copy(self.settings.direct_paste_on_enter);
            } else if (!any_input_focused || search_input_focused) && ui.take_key(Key::Enter) {
                self.trigger_keyboard_export(self.settings.direct_paste_on_enter);
            } else if !any_input_focused
                && !self.input_focused_last_frame
                && ui.take_key(Key::Escape)
                && !self.checked_ids.is_empty()
            {
                self.checked_ids.clear();
            }
        }
    }
}

/// Bounded ticker loop for pending-delete auto-expiry wakeups.
/// Uses a monotonic `generation` counter so consecutive deletes reset the per-delete tick budget,
/// and double-checks `active` / `generation` after releasing `running` to close the TOCTOU race.
pub(crate) fn run_pending_delete_ticker_loop<F>(
    active: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    tick_interval: Duration,
    max_ticks_per_gen: u64,
    mut on_tick: F,
) where
    F: FnMut(),
{
    loop {
        let mut current_gen = generation.load(Ordering::SeqCst);
        let mut ticks_in_gen: u64 = 0;
        let mut broke_on_inactive = false;

        while ticks_in_gen < max_ticks_per_gen {
            std::thread::sleep(tick_interval);
            if !active.load(Ordering::SeqCst) {
                broke_on_inactive = true;
                break;
            }
            let observed_gen = generation.load(Ordering::SeqCst);
            if observed_gen != current_gen {
                current_gen = observed_gen;
                ticks_in_gen = 0;
            }
            ticks_in_gen += 1;
            on_tick();
        }

        running.store(false, Ordering::SeqCst);

        if active.load(Ordering::SeqCst)
            && (broke_on_inactive || generation.load(Ordering::SeqCst) != current_gen)
            && running
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            continue;
        }
        break;
    }
}
