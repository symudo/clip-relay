use std::collections::HashSet;

pub const MAX_SECRET_SCAN_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretMatch {
    pub rule: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretScanResult {
    pub match_count: usize,
    pub rules: Vec<String>,
    pub matches: Vec<SecretMatch>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactionResult {
    pub redacted_text: String,
    pub match_count: usize,
    pub rules: Vec<String>,
}

#[derive(Debug, Clone)]
struct CandidateMatch {
    rule: &'static str,
    start: usize,
    end: usize,
    priority: u8,
}

const SAFE_PLACEHOLDER_MARKERS: &[&str] = &[
    "example",
    "dummy",
    "sample",
    "placeholder",
    "changeme",
    "your_",
    "your-",
    "replace_me",
    "replace-me",
    "insert_",
    "insert-",
    "fake",
    "mock",
    "redacted",
    "todo",
    "xxxxxxxx",
    "00000000",
    "12345678",
    "abcdefgh",
];

const GENERIC_PLACEHOLDER_EXTRA: &[&str] = &["test", "password", "passwd", "secret", "token"];

const SECRET_KEYWORDS: &[&str] = &[
    "api_key",
    "apikey",
    "api-key",
    "secret",
    "secret_key",
    "secret-key",
    "access_key",
    "access-key",
    "access_token",
    "access-token",
    "auth_token",
    "auth-token",
    "private_key",
    "private-key",
    "client_secret",
    "client-secret",
    "password",
    "passwd",
    "pwd",
    "token",
    "bearer_token",
    "bearer-token",
];

const CAMEL_SECRET_SUFFIXES: &[&str] = &[
    "apikey",
    "secret",
    "accesstoken",
    "authtoken",
    "privatekey",
    "password",
    "passwd",
    "bearertoken",
];

const DB_SCHEMES: &[&str] = &[
    "postgresql://",
    "postgres://",
    "mysql://",
    "mongodb+srv://",
    "mongodb://",
    "rediss://",
    "redis://",
    "amqps://",
    "amqp://",
];

pub fn shannon_entropy(value: &str) -> f64 {
    if value.is_empty() {
        return 0.0;
    }
    let mut ascii_counts = [0usize; 128];
    let mut non_ascii: Vec<(char, usize)> = Vec::new();
    let mut len = 0usize;
    for ch in value.chars() {
        len += 1;
        let code = ch as u32;
        if code < 128 {
            ascii_counts[code as usize] += 1;
        } else if let Some(entry) = non_ascii.iter_mut().find(|(c, _)| *c == ch) {
            entry.1 += 1;
        } else {
            non_ascii.push((ch, 1));
        }
    }
    let total = len as f64;
    let mut entropy = 0.0f64;
    for &count in &ascii_counts {
        if count > 0 {
            let p = count as f64 / total;
            entropy -= p * p.log2();
        }
    }
    for (_, count) in non_ascii {
        let p = count as f64 / total;
        entropy -= p * p.log2();
    }
    entropy
}

fn is_safe_placeholder(value: &str, include_generic_words: bool) -> bool {
    let lower = value.to_ascii_lowercase();
    if lower.contains("[redacted:") {
        return true;
    }
    if SAFE_PLACEHOLDER_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    if include_generic_words && GENERIC_PLACEHOLDER_EXTRA.iter().any(|m| lower.contains(m)) {
        return true;
    }
    false
}

fn count_char_classes(value: &str) -> usize {
    let mut has_lower = false;
    let mut has_upper = false;
    let mut has_digit = false;
    let mut has_symbol = false;
    for b in value.bytes() {
        if b.is_ascii_lowercase() {
            has_lower = true;
        } else if b.is_ascii_uppercase() {
            has_upper = true;
        } else if b.is_ascii_digit() {
            has_digit = true;
        } else {
            has_symbol = true;
        }
    }
    (has_lower as usize) + (has_upper as usize) + (has_digit as usize) + (has_symbol as usize)
}

#[inline]
fn is_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

#[inline]
fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

#[inline]
fn is_upper_alnum(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

#[inline]
fn is_bearer_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
}

#[inline]
fn is_url_stop(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'`' | b'<' | b'>')
}

fn has_alnum_boundary(bytes: &[u8], start: usize, end: usize) -> bool {
    let left_ok = start == 0 || !is_alnum(bytes[start - 1]);
    let right_ok = end >= bytes.len() || !is_alnum(bytes[end]);
    left_ok && right_ok
}

fn has_token_boundary(bytes: &[u8], start: usize, end: usize) -> bool {
    let left_ok = start == 0 || !is_token_char(bytes[start - 1]);
    let right_ok = end >= bytes.len() || !is_token_char(bytes[end]);
    left_ok && right_ok
}

fn is_secret_identifier(raw_ident: &str) -> bool {
    let lower = raw_ident.to_ascii_lowercase();
    if SECRET_KEYWORDS.contains(&lower.as_str()) {
        return true;
    }
    for kw in SECRET_KEYWORDS {
        if lower.len() > kw.len() {
            let prefix_end = lower.len() - kw.len();
            if lower[prefix_end..] == **kw {
                let sep = lower.as_bytes()[prefix_end - 1];
                if sep == b'_' || sep == b'-' {
                    return true;
                }
            }
        }
    }
    CAMEL_SECRET_SUFFIXES.iter().any(|s| lower.ends_with(s))
}

fn count_digits(value: &str) -> usize {
    value.bytes().filter(|b| b.is_ascii_digit()).count()
}

fn is_valid_openai_key(full: &str) -> bool {
    if full.starts_with("sk-ant-") {
        return false;
    }
    for prefix in ["sk-proj-", "sk-svcacct-", "sk-admin-"] {
        if let Some(body) = full.strip_prefix(prefix) {
            return body.len() >= 20
                && !is_safe_placeholder(body, false)
                && count_char_classes(body) >= 2
                && shannon_entropy(body) >= 3.2;
        }
    }
    let body = &full[3..];
    if is_safe_placeholder(body, false) {
        return false;
    }
    if full.contains("T3BlbkFJ") && full.len() >= 51 {
        return true;
    }
    if body.len() >= 32 && body.bytes().all(|b| b.is_ascii_alphanumeric()) {
        let has_lower = body.bytes().any(|b| b.is_ascii_lowercase());
        let has_upper = body.bytes().any(|b| b.is_ascii_uppercase());
        let has_digit = body.bytes().any(|b| b.is_ascii_digit());
        return has_lower && has_upper && has_digit && shannon_entropy(body) >= 3.8;
    }
    false
}

fn is_high_entropy_generic_secret(val: &str) -> bool {
    if val.starts_with("http://")
        || val.starts_with("https://")
        || val.starts_with('/')
        || val.starts_with("./")
        || val.starts_with("../")
        || is_safe_placeholder(val, true)
    {
        return false;
    }
    let digits = count_digits(val);
    let is_hex = val.len() >= 32 && val.bytes().all(|b| b.is_ascii_hexdigit());
    if is_hex {
        return digits >= 2 && digits < val.len() && shannon_entropy(val) >= 3.5;
    }
    let classes = count_char_classes(val);
    let entropy = shannon_entropy(val);
    (classes >= 3 && digits >= 2 && entropy >= 3.8)
        || (classes >= 2 && digits >= 4 && entropy >= 3.8)
}

fn find_next_pem_tag(text: &str, from: usize, prefix: &str) -> Option<(usize, usize)> {
    const SUFFIX: &str = "PRIVATE KEY-----";
    let mut offset = from;
    while offset < text.len() {
        let rel = text[offset..].find(prefix)?;
        let start = offset + rel;
        let after_prefix = start + prefix.len();
        let mut search_end = (after_prefix + 32 + SUFFIX.len()).min(text.len());
        while search_end > after_prefix && !text.is_char_boundary(search_end) {
            search_end -= 1;
        }
        if let Some(rel_suffix) = text[after_prefix..search_end].find(SUFFIX) {
            let middle = &text[after_prefix..after_prefix + rel_suffix];
            if middle.len() <= 32
                && middle
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
            {
                let end = after_prefix + rel_suffix + SUFFIX.len();
                return Some((start, end));
            }
        }
        offset = after_prefix;
    }
    None
}

fn scan_pem_blocks(text: &str, out: &mut Vec<CandidateMatch>) {
    let mut next_end = find_next_pem_tag(text, 0, "-----END ");
    if next_end.is_none() {
        return;
    }
    let mut cur_begin = find_next_pem_tag(text, 0, "-----BEGIN ");
    while let Some((begin_start, begin_end)) = cur_begin {
        while let Some((es, _)) = next_end {
            if es >= begin_end {
                break;
            }
            next_end = find_next_pem_tag(text, es + "-----END ".len(), "-----END ");
        }
        let Some((end_start, end_finish)) = next_end else {
            break;
        };
        let next_begin = find_next_pem_tag(text, begin_end, "-----BEGIN ");
        if let Some((nb_start, nb_end)) = next_begin {
            if nb_start < end_start {
                cur_begin = Some((nb_start, nb_end));
                continue;
            }
        }
        if end_start > begin_end && end_start - begin_end <= 16384 {
            out.push(CandidateMatch {
                rule: "PRIVATE_KEY_BLOCK",
                start: begin_start,
                end: end_finish,
                priority: 1,
            });
            cur_begin = match next_begin {
                Some((nb_start, nb_end)) if nb_start >= end_finish => Some((nb_start, nb_end)),
                _ => find_next_pem_tag(text, end_finish, "-----BEGIN "),
            };
        } else {
            cur_begin = next_begin;
        }
    }
}

fn scan_prefixed_tokens(text: &str, out: &mut Vec<CandidateMatch>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        match b {
            b'A' => {
                // AWS Access Key: (AKIA|ASIA)[0-9A-Z]{16}
                if i + 20 <= len && (&bytes[i..i + 4] == b"AKIA" || &bytes[i..i + 4] == b"ASIA") {
                    if bytes[i + 4..i + 20].iter().all(|&c| is_upper_alnum(c))
                        && has_alnum_boundary(bytes, i, i + 20)
                    {
                        let body = &text[i + 4..i + 20];
                        if !is_safe_placeholder(body, false) {
                            out.push(CandidateMatch {
                                rule: "AWS_ACCESS_KEY",
                                start: i,
                                end: i + 20,
                                priority: 2,
                            });
                            i += 20;
                            continue;
                        }
                    }
                }
                // GCP API Key: AIza[0-9A-Za-z_-]{35}
                if i + 39 <= len && &bytes[i..i + 4] == b"AIza" {
                    if bytes[i + 4..i + 39].iter().all(|&c| is_token_char(c))
                        && has_token_boundary(bytes, i, i + 39)
                    {
                        let body = &text[i + 4..i + 39];
                        if !is_safe_placeholder(body, false) {
                            out.push(CandidateMatch {
                                rule: "GCP_API_KEY",
                                start: i,
                                end: i + 39,
                                priority: 3,
                            });
                            i += 39;
                            continue;
                        }
                    }
                }
            }
            b'g' => {
                // GitHub classic PAT: gh[pousr]_[0-9A-Za-z]{36}
                if i + 40 <= len
                    && bytes[i + 1] == b'h'
                    && matches!(bytes[i + 2], b'p' | b'o' | b'u' | b's' | b'r')
                    && bytes[i + 3] == b'_'
                    && bytes[i + 4..i + 40].iter().all(|&c| is_alnum(c))
                    && has_token_boundary(bytes, i, i + 40)
                {
                    let body = &text[i + 4..i + 40];
                    if !is_safe_placeholder(body, false) {
                        out.push(CandidateMatch {
                            rule: "GITHUB_TOKEN",
                            start: i,
                            end: i + 40,
                            priority: 4,
                        });
                        i += 40;
                        continue;
                    }
                }
                // GitHub fine-grained PAT: github_pat_[0-9A-Za-z_]{22,82}
                if i + 33 <= len && &bytes[i..i + 11] == b"github_pat_" {
                    let mut end = i + 11;
                    while end < len
                        && end - (i + 11) < 82
                        && (is_alnum(bytes[end]) || bytes[end] == b'_')
                    {
                        end += 1;
                    }
                    let body_len = end - (i + 11);
                    if (22..=82).contains(&body_len) && has_token_boundary(bytes, i, end) {
                        let body = &text[i + 11..end];
                        if !is_safe_placeholder(body, false) {
                            out.push(CandidateMatch {
                                rule: "GITHUB_TOKEN",
                                start: i,
                                end,
                                priority: 4,
                            });
                            i = end;
                            continue;
                        }
                    }
                }
                // GitLab PAT: glpat-[0-9A-Za-z_-]{20,}
                if i + 26 <= len && &bytes[i..i + 6] == b"glpat-" {
                    let mut end = i + 6;
                    while end < len && is_token_char(bytes[end]) {
                        end += 1;
                    }
                    if end - (i + 6) >= 20 && has_token_boundary(bytes, i, end) {
                        let body = &text[i + 6..end];
                        if !is_safe_placeholder(body, false) {
                            out.push(CandidateMatch {
                                rule: "GITLAB_TOKEN",
                                start: i,
                                end,
                                priority: 5,
                            });
                            i = end;
                            continue;
                        }
                    }
                }
            }
            b's' | b'r' => {
                // Anthropic API Key: sk-ant-(api\d+-)?[0-9A-Za-z_-]{20,}
                if b == b's' && i + 27 <= len && &bytes[i..i + 7] == b"sk-ant-" {
                    let mut end = i + 7;
                    while end < len && is_token_char(bytes[end]) {
                        end += 1;
                    }
                    let after_prefix = &text[i + 7..end];
                    let body_after_ver = if let Some(rest) = after_prefix.strip_prefix("api") {
                        let digit_end = rest
                            .bytes()
                            .take_while(|c| c.is_ascii_digit())
                            .count();
                        if digit_end > 0 && rest.as_bytes().get(digit_end) == Some(&b'-') {
                            &rest[digit_end + 1..]
                        } else {
                            after_prefix
                        }
                    } else {
                        after_prefix
                    };
                    if body_after_ver.len() >= 20
                        && has_token_boundary(bytes, i, end)
                        && !is_safe_placeholder(after_prefix, false)
                    {
                        out.push(CandidateMatch {
                            rule: "ANTHROPIC_API_KEY",
                            start: i,
                            end,
                            priority: 6,
                        });
                        i = end;
                        continue;
                    }
                }
                // OpenAI API Key: sk-proj-/sk-svcacct-/sk-admin-, legacy T3BlbkFJ, or high-entropy alphanumeric sk-
                if b == b's'
                    && i + 28 <= len
                    && &bytes[i..i + 3] == b"sk-"
                    && !(i + 7 <= len && &bytes[i..i + 7] == b"sk-ant-")
                {
                    let mut end = i + 3;
                    while end < len && is_token_char(bytes[end]) {
                        end += 1;
                    }
                    let full = &text[i..end];
                    if has_token_boundary(bytes, i, end) && is_valid_openai_key(full) {
                        out.push(CandidateMatch {
                            rule: "OPENAI_API_KEY",
                            start: i,
                            end,
                            priority: 7,
                        });
                        i = end;
                        continue;
                    }
                }
                // Stripe Keys: (sk|rk)_(live|test)_[0-9A-Za-z]{16,}
                if i + 24 <= len
                    && bytes[i + 1] == b'k'
                    && bytes[i + 2] == b'_'
                    && (&bytes[i + 3..i + 8] == b"live_" || &bytes[i + 3..i + 8] == b"test_")
                {
                    let mut end = i + 8;
                    while end < len && is_alnum(bytes[end]) {
                        end += 1;
                    }
                    if end - (i + 8) >= 16
                        && has_token_boundary(bytes, i, end)
                        && !is_safe_placeholder(&text[i + 8..end], false)
                    {
                        out.push(CandidateMatch {
                            rule: "STRIPE_KEY",
                            start: i,
                            end,
                            priority: 8,
                        });
                        i = end;
                        continue;
                    }
                }
            }
            b'x' => {
                // Slack Token: xox[baprs]-[0-9A-Za-z-]{10,}
                if i + 15 <= len
                    && bytes[i + 1] == b'o'
                    && bytes[i + 2] == b'x'
                    && matches!(bytes[i + 3], b'b' | b'a' | b'p' | b'r' | b's')
                    && bytes[i + 4] == b'-'
                {
                    let mut end = i + 5;
                    while end < len && (is_alnum(bytes[end]) || bytes[end] == b'-') {
                        end += 1;
                    }
                    if end - (i + 5) >= 10
                        && has_token_boundary(bytes, i, end)
                        && !is_safe_placeholder(&text[i + 5..end], false)
                    {
                        out.push(CandidateMatch {
                            rule: "SLACK_TOKEN",
                            start: i,
                            end,
                            priority: 9,
                        });
                        i = end;
                        continue;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
}

fn scan_database_urls(text: &str, out: &mut Vec<CandidateMatch>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut offset = 0usize;
    while let Some(rel) = text[offset..].find("://") {
        let sep_pos = offset + rel;
        let mut matched_start: Option<usize> = None;
        for scheme in DB_SCHEMES {
            let prefix_len = scheme.len() - 3; // strip "://"
            if sep_pos >= prefix_len {
                let start = sep_pos - prefix_len;
                if bytes[start..sep_pos].eq_ignore_ascii_case(&scheme.as_bytes()[..prefix_len])
                    && (start == 0 || !bytes[start - 1].is_ascii_alphanumeric())
                {
                    matched_start = Some(start);
                    break;
                }
            }
        }
        let authority_start = sep_pos + 3;
        if let Some(start) = matched_start {
            let mut end = authority_start;
            while end < len && !is_url_stop(bytes[end]) {
                end += 1;
            }
            let authority = &text[authority_start..end];
            if let Some(at_pos) = authority.find('@') {
                let user_info = &authority[..at_pos];
                let host_part = &authority[at_pos + 1..];
                if !host_part.is_empty() && !user_info.contains('/') {
                    if let Some(colon_pos) = user_info.find(':') {
                        let user = &user_info[..colon_pos];
                        let pass = &user_info[colon_pos + 1..];
                        if !user.is_empty()
                            && pass.len() >= 4
                            && !pass.contains('/')
                            && !is_safe_placeholder(pass, true)
                        {
                            out.push(CandidateMatch {
                                rule: "DATABASE_URL",
                                start,
                                end,
                                priority: 10,
                            });
                            offset = end;
                            continue;
                        }
                    }
                }
            }
        }
        offset = authority_start;
    }
}

fn scan_bearer_tokens(text: &str, out: &mut Vec<CandidateMatch>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i + 7 < len {
        if (bytes[i] == b'B' || bytes[i] == b'b')
            && bytes[i..i + 6].eq_ignore_ascii_case(b"bearer")
            && (i == 0 || !is_alnum(bytes[i - 1]) && bytes[i - 1] != b'_')
            && (bytes[i + 6] == b' ' || bytes[i + 6] == b'\t')
        {
            let mut tok_start = i + 6;
            while tok_start < len && (bytes[tok_start] == b' ' || bytes[tok_start] == b'\t') {
                tok_start += 1;
            }
            let mut tok_end = tok_start;
            while tok_end < len && is_bearer_token_char(bytes[tok_end]) {
                tok_end += 1;
            }
            if tok_end - tok_start >= 20 {
                let tok = &text[tok_start..tok_end];
                if !is_safe_placeholder(tok, true) {
                    let is_jwt = tok.starts_with("eyJ") && tok.split('.').count() == 3;
                    if is_jwt || (shannon_entropy(tok) >= 3.2 && count_char_classes(tok) >= 2) {
                        out.push(CandidateMatch {
                            rule: "BEARER_TOKEN",
                            start: tok_start,
                            end: tok_end,
                            priority: 11,
                        });
                        i = tok_end;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
}

fn scan_generic_secrets(text: &str, out: &mut Vec<CandidateMatch>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        if bytes[i] == b'=' || bytes[i] == b':' {
            // Walk left over horizontal whitespace and optional closing quote around identifier
            let mut k_end = i;
            while k_end > 0 && (bytes[k_end - 1] == b' ' || bytes[k_end - 1] == b'\t') {
                k_end -= 1;
            }
            if k_end > 0 && matches!(bytes[k_end - 1], b'"' | b'\'' | b'`') {
                k_end -= 1;
            }
            let mut k_start = k_end;
            while k_start > 0 && is_token_char(bytes[k_start - 1]) {
                k_start -= 1;
            }
            let ident_len = k_end - k_start;
            if (2..=49).contains(&ident_len)
                && (bytes[k_start].is_ascii_alphabetic() || bytes[k_start] == b'_')
            {
                let ident = &text[k_start..k_end];
                if is_secret_identifier(ident) {
                    // Walk right over horizontal whitespace to opening quote
                    let mut v_pos = i + 1;
                    while v_pos < len && (bytes[v_pos] == b' ' || bytes[v_pos] == b'\t') {
                        v_pos += 1;
                    }
                    if v_pos < len && matches!(bytes[v_pos], b'"' | b'\'' | b'`') {
                        let quote = bytes[v_pos];
                        let val_start = v_pos + 1;
                        let mut val_end = val_start;
                        let mut valid = true;
                        while val_end < len && bytes[val_end] != quote {
                            let c = bytes[val_end];
                            if c.is_ascii_whitespace() || c == b'\r' || c == b'\n' {
                                valid = false;
                                break;
                            }
                            if val_end - val_start > 256 {
                                valid = false;
                                break;
                            }
                            val_end += 1;
                        }
                        if valid && val_end < len && bytes[val_end] == quote {
                            let val_len = val_end - val_start;
                            if (16..=256).contains(&val_len) {
                                let val = &text[val_start..val_end];
                                if is_high_entropy_generic_secret(val) {
                                    out.push(CandidateMatch {
                                        rule: "GENERIC_SECRET",
                                        start: val_start,
                                        end: val_end,
                                        priority: 20,
                                    });
                                    i = val_end + 1;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
}

fn resolve_overlaps(mut candidates: Vec<CandidateMatch>) -> Vec<SecretMatch> {
    if candidates.is_empty() {
        return Vec::new();
    }
    candidates.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.start.cmp(&b.start))
            .then_with(|| b.end.cmp(&a.end))
    });
    let mut accepted: Vec<SecretMatch> = Vec::new();
    for cand in candidates {
        let overlaps = accepted
            .iter()
            .any(|acc| cand.start < acc.end && cand.end > acc.start);
        if !overlaps {
            accepted.push(SecretMatch {
                rule: cand.rule.to_string(),
                start: cand.start,
                end: cand.end,
            });
        }
    }
    accepted.sort_by_key(|m| m.start);
    accepted
}

pub fn scan_text_for_secrets(text: &str) -> SecretScanResult {
    if text.is_empty() || text.len() > MAX_SECRET_SCAN_BYTES {
        return SecretScanResult::default();
    }

    let mut candidates = Vec::new();
    scan_pem_blocks(text, &mut candidates);
    scan_prefixed_tokens(text, &mut candidates);
    scan_database_urls(text, &mut candidates);
    scan_bearer_tokens(text, &mut candidates);
    scan_generic_secrets(text, &mut candidates);

    let matches = resolve_overlaps(candidates);
    let mut rules = Vec::new();
    let mut seen = HashSet::new();
    for m in &matches {
        if seen.insert(m.rule.clone()) {
            rules.push(m.rule.clone());
        }
    }

    SecretScanResult {
        match_count: matches.len(),
        rules,
        matches,
    }
}

pub fn scan_bytes_for_secrets(bytes: &[u8]) -> SecretScanResult {
    if bytes.is_empty() || bytes.len() > MAX_SECRET_SCAN_BYTES {
        return SecretScanResult::default();
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => scan_text_for_secrets(s),
        Err(_) => {
            let lossy = String::from_utf8_lossy(bytes);
            scan_text_for_secrets(&lossy)
        }
    }
}

pub fn redact_secrets_in_text(text: &str) -> RedactionResult {
    let scan = scan_text_for_secrets(text);
    if scan.match_count == 0 {
        return RedactionResult {
            redacted_text: text.to_string(),
            match_count: 0,
            rules: Vec::new(),
        };
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for m in &scan.matches {
        out.push_str(&text[cursor..m.start]);
        out.push_str("[REDACTED:");
        out.push_str(&m.rule);
        out.push(']');
        cursor = m.end;
    }
    out.push_str(&text[cursor..]);
    RedactionResult {
        redacted_text: out,
        match_count: scan.match_count,
        rules: scan.rules,
    }
}
