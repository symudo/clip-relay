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

#[derive(Default)]
struct DirNode<'a> {
    full_path: String,
    dirs: BTreeMap<String, DirNode<'a>>,
    files: Vec<(String, &'a ArchiveEntryMeta)>,
    checked_count: usize,
    total_count: usize,
}

impl<'a> DirNode<'a> {
    /// Single bottom-up O(N) pass to compute checked/total counts for every directory.
    fn compute_counts(&mut self, unchecked: &HashSet<&str>) -> (usize, usize) {
        let mut checked = 0usize;
        let mut total = 0usize;
        for (_, meta) in &self.files {
            total += 1;
            if !unchecked.contains(meta.path.as_str()) {
                checked += 1;
            }
        }
        for sub in self.dirs.values_mut() {
            let (sc, st) = sub.compute_counts(unchecked);
            checked += sc;
            total += st;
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
        for (dir_name, dir_node) in &self.dirs {
            let checked_count = dir_node.checked_count;
            let total_count = dir_node.total_count;
            let check_state = if checked_count == 0 {
                CheckState::None
            } else if checked_count == total_count {
                CheckState::All
            } else {
                CheckState::Mixed
            };
            let collapsed = collapsed_dirs.contains(&dir_node.full_path);
            out.push(FlatTreeRow {
                name: dir_name.clone(),
                depth,
                kind: FlatTreeRowKind::Dir {
                    full_path: dir_node.full_path.clone(),
                    collapsed,
                    checked_count,
                    total_count,
                    check_state,
                },
            });
            if !collapsed {
                dir_node.flatten(depth + 1, unchecked, collapsed_dirs, out);
            }
        }

        let mut sorted_files = self.files.clone();
        sorted_files.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        for (file_name, meta) in sorted_files {
            out.push(FlatTreeRow {
                name: file_name,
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

/// 将归档内的扁平路径列表构造成支持筛选、折叠和三态复选框的扁平可见行列表，
/// 直接喂给 `cpui::Ui::list` 做 O(可见行数) 虚拟滚动渲染。
pub fn build_flat_tree_rows(
    manifest: &[ArchiveEntryMeta],
    unchecked_paths: &[String],
    collapsed_dirs: &HashSet<String>,
    filter: &str,
) -> Vec<FlatTreeRow> {
    let tf = filter.trim().to_lowercase();
    let unchecked: HashSet<&str> = unchecked_paths.iter().map(String::as_str).collect();
    let mut root = DirNode::default();

    for entry in manifest {
        if !tf.is_empty() && !entry.path.to_lowercase().contains(&tf) {
            continue;
        }
        let parts: Vec<&str> = entry.path.split('/').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut cur = &mut root;
        for &seg in &parts[..parts.len() - 1] {
            let next_path = if cur.full_path.is_empty() {
                seg.to_string()
            } else {
                format!("{}/{seg}", cur.full_path)
            };
            cur = cur
                .dirs
                .entry(seg.to_string())
                .or_insert_with(|| DirNode {
                    full_path: next_path,
                    dirs: BTreeMap::new(),
                    files: Vec::new(),
                    checked_count: 0,
                    total_count: 0,
                });
        }
        let file_name = parts.last().copied().unwrap_or(entry.path.as_str()).to_string();
        cur.files.push((file_name, entry));
    }

    root.compute_counts(&unchecked);
    let mut out = Vec::new();
    root.flatten(0, &unchecked, collapsed_dirs, &mut out);
    out
}

pub fn collect_all_dir_paths(manifest: &[ArchiveEntryMeta]) -> HashSet<String> {
    let mut dirs = HashSet::new();
    for entry in manifest {
        let parts: Vec<&str> = entry.path.split('/').filter(|s| !s.is_empty()).collect();
        for i in 1..parts.len() {
            dirs.insert(parts[..i].join("/"));
        }
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(path: &str, sensitive: bool) -> ArchiveEntryMeta {
        ArchiveEntryMeta {
            path: path.to_string(),
            size: 120,
            is_binary: false,
            is_media: false,
            is_sensitive: sensitive,
            mime: "text/plain".to_string(),
            language: "ts".to_string(),
        }
    }

    #[test]
    fn computes_tri_state_dir_checks_collapse_and_filter() {
        let manifest = vec![
            meta("src/a.ts", false),
            meta("src/b.ts", false),
            meta("src/.env", true),
            meta("README.md", false),
        ];
        let unchecked = vec!["src/.env".to_string()];
        let mut collapsed = HashSet::new();

        let rows = build_flat_tree_rows(&manifest, &unchecked, &collapsed, "");
        assert_eq!(rows.len(), 5); // src/ + 3 files + README.md
        match &rows[0].kind {
            FlatTreeRowKind::Dir {
                full_path,
                checked_count,
                total_count,
                check_state,
                ..
            } => {
                assert_eq!(full_path, "src");
                assert_eq!((*checked_count, *total_count), (2, 3));
                assert_eq!(*check_state, CheckState::Mixed);
            }
            _ => panic!("expected dir first"),
        }

        // Collapse src -> hides children
        collapsed.insert("src".to_string());
        let rows_collapsed = build_flat_tree_rows(&manifest, &unchecked, &collapsed, "");
        assert_eq!(rows_collapsed.len(), 2);

        // Filter "a.ts" -> only src/ + a.ts when expanded
        collapsed.clear();
        let rows_filtered = build_flat_tree_rows(&manifest, &unchecked, &collapsed, "a.ts");
        assert_eq!(rows_filtered.len(), 2);
        assert_eq!(rows_filtered[1].name, "a.ts");
    }
}
