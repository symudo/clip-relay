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
pub fn tokenize_code_line<'a>(line: &'a str, lang: &str) -> Vec<(&'a str, TokenKind)> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let hash_comment = supports_hash_comment(lang);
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

        // String literals: "...", '...', `...`
        if b == b'"' || b == b'\'' || b == b'`' {
            flush_normal(&mut tokens, normal_start, i);
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            tokens.push((&line[start..i], TokenKind::String));
            normal_start = i;
            continue;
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
    }
}
