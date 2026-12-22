//! `grep` — regex content search across workspace files.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use adk_core::{Result, Tool, ToolContext};
use async_trait::async_trait;
use regex::Regex;
use serde_json::{Value, json};
use walkdir::WalkDir;

use crate::error::DevToolError;
use crate::tools::bound::{self, LINE_BYTES};
use crate::tools::read::require_str;
use crate::tools::search::off_runtime;
use crate::workspace::Workspace;

const MAX_MATCHES: usize = 500;
const MAX_FILE_BYTES: u64 = 5 * 1_048_576;
const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".venv", "dist", "build"];

/// Searches file contents for a regular expression, returning `path:line: text`
/// matches. Skips common build/VCS directories, binary/oversized files and files
/// matching the workspace's exclusion patterns ([`Workspace::exclude_globs`]). A file with more
/// than one hard link is not searched, as `read_file` does not read it, since another link to
/// it can lie outside the workspace; `skipped_hard_linked` says how many there were.
///
/// The result carries at most 500 matches and [`INLINE_RESULT_BYTES`](crate::INLINE_RESULT_BYTES)
/// bytes as JSON, or [`Workspace::max_output_bytes`] when that is smaller. A cut result keeps
/// whole matches from the start, each line clipped to its first 2,000 bytes, and adds
/// `truncated: true`, `total_matches` and a `hint` to narrow the search.
pub struct GrepTool {
    workspace: Workspace,
}

impl GrepTool {
    /// Create a `grep` tool bound to `workspace`.
    pub fn new(workspace: Workspace) -> Self {
        Self { workspace }
    }
}

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    /// Searches the workspace on disk.
    fn egress(&self, _args: &serde_json::Value) -> adk_core::egress::ToolEgress {
        adk_core::egress::ToolEgress::None
    }

    fn description(&self) -> &str {
        "Search file contents for a regular expression. Returns matching lines as \
         'path:line: text'. Optionally restrict to a sub-path and/or a glob over file names."
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regular expression to search for." },
                "path": { "type": "string", "description": "Optional sub-directory to search within." },
                "glob": { "type": "string", "description": "Optional glob over file names, e.g. '*.rs'." },
                "case_insensitive": { "type": "boolean", "description": "Case-insensitive match (default false)." }
            },
            "required": ["pattern"]
        }))
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        let pattern = require_str(&args, "pattern")?;
        let case_insensitive =
            args.get("case_insensitive").and_then(Value::as_bool).unwrap_or(false);
        let name_glob = args
            .get("glob")
            .and_then(Value::as_str)
            .map(glob::Pattern::new)
            .transpose()
            .map_err(|e| DevToolError::Other(format!("invalid glob: {e}")))?;

        let re = regex::RegexBuilder::new(&pattern)
            .case_insensitive(case_insensitive)
            .build()
            .map_err(|e| DevToolError::Other(format!("invalid regex: {e}")))?;

        let base = match args.get("path").and_then(Value::as_str) {
            Some(sub) => self.workspace.resolve(sub)?,
            None => self.workspace.root().to_path_buf(),
        };

        let max_bytes = bound::result_limit(&self.workspace);
        let ws = self.workspace.clone();
        let Found { matches, total, linked } =
            off_runtime(move |stop| search(&base, &re, name_glob.as_ref(), &ws, max_bytes, stop))
                .await?;
        // The result says how many files were left out, so no match does not read as absence.
        let max_bytes = if linked > 0 { max_bytes.saturating_sub(64) } else { max_bytes };
        let with_skipped = |mut result: Value| {
            if linked > 0 {
                result["skipped_hard_linked"] = json!(linked);
            }
            result
        };

        if total == matches.len() && matches.iter().all(|found| found.text.len() == found.len) {
            let whole: Vec<String> =
                matches.iter().map(|found| format!("{}{}", found.location, found.text)).collect();
            let result = with_skipped(json!({
                "pattern": pattern,
                "matches": whole,
                "count": whole.len(),
                "truncated": false,
            }));
            if bound::json_len(&result) <= max_bytes {
                return Ok(result);
            }
        }
        let clipped = matches
            .iter()
            .map(|found| {
                if found.len <= LINE_BYTES {
                    return format!("{}{}", found.location, found.text);
                }
                let mut end = LINE_BYTES.min(found.text.len());
                while !found.text.is_char_boundary(end) {
                    end -= 1;
                }
                format!(
                    "{}{}…[{} bytes left out]",
                    found.location,
                    &found.text[..end],
                    found.len - end
                )
            })
            .collect();
        Ok(with_skipped(bound::cut_list(&pattern, clipped, total, max_bytes, |shown| {
            format!(
                "Showing {shown} of {total} matching lines: a grep result holds at most \
                 {MAX_MATCHES} lines and {max_bytes} bytes, and a cut result shows the first \
                 {LINE_BYTES} bytes of each line. Narrow the pattern, or pass `path` or `glob` \
                 to search fewer files."
            )
        })))
    }
}

/// One matching line.
struct Match {
    /// `path:line: `.
    location: String,
    /// The line without trailing whitespace, or its first `LINE_BYTES` bytes once the
    /// matches before it outgrew the result.
    text: String,
    /// The bytes of the whole line without trailing whitespace.
    len: usize,
}

/// The first `MAX_MATCHES` matching lines, and how many lines matched in all.
struct Found {
    matches: Vec<Match>,
    total: usize,
    /// How many files were left out for having more than one hard link.
    linked: usize,
}

fn search(
    base: &std::path::Path,
    re: &Regex,
    name_glob: Option<&glob::Pattern>,
    ws: &Workspace,
    max_bytes: usize,
    stop: &AtomicBool,
) -> Found {
    let mut matches = Vec::new();
    let mut total = 0;
    let mut linked = 0;
    // Once the matches kept whole outgrow `max_bytes` the result is cut, so later lines are
    // kept only as far as a cut result shows them.
    let mut kept_bytes = 0;
    let walker = WalkDir::new(base).into_iter().filter_entry(|e| {
        !e.file_name().to_str().map(|n| SKIP_DIRS.contains(&n)).unwrap_or(false)
            && !ws.is_excluded(e.path())
    });

    for entry in walker.filter_map(std::result::Result::ok) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if let Some(g) = name_glob {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !g.matches(name) {
                continue;
            }
        }
        if entry.metadata().map(|m| m.len() > MAX_FILE_BYTES).unwrap_or(true) {
            continue;
        }
        let contents = match ws.read_unless_linked(path) {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(_links)) => {
                linked += 1;
                continue;
            }
            Err(_) => continue,
        };
        let Ok(contents) = String::from_utf8(contents) else {
            continue; // skip binary / non-utf8
        };
        let display = ws.display(path);
        for (idx, line) in contents.lines().enumerate() {
            if !re.is_match(line) {
                continue;
            }
            total += 1;
            if matches.len() >= MAX_MATCHES {
                continue;
            }
            let location = format!("{display}:{}: ", idx + 1);
            let line = line.trim_end();
            kept_bytes += bound::json_str_len(&location) + bound::json_str_len(line);
            let mut end = line.len();
            if kept_bytes > max_bytes {
                end = LINE_BYTES.min(end);
                while !line.is_char_boundary(end) {
                    end -= 1;
                }
            }
            matches.push(Match { location, text: line[..end].to_string(), len: line.len() });
        }
    }
    Found { matches, total, linked }
}
