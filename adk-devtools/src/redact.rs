//! Redaction of secrets in a command's output, before anything shows or keeps it.
//!
//! A file tool refuses a secret file by name; a command prints what it likes, so its output is
//! matched by shape instead: well-known key formats, assignments to variables named like a
//! credential, passwords in URLs, and private-key blocks. A secret with no such shape passes.

use std::sync::OnceLock;

use regex::{Regex, RegexSet};

/// What stands in a command's output for a value that looks like a secret.
///
/// # Example
///
/// ```rust
/// let (text, count) = adk_devtools::redact_command_output("AWS_KEY_ID=AKIAIOSFODNN7EXAMPLE");
/// assert!(text.ends_with(adk_devtools::SECRET_REDACTION));
/// assert_eq!(count, 1);
/// ```
pub const SECRET_REDACTION: &str = "[redacted: secret-pattern]";

/// Each pattern with what makes a match a secret. The group `keep`, where there is one, stays
/// in the text, so a reader still sees which setting was redacted.
const PATTERNS: &[(&str, Rule)] = &[
    (r"\b(?:AKIA|ASIA)[0-9A-Z]{16}", Rule::Shape),
    (r"\bsk-(?:ant-)?[A-Za-z0-9_-]{20,}", Rule::Shape),
    (r"\b(?:[sr]k|whsec)_(?:live_|test_)?[A-Za-z0-9]{16,}", Rule::Shape),
    (r"\bAIza[0-9A-Za-z_-]{35}", Rule::Shape),
    (r"\bya29\.[A-Za-z0-9_-]{20,}", Rule::Shape),
    (r"\bgh[pousr]_[A-Za-z0-9]{36,}", Rule::Shape),
    (r"\bgithub_pat_[A-Za-z0-9_]{22,}", Rule::Shape),
    (r"\bglpat-[A-Za-z0-9_-]{20,}", Rule::Shape),
    (r"\bxox[abeprs]-[A-Za-z0-9-]{10,}", Rule::Shape),
    (r"\b(?:npm|hf)_[A-Za-z0-9]{30,}", Rule::Shape),
    (r"\bSG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}", Rule::Shape),
    (r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}", Rule::Shape),
    (r"(?i)(?P<keep>\bbearer\s+)[A-Za-z0-9._~+/=-]{20,}", Rule::Random),
    // A password in a URL.
    (r#"(?i)(?P<keep>\b[a-z][a-z0-9+.-]*://(?P<name>[^\s:/@"']*):)[^\s@/"']{3,}@"#, Rule::Password),
    // `NAME=value` as `env`, a dotenv file and a shell trace print it, quoted or not.
    (
        r#"(?P<keep>\b(?P<name>[A-Z0-9_]*(?:KEY|SECRET|TOKEN|CREDENTIAL|PASS|PWD)[A-Z0-9_]*)=")[^"\r\n]{8,}"#,
        Rule::Setting,
    ),
    (
        r#"(?P<keep>\b(?P<name>[A-Z0-9_]*(?:KEY|SECRET|TOKEN|CREDENTIAL|PASS|PWD)[A-Z0-9_]*)=')[^'\r\n]{8,}"#,
        Rule::Setting,
    ),
    (
        r#"(?P<keep>\b(?P<name>[A-Z0-9_]*(?:KEY|SECRET|TOKEN|CREDENTIAL|PASS|PWD)[A-Z0-9_]*)=)[^\s"']{8,}"#,
        Rule::Setting,
    ),
    (r#"(?i)(?P<keep>_authToken\s*=\s*["']?)[^\s"'$]{8,}"#, Rule::Shape),
    // Source code assigns and annotates such names too, so here the value must look random.
    (
        r#"(?i)(?P<keep>\b(?:[a-z0-9]+[_-])*(?:api[_-]?key|secret|token|password|passwd|(?:access|private|secret)[_-]?key)\s*[=:]\s*["']?)[A-Za-z0-9_\-/+=.]{16,}"#,
        Rule::Random,
    ),
    (
        r#"(?i)(?P<keep>"(?:[a-z0-9]+[_-]?)*(?P<name>api[_-]?key|secret|token|password|passwd|(?:access|private|secret)[_-]?key)"\s*:\s*")[^"\s]{8,}"#,
        Rule::Random,
    ),
];

/// What makes a match of a pattern a secret.
///
/// A model edits files by the text a command showed it, so a value that source code, a template
/// or a setting may hold has to look like a secret by itself, whatever the name before it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// The shape alone says so, unless it is a template's.
    Shape,
    /// The value holds a run of letters and digits that no word or identifier does, or, where
    /// the name in a JSON object says that it is a secret, a letter and a digit.
    Random,
    /// A password that is not the user's name or a stock one.
    Password,
    /// The variable's name says how much its value has to look like a secret.
    Setting,
}

/// Words before `KEY` in the name of a variable that holds a secret one.
const SECRET_KEYS: &[&str] = &[
    "ACCESS",
    "AES",
    "API",
    "AUTH",
    "DEPLOY",
    "ENC",
    "ENCRYPTION",
    "HMAC",
    "JWT",
    "LICENSE",
    "MASTER",
    "PRIVATE",
    "SECRET",
    "SIGNING",
    "WEBHOOK",
];

/// Last words of a variable's name that say which of several values it holds.
const NAME_SUFFIXES: &[&str] = &[
    "B64",
    "BACKUP",
    "BASE64",
    "CURRENT",
    "DEV",
    "HEX",
    "LIVE",
    "NEW",
    "NEXT",
    "OLD",
    "PREV",
    "PREVIOUS",
    "PRIMARY",
    "PROD",
    "PRODUCTION",
    "SECONDARY",
    "STAGING",
    "TEST",
    "VALUE",
];

/// Values that development setups share.
const STOCK_PASSWORDS: &[&str] = &[
    "admin",
    "guest",
    "minioadmin",
    "pass",
    "passwd",
    "password",
    "postgres",
    "root",
    "secret",
    "test",
];

/// What a template writes where a secret goes.
const PLACEHOLDERS: &[&str] = &[
    "...",
    "change-me",
    "change_me",
    "changeme",
    "dummy",
    "example",
    "placeholder",
    "replace",
    "xxxx",
    "your",
];

impl Rule {
    /// Whether `value`, of the setting or user `name`, is a secret; `after` is what follows it.
    fn is_secret(self, name: &str, value: &str, quoted: bool, after: &str) -> bool {
        let lower = value.to_ascii_lowercase();
        let run = longest_mixed_run(value);
        // Such a word can also turn up in a random value.
        let placeholder = run < 16 && PLACEHOLDERS.iter().any(|word| lower.contains(word));
        match self {
            Self::Shape => !["your-", "your_", "xxxx"].iter().any(|word| lower.contains(word)),
            Self::Random => {
                (run >= 12 || (is_secret_name(name, value) && is_mixed(value) && !is_column(value)))
                    && !placeholder
                    && !is_reference(value, "")
                    && (quoted || !is_call(value, after))
            }
            Self::Password => {
                let value = value.strip_suffix('@').unwrap_or(value);
                value != name
                    && !is_reference(value, "")
                    && value.contains(char::is_alphanumeric)
                    && !STOCK_PASSWORDS.contains(&lower.trim_end_matches('@'))
                    && !placeholder
            }
            Self::Setting => {
                let rest = if quoted { "" } else { after };
                if is_reference(value, rest)
                    || (run < 20 && compiled().path.is_match(value))
                    || placeholder
                    || STOCK_PASSWORDS.contains(&lower.as_str())
                    || !value.contains(char::is_alphanumeric)
                    || (!quoted && (is_call(value, after) || is_member(name, value)))
                {
                    return false;
                }
                match names_secret(name) {
                    Some(true) => true,
                    // A cache key often ends in a digest of what it stands for.
                    Some(false) => {
                        run >= 16
                            && !((run == 40 || run == 64)
                                && value.split(|c: char| !c.is_ascii_alphanumeric()).any(|part| {
                                    part.len() == run && part.bytes().all(|b| b.is_ascii_hexdigit())
                                }))
                    }
                    None => false,
                }
            }
        }
    }
}

/// Whether the variable `name` holds a secret: `Some(true)` when it says so, `Some(false)` when
/// it may, as `SORT_KEY` does, and `None` when a word of it only ends like one, as `MONKEY` does.
fn names_secret(name: &str) -> Option<bool> {
    let mut words: Vec<&str> = name.split('_').filter(|word| !word.is_empty()).collect();
    while words.len() > 1
        && words.last().is_some_and(|word| {
            NAME_SUFFIXES.contains(word) || word.bytes().all(|b| b.is_ascii_digit())
        })
    {
        words.pop();
    }
    let last = *words.last()?;
    let before = words.len().checked_sub(2).map(|at| words[at]);
    let says_so = ["PASSWORD", "PASSWORDS", "PASSWD", "PASSPHRASE", "SECRET", "SECRETS", "TOKEN"]
        .iter()
        .chain(&["CREDENTIAL", "CREDENTIALS"])
        .any(|end| last.ends_with(end))
        || (matches!(last, "PASS" | "PWD") && before.is_some())
        || last
            .strip_suffix("KEYS")
            .or_else(|| last.strip_suffix("KEY"))
            .map(|kind| if kind.is_empty() { before.unwrap_or_default() } else { kind })
            .is_some_and(|kind| SECRET_KEYS.contains(&kind));
    if says_so {
        return Some(true);
    }
    words
        .iter()
        .any(|word| matches!(*word, "KEY" | "KEYS" | "SECRET" | "TOKEN" | "TOKENS" | "PASSWORD"))
        .then_some(false)
}

/// The length of the longest run of ASCII letters and digits in `value` that holds both.
fn longest_mixed_run(value: &str) -> usize {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|run| {
            run.bytes().any(|b| b.is_ascii_digit()) && run.bytes().any(|b| b.is_ascii_alphabetic())
        })
        .map(str::len)
        .max()
        .unwrap_or(0)
}

/// Whether `name`, a key of a JSON object, says that `value` is a secret. A short token may be a
/// page's.
fn is_secret_name(name: &str, value: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("passw")
        || name.ends_with("secret")
        || name.ends_with("key")
        || (name.ends_with("token") && value.len() >= 20)
}

/// Whether `value` holds a letter and a digit.
fn is_mixed(value: &str) -> bool {
    value.contains(char::is_alphabetic) && value.contains(|c: char| c.is_ascii_digit())
}

/// Whether `value` names a password's column or variable, as `password_hash_sha256` does.
fn is_column(value: &str) -> bool {
    value.contains("passw")
        && value.contains('_')
        && value.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Whether `value`, followed by `after`, refers to a value elsewhere: all of it is references
/// ([`references_end`]) or `<what goes here>`, or it begins with `${`, `$(` or `{{`.
///
/// A password may hold any of these characters, so none of them alone says so.
fn is_reference(value: &str, after: &str) -> bool {
    ["${", "$(", "{{"].iter().any(|open| value.starts_with(open))
        || (longest_mixed_run(value) < 12 && references_end(value).is_some())
        || (value.starts_with('<') && compiled().blank.is_match(&joined(value, after)))
}

/// Where the references that `value` begins with end, if nothing else belongs to them: `$NAME`,
/// `$$NAME`, `$env:NAME`, `%NAME%` or `{name}`, or several of them joined by `-_./:`. After them
/// comes the end of `value`, or, as in a URL, a command or a string in source code, `&name=`,
/// `&&`, `|` or a written line end.
fn references_end(value: &str) -> Option<usize> {
    let patterns = compiled();
    let end = patterns.references.find(value)?.end();
    let next = patterns.references_next.find(&value[end..])?;
    // The letter of a written line end would join the name after it.
    Some(if next.as_str().starts_with('\\') { end + next.len() } else { end })
}

/// Whether an unquoted `value` followed by `after` is a call or an index up to its end:
/// `name(…)` or `name[…]`, perhaps with members and more calls after it. The arguments may
/// follow in the next line.
fn is_call(value: &str, after: &str) -> bool {
    let patterns = compiled();
    let Some(name) = patterns.names.find(value) else { return false };
    if longest_mixed_run(name.as_str()) >= 20 {
        return false;
    }
    let text = joined(&value[name.end()..], after);
    let mut rest = text.as_str();
    let mut called = false;
    while rest.starts_with(['(', '[']) {
        let mut depth = 0_usize;
        let closed = rest.char_indices().find_map(|(at, c)| {
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(at + 1)
        });
        let Some(end) = closed else { return rest[1..].trim().is_empty() };
        called = true;
        rest = &rest[end..];
        rest = &rest[patterns.member.find(rest).map_or(0, |member| member.end())..];
    }
    called && patterns.call_end.is_match(rest)
}

/// Whether an unquoted `value` is a path of names that ends with the name of the setting it is
/// for, as in `API_KEY=settings.api_key`.
fn is_member(name: &str, value: &str) -> bool {
    let value = value.trim_end_matches([',', ';', ')', '}']).to_ascii_lowercase();
    let name = name.to_ascii_lowercase();
    let last = value.rsplit(['.', ':', '>']).next().unwrap_or_default();
    last.len() < value.len()
        && (last == name
            || name.ends_with(&format!("_{last}"))
            || last.ends_with(&format!("_{name}")))
        && compiled().names.find(&value).is_some_and(|names| names.end() == value.len())
}

/// `value` and what follows it on its line, up to a length no expression needs.
fn joined(value: &str, after: &str) -> String {
    value.chars().chain(after.chars()).take(1_000).collect()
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

/// What the body of a key holds when all of it is on one line.
const KEY_RUN: &str = r"[A-Za-z0-9+/=]{16,}";

/// One reference to a variable or a placeholder.
const REFERENCE: &str =
    r"(?:\$[Ee]nv:[A-Za-z_]\w*|\$\$?[A-Za-z_]\w*|%[A-Za-z_]\w*%|\{[A-Za-z_]\w*\})";

struct Compiled {
    set: RegexSet,
    patterns: Vec<(Regex, Rule)>,
    key_begin: Regex,
    key_end: Regex,
    key_body: Regex,
    key_last: Regex,
    key_run: Regex,
    references: Regex,
    references_next: Regex,
    blank: Regex,
    path: Regex,
    names: Regex,
    member: Regex,
    call_end: Regex,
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
            patterns: PATTERNS.iter().map(|(pattern, rule)| (regex(pattern), *rule)).collect(),
            key_begin: regex(KEY_BEGIN),
            key_end: regex(KEY_END),
            key_body: regex(KEY_BODY),
            key_last: regex(KEY_LAST),
            key_run: regex(KEY_RUN),
            references: regex(&format!("^{REFERENCE}(?:[-_./:]+{REFERENCE})*[,;)\\]}}]*")),
            references_next: regex(r"^(?:$|\\+[nrt]|&(?:$|&|[\w.-]+=)|\|(?:$|\||[a-z]))"),
            blank: regex(r"^<[A-Za-z][A-Za-z0-9 _.|-]*>[^A-Za-z0-9]*(?:\s|$)"),
            path: regex(r"^(?:~|\.\.?)?/[A-Za-z0-9._~/@+:-]*[,;)\]}]*$"),
            names: regex(r"^[A-Za-z_]\w*(?:(?:\.|::|->)[A-Za-z_]\w*)*"),
            member: regex(r"^\??(?:(?:\.|::|->)[A-Za-z_]\w*)*"),
            call_end: regex(r#"^[,;)\]}?]*(?:[\s"'\\]|$)"#),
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
/// use adk_devtools::redact_command_output;
///
/// let (text, count) = redact_command_output("PORT=8080\nDB_PASSWORD=correct-horse\n");
/// assert_eq!(text, "PORT=8080\nDB_PASSWORD=[redacted: secret-pattern]\n");
/// assert_eq!(count, 1);
/// assert_eq!(redact_command_output("let token: CancellationToken;").1, 0);
/// ```
pub fn redact_command_output(text: &str) -> (String, usize) {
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
            // Source code holds the first line as a string, or both lines around a placeholder.
            let begin = patterns.key_begin.find(line).filter(|begin| {
                let after = &line[begin.end()..];
                match patterns.key_end.find(after) {
                    Some(end) => patterns.key_run.is_match(&after[..end.start()]),
                    None => !after.starts_with(['"', '\'', '`']),
                }
            });
            let rest = match begin {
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
            for (pattern, rule) in &patterns.patterns {
                if let Some(replaced) = self.replace(pattern, *rule, &rest) {
                    rest = std::borrow::Cow::Owned(replaced);
                }
            }
            out.push_str(&rest);
        }
        (dropped || self.count > before).then_some(out)
    }

    /// `text` with each secret that `pattern` finds replaced; `None` when there is none.
    fn replace(&mut self, pattern: &Regex, rule: Rule, text: &str) -> Option<String> {
        let mut out = String::new();
        let mut rest = text;
        let before = self.count;
        while let Some(found) = pattern.captures(rest) {
            let part = |name: &str| found.name(name).map_or("", |part| part.as_str());
            let keep = part("keep");
            let secret = &found[0][keep.len()..];
            let end = found.get(0).map_or(rest.len(), |whole| whole.end());
            let start = end - secret.len();
            if secret.contains(SECRET_REDACTION)
                || secret.starts_with("[redacted:")
                || !rule.is_secret(part("name"), secret, keep.ends_with(['"', '\'']), &rest[end..])
            {
                // What follows a reference in the same value is looked at by itself.
                let end = references_end(secret).map_or(end, |end| start + end);
                out.push_str(&rest[..end]);
                rest = &rest[end..];
                continue;
            }
            self.count += 1;
            out.push_str(&rest[..start]);
            out.push_str(SECRET_REDACTION);
            out.push_str(if secret.ends_with('@') { "@" } else { "" });
            rest = &rest[end..];
        }
        (self.count > before).then(|| out + rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redacted(text: &str) -> String {
        redact_command_output(text).0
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
            ("ENCRYPTION_KEY=correct-horse", format!("ENCRYPTION_KEY={r}")),
            ("DB_PASSWORD=tr0ub4dor3.horse", format!("DB_PASSWORD={r}")),
            ("PGPASSWORD=correct-horse psql", format!("PGPASSWORD={r} psql")),
            ("SERVICE_KEY=Eby8vdM02xNOcqFlqUwJPL", format!("SERVICE_KEY={r}")),
            ("API_TOKEN=Eby8vdM02xYourNOcqFlqUwJPL", format!("API_TOKEN={r}")),
            ("password: hunter2hunter2hunter2", format!("password: {r}")),
            ("redis://:hunter2@cache:6379", format!("redis://:{r}@cache:6379")),
            ("DB_PASSWORD=xK9(dj2#Lm4vQ", format!("DB_PASSWORD={r}")),
            ("DB_PASSWORD=xK9(dj2)#Lm4vQ", format!("DB_PASSWORD={r}")),
            ("DB_PASSWORD=$tr0ngP-ss99xy", format!("DB_PASSWORD={r}")),
            ("DB_PASSWORD=\"$tr0ngP-ss99xy\"", format!("DB_PASSWORD=\"{r}\"")),
            ("DB_PASSWORD=%9fKe2!mmQz71", format!("DB_PASSWORD={r}")),
            ("DB_PASSWORD=[9fKe2!mmQz71", format!("DB_PASSWORD={r}")),
            ("DB_PASSWORD=/9fKe2!mmQz71", format!("DB_PASSWORD={r}")),
            ("DB_PASSWORD=<9fKe2!mmQz71>", format!("DB_PASSWORD={r}")),
            ("DB_PASSWORD=correct.horse.battery", format!("DB_PASSWORD={r}")),
            ("postgres://app:$tr0ngP-ss99@db/x", format!("postgres://app:{r}@db/x")),
            ("postgres://app:%40dmin-99@db/x", format!("postgres://app:{r}@db/x")),
            (r#"{"db_password": "S3cure!Pass#2024"}"#, format!(r#"{{"db_password": "{r}"}}"#)),
            (r#"{"secret": "S3cure!Pass#2024"}"#, format!(r#"{{"secret": "{r}"}}"#)),
            (r#""client_secret": "aB3-dE_f.Gh1-jK""#, format!(r#""client_secret": "{r}""#)),
            (r#""apiKey": "aB3-dE_f.Gh1-jK""#, format!(r#""apiKey": "{r}""#)),
            (r#""access_token": "aB3-dE_f.Gh1-jK_m.No2""#, format!(r#""access_token": "{r}""#)),
            // What stands beside a reference is no part of it.
            ("DB_PASSWORD=$tr0ng&Pass99", format!("DB_PASSWORD={r}")),
            ("DB_PASSWORD=$tr0ng.Pass99", format!("DB_PASSWORD={r}")),
            ("DB_PASSWORD=$env:9fKe2!mm", format!("DB_PASSWORD={r}")),
            ("DB_PASSWORD=$tr0ng|9Pass9", format!("DB_PASSWORD={r}")),
            ("?API_KEY=$API_KEY&API_TOKEN=abcdefgh1", format!("?API_KEY=$API_KEY&API_TOKEN={r}")),
            (
                r#""API_KEY={key}\nDB_PASSWORD=correct-horse""#,
                format!(r#""API_KEY={{key}}\nDB_PASSWORD={r}""#),
            ),
        ] {
            assert_eq!(redacted(text), expected, "{text}");
        }
        let (text, count) = redact_command_output("A_TOKEN=abcdefgh1\nB=2\nC_SECRET=abcdefgh2\n");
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
            "API_KEY=$env:API_KEY; make deploy",
            "\t\tAPI_KEY=$$API_KEY make deploy",
            "TOKEN=\"$HEADER.$PAYLOAD.$SIGNATURE\"",
            "curl \"https://example.org/search?API_KEY=$API_KEY&q=1\"",
            "GITHUB_TOKEN=$GITHUB_TOKEN|| exit 1",
            "API_KEY=$API_KEY&& make deploy",
            "format!(\"API_KEY={key}\\nTOKEN={token}\\n\")",
            "CARGO_PKG_KEYWORDS=agent,assistant,tools",
            "OLDPWD=/home/someone/project PWD=/home/someone",
            "TOKENIZER=cl100k_base_encoding",
            "commit 3f786850e387550fdab836ed7e6dc881de23001b",
            "GET http://localhost:3000/@scope/pkg",
            "git@github.com:org/repo.git",
            "\"tokenizer\": \"cl100k_base_encoding\"",
            "PORT=8080\nRUST_LOG=debug,adk=trace\n",
            "test result: ok. 12 passed; 0 failed",
            "password = hash_password_sha256(plain)",
            "token = self.oauth2_client.access_token",
            "access_token: response.oauth2_token.clone(),",
            "CACHE_KEY=linux-cargo-stable",
            "CACHE_KEY=linux-cargo-3f786850e387550fdab836ed7e6dc881de23001b",
            "SORT_KEY=created_at",
            "SSH_KEY_PATH=/home/me/.ssh/id_ed25519",
            "MONKEY=bananas-in-tree",
            "TOKEN_URL=https://auth.example.org/oauth2/token",
            "client = Client(API_KEY=settings.api_key, SECRET_KEY=os.environ['SECRET'])",
            "const API_KEY = process.env.API_KEY;",
            "SECRET_NAME=projects/one/secrets/db/versions/latest",
            "API_KEY=get_secret(\"prod/key\", region).value,",
            "Client(API_KEY=config.load(path)[\"key\"], SECRET_KEY=settings.secret_key)",
            "    API_KEY=read_key_from_vault(",
            "API_KEY=%OPENAI_API_KEY% make deploy",
            "ADMIN_TOKEN=<personal access token> \\",
            "DB_PASSWORD=/run/secrets/db_password",
            "DB_PASSWORD=********",
            "format!(\"DB_PASSWORD={password}\")",
            "format!(\"postgres://admin:{password}@{host}/prod\")",
            "export OPENAI_API_KEY=\"your-api-key\"",
            "ANTHROPIC_API_KEY=sk-ant-your-key-goes-right-here",
            "DATABASE_URL=postgres://postgres:postgres@localhost:5432/postgres",
            "neo4j://<user>:<password>@<host>",
            "-e POSTGRES_PASSWORD=postgres",
            "Bearer tokens-are-short-lived-by-default",
            "\"nextPageToken\": \"rev-page-2\"",
            "\"password\": \"password_hash_sha256\"",
            "\"secret\": \"$CLIENT_SECRET\", \"api_key\": \"{api_key_v2}\"",
            "const BEGIN: &str = \"-----BEGIN PRIVATE KEY-----\";\nconst LINE: usize = 64;",
            "format!(\"-----BEGIN PRIVATE KEY-----\\n{}\\n-----END PRIVATE KEY-----\\n\", body)",
        ] {
            assert_eq!(redact_command_output(text), (text.to_string(), 0));
        }
    }

    /// A password generator uses every symbol, and none of them makes a value source code.
    #[test]
    fn random_passwords_are_redacted_whatever_symbols_they_hold() {
        const CHARACTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789\
            !#$%&()*+,-./:;<=>?@[\\]^_`{|}~";
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut shown = Vec::new();
        for _ in 0..5_000 {
            let password: String = (0..20)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    char::from(CHARACTERS[(state >> 32) as usize % CHARACTERS.len()])
                })
                .collect();
            if redact_command_output(&format!("DB_PASSWORD={password}")).1 == 0 {
                shown.push(password);
            }
        }
        assert!(shown.len() < 50, "{} of 5000 are shown: {shown:?}", shown.len());
    }

    const KEY: &str = "-----BEGIN RSA PRIVATE KEY-----\n\
        MIIEowIBAAKCAQEAabcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKL\n\
        MIIEowIBAAKCAQEAabcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKL\n\
        c2hvcnQ=\n-----END RSA PRIVATE KEY-----\n";

    #[test]
    fn a_private_key_is_redacted_whole_and_what_follows_is_not() {
        let r = SECRET_REDACTION;
        assert_eq!(redacted(&format!("before\n{KEY}after\n")), format!("before\n{r}\n\nafter\n"));
        assert_eq!(redact_command_output(KEY).1, 1);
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
