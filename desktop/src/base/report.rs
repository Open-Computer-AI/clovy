//! The bug report, as Agent Hub's `bug_report.py` built it: nothing is filed here. The core
//! opens a pre-filled GitHub new-issue link and the reporter presses Create on GitHub. The
//! repository is fixed, reports carry no account names or chat text, and log lines are
//! scrubbed of anything secret.
//!
//! Python's regular expressions are done by hand over code points, with Python's own
//! classes: `\w` is a letter, a number or `_`, `\s` is `str.isspace`, `\d` a decimal digit,
//! and `(?i)` on an ASCII letter also takes `İ ı` (i), `K` (k) and `ſ` (s). The look-arounds
//! (`(?<![\w-])`, `(?!\[removed\])`, the `token` digit lookahead) and every `\b` are checks
//! in code. Each pattern says where a match at one position ends, and a scan that cannot
//! match inside a run skips it, so a scrub is linear in the line.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{json, Value};

use crate::dot::accounts::Run;

pub const REPO: &str = "Open-Computer-AI/clovy";
pub const MAX_URL: usize = 7500;
const TITLE_MAX: usize = 80;
const ERROR_LINES: usize = 20;
const KEEP_ERRORS: usize = 5;
const LOG_TAIL_BYTES: u64 = 256 * 1024;
const MAX_LINE: usize = 1000;
const ERROR_MAX: usize = 300;
/// The details' heading for the log lines (D9: the log is Clovy's own now).
const ERRORS_SUMMARY: &str = "<details><summary>Recent Clovy errors</summary>";
const REMOVED: &str = "[removed]";
/// The agents a report may name, as the window lists them.
pub const AGENTS: [&str; 7] = ["", "Dot", "Grok", "Fo", "Instinct", "Boardy", "Slack"];
/// Auth scheme words: the secret is the word after them, which a later pattern removes.
const SCHEMES: [&str; 5] = ["bearer", "basic", "digest", "negotiate", "token"];
const SECRET_KEYS: [&str; 11] = [
    "token",
    "key",
    "secret",
    "code",
    "session",
    "sig",
    "password",
    "passwd",
    "auth",
    "cookie",
    "credential",
];
const SOURCE_SUFFIXES: [&str; 6] = [".py", ".mjs", ".js", ".ts", ".tsx", ".rs"];

// Python's character classes.

fn class(cell: &'static OnceLock<Option<regex::Regex>>, pattern: &str, c: char) -> bool {
    cell.get_or_init(|| regex::Regex::new(pattern).ok())
        .as_ref()
        .is_some_and(|class| class.is_match(c.encode_utf8(&mut [0; 4])))
}

/// Python's `\w`: a letter, a number (any of `Nd`, `Nl`, `No`) or `_`.
pub(crate) fn is_word(c: char) -> bool {
    static WORD: OnceLock<Option<regex::Regex>> = OnceLock::new();
    if c.is_ascii() {
        return c.is_ascii_alphanumeric() || c == '_';
    }
    class(&WORD, r"\A[\p{L}\p{N}]\z", c)
}

/// Python's `\s` and `str.isspace`: Unicode white space and the separators `\x1c`-`\x1f`.
pub(crate) fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python's `\d`: a decimal digit of any script.
fn is_digit(c: char) -> bool {
    static DIGIT: OnceLock<Option<regex::Regex>> = OnceLock::new();
    if c.is_ascii() {
        return c.is_ascii_digit();
    }
    class(&DIGIT, r"\A\p{Nd}\z", c)
}

/// `(?i)` for one ASCII letter, as Python matches it.
fn ci(c: char, letter: u8) -> bool {
    (c.is_ascii() && c.to_ascii_lowercase() == letter as char)
        || matches!(
            (letter, c),
            (b'i', '\u{130}' | '\u{131}') | (b'k', '\u{212a}') | (b's', '\u{17f}')
        )
}

/// Whether `word` (ASCII lowercase) is at `at` in `text`, case-insensitively.
fn ci_at(text: &[char], at: usize, word: &str) -> bool {
    at + word.len() <= text.len()
        && word
            .bytes()
            .zip(&text[at..])
            .all(|(letter, &c)| ci(c, letter))
}

fn at(text: &[char], at: usize, literal: &str) -> bool {
    at + literal.len() <= text.len() && literal.chars().zip(&text[at..]).all(|(a, &b)| a == b)
}

/// How far from `from` the characters keep passing `test`.
fn run(text: &[char], from: usize, test: impl Fn(char) -> bool) -> usize {
    text[from.min(text.len())..]
        .iter()
        .take_while(|&&c| test(c))
        .count()
}

/// `\b` before a word character at `at`: nothing, or no word character, before it.
fn starts_word(text: &[char], at: usize) -> bool {
    at == 0 || !is_word(text[at - 1])
}

/// `\b` after a word character ending at `at`.
fn ends_word(text: &[char], at: usize) -> bool {
    text.get(at).is_none_or(|&c| !is_word(c))
}

/// `str.strip()`.
pub(crate) fn py_strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// `str.splitlines()`.
pub(crate) fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let breaks = matches!(
            c,
            '\n' | '\r'
                | '\u{b}'
                | '\u{c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !breaks {
            continue;
        }
        lines.push(&text[start..at]);
        let mut end = at + c.len_utf8();
        if c == '\r' {
            if let Some(&(_, '\n')) = chars.peek() {
                chars.next();
                end += 1;
            }
        }
        start = end;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// One pattern's answer at a position.
enum Step {
    /// A match up to this index, and what replaces it.
    Match(usize, String),
    Fail,
    /// No match here nor before this index.
    FailUntil(usize),
}

/// `re.sub`: the leftmost matches, left to right, none overlapping.
fn sub(text: &[char], pattern: impl Fn(&[char], usize) -> Step) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        match pattern(text, at) {
            Step::Match(end, replacement) => {
                out.extend(replacement.chars());
                at = end;
            }
            Step::Fail => {
                out.push(text[at]);
                at += 1;
            }
            Step::FailUntil(until) => {
                let until = until.clamp(at + 1, text.len());
                out.extend_from_slice(&text[at..until]);
                at = until;
            }
        }
    }
    out
}

fn text_of(chars: &[char]) -> String {
    chars.iter().collect()
}

/// `/(?:Users|home)/[^/\s"']+` -> `~`.
fn home_folder(text: &[char], i: usize) -> Step {
    let skip = if at(text, i, "/Users/") {
        7
    } else if at(text, i, "/home/") {
        6
    } else {
        return Step::Fail;
    };
    let name = run(text, i + skip, |c| {
        !is_space(c) && !matches!(c, '/' | '"' | '\'')
    });
    if name == 0 {
        return Step::Fail;
    }
    Step::Match(i + skip + name, "~".into())
}

/// `^[\w./~ -]+\.(py|mjs|js|ts|tsx|rs)$`: a source file's path (`$` also before a final
/// newline).
fn source_file(inner: &[char]) -> bool {
    let inner = inner.strip_suffix(&['\n']).unwrap_or(inner);
    let text = text_of(inner);
    inner
        .iter()
        .all(|&c| is_word(c) || matches!(c, '.' | '/' | '~' | ' ' | '-'))
        && SOURCE_SUFFIXES
            .iter()
            .any(|suffix| text.len() > suffix.len() && text.ends_with(suffix))
}

/// `"([^"]*)(?:"|$)|'([^']*)(?:'|$)`: quoted text, to the end of the line when the quote is
/// never closed, is removed unless it is a source file's path.
fn quoted(text: &[char], i: usize) -> Step {
    let quote = text[i];
    if !matches!(quote, '"' | '\'') {
        return Step::Fail;
    }
    let inner = run(text, i + 1, |c| c != quote);
    let close = i + 1 + inner;
    let end = (close + 1).min(text.len());
    if source_file(&text[i + 1..close]) {
        Step::Match(end, text_of(&text[i..end]))
    } else {
        Step::Match(end, REMOVED.into())
    }
}

fn key_char(c: char) -> bool {
    is_word(c) || c == '-'
}

/// `(?<![\w-])([\w-]{1,60})\s{0,3}[:=]\s{0,3}` searched from `from`: the key's span and
/// the match's end.
fn find_key(text: &[char], from: usize) -> Option<(usize, usize, usize)> {
    let mut start = from;
    while start < text.len() {
        if !key_char(text[start]) || (start > 0 && key_char(text[start - 1])) {
            start += 1;
            continue;
        }
        let key_end = start + run(text, start, key_char);
        if key_end - start <= 60 {
            let gap = run(text, key_end, is_space).min(3);
            let separator = key_end + gap;
            if matches!(text.get(separator), Some(':' | '=')) {
                let end = separator + 1 + run(text, separator + 1, is_space).min(3);
                return Some((start, key_end, end));
            }
        }
        // Nowhere inside the run can a key start.
        start = key_end;
    }
    None
}

fn ci_contains(text: &[char], word: &str) -> bool {
    (0..text.len()).any(|at| ci_at(text, at, word))
}

fn ci_ends_with(text: &[char], word: &str) -> bool {
    text.len() >= word.len() && ci_at(text, text.len() - word.len(), word)
}

/// The value after a secret-looking key is removed. Only the key and its separator are
/// passed over when the key is not secret-looking, so a later pair
/// (`request: password=x`) is still seen.
fn secret_pairs(text: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    let mut pos = 0;
    while let Some((key_start, key_end, end)) = find_key(text, pos) {
        let key = &text[key_start..key_end];
        let value = run(text, end, |c| !is_space(c));
        let word = text_of(&text[end..end + value]);
        let secret = SECRET_KEYS.iter().any(|name| ci_contains(key, name))
            && !ci_ends_with(key, "error")
            && !ci_ends_with(key, "exception")
            && value > 0
            && !SCHEMES.contains(&word.to_lowercase().as_str())
            && !word.starts_with(REMOVED);
        out.extend_from_slice(&text[pos..end]);
        if secret {
            out.extend(REMOVED.chars());
            pos = end + value;
        } else {
            pos = end;
        }
    }
    out.extend_from_slice(&text[pos..]);
    out
}

/// A case-insensitive word at a word start, then white space: where the white space ends,
/// and the word as written.
fn scheme_word(text: &[char], i: usize, words: &[&str]) -> Option<(usize, String)> {
    if !starts_word(text, i) {
        return None;
    }
    let word = words.iter().find(|word| ci_at(text, i, word))?;
    let after = i + word.len();
    let gap = run(text, after, is_space);
    (gap > 0).then(|| (after + gap, text_of(&text[i..after])))
}

/// `(?i)\b(bearer)\s+\S+` -> `\1 [removed]`.
fn bearer(text: &[char], i: usize) -> Step {
    let Some((value, word)) = scheme_word(text, i, &["bearer"]) else {
        return Step::Fail;
    };
    match run(text, value, |c| !is_space(c)) {
        0 => Step::Fail,
        size => Step::Match(value + size, format!("{word} {REMOVED}")),
    }
}

/// `(?i)\b(basic|digest|negotiate|password|passwd|secret|api[-_]?key)\s+(?!\[removed\])\S+`
/// -> `\1 [removed]`.
fn scheme(text: &[char], i: usize) -> Step {
    let words = [
        "basic",
        "digest",
        "negotiate",
        "password",
        "passwd",
        "secret",
    ];
    // `api[-_]?key`: the separator is a literal `-` or `_`.
    let found = scheme_word(text, i, &words).or_else(|| {
        let size = match text.get(i + 3) {
            Some('-' | '_') if ci_at(text, i, "api") && ci_at(text, i + 4, "key") => 7,
            _ if ci_at(text, i, "apikey") => 6,
            _ => return None,
        };
        if !starts_word(text, i) {
            return None;
        }
        let gap = run(text, i + size, is_space);
        (gap > 0).then(|| (i + size + gap, text_of(&text[i..i + size])))
    });
    let Some((value, word)) = found else {
        return Step::Fail;
    };
    if at(text, value, REMOVED) {
        return Step::Fail;
    }
    match run(text, value, |c| !is_space(c)) {
        0 => Step::Fail,
        size => Step::Match(value + size, format!("{word} {REMOVED}")),
    }
}

/// `(?i)\b(token)\s+(?=[^\s\d_]{0,200}[\d_])\S+` -> `\1 [removed]`: only a value holding a
/// digit or `_` (so "Token refresh failed" stays).
fn token(text: &[char], i: usize) -> Step {
    let Some((value, word)) = scheme_word(text, i, &["token"]) else {
        return Step::Fail;
    };
    let plain = run(text, value, |c| !is_space(c) && !is_digit(c) && c != '_');
    let marked = text
        .get(value + plain)
        .is_some_and(|&c| is_digit(c) || c == '_');
    if plain > 200 || !marked {
        return Step::Fail;
    }
    let size = run(text, value, |c| !is_space(c));
    Step::Match(value + size, format!("{word} {REMOVED}"))
}

/// `\b(?:AKIA|ASIA)[A-Z0-9]{12,}\b`.
fn cloud_key(text: &[char], i: usize) -> Step {
    if !(at(text, i, "AKIA") || at(text, i, "ASIA")) || !starts_word(text, i) {
        return Step::Fail;
    }
    let size = run(text, i + 4, |c| {
        c.is_ascii_uppercase() || c.is_ascii_digit()
    });
    if size >= 12 && ends_word(text, i + 4 + size) {
        Step::Match(i + 4 + size, REMOVED.into())
    } else {
        Step::Fail
    }
}

/// `\bgh[pousr]_[A-Za-z0-9]{16,}`.
fn github_token(text: &[char], i: usize) -> Step {
    let kind = text.get(i + 2).is_some_and(|c| "pousr".contains(*c));
    if !at(text, i, "gh") || !kind || text.get(i + 3) != Some(&'_') || !starts_word(text, i) {
        return Step::Fail;
    }
    let size = run(text, i + 4, |c| c.is_ascii_alphanumeric());
    if size >= 16 {
        Step::Match(i + 4 + size, REMOVED.into())
    } else {
        Step::Fail
    }
}

/// `\+\d{7,15}\b`.
fn phone(text: &[char], i: usize) -> Step {
    if text[i] != '+' {
        return Step::Fail;
    }
    let digits = run(text, i + 1, is_digit);
    if (7..=15).contains(&digits) && ends_word(text, i + 1 + digits) {
        Step::Match(i + 1 + digits, REMOVED.into())
    } else {
        Step::Fail
    }
}

fn digits(text: &[char], at: usize, count: usize) -> bool {
    at + count <= text.len() && text[at..at + count].iter().all(|&c| is_digit(c))
}

/// `\(\d{3}\)\s?\d{3}-\d{4}\b|\b\d{3}-\d{3}-\d{4}\b`.
fn local_phone(text: &[char], i: usize) -> Step {
    let rest = if text[i] == '(' {
        if !digits(text, i + 1, 3) || text.get(i + 4) != Some(&')') {
            return Step::Fail;
        }
        let gap = usize::from(text.get(i + 5).is_some_and(|&c| is_space(c)));
        i + 5 + gap
    } else {
        if !digits(text, i, 3) || text.get(i + 3) != Some(&'-') || !starts_word(text, i) {
            return Step::Fail;
        }
        i + 4
    };
    let end = rest + 8;
    let shaped =
        digits(text, rest, 3) && text.get(rest + 3) == Some(&'-') && digits(text, rest + 4, 4);
    if shaped && ends_word(text, end) {
        Step::Match(end, REMOVED.into())
    } else {
        Step::Fail
    }
}

/// `https?://`: where the scheme ends.
fn scheme_end(text: &[char], i: usize) -> Option<usize> {
    if at(text, i, "https://") {
        Some(i + 8)
    } else if at(text, i, "http://") {
        Some(i + 7)
    } else {
        None
    }
}

/// `(https?://)[^/\s@]+@` -> `\1[removed]@`.
fn login(text: &[char], i: usize) -> Step {
    let Some(host) = scheme_end(text, i) else {
        return Step::Fail;
    };
    let size = run(text, host, |c| !is_space(c) && !matches!(c, '/' | '@'));
    if size > 0 && text.get(host + size) == Some(&'@') {
        Step::Match(
            host + size + 1,
            format!("{}{REMOVED}@", text_of(&text[i..host])),
        )
    } else {
        Step::Fail
    }
}

/// `(https?://[^\s?#]+)\?\S+` -> `\1?[removed]`.
fn url_query(text: &[char], i: usize) -> Step {
    let Some(host) = scheme_end(text, i) else {
        return Step::Fail;
    };
    let size = run(text, host, |c| !is_space(c) && !matches!(c, '?' | '#'));
    let mark = host + size;
    let query = run(text, mark + 1, |c| !is_space(c));
    if size > 0 && text.get(mark) == Some(&'?') && query > 0 {
        Step::Match(
            mark + 1 + query,
            format!("{}?{REMOVED}", text_of(&text[i..mark])),
        )
    } else {
        Step::Fail
    }
}

fn key_body(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// `\bsk-[A-Za-z0-9_-]{16,}`.
fn openai_key(text: &[char], i: usize) -> Step {
    if !at(text, i, "sk-") || !starts_word(text, i) {
        return Step::Fail;
    }
    let size = run(text, i + 3, key_body);
    if size >= 16 {
        Step::Match(i + 3 + size, REMOVED.into())
    } else {
        Step::Fail
    }
}

/// `\bxox[a-z]-[A-Za-z0-9-]+`.
fn slack_token(text: &[char], i: usize) -> Step {
    let kind = text.get(i + 3).is_some_and(char::is_ascii_lowercase);
    if !at(text, i, "xox") || !kind || text.get(i + 4) != Some(&'-') || !starts_word(text, i) {
        return Step::Fail;
    }
    let size = run(text, i + 5, |c| c.is_ascii_alphanumeric() || c == '-');
    if size > 0 {
        Step::Match(i + 5 + size, REMOVED.into())
    } else {
        Step::Fail
    }
}

/// `\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)?`.
fn jwt(text: &[char], i: usize) -> Step {
    if !at(text, i, "eyJ") || !starts_word(text, i) {
        return Step::Fail;
    }
    let first = run(text, i + 3, key_body);
    let dot = i + 3 + first;
    let second = run(text, dot + 1, key_body);
    if first == 0 || text.get(dot) != Some(&'.') || second == 0 {
        return Step::Fail;
    }
    let mut end = dot + 1 + second;
    if text.get(end) == Some(&'.') {
        let third = run(text, end + 1, key_body);
        if third > 0 {
            end += 1 + third;
        }
    }
    Step::Match(end, REMOVED.into())
}

/// `[\w.+-]+@[\w-]+\.[\w.-]+`.
fn email(text: &[char], i: usize) -> Step {
    let local = |c: char| is_word(c) || matches!(c, '.' | '+' | '-');
    let name = run(text, i, local);
    if name == 0 {
        return Step::Fail;
    }
    // Every start inside the name ends at the same `@`, so fails the same way.
    let fail = Step::FailUntil(i + name);
    let at_sign = i + name;
    if text.get(at_sign) != Some(&'@') {
        return fail;
    }
    let host = run(text, at_sign + 1, key_char);
    let dot = at_sign + 1 + host;
    if host == 0 || text.get(dot) != Some(&'.') {
        return fail;
    }
    let rest = run(text, dot + 1, |c| is_word(c) || matches!(c, '.' | '-'));
    if rest == 0 {
        return fail;
    }
    Step::Match(dot + 1 + rest, REMOVED.into())
}

/// `\b[A-Fa-f0-9]{32,}\b`.
fn hex(text: &[char], i: usize) -> Step {
    if !text[i].is_ascii_hexdigit() || !starts_word(text, i) {
        return Step::Fail;
    }
    let size = run(text, i, |c| c.is_ascii_hexdigit());
    if size >= 32 && ends_word(text, i + size) {
        Step::Match(i + size, REMOVED.into())
    } else {
        // Inside the run a word character is always just before.
        Step::FailUntil(i + size)
    }
}

/// `[A-Za-z0-9+/_-]{40,}={0,2}`.
fn long_token(text: &[char], i: usize) -> Step {
    let body = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '_' | '-');
    if !body(text[i]) || (i > 0 && body(text[i - 1])) {
        return Step::Fail;
    }
    let size = run(text, i, body);
    if size < 40 {
        return Step::FailUntil(i + size);
    }
    let padding = run(text, i + size, |c| c == '=').min(2);
    Step::Match(i + size + padding, REMOVED.into())
}

/// The secret patterns, in Agent Hub's order.
const SECRETS: [fn(&[char], usize) -> Step; 15] = [
    bearer,
    scheme,
    token,
    cloud_key,
    github_token,
    phone,
    local_phone,
    login,
    url_query,
    openai_key,
    slack_token,
    jwt,
    email,
    hex,
    long_token,
];

/// Removes tokens, emails, phone numbers, home folder names and quoted text (other than
/// source file paths) from one log line. `home` is `$HOME`.
pub fn scrub(line: &str, home: Option<&str>) -> String {
    let mut line: String = line.chars().take(MAX_LINE).collect();
    // Home folders carry the account name: /Users/<name> becomes ~.
    let home = home.map(|home| match home.trim_end_matches('/') {
        "" => "/",
        trimmed => trimmed,
    });
    if let Some(home) = home.filter(|home| home.chars().count() > 1) {
        line = line.replace(home, "~");
    }
    let mut text: Vec<char> = line.chars().collect();
    text = sub(&text, home_folder);
    text = sub(&text, quoted);
    text = secret_pairs(&text);
    for pattern in SECRETS {
        text = sub(&text, pattern);
    }
    text_of(&text)
}

/// `Error|Exception|Traceback| 5\d\d\b`: a line worth putting in a report.
fn error_line(line: &str) -> bool {
    if ["Error", "Exception", "Traceback"]
        .iter()
        .any(|word| line.contains(word))
    {
        return true;
    }
    let text: Vec<char> = line.chars().collect();
    (0..text.len()).any(|i| {
        at(&text, i, " 5")
            && text.get(i + 2).is_some_and(|&c| is_digit(c))
            && text.get(i + 3).is_some_and(|&c| is_digit(c))
            && ends_word(&text, i + 4)
    })
}

/// The last error lines of the log at `path`, scrubbed: none when it cannot be read.
pub fn recent_errors(path: &Path, home: Option<&str>) -> Vec<String> {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let size = file.seek(SeekFrom::End(0))?;
        file.seek(SeekFrom::Start(size.saturating_sub(LOG_TAIL_BYTES)))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let Ok(bytes) = read() else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = splitlines(&text)
        .into_iter()
        .filter(|line| error_line(line))
        .collect();
    lines[lines.len().saturating_sub(ERROR_LINES)..]
        .iter()
        .map(|line| {
            scrub(py_strip(line), home)
                .chars()
                .take(ERROR_MAX)
                .collect()
        })
        .collect()
}

/// What the core has ready, for the report's "Connected" line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    pub dots: usize,
    pub groks: usize,
    /// The Fo account chats.
    pub fos: usize,
    /// The Apple Messages agents (`instinct`, `fo`, `boardy`).
    pub messages: Vec<String>,
}

impl Counts {
    /// Connected agents by kind: Dot and Grok counted (at most 64), the rest just listed.
    /// Slack is never listed, as before.
    pub fn summary(&self) -> Vec<String> {
        let named = |agent: &str| self.messages.iter().any(|name| py_strip(name) == agent);
        let mut agents = Vec::new();
        if self.dots > 0 {
            agents.push(format!("Dot ×{}", self.dots.min(64)));
        }
        if self.groks > 0 {
            agents.push(format!("Grok ×{}", self.groks.min(64)));
        }
        if self.fos > 0 || named("fo") {
            agents.push("Fo".into());
        }
        if named("instinct") {
            agents.push("Instinct (iMessage)".into());
        }
        if named("boardy") {
            agents.push("Boardy (iMessage)".into());
        }
        agents
    }
}

/// The machine, as the report names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct System {
    pub os: String,
    pub arch: String,
}

/// `platform.machine()`: `arm64` on Apple silicon, else the target's name.
pub fn arch(mac: bool) -> String {
    match std::env::consts::ARCH {
        "aarch64" if mac => "arm64".into(),
        arch => arch.into(),
    }
}

/// This machine: `macOS <ProductVersion>` from `sw_vers` on macOS, else `uname -sr`.
pub fn system(run: &dyn Run, mac: bool) -> System {
    let ask = |program: &str, args: &[&str]| {
        run.run(program, args, None, Duration::from_secs(10))
            .map(|ran| String::from_utf8_lossy(&ran.stdout).into_owned())
            .unwrap_or_default()
    };
    let os = if mac {
        format!(
            "macOS {}",
            py_strip(&ask("/usr/bin/sw_vers", &["-productVersion"]))
        )
    } else {
        ask("uname", &["-sr"])
    };
    System {
        os: py_strip(&os).into(),
        arch: arch(mac),
    }
}

/// `[\w.-]{1,40}`, else `unknown`.
pub fn safe_id(value: &str) -> String {
    let count = value.chars().count();
    let fits =
        (1..=40).contains(&count) && value.chars().all(|c| is_word(c) || matches!(c, '.' | '-'));
    if fits {
        value.into()
    } else {
        "unknown".into()
    }
}

/// What a report says about the app and machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Details {
    pub version: String,
    pub commit: String,
    pub os: String,
    pub arch: String,
    pub agents: Vec<String>,
    pub errors: Vec<String>,
}

impl Details {
    pub fn to_json(&self) -> Value {
        json!({
            "version": self.version,
            "commit": self.commit,
            "os": self.os,
            "arch": self.arch,
            "agents": self.agents,
            "errors": self.errors,
        })
    }
}

/// The details: `version` and `commit` only when safe, the agents, and the log's last
/// error lines.
pub fn details(
    counts: &Counts,
    log: Option<&Path>,
    home: Option<&str>,
    version: &str,
    commit: &str,
    system: &System,
) -> Details {
    Details {
        version: safe_id(version),
        commit: safe_id(commit),
        os: system.os.clone(),
        arch: system.arch.clone(),
        agents: counts.summary(),
        errors: log.map(|log| recent_errors(log, home)).unwrap_or_default(),
    }
}

/// Python's `quote_plus` on UTF-8: `A-Z a-z 0-9 _ . - ~` stay, a space is `+`, the rest
/// `%XX`.
pub fn quote_plus(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn title(text: &str, agent: &str) -> String {
    let first = splitlines(text)
        .into_iter()
        .map(py_strip)
        .find(|line| !line.is_empty())
        .unwrap_or("Bug report");
    let title = if agent.is_empty() {
        first.to_string()
    } else {
        format!("[{agent}] {first}")
    };
    title.chars().take(TITLE_MAX).collect()
}

fn body(text: &str, info: Option<&Details>, errors: &[String]) -> String {
    let Some(info) = info else {
        return text.into();
    };
    let agents = if info.agents.is_empty() {
        "none".to_string()
    } else {
        info.agents.join(", ")
    };
    let mut lines = vec![
        text.to_string(),
        String::new(),
        "### Details".into(),
        format!("- Clovy {} (commit {})", info.version, info.commit),
        format!("- {}, {}", info.os, info.arch),
        format!("- Connected: {agents}"),
    ];
    if !errors.is_empty() {
        lines.extend([String::new(), ERRORS_SUMMARY.into(), String::new()]);
        lines.push("```".into());
        lines.extend(errors.iter().cloned());
        lines.extend(["```".into(), String::new(), "</details>".into()]);
    }
    lines.join("\n")
}

/// The new-issue link, trimmed under [`MAX_URL`]: the oldest log lines go first, then the
/// text is shortened; the newest few log lines are the last thing dropped.
pub fn issue_url(text: &str, agent: &str, info: Option<&Details>) -> String {
    let text = py_strip(text);
    let title = title(text, agent);
    let mut errors: Vec<String> = info.map(|info| info.errors.clone()).unwrap_or_default();
    let build = |body_text: &str, kept: &[String]| {
        format!(
            "https://github.com/{REPO}/issues/new?title={}&body={}&labels={}",
            quote_plus(&title),
            quote_plus(&body(body_text, info, kept)),
            quote_plus("bug,from-app"),
        )
    };
    let cut_text = |cut: &[char]| format!("{}…", text_of(cut));
    let mut url = build(text, &errors);
    while url.len() >= MAX_URL && errors.len() > KEEP_ERRORS {
        errors.remove(0);
        url = build(text, &errors);
    }
    let mut cut: Vec<char> = text.chars().collect();
    while url.len() >= MAX_URL && cut.len() > 200 {
        cut.truncate(cut.len() * 9 / 10);
        url = build(&cut_text(&cut), &errors);
    }
    while url.len() >= MAX_URL && !errors.is_empty() {
        errors.remove(0);
        url = build(&cut_text(&cut), &errors);
    }
    while url.len() >= MAX_URL && !cut.is_empty() {
        cut.truncate(cut.len() * 9 / 10);
        url = build(&cut_text(&cut), &errors);
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::accounts::Ran;
    use sha2::Digest;
    use std::sync::Mutex;

    const HOME: &str = "/Users/tester";

    fn clean(line: &str) -> String {
        scrub(line, Some(HOME))
    }

    fn query(url: &str) -> Vec<(String, String)> {
        let query = url.split_once('?').unwrap().1;
        query
            .split('&')
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap();
                let decode = |text: &str| {
                    String::from_utf8(crate::dot::routes::unescape(text.as_bytes(), true)).unwrap()
                };
                (decode(key), decode(value))
            })
            .collect()
    }

    fn field(url: &str, name: &str) -> String {
        query(url)
            .into_iter()
            .find(|(key, _)| key == name)
            .unwrap()
            .1
    }

    fn info() -> Details {
        Details {
            version: "0.2.0".into(),
            commit: "f2d4030".into(),
            os: "macOS 27.0".into(),
            arch: "arm64".into(),
            agents: vec!["Dot ×6".into(), "Grok ×1".into()],
            errors: vec!["15:02 GET /api/grok/inspector 500".into()],
        }
    }

    // `test_bug_report.py` ScrubTests.

    #[test]
    fn removes_secrets_emails_and_quoted_text_even_mid_line() {
        let secrets = [
            "Authorization: Bearer abc.def-ghi".to_string(),
            format!("key sk-{} rejected", "a".repeat(30)),
            "slack xoxb-123-456-abcDEF failed".into(),
            "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig_part-1 expired".into(),
            format!("hash {} end", "ab12".repeat(10)),
            "from me@example.com to you".into(),
            r#"sent "see you at 5 tomorrow" ok"#.into(),
        ];
        for line in &secrets {
            assert!(clean(line).contains(REMOVED), "{line}");
        }
        assert!(!clean(&secrets[0]).contains("abc.def"));
        assert!(!clean(&secrets[6]).contains("see you"));
        assert!(clean(&secrets[1]).ends_with("rejected"));
        assert_eq!(clean("GET /api/status 500"), "GET /api/status 500");
    }

    #[test]
    fn removes_any_secret_looking_key_and_url_queries_and_logins() {
        for (line, leaked) in [
            ("refresh access_token=Ab12cd failed", "Ab12cd"),
            ("x-api-key: k_live_77 rejected", "k_live_77"),
            ("session_id=s3ss1on ok", "s3ss1on"),
            ("client_secret=shh ok", "shh"),
            ("auth=abc123 ok", "abc123"),
            (
                "GET https://login.wajo.ai/cb?code=xyz789&state=st8 302",
                "xyz789",
            ),
            ("GET https://user:pa55@host.example/path 500", "pa55"),
        ] {
            assert!(!clean(line).contains(leaked), "{line}");
        }
        assert!(clean("GET https://login.wajo.ai/cb?code=xyz789 302")
            .contains("https://login.wajo.ai/cb?[removed]"));
        assert_eq!(clean("KeyError: route"), "KeyError: route");
    }

    #[test]
    fn a_secret_pair_after_another_key_is_still_removed() {
        for line in [
            "request: password=hunter2",
            "user=bob token=t0k3n",
            "a:b:c key=k3y",
        ] {
            let leaked = line.rsplit('=').next().unwrap();
            assert!(!clean(line).contains(leaked), "{line}");
        }
        assert_eq!(clean("status=500 path=/api/x"), "status=500 path=/api/x");
    }

    #[test]
    fn a_quote_cut_off_by_the_length_limit_is_still_removed() {
        let line = format!("sent \"{}", "private words ".repeat(100));
        assert!(!clean(&line).contains("private"));
    }

    #[test]
    fn removes_other_auth_schemes_bare_secrets_and_cloud_keys() {
        let github = format!("github ghp_{} bad", "x".repeat(20));
        for (line, leaked) in [
            (
                "Authorization: Basic dXNlcjpwYXNzd29yZA",
                "dXNlcjpwYXNzd29yZA",
            ),
            ("Token ghs_abcd1234 rejected", "ghs_abcd1234"),
            ("Digest abc999 failed", "abc999"),
            ("Authorization: Basic abcdefXYZ", "abcdefXYZ"),
            ("password letmein rejected", "letmein"),
            ("api-key opensesame bad", "opensesame"),
            ("token abc123def expired", "abc123def"),
            ("password hunter2 wrong", "hunter2"),
            ("aws AKIAIOSFODNN7EXAMPLE denied", "AKIAIOSFODNN7EXAMPLE"),
            (github.as_str(), "ghp_"),
        ] {
            assert!(!clean(line).contains(leaked), "{line}");
        }
        assert_eq!(clean("Token refresh failed"), "Token refresh failed");
    }

    #[test]
    fn removes_the_account_name_from_home_paths() {
        for line in [
            format!("OSError: {HOME}/Library/x.db locked"),
            "at /Users/alice/proj/a.py line 3".into(),
            r#"File "/home/bob/app/x.py", line 9"#.into(),
        ] {
            let cleaned = clean(&line);
            assert!(!cleaned.contains("/Users/alice"), "{cleaned}");
            assert!(!cleaned.contains("/home/bob"), "{cleaned}");
            assert!(!cleaned.contains(HOME), "{cleaned}");
        }
        assert!(clean("at /Users/alice/proj/a.py line 3").contains("~/proj/a.py"));
        // A home elsewhere than /Users or /home goes too.
        assert_eq!(
            scrub("at /srv/me/x locked", Some("/srv/me")),
            "at ~/x locked"
        );
    }

    #[test]
    fn keeps_log_timestamps() {
        assert_eq!(
            clean("2026-12-12 15:02:03,123 ERROR boom"),
            "2026-12-12 15:02:03,123 ERROR boom"
        );
    }

    #[test]
    fn removes_phone_numbers_and_imessage_handles() {
        let cleaned =
            clean("Error sending to +14155551234 chat iMessage;-;+14155551234 (415) 555-1234");
        assert!(!cleaned.contains("5551234"), "{cleaned}");
        assert!(!cleaned.contains("555-1234"), "{cleaned}");
        assert_eq!(
            clean("GET /api/status 500 in 1234 ms"),
            "GET /api/status 500 in 1234 ms"
        );
    }

    #[test]
    fn a_huge_log_line_is_scrubbed_quickly() {
        let started = std::time::Instant::now();
        for line in [
            "a".repeat(200_000),
            "token".repeat(40_000),
            "x-".repeat(100_000) + "key",
        ] {
            assert!(clean(&line).chars().count() <= 1000);
        }
        // Worst cases for the scans: runs that never match, each the whole line.
        for line in [
            "a.".repeat(500),
            "\"\"".repeat(500),
            "key=".repeat(250),
            "g".to_string() + &"a".repeat(999),
        ] {
            clean(&line);
        }
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn the_three_look_arounds_hold() {
        // (?<![\w-]): a key inside a longer key-like word is not a key.
        assert_eq!(clean("not-token=abc"), "not-token=[removed]");
        let long = "é".repeat(58) + "key=v";
        assert_eq!(clean(&long), long);
        let sixty = "é".repeat(57) + "key=v";
        assert_eq!(clean(&sixty), "é".repeat(57) + "key=[removed]");
        // (?!\[removed\]): a value already removed is not removed twice.
        assert_eq!(clean("password [removed]"), "password [removed]");
        // The token lookahead: a digit or `_` within 200 plain characters.
        assert_eq!(clean("token refresh failed"), "token refresh failed");
        assert_eq!(clean("token abc_def"), "token [removed]");
        let far = format!("token {}1", "é".repeat(201));
        assert_eq!(clean(&far), far);
        let near = format!("token {}1", "é".repeat(200));
        assert_eq!(clean(&near), "token [removed]");
    }

    #[test]
    fn python_case_rules_and_classes_apply() {
        // (?i) takes the Kelvin sign for k, the long s for s and dotted or dotless i for i.
        assert_eq!(clean("to\u{212a}en abc1"), "to\u{212a}en [removed]");
        assert_eq!(
            clean("pa\u{17f}\u{17f}word q"),
            "pa\u{17f}\u{17f}word [removed]"
        );
        assert_eq!(clean("basıc z"), "basıc [removed]");
        // A combining mark is not a word character, so a word starts after it.
        assert_eq!(clean("e\u{301}bearer x"), "e\u{301}bearer [removed]");
        assert_eq!(clean("ébearer x"), "ébearer x");
        // `\x1f` is white space to Python.
        assert_eq!(clean("bearer\u{1f}x"), "bearer [removed]");
    }

    // SummaryTests, as the core's counts.

    #[test]
    fn counts_dot_and_grok_and_lists_the_rest_without_names() {
        let counts = Counts {
            dots: 2,
            groks: 1,
            fos: 0,
            messages: vec!["instinct".into(), "fo".into()],
        };
        assert_eq!(
            counts.summary(),
            ["Dot ×2", "Grok ×1", "Fo", "Instinct (iMessage)"]
        );
        assert!(Counts::default().summary().is_empty());
        // At most 64 are counted; Fo from its account chats or from Messages.
        let many = Counts {
            dots: 65,
            groks: 64,
            fos: 3,
            messages: vec![" boardy".into(), "nobody".into()],
        };
        assert_eq!(
            many.summary(),
            ["Dot ×64", "Grok ×64", "Fo", "Boardy (iMessage)"]
        );
        let none = Counts {
            messages: vec![String::new()],
            ..Counts::default()
        };
        assert!(none.summary().is_empty(), "an empty list counts none");
    }

    // UrlTests.

    #[test]
    fn points_at_the_fixed_repo_with_labels_and_an_agent_title() {
        let url = issue_url(
            "Inspector is blank\nafter switching account",
            "Grok",
            Some(&info()),
        );
        assert!(url.starts_with(&format!("https://github.com/{REPO}/issues/new?")));
        assert_eq!(field(&url, "labels"), "bug,from-app");
        assert_eq!(field(&url, "title"), "[Grok] Inspector is blank");
        let body = field(&url, "body");
        assert!(body.contains("Clovy 0.2.0 (commit f2d4030)"));
        assert!(body.contains("Dot ×6, Grok ×1"));
        assert!(body.contains("/api/grok/inspector 500"));
        assert!(body.contains("Recent Clovy errors"));
    }

    #[test]
    fn title_is_cut_to_80_characters_and_any_agent_has_no_tag() {
        let url = issue_url(&"x".repeat(200), "", None);
        let title = field(&url, "title");
        assert_eq!(title.chars().count(), 80);
        assert!(!title.starts_with('['));
    }

    #[test]
    fn without_details_the_body_is_only_the_text() {
        assert_eq!(
            field(&issue_url("Just this", "Dot", None), "body"),
            "Just this"
        );
    }

    #[test]
    fn long_logs_and_non_ascii_text_stay_under_the_limit_newest_first() {
        let mut details = info();
        details.errors = (0..300)
            .map(|n| format!("{n:05} Traceback line {}", "e".repeat(60)))
            .collect();
        let url = issue_url(&"नमस्ते 👋 ".repeat(500), "Dot", Some(&details));
        assert!(url.len() < MAX_URL);
        let body = field(&url, "body");
        assert!(body.contains("00299 Traceback"));
        assert!(!body.contains("00000 Traceback"));
    }

    #[test]
    fn quote_plus_is_pythons() {
        assert_eq!(quote_plus("a b~*'()!_.-é"), "a+b~%2A%27%28%29%21_.-%C3%A9");
        assert_eq!(quote_plus("bug,from-app"), "bug%2Cfrom-app");
    }

    // DetailsTests.

    struct Machine(Mutex<Vec<String>>);

    impl Run for Machine {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            _: Option<&str>,
            _: Duration,
        ) -> std::io::Result<Ran> {
            self.0
                .lock()
                .unwrap()
                .push(format!("{program} {}", args.join(" ")));
            let stdout = match program {
                "/usr/bin/sw_vers" => "27.0\n",
                "uname" => "Linux 6.8.0-49-generic\n",
                _ => return Err(std::io::ErrorKind::NotFound.into()),
            };
            Ok(Ran {
                code: Some(0),
                stdout: stdout.into(),
            })
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "clovy-report-{}-{name}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn version_and_commit_keep_only_safe_characters() {
        let system = System {
            os: "macOS 27.0".into(),
            arch: "arm64".into(),
        };
        let none = Counts::default();
        let found = details(
            &none,
            None,
            None,
            "0.2.0 <script>",
            "abc1234\nInjected",
            &system,
        );
        assert_eq!(
            (found.version.as_str(), found.commit.as_str()),
            ("unknown", "unknown")
        );
        let found = details(&none, None, None, "0.2.0", "f2d4030", &system);
        assert_eq!(found.version, "0.2.0");
        assert_eq!(safe_id(&"a".repeat(41)), "unknown");
        assert_eq!(safe_id(""), "unknown");
        assert_eq!(safe_id("v1.0-beta_é"), "v1.0-beta_é");
    }

    #[test]
    fn reads_only_error_lines_scrubbed_and_survives_a_missing_log() {
        let dir = scratch("lines");
        let log = dir.join("clovy.log");
        std::fs::write(
            &log,
            "started fine\nTraceback (most recent call last)\nGET /api/x 502 Bearer secret-token\nall good\n",
        )
        .unwrap();
        let system = system(&Machine(Mutex::default()), true);
        let found = details(
            &Counts::default(),
            Some(&log),
            Some(HOME),
            "0.2.0",
            "abc1234",
            &system,
        );
        assert_eq!(
            found.errors,
            [
                "Traceback (most recent call last)",
                "GET /api/x 502 Bearer [removed]"
            ]
        );
        assert_eq!(found.version, "0.2.0");
        let missing = details(
            &Counts::default(),
            Some(&dir.join("missing.log")),
            Some(HOME),
            "0.2.0",
            "x",
            &system,
        );
        assert!(missing.errors.is_empty());
        // A folder is no log either.
        assert!(recent_errors(&dir, Some(HOME)).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_machine_is_named_as_python_named_it() {
        let asked = Machine(Mutex::default());
        let mac = system(&asked, true);
        assert_eq!(mac.os, "macOS 27.0");
        if std::env::consts::ARCH == "aarch64" {
            assert_eq!(mac.arch, "arm64");
        }
        assert_eq!(system(&asked, false).os, "Linux 6.8.0-49-generic");
        assert_eq!(
            *asked.0.lock().unwrap(),
            ["/usr/bin/sw_vers -productVersion", "uname -sr"]
        );
        // A program that cannot run leaves the name bare, as an empty version did.
        struct Broken;
        impl Run for Broken {
            fn run(
                &self,
                _: &str,
                _: &[&str],
                _: Option<&str>,
                _: Duration,
            ) -> std::io::Result<Ran> {
                Err(std::io::ErrorKind::NotFound.into())
            }
        }
        assert_eq!(system(&Broken, true).os, "macOS");
        assert_eq!(system(&Broken, false).os, "");
    }

    #[test]
    fn splitlines_is_pythons() {
        assert_eq!(splitlines("a\r\nb\rc\nd"), ["a", "b", "c", "d"]);
        assert_eq!(splitlines("a\n\nb\n"), ["a", "", "b"]);
        assert_eq!(
            splitlines("a\u{1f}b\u{1c}c\u{85}d\u{2029}"),
            ["a\u{1f}b", "c", "d"]
        );
        assert!(splitlines("").is_empty());
        assert_eq!(py_strip("\u{1c} a \u{3000}"), "a");
    }

    // Golden vectors from `agent-hub/bug_report.py` under Python 3.13 (D9's label applied),
    // made with HOME=/Users/tester before the Python was deleted.

    fn golden() -> Value {
        serde_json::from_str(include_str!("fixtures/report.json")).unwrap()
    }

    fn string(value: &Value) -> String {
        value.as_str().unwrap().to_string()
    }

    /// `[unit, times, tail]` or a plain string.
    fn spelled(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Array(parts) => {
                string(&parts[0]).repeat(parts[1].as_u64().unwrap() as usize) + &string(&parts[2])
            }
            _ => panic!("{value}"),
        }
    }

    #[test]
    fn scrub_matches_python_on_every_golden_line() {
        let golden = golden();
        let home = string(&golden["home"]);
        let mut wrong = Vec::new();
        let cases = golden["scrub"].as_array().unwrap();
        assert!(cases.len() > 300);
        for case in cases {
            let line = match case.get("in") {
                Some(line) => string(line),
                None => spelled(&case["repeat"]),
            };
            let out = scrub(&line, Some(&home));
            if out != string(&case["out"]) {
                wrong.push(format!(
                    "{line:?}\n  rust:   {out:?}\n  python: {}",
                    case["out"]
                ));
            }
        }
        assert!(
            wrong.is_empty(),
            "{} differ:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }

    #[test]
    fn recent_errors_match_python_on_every_golden_log() {
        use base64::Engine;
        let golden = golden();
        let home = string(&golden["home"]);
        let dir = scratch("golden");
        let log = dir.join("clovy.log");
        for case in golden["logs"].as_array().unwrap() {
            let raw = base64::engine::general_purpose::STANDARD
                .decode(string(&case["log"]))
                .unwrap();
            std::fs::write(&log, &raw).unwrap();
            let expected: Vec<String> = case["errors"]
                .as_array()
                .unwrap()
                .iter()
                .map(string)
                .collect();
            assert_eq!(
                recent_errors(&log, Some(&home)),
                expected,
                "{:?}",
                String::from_utf8_lossy(&raw)
            );
        }
        // Over the 256 KiB tail, cutting into a two-byte character.
        let big: String = (0..12000)
            .map(|i| {
                if i % 3 != 0 {
                    format!("{i:06} Error é{} t\n", "x".repeat(i % 50))
                } else {
                    format!("{i:06} info é\n")
                }
            })
            .collect();
        assert_eq!(
            big.len() as u64,
            golden["big_log"]["size"].as_u64().unwrap()
        );
        std::fs::write(&log, &big).unwrap();
        let expected: Vec<String> = golden["big_log"]["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(string)
            .collect();
        assert_eq!(recent_errors(&log, Some(&home)), expected);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn issue_urls_match_python_byte_for_byte() {
        let golden = golden();
        for case in golden["urls"].as_array().unwrap() {
            let text = spelled(&case["text"]);
            let agent = string(&case["agent"]);
            let info = case["info"].as_object().map(|info| {
                let list = |value: &Value| -> Vec<String> {
                    value.as_array().unwrap().iter().map(string).collect()
                };
                let errors = match info["errors"].as_array().unwrap().as_slice() {
                    [template, Value::Number(count)] => (0..count.as_u64().unwrap())
                        .map(|n| {
                            string(template)
                                .replace("{n5}", &format!("{n:05}"))
                                .replace("{n}", &n.to_string())
                        })
                        .collect(),
                    _ => list(&info["errors"]),
                };
                Details {
                    version: string(&info["version"]),
                    commit: string(&info["commit"]),
                    os: string(&info["os"]),
                    arch: string(&info["arch"]),
                    agents: list(&info["agents"]),
                    errors,
                }
            });
            let url = issue_url(&text, &agent, info.as_ref());
            if let Some(expected) = case.get("url") {
                assert_eq!(url, string(expected));
            }
            assert_eq!(url.len() as u64, case["len"].as_u64().unwrap(), "{text:?}");
            let digest: String = sha2::Sha256::digest(url.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(digest, string(&case["sha256"]), "{text:?}");
        }
    }

    fn ranges(value: &Value) -> Vec<(u32, u32)> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| {
                (
                    pair[0].as_u64().unwrap() as u32,
                    pair[1].as_u64().unwrap() as u32,
                )
            })
            .collect()
    }

    fn within(ranges: &[(u32, u32)], code: u32) -> bool {
        let at = ranges.partition_point(|&(_, high)| high < code);
        ranges.get(at).is_some_and(|&(low, _)| low <= code)
    }

    #[test]
    fn character_classes_are_pythons_on_every_assigned_code_point() {
        let golden = golden();
        let classes = &golden["classes"];
        let unassigned = ranges(&classes["unassigned"]);
        let word = ranges(&classes["word"]);
        let space = ranges(&classes["space"]);
        let digit = ranges(&classes["digit"]);
        let mut wrong = Vec::new();
        for code in 0..=0x10FFFFu32 {
            let Some(c) = char::from_u32(code) else {
                continue;
            };
            if within(&unassigned, code) {
                continue;
            }
            if is_word(c) != within(&word, code)
                || is_space(c) != within(&space, code)
                || is_digit(c) != within(&digit, code)
            {
                wrong.push(format!("U+{code:04X}"));
            }
        }
        assert!(wrong.is_empty(), "{} differ: {:?}", wrong.len(), wrong);
    }
}
