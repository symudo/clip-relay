use crate::secret_scanner::{redact_secrets_in_text, scan_bytes_for_secrets, MAX_SECRET_SCAN_BYTES};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Cursor, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const ARCHIVE_START_MARKER: &str = "<<<CLIP-RELAY-ARCHIVE-V1>>>";
pub const ARCHIVE_END_MARKER: &str = "<<<END-CLIP-RELAY-ARCHIVE-V1>>>";
pub const DEFAULT_MAX_EXTRACT_BYTES: usize = 128 * 1024 * 1024;
pub const DEFAULT_ARCHIVE_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
pub const DEFAULT_ARCHIVE_CACHE_IDLE_TTL: Duration = Duration::from_secs(120);
const MAX_PENDING_REASSEMBLIES: usize = 4;
const PENDING_REASSEMBLY_TTL: Duration = Duration::from_secs(600);
const MAX_REASSEMBLY_RAW_BYTES: usize = 512 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArchiveEnvelopeHeader {
    pub v: u32,
    pub id: String,
    pub name: String,
    pub part: usize,
    pub total: usize,
    #[serde(rename = "rawSize")]
    pub raw_size: usize,
    pub sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<usize>,
    #[serde(rename = "mediaCount", skip_serializing_if = "Option::is_none")]
    pub media_count: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct ParsedArchivePart {
    pub header: ArchiveEnvelopeHeader,
    pub chunk_bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveEntryMeta {
    pub path: String,
    pub size: usize,
    pub is_binary: bool,
    pub is_media: bool,
    pub is_sensitive: bool,
    pub mime: String,
    pub language: String,
    #[serde(default)]
    pub estimated_tokens: usize,
    #[serde(default)]
    pub secret_match_count: usize,
    #[serde(default)]
    pub secret_rules: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ZipBuildEntry {
    pub relative_path: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct ReassemblyProgress {
    pub id: String,
    pub name: String,
    pub received_parts: Vec<usize>,
    pub total: usize,
    pub raw_size: usize,
    pub sha256: String,
    pub files: Option<usize>,
    pub media_count: Option<usize>,
    pub complete: bool,
    pub zip_bytes: Option<Vec<u8>>,
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

pub fn normalize_rel_path(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if s.len() >= 2 {
        let bytes = s.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if first == last && (first == b'`' || first == b'"' || first == b'\'') {
            s = s[1..s.len() - 1].trim().to_string();
        }
    }
    let s = s.replace('\\', "/");
    // Strip Windows drive letter prefix like C:/
    let s = if s.len() >= 3
        && s.as_bytes()[0].is_ascii_alphabetic()
        && s.as_bytes()[1] == b':'
        && s.as_bytes()[2] == b'/'
    {
        s[3..].trim_start_matches('/').to_string()
    } else {
        s
    };

    let mut segments: Vec<String> = Vec::new();
    for raw_seg in s.split('/') {
        let seg = raw_seg.trim();
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            segments.pop();
            continue;
        }
        let cleaned: String = seg
            .chars()
            .map(|c| {
                if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        if !cleaned.is_empty() && cleaned != "." && cleaned != ".." {
            segments.push(cleaned);
        }
    }
    segments.join("/")
}

pub fn is_sensitive_path(rel_path: &str) -> bool {
    let lower = rel_path.to_lowercase();
    let base = lower.rsplit('/').next().unwrap_or("");
    let safe_markers = [
        ".example",
        ".sample",
        ".template",
        ".dist",
        ".mock",
        ".test.",
        ".spec.",
    ];
    if base == ".env" || base.starts_with(".env.") {
        return !safe_markers.iter().any(|m| base.contains(m));
    }
    let ext = base.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    if matches!(
        ext,
        "pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx"
    ) {
        return !safe_markers.iter().any(|m| base.contains(m));
    }
    if matches!(
        base,
        "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
            | ".npmrc"
            | ".pypirc"
            | ".netrc"
            | ".htpasswd"
    ) {
        return true;
    }
    if (base.contains("secret")
        || base.contains("credential")
        || base.contains("private_key")
        || base.contains("private-key"))
        && !safe_markers.iter().any(|m| base.contains(m))
        && !matches!(
            ext,
            "ts" | "tsx"
                | "js"
                | "jsx"
                | "mjs"
                | "cjs"
                | "py"
                | "go"
                | "rs"
                | "java"
                | "kt"
                | "kts"
                | "c"
                | "cc"
                | "cpp"
                | "h"
                | "hpp"
                | "cs"
                | "php"
                | "rb"
                | "swift"
                | "scala"
                | "vue"
                | "svelte"
                | "md"
                | "html"
                | "css"
                | "scss"
        )
    {
        return true;
    }
    false
}

/// Sanitize a suggested filename for Windows/cross-platform Save dialogs.
pub fn sanitize_suggested_filename(raw: &str, is_plain_text: bool) -> String {
    let mut cleaned: String = raw
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_',
            _ => c,
        })
        .take(96)
        .collect();
    cleaned = cleaned.trim().trim_matches('.').to_string();
    if cleaned.is_empty() {
        cleaned = if is_plain_text {
            "snippet".to_string()
        } else {
            "clip-relay-item".to_string()
        };
    }
    if is_plain_text {
        let has_text_ext = cleaned
            .rsplit_once('.')
            .map(|(_, ext)| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "txt"
                        | "md"
                        | "json"
                        | "log"
                        | "yaml"
                        | "yml"
                        | "toml"
                        | "xml"
                        | "csv"
                        | "html"
                        | "htm"
                        | "css"
                        | "js"
                        | "ts"
                        | "rs"
                        | "py"
                        | "go"
                        | "java"
                        | "kt"
                        | "sh"
                        | "sql"
                        | "ini"
                        | "conf"
                )
            })
            .unwrap_or(false);
        if !has_text_ext {
            cleaned.push_str(".txt");
        }
    }
    cleaned
}

/// Safely truncate UTF-8 byte slice to at most `max_bytes` without splitting a multi-byte char.
pub fn truncate_utf8_preview(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    if bytes.len() <= max_bytes {
        return (String::from_utf8_lossy(bytes).into_owned(), false);
    }
    let mut cut = max_bytes;
    // Back up past any UTF-8 continuation bytes (0b10xx_xxxx) to land on a char boundary.
    while cut > 0 && (bytes[cut] & 0b1100_0000) == 0b1000_0000 {
        cut -= 1;
    }
    if cut == 0 {
        cut = max_bytes;
    }
    (String::from_utf8_lossy(&bytes[..cut]).into_owned(), true)
}

pub fn infer_mime(rel_path: &str) -> &'static str {
    let base = rel_path.rsplit('/').next().unwrap_or("");
    let ext = base
        .rsplit_once('.')
        .map(|(_, e)| e)
        .unwrap_or("")
        .to_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "zip" => "application/zip",
        "json" => "application/json",
        "md" | "markdown" => "text/markdown",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        "css" => "text/css",
        "js" | "mjs" | "cjs" => "text/javascript",
        "ts" | "tsx" => "text/typescript",
        "py" => "text/x-python",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

pub fn infer_language(rel_path: &str) -> String {
    let base = rel_path.rsplit('/').next().unwrap_or("").to_lowercase();
    if base == "dockerfile" || base.starts_with("dockerfile.") {
        return "dockerfile".to_string();
    }
    if base == "makefile" {
        return "makefile".to_string();
    }
    let ext = base
        .rsplit_once('.')
        .map(|(_, e)| e)
        .unwrap_or("");
    let mapped = match ext {
        "ts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "jsx",
        "py" => "python",
        "rs" => "rust",
        "go" => "go",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "c" | "h" => "c",
        "cpp" | "cc" | "hpp" => "cpp",
        "cs" => "csharp",
        "json" => "json",
        "md" | "markdown" => "markdown",
        "yml" | "yaml" => "yaml",
        "toml" => "toml",
        "xml" => "xml",
        "html" | "htm" => "html",
        "css" => "css",
        "scss" => "scss",
        "vue" => "vue",
        "sql" => "sql",
        "sh" | "bash" => "bash",
        "ps1" => "powershell",
        "txt" | "log" => "plaintext",
        "" => "plaintext",
        other => other,
    };
    mapped.to_string()
}

pub fn is_media_path(rel_path: &str) -> bool {
    let ext = rel_path
        .rsplit('/')
        .next()
        .unwrap_or("")
        .rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "avif"
            | "bmp"
            | "ico"
            | "svg"
            | "pdf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "mp3"
            | "wav"
            | "mp4"
            | "webm"
            | "mov"
    )
}

pub fn is_image_path(rel_path: &str) -> bool {
    let ext = rel_path
        .rsplit('/')
        .next()
        .unwrap_or("")
        .rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
}

pub fn detect_binary(rel_path: &str, bytes: &[u8]) -> bool {
    let ext = rel_path
        .rsplit('/')
        .next()
        .unwrap_or("")
        .rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default();
    if matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "avif"
            | "bmp"
            | "ico"
            | "tif"
            | "tiff"
            | "pdf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "zip"
            | "rar"
            | "7z"
            | "gz"
            | "tar"
            | "tgz"
            | "xz"
            | "mp3"
            | "wav"
            | "ogg"
            | "m4a"
            | "flac"
            | "mp4"
            | "mov"
            | "webm"
            | "avi"
            | "mkv"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
            | "eot"
            | "exe"
            | "dll"
            | "so"
            | "dylib"
            | "wasm"
            | "class"
            | "jar"
            | "pyc"
            | "db"
            | "sqlite"
            | "sqlite3"
            | "bin"
            | "dat"
    ) {
        return true;
    }
    let check_len = bytes.len().min(8192);
    let mut suspicious = 0usize;
    for &b in &bytes[..check_len] {
        if b == 0 {
            return true;
        }
        if b < 7 || (b > 14 && b < 32 && b != 27) {
            suspicious += 1;
        }
    }
    check_len > 0 && (suspicious as f64 / check_len as f64) > 0.15
}

fn is_already_compressed_ext(rel_path: &str) -> bool {
    let ext = rel_path
        .rsplit('/')
        .next()
        .unwrap_or("")
        .rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "zip" | "gz" | "7z" | "rar" | "mp4" | "mp3" | "woff2" | "pdf"
    )
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Acquire))
}

pub fn build_zip_from_entries(entries: &[ZipBuildEntry]) -> Result<(Vec<u8>, Vec<ArchiveEntryMeta>), String> {
    build_zip_from_entries_with_cancel(entries, None)
}

pub fn build_zip_from_entries_with_cancel(
    entries: &[ZipBuildEntry],
    cancel: Option<&AtomicBool>,
) -> Result<(Vec<u8>, Vec<ArchiveEntryMeta>), String> {
    let mut buf = Cursor::new(Vec::new());
    let mut seen = HashSet::new();
    let mut metas = Vec::with_capacity(entries.len());

    {
        let mut writer = ZipWriter::new(&mut buf);
        for entry in entries {
            if is_cancelled(cancel) {
                return Err("export cancelled".to_string());
            }
            let clean = normalize_rel_path(&entry.relative_path);
            if clean.is_empty() || !seen.insert(clean.clone()) {
                continue;
            }
            let method = if entry.bytes.len() < 32 || is_already_compressed_ext(&clean) {
                CompressionMethod::Stored
            } else {
                CompressionMethod::Deflated
            };
            let opts = SimpleFileOptions::default().compression_method(method);
            writer
                .start_file(&clean, opts)
                .map_err(|e| format!("zip start_file failed for {clean}: {e}"))?;
            writer
                .write_all(&entry.bytes)
                .map_err(|e| format!("zip write failed for {clean}: {e}"))?;

            let is_binary = detect_binary(&clean, &entry.bytes);
            let is_media = is_media_path(&clean) || is_binary;
            let mime = if is_binary {
                infer_mime(&clean)
            } else {
                let m = infer_mime(&clean);
                if m == "application/octet-stream" {
                    "text/plain"
                } else {
                    m
                }
            };
            let (estimated_tokens, secret_scan) = if is_binary || is_media {
                (0, Default::default())
            } else {
                (
                    estimate_tokens_from_bytes(&entry.bytes),
                    scan_bytes_for_secrets(&entry.bytes),
                )
            };
            let is_sensitive = is_sensitive_path(&clean) || secret_scan.match_count > 0;
            metas.push(ArchiveEntryMeta {
                path: clean.clone(),
                size: entry.bytes.len(),
                is_binary,
                is_media,
                is_sensitive,
                mime: mime.to_string(),
                language: infer_language(&clean),
                estimated_tokens,
                secret_match_count: secret_scan.match_count,
                secret_rules: secret_scan.rules,
            });
        }
        writer
            .finish()
            .map_err(|e| format!("zip finish failed: {e}"))?;
    }

    Ok((buf.into_inner(), metas))
}

pub fn inspect_zip_bytes(zip_bytes: &[u8]) -> Result<Vec<ArchiveEntryMeta>, String> {
    let reader = Cursor::new(zip_bytes);
    let mut archive = ZipArchive::new(reader).map_err(|e| format!("invalid zip archive: {e}"))?;
    let mut metas = Vec::with_capacity(archive.len());
    let mut seen: HashSet<String> = HashSet::with_capacity(archive.len());
    let mut sample = [0u8; 8192];

    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| format!("zip entry #{i} read error: {e}"))?;
        if file.is_dir() {
            continue;
        }
        let clean = normalize_rel_path(file.name());
        if clean.is_empty() || !seen.insert(clean.clone()) {
            continue;
        }
        let size = file.size() as usize;
        let n = file.read(&mut sample).unwrap_or(0);
        let is_binary = detect_binary(&clean, &sample[..n]);
        let is_media = is_media_path(&clean) || is_binary;
        let mime = if is_binary {
            infer_mime(&clean)
        } else {
            let m = infer_mime(&clean);
            if m == "application/octet-stream" {
                "text/plain"
            } else {
                m
            }
        };
        let (estimated_tokens, secret_scan) = if is_binary || is_media {
            (0, Default::default())
        } else {
            let cap = size.min(DEFAULT_MAX_EXTRACT_BYTES).min(1024 * 1024);
            let mut full = Vec::with_capacity(cap.max(n));
            full.extend_from_slice(&sample[..n]);
            let remaining = DEFAULT_MAX_EXTRACT_BYTES.saturating_sub(n) as u64;
            if remaining > 0 {
                let _ = file.take(remaining).read_to_end(&mut full);
            }
            (
                estimate_tokens_from_bytes(&full),
                scan_bytes_for_secrets(&full),
            )
        };
        let is_sensitive = is_sensitive_path(&clean) || secret_scan.match_count > 0;
        metas.push(ArchiveEntryMeta {
            path: clean.clone(),
            size,
            is_binary,
            is_media,
            is_sensitive,
            mime: mime.to_string(),
            language: infer_language(&clean),
            estimated_tokens,
            secret_match_count: secret_scan.match_count,
            secret_rules: secret_scan.rules,
        });
    }
    Ok(metas)
}

pub fn extract_zip_entry(zip_bytes: &[u8], target_path: &str) -> Result<Vec<u8>, String> {
    let (bytes, truncated) =
        extract_zip_entry_limited(zip_bytes, target_path, DEFAULT_MAX_EXTRACT_BYTES)?;
    if truncated {
        return Err(format!(
            "归档内文件 {} 解压体积超过安全上限 ({})",
            normalize_rel_path(target_path),
            format_bytes(DEFAULT_MAX_EXTRACT_BYTES)
        ));
    }
    Ok(bytes)
}

/// Read at most `max_bytes` from a single ZIP entry without trusting the header's `uncompressed_size`.
/// Returns `(bytes, truncated)` where `truncated == true` means the entry exceeded `max_bytes`.
pub fn extract_zip_entry_limited(
    zip_bytes: &[u8],
    target_path: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, bool), String> {
    let want = normalize_rel_path(target_path);
    let reader = Cursor::new(zip_bytes);
    let mut archive = ZipArchive::new(reader).map_err(|e| format!("invalid zip archive: {e}"))?;
    for i in 0..archive.len() {
        let file = archive
            .by_index(i)
            .map_err(|e| format!("zip entry #{i} error: {e}"))?;
        if file.is_dir() {
            continue;
        }
        if normalize_rel_path(file.name()) == want {
            let cap = (file.size() as usize).min(max_bytes).min(1024 * 1024);
            let mut out = Vec::with_capacity(cap);
            let limit = (max_bytes as u64).saturating_add(1);
            file.take(limit)
                .read_to_end(&mut out)
                .map_err(|e| format!("failed reading {want}: {e}"))?;
            let truncated = out.len() > max_bytes;
            if truncated {
                out.truncate(max_bytes);
            }
            return Ok((out, truncated));
        }
    }
    Err(format!("entry not found in archive: {want}"))
}

/// Pre-parsed ZIP archive with an `O(1)` lookup index mapping each normalized relative path
/// (`normalize_rel_path`) to its first non-directory entry index.
pub struct IndexedZipArchive {
    archive: ZipArchive<Cursor<Vec<u8>>>,
    entry_index: HashMap<String, usize>,
    byte_len: usize,
}

impl IndexedZipArchive {
    pub fn new(zip_bytes: Vec<u8>) -> Result<Self, String> {
        let byte_len = zip_bytes.len();
        let reader = Cursor::new(zip_bytes);
        let mut archive =
            ZipArchive::new(reader).map_err(|e| format!("invalid zip archive: {e}"))?;
        let mut entry_index = HashMap::with_capacity(archive.len());
        for i in 0..archive.len() {
            let file = archive
                .by_index_raw(i)
                .map_err(|e| format!("zip entry #{i} error: {e}"))?;
            if file.is_dir() {
                continue;
            }
            let normalized = normalize_rel_path(file.name());
            entry_index.entry(normalized).or_insert(i);
        }
        Ok(Self {
            archive,
            entry_index,
            byte_len,
        })
    }

    pub fn byte_len(&self) -> usize {
        self.byte_len
    }

    pub fn indexed_entry_count(&self) -> usize {
        self.entry_index.len()
    }

    pub fn entry_index_for(&self, target_path: &str) -> Option<usize> {
        let want = normalize_rel_path(target_path);
        self.entry_index.get(&want).copied()
    }

    /// Read at most `max_bytes` from a single indexed ZIP entry without reparsing the
    /// central directory or scanning entries linearly.
    /// Returns `(bytes, truncated)` where `truncated == true` means the entry exceeded `max_bytes`.
    pub fn extract_entry_limited(
        &mut self,
        target_path: &str,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, bool), String> {
        let want = normalize_rel_path(target_path);
        let idx = *self
            .entry_index
            .get(&want)
            .ok_or_else(|| format!("entry not found in archive: {want}"))?;
        let file = self
            .archive
            .by_index(idx)
            .map_err(|e| format!("zip entry #{idx} error: {e}"))?;
        let cap = (file.size() as usize).min(max_bytes).min(1024 * 1024);
        let mut out = Vec::with_capacity(cap);
        let limit = (max_bytes as u64).saturating_add(1);
        file.take(limit)
            .read_to_end(&mut out)
            .map_err(|e| format!("failed reading {want}: {e}"))?;
        let truncated = out.len() > max_bytes;
        if truncated {
            out.truncate(max_bytes);
        }
        Ok((out, truncated))
    }

    /// Extract a full entry up to `DEFAULT_MAX_EXTRACT_BYTES`, matching `extract_zip_entry`.
    pub fn extract_entry(&mut self, target_path: &str) -> Result<Vec<u8>, String> {
        let (bytes, truncated) =
            self.extract_entry_limited(target_path, DEFAULT_MAX_EXTRACT_BYTES)?;
        if truncated {
            return Err(format!(
                "归档内文件 {} 解压体积超过安全上限 ({})",
                normalize_rel_path(target_path),
                format_bytes(DEFAULT_MAX_EXTRACT_BYTES)
            ));
        }
        Ok(bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ActiveArchiveCacheStats {
    pub hits: u64,
    pub misses: u64,
}

struct CachedArchiveSlot {
    blob_sha256: String,
    archive: Arc<Mutex<IndexedZipArchive>>,
    byte_len: usize,
    last_accessed: Instant,
}

enum InFlightState {
    Loading,
    Ready(Arc<Mutex<IndexedZipArchive>>),
    Failed(String),
}

struct InFlightLoad {
    state: Mutex<InFlightState>,
    cvar: Condvar,
}

impl InFlightLoad {
    fn new() -> Self {
        Self {
            state: Mutex::new(InFlightState::Loading),
            cvar: Condvar::new(),
        }
    }

    fn complete(&self, next: InFlightState) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *guard = next;
        self.cvar.notify_all();
    }

    fn wait(&self) -> Result<Arc<Mutex<IndexedZipArchive>>, String> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match &*guard {
                InFlightState::Loading => {
                    guard = self.cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
                InFlightState::Ready(handle) => return Ok(Arc::clone(handle)),
                InFlightState::Failed(err) => return Err(err.clone()),
            }
        }
    }
}

struct InFlightDropGuard<'a> {
    cache: &'a ActiveArchiveCache,
    blob_sha256: String,
    flight: Arc<InFlightLoad>,
    completed: bool,
}

impl<'a> Drop for InFlightDropGuard<'a> {
    fn drop(&mut self) {
        if !self.completed {
            {
                let mut guard = self.cache.inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard
                    .in_flight
                    .get(&self.blob_sha256)
                    .map(|existing| Arc::ptr_eq(existing, &self.flight))
                    .unwrap_or(false)
                {
                    guard.in_flight.remove(&self.blob_sha256);
                }
            }
            self.flight
                .complete(InFlightState::Failed("归档加载任务异常中断".to_string()));
        }
    }
}

#[derive(Default)]
struct ActiveArchiveCacheState {
    generation: u64,
    entry: Option<CachedArchiveSlot>,
    in_flight: HashMap<String, Arc<InFlightLoad>>,
    hits: u64,
    misses: u64,
}

/// Thread-safe, single-archive bounded cache keyed by `blob_sha256`.
///
/// Enforces:
/// - Single active archive slot
/// - Hard byte ceiling (`max_cached_bytes`, default 64 MiB): oversized archives bypass persistent
///   caching and are read on demand without remaining resident in memory
/// - Idle TTL eviction (`idle_ttl`, default 120s) + explicit eviction on minimize/switch/delete
/// - Singleflight in-flight deduplication per `blob_sha256` (`get_or_load`) to prevent cache-miss
///   thundering herds during rapid preview clicks
pub struct ActiveArchiveCache {
    inner: Mutex<ActiveArchiveCacheState>,
    max_cached_bytes: usize,
    idle_ttl: Duration,
}

impl Default for ActiveArchiveCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ActiveArchiveCache {
    pub fn new() -> Self {
        Self::with_limits(
            DEFAULT_ARCHIVE_CACHE_MAX_BYTES,
            DEFAULT_ARCHIVE_CACHE_IDLE_TTL,
        )
    }

    pub fn with_limits(max_cached_bytes: usize, idle_ttl: Duration) -> Self {
        Self {
            inner: Mutex::new(ActiveArchiveCacheState::default()),
            max_cached_bytes,
            idle_ttl,
        }
    }

    pub fn max_cached_bytes(&self) -> usize {
        self.max_cached_bytes
    }

    pub fn idle_ttl(&self) -> Duration {
        self.idle_ttl
    }

    pub fn generation(&self) -> u64 {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.generation
    }

    fn evict_expired_locked(guard: &mut ActiveArchiveCacheState, idle_ttl: Duration) -> bool {
        let expired = guard
            .entry
            .as_ref()
            .map(|slot| slot.last_accessed.elapsed() >= idle_ttl)
            .unwrap_or(false);
        if expired {
            guard.generation = guard.generation.wrapping_add(1);
            guard.entry = None;
            return true;
        }
        false
    }

    /// Evict the cached archive if it has been idle for at least `idle_ttl`.
    /// Returns `true` if an entry was evicted.
    pub fn evict_if_idle(&self) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::evict_expired_locked(&mut guard, self.idle_ttl)
    }

    pub fn get(&self, blob_sha256: &str) -> Option<Arc<Mutex<IndexedZipArchive>>> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::evict_expired_locked(&mut guard, self.idle_ttl);
        if let Some(slot) = guard.entry.as_mut() {
            if slot.blob_sha256 == blob_sha256 {
                slot.last_accessed = Instant::now();
                let archive = Arc::clone(&slot.archive);
                guard.hits = guard.hits.saturating_add(1);
                return Some(archive);
            }
        }
        guard.misses = guard.misses.saturating_add(1);
        None
    }

    /// Return a cached `IndexedZipArchive` for `blob_sha256`, or coalesce concurrent cache misses
    /// for the same `blob_sha256` so `loader` executes only once (singleflight).
    ///
    /// Archives larger than `max_cached_bytes` are still deduplicated across concurrent in-flight
    /// requests, but are NOT retained in the cache slot after the active requests finish.
    pub fn get_or_load<F>(
        &self,
        blob_sha256: &str,
        loader: F,
    ) -> Result<Arc<Mutex<IndexedZipArchive>>, String>
    where
        F: FnOnce() -> Result<IndexedZipArchive, String>,
    {
        enum Action {
            Hit(Arc<Mutex<IndexedZipArchive>>),
            Wait(Arc<InFlightLoad>),
            Lead(u64, Arc<InFlightLoad>),
        }

        let action = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            Self::evict_expired_locked(&mut guard, self.idle_ttl);
            if let Some(slot) = guard.entry.as_mut() {
                if slot.blob_sha256 == blob_sha256 {
                    slot.last_accessed = Instant::now();
                    let archive = Arc::clone(&slot.archive);
                    guard.hits = guard.hits.saturating_add(1);
                    Action::Hit(archive)
                } else if let Some(existing) = guard.in_flight.get(blob_sha256) {
                    Action::Wait(Arc::clone(existing))
                } else {
                    guard.misses = guard.misses.saturating_add(1);
                    let load_gen = guard.generation;
                    let flight = Arc::new(InFlightLoad::new());
                    guard
                        .in_flight
                        .insert(blob_sha256.to_string(), Arc::clone(&flight));
                    Action::Lead(load_gen, flight)
                }
            } else if let Some(existing) = guard.in_flight.get(blob_sha256) {
                Action::Wait(Arc::clone(existing))
            } else {
                guard.misses = guard.misses.saturating_add(1);
                let load_gen = guard.generation;
                let flight = Arc::new(InFlightLoad::new());
                guard
                    .in_flight
                    .insert(blob_sha256.to_string(), Arc::clone(&flight));
                Action::Lead(load_gen, flight)
            }
        };

        match action {
            Action::Hit(handle) => Ok(handle),
            Action::Wait(flight) => {
                let res = flight.wait()?;
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.hits = guard.hits.saturating_add(1);
                if let Some(slot) = guard.entry.as_mut() {
                    if slot.blob_sha256 == blob_sha256 {
                        slot.last_accessed = Instant::now();
                    }
                }
                Ok(res)
            }
            Action::Lead(load_gen, flight) => {
                let mut drop_guard = InFlightDropGuard {
                    cache: self,
                    blob_sha256: blob_sha256.to_string(),
                    flight: Arc::clone(&flight),
                    completed: false,
                };
                let loaded = loader();
                match loaded {
                    Ok(indexed) => {
                        let byte_len = indexed.byte_len();
                        let handle = Arc::new(Mutex::new(indexed));
                        {
                            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                            if guard
                                .in_flight
                                .get(blob_sha256)
                                .map(|existing| Arc::ptr_eq(existing, &flight))
                                .unwrap_or(false)
                            {
                                guard.in_flight.remove(blob_sha256);
                            }
                            if guard.generation == load_gen {
                                if byte_len <= self.max_cached_bytes {
                                    guard.entry = Some(CachedArchiveSlot {
                                        blob_sha256: blob_sha256.to_string(),
                                        archive: Arc::clone(&handle),
                                        byte_len,
                                        last_accessed: Instant::now(),
                                    });
                                } else {
                                    guard.entry = None;
                                }
                            }
                        }
                        flight.complete(InFlightState::Ready(Arc::clone(&handle)));
                        drop_guard.completed = true;
                        Ok(handle)
                    }
                    Err(err) => {
                        {
                            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                            if guard
                                .in_flight
                                .get(blob_sha256)
                                .map(|existing| Arc::ptr_eq(existing, &flight))
                                .unwrap_or(false)
                            {
                                guard.in_flight.remove(blob_sha256);
                            }
                        }
                        flight.complete(InFlightState::Failed(err.clone()));
                        drop_guard.completed = true;
                        Err(err)
                    }
                }
            }
        }
    }

    pub fn insert(
        &self,
        blob_sha256: String,
        archive: IndexedZipArchive,
    ) -> Arc<Mutex<IndexedZipArchive>> {
        let byte_len = archive.byte_len();
        let handle = Arc::new(Mutex::new(archive));
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if byte_len <= self.max_cached_bytes {
            guard.entry = Some(CachedArchiveSlot {
                blob_sha256,
                archive: Arc::clone(&handle),
                byte_len,
                last_accessed: Instant::now(),
            });
        } else {
            guard.entry = None;
        }
        handle
    }

    /// Store `archive` in the cache only if `generation` has not been invalidated since
    /// the load started (e.g. due to switching items, deleting, or clearing history) and
    /// `archive.byte_len() <= max_cached_bytes`.
    /// Always returns a handle so the caller can finish extracting its current request.
    pub fn insert_if_generation(
        &self,
        expected_gen: u64,
        blob_sha256: String,
        archive: IndexedZipArchive,
    ) -> Arc<Mutex<IndexedZipArchive>> {
        let byte_len = archive.byte_len();
        let handle = Arc::new(Mutex::new(archive));
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.generation == expected_gen {
            if byte_len <= self.max_cached_bytes {
                guard.entry = Some(CachedArchiveSlot {
                    blob_sha256,
                    archive: Arc::clone(&handle),
                    byte_len,
                    last_accessed: Instant::now(),
                });
            } else {
                guard.entry = None;
            }
        }
        handle
    }

    pub fn clear(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.generation = guard.generation.wrapping_add(1);
        guard.entry = None;
    }

    pub fn evict_sha256(&self, blob_sha256: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let matches_entry = guard
            .entry
            .as_ref()
            .map(|s| s.blob_sha256 == blob_sha256)
            .unwrap_or(false);
        let matches_inflight = guard.in_flight.contains_key(blob_sha256);
        if matches_entry || matches_inflight {
            guard.generation = guard.generation.wrapping_add(1);
            if matches_entry {
                guard.entry = None;
            }
        }
    }

    pub fn retain_sha256(&self, blob_sha256: Option<&str>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let matches_entry = match (guard.entry.as_ref(), blob_sha256) {
            (Some(slot), Some(target)) => slot.blob_sha256 == target,
            _ => false,
        };
        let has_other_inflight = match blob_sha256 {
            Some(target) => guard.in_flight.keys().any(|k| k != target),
            None => !guard.in_flight.is_empty(),
        };
        if (!matches_entry && guard.entry.is_some()) || has_other_inflight {
            guard.generation = guard.generation.wrapping_add(1);
            if !matches_entry {
                guard.entry = None;
            }
        }
    }

    pub fn cached_sha256(&self) -> Option<String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry.as_ref().map(|s| s.blob_sha256.clone())
    }

    pub fn cached_bytes(&self) -> usize {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry.as_ref().map(|s| s.byte_len).unwrap_or(0)
    }

    pub fn stats(&self) -> ActiveArchiveCacheStats {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        ActiveArchiveCacheStats {
            hits: guard.hits,
            misses: guard.misses,
        }
    }
}

pub fn extract_all_zip_entries(zip_bytes: &[u8]) -> Result<Vec<ZipBuildEntry>, String> {
    let empty: HashSet<&str> = HashSet::new();
    extract_all_zip_entries_filtered(zip_bytes, &empty)
}

pub fn extract_all_zip_entries_filtered(
    zip_bytes: &[u8],
    skip_paths: &HashSet<&str>,
) -> Result<Vec<ZipBuildEntry>, String> {
    extract_all_zip_entries_filtered_with_cancel(zip_bytes, skip_paths, None)
}

pub fn extract_all_zip_entries_filtered_with_cancel(
    zip_bytes: &[u8],
    skip_paths: &HashSet<&str>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ZipBuildEntry>, String> {
    if is_cancelled(cancel) {
        return Err("export cancelled".to_string());
    }
    let reader = Cursor::new(zip_bytes);
    let mut archive = ZipArchive::new(reader).map_err(|e| format!("invalid zip archive: {e}"))?;
    let mut entries = Vec::with_capacity(archive.len().min(4096));
    let mut seen: HashSet<String> = HashSet::with_capacity(archive.len().min(4096));
    let mut total_extracted = 0usize;
    for i in 0..archive.len() {
        if is_cancelled(cancel) {
            return Err("export cancelled".to_string());
        }
        let file = archive
            .by_index(i)
            .map_err(|e| format!("zip entry #{i} error: {e}"))?;
        if file.is_dir() {
            continue;
        }
        let clean = normalize_rel_path(file.name());
        if clean.is_empty() || !seen.insert(clean.clone()) || skip_paths.contains(clean.as_str()) {
            continue;
        }
        let remaining = DEFAULT_MAX_EXTRACT_BYTES.saturating_sub(total_extracted);
        let cap = (file.size() as usize).min(remaining).min(1024 * 1024);
        let mut data = Vec::with_capacity(cap);
        let limit = (remaining as u64).saturating_add(1);
        file.take(limit)
            .read_to_end(&mut data)
            .map_err(|e| format!("read {clean}: {e}"))?;
        if data.len() > remaining {
            return Err(format!(
                "归档总解压体积超过安全上限 ({})，已拦截防内存溢出",
                format_bytes(DEFAULT_MAX_EXTRACT_BYTES)
            ));
        }
        total_extracted = total_extracted.saturating_add(data.len());
        entries.push(ZipBuildEntry {
            relative_path: clean,
            bytes: data,
        });
    }
    Ok(entries)
}

/// Copy checked entries from a ZIP archive directly into an existing `ZipWriter` using
/// raw compressed streams (zero decompression, zero recompression, never trips the 128 MiB
/// `DEFAULT_MAX_EXTRACT_BYTES` guard).
///
/// Preserves per-archive duplicate-path skipping (`seen`) and delegates cross-archive path
/// disambiguation to `resolve_path`. Returns `(kept_file_count, kept_media_count)`.
pub fn append_zip_raw_copy_with_cancel<W, F>(
    writer: &mut ZipWriter<W>,
    zip_bytes: &[u8],
    skip_paths: &HashSet<&str>,
    manifest: &[ArchiveEntryMeta],
    mut resolve_path: F,
    cancel: Option<&AtomicBool>,
) -> Result<(usize, usize), String>
where
    W: Write + std::io::Seek,
    F: FnMut(&str) -> String,
{
    if is_cancelled(cancel) {
        return Err("export cancelled".to_string());
    }
    let reader = Cursor::new(zip_bytes);
    let mut archive = ZipArchive::new(reader).map_err(|e| format!("invalid zip archive: {e}"))?;
    let media_lookup: HashMap<&str, bool> = manifest
        .iter()
        .map(|m| (m.path.as_str(), m.is_media))
        .collect();
    let mut seen: HashSet<String> = HashSet::with_capacity(archive.len().min(4096));
    let mut kept_files = 0usize;
    let mut kept_media = 0usize;
    for i in 0..archive.len() {
        if is_cancelled(cancel) {
            return Err("export cancelled".to_string());
        }
        let file = archive
            .by_index(i)
            .map_err(|e| format!("zip entry #{i} error: {e}"))?;
        if file.is_dir() {
            continue;
        }
        let clean = normalize_rel_path(file.name());
        if clean.is_empty() || !seen.insert(clean.clone()) || skip_paths.contains(clean.as_str()) {
            continue;
        }
        let target_path = resolve_path(&clean);
        if target_path.is_empty() {
            continue;
        }
        let is_media = media_lookup
            .get(clean.as_str())
            .copied()
            .unwrap_or_else(|| is_media_path(&clean));
        writer
            .raw_copy_file_rename(file, &target_path)
            .map_err(|e| format!("zip raw_copy failed for {target_path}: {e}"))?;
        kept_files += 1;
        if is_media {
            kept_media += 1;
        }
    }
    Ok((kept_files, kept_media))
}

/// Write a single raw byte payload directly into an existing `ZipWriter` using the standard
/// Stored/Deflated selection rule without running token estimation or secret scanning.
/// Returns `true` if the entry counts as media (`is_media_path || detect_binary`).
pub fn append_raw_entry_to_zip<W: Write + std::io::Seek>(
    writer: &mut ZipWriter<W>,
    relative_path: &str,
    bytes: &[u8],
) -> Result<bool, String> {
    let clean = normalize_rel_path(relative_path);
    let method = if bytes.len() < 32 || is_already_compressed_ext(&clean) {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    };
    let opts = SimpleFileOptions::default().compression_method(method);
    writer
        .start_file(&clean, opts)
        .map_err(|e| format!("zip start_file failed for {clean}: {e}"))?;
    writer
        .write_all(bytes)
        .map_err(|e| format!("zip write failed for {clean}: {e}"))?;
    Ok(is_media_path(&clean) || detect_binary(&clean, bytes))
}

/// Filter a ZIP archive by copying only checked entries' raw compressed streams directly
/// (zero decompression, zero recompression, never trips the 128 MB decompressed guard).
/// Returns `(filtered_zip_bytes, kept_file_count, kept_media_count)`.
pub fn filter_zip_raw_copy(
    zip_bytes: &[u8],
    skip_paths: &HashSet<&str>,
    manifest: &[ArchiveEntryMeta],
) -> Result<(Vec<u8>, usize, usize), String> {
    filter_zip_raw_copy_with_cancel(zip_bytes, skip_paths, manifest, None)
}

pub fn filter_zip_raw_copy_with_cancel(
    zip_bytes: &[u8],
    skip_paths: &HashSet<&str>,
    manifest: &[ArchiveEntryMeta],
    cancel: Option<&AtomicBool>,
) -> Result<(Vec<u8>, usize, usize), String> {
    if is_cancelled(cancel) {
        return Err("export cancelled".to_string());
    }
    let mut buf = Cursor::new(Vec::with_capacity(zip_bytes.len().min(4 * 1024 * 1024)));
    let (kept_files, kept_media) = {
        let mut writer = ZipWriter::new(&mut buf);
        let counts = append_zip_raw_copy_with_cancel(
            &mut writer,
            zip_bytes,
            skip_paths,
            manifest,
            |clean| clean.to_string(),
            cancel,
        )?;
        writer
            .finish()
            .map_err(|e| format!("zip finish failed: {e}"))?;
        counts
    };
    if kept_files == 0 {
        return Err("当前没有勾选任何可导出的文件".to_string());
    }
    Ok((buf.into_inner(), kept_files, kept_media))
}

/// Single-pass streaming ZIP redaction and optional unchecked-entry filtering:
/// - Entries in `skip_paths` are omitted without decompression.
/// - Entries NOT in `secret_paths` (large binaries, media, clean source files) are raw-copied
///   via `writer.raw_copy_file_rename` (zero decompression, zero recompression, never trips the
///   128 MiB `DEFAULT_MAX_EXTRACT_BYTES` guard).
/// - Only entries in `secret_paths` are decompressed (bounded by `MAX_SECRET_SCAN_BYTES`),
///   redacted with `redact_secrets_in_text`, and written back.
///
/// Returns `(rewritten_zip_bytes, redacted_entry_stats, total_redacted_matches)` where
/// `redacted_entry_stats` maps `clean_path -> (new_size, new_estimated_tokens, match_count)`.
pub type RedactedZipEntryStats = HashMap<String, (usize, usize, usize)>;

pub fn redact_zip_streaming_with_cancel(
    zip_bytes: &[u8],
    secret_paths: &HashSet<&str>,
    skip_paths: &HashSet<&str>,
    cancel: Option<&AtomicBool>,
) -> Result<(Vec<u8>, RedactedZipEntryStats, usize), String> {
    if is_cancelled(cancel) {
        return Err("export cancelled".to_string());
    }
    if secret_paths.is_empty() && skip_paths.is_empty() {
        return Ok((zip_bytes.to_vec(), HashMap::new(), 0));
    }

    let reader = Cursor::new(zip_bytes);
    let mut archive = ZipArchive::new(reader).map_err(|e| format!("invalid zip archive: {e}"))?;
    let mut seen: HashSet<String> = HashSet::with_capacity(archive.len().min(4096));
    let mut buf = Cursor::new(Vec::with_capacity(zip_bytes.len().min(4 * 1024 * 1024)));
    let mut updated: HashMap<String, (usize, usize, usize)> = HashMap::new();
    let mut total_redacted = 0usize;
    let mut kept_files = 0usize;

    {
        let mut writer = ZipWriter::new(&mut buf);
        for i in 0..archive.len() {
            if is_cancelled(cancel) {
                return Err("export cancelled".to_string());
            }
            let (clean, data) = {
                let file = archive
                    .by_index(i)
                    .map_err(|e| format!("zip entry #{i} error: {e}"))?;
                if file.is_dir() {
                    continue;
                }
                let clean = normalize_rel_path(file.name());
                if clean.is_empty()
                    || !seen.insert(clean.clone())
                    || skip_paths.contains(clean.as_str())
                {
                    continue;
                }
                if !secret_paths.contains(clean.as_str()) {
                    writer
                        .raw_copy_file_rename(file, &clean)
                        .map_err(|e| format!("zip raw_copy failed for {clean}: {e}"))?;
                    kept_files += 1;
                    continue;
                }
                let mut data = Vec::new();
                let limit = (MAX_SECRET_SCAN_BYTES as u64).saturating_add(1);
                file.take(limit)
                    .read_to_end(&mut data)
                    .map_err(|e| format!("read {clean}: {e}"))?;
                (clean, data)
            };

            if data.len() <= MAX_SECRET_SCAN_BYTES && !detect_binary(&clean, &data) {
                let text = String::from_utf8_lossy(&data);
                let res = redact_secrets_in_text(&text);
                if res.match_count > 0 {
                    let redacted_bytes = res.redacted_text.into_bytes();
                    let new_tokens = estimate_tokens(
                        std::str::from_utf8(&redacted_bytes).unwrap_or_default(),
                    );
                    let method = if redacted_bytes.len() < 64 {
                        CompressionMethod::Stored
                    } else {
                        CompressionMethod::Deflated
                    };
                    let options = SimpleFileOptions::default().compression_method(method);
                    writer
                        .start_file(&clean, options)
                        .map_err(|e| format!("zip start_file failed for {clean}: {e}"))?;
                    writer
                        .write_all(&redacted_bytes)
                        .map_err(|e| format!("zip write failed for {clean}: {e}"))?;
                    updated.insert(clean, (redacted_bytes.len(), new_tokens, res.match_count));
                    total_redacted += res.match_count;
                    kept_files += 1;
                    continue;
                }
            }
            // Fallback: entry exceeded scan cap, turned out binary, or had 0 matches -> raw copy losslessly
            let file = archive
                .by_index(i)
                .map_err(|e| format!("zip entry #{i} error: {e}"))?;
            writer
                .raw_copy_file_rename(file, &clean)
                .map_err(|e| format!("zip raw_copy failed for {clean}: {e}"))?;
            kept_files += 1;
        }
        writer
            .finish()
            .map_err(|e| format!("zip finish failed: {e}"))?;
    }

    if kept_files == 0 {
        return Err("当前没有勾选任何可导出的文件".to_string());
    }
    Ok((buf.into_inner(), updated, total_redacted))
}

thread_local! {
    static ENCODE_ARCHIVE_PARTS_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[doc(hidden)]
pub fn encode_archive_parts_call_count() -> usize {
    ENCODE_ARCHIVE_PARTS_CALLS.with(|c| c.get())
}

pub fn encode_archive_parts(
    zip_bytes: &[u8],
    name: &str,
    files: Option<usize>,
    media_count: Option<usize>,
    part_raw_bytes: usize,
) -> Vec<String> {
    ENCODE_ARCHIVE_PARTS_CALLS.with(|c| c.set(c.get().saturating_add(1)));
    let raw_size = zip_bytes.len();
    let hash = sha256_hex(zip_bytes);
    let id = hash[..16].to_string();
    let safe_name = if name.to_lowercase().ends_with(".zip") {
        name.to_string()
    } else {
        format!("{name}.zip")
    };
    let (chunk_size, total) = if part_raw_bytes == 0 {
        (raw_size.max(1), 1)
    } else {
        let cs = part_raw_bytes.max(64 * 1024);
        (cs, (raw_size.div_ceil(cs)).max(1))
    };

    let mut parts = Vec::with_capacity(total);
    for i in 0..total {
        let start = i * chunk_size;
        let end = (start + chunk_size).min(raw_size);
        let slice = if start < raw_size {
            &zip_bytes[start..end]
        } else {
            &[]
        };
        let header = ArchiveEnvelopeHeader {
            v: 1,
            id: id.clone(),
            name: safe_name.clone(),
            part: i + 1,
            total,
            raw_size,
            sha256: hash.clone(),
            files,
            media_count,
        };
        let header_json = serde_json::to_string(&header).unwrap_or_default();
        let b64_len = slice.len().div_ceil(3) * 4;
        let mut part = String::with_capacity(
            ARCHIVE_START_MARKER.len()
                + header_json.len()
                + b64_len
                + ARCHIVE_END_MARKER.len()
                + 3,
        );
        part.push_str(ARCHIVE_START_MARKER);
        part.push('\n');
        part.push_str(&header_json);
        part.push('\n');
        BASE64.encode_string(slice, &mut part);
        part.push('\n');
        part.push_str(ARCHIVE_END_MARKER);
        parts.push(part);
    }
    parts
}

pub fn probe_archive_envelope(text: &str) -> Option<ArchiveEnvelopeHeader> {
    let clean = text.trim_start_matches('\u{feff}').trim();
    if !clean.starts_with(ARCHIVE_START_MARKER) || !clean.ends_with(ARCHIVE_END_MARKER) {
        return None;
    }
    let first_nl = clean.find('\n')?;
    let rest = &clean[first_nl + 1..];
    let second_nl = rest.find('\n')?;
    let header_line = rest[..second_nl].trim();
    let mut header: ArchiveEnvelopeHeader = serde_json::from_str(header_line).ok()?;
    if header.v != 1
        || header.id.is_empty()
        || header.name.is_empty()
        || header.part < 1
        || header.total < 1
        || header.part > header.total
        || header.sha256.len() != 64
        || !header.sha256.chars().all(|c| c.is_ascii_hexdigit())
    {
        return None;
    }
    header.sha256 = header.sha256.to_lowercase();
    Some(header)
}

pub fn parse_archive_part(text: &str) -> Result<ParsedArchivePart, String> {
    let header = probe_archive_envelope(text).ok_or_else(|| "Invalid CR-ARCHIVE-V1 envelope".to_string())?;
    let clean = text.trim_start_matches('\u{feff}').trim();
    let first_nl = clean.find('\n').ok_or("Missing header newline")?;
    let rest = &clean[first_nl + 1..];
    let second_nl = rest.find('\n').ok_or("Missing payload newline")?;
    let body_with_end = &rest[second_nl + 1..];
    let end_idx = body_with_end
        .rfind(ARCHIVE_END_MARKER)
        .ok_or("Missing end marker")?;
    let body_raw = &body_with_end[..end_idx];
    let compact: String = body_raw.chars().filter(|c| !c.is_whitespace()).collect();
    let chunk_bytes = BASE64
        .decode(compact.as_bytes())
        .map_err(|e| format!("Invalid Base64 payload: {e}"))?;
    Ok(ParsedArchivePart {
        header,
        chunk_bytes,
    })
}

pub fn decode_single_part_archive(text: &str) -> Result<(ArchiveEnvelopeHeader, Vec<u8>), String> {
    let parsed = parse_archive_part(text)?;
    if parsed.header.total != 1 || parsed.header.part != 1 {
        return Err(format!(
            "Expected single-part archive, got {}/{}",
            parsed.header.part, parsed.header.total
        ));
    }
    if parsed.chunk_bytes.len() != parsed.header.raw_size {
        return Err(format!(
            "Size mismatch: expected {}, got {}",
            parsed.header.raw_size,
            parsed.chunk_bytes.len()
        ));
    }
    let actual = sha256_hex(&parsed.chunk_bytes);
    if actual != parsed.header.sha256 {
        return Err(format!(
            "SHA-256 mismatch: expected {}, got {actual}",
            parsed.header.sha256
        ));
    }
    Ok((parsed.header, parsed.chunk_bytes))
}

type PendingReassemblyEntry = (ArchiveEnvelopeHeader, BTreeMap<usize, Vec<u8>>, Instant);

#[derive(Default)]
pub struct ArchiveReassembler {
    pending: HashMap<String, PendingReassemblyEntry>,
}

impl ArchiveReassembler {
    fn prune_stale(&mut self) {
        let now = Instant::now();
        self.pending
            .retain(|_, (_, _, updated)| now.duration_since(*updated) < PENDING_REASSEMBLY_TTL);
        while self.pending.len() >= MAX_PENDING_REASSEMBLIES {
            if let Some(oldest_key) = self
                .pending
                .iter()
                .min_by_key(|(_, (_, _, updated))| *updated)
                .map(|(k, _)| k.clone())
            {
                self.pending.remove(&oldest_key);
            } else {
                break;
            }
        }
    }

    pub fn push_text(&mut self, text: &str) -> Result<ReassemblyProgress, String> {
        let parsed = parse_archive_part(text)?;
        let header = parsed.header;
        if header.raw_size > MAX_REASSEMBLY_RAW_BYTES || header.total > 512 {
            return Err(format!(
                "分片归档声明体积或分片数超限 ({} · {} 片)",
                format_bytes(header.raw_size),
                header.total
            ));
        }

        if !self.pending.contains_key(&header.id) {
            self.prune_stale();
        }
        let now = Instant::now();
        let entry = self
            .pending
            .entry(header.id.clone())
            .or_insert_with(|| (header.clone(), BTreeMap::new(), now));
        if entry.0.sha256 != header.sha256 || entry.0.total != header.total {
            *entry = (header.clone(), BTreeMap::new(), now);
        } else {
            entry.2 = now;
        }
        entry.1.insert(header.part, parsed.chunk_bytes);

        let received_parts: Vec<usize> = entry.1.keys().copied().collect();
        if received_parts.len() < header.total {
            return Ok(ReassemblyProgress {
                id: header.id,
                name: header.name,
                received_parts,
                total: header.total,
                raw_size: header.raw_size,
                sha256: header.sha256,
                files: header.files,
                media_count: header.media_count,
                complete: false,
                zip_bytes: None,
            });
        }

        let (hdr, mut parts_map, _) = self.pending.remove(&header.id).unwrap();
        let actual_total: usize = parts_map.values().map(|chunk| chunk.len()).sum();
        if actual_total != hdr.raw_size {
            return Err(format!(
                "Reassembled size mismatch: expected {}, got {actual_total}",
                hdr.raw_size
            ));
        }
        let merged = if hdr.total == 1 {
            parts_map
                .remove(&1)
                .ok_or_else(|| "Missing part 1/1".to_string())?
        } else {
            let mut buf = Vec::with_capacity(actual_total);
            for i in 1..=hdr.total {
                let chunk = parts_map
                    .get(&i)
                    .ok_or_else(|| format!("Missing part {i}/{}", hdr.total))?;
                buf.extend_from_slice(chunk);
            }
            buf
        };
        let actual = sha256_hex(&merged);
        if actual != hdr.sha256 {
            return Err(format!(
                "Reassembled SHA-256 mismatch: expected {}, got {actual}",
                hdr.sha256
            ));
        }

        Ok(ReassemblyProgress {
            id: hdr.id,
            name: hdr.name,
            received_parts,
            total: hdr.total,
            raw_size: hdr.raw_size,
            sha256: hdr.sha256,
            files: hdr.files,
            media_count: hdr.media_count,
            complete: true,
            zip_bytes: Some(merged),
        })
    }
}

fn split_path_and_line_range(raw: &str) -> (&str, Option<String>) {
    let trimmed = raw.trim();
    if !trimmed.ends_with(')') {
        return (trimmed, None);
    }
    let Some(open_idx) = trimmed.rfind('(') else {
        return (trimmed, None);
    };
    let inside = trimmed[open_idx + 1..trimmed.len() - 1].trim();
    let lower = inside.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("lines") {
        r
    } else if let Some(r) = lower.strip_prefix("line") {
        r
    } else {
        return (trimmed, None);
    };
    let rest = rest.trim();
    if !rest.is_empty()
        && rest.chars().any(|c| c.is_ascii_digit())
        && rest
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '-' | ',') || c.is_ascii_whitespace())
    {
        (trimmed[..open_idx].trim(), Some(inside.to_string()))
    } else {
        (trimmed, None)
    }
}

fn parse_fence_open(line: &str) -> Option<(char, usize, String)> {
    let trimmed = line.trim_start_matches(' ');
    let leading_spaces = line.len() - trimmed.len();
    if leading_spaces <= 3 && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
        let ch = trimmed.chars().next()?;
        let count = trimmed.chars().take_while(|&c| c == ch).count();
        let info = trimmed[count..].trim();
        if !(ch == '`' && info.contains('`')) {
            let lang = info
                .split_whitespace()
                .next()
                .filter(|token| !token.is_empty())
                .unwrap_or("plaintext")
                .to_string();
            return Some((ch, count, lang));
        }
    }
    None
}

fn is_fence_close(line: &str, fence_char: char, fence_len: usize) -> bool {
    let trimmed = line.trim_start_matches(' ');
    let leading_spaces = line.len() - trimmed.len();
    leading_spaces <= 3
        && trimmed.len() >= fence_len
        && trimmed.chars().all(|c| c == fence_char || c.is_whitespace())
        && trimmed.trim_end().chars().all(|c| c == fence_char)
        && trimmed.trim_end().len() >= fence_len
}

fn is_explicit_binary_placeholder_line(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("[binary") {
        return rest.is_empty()
            || (!rest.as_bytes()[0].is_ascii_alphanumeric() && rest.as_bytes()[0] != b'_');
    }
    if let Some(after_gt) = lower.strip_prefix('>') {
        let after_gt = after_gt.trim_start();
        if let Some(rest) = after_gt.strip_prefix("*(binary") {
            return rest.is_empty()
                || (!rest.as_bytes()[0].is_ascii_alphanumeric() && rest.as_bytes()[0] != b'_');
        }
    }
    false
}

fn get_comment_block(relative_path: &str, language: &str, comment_text: &str) -> String {
    let base_name = relative_path.rsplit('/').next().unwrap_or("").to_lowercase();
    let ext = match base_name.rfind('.') {
        Some(idx) if idx > 0 => &base_name[idx + 1..],
        _ => "",
    };
    let lang_lower = language.to_lowercase();
    let key = if !ext.is_empty() {
        ext
    } else {
        lang_lower.as_str()
    };

    let is_hash = matches!(
        base_name.as_str(),
        "dockerfile"
            | "makefile"
            | "gnumakefile"
            | "jenkinsfile"
            | ".gitignore"
            | ".dockerignore"
            | ".env"
    ) || base_name.starts_with("dockerfile.")
        || base_name.starts_with(".env.")
        || matches!(
            key,
            "py" | "pyi"
                | "python"
                | "sh"
                | "bash"
                | "zsh"
                | "fish"
                | "shell"
                | "yaml"
                | "yml"
                | "rb"
                | "ruby"
                | "pl"
                | "perl"
                | "r"
                | "toml"
                | "ini"
                | "conf"
                | "cfg"
                | "properties"
                | "ps1"
                | "powershell"
                | "tf"
                | "hcl"
                | "dockerfile"
                | "makefile"
        );
    if is_hash {
        return format!("# ==================== {comment_text} ====================");
    }
    if matches!(
        key,
        "html" | "htm" | "xml" | "svg" | "vue" | "svelte" | "md" | "markdown"
    ) {
        return format!("<!-- ==================== {comment_text} ==================== -->");
    }
    if matches!(key, "sql" | "lua" | "hs" | "haskell" | "elm") {
        return format!("-- ==================== {comment_text} ====================");
    }
    if matches!(key, "css" | "scss" | "less") {
        return format!("/* ==================== {comment_text} ==================== */");
    }
    if matches!(key, "bat" | "cmd") {
        return format!("REM ==================== {comment_text} ====================");
    }
    format!("// ==================== {comment_text} ====================")
}

struct PendingBlockFile {
    relative_path: String,
    line_range: Option<String>,
    language: String,
    is_binary: bool,
    has_code_block: bool,
}

struct BlockSnippet {
    line_range: Option<String>,
    content: String,
}

struct MergedBlockEntry {
    relative_path: String,
    language: String,
    snippets: Vec<BlockSnippet>,
    is_binary: bool,
}

fn push_parsed_block_file(
    by_path: &mut Vec<MergedBlockEntry>,
    idx_map: &mut HashMap<String, usize>,
    file: PendingBlockFile,
    content: String,
) {
    let clean_path = normalize_rel_path(&file.relative_path);
    if clean_path.is_empty() {
        return;
    }
    let language = if file.language.is_empty() {
        "plaintext".to_string()
    } else {
        file.language
    };

    if let Some(&pos) = idx_map.get(&clean_path) {
        let existing = &mut by_path[pos];
        let is_incoming_empty_placeholder = file.is_binary && content.is_empty();
        let is_existing_empty_placeholder =
            existing.is_binary && existing.snippets.iter().all(|s| s.content.is_empty());
        if is_incoming_empty_placeholder && !is_existing_empty_placeholder {
            return;
        }
        if is_existing_empty_placeholder && !is_incoming_empty_placeholder {
            existing.snippets = vec![BlockSnippet {
                line_range: file.line_range,
                content,
            }];
            existing.is_binary = false;
        } else {
            existing.snippets.push(BlockSnippet {
                line_range: file.line_range,
                content,
            });
            if !file.is_binary {
                existing.is_binary = false;
            }
        }
        if existing.language == "plaintext" && !language.is_empty() && language != "plaintext" {
            existing.language = language;
        }
    } else {
        idx_map.insert(clean_path.clone(), by_path.len());
        by_path.push(MergedBlockEntry {
            relative_path: clean_path,
            language,
            snippets: vec![BlockSnippet {
                line_range: file.line_range,
                content,
            }],
            is_binary: file.is_binary,
        });
    }
}

/// Lightweight BlockClip text parser (`File: path/to/file\n```lang\n...\n````)
/// so classic BlockClip text pasted into ClipRelay turns into a real inspectable file tree.
pub fn parse_blockclip_text(raw: &str) -> Vec<ZipBuildEntry> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let clean = raw
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let lines: Vec<&str> = clean.split('\n').collect();
    let mut by_path: Vec<MergedBlockEntry> = Vec::new();
    let mut idx_map: HashMap<String, usize> = HashMap::new();

    let mut current_file: Option<PendingBlockFile> = None;
    let mut in_fence = false;
    let mut in_stray_fence = false;
    let mut fence_char = '`';
    let mut fence_len = 3usize;
    let mut body_lines: Vec<String> = Vec::new();
    let mut prose_chars = 0usize;
    let mut code_chars = 0usize;
    let mut closed_fenced_blocks = 0usize;

    for (i, &line) in lines.iter().enumerate() {
        if in_fence {
            if is_fence_close(line, fence_char, fence_len) {
                if let Some(file) = current_file.take() {
                    let content = body_lines.join("\n");
                    code_chars += content.trim().chars().count();
                    closed_fenced_blocks += 1;
                    push_parsed_block_file(&mut by_path, &mut idx_map, file, content);
                }
                body_lines.clear();
                in_fence = false;
                continue;
            }
            body_lines.push(line.to_string());
            continue;
        }

        if in_stray_fence {
            if is_fence_close(line, fence_char, fence_len) {
                in_stray_fence = false;
            } else {
                prose_chars += line.trim().chars().count();
            }
            continue;
        }

        // Check `File: <path>` header (case-insensitive, requiring non-empty normalized path)
        if line.len() >= 5 && line.is_char_boundary(5) && line[..5].eq_ignore_ascii_case("file:") {
            let rest = &line[5..];
            let (path_part, line_range) = split_path_and_line_range(rest);
            let norm = normalize_rel_path(path_part);
            if !norm.is_empty() {
                if let Some(mut prev) = current_file.take() {
                    if !prev.has_code_block {
                        prev.is_binary = true;
                    }
                    push_parsed_block_file(&mut by_path, &mut idx_map, prev, String::new());
                }
                current_file = Some(PendingBlockFile {
                    relative_path: norm,
                    line_range,
                    language: "plaintext".to_string(),
                    is_binary: false,
                    has_code_block: false,
                });
                body_lines.clear();
                continue;
            }
        }

        if current_file.is_some() {
            if let Some((ch, count, lang)) = parse_fence_open(line) {
                fence_char = ch;
                fence_len = count;
                if let Some(file) = current_file.as_mut() {
                    file.language = lang;
                    file.has_code_block = true;
                }
                in_fence = true;
                body_lines.clear();
                continue;
            }

            let trimmed_line = line.trim();
            if trimmed_line.is_empty() {
                continue;
            }
            if trimmed_line == "---" {
                let upcoming = lines[i + 1..]
                    .iter()
                    .copied()
                    .find(|l| !l.trim().is_empty());
                if upcoming.and_then(parse_fence_open).is_some() {
                    continue;
                }
                if let Some(mut file) = current_file.take() {
                    file.is_binary = true;
                    push_parsed_block_file(&mut by_path, &mut idx_map, file, String::new());
                }
                continue;
            }
            if is_explicit_binary_placeholder_line(trimmed_line) {
                if let Some(mut file) = current_file.take() {
                    file.is_binary = true;
                    push_parsed_block_file(&mut by_path, &mut idx_map, file, String::new());
                }
                continue;
            }

            // Any non-blank, non-fence prose line cancels the pending `File:` header
            current_file = None;
            prose_chars += trimmed_line.chars().count();
            continue;
        }

        let trimmed_line = line.trim();
        if trimmed_line.is_empty() || trimmed_line == "---" {
            continue;
        }

        if let Some((ch, count, _lang)) = parse_fence_open(line) {
            fence_char = ch;
            fence_len = count;
            // Consume stray fenced block so `File:` examples inside Markdown docs are never misparsed
            in_stray_fence = true;
            continue;
        }

        prose_chars += trimmed_line.chars().count();
    }

    if let Some(mut file) = current_file.take() {
        if !in_fence && !file.has_code_block {
            file.is_binary = true;
            push_parsed_block_file(&mut by_path, &mut idx_map, file, String::new());
        } else {
            let content = body_lines.join("\n");
            code_chars += content.trim().chars().count();
            push_parsed_block_file(&mut by_path, &mut idx_map, file, content);
        }
    }

    // Heuristic guard: avoid misclassifying normal Markdown notes / AI replies / plain logs as BlockClip bundles
    let total_non_ws = prose_chars + code_chars;
    if by_path.is_empty()
        || closed_fenced_blocks == 0
        || by_path.iter().all(|entry| entry.is_binary)
        || (by_path.len() == 1 && total_non_ws > 0 && prose_chars * 2 > total_non_ws)
        || (prose_chars > 1200 && total_non_ws > 0 && prose_chars * 100 > total_non_ws * 45)
    {
        return Vec::new();
    }

    by_path
        .into_iter()
        .map(|entry| {
            let content = if entry.is_binary {
                format!("[Binary file omitted: {}]\n", entry.relative_path)
            } else if entry.snippets.len() == 1 {
                let only = &entry.snippets[0];
                if let Some(ref lr) = only.line_range {
                    let header = get_comment_block(
                        &entry.relative_path,
                        &entry.language,
                        &format!("Snippet ({lr})"),
                    );
                    format!("{header}\n{}", only.content)
                } else {
                    only.content.clone()
                }
            } else {
                entry
                    .snippets
                    .iter()
                    .enumerate()
                    .map(|(idx, s)| {
                        let label = match s.line_range {
                            Some(ref lr) => format!("Snippet #{} ({lr})", idx + 1),
                            None => format!("Snippet #{}", idx + 1),
                        };
                        let header = get_comment_block(&entry.relative_path, &entry.language, &label);
                        format!("{header}\n{}", s.content)
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n")
            };
            ZipBuildEntry {
                relative_path: entry.relative_path,
                bytes: content.into_bytes(),
            }
        })
        .collect()
}

pub fn format_bytes(bytes: usize) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut unit = 0usize;
    while val >= 1024.0 && unit + 1 < UNITS.len() {
        val /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.2} {}", UNITS[unit])
    }
}

#[inline]
fn is_cjk_codepoint(cp: u32) -> bool {
    matches!(
        cp,
        0x3000..=0x303F
            | 0x3040..=0x309F
            | 0x30A0..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2A6DF
    )
}

#[inline]
fn is_ascii_punct_codepoint(cp: u32) -> bool {
    matches!(cp, 0x21..=0x2F | 0x3A..=0x40 | 0x5B..=0x60 | 0x7B..=0x7E)
}

/// Deterministic, zero-dependency CJK-aware heuristic LLM token estimator.
/// Must stay bit-for-bit identical to `protocol/ts/tokenEstimator.ts`.
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut quarter_units: u64 = 0;
    for ch in text.chars() {
        let cp = ch as u32;
        if is_cjk_codepoint(cp) {
            quarter_units += 4;
        } else if cp <= 0x7F {
            if is_ascii_punct_codepoint(cp) {
                quarter_units += 2;
            } else {
                quarter_units += 1;
            }
        } else {
            quarter_units += 2;
        }
    }
    quarter_units.div_ceil(4) as usize
}

/// Estimate tokens from raw UTF-8 text bytes (returns 0 for empty slices).
pub fn estimate_tokens_from_bytes(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    let text = String::from_utf8_lossy(bytes);
    estimate_tokens(&text)
}

/// Format an estimated token count with a leading `~` prefix, e.g. `~42 tokens`, `~12.4k tokens`, `~1.2M tokens`.
/// Must stay bit-for-bit identical to `protocol/ts/tokenEstimator.ts`.
pub fn format_tokens(tokens: usize) -> String {
    if tokens < 1_000 {
        return format!("~{tokens} tokens");
    }
    let n = tokens as u64;
    if n < 999_950 {
        let tenths = (n + 50) / 100;
        let whole = tenths / 10;
        let frac = tenths % 10;
        if frac == 0 {
            format!("~{whole}k tokens")
        } else {
            format!("~{whole}.{frac}k tokens")
        }
    } else {
        let tenths = (n + 50_000) / 100_000;
        let whole = tenths / 10;
        let frac = tenths % 10;
        if frac == 0 {
            format!("~{whole}M tokens")
        } else {
            format!("~{whole}.{frac}M tokens")
        }
    }
}
