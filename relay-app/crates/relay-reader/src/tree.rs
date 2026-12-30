use relay_core::protocol::ArchiveEntryMeta;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    All,
    Mixed,
    None,
}

#[derive(Debug, Clone)]
pub enum FlatTreeRowKind {
    Dir {
        full_path: String,
        collapsed: bool,
        checked_count: usize,
        total_count: usize,
        check_state: CheckState,
    },
    File {
        full_path: String,
        size: usize,
        checked: bool,
        is_binary: bool,
        is_media: bool,
        is_sensitive: bool,
    },
}

#[derive(Debug, Clone)]
pub struct FlatTreeRow {
    pub name: String,
    pub depth: usize,
    pub kind: FlatTreeRowKind,
}

struct DirNode<'a> {
    full_path: String,
    dirs: BTreeMap<String, DirNode<'a>>,
    files: Vec<(String, &'a ArchiveEntryMeta)>,
    checked_count: usize,
    total_count: usize,
}

impl<'a> DirNode<'a> {
    fn compute_counts(&mut self, unchecked: &HashSet<&str>) -> (usize, usize) {
        let mut checked = 0usize;
        let mut total = 0usize;
        for child in self.dirs.values_mut() {
            let (c, t) = child.compute_counts(unchecked);
            checked += c;
            total += t;
        }
        for (_, meta) in &self.files {
            total += 1;
            if !unchecked.contains(meta.path.as_str()) {
                checked += 1;
            }
        }
        self.checked_count = checked;
        self.total_count = total;
        (checked, total)
    }

    fn flatten(
        &self,
        depth: usize,
        unchecked: &HashSet<&str>,
        collapsed_dirs: &HashSet<String>,
        out: &mut Vec<FlatTreeRow>,
    ) {
        for (name, child) in &self.dirs {
            let collapsed = collapsed_dirs.contains(&child.full_path);
            let check_state = if child.checked_count == 0 {
                CheckState::None
            } else if child.checked_count == child.total_count {
                CheckState::All
            } else {
                CheckState::Mixed
            };
            out.push(FlatTreeRow {
                name: name.clone(),
                depth,
                kind: FlatTreeRowKind::Dir {
                    full_path: child.full_path.clone(),
                    collapsed,
                    checked_count: child.checked_count,
                    total_count: child.total_count,
                    check_state,
                },
            });
            if !collapsed {
                child.flatten(depth + 1, unchecked, collapsed_dirs, out);
            }
        }
        let mut sorted_files = self.files.clone();
        sorted_files.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, meta) in sorted_files {
            out.push(FlatTreeRow {
                name,
                depth,
                kind: FlatTreeRowKind::File {
                    full_path: meta.path.clone(),
                    size: meta.size,
                    checked: !unchecked.contains(meta.path.as_str()),
                    is_binary: meta.is_binary,
                    is_media: meta.is_media,
                    is_sensitive: meta.is_sensitive,
                },
            });
        }
    }
}

pub fn build_flat_tree_rows(
    manifest: &[ArchiveEntryMeta],
    unchecked_paths: &[String],
    collapsed_dirs: &HashSet<String>,
    filter: &str,
) -> Vec<FlatTreeRow> {
    let tf = filter.trim().to_lowercase();
    let unchecked: HashSet<&str> = unchecked_paths.iter().map(String::as_str).collect();
    let mut root = DirNode {
        full_path: String::new(),
        dirs: BTreeMap::new(),
        files: Vec::new(),
        checked_count: 0,
        total_count: 0,
    };

    for m in manifest {
        if !tf.is_empty() && !m.path.to_lowercase().contains(&tf) {
            continue;
        }
        let parts: Vec<&str> = m.path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut cursor = &mut root;
        let mut accum = String::new();
        for &seg in &parts[..parts.len() - 1] {
            if !accum.is_empty() {
                accum.push('/');
            }
            accum.push_str(seg);
            let full = accum.clone();
            cursor = cursor
                .dirs
                .entry(seg.to_string())
                .or_insert_with(|| DirNode {
                    full_path: full,
                    dirs: BTreeMap::new(),
                    files: Vec::new(),
                    checked_count: 0,
                    total_count: 0,
                });
        }
        cursor
            .files
            .push((parts[parts.len() - 1].to_string(), m));
    }

    root.compute_counts(&unchecked);
    let mut rows = Vec::new();
    root.flatten(0, &unchecked, collapsed_dirs, &mut rows);
    rows
}

pub fn toggle_dir_unchecked(
    manifest: &[ArchiveEntryMeta],
    current: &[String],
    dir_path: &str,
    check_all: bool,
    filter: &str,
) -> Vec<String> {
    let prefix = format!("{dir_path}/");
    let tf = filter.trim().to_lowercase();
    let mut set: HashSet<String> = current.iter().cloned().collect();
    for m in manifest {
        if m.path.starts_with(&prefix) && (tf.is_empty() || m.path.to_lowercase().contains(&tf)) {
            if check_all {
                set.remove(&m.path);
            } else {
                set.insert(m.path.clone());
            }
        }
    }
    let mut out: Vec<String> = set.into_iter().collect();
    out.sort();
    out
}
