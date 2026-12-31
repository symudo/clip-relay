#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Normal,
    Comment,
    String,
    Keyword,
    TypeName,
    Number,
}

fn supports_hash_comment(lang: &str) -> bool {
    matches!(
        lang.to_ascii_lowercase().as_str(),
        "python"
            | "py"
            | "bash"
            | "sh"
            | "shell"
            | "zsh"
            | "yaml"
            | "yml"
            | "toml"
            | "ruby"
            | "rb"
            | "perl"
            | "r"
            | "dockerfile"
            | "makefile"
            | "ini"
            | "powershell"
            | "ps1"
            | "conf"
            | "dotenv"
    )
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "async"
            | "await"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "default"
            | "defer"
            | "elif"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "fn"
            | "for"
            | "from"
            | "func"
            | "function"
            | "if"
            | "impl"
            | "import"
            | "in"
            | "interface"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "mut"
            | "new"
            | "nil"
            | "none"
            | "null"
            | "package"
            | "private"
            | "protected"
            | "pub"
            | "public"
            | "return"
            | "self"
            | "static"
            | "struct"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "trait"
            | "true"
            | "try"
            | "type"
            | "typeof"
            | "undefined"
            | "unsafe"
            | "use"
            | "val"
            | "var"
            | "void"
            | "where"
            | "while"
            | "yield"
    )
}

/// 零正则依赖的轻量单行词法切分器：
/// - 仅对 Python / Shell / YAML / TOML 等语言把 `#` 识别为行注释，不误伤 Rust `#[derive]` / C `#include` / CSS `#09090b`。
/// - 单行超长（如压缩单行 JS/JSON）自动降级纯文本，避免低配机掉帧；单引号区分 Rust 生命周期 `'a` 与英文撇号。
pub fn tokenize_code_line<'a>(line: &'a str, lang: &str) -> Vec<(&'a str, TokenKind)> {
    const MAX_HIGHLIGHT_LINE_BYTES: usize = 2000;
    let bytes = line.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return Vec::new();
    }
    if len > MAX_HIGHLIGHT_LINE_BYTES {
        return vec![(line, TokenKind::Normal)];
    }
    let hash_comment = supports_hash_comment(lang);
    let is_rust = matches!(lang.to_ascii_lowercase().as_str(), "rust" | "rs");
    let mut tokens: Vec<(&'a str, TokenKind)> = Vec::new();
    let mut i = 0usize;
    let mut normal_start = 0usize;

    let flush_normal = |out: &mut Vec<(&'a str, TokenKind)>, start: usize, end: usize| {
        if end > start {
            out.push((&line[start..end], TokenKind::Normal));
        }
    };

    while i < len {
        let b = bytes[i];

        // Line comments: `//` or language-gated `#`
        if (b == b'/' && i + 1 < len && bytes[i + 1] == b'/') || (hash_comment && b == b'#') {
            flush_normal(&mut tokens, normal_start, i);
            tokens.push((&line[i..], TokenKind::Comment));
            return tokens;
        }

        // Inline block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            flush_normal(&mut tokens, normal_start, i);
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < len {
                i += 2;
            } else {
                i = len;
            }
            tokens.push((&line[start..i], TokenKind::Comment));
            normal_start = i;
            continue;
        }

        // String / char literals: "...", '...', `...`
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            let start = i;
            let mut j = i + 1;
            let mut closed = false;
            while j < len {
                if bytes[j] == b'\\' && j + 1 < len {
                    j += 2;
                    continue;
                }
                if bytes[j] == quote {
                    j += 1;
                    closed = true;
                    break;
                }
                j += 1;
            }
            // For single quotes: require a matching closing quote on the same line, and in Rust
            // only match real char literals ('x', '\n', '\x7f', '\u{...}') so lifetimes ('a, 'static) stay normal.
            let accept = if quote == b'\'' {
                if !closed || j < start + 3 {
                    false
                } else if is_rust {
                    let inner = &line[start + 1..j - 1];
                    inner.chars().count() == 1
                        || (inner.starts_with('\\') && inner.len() <= 10 && !inner.contains(' '))
                } else {
                    true
                }
            } else {
                true
            };
            if accept {
                flush_normal(&mut tokens, normal_start, start);
                tokens.push((&line[start..j], TokenKind::String));
                i = j;
                normal_start = i;
                continue;
            }
        }

        // ASCII identifiers (keywords & PascalCase type names)
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if is_keyword(word) {
                Some(TokenKind::Keyword)
            } else if word.len() >= 2 && bytes[start].is_ascii_uppercase() {
                Some(TokenKind::TypeName)
            } else {
                None
            };
            if let Some(k) = kind {
                flush_normal(&mut tokens, normal_start, start);
                tokens.push((word, k));
                normal_start = i;
            }
            continue;
        }

        // Numbers
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            flush_normal(&mut tokens, normal_start, start);
            tokens.push((&line[start..i], TokenKind::Number));
            normal_start = i;
            continue;
        }

        i += 1;
    }

    flush_normal(&mut tokens, normal_start, len);
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_comments_only_apply_to_hash_languages() {
        let rust_tokens = tokenize_code_line("#[derive(Debug)] pub struct Foo {}", "rust");
        assert!(!rust_tokens.iter().any(|(_, k)| *k == TokenKind::Comment));
        assert!(rust_tokens
            .iter()
            .any(|(t, k)| *t == "pub" && *k == TokenKind::Keyword));
        assert!(rust_tokens
            .iter()
            .any(|(t, k)| *t == "Foo" && *k == TokenKind::TypeName));

        let py_tokens = tokenize_code_line("x = 42 # answer", "python");
        assert!(py_tokens
            .iter()
            .any(|(t, k)| *t == "# answer" && *k == TokenKind::Comment));
        assert!(py_tokens
            .iter()
            .any(|(t, k)| *t == "42" && *k == TokenKind::Number));

        // Rust lifetimes ('a) must not tint the rest of the line as a string
        let lt_tokens = tokenize_code_line("fn render<'a>(ui: &mut Ui<'a>, ch: 'x') {}", "rust");
        assert!(lt_tokens
            .iter()
            .any(|(t, k)| *t == "'x'" && *k == TokenKind::String));
        assert!(!lt_tokens
            .iter()
            .any(|(t, k)| t.contains("ui: &mut") && *k == TokenKind::String));
    }

    #[test]
    fn rust_adjacent_lifetimes_are_not_highlighted_as_strings() {
        let tokens = tokenize_code_line("fn foo<'a>(x: &'a str) -> &'static str", "rust");
        assert!(
            !tokens.iter().any(|(_, k)| *k == TokenKind::String),
            "adjacent Rust lifetimes must not produce string tokens: {tokens:?}"
        );
        assert!(tokens
            .iter()
            .any(|(t, k)| *t == "fn" && *k == TokenKind::Keyword));
    }

    #[test]
    fn rust_char_literals_and_non_rust_single_quoted_strings_highlight_as_strings() {
        for literal in ["'x'", r"'\n'", r"'\x7f'", r"'\u{1F600}'", "'中'"] {
            let line = format!("let c = {literal};");
            let tokens = tokenize_code_line(&line, "rust");
            assert!(
                tokens
                    .iter()
                    .any(|(t, k)| *t == literal && *k == TokenKind::String),
                "expected Rust char literal {literal} to tokenize as String, got: {tokens:?}"
            );
        }

        let ts_tokens = tokenize_code_line("const msg = 'hello world';", "ts");
        assert!(
            ts_tokens
                .iter()
                .any(|(t, k)| *t == "'hello world'" && *k == TokenKind::String),
            "expected TS single-quoted string to tokenize as String, got: {ts_tokens:?}"
        );
    }
}
