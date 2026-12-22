//! Redaction of secrets in a command's output, before anything shows or keeps it.
//!
//! A file tool refuses a secret file by name; a command prints what it likes, so its output is
//! matched by shape instead: well-known key formats, assignments to variables named like a
//! credential, passwords in URLs, and private-key blocks. A secret with no such shape passes.

use std::sync::OnceLock;

use regex::{Captures, Regex, RegexSet};

/// What stands in a command's output for a value that looks like a secret.
///
/// # Example
///
/// ```rust
/// let (text, count) = adk_devtools::redact_secrets("AWS_KEY_ID=AKIAIOSFODNN7EXAMPLE");
/// assert!(text.ends_with(adk_devtools::SECRET_REDACTION));
/// assert_eq!(count, 1);
/// ```
pub const SECRET_REDACTION: &str = "[redacted: secret-pattern]";

/// Each pattern with what makes a match a secret. The group `keep`, where there is one, stays
/// in the text, so a reader still sees which setting was redacted.
const PATTERNS: &[(&str, Value)] = &[
    (r"\b(?:AKIA|ASIA)[0-9A-Z]{16}", Value::Any),
    (r"\bsk-(?:ant-)?[A-Za-z0-9_-]{20,}", Value::Any),
    (r"\b(?:[sr]k|whsec)_(?:live_|test_)?[A-Za-z0-9]{16,}", Value::Any),
    (r"\bAIza[0-9A-Za-z_-]{35}", Value::Any),
    (r"\bya29\.[A-Za-z0-9_-]{20,}", Value::Any),
    (r"\bgh[pousr]_[A-Za-z0-9]{36,}", Value::Any),
    (r"\bgithub_pat_[A-Za-z0-9_]{22,}", Value::Any),
    (r"\bglpat-[A-Za-z0-9_-]{20,}", Value::Any),
    (r"\bxox[abeprs]-[A-Za-z0-9-]{10,}", Value::Any),
    (r"\b(?:npm|hf)_[A-Za-z0-9]{30,}", Value::Any),
    (r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}", Value::Any),
    (r"(?i)(?P<keep>\bbearer\s+)[A-Za-z0-9._~+/=-]{20,}", Value::Any),
    // A password in a URL.
    (r#"(?i)(?P<keep>\b[a-z][a-z0-9+.-]*://[^\s:/@"']*:)[^\s@/"']{3,}@"#, Value::Any),
    // `NAME=value` as `env`, a dotenv file and a shell trace print it, quoted or not. A value
    // that starts as a reference or a placeholder is none.
    (
        r#"(?P<keep>\b(?:[A-Z0-9]+_)*(?:[A-Z0-9]*(?:KEY|SECRET|TOKEN|CREDENTIAL)S?|[A-Z0-9]*(?:PASSWORD|PASSWD|PASSPHRASE)|[A-Z0-9]+_(?:PASS|PWD))(?:_[A-Z0-9_]*)?=")[^"\s$<{(\[][^"\r\n]{7,}"#,
        Value::Any,
    ),
    (
        r#"(?P<keep>\b(?:[A-Z0-9]+_)*(?:[A-Z0-9]*(?:KEY|SECRET|TOKEN|CREDENTIAL)S?|[A-Z0-9]*(?:PASSWORD|PASSWD|PASSPHRASE)|[A-Z0-9]+_(?:PASS|PWD))(?:_[A-Z0-9_]*)?=')[^'\s$<{(\[][^'\r\n]{7,}"#,
        Value::Any,
    ),
    (
        r#"(?P<keep>\b(?:[A-Z0-9]+_)*(?:[A-Z0-9]*(?:KEY|SECRET|TOKEN|CREDENTIAL)S?|[A-Z0-9]*(?:PASSWORD|PASSWD|PASSPHRASE)|[A-Z0-9]+_(?:PASS|PWD))(?:_[A-Z0-9_]*)?=["']?)[^\s"'$<{(\[][^\s"']{7,}"#,
        Value::Any,
    ),
    (r#"(?i)(?P<keep>_authToken\s*=\s*["']?)[^\s"'$]{8,}"#, Value::Any),
    // Source code assigns and annotates such names too, so here the value must look random.
    (
        r#"(?i)(?P<keep>\b(?:[a-z0-9]+[_-])*(?:api[_-]?key|secret|token|password|passwd|(?:access|private|secret)[_-]?key)\s*[=:]\s*["']?)[A-Za-z0-9_\-/+=.]{16,}"#,
        Value::Mixed,
    ),
    (
        r#"(?i)(?P<keep>"(?:[a-z0-9]+[_-]?)*(?:api[_-]?key|secret|token|password|passwd|(?:access|private|secret)[_-]?key)"\s*:\s*")[^"\s]{8,}"#,
        Value::Mixed,
    ),
];

/// What a match must hold to be a secret.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Value {
    /// The shape alone says so.
    Any,
    /// Both letters and digits, which a type or a function name seldom has.
    Mixed,
}

/// The first line of a private key, up to its last one when that is on the same line, as in a
/// JSON string.
const KEY_BEGIN: &str = r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----";
const KEY_END: &str = r"-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----";
/// A line of a private key's body, perhaps after a prefix such as a line number: at least 40
/// characters of base64, or a header.
const KEY_BODY: &str =
    r"^(?:.*[\s:|>+-])?[A-Za-z0-9+/=]{40,}\s*$|^\s*(?:Proc-Type|DEK-Info|Version|Comment):";

/// The last line of a body, which may be shorter, after the same prefixes.
const KEY_LAST: &str = r"^(?:.*[:|>+-]\s*|\s*\d+\s+)?\s*[A-Za-z0-9+/=]+\s*$";

struct Compiled {
    set: RegexSet,
    patterns: Vec<(Regex, Value)>,
    key_begin: Regex,
    key_end: Regex,
    key_body: Regex,
    key_last: Regex,
}

fn compiled() -> &'static Compiled {
    static COMPILED: OnceLock<Compiled> = OnceLock::new();
    COMPILED.get_or_init(|| {
        let regex = |pattern: &str| Regex::new(pattern).expect("the secret patterns are valid");
        Compiled {
            set: RegexSet::new(
                PATTERNS.iter().map(|(pattern, _)| *pattern).chain(std::iter::once(KEY_BEGIN)),
            )
            .expect("the secret patterns are valid"),
            patterns: PATTERNS.iter().map(|(pattern, value)| (regex(pattern), *value)).collect(),
            key_begin: regex(KEY_BEGIN),
            key_end: regex(KEY_END),
            key_body: regex(KEY_BODY),
            key_last: regex(KEY_LAST),
        }
    })
}

/// Replaces every value in `text` that looks like a secret with [`SECRET_REDACTION`]; returns
/// the text and how many values were replaced. A private-key block counts once.
///
/// `bash` does this to its own output unless
/// [`Workspace::redact_bash_output`](crate::Workspace::redact_bash_output) turns it off; a
/// runner that receives a command's output another way, such as a container's, calls it before
/// [`bound_output`](crate::bound_output).
///
/// # Example
///
/// ```rust
/// use adk_devtools::redact_secrets;
///
/// let (text, count) = redact_secrets("PORT=8080\nDB_PASSWORD=correct-horse\n");
/// assert_eq!(text, "PORT=8080\nDB_PASSWORD=[redacted: secret-pattern]\n");
/// assert_eq!(count, 1);
/// assert_eq!(redact_secrets("let token: CancellationToken;").1, 0);
/// ```
pub fn redact_secrets(text: &str) -> (String, usize) {
    let mut redactor = Redactor::default();
    let text = redactor.lines(text).unwrap_or_else(|| text.to_string());
    (text, redactor.count)
}

/// Where a stream is in a private-key block.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Key {
    #[default]
    Outside,
    /// After the first line, before any of the body.
    Begun,
    /// In the body.
    Body,
    /// After a short line, which ends the body: only the last line of the block may follow.
    Ended,
}

/// Redacts one stream of a command's output as it arrives.
///
/// It holds back the line that has not ended, since a secret may be split between two reads.
#[derive(Default)]
pub(crate) struct Redactor {
    held: Vec<u8>,
    key: Key,
    count: usize,
}

/// The longest unfinished line held back. A longer one is cut where a secret is unlikely to
/// span, so output without line ends stays bounded in memory.
const HELD_MAX: usize = 64 * 1024;
/// How far before the end of such a line a cut is looked for, and the longest secret that a cut
/// never splits when there is no better place.
const HELD_KEEP: usize = 8 * 1024;

impl Redactor {
    /// Takes the next `bytes` and returns what of the output so far is ready, redacted.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.held.extend_from_slice(bytes);
        let ready = match self.held.iter().rposition(|&byte| byte == b'\n' || byte == b'\r') {
            Some(end) => end + 1,
            None if self.held.len() > HELD_MAX => {
                let window = self.held.len() - HELD_KEEP;
                self.held[window..]
                    .iter()
                    .rposition(|byte| byte.is_ascii_whitespace() || matches!(byte, b',' | b';'))
                    .map_or(window, |at| window + at + 1)
            }
            None => return Vec::new(),
        };
        let rest = self.held.split_off(ready);
        let ready = std::mem::replace(&mut self.held, rest);
        self.redact(ready)
    }

    /// The rest of the output, once the stream has ended.
    pub(crate) fn finish(&mut self) -> Vec<u8> {
        let rest = std::mem::take(&mut self.held);
        self.redact(rest)
    }

    /// Bytes that are not UTF-8 stay as they are where nothing is redacted.
    fn redact(&mut self, bytes: Vec<u8>) -> Vec<u8> {
        match self.lines(&String::from_utf8_lossy(&bytes)) {
            Some(redacted) => redacted.into_bytes(),
            None => bytes,
        }
    }

    /// `text`, whole lines of one stream in order, redacted; `None` when it holds no secret.
    fn lines(&mut self, text: &str) -> Option<String> {
        let patterns = compiled();
        if self.key == Key::Outside && !patterns.set.is_match(text) {
            return None;
        }
        let before = self.count;
        let mut out = String::with_capacity(text.len());
        let mut dropped = false;
        for line in text.split_inclusive(['\n', '\r']) {
            if self.key != Key::Outside {
                if let Some(end) = patterns.key_end.find(line) {
                    self.key = Key::Outside;
                    dropped = true;
                    out.push_str(&line[end.end()..]);
                    continue;
                }
                if self.key != Key::Ended {
                    if patterns.key_body.is_match(line) {
                        self.key = Key::Body;
                        dropped = true;
                        continue;
                    }
                    if self.key == Key::Body && patterns.key_last.is_match(line) {
                        self.key = Key::Ended;
                        dropped = true;
                        continue;
                    }
                    // An encrypted key has an empty line after its headers.
                    if line.trim().is_empty() {
                        dropped = true;
                        continue;
                    }
                }
                // The block was cut short, as when a search prints only its first line.
                self.key = Key::Outside;
            }
            let rest = match patterns.key_begin.find(line) {
                Some(begin) => {
                    out.push_str(&line[..begin.start()]);
                    out.push_str(SECRET_REDACTION);
                    self.count += 1;
                    match patterns.key_end.find(&line[begin.end()..]) {
                        Some(end) => &line[begin.end() + end.end()..],
                        None => {
                            self.key = Key::Begun;
                            &line[line.trim_end_matches(['\n', '\r']).len()..]
                        }
                    }
                }
                None => line,
            };
            let mut rest = std::borrow::Cow::Borrowed(rest);
            for (pattern, value) in &patterns.patterns {
                let replaced = pattern.replace_all(&rest, |found: &Captures<'_>| {
                    let whole = &found[0];
                    let keep = found.name("keep").map_or("", |keep| keep.as_str());
                    let secret = &whole[keep.len()..];
                    let mixed = secret.bytes().any(|b| b.is_ascii_digit())
                        && secret.bytes().any(|b| b.is_ascii_alphabetic());
                    if secret.contains(SECRET_REDACTION)
                        || secret.starts_with("[redacted:")
                        || (*value == Value::Mixed && !mixed)
                    {
                        return whole.to_string();
                    }
                    self.count += 1;
                    let at = if secret.ends_with('@') { "@" } else { "" };
                    format!("{keep}{SECRET_REDACTION}{at}")
                });
                if let std::borrow::Cow::Owned(replaced) = replaced {
                    rest = std::borrow::Cow::Owned(replaced);
                }
            }
            out.push_str(&rest);
        }
        (dropped || self.count > before).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redacted(text: &str) -> String {
        redact_secrets(text).0
    }

    #[test]
    fn values_that_look_like_secrets_are_redacted_and_their_names_stay() {
        let r = SECRET_REDACTION;
        for (text, expected) in [
            ("OPENAI_API_KEY=sk-proj-abcdefghijklmnopqrstuv", format!("OPENAI_API_KEY={r}")),
            ("TOKEN=abcdefgh1234", format!("TOKEN={r}")),
            ("PASSWORD=correct-horse", format!("PASSWORD={r}")),
            ("SMTP_PASS=\"correct horse battery\"", format!("SMTP_PASS=\"{r}\"")),
            ("AWS_SECRET_ACCESS_KEY_OLD='a b c d e f'", format!("AWS_SECRET_ACCESS_KEY_OLD='{r}'")),
            ("export DB_PASSWORD='correct-horse'", format!("export DB_PASSWORD='{r}'")),
            (
                ".env:3:STRIPE_SECRET_KEY=rk_live_0123456789abcdef",
                format!(".env:3:STRIPE_SECRET_KEY={r}"),
            ),
            (
                "DATABASE_URL=postgres://app:hunter2@db/x",
                format!("DATABASE_URL=postgres://app:{r}@db/x"),
            ),
            ("Authorization: Bearer abcdefghij0123456789xyz", format!("Authorization: Bearer {r}")),
            (
                "//registry.npmjs.org/:_authToken=0a1b2c3d-4e5f",
                format!("//registry.npmjs.org/:_authToken={r}"),
            ),
            ("key AKIAIOSFODNN7EXAMPLE used", format!("key {r} used")),
            (
                r#"{"access_token": "a1b2c3d4e5f6", "port": 1}"#,
                format!(r#"{{"access_token": "{r}", "port": 1}}"#),
            ),
            ("api_key: 'abcd1234abcd1234abcd'", format!("api_key: '{r}'")),
            ("ghp_abcdefghijklmnopqrstuvwxyz0123456789", r.to_string()),
        ] {
            assert_eq!(redacted(text), expected, "{text}");
        }
        let (text, count) = redact_secrets("A_TOKEN=abcdefgh1\nB=2\nC_SECRET=abcdefgh2\n");
        assert_eq!((text, count), (format!("A_TOKEN={r}\nB=2\nC_SECRET={r}\n"), 2));
    }

    #[test]
    fn ordinary_output_is_unchanged() {
        for text in [
            "let token: CancellationToken = CancellationToken::new();",
            "pub fn secret(password: &str) -> Result<String>",
            "token_count: usize, max_tokens: 4096",
            "API_KEY=$OPENAI_API_KEY make deploy",
            "API_KEY=<your key here>",
            "API_KEY=\"$OPENAI_API_KEY\" make deploy",
            "CARGO_PKG_KEYWORDS=agent,assistant,tools",
            "OLDPWD=/home/someone/project PWD=/home/someone",
            "TOKENIZER=cl100k_base_encoding",
            "commit 3f786850e387550fdab836ed7e6dc881de23001b",
            "GET http://localhost:3000/@scope/pkg",
            "git@github.com:org/repo.git",
            "\"tokenizer\": \"cl100k_base_encoding\"",
            "PORT=8080\nRUST_LOG=debug,adk=trace\n",
            "test result: ok. 12 passed; 0 failed",
        ] {
            assert_eq!(redact_secrets(text), (text.to_string(), 0));
        }
    }

    const KEY: &str = "-----BEGIN RSA PRIVATE KEY-----\n\
        MIIEowIBAAKCAQEAabcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKL\n\
        MIIEowIBAAKCAQEAabcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKL\n\
        c2hvcnQ=\n-----END RSA PRIVATE KEY-----\n";

    #[test]
    fn a_private_key_is_redacted_whole_and_what_follows_is_not() {
        let r = SECRET_REDACTION;
        assert_eq!(redacted(&format!("before\n{KEY}after\n")), format!("before\n{r}\n\nafter\n"));
        assert_eq!(redact_secrets(KEY).1, 1);
        let numbered: String =
            KEY.lines().enumerate().map(|(n, line)| format!("{:6}\t{line}\n", n + 1)).collect();
        let text = redacted(&format!("{numbered}after\n"));
        assert!(
            !text.contains("MIIE") && !text.contains("c2hv") && text.ends_with("after\n"),
            "{text}"
        );
        let json = KEY.replace('\n', "\\n");
        assert_eq!(redacted(&format!("{{\"k\": \"{json}\"}}")), format!("{{\"k\": \"{r}\\n\"}}"));
        // A search that shows only the first line leaves the lines after it.
        let search = "a.rs:1:-----BEGIN PRIVATE KEY-----\nb.rs:2:fn main() {}\n";
        assert_eq!(redacted(search), format!("a.rs:1:{r}\nb.rs:2:fn main() {{}}\n"));
        // So does the start of a key.
        let head: String = KEY.split_inclusive('\n').take(2).collect();
        let text = redacted(&format!("{head}all tests passed\ndone\n"));
        assert_eq!(text, format!("{r}\nall tests passed\ndone\n"));
    }

    #[test]
    fn a_secret_split_between_reads_is_redacted_at_every_split() {
        let text = format!(
            "one\nGITHUB_TOKEN=abcdefgh12345678\n{KEY}two\r\nlast sk-ant-0123456789abcdefghijkl"
        );
        let whole = redacted(&text);
        assert!(
            !whole.contains("abcdefgh1") && !whole.contains("MIIE") && !whole.contains("sk-ant")
        );
        for at in 0..text.len() {
            let mut redactor = Redactor::default();
            let mut out = redactor.push(&text.as_bytes()[..at]);
            out.extend(redactor.push(&text.as_bytes()[at..]));
            out.extend(redactor.finish());
            assert_eq!(String::from_utf8(out).unwrap(), whole, "split at {at}");
        }
    }

    #[test]
    fn output_without_line_ends_is_not_held_without_bound() {
        let mut redactor = Redactor::default();
        let mut out = Vec::new();
        let long = "word ".repeat(40_000) + "TOKEN=abcdefgh1234 " + &"x".repeat(200_000);
        for chunk in long.as_bytes().chunks(8192) {
            out.extend(redactor.push(chunk));
            assert!(redactor.held.len() <= HELD_MAX + 8192, "{}", redactor.held.len());
        }
        out.extend(redactor.finish());
        assert_eq!(String::from_utf8(out).unwrap(), long.replace("abcdefgh1234", SECRET_REDACTION));
    }

    #[test]
    fn bytes_that_are_not_text_pass_unchanged_when_nothing_is_redacted() {
        let mut redactor = Redactor::default();
        let bytes = [0xFF, 0xFE, b'a', b'\n', 0x80];
        let mut out = redactor.push(&bytes);
        out.extend(redactor.finish());
        assert_eq!(out, bytes);
    }
}
