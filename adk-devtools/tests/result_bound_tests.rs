//! `read_file`, `grep` and `glob` results stay within the workspace's result bound.

use std::sync::Arc;

use adk_core::{Tool, ToolContext};
use adk_devtools::{GlobTool, GrepTool, INLINE_RESULT_BYTES, ReadFileTool, Workspace};
use serde_json::{Value, json};

mod common;
use common::TestCtx;

async fn run(tool: impl Tool, args: Value) -> Value {
    let ctx: Arc<dyn ToolContext> = Arc::new(TestCtx);
    tool.execute(ctx, args).await.expect("the call must succeed")
}

/// The bytes a result takes as JSON, as the provider receives it.
fn json_bytes(result: &Value) -> usize {
    serde_json::to_vec(result).unwrap().len()
}

/// The text before a cut marker and the bytes the marker names as left out.
fn split_marker(text: &str) -> (&str, usize) {
    let (kept, marker) = text.split_once("…[").expect("the cut must be marked");
    let left = marker.split_once(" bytes left out]").expect("the marker names the bytes").0;
    (kept, left.parse().unwrap())
}

#[tokio::test]
async fn grep_over_long_lines_keeps_whole_matches_within_the_bound() {
    let dir = tempfile::tempdir().unwrap();
    let lines: Vec<String> =
        (1..=300).map(|n| format!("needle {n:04} {}", "x".repeat(985))).collect();
    std::fs::write(dir.path().join("long.txt"), lines.join("\n")).unwrap();

    let result = run(GrepTool::new(Workspace::new(dir.path())), json!({"pattern": "needle"})).await;

    assert!(json_bytes(&result) <= INLINE_RESULT_BYTES, "{} bytes", json_bytes(&result));
    let count = result["count"].as_u64().unwrap() as usize;
    assert!(count > 50 && count < 300, "{count} matches kept");
    let expected: Vec<String> = lines[..count]
        .iter()
        .enumerate()
        .map(|(n, line)| format!("long.txt:{}: {line}", n + 1))
        .collect();
    assert_eq!(result["matches"], json!(expected), "whole matches, in order");
    assert_eq!((&result["truncated"], &result["total_matches"]), (&json!(true), &json!(300)));
    let hint = result["hint"].as_str().unwrap();
    assert!(hint.starts_with(&format!("Showing {count} of 300 matching lines")), "{hint}");
    assert!(hint.contains("Narrow the pattern"), "{hint}");
}

#[tokio::test]
async fn grep_clips_an_overlong_line_between_characters() {
    let dir = tempfile::tempdir().unwrap();
    // Each line is 3,007 bytes: `needle ` and 1,000 three-byte characters.
    let line = format!("needle {}", "€".repeat(1_000));
    std::fs::write(dir.path().join("wide.txt"), format!("{line}\n").repeat(200)).unwrap();

    let result = run(GrepTool::new(Workspace::new(dir.path())), json!({"pattern": "needle"})).await;

    assert!(json_bytes(&result) <= INLINE_RESULT_BYTES, "{} bytes", json_bytes(&result));
    assert_eq!(result["total_matches"], json!(200));
    let matches = result["matches"].as_array().unwrap();
    assert!(!matches.is_empty() && matches.len() < 200, "{} matches kept", matches.len());
    // 2,000 bytes keep `needle ` and 664 characters (1,999 bytes); the rest is left out.
    let clipped = format!("needle {}…[1008 bytes left out]", "€".repeat(664));
    for (n, found) in matches.iter().enumerate() {
        assert_eq!(found, &json!(format!("wide.txt:{}: {clipped}", n + 1)));
    }
}

#[tokio::test]
async fn grep_reports_how_many_lines_matched_past_the_count_cap() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("many.txt"), "hit\n".repeat(600)).unwrap();
    std::fs::write(dir.path().join("exact.txt"), "mark\n".repeat(500)).unwrap();
    let ws = Workspace::new(dir.path());

    let capped = run(GrepTool::new(ws.clone()), json!({"pattern": "hit"})).await;
    assert_eq!(
        (&capped["count"], &capped["total_matches"], &capped["truncated"]),
        (&json!(500), &json!(600), &json!(true))
    );
    assert!(capped["hint"].as_str().unwrap().starts_with("Showing 500 of 600 matching lines"));

    let exact = run(GrepTool::new(ws), json!({"pattern": "mark"})).await;
    assert_eq!((&exact["count"], &exact["truncated"]), (&json!(500), &json!(false)));
    assert!(exact.get("hint").is_none() && exact.get("total_matches").is_none());
}

#[tokio::test]
async fn glob_over_long_paths_keeps_whole_paths_within_the_workspace_bound() {
    let dir = tempfile::tempdir().unwrap();
    let mut names: Vec<String> =
        (0..100).map(|n| format!("{n:03}_{}.txt", "p".repeat(60))).collect();
    names.sort();
    for name in &names {
        std::fs::write(dir.path().join(name), "").unwrap();
    }
    let ws = Workspace::new(dir.path()).max_output_bytes(4_000);

    let result = run(GlobTool::new(ws), json!({"pattern": "*.txt"})).await;

    assert!(json_bytes(&result) <= 4_000, "{} bytes", json_bytes(&result));
    let count = result["count"].as_u64().unwrap() as usize;
    assert!(count > 10 && count < 100, "{count} paths kept");
    assert_eq!(result["matches"], json!(names[..count]), "whole paths, in order");
    assert_eq!((&result["truncated"], &result["total_matches"]), (&json!(true), &json!(100)));
    let hint = result["hint"].as_str().unwrap();
    assert!(hint.starts_with(&format!("Showing {count} of 100 matching paths")), "{hint}");
}

#[tokio::test]
async fn reading_one_enormous_line_returns_its_start() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("one.txt"), "a".repeat(1_000_000)).unwrap();

    let result =
        run(ReadFileTool::new(Workspace::new(dir.path())), json!({"path": "one.txt"})).await;

    assert!(json_bytes(&result) <= INLINE_RESULT_BYTES, "{} bytes", json_bytes(&result));
    assert_eq!(
        (&result["truncated"], &result["returned_lines"], &result["total_lines"]),
        (&json!(true), &json!(1), &json!(1))
    );
    let content = result["content"].as_str().unwrap();
    let line = content.strip_prefix("     1\t").expect("the line keeps its number");
    assert!(line.ends_with(" bytes left out]\n"), "the marker closes the line");
    let (kept, left) = split_marker(line);
    assert!(kept.len() > 100_000 && kept.bytes().all(|byte| byte == b'a'), "{}", kept.len());
    assert_eq!(kept.len() + left, 1_000_000, "every byte not shown is counted");
    let hint = result["hint"].as_str().unwrap();
    assert!(hint.contains("Line 1 is longer than that"), "{hint}");
    assert!(!hint.contains("offset"), "no line follows: {hint}");
}

#[tokio::test]
async fn reading_a_multi_byte_line_cuts_between_characters() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("euro.txt"), "€".repeat(400_000)).unwrap();
    let ws = Workspace::new(dir.path()).max_output_bytes(10_000);

    let result = run(ReadFileTool::new(ws), json!({"path": "euro.txt"})).await;

    assert!(json_bytes(&result) <= 10_000, "{} bytes", json_bytes(&result));
    let line = result["content"].as_str().unwrap().strip_prefix("     1\t").unwrap();
    let (kept, left) = split_marker(line);
    assert!(!kept.is_empty() && kept.chars().all(|c| c == '€'), "{kept}");
    assert_eq!(kept.len() + left, 1_200_000, "every byte not shown is counted");
}

#[tokio::test]
async fn reading_a_long_file_keeps_whole_lines_and_names_the_next_offset() {
    let dir = tempfile::tempdir().unwrap();
    let text: String = (1..=5_000).map(|n| format!("line {n:05} {}\n", "y".repeat(39))).collect();
    std::fs::write(dir.path().join("long.txt"), &text).unwrap();
    let ws = Workspace::new(dir.path());

    let first = run(ReadFileTool::new(ws.clone()), json!({"path": "long.txt"})).await;

    assert!(json_bytes(&first) <= INLINE_RESULT_BYTES, "{} bytes", json_bytes(&first));
    let shown = first["returned_lines"].as_u64().unwrap() as usize;
    assert!(shown > 1_000 && shown < 5_000, "{shown} lines");
    let expected: String = text
        .lines()
        .take(shown)
        .enumerate()
        .map(|(n, line)| format!("{:>6}\t{line}\n", n + 1))
        .collect();
    assert_eq!(first["content"], json!(expected), "whole lines from the start");
    assert_eq!((&first["truncated"], &first["total_lines"]), (&json!(true), &json!(5_000)));
    let next = shown + 1;
    let hint = first["hint"].as_str().unwrap();
    assert!(hint.contains(&format!("Lines 1-{shown} are shown")), "{hint}");
    assert!(hint.contains(&format!("offset {next}")), "{hint}");

    let rest = run(ReadFileTool::new(ws), json!({"path": "long.txt", "offset": next})).await;
    let continued = rest["content"].as_str().unwrap();
    assert!(continued.starts_with(&format!("{next:>6}\tline {next:05} ")), "{}", &continued[..20]);
}

#[tokio::test]
async fn results_within_the_bound_are_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "alpha\nbeta\n").unwrap();
    let ws = Workspace::new(dir.path());

    let read = run(ReadFileTool::new(ws.clone()), json!({"path": "notes.txt"})).await;
    assert_eq!(
        read,
        json!({
            "path": "notes.txt",
            "content": "     1\talpha\n     2\tbeta\n",
            "total_lines": 2,
            "returned_lines": 2,
        })
    );

    let grep = run(GrepTool::new(ws.clone()), json!({"pattern": "beta"})).await;
    assert_eq!(
        grep,
        json!({ "pattern": "beta", "matches": ["notes.txt:2: beta"], "count": 1, "truncated": false })
    );

    let glob = run(GlobTool::new(ws), json!({"pattern": "*.txt"})).await;
    assert_eq!(
        glob,
        json!({ "pattern": "*.txt", "matches": ["notes.txt"], "count": 1, "truncated": false })
    );
}
