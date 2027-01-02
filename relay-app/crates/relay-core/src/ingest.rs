use crate::ingest_pipe::{coalesce_duplicate_entries, normalize_fs_lookup_key};
use crate::protocol::{
    append_raw_entry_to_zip, append_zip_raw_copy_with_cancel, build_zip_from_entries,
    detect_binary, encode_archive_parts, estimate_tokens, extract_zip_entry,
    extract_zip_entry_limited, filter_zip_raw_copy, filter_zip_raw_copy_with_cancel, format_bytes,
    infer_language, infer_mime, inspect_zip_bytes, is_image_path, is_sensitive_path,
    normalize_rel_path, parse_blockclip_text, probe_archive_envelope,
    redact_zip_streaming_with_cancel, ArchiveEntryMeta, ArchiveReassembler, IndexedZipArchive,
    ZipBuildEntry,
};
use crate::secret_scanner::{redact_secrets_in_text, scan_text_for_secrets};
use crate::storage::{ItemKind, NewItemInput, RelayDb, RelayItemMeta, RelaySettings};
use chrono::Local;
use ignore::WalkBuilder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, RgbaImage};
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use zip::ZipWriter;

const HARD_IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".cache",
    "__pycache__",
    ".venv",
    "venv",
    ".gradle",
    ".idea",
    ".vscode",
    "coverage",
    "release-artifacts",
    "__MACOSX",
];

pub fn encode_rgba_to_png(width: usize, height: usize, rgba: Vec<u8>) -> Result<Vec<u8>, String> {
    let img = RgbaImage::from_raw(width as u32, height as u32, rgba)
        .ok_or_else(|| "Invalid RGBA buffer dimensions".to_string())?;
    let dyn_img = DynamicImage::ImageRgba8(img);
    let mut cursor = Cursor::new(Vec::new());
    dyn_img
        .write_to(&mut cursor, ImageFormat::Png)
        .map_err(|e| format!("Encode PNG failed: {e}"))?;
    Ok(cursor.into_inner())
}

pub fn make_thumbnail_png(image_bytes: &[u8], max_dim: u32) -> Option<Vec<u8>> {
    let img = image::load_from_memory(image_bytes).ok()?;
    let thumb = if img.width() > max_dim || img.height() > max_dim {
        img.resize(max_dim, max_dim, FilterType::Triangle)
    } else {
        img
    };
    let mut out = Cursor::new(Vec::new());
    thumb.write_to(&mut out, ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

fn sum_manifest_tokens(manifest: &[ArchiveEntryMeta]) -> usize {
    manifest
        .iter()
        .fold(0usize, |acc, m| acc.saturating_add(m.estimated_tokens))
}

fn default_unchecked_paths(manifest: &[ArchiveEntryMeta], exclude_sensitive: bool) -> Vec<String> {
    if !exclude_sensitive {
        return Vec::new();
    }
    manifest
        .iter()
        .filter(|m| m.is_sensitive)
        .map(|m| m.path.clone())
        .collect()
}

fn first_image_thumb_from_zip(zip_bytes: &[u8], manifest: &[ArchiveEntryMeta]) -> Option<Vec<u8>> {
    let img_meta = manifest.iter().find(|m| is_image_path(&m.path))?;
    let raw = extract_zip_entry(zip_bytes, &img_meta.path).ok()?;
    make_thumbnail_png(&raw, 96)
}

fn should_skip_dir_name(name: &str) -> bool {
    HARD_IGNORED_DIRS.contains(&name)
}

fn lookup_dirty_override<'a>(
    path: &Path,
    overrides: &'a HashMap<String, Vec<u8>>,
) -> Option<&'a [u8]> {
    if overrides.is_empty() {
        return None;
    }
    let key = normalize_fs_lookup_key(path);
    if let Some(bytes) = overrides.get(&key) {
        return Some(bytes.as_slice());
    }
    if let Ok(canon) = std::fs::canonicalize(path) {
        let canon_key = normalize_fs_lookup_key(&canon);
        if let Some(bytes) = overrides.get(&canon_key) {
            return Some(bytes.as_slice());
        }
    }
    None
}

fn collect_entries_from_paths_with_overrides(
    paths: &[PathBuf],
    dirty_overrides: &HashMap<String, Vec<u8>>,
    max_total_bytes: usize,
) -> Result<(String, Vec<ZipBuildEntry>, usize), String> {
    let mut entries: Vec<ZipBuildEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut running_bytes = 0usize;
    let mut skipped_count = 0usize;

    let inferred_title = if paths.len() == 1 {
        paths[0]
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("archive")
            .to_string()
    } else {
        format!("files_{}", Local::now().format("%H%M%S"))
    };

    for root in paths {
        if !root.exists() {
            continue;
        }
        if root.is_file() {
            let name = root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file.bin");
            let clean = normalize_rel_path(name);
            if clean.is_empty() {
                continue;
            }
            let bytes = if let Some(ov) = lookup_dirty_override(root, dirty_overrides) {
                if (running_bytes as u64).saturating_add(ov.len() as u64) > max_total_bytes as u64 {
                    return Err(format!(
                        "所选文件总大小超过上限 ({})，请分批或调大上限",
                        format_bytes(max_total_bytes)
                    ));
                }
                ov.to_vec()
            } else {
                let meta = std::fs::metadata(root)
                    .map_err(|e| format!("Read file metadata {} failed: {e}", root.display()))?;
                let file_len = meta.len();
                if (running_bytes as u64).saturating_add(file_len) > max_total_bytes as u64 {
                    return Err(format!(
                        "所选文件总大小超过上限 ({})，请分批或调大上限",
                        format_bytes(max_total_bytes)
                    ));
                }
                std::fs::read(root)
                    .map_err(|e| format!("Read file {} failed: {e}", root.display()))?
            };
            if running_bytes.saturating_add(bytes.len()) > max_total_bytes {
                return Err(format!(
                    "所选文件总大小超过上限 ({})，请分批或调大上限",
                    format_bytes(max_total_bytes)
                ));
            }
            let rel = make_unique_path(&clean, &mut seen);
            running_bytes += bytes.len();
            entries.push(ZipBuildEntry {
                relative_path: rel,
                bytes,
            });
            continue;
        }

        if root.is_dir() {
            let raw_root_name = root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("folder");
            let clean_root_base = normalize_rel_path(raw_root_name);
            let clean_root_base = if clean_root_base.is_empty() {
                "folder".to_string()
            } else {
                clean_root_base
            };
            let prefix_root = paths.len() > 1 || !clean_root_base.is_empty();
            // Disambiguate colliding top-level folder names using normalized prefix
            let mut root_name = clean_root_base.clone();
            if prefix_root && paths.len() > 1 {
                let mut suffix = 2usize;
                while seen.iter().any(|p| p.starts_with(&format!("{root_name}/"))) {
                    root_name = format!("{clean_root_base}_{suffix}");
                    suffix += 1;
                }
            }

            let mut walker = WalkBuilder::new(root);
            walker
                .hidden(false)
                // Critical: respect `.gitignore` even when the dropped folder has no `.git` directory!
                .require_git(false)
                .git_ignore(true)
                .git_global(true)
                .git_exclude(true)
                .parents(true)
                .filter_entry(|ent| {
                    if ent.depth() > 0 && ent.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        if let Some(name) = ent.file_name().to_str() {
                            if should_skip_dir_name(name) {
                                return false;
                            }
                        }
                    }
                    true
                });

            for res in walker.build() {
                let Ok(dent) = res else {
                    skipped_count += 1;
                    continue;
                };
                if !dent.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    continue;
                }
                let full_path = dent.path();
                let Ok(rel_inside) = full_path.strip_prefix(root) else {
                    continue;
                };
                let rel_str = rel_inside.to_string_lossy().replace('\\', "/");
                let combined = if prefix_root {
                    format!("{root_name}/{rel_str}")
                } else {
                    rel_str
                };
                let clean = normalize_rel_path(&combined);
                if clean.is_empty() {
                    continue;
                }
                let bytes = if let Some(ov) = lookup_dirty_override(full_path, dirty_overrides) {
                    if (running_bytes as u64).saturating_add(ov.len() as u64)
                        > max_total_bytes as u64
                    {
                        return Err(format!(
                            "文件夹 {} 内容总大小超过上限 ({})，已中止扫描（可在设置调大上限）",
                            root_name,
                            format_bytes(max_total_bytes)
                        ));
                    }
                    ov.to_vec()
                } else {
                    let Ok(meta) = std::fs::metadata(full_path) else {
                        skipped_count += 1;
                        continue;
                    };
                    let file_len = meta.len();
                    if (running_bytes as u64).saturating_add(file_len) > max_total_bytes as u64 {
                        return Err(format!(
                            "文件夹 {} 内容总大小超过上限 ({})，已中止扫描（可在设置调大上限）",
                            root_name,
                            format_bytes(max_total_bytes)
                        ));
                    }
                    let Ok(disk_bytes) = std::fs::read(full_path) else {
                        skipped_count += 1;
                        continue;
                    };
                    disk_bytes
                };
                if running_bytes.saturating_add(bytes.len()) > max_total_bytes {
                    return Err(format!(
                        "文件夹 {} 内容总大小超过上限 ({})，已中止扫描（可在设置调大上限）",
                        root_name,
                        format_bytes(max_total_bytes)
                    ));
                }
                let rel = make_unique_path(&clean, &mut seen);
                running_bytes += bytes.len();
                entries.push(ZipBuildEntry {
                    relative_path: rel,
                    bytes,
                });
            }
        }
    }

    if entries.is_empty() {
        return Err("未扫描到可用文件（可能均被 .gitignore 或忽略目录过滤）".to_string());
    }

    Ok((inferred_title, entries, skipped_count))
}

pub fn commit_prepared_item(
    db: &mut RelayDb,
    input: NewItemInput,
    settings: &RelaySettings,
) -> Result<RelayItemMeta, String> {
    let item = db.insert_item(input)?;
    let _ = db.enforce_retention_protecting(
        settings.max_items,
        settings.max_total_mb,
        Some(&item.id),
    );
    Ok(item)
}

pub fn prepare_entries_ingest(
    title_base: &str,
    entries: Vec<ZipBuildEntry>,
    settings: &RelaySettings,
) -> Result<NewItemInput, String> {
    let entries = coalesce_duplicate_entries(entries)?;
    if entries.is_empty() {
        return Err("没有可入库的文件条目".to_string());
    }
    let max_bytes = settings.max_archive_mb.max(1) * 1024 * 1024;
    let (zip_bytes, manifest) = build_zip_from_entries(&entries)?;
    if zip_bytes.len() > max_bytes {
        return Err(format!(
            "打包后 ZIP 体积 {} 超过上限 {}",
            format_bytes(zip_bytes.len()),
            format_bytes(max_bytes)
        ));
    }

    let media_count = manifest.iter().filter(|m| m.is_media).count();
    let estimated_tokens = sum_manifest_tokens(&manifest);
    let thumb = first_image_thumb_from_zip(&zip_bytes, &manifest);
    let unchecked = default_unchecked_paths(&manifest, settings.exclude_sensitive_by_default);
    let base = title_base.trim();
    let clean_base = if base.is_empty() { "archive" } else { base };
    let title = if clean_base.to_lowercase().ends_with(".zip") {
        clean_base.to_string()
    } else {
        format!("{clean_base}.zip")
    };
    let preview = format!(
        "{} 个文件{}",
        manifest.len(),
        if media_count > 0 {
            format!("（含 {media_count} 个图片/非文本）")
        } else {
            "（纯代码/文本）".to_string()
        }
    );

    Ok(NewItemInput {
        kind: ItemKind::Archive,
        title,
        mime: "application/zip".to_string(),
        raw_bytes: zip_bytes,
        file_count: manifest.len(),
        media_count,
        estimated_tokens,
        preview_text: preview,
        thumb_png: thumb,
        manifest,
        unchecked_paths: unchecked,
    })
}

pub fn prepare_paths_ingest(
    paths: &[PathBuf],
    settings: &RelaySettings,
) -> Result<(NewItemInput, usize), String> {
    prepare_paths_ingest_with_overrides(paths, &HashMap::new(), None, settings)
}

pub fn prepare_paths_ingest_with_overrides(
    paths: &[PathBuf],
    dirty_overrides_raw: &HashMap<String, String>,
    title_override: Option<&str>,
    settings: &RelaySettings,
) -> Result<(NewItemInput, usize), String> {
    let max_bytes = settings.max_archive_mb.max(1) * 1024 * 1024;
    let mut dirty_overrides: HashMap<String, Vec<u8>> = HashMap::with_capacity(dirty_overrides_raw.len());
    for (k, v) in dirty_overrides_raw {
        dirty_overrides.insert(normalize_fs_lookup_key(Path::new(k)), v.as_bytes().to_vec());
    }

    // Single standalone image or non-text binary file -> inspect only first 8 KB first (no double read!)
    // Single text/code file falls through to the unified 4x scan + compressed ZIP size check below.
    if dirty_overrides.is_empty() && paths.len() == 1 && paths[0].is_file() {
        let p = &paths[0];
        let name = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file.bin")
            .to_string();
        let meta = std::fs::metadata(p).map_err(|e| format!("读取文件信息失败: {e}"))?;
        let is_img = is_image_path(&name);
        let is_bin = if is_img {
            true
        } else {
            let mut sample = [0u8; 8192];
            let n = std::fs::File::open(p)
                .and_then(|mut f| f.read(&mut sample))
                .map_err(|e| format!("读取文件失败: {e}"))?;
            detect_binary(&name, &sample[..n])
        };

        if is_img || is_bin {
            if meta.len() > max_bytes as u64 {
                return Err(format!(
                    "文件超过上限 {}（当前 {}）",
                    format_bytes(max_bytes),
                    format_bytes(meta.len().min(usize::MAX as u64) as usize)
                ));
            }
            let bytes = std::fs::read(p).map_err(|e| format!("读取文件失败: {e}"))?;
            if bytes.len() > max_bytes {
                return Err(format!(
                    "文件超过上限 {}（当前 {}）",
                    format_bytes(max_bytes),
                    format_bytes(bytes.len())
                ));
            }

            if is_img {
                let thumb = make_thumbnail_png(&bytes, 96);
                let mime = infer_mime(&name).to_string();
                let entry = ArchiveEntryMeta {
                    path: normalize_rel_path(&name),
                    size: bytes.len(),
                    is_binary: true,
                    is_media: true,
                    is_sensitive: is_sensitive_path(&name),
                    mime: mime.clone(),
                    language: "plaintext".to_string(),
                    estimated_tokens: 0,
                    secret_match_count: 0,
                    secret_rules: Vec::new(),
                };
                return Ok((
                    NewItemInput {
                        kind: ItemKind::Image,
                        title: name,
                        mime,
                        raw_bytes: bytes,
                        file_count: 1,
                        media_count: 1,
                        estimated_tokens: 0,
                        preview_text: "图片文件".to_string(),
                        thumb_png: thumb,
                        manifest: vec![entry],
                        unchecked_paths: Vec::new(),
                    },
                    0,
                ));
            }

            // Single non-image binary file (e.g. PDF / DOCX / XLSX / ZIP)
            if name.to_lowercase().ends_with(".zip") {
                if let Ok(manifest) = inspect_zip_bytes(&bytes) {
                    let media_count = manifest.iter().filter(|m| m.is_media).count();
                    let estimated_tokens = sum_manifest_tokens(&manifest);
                    let thumb = first_image_thumb_from_zip(&bytes, &manifest);
                    let unchecked =
                        default_unchecked_paths(&manifest, settings.exclude_sensitive_by_default);
                    let preview = format!(
                        "{} 个文件{}",
                        manifest.len(),
                        if media_count > 0 {
                            format!("（含 {media_count} 个图片/非文本）")
                        } else {
                            String::new()
                        }
                    );
                    return Ok((
                        NewItemInput {
                            kind: ItemKind::Archive,
                            title: name,
                            mime: "application/zip".to_string(),
                            raw_bytes: bytes,
                            file_count: manifest.len(),
                            media_count,
                            estimated_tokens,
                            preview_text: preview,
                            thumb_png: thumb,
                            manifest,
                            unchecked_paths: unchecked,
                        },
                        0,
                    ));
                }
            }

            let mime = infer_mime(&name).to_string();
            let entry = ArchiveEntryMeta {
                path: normalize_rel_path(&name),
                size: bytes.len(),
                is_binary: true,
                is_media: true,
                is_sensitive: is_sensitive_path(&name),
                mime: mime.clone(),
                language: "plaintext".to_string(),
                estimated_tokens: 0,
                secret_match_count: 0,
                secret_rules: Vec::new(),
            };
            return Ok((
                NewItemInput {
                    kind: ItemKind::File,
                    title: name.clone(),
                    mime: mime.clone(),
                    raw_bytes: bytes,
                    file_count: 1,
                    media_count: 1,
                    estimated_tokens: 0,
                    preview_text: format!("{name} ({mime})"),
                    thumb_png: None,
                    manifest: vec![entry],
                    unchecked_paths: Vec::new(),
                },
                0,
            ));
        }
    }

    // Folder or multi-file batch -> pack into lossless ZIP preserving exact directory tree.
    // Allow up to 4x raw bytes during filtered scan (code compresses ~75-85%) so folders that
    // fit well within `max_bytes` after `.gitignore` & ZIP compression are never rejected prematurely.
    let scan_raw_limit = max_bytes.saturating_mul(4);
    let (title_base, entries, skipped) =
        collect_entries_from_paths_with_overrides(paths, &dirty_overrides, scan_raw_limit)?;
    let chosen_title = title_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&title_base);
    let input = prepare_entries_ingest(chosen_title, entries, settings)?;
    Ok((input, skipped))
}

pub fn ingest_paths(
    db: &mut RelayDb,
    paths: &[PathBuf],
    settings: &RelaySettings,
) -> Result<(RelayItemMeta, usize), String> {
    let (input, skipped) = prepare_paths_ingest(paths, settings)?;
    let item = commit_prepared_item(db, input, settings)?;
    Ok((item, skipped))
}

#[derive(Debug)]
pub enum TextIngestOutcome {
    Stored(Box<RelayItemMeta>),
    PartialPart {
        name: String,
        received: usize,
        total: usize,
    },
}

#[derive(Debug)]
pub enum PreparedTextIngest {
    Ready(NewItemInput),
    PartialPart {
        name: String,
        received: usize,
        total: usize,
    },
}

pub fn prepare_text_ingest(
    reassembler: &mut ArchiveReassembler,
    raw_text: String,
    settings: &RelaySettings,
) -> Result<PreparedTextIngest, String> {
    if raw_text.trim().is_empty() {
        return Err("文本为空".to_string());
    }
    let max_bytes = settings.max_archive_mb.max(1) * 1024 * 1024;

    // 1. CR-ARCHIVE-V1 envelope (single-part or multi-part)
    if let Some(probed) = probe_archive_envelope(&raw_text) {
        if probed.raw_size > max_bytes {
            return Err(format!(
                "归档体积 {} 超过上限 {} MB，可在设置中调大上限",
                format_bytes(probed.raw_size),
                settings.max_archive_mb.max(1)
            ));
        }
        let progress = reassembler.push_text(&raw_text)?;
        if !progress.complete {
            return Ok(PreparedTextIngest::PartialPart {
                name: progress.name,
                received: progress.received_parts.len(),
                total: progress.total,
            });
        }
        let zip_bytes = progress.zip_bytes.unwrap_or_default();
        if zip_bytes.len() > max_bytes {
            return Err(format!(
                "归档体积 {} 超过上限 {} MB，可在设置中调大上限",
                format_bytes(zip_bytes.len()),
                settings.max_archive_mb.max(1)
            ));
        }
        let manifest = inspect_zip_bytes(&zip_bytes)?;
        let media_count = manifest.iter().filter(|m| m.is_media).count();
        let estimated_tokens = sum_manifest_tokens(&manifest);
        let thumb = first_image_thumb_from_zip(&zip_bytes, &manifest);
        let unchecked = default_unchecked_paths(&manifest, settings.exclude_sensitive_by_default);
        let preview = format!(
            "{} 个文件{}",
            manifest.len(),
            if media_count > 0 {
                format!("（含 {media_count} 个图片/非文本）")
            } else {
                "（纯代码/文本）".to_string()
            }
        );
        return Ok(PreparedTextIngest::Ready(NewItemInput {
            kind: ItemKind::Archive,
            title: progress.name,
            mime: "application/zip".to_string(),
            raw_bytes: zip_bytes,
            file_count: manifest.len(),
            media_count,
            estimated_tokens,
            preview_text: preview,
            thumb_png: thumb,
            manifest,
            unchecked_paths: unchecked,
        }));
    }

    if raw_text.len() > max_bytes {
        return Err(format!(
            "文本体积 {} 超过上限 {} MB，可在设置中调大上限",
            format_bytes(raw_text.len()),
            settings.max_archive_mb.max(1)
        ));
    }

    // 2. Classic BlockClip multi-file markdown -> pack into structured Code archive for tree inspection
    let bc_entries = parse_blockclip_text(&raw_text);
    if !bc_entries.is_empty() {
        let (zip_bytes, manifest) = build_zip_from_entries(&bc_entries)?;
        let media_count = manifest.iter().filter(|m| m.is_media).count();
        let estimated_tokens = sum_manifest_tokens(&manifest);
        let unchecked = default_unchecked_paths(&manifest, settings.exclude_sensitive_by_default);
        let title = infer_code_bundle_title(&manifest);
        let preview = format!("{} 个代码文件（BlockClip）", manifest.len());
        return Ok(PreparedTextIngest::Ready(NewItemInput {
            kind: ItemKind::Code,
            title,
            mime: "application/zip".to_string(),
            raw_bytes: zip_bytes,
            file_count: manifest.len(),
            media_count,
            estimated_tokens,
            preview_text: preview,
            thumb_png: None,
            manifest,
            unchecked_paths: unchecked,
        }));
    }

    // 3. Plain text / logs / JSON / Markdown
    let estimated_tokens = estimate_tokens(&raw_text);
    let secret_scan = scan_text_for_secrets(&raw_text);
    let safe_meta_source = if secret_scan.match_count > 0 {
        redact_secrets_in_text(&raw_text).redacted_text
    } else {
        raw_text.clone()
    };
    let first_line = safe_meta_source
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("文本片段");
    let title: String = first_line.chars().take(48).collect();
    let preview: String = safe_meta_source
        .lines()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(140)
        .collect();
    let raw_bytes = raw_text.into_bytes();
    let (manifest, unchecked_paths) = if secret_scan.match_count > 0 {
        let entry = ArchiveEntryMeta {
            path: title.clone(),
            size: raw_bytes.len(),
            is_binary: false,
            is_media: false,
            is_sensitive: true,
            mime: "text/plain".to_string(),
            language: "plaintext".to_string(),
            estimated_tokens,
            secret_match_count: secret_scan.match_count,
            secret_rules: secret_scan.rules,
        };
        let unchecked = if settings.exclude_sensitive_by_default {
            vec![title.clone()]
        } else {
            Vec::new()
        };
        (vec![entry], unchecked)
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(PreparedTextIngest::Ready(NewItemInput {
        kind: ItemKind::Text,
        title,
        mime: "text/plain".to_string(),
        raw_bytes,
        file_count: 1,
        media_count: 0,
        estimated_tokens,
        preview_text: preview,
        thumb_png: None,
        manifest,
        unchecked_paths,
    }))
}

pub fn ingest_text(
    db: &mut RelayDb,
    reassembler: &mut ArchiveReassembler,
    raw_text: String,
    settings: &RelaySettings,
) -> Result<TextIngestOutcome, String> {
    match prepare_text_ingest(reassembler, raw_text, settings)? {
        PreparedTextIngest::Ready(input) => {
            let item = commit_prepared_item(db, input, settings)?;
            Ok(TextIngestOutcome::Stored(Box::new(item)))
        }
        PreparedTextIngest::PartialPart {
            name,
            received,
            total,
        } => Ok(TextIngestOutcome::PartialPart {
            name,
            received,
            total,
        }),
    }
}

pub fn prepare_clipboard_image_ingest(
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    settings: &RelaySettings,
) -> Result<NewItemInput, String> {
    let png_bytes = encode_rgba_to_png(width, height, rgba)?;
    let max_bytes = settings.max_archive_mb.max(1) * 1024 * 1024;
    if png_bytes.len() > max_bytes {
        return Err(format!(
            "图片体积 {} 超过上限 {} MB，可在设置中调大上限",
            format_bytes(png_bytes.len()),
            settings.max_archive_mb.max(1)
        ));
    }
    let thumb = make_thumbnail_png(&png_bytes, 96);
    let title = format!("screenshot_{}.png", Local::now().format("%H%M%S"));
    let entry = ArchiveEntryMeta {
        path: title.clone(),
        size: png_bytes.len(),
        is_binary: true,
        is_media: true,
        is_sensitive: false,
        mime: "image/png".to_string(),
        language: "plaintext".to_string(),
        estimated_tokens: 0,
        secret_match_count: 0,
        secret_rules: Vec::new(),
    };
    Ok(NewItemInput {
        kind: ItemKind::Image,
        title,
        mime: "image/png".to_string(),
        raw_bytes: png_bytes,
        file_count: 1,
        media_count: 1,
        estimated_tokens: 0,
        preview_text: format!("{width} × {height} PNG 截图"),
        thumb_png: thumb,
        manifest: vec![entry],
        unchecked_paths: Vec::new(),
    })
}

pub fn ingest_clipboard_image(
    db: &mut RelayDb,
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    settings: &RelaySettings,
) -> Result<RelayItemMeta, String> {
    let input = prepare_clipboard_image_ingest(width, height, rgba, settings)?;
    commit_prepared_item(db, input, settings)
}

fn infer_code_bundle_title(manifest: &[ArchiveEntryMeta]) -> String {
    if manifest.len() == 1 {
        let base = manifest[0].path.rsplit('/').next().unwrap_or("code");
        return format!("{base}.zip");
    }
    let roots: HashSet<&str> = manifest
        .iter()
        .filter_map(|m| m.path.split('/').next())
        .filter(|s| !s.is_empty())
        .collect();
    if roots.len() == 1 {
        if let Some(root) = roots.into_iter().next() {
            return format!("{root}.zip");
        }
    }
    format!("code_{}.zip", Local::now().format("%H%M%S"))
}

#[derive(Debug, Clone)]
pub struct RawExportPayload {
    pub archive_name: String,
    pub raw_bytes: Vec<u8>,
    pub is_plain_text: bool,
    pub file_count: usize,
    pub media_count: usize,
}

pub struct OutboundRelayPayload {
    pub archive_name: String,
    pub parts: Vec<String>,
    pub raw_zip_bytes: Option<Vec<u8>>,
    pub is_plain_text: bool,
    pub file_count: usize,
    pub media_count: usize,
}

fn ensure_zip_name(title: &str) -> String {
    let stripped = strip_zip_suffix(title);
    let base = if stripped.is_empty() { "archive" } else { stripped };
    format!("{base}.zip")
}

fn strip_zip_suffix(title: &str) -> &str {
    let trimmed = title.trim();
    if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".zip") {
        &trimmed[..trimmed.len() - 4]
    } else {
        trimmed
    }
}

pub struct LoadedRelayItem {
    pub meta: RelayItemMeta,
    pub raw_bytes: Vec<u8>,
}

/// Return the paths in `unchecked_paths` that were excluded only because of content secrets
/// (and are not path-sensitive), so callers can selectively re-check them on one-click redaction
/// without disturbing any user-manually-unchecked normal files.
pub fn collect_redaction_auto_recheck_paths(
    kind: ItemKind,
    manifest: &[ArchiveEntryMeta],
    unchecked_paths: &[String],
) -> Vec<String> {
    if unchecked_paths.is_empty() {
        return Vec::new();
    }
    let unchecked_set: HashSet<&str> = unchecked_paths.iter().map(String::as_str).collect();
    match kind {
        ItemKind::Text => {
            if manifest.is_empty() {
                unchecked_paths.to_vec()
            } else {
                manifest
                    .iter()
                    .filter(|m| m.secret_match_count > 0 && unchecked_set.contains(m.path.as_str()))
                    .map(|m| m.path.clone())
                    .collect()
            }
        }
        ItemKind::Archive | ItemKind::Code => manifest
            .iter()
            .filter(|m| {
                m.secret_match_count > 0
                    && !is_sensitive_path(&m.path)
                    && unchecked_set.contains(m.path.as_str())
            })
            .map(|m| m.path.clone())
            .collect(),
        ItemKind::Image | ItemKind::File => Vec::new(),
    }
}

/// Update an item's in-memory manifest to reflect export-time redaction
/// without decompressing/re-compressing the underlying ZIP archive or clobbering user manual unchecks.
pub fn apply_redacted_manifest_view(kind: ItemKind, manifest: &mut [ArchiveEntryMeta]) {
    match kind {
        ItemKind::Text => {
            for entry in manifest.iter_mut() {
                entry.secret_match_count = 0;
                entry.secret_rules.clear();
                entry.is_sensitive = false;
            }
        }
        ItemKind::Archive | ItemKind::Code => {
            for entry in manifest.iter_mut() {
                if entry.secret_match_count > 0 {
                    entry.secret_match_count = 0;
                    entry.secret_rules.clear();
                    entry.is_sensitive = is_sensitive_path(&entry.path);
                }
            }
        }
        ItemKind::Image | ItemKind::File => {}
    }
}

pub fn is_plain_text_excluded(meta: &RelayItemMeta) -> bool {
    if meta.kind != ItemKind::Text || meta.unchecked_paths.is_empty() {
        return false;
    }
    if meta.manifest.is_empty() {
        return true;
    }
    let unchecked: HashSet<&str> = meta.unchecked_paths.iter().map(String::as_str).collect();
    meta.manifest
        .iter()
        .all(|m| unchecked.contains(m.path.as_str()))
}

/// Produce an in-memory redacted copy of a loaded relay item (without modifying any files on disk).
/// Uses single-pass streaming ZIP rewriting (`raw_copy_file_rename` for non-secret entries) so
/// large archives (>128 MiB uncompressed) never hit the extraction ceiling or spike memory.
/// Preserves `item.meta.unchecked_paths` (never overrides user manual unchecks).
pub fn redact_loaded_item(item: &LoadedRelayItem) -> Result<(LoadedRelayItem, usize), String> {
    redact_loaded_item_with_options(item, false, None)
}

/// Cancellable variant of [`redact_loaded_item`] with explicit control over whether content-secret
/// entries currently in `unchecked_paths` should be auto-rechecked (used for one-shot Native Host
/// `exportItems { redactSecrets: true }` without GUI overrides; GUI paths pass `false`).
pub fn redact_loaded_item_with_options(
    item: &LoadedRelayItem,
    recheck_content_secret_entries: bool,
    cancel: Option<&AtomicBool>,
) -> Result<(LoadedRelayItem, usize), String> {
    match item.meta.kind {
        ItemKind::Text => {
            let text = String::from_utf8_lossy(&item.raw_bytes);
            let res = redact_secrets_in_text(&text);
            let mut next_meta = item.meta.clone();
            let redacted_bytes = res.redacted_text.into_bytes();
            next_meta.raw_size = redacted_bytes.len();
            next_meta.estimated_tokens =
                estimate_tokens(std::str::from_utf8(&redacted_bytes).unwrap_or_default());
            for entry in &mut next_meta.manifest {
                entry.size = redacted_bytes.len();
                entry.estimated_tokens = next_meta.estimated_tokens;
                entry.secret_match_count = 0;
                entry.secret_rules.clear();
                entry.is_sensitive = false;
            }
            if recheck_content_secret_entries {
                next_meta.unchecked_paths.clear();
            }
            Ok((
                LoadedRelayItem {
                    meta: next_meta,
                    raw_bytes: redacted_bytes,
                },
                res.match_count,
            ))
        }
        ItemKind::Archive | ItemKind::Code => {
            let mut effective_unchecked: Vec<String> = item.meta.unchecked_paths.clone();
            if recheck_content_secret_entries {
                let to_recheck: HashSet<String> = collect_redaction_auto_recheck_paths(
                    item.meta.kind,
                    &item.meta.manifest,
                    &effective_unchecked,
                )
                .into_iter()
                .collect();
                if !to_recheck.is_empty() {
                    effective_unchecked.retain(|p| !to_recheck.contains(p));
                }
            }

            let skip_paths: HashSet<&str> =
                effective_unchecked.iter().map(String::as_str).collect();
            let secret_paths: HashSet<&str> = item
                .meta
                .manifest
                .iter()
                .filter(|m| {
                    m.secret_match_count > 0
                        && !m.is_binary
                        && !skip_paths.contains(m.path.as_str())
                })
                .map(|m| m.path.as_str())
                .collect();

            let (new_zip, updated_stats, total_redacted) = redact_zip_streaming_with_cancel(
                &item.raw_bytes,
                &secret_paths,
                &skip_paths,
                cancel,
            )?;

            let mut next_meta = item.meta.clone();
            next_meta.raw_size = new_zip.len();
            // Since unchecked entries were already stripped in this single streaming pass,
            // keep only surviving manifest entries and clear unchecked_paths so downstream
            // export/save avoids a second ZIP copy pass.
            let mut next_manifest: Vec<ArchiveEntryMeta> = Vec::with_capacity(item.meta.manifest.len());
            for mut entry in item.meta.manifest.clone() {
                if skip_paths.contains(entry.path.as_str()) {
                    continue;
                }
                if let Some(&(new_size, new_tokens, _)) = updated_stats.get(&entry.path) {
                    entry.size = new_size;
                    entry.estimated_tokens = new_tokens;
                    entry.secret_match_count = 0;
                    entry.secret_rules.clear();
                    entry.is_sensitive = is_sensitive_path(&entry.path);
                }
                next_manifest.push(entry);
            }
            next_meta.file_count = next_manifest.len();
            next_meta.media_count = next_manifest.iter().filter(|m| m.is_media).count();
            next_meta.estimated_tokens = sum_manifest_tokens(&next_manifest);
            next_meta.manifest = next_manifest;
            next_meta.unchecked_paths.clear();

            Ok((
                LoadedRelayItem {
                    meta: next_meta,
                    raw_bytes: new_zip,
                },
                total_redacted,
            ))
        }
        ItemKind::Image | ItemKind::File => Ok((
            LoadedRelayItem {
                meta: item.meta.clone(),
                raw_bytes: item.raw_bytes.clone(),
            },
            0,
        )),
    }
}

/// Build the raw outbound payload (UTF-8 text bytes for single plain text, or raw ZIP bytes)
/// from already-loaded item metadata and raw bytes without Base64/CR-ARCHIVE-V1 envelope encoding.
/// Runs completely off the database lock.
pub fn build_raw_export_from_loaded(
    items: Vec<LoadedRelayItem>,
    max_archive_mb: usize,
) -> Result<RawExportPayload, String> {
    build_raw_export_from_loaded_with_cancel(items, max_archive_mb, None)
}

/// Cancellable variant of [`build_raw_export_from_loaded`] that checks `cancel` before and during
/// archive filtering, extraction, and ZIP repacking so host shutdown never stalls on large archives.
pub fn build_raw_export_from_loaded_with_cancel(
    mut items: Vec<LoadedRelayItem>,
    max_archive_mb: usize,
    cancel: Option<&AtomicBool>,
) -> Result<RawExportPayload, String> {
    let is_cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::Acquire));
    if is_cancelled() {
        return Err("export cancelled".to_string());
    }
    if items.is_empty() {
        return Err("请先选中或勾选至少 1 条记录".to_string());
    }

    // Fast path: single plain text item
    if items.len() == 1 && items[0].meta.kind == ItemKind::Text {
        let single = items.remove(0);
        if is_plain_text_excluded(&single.meta) {
            return Err(
                "当前纯文本包含敏感密钥且已被默认排除，请先点击「一键脱敏」或「允许原样导出」后再导出"
                    .to_string(),
            );
        }
        let text = String::from_utf8_lossy(&single.raw_bytes).into_owned();
        return Ok(RawExportPayload {
            archive_name: single.meta.title,
            raw_bytes: text.into_bytes(),
            is_plain_text: true,
            file_count: 1,
            media_count: 0,
        });
    }

    // Fast path: single Archive/Code item with NO unchecked files -> reuse existing ZIP bytes directly (zero re-compression!)
    if items.len() == 1 && matches!(items[0].meta.kind, ItemKind::Archive | ItemKind::Code) {
        let single = items.remove(0);
        let archive_name = ensure_zip_name(&single.meta.title);
        let raw_zip = single.raw_bytes;
        if single.meta.unchecked_paths.is_empty() {
            return Ok(RawExportPayload {
                archive_name,
                raw_bytes: raw_zip,
                is_plain_text: false,
                file_count: single.meta.file_count,
                media_count: single.meta.media_count,
            });
        }

        // Zero-decompression raw stream copy for partially checked single archives
        let unchecked: HashSet<&str> = single
            .meta
            .unchecked_paths
            .iter()
            .map(String::as_str)
            .collect();
        let (filtered_zip, kept_files, kept_media) =
            filter_zip_raw_copy_with_cancel(&raw_zip, &unchecked, &single.meta.manifest, cancel)?;
        return Ok(RawExportPayload {
            archive_name,
            raw_bytes: filtered_zip,
            is_plain_text: false,
            file_count: kept_files,
            media_count: kept_media,
        });
    }

    // Combine / filter entries across 1..N items into one unified ZIP preserving all directory hierarchies!
    // Uses single-pass streaming raw ZIP copy for archives so large archives (>128 MiB uncompressed)
    // never decompress, re-compress, or re-scan secrets during combo export.
    let item_count = items.len();
    let single_title = if item_count == 1 {
        Some(items[0].meta.title.clone())
    } else {
        None
    };
    let estimated_cap: usize = items
        .iter()
        .map(|it| it.raw_bytes.len())
        .fold(0usize, usize::saturating_add)
        .min(16 * 1024 * 1024);
    let mut buf = Cursor::new(Vec::with_capacity(estimated_cap));
    let mut used_paths: HashSet<String> = HashSet::new();
    let mut file_count = 0usize;
    let mut media_count = 0usize;

    {
        let mut writer = ZipWriter::new(&mut buf);
        for loaded in items {
            if is_cancelled() {
                return Err("export cancelled".to_string());
            }
            let item = loaded.meta;
            let raw = loaded.raw_bytes;
            let unchecked: HashSet<&str> =
                item.unchecked_paths.iter().map(String::as_str).collect();

            match item.kind {
                ItemKind::Archive | ItemKind::Code => {
                    let (kept_files, kept_media) = append_zip_raw_copy_with_cancel(
                        &mut writer,
                        &raw,
                        &unchecked,
                        &item.manifest,
                        |clean| make_unique_path(clean, &mut used_paths),
                        cancel,
                    )?;
                    file_count += kept_files;
                    media_count += kept_media;
                }
                ItemKind::Image | ItemKind::File => {
                    let target_rel = if item_count > 1 {
                        format!("attachments/{}", normalize_rel_path(&item.title))
                    } else {
                        normalize_rel_path(&item.title)
                    };
                    let unique = make_unique_path(&target_rel, &mut used_paths);
                    if unique.is_empty() {
                        continue;
                    }
                    let is_media = append_raw_entry_to_zip(&mut writer, &unique, &raw)?;
                    file_count += 1;
                    if is_media {
                        media_count += 1;
                    }
                }
                ItemKind::Text => {
                    if is_plain_text_excluded(&item) {
                        return Err(format!(
                            "纯文本「{}」包含敏感密钥且已被默认排除，请先点击「一键脱敏」/「批量脱敏」、在单条视图点击「允许原样导出」，或取消勾选该条目后再导出",
                            item.title
                        ));
                    }
                    let base_name = format!(
                        "notes/{}.txt",
                        sanitize_simple_name(&item.title, "note")
                    );
                    let unique = make_unique_path(&base_name, &mut used_paths);
                    let is_media = append_raw_entry_to_zip(&mut writer, &unique, &raw)?;
                    file_count += 1;
                    if is_media {
                        media_count += 1;
                    }
                }
            }
        }

        if is_cancelled() {
            return Err("export cancelled".to_string());
        }
        if file_count == 0 {
            return Err("当前没有勾选任何可导出的文件".to_string());
        }

        writer
            .finish()
            .map_err(|e| format!("zip finish failed: {e}"))?;
    }

    let zip_bytes = buf.into_inner();
    let max_export_bytes = max_archive_mb.max(1) * 1024 * 1024;
    if item_count > 1 && zip_bytes.len() > max_export_bytes {
        return Err(format!(
            "组合打包后体积 {} 超过上限 {}，请减少勾选条目或调大单归档上限",
            format_bytes(zip_bytes.len()),
            format_bytes(max_export_bytes)
        ));
    }
    let archive_name = if let Some(title) = single_title {
        ensure_zip_name(&title)
    } else {
        format!("combo_{}.zip", Local::now().format("%H%M%S"))
    };

    Ok(RawExportPayload {
        archive_name,
        raw_bytes: zip_bytes,
        is_plain_text: false,
        file_count,
        media_count,
    })
}

/// Build the outbound plain-text clipboard payload from already-loaded item metadata and raw bytes.
/// Runs completely off the database lock.
pub fn build_outbound_payload_from_loaded(
    items: Vec<LoadedRelayItem>,
    chunk_size_bytes: usize,
    max_archive_mb: usize,
) -> Result<OutboundRelayPayload, String> {
    let raw = build_raw_export_from_loaded(items, max_archive_mb)?;
    if raw.is_plain_text {
        let text = String::from_utf8(raw.raw_bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
        return Ok(OutboundRelayPayload {
            archive_name: raw.archive_name,
            parts: vec![text],
            raw_zip_bytes: None,
            is_plain_text: true,
            file_count: raw.file_count,
            media_count: raw.media_count,
        });
    }

    let parts = encode_archive_parts(
        &raw.raw_bytes,
        &raw.archive_name,
        Some(raw.file_count),
        Some(raw.media_count),
        chunk_size_bytes,
    );

    Ok(OutboundRelayPayload {
        archive_name: raw.archive_name,
        parts,
        raw_zip_bytes: Some(raw.raw_bytes),
        is_plain_text: false,
        file_count: raw.file_count,
        media_count: raw.media_count,
    })
}

/// Build the outbound plain-text clipboard payload for 1 item OR a multi-item combo.
/// - Single plain text item -> raw text directly (zero overhead!)
/// - Single archive/code/image/file OR multiple checked items -> lossless ZIP wrapped in CR-ARCHIVE-V1 (auto-split into parts if > chunk_size_bytes)
pub fn build_outbound_payload(
    db: &RelayDb,
    items: &[RelayItemMeta],
    chunk_size_bytes: usize,
) -> Result<OutboundRelayPayload, String> {
    if items.is_empty() {
        return Err("请先选中或勾选至少 1 条记录".to_string());
    }
    let max_archive_mb = db.load_settings().max_archive_mb;
    let mut loaded = Vec::with_capacity(items.len());
    for item in items {
        let raw_bytes = db.get_item_bytes(&item.id)?;
        loaded.push(LoadedRelayItem {
            meta: item.clone(),
            raw_bytes,
        });
    }
    build_outbound_payload_from_loaded(loaded, chunk_size_bytes, max_archive_mb)
}

fn make_unique_path(path: &str, used: &mut HashSet<String>) -> String {
    let clean = normalize_rel_path(path);
    if used.insert(clean.clone()) {
        return clean;
    }
    let (dir, file) = match clean.rsplit_once('/') {
        Some((d, f)) => (Some(d), f),
        None => (None, clean.as_str()),
    };
    let (stem, ext) = match file.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (file, None),
    };
    for idx in 2..=9999 {
        let candidate_file = match ext {
            Some(e) => format!("{stem}_{idx}.{e}"),
            None => format!("{stem}_{idx}"),
        };
        let candidate = match dir {
            Some(d) => format!("{d}/{candidate_file}"),
            None => candidate_file,
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    clean
}

fn sanitize_simple_name(raw: &str, fallback: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c > '\u{7f}' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let trimmed = s.trim_matches('_');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn save_item_bytes_to_disk(
    item: &RelayItemMeta,
    raw_bytes: Vec<u8>,
    target: &Path,
) -> Result<usize, String> {
    if is_plain_text_excluded(item) {
        return Err(
            "当前纯文本包含敏感密钥且已被默认排除，请先点击「一键脱敏」或「允许原样导出」后再保存"
                .to_string(),
        );
    }
    let bytes = if matches!(item.kind, ItemKind::Archive | ItemKind::Code)
        && !item.unchecked_paths.is_empty()
    {
        let unchecked: HashSet<&str> = item.unchecked_paths.iter().map(String::as_str).collect();
        let (filtered, _, _) = filter_zip_raw_copy(&raw_bytes, &unchecked, &item.manifest)?;
        filtered
    } else {
        raw_bytes
    };
    std::fs::write(target, &bytes).map_err(|e| format!("保存文件失败: {e}"))?;
    Ok(bytes.len())
}

pub fn save_item_to_disk(db: &RelayDb, item: &RelayItemMeta, target: &Path) -> Result<usize, String> {
    let raw = db.get_item_bytes(&item.id)?;
    save_item_bytes_to_disk(item, raw, target)
}

pub struct EntryPreviewData {
    pub bytes: Vec<u8>,
    pub is_image: bool,
    pub is_binary: bool,
    pub truncated: bool,
    pub lang: String,
    pub mime: String,
}

pub const MAX_TEXT_PREVIEW_BYTES: usize = 80_000;

impl IndexedZipArchive {
    /// Extract a preview directly from the pre-indexed archive using `O(1)` path lookup.
    /// Reads at most `MAX_TEXT_PREVIEW_BYTES + 64` bytes for non-image entries and up to
    /// `DEFAULT_MAX_EXTRACT_BYTES` for image entries, preserving exact functional equivalence
    /// with `load_entry_preview_from_bytes`.
    pub fn extract_preview(
        &mut self,
        kind: ItemKind,
        entry_path: &str,
    ) -> Result<EntryPreviewData, String> {
        let is_img = kind == ItemKind::Image || is_image_path(entry_path);
        let lang = infer_language(entry_path);
        let mime = infer_mime(entry_path).to_string();

        if is_img {
            let bytes = self.extract_entry(entry_path)?;
            return Ok(EntryPreviewData {
                bytes,
                is_image: true,
                is_binary: true,
                truncated: false,
                lang,
                mime,
            });
        }
        // Stream only up to MAX_TEXT_PREVIEW_BYTES + 64 so giant log/binary entries open instantly
        let (bytes, truncated) =
            self.extract_entry_limited(entry_path, MAX_TEXT_PREVIEW_BYTES + 64)?;
        let is_bin = detect_binary(entry_path, &bytes);
        Ok(EntryPreviewData {
            bytes,
            is_image: false,
            is_binary: is_bin,
            truncated,
            lang,
            mime,
        })
    }
}

pub fn load_non_archive_preview_from_bytes(
    kind: ItemKind,
    raw_bytes: Vec<u8>,
    entry_path: &str,
) -> EntryPreviewData {
    let is_img = kind == ItemKind::Image || is_image_path(entry_path);
    let lang = infer_language(entry_path);
    let mime = infer_mime(entry_path).to_string();
    let is_bin = !is_img && kind != ItemKind::Text && detect_binary(entry_path, &raw_bytes);
    EntryPreviewData {
        bytes: raw_bytes,
        is_image: is_img,
        is_binary: is_bin,
        truncated: false,
        lang,
        mime,
    }
}

pub fn load_entry_preview_from_bytes(
    item: &RelayItemMeta,
    raw_bytes: Vec<u8>,
    entry_path: &str,
) -> Result<EntryPreviewData, String> {
    let is_img = item.kind == ItemKind::Image || is_image_path(entry_path);
    let lang = infer_language(entry_path);
    let mime = infer_mime(entry_path).to_string();

    if matches!(item.kind, ItemKind::Archive | ItemKind::Code) {
        if is_img {
            let bytes = extract_zip_entry(&raw_bytes, entry_path)?;
            return Ok(EntryPreviewData {
                bytes,
                is_image: true,
                is_binary: true,
                truncated: false,
                lang,
                mime,
            });
        }
        // Stream only up to MAX_TEXT_PREVIEW_BYTES + 64 so giant log/binary entries open instantly
        let (bytes, truncated) =
            extract_zip_entry_limited(&raw_bytes, entry_path, MAX_TEXT_PREVIEW_BYTES + 64)?;
        let is_bin = detect_binary(entry_path, &bytes);
        return Ok(EntryPreviewData {
            bytes,
            is_image: false,
            is_binary: is_bin,
            truncated,
            lang,
            mime,
        });
    }

    let is_bin = !is_img && item.kind != ItemKind::Text && detect_binary(entry_path, &raw_bytes);
    Ok(EntryPreviewData {
        bytes: raw_bytes,
        is_image: is_img,
        is_binary: is_bin,
        truncated: false,
        lang,
        mime,
    })
}

pub fn load_entry_preview(
    db: &RelayDb,
    item: &RelayItemMeta,
    entry_path: &str,
) -> Result<EntryPreviewData, String> {
    let raw = db.get_item_bytes(&item.id)?;
    load_entry_preview_from_bytes(item, raw, entry_path)
}
