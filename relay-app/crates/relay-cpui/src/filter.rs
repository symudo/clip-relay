use relay_core::storage::{ItemKind, RelayItemSummary};

/// 6 项快捷筛选分类
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FilterKind {
    All,
    Archive,
    Image,
    File,
    Text,
    Pinned,
}

impl FilterKind {
    pub(crate) const ALL: [Self; 6] = [
        Self::All,
        Self::Archive,
        Self::Image,
        Self::File,
        Self::Text,
        Self::Pinned,
    ];

    pub(crate) fn from_str(s: &str) -> Self {
        match s {
            "archive" => Self::Archive,
            "image" => Self::Image,
            "file" => Self::File,
            "text" => Self::Text,
            "pinned" => Self::Pinned,
            _ => Self::All,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Archive => "archive",
            Self::Image => "image",
            Self::File => "file",
            Self::Text => "text",
            Self::Pinned => "pinned",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Archive => "归档",
            Self::Image => "图片",
            Self::File => "文件",
            Self::Text => "文本",
            Self::Pinned => "置顶",
        }
    }

    pub(crate) fn matches(self, item: &RelayItemSummary) -> bool {
        match self {
            Self::All => true,
            Self::Archive => matches!(item.kind, ItemKind::Archive | ItemKind::Code),
            Self::Image => item.kind == ItemKind::Image,
            Self::File => item.kind == ItemKind::File,
            Self::Text => item.kind == ItemKind::Text,
            Self::Pinned => item.pinned,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListNavStep {
    Up,
    Down,
    Home,
    End,
}
