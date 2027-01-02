use crate::filter::FilterKind;
use crate::platform::restart_ingest_pipe_toast;
use crate::worker::{spawn_search_items, AppEvent, SnapshotPayload};
use crate::ClipRelayApp;
use cpui::Waker;
use relay_core::protocol::ArchiveEntryMeta;
use relay_core::storage::{item_matches_query_fallback, ItemKind, RelayItemSummary};
use relay_ui_common::tree::build_flat_tree_rows;
use relay_ui_common::{MultipartState, PendingToast, SearchSyncOutcome};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ArchiveTreeStats {
    pub(crate) total_files: usize,
    pub(crate) selected_files: usize,
    pub(crate) total_tokens: usize,
    pub(crate) selected_tokens: usize,
    pub(crate) sensitive_count: usize,
    pub(crate) secret_match_total: usize,
}

pub(crate) fn compute_archive_tree_stats(
    manifest: &[ArchiveEntryMeta],
    unchecked_paths: &[String],
) -> ArchiveTreeStats {
    let unchecked_set: HashSet<&str> = unchecked_paths.iter().map(String::as_str).collect();
    let mut stats = ArchiveTreeStats {
        total_files: manifest.len(),
        ..ArchiveTreeStats::default()
    };
    for m in manifest {
        stats.total_tokens = stats.total_tokens.saturating_add(m.estimated_tokens);
        if !unchecked_set.contains(m.path.as_str()) {
            stats.selected_files += 1;
            stats.selected_tokens = stats.selected_tokens.saturating_add(m.estimated_tokens);
        }
        if m.is_sensitive {
            stats.sensitive_count += 1;
        }
        stats.secret_match_total = stats
            .secret_match_total
            .saturating_add(m.secret_match_count);
    }
    stats
}

impl ClipRelayApp {
    pub(crate) fn push_toast(&mut self, text: impl Into<String>, is_error: bool) {
        self.pending_toasts.push(PendingToast {
            text: text.into(),
            is_error,
        });
    }

    pub(crate) fn register_waker(&mut self, w: Waker) {
        if self.waker.is_none() {
            if let Ok(mut slot) = self.shared_waker.lock() {
                *slot = Some(w.clone());
            }
            self.waker = Some(w.clone());
            // Re-check quit_requested after storing the waker so a `--quit` signal arriving
            // during cold start immediately wakes the event loop instead of timing out.
            if self.quit_requested.load(Ordering::SeqCst) {
                w.wake();
            }
        }
        if !self.initial_preview_requested {
            self.initial_preview_requested = true;
            self.request_default_preview_for_selected();
        }
    }

    pub(crate) fn is_pending_delete(&self, id: &str) -> bool {
        self.pending_delete
            .as_ref()
            .map(|(pid, _)| pid == id)
            .unwrap_or(false)
    }

    pub(crate) fn visible_unpinned_count(&self) -> usize {
        self.items
            .iter()
            .filter(|it| !it.pinned && !self.is_pending_delete(&it.id))
            .count()
    }

    pub(crate) fn selected_item(&self) -> Option<&RelayItemSummary> {
        let id = self.selected_id.as_deref()?;
        if self.is_pending_delete(id) {
            return None;
        }
        self.items.iter().find(|it| it.id == id)
    }

    #[cfg(test)]
    pub(crate) fn count_for_filter(&self, filter: FilterKind) -> usize {
        self.items
            .iter()
            .filter(|it| !self.is_pending_delete(&it.id) && filter.matches(it))
            .count()
    }

    pub(crate) fn apply_search_sync_outcome(&mut self, outcome: SearchSyncOutcome) -> bool {
        match outcome {
            SearchSyncOutcome::Idle => false,
            SearchSyncOutcome::Cleared => {
                self.search_match_ids = None;
                self.search_version = self.search_version.wrapping_add(1);
                false
            }
            SearchSyncOutcome::Scheduled => {
                if self.search_match_ids.take().is_some() {
                    self.search_version = self.search_version.wrapping_add(1);
                }
                false
            }
            SearchSyncOutcome::Dispatch { seq, query } => {
                self.search_match_ids = None;
                self.search_version = self.search_version.wrapping_add(1);
                spawn_search_items(
                    Arc::clone(&self.core),
                    seq,
                    query,
                    self.tx.clone(),
                    self.waker.clone(),
                );
                true
            }
        }
    }

    pub(crate) fn dispatch_search_query(&mut self) {
        self.search_match_ids = None;
        self.search_version = self.search_version.wrapping_add(1);
        if let Some((seq, query)) = self.search_debounce.dispatch(&self.search_query) {
            spawn_search_items(
                Arc::clone(&self.core),
                seq,
                query,
                self.tx.clone(),
                self.waker.clone(),
            );
        }
    }

    pub(crate) fn sync_search_query(&mut self) {
        self.sync_search_query_at(Instant::now());
    }

    pub(crate) fn sync_search_query_at(&mut self, now: Instant) -> bool {
        let outcome = self.search_debounce.sync_at(
            &self.search_query,
            self.search_match_ids.is_some(),
            now,
            self.waker.clone(),
        );
        self.apply_search_sync_outcome(outcome)
    }

    pub(crate) fn flush_debounced_search_if_due(&mut self) {
        let outcome = self.search_debounce.flush_if_due(
            &self.search_query,
            self.search_match_ids.is_some(),
            Instant::now(),
            self.waker.clone(),
        );
        self.apply_search_sync_outcome(outcome);
    }

    pub(crate) fn ensure_filtered_cache(&mut self) {
        self.sync_search_query();
        let sig = (
            self.filter_kind,
            self.selected_tag.clone(),
            self.search_query.clone(),
            self.items_version,
            self.search_version,
        );
        if self.filter_cache_sig == sig {
            return;
        }
        let mut counts = [0usize; 6];
        let mut tag_map: HashMap<String, usize> = HashMap::new();
        for it in &self.items {
            if self.is_pending_delete(&it.id) {
                continue;
            }
            counts[0] += 1;
            match it.kind {
                ItemKind::Archive | ItemKind::Code => counts[1] += 1,
                ItemKind::Image => counts[2] += 1,
                ItemKind::File => counts[3] += 1,
                ItemKind::Text => counts[4] += 1,
            }
            if it.pinned {
                counts[5] += 1;
            }
            for tag in &it.tags {
                *tag_map.entry(tag.clone()).or_insert(0) += 1;
            }
        }
        self.cached_filter_counts = counts;
        let mut tag_counts: Vec<(String, usize)> = tag_map.into_iter().collect();
        tag_counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if let Some(ref active_tag) = self.selected_tag {
            if !tag_counts.iter().any(|(t, _)| t == active_tag) {
                self.selected_tag = None;
            }
        }
        self.cached_tag_counts = tag_counts;

        let q = self.search_query.trim().to_string();
        let active_tag = self.selected_tag.as_deref();
        self.cached_filtered_indices = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                if self.is_pending_delete(&it.id) {
                    return false;
                }
                if !self.filter_kind.matches(it) {
                    return false;
                }
                if let Some(tag) = active_tag {
                    if !it.tags.iter().any(|t| t == tag) {
                        return false;
                    }
                }
                if q.is_empty() {
                    return true;
                }
                if let Some(matched) = &self.search_match_ids {
                    return matched.contains(&it.id);
                }
                item_matches_query_fallback(&it.title, &it.preview_text, &it.tags, &q)
            })
            .map(|(i, _)| i)
            .collect();
        self.filter_cache_sig = (
            self.filter_kind,
            self.selected_tag.clone(),
            self.search_query.clone(),
            self.items_version,
            self.search_version,
        );
    }

    pub(crate) fn ensure_tree_cache(&mut self) {
        let Some(item_id) = self.selected_id.as_deref() else {
            self.cached_tree_rows.clear();
            self.cached_tree_stats = ArchiveTreeStats::default();
            self.tree_cache_sig = (String::new(), String::new(), u64::MAX);
            return;
        };
        let Some(detail) = self.detail_cache.get(item_id) else {
            self.cached_tree_rows.clear();
            self.cached_tree_stats = ArchiveTreeStats::default();
            self.tree_cache_sig = (String::new(), String::new(), u64::MAX);
            return;
        };
        if self.tree_cache_sig.0 == item_id
            && self.tree_cache_sig.1 == self.tree_filter
            && self.tree_cache_sig.2 == self.tree_version
        {
            return;
        }
        self.cached_tree_rows = build_flat_tree_rows(
            &detail.manifest,
            &detail.unchecked_paths,
            &self.collapsed_dirs,
            &self.tree_filter,
        );
        self.cached_tree_stats =
            compute_archive_tree_stats(&detail.manifest, &detail.unchecked_paths);
        self.tree_cache_sig = (item_id.to_string(), self.tree_filter.clone(), self.tree_version);
        #[cfg(test)]
        {
            self.tree_cache_rebuilds += 1;
        }
    }

    pub(crate) fn drain_events(&mut self) {
        self.flush_debounced_search_if_due();
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                AppEvent::Snapshot {
                    payload,
                    clears_busy,
                } => {
                    if clears_busy {
                        self.busy_count = self.busy_count.saturating_sub(1);
                    }
                    self.apply_snapshot(payload);
                    if !self.search_query.trim().is_empty() {
                        self.dispatch_search_query();
                    }
                }
                AppEvent::FullTextForEditLoaded { seq, item_id, text } => {
                    if let Some(edit) = self.inline_edit.as_mut() {
                        if edit.body_load_seq == seq && edit.item_id == item_id {
                            edit.original_body = text.clone();
                            edit.body = text;
                            edit.body_editable = true;
                            edit.body_unavailable_reason = None;
                            edit.body_loading = false;
                        }
                    }
                }
                AppEvent::FullTextForEditUnavailable {
                    seq,
                    item_id,
                    reason,
                } => {
                    if let Some(edit) = self.inline_edit.as_mut() {
                        if edit.body_load_seq == seq && edit.item_id == item_id {
                            edit.body_editable = false;
                            edit.body_unavailable_reason = Some(reason.clone());
                            edit.body_loading = false;
                            self.status_text = reason;
                            self.status_is_error = false;
                        }
                    }
                }
                AppEvent::FullTextForEditFailed {
                    seq,
                    item_id,
                    error,
                } => {
                    let matches_active = self
                        .inline_edit
                        .as_ref()
                        .map(|e| e.body_load_seq == seq && e.item_id == item_id)
                        .unwrap_or(false);
                    if matches_active {
                        self.inline_edit = None;
                        self.status_text = format!("加载完整正文失败: {error}");
                        self.status_is_error = true;
                        self.pending_toasts.push(PendingToast {
                            text: self.status_text.clone(),
                            is_error: true,
                        });
                    }
                }
                AppEvent::ItemEdited {
                    seq,
                    payload,
                    item_id,
                    detail,
                    reload_preview,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    if self
                        .inline_edit
                        .as_ref()
                        .is_some_and(|e| e.item_id == item_id && e.body_load_seq == seq)
                    {
                        self.inline_edit = None;
                    }
                    self.detail_cache.insert(item_id.clone(), Arc::new(detail));
                    self.tree_version = self.tree_version.wrapping_add(1);
                    self.apply_snapshot(payload);
                    if reload_preview && self.selected_id.as_deref() == Some(item_id.as_str()) {
                        self.request_default_preview_for_selected();
                    }
                    if !self.search_query.trim().is_empty() {
                        self.dispatch_search_query();
                    }
                }
                AppEvent::ItemEditFailed {
                    seq,
                    item_id,
                    error,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    if let Some(edit) = self.inline_edit.as_mut() {
                        if edit.item_id == item_id && edit.body_load_seq == seq {
                            edit.saving = false;
                        }
                    }
                    let msg = format!("保存修改失败: {error}");
                    self.status_text = msg.clone();
                    self.status_is_error = true;
                    self.pending_toasts.push(PendingToast {
                        text: msg,
                        is_error: true,
                    });
                }
                AppEvent::ItemDetail(loaded) => {
                    if self.items.iter().any(|it| it.id == loaded.item_id) {
                        self.detail_cache
                            .insert(loaded.item_id.clone(), Arc::new(loaded.detail));
                    }
                    if loaded.seq == self.detail_seq
                        && self.selected_id.as_deref() == Some(loaded.item_id.as_str())
                    {
                        self.detail_loading_id = None;
                        self.tree_version = self.tree_version.wrapping_add(1);
                        let first_path = self
                            .detail_cache
                            .get(&loaded.item_id)
                            .and_then(|d| d.manifest.first())
                            .map(|m| m.path.clone());
                        if let Some(path) = first_path {
                            self.request_preview(loaded.item_id, path);
                        } else {
                            self.active_preview = None;
                        }
                    }
                }
                AppEvent::ItemDetailFailed {
                    seq,
                    item_id,
                    error,
                } => {
                    if seq == self.detail_seq
                        && self.detail_loading_id.as_deref() == Some(item_id.as_str())
                    {
                        self.detail_loading_id = None;
                    }
                    self.status_text = format!("读取详情失败: {error}");
                    self.status_is_error = true;
                }
                AppEvent::SearchResults(res) => {
                    if res.seq == self.search_debounce.seq()
                        && res.query == self.search_query.trim()
                    {
                        self.search_match_ids = Some(res.matched_ids.into_iter().collect());
                        self.search_version = self.search_version.wrapping_add(1);
                    }
                }
                AppEvent::ExportDone(out) => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.status_text = out.status.clone();
                    self.status_is_error = false;
                    self.pending_toasts.push(PendingToast {
                        text: out.status,
                        is_error: false,
                    });
                    if out.parts.len() > 1 {
                        let mut copied = HashSet::new();
                        copied.insert(0);
                        self.multipart = Some(MultipartState {
                            archive_name: out.archive_name,
                            parts: out.parts,
                            copied_parts: copied,
                            last_copied_idx: 0,
                        });
                    } else {
                        self.multipart = None;
                        if out.direct_paste {
                            self.schedule_direct_paste_after_copy();
                        }
                    }
                }
                AppEvent::NativeCopyDone {
                    status,
                    direct_paste,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.status_text = status.clone();
                    self.status_is_error = false;
                    self.pending_toasts.push(PendingToast {
                        text: status,
                        is_error: false,
                    });
                    if direct_paste {
                        self.schedule_direct_paste_after_copy();
                    }
                }
                AppEvent::ItemRedactionUpdated {
                    item_id,
                    detail,
                    enabled,
                    redacted_count,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.detail_cache
                        .insert(item_id.clone(), Arc::new(detail));
                    self.tree_version = self.tree_version.wrapping_add(1);
                    if self.selected_id.as_deref() == Some(item_id.as_str()) {
                        let preview_path = self
                            .active_preview
                            .as_ref()
                            .filter(|p| p.item_id == item_id)
                            .map(|p| p.entry_path.clone());
                        if let Some(path) = preview_path {
                            self.request_preview(item_id.clone(), path);
                        } else {
                            self.request_default_preview_for_selected();
                        }
                    }
                    let msg = if enabled {
                        if redacted_count > 0 {
                            format!("已开启出站脱敏（{redacted_count} 处密钥将在导出/复制/另存为及预览时自动替换为 [REDACTED:RULE]，原文件不受影响）")
                        } else {
                            "已开启出站脱敏（原文件不受影响）".to_string()
                        }
                    } else {
                        "已撤销脱敏，恢复原始内容".to_string()
                    };
                    self.status_text = msg.clone();
                    self.status_is_error = false;
                    self.pending_toasts.push(PendingToast {
                        text: msg,
                        is_error: false,
                    });
                }
                AppEvent::ItemPlainTextOverrideUpdated {
                    item_id,
                    detail,
                    enabled,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    if self.items.iter().any(|it| it.id == item_id) {
                        self.detail_cache
                            .insert(item_id.clone(), Arc::new(detail));
                    }
                    self.tree_version = self.tree_version.wrapping_add(1);
                    if self.selected_id.as_deref() == Some(item_id.as_str()) {
                        let preview_path = self
                            .active_preview
                            .as_ref()
                            .filter(|p| p.item_id == item_id)
                            .map(|p| p.entry_path.clone());
                        if let Some(path) = preview_path {
                            self.request_preview(item_id.clone(), path);
                        } else {
                            self.request_default_preview_for_selected();
                        }
                    }
                    let msg = if enabled {
                        "已临时放行原样导出（仅本次会话生效，重启后恢复默认拦截，不修改数据库）"
                            .to_string()
                    } else {
                        "已恢复敏感密钥默认拦截".to_string()
                    };
                    self.status_text = msg.clone();
                    self.status_is_error = false;
                    self.pending_toasts.push(PendingToast {
                        text: msg,
                        is_error: false,
                    });
                }
                AppEvent::BatchRedactionUpdated {
                    updated,
                    redacted_count,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    let updated_count = updated.len();
                    let mut selected_affected = false;
                    for (item_id, detail) in updated {
                        if self.items.iter().any(|it| it.id == item_id) {
                            self.detail_cache
                                .insert(item_id.clone(), Arc::new(detail));
                        }
                        if self.selected_id.as_deref() == Some(item_id.as_str()) {
                            selected_affected = true;
                        }
                    }
                    self.tree_version = self.tree_version.wrapping_add(1);
                    if selected_affected {
                        if let Some(sel_id) = self.selected_id.clone() {
                            let preview_path = self
                                .active_preview
                                .as_ref()
                                .filter(|p| p.item_id == sel_id)
                                .map(|p| p.entry_path.clone());
                            if let Some(path) = preview_path {
                                self.request_preview(sel_id, path);
                            } else {
                                self.request_default_preview_for_selected();
                            }
                        }
                    }
                    let msg = if redacted_count > 0 {
                        format!(
                            "已批量为 {updated_count} 条纯文本开启出站脱敏（共 {redacted_count} 处密钥将在导出/复制/另存为时自动替换为 [REDACTED:RULE]，原文件不受影响）"
                        )
                    } else {
                        format!("已批量为 {updated_count} 条纯文本开启出站脱敏（原文件不受影响）")
                    };
                    self.status_text = msg.clone();
                    self.status_is_error = false;
                    self.pending_toasts.push(PendingToast {
                        text: msg,
                        is_error: false,
                    });
                }
                AppEvent::Preview(preview) => {
                    if preview.seq == self.preview_seq
                        && self.selected_id.as_deref() == Some(preview.item_id.as_str())
                    {
                        self.image_actual_size = false;
                        self.active_preview = Some(preview);
                    }
                }
                AppEvent::Message {
                    text,
                    is_error,
                    toast,
                    clears_busy,
                } => {
                    if clears_busy {
                        self.busy_count = self.busy_count.saturating_sub(1);
                    }
                    self.status_text = text.clone();
                    self.status_is_error = is_error;
                    if toast {
                        self.pending_toasts.push(PendingToast { text, is_error });
                    }
                }
                AppEvent::RollbackPinned {
                    item_id,
                    pinned,
                    seq,
                    error,
                } => {
                    if self.pin_mutation_seq.get(&item_id) != Some(&seq) {
                        continue;
                    }
                    self.pin_mutation_seq.remove(&item_id);
                    if let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) {
                        item.pinned = pinned;
                        self.stats.pinned_items =
                            self.items.iter().filter(|it| it.pinned).count();
                        self.items.sort_by(|a, b| {
                            b.pinned
                                .cmp(&a.pinned)
                                .then_with(|| b.updated_at.cmp(&a.updated_at))
                        });
                        self.items_version = self.items_version.wrapping_add(1);
                    }
                    self.status_text = error.clone();
                    self.status_is_error = true;
                    self.pending_toasts.push(PendingToast {
                        text: error,
                        is_error: true,
                    });
                }
                AppEvent::RollbackUnchecked {
                    item_id,
                    unchecked,
                    seq,
                    error,
                } => {
                    if self.unchecked_mutation_seq.get(&item_id) != Some(&seq) {
                        continue;
                    }
                    self.unchecked_mutation_seq.remove(&item_id);
                    if let Some(detail) = self.detail_cache.get_mut(&item_id) {
                        Arc::make_mut(detail).unchecked_paths = unchecked;
                        self.tree_version = self.tree_version.wrapping_add(1);
                    }
                    self.status_text = error.clone();
                    self.status_is_error = true;
                    self.pending_toasts.push(PendingToast {
                        text: error,
                        is_error: true,
                    });
                }
                AppEvent::IngestPipeStatusChanged => {}
                AppEvent::IngestPipeRestarted { server, status } => {
                    self.ingest_pipe_restarting = false;
                    if let Some(handle) = self.ingest_pipe_restart_thread.take() {
                        let _ = handle.join();
                    }
                    if self.core.shutting_down.load(Ordering::SeqCst) {
                        drop(server);
                        continue;
                    }
                    self.ingest_pipe = Some(server);
                    let (msg, is_error) = restart_ingest_pipe_toast(&status);
                    self.push_toast(msg, is_error);
                }
            }
        }
    }

    pub(crate) fn apply_snapshot(&mut self, snap: SnapshotPayload) {
        let had_visible_items = self.items.iter().any(|i| !self.is_pending_delete(&i.id));
        self.items = snap.items;
        self.stats = snap.stats;
        self.pin_mutation_seq.clear();
        self.unchecked_mutation_seq.clear();
        self.items_version = self.items_version.wrapping_add(1);
        self.tree_version = self.tree_version.wrapping_add(1);

        let all_db_ids: HashSet<String> = self.items.iter().map(|i| i.id.clone()).collect();
        self.core.retain_redacted_items(&all_db_ids);

        let valid_ids: HashSet<&str> = self
            .items
            .iter()
            .filter(|i| !self.is_pending_delete(&i.id))
            .map(|i| i.id.as_str())
            .collect();
        self.detail_cache
            .retain(|id, _| valid_ids.contains(id.as_str()));

        let mut selection_changed = false;
        if let Some(sel) = snap.select_id {
            if valid_ids.contains(sel.as_str()) {
                // New item pasted or dropped -> clear stale multi-select & ensure visible in list
                self.checked_ids.clear();
                if let Some(new_item) = self.items.iter().find(|i| i.id == sel) {
                    if !self.filter_kind.matches(new_item) {
                        self.filter_kind = FilterKind::All;
                    }
                    if let Some(ref active_tag) = self.selected_tag {
                        if !new_item.tags.iter().any(|t| t == active_tag) {
                            self.selected_tag = None;
                        }
                    }
                    if !self.search_query.trim().is_empty() {
                        self.search_query.clear();
                        self.search_debounce.reset();
                        self.search_match_ids = None;
                        self.search_version = self.search_version.wrapping_add(1);
                    }
                }
                self.selected_id = Some(sel.clone());
                self.settings.selected_item_id = Some(sel);
                self.collapsed_dirs.clear();
                self.tree_filter.clear();
                self.tree_version = self.tree_version.wrapping_add(1);
                self.scroll_to_selected = true;
                selection_changed = true;
                self.save_settings_async(false);
            } else {
                self.checked_ids.retain(|id| valid_ids.contains(id.as_str()));
            }
        } else {
            self.checked_ids.retain(|id| valid_ids.contains(id.as_str()));
            let needs_fallback_selection = !had_visible_items
                || self
                    .selected_id
                    .as_deref()
                    .map(|id| !valid_ids.contains(id))
                    .unwrap_or(true);
            if needs_fallback_selection {
                self.selected_id = self
                    .items
                    .iter()
                    .find(|i| !self.is_pending_delete(&i.id))
                    .map(|i| i.id.clone());
                self.settings.selected_item_id = self.selected_id.clone();
                self.collapsed_dirs.clear();
                self.tree_filter.clear();
                self.tree_version = self.tree_version.wrapping_add(1);
                self.scroll_to_selected = true;
                selection_changed = true;
                self.save_settings_async(false);
            }
        }

        if let Some(notice) = snap.background_ingest {
            let notice_valid = !self.is_pending_delete(&notice.item_id)
                && self.items.iter().any(|i| i.id == notice.item_id);
            if notice_valid {
                self.ide_ingest_banner = Some(notice);
            }
        } else if self
            .ide_ingest_banner
            .as_ref()
            .map(|n| {
                self.is_pending_delete(&n.item_id)
                    || !self.items.iter().any(|i| i.id == n.item_id)
            })
            .unwrap_or(false)
        {
            self.ide_ingest_banner = None;
        }

        if let Some(status) = snap.status {
            self.status_text = status.clone();
            self.status_is_error = snap.is_error;
            if snap.toast || snap.is_error {
                self.pending_toasts.push(PendingToast {
                    text: status,
                    is_error: snap.is_error,
                });
            }
        }

        if !self.search_query.trim().is_empty() {
            self.dispatch_search_query();
        }

        self.sync_archive_cache_for_selection();

        if selection_changed {
            self.request_default_preview_for_selected();
        }
    }
}
