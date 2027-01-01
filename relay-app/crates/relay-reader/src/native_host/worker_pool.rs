use super::export::{
    is_shutdown, prepare_export_bytes_with_shutdown, resolve_push_db_path,
    stream_chunk_frames_with_shutdown, ChunkStreamParams,
};
use super::framing::{send_push_error_with_fallback, send_response_with_fallback};
use super::rpc::HostRequest;
use crate::config::ReaderConfig;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

/// 有界导出线程池并发度（避免多份 500 MiB 归档同时驻留内存导致 OOM）
pub(super) const EXPORT_WORKER_COUNT: usize = 2;
/// 有界导出等待队列容量（超出后立即返回 ok:false，绝不阻塞 stdin 调度线程）
pub(super) const EXPORT_QUEUE_CAPACITY: usize = 4;

static FALLBACK_TRANSFER_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct PushJobParams {
    pub(super) transfer_id: String,
    pub(super) db_path: String,
    pub(super) item_ids: Vec<String>,
    pub(super) unchecked_overrides: HashMap<String, Vec<String>>,
    pub(super) restore_mode: Option<String>,
    pub(super) redacted_item_ids: Vec<String>,
    pub(super) cfg: ReaderConfig,
}

enum ExportJob {
    ExportItems { req: HostRequest, cfg: ReaderConfig },
    PushToBrowser(PushJobParams),
}

#[derive(Clone)]
pub(super) struct ExportPoolSubmitter {
    tx: Arc<Mutex<Option<SyncSender<ExportJob>>>>,
    shutdown: Arc<AtomicBool>,
}

impl ExportPoolSubmitter {
    pub(super) fn submit_export(&self, req: HostRequest, cfg: ReaderConfig) -> Result<(), Value> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(json!({
                "id": req.id,
                "type": "response",
                "ok": false,
                "error": "导出工作池已关闭",
            }));
        }
        let guard = match self.tx.lock() {
            Ok(g) => g,
            Err(_) => {
                return Err(json!({
                    "id": req.id,
                    "type": "response",
                    "ok": false,
                    "error": "导出工作池不可用",
                }));
            }
        };
        let Some(tx) = guard.as_ref() else {
            return Err(json!({
                "id": req.id,
                "type": "response",
                "ok": false,
                "error": "导出工作池已关闭",
            }));
        };
        match tx.try_send(ExportJob::ExportItems { req, cfg }) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(ExportJob::ExportItems { req, .. })) => Err(json!({
                "id": req.id,
                "type": "response",
                "ok": false,
                "error": "导出任务队列已满，请等待当前导出完成后重试",
            })),
            Err(TrySendError::Disconnected(ExportJob::ExportItems { req, .. })) => Err(json!({
                "id": req.id,
                "type": "response",
                "ok": false,
                "error": "导出工作池不可用",
            })),
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => Err(json!({
                "type": "response",
                "ok": false,
                "error": "导出工作池不可用",
            })),
        }
    }

    pub(super) fn submit_push(&self, job: PushJobParams) -> Result<(), String> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err("native host shutting down".to_string());
        }
        let guard = self.tx.lock().map_err(|_| "导出工作池不可用".to_string())?;
        let Some(tx) = guard.as_ref() else {
            return Err("导出工作池已关闭".to_string());
        };
        match tx.try_send(ExportJob::PushToBrowser(job)) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                Err("导出任务队列已满，请等待当前导出完成后重试".to_string())
            }
            Err(TrySendError::Disconnected(_)) => Err("导出工作池不可用".to_string()),
        }
    }

    pub(super) fn close(&self) {
        if let Ok(mut guard) = self.tx.lock() {
            guard.take();
        }
    }
}

pub(super) struct ExportWorkerPool {
    submitter: ExportPoolSubmitter,
    workers: Vec<JoinHandle<()>>,
    shutdown: Arc<AtomicBool>,
}

impl ExportWorkerPool {
    pub(super) fn new<W: Write + Send + 'static>(
        worker_count: usize,
        queue_capacity: usize,
        writer: Arc<Mutex<W>>,
        shutdown: Arc<AtomicBool>,
    ) -> Self {
        let worker_count = worker_count.max(1);
        let (tx, rx) = mpsc::sync_channel::<ExportJob>(queue_capacity);
        let rx = Arc::new(Mutex::new(rx));
        let mut workers = Vec::with_capacity(worker_count);

        for idx in 0..worker_count {
            let rx_worker = Arc::clone(&rx);
            let writer_worker = Arc::clone(&writer);
            let shutdown_worker = Arc::clone(&shutdown);
            let handle = thread::Builder::new()
                .name(format!("relay-export-worker-{idx}"))
                .spawn(move || loop {
                    if shutdown_worker.load(Ordering::Acquire) {
                        break;
                    }
                    let job = {
                        let Ok(guard) = rx_worker.lock() else {
                            break;
                        };
                        guard.recv()
                    };
                    let Ok(job) = job else {
                        break;
                    };
                    if shutdown_worker.load(Ordering::Acquire) {
                        break;
                    }
                    match job {
                        ExportJob::ExportItems { req, cfg } => {
                            let req_id = req.id.clone();
                            let resp = execute_export_request(
                                req,
                                &cfg,
                                writer_worker.as_ref(),
                                Some(shutdown_worker.as_ref()),
                            );
                            if shutdown_worker.load(Ordering::Acquire) {
                                break;
                            }
                            if send_response_with_fallback(
                                writer_worker.as_ref(),
                                req_id.as_deref(),
                                &resp,
                            )
                            .is_err()
                            {
                                shutdown_worker.store(true, Ordering::Release);
                                break;
                            }
                        }
                        ExportJob::PushToBrowser(job) => {
                            execute_push_job(job, writer_worker.as_ref(), shutdown_worker.as_ref());
                        }
                    }
                })
                .expect("spawn export worker thread");
            workers.push(handle);
        }

        let submitter = ExportPoolSubmitter {
            tx: Arc::new(Mutex::new(Some(tx))),
            shutdown: Arc::clone(&shutdown),
        };

        Self {
            submitter,
            workers,
            shutdown,
        }
    }

    pub(super) fn submitter(&self) -> ExportPoolSubmitter {
        self.submitter.clone()
    }

    pub(super) fn submit_export(&self, req: HostRequest, cfg: ReaderConfig) -> Result<(), Value> {
        self.submitter.submit_export(req, cfg)
    }

    pub(super) fn shutdown_and_join(mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.submitter.close();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for ExportWorkerPool {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.submitter.close();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn execute_push_job<W: Write>(job: PushJobParams, writer: &Mutex<W>, shutdown: &AtomicBool) {
    if shutdown.load(Ordering::Acquire) {
        return;
    }
    let path = match resolve_push_db_path(&job.db_path, &job.cfg) {
        Ok(p) => p,
        Err(err) => {
            if !shutdown.load(Ordering::Acquire)
                && send_push_error_with_fallback(writer, &job.transfer_id, &err).is_err()
            {
                shutdown.store(true, Ordering::Release);
            }
            return;
        }
    };
    let redact_set: HashSet<String> = job.redacted_item_ids.into_iter().collect();
    match prepare_export_bytes_with_shutdown(
        &path,
        &job.item_ids,
        &job.unchecked_overrides,
        &redact_set,
        false,
        false,
        job.cfg.max_archive_mb.max(500),
        Some(shutdown),
    ) {
        Ok(payload) => {
            if shutdown.load(Ordering::Acquire) {
                return;
            }
            let stream_params = ChunkStreamParams {
                kind_prefix: "push",
                req_id: None,
                transfer_id: &job.transfer_id,
                bytes: &payload.raw_bytes,
                archive_name: &payload.archive_name,
                is_plain_text: payload.is_plain_text,
                file_count: payload.file_count,
                media_count: payload.media_count,
                restore_mode: job.restore_mode.as_deref(),
            };
            if let Err(err) =
                stream_chunk_frames_with_shutdown(writer, &stream_params, Some(shutdown))
            {
                if err.kind() != io::ErrorKind::InvalidData {
                    shutdown.store(true, Ordering::Release);
                } else if !shutdown.load(Ordering::Acquire)
                    && send_push_error_with_fallback(
                        writer,
                        &job.transfer_id,
                        &format!("发送分片失败: {err}"),
                    )
                    .is_err()
                {
                    shutdown.store(true, Ordering::Release);
                }
            }
        }
        Err(err) => {
            if !shutdown.load(Ordering::Acquire)
                && send_push_error_with_fallback(writer, &job.transfer_id, &err).is_err()
            {
                shutdown.store(true, Ordering::Release);
            }
        }
    }
}

pub(super) fn execute_export_request<W: Write>(
    req: HostRequest,
    cfg: &ReaderConfig,
    writer: &Mutex<W>,
    shutdown: Option<&AtomicBool>,
) -> Value {
    let req_id = req.id.clone();
    let wrap_err = |err: String| {
        json!({
            "id": req_id,
            "type": "response",
            "ok": false,
            "error": err,
        })
    };

    if is_shutdown(shutdown) {
        return wrap_err("native host shutting down".to_string());
    }

    let db_path = match cfg.validated_db_path() {
        Ok(p) => p,
        Err(err) => return wrap_err(err),
    };
    let item_ids = req
        .item_ids
        .or_else(|| req.item_id.map(|id| vec![id]))
        .unwrap_or_default();
    let overrides = req.unchecked_overrides.unwrap_or_default();
    let empty_redact_set = HashSet::new();
    match prepare_export_bytes_with_shutdown(
        &db_path,
        &item_ids,
        &overrides,
        &empty_redact_set,
        req.redact_secrets,
        req.allow_excluded_plain_text,
        cfg.max_archive_mb.max(500),
        shutdown,
    ) {
        Ok(payload) => {
            if is_shutdown(shutdown) {
                return wrap_err("native host shutting down".to_string());
            }
            let transfer_id = req_id.clone().unwrap_or_else(|| {
                let seq = FALLBACK_TRANSFER_SEQ.fetch_add(1, Ordering::Relaxed);
                format!(
                    "exp-{}-{seq}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis()
                )
            });
            let stream_params = ChunkStreamParams {
                kind_prefix: "export",
                req_id: req_id.as_deref(),
                transfer_id: &transfer_id,
                bytes: &payload.raw_bytes,
                archive_name: &payload.archive_name,
                is_plain_text: payload.is_plain_text,
                file_count: payload.file_count,
                media_count: payload.media_count,
                restore_mode: req.restore_mode.as_deref(),
            };
            let total_chunks =
                match stream_chunk_frames_with_shutdown(writer, &stream_params, shutdown) {
                    Ok(n) => n,
                    Err(err) => {
                        if let Some(flag) = shutdown {
                            if err.kind() != io::ErrorKind::InvalidData {
                                flag.store(true, Ordering::Release);
                            }
                        }
                        return wrap_err(format!("发送分片失败: {err}"));
                    }
                };
            json!({
                "id": req_id,
                "type": "response",
                "ok": true,
                "transferId": transfer_id,
                "archiveName": payload.archive_name,
                "isPlainText": payload.is_plain_text,
                "totalBytes": payload.raw_bytes.len(),
                "totalChunks": total_chunks,
            })
        }
        Err(err) => wrap_err(err),
    }
}
