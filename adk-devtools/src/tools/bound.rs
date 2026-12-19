//! The byte bound on `read_file`, `grep` and `glob` results, which a provider receives whole
//! in the next request.

use serde_json::{Value, json};

use crate::tools::output::INLINE_OUTPUT_CHARS;
use crate::workspace::Workspace;

/// The most bytes a `read_file`, `grep` or `glob` result takes as JSON: 120,000, what the
/// [`INLINE_OUTPUT_CHARS`](crate::INLINE_OUTPUT_CHARS) characters of a `bash` result take at
/// four bytes each. A workspace whose
/// [`max_output_bytes`](crate::Workspace::max_output_bytes) is smaller bounds them by that
/// instead.
///
/// A result within the bound is returned whole. A longer one keeps whole lines, matches or
/// paths from the start, clips a line too long to show, sets `truncated: true` and carries a
/// `hint` naming how to continue; `grep` and `glob` add `total_matches`.
///
/// # Example
///
/// ```rust
/// assert_eq!(adk_devtools::INLINE_RESULT_BYTES, 120_000);
/// assert_eq!(adk_devtools::INLINE_RESULT_BYTES, adk_devtools::INLINE_OUTPUT_CHARS * 4);
/// ```
pub const INLINE_RESULT_BYTES: usize = INLINE_OUTPUT_CHARS * 4;

/// The most bytes of a matching line a cut `grep` result shows.
pub(crate) const LINE_BYTES: usize = 2_000;

/// The most bytes one result in `workspace` takes as JSON.
pub(crate) fn result_limit(workspace: &Workspace) -> usize {
    workspace.max_output().min(INLINE_RESULT_BYTES)
}

/// Counts the bytes written through it.
struct Counter(usize);

impl std::io::Write for Counter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The bytes `value` takes as compact JSON.
pub(crate) fn json_len(value: &Value) -> usize {
    let mut counter = Counter(0);
    // A writer that never fails gives a `Value` no way to fail serialization.
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

/// The bytes `text` takes as a JSON string, its quotes included.
pub(crate) fn json_str_len(text: &str) -> usize {
    let mut counter = Counter(0);
    let _ = serde_json::to_writer(&mut counter, text);
    counter.0
}

/// A `grep` or `glob` result cut to `max_bytes`: whole `items` from the start, `truncated:
/// true`, `total_matches` and the hint `hint` writes for the number of items kept.
///
/// The fields around the items are sized with every item counted, so a smaller count and the
/// hint that names it take no more room.
pub(crate) fn cut_list(
    pattern: &str,
    items: Vec<String>,
    total: usize,
    max_bytes: usize,
    hint: impl Fn(usize) -> String,
) -> Value {
    let result = |count: usize, matches: &[String]| {
        json!({
            "pattern": pattern,
            "matches": matches,
            "count": count,
            "truncated": true,
            "total_matches": total,
            "hint": hint(count),
        })
    };
    let mut room = max_bytes.saturating_sub(json_len(&result(items.len(), &[])));
    let mut kept = Vec::new();
    for item in items {
        let cost = json_str_len(&item) + usize::from(!kept.is_empty());
        if cost > room {
            break;
        }
        room -= cost;
        kept.push(item);
    }
    result(kept.len(), &kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_match_serialized_json() {
        for text in ["", "plain", "quote \" and \\ slash", "tab\tnew\nline\u{1}", "€ and 🦀"] {
            assert_eq!(json_str_len(text), serde_json::to_string(text).unwrap().len(), "{text}");
        }
        let value = json!({ "matches": ["a", "€"], "count": 2 });
        assert_eq!(json_len(&value), serde_json::to_vec(&value).unwrap().len());
    }

    #[test]
    fn a_cut_list_keeps_whole_items_within_the_bound() {
        let items: Vec<String> = (0..100).map(|n| format!("src/file_{n:03}.rs")).collect();
        let hint = |shown: usize| format!("{shown} of 100 shown");

        let cut = cut_list("**/*.rs", items.clone(), 100, 600, hint);

        assert!(json_len(&cut) <= 600, "{}", json_len(&cut));
        let count = cut["count"].as_u64().unwrap() as usize;
        assert!(count > 20 && count < 100, "{count}");
        assert_eq!(cut["matches"], json!(items[..count]));
        assert_eq!(cut["hint"], json!(format!("{count} of 100 shown")));
        assert_eq!(
            (cut["truncated"].clone(), cut["total_matches"].clone()),
            (json!(true), json!(100))
        );
    }

    #[test]
    fn a_bound_smaller_than_the_fields_keeps_no_item() {
        let cut = cut_list("*", vec!["a".to_string()], 1, 10, |shown: usize| shown.to_string());
        assert_eq!(cut["matches"], json!([]));
        assert_eq!(cut["total_matches"], json!(1));
    }
}
