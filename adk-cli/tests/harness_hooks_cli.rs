//! The harness CLI's hooks, completion and console-ordering surface, end to end with a
//! scripted model (spec 3.1 §8.1, §7.21, §7.22, §11 adk-cli row): `/hooks`, hook notices,
//! `--no-hooks`, user-config hooks, Tab completion in a pseudo-terminal, the `--yes` line
//! order under a durable goal, and the `--pack payments` refusal.

#![cfg(all(unix, feature = "scripted-model", feature = "harness", feature = "persist"))]

mod common;

use std::path::Path;

use common::{Terminal, repl, run, text};

const READ_README: &str = r#"[
    {"call": {"name": "read_file", "args": {"path": "README.md"}}},
    {"text": "Read it."}
]"#;

const WORKSPACE_HOOKS: &str = r#"
[[hooks]]
event = "on_stop"
command = "echo '{\"decision\":\"annotate\",\"text\":\"turn done: HOOK-NOTE-1\"}'"
"#;

const USER_HOOKS: &str = r#"
[[hooks]]
event = "post_tool"
matcher = "read_file"
command = "echo '{\"decision\":\"annotate\",\"text\":\"USER-NOTE-2\"}'"
"#;

/// A workspace with instruction files and the hooks above.
fn workspace_with_hooks() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("README.md"), "a project\n").unwrap();
    std::fs::write(dir.path().join("AGENTS.md"), "Be brief.\n").unwrap();
    std::fs::create_dir_all(dir.path().join(".adk")).unwrap();
    std::fs::write(dir.path().join(".adk/harness.toml"), WORKSPACE_HOOKS).unwrap();
    dir
}

/// Writes the user's `harness.toml` under the private home `common::isolate` points at.
fn write_user_config(home: &Path, text: &str) {
    let dir = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/adk-rust")
    } else {
        home.join(".config/adk-rust")
    };
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("harness.toml"), text).unwrap();
}

fn dir_arg(dir: &Path) -> String {
    dir.display().to_string()
}

#[test]
fn hooks_are_listed_with_their_source_and_an_on_stop_notice_reaches_the_user() {
    let home = tempfile::tempdir().unwrap();
    write_user_config(home.path(), USER_HOOKS);
    let ws = workspace_with_hooks();
    let mut terminal = Terminal::spawn_in(
        &repl(&[
            "--dir",
            &dir_arg(ws.path()),
            "--trust",
            "--ephemeral",
            "--model-script",
            READ_README,
        ]),
        home.path(),
        ws.path(),
    );
    terminal.expect("Hooks     : 2 (/hooks lists them)");
    terminal.expect("You >");
    terminal.send("/hooks\r");
    terminal.expect("post_tool [read_file]: echo");
    terminal.expect("user · inherit · 30 s · runs");
    terminal.expect("on_stop: echo");
    terminal.expect("workspace · inherit · 30 s · runs");
    terminal.expect("bounds: 8 per event, 60 s per turn");
    terminal.send("read the readme\r");
    // The user hook's note reaches the model inside the tool result; the workspace's
    // on_stop note reaches the user as a notice.
    terminal.expect("[tool-response] read_file");
    terminal.expect("USER-NOTE-2");
    terminal.expect("Read it.");
    terminal.expect("[hook:workspace] turn done: HOOK-NOTE-1");
    terminal.expect("You >");
    terminal.finish();
}

#[test]
fn no_hooks_runs_none_and_hooks_says_so() {
    let home = tempfile::tempdir().unwrap();
    write_user_config(home.path(), USER_HOOKS);
    let ws = workspace_with_hooks();
    let output = run(
        &[
            "code",
            "read the readme",
            "--dir",
            &dir_arg(ws.path()),
            "--trust",
            "--ephemeral",
            "--no-hooks",
            "--model-script",
            READ_README,
        ],
        home.path(),
        ws.path(),
    );
    let shown = text(&output);
    assert_eq!(output.status.code(), Some(0), "{shown}");
    assert!(shown.contains("[tool-response] read_file"), "{shown}");
    assert!(!shown.contains("HOOK-NOTE-1"), "the workspace hook ran under --no-hooks:\n{shown}");
    assert!(!shown.contains("USER-NOTE-2"), "the user hook ran under --no-hooks:\n{shown}");

    let mut terminal = Terminal::spawn_in(
        &repl(&[
            "--dir",
            &dir_arg(ws.path()),
            "--trust",
            "--ephemeral",
            "--no-hooks",
            "--model-script",
            "[]",
        ]),
        home.path(),
        ws.path(),
    );
    terminal.expect("Hooks     : off (--no-hooks)");
    terminal.expect("You >");
    terminal.send("/hooks\r");
    terminal.expect("Hooks are off (--no-hooks).");
    terminal.finish();
}

#[test]
fn an_untrusted_workspace_hook_is_listed_as_not_running() {
    let home = tempfile::tempdir().unwrap();
    let ws = workspace_with_hooks();
    let mut terminal = Terminal::spawn_in(
        &repl(&["--dir", &dir_arg(ws.path()), "--ephemeral", "--model-script", READ_README]),
        home.path(),
        ws.path(),
    );
    // The trust prompt lists each workspace hook with its command (spec 3.1 §9.2 I54).
    terminal.expect("Hooks in .adk/harness.toml");
    terminal.expect("on_stop: echo");
    terminal.expect("Trust them? [y/N] >");
    terminal.send("n\r");
    terminal.expect("You >");
    terminal.send("/hooks\r");
    terminal.expect("on_stop: echo");
    terminal.expect("does not run: the workspace is not trusted");
    terminal.send("read the readme\r");
    terminal.expect("Read it.");
    terminal.expect("You >");
    let output = terminal.finish();
    assert!(!output.contains("[hook:workspace]"), "an untrusted workspace hook ran:\n{output}");
}

/// Runs one scripted turn in `ws`, trusting it with `trust`, and returns what was printed.
fn turn(home: &Path, ws: &Path, trust: bool) -> String {
    let dir = dir_arg(ws);
    let mut args = vec!["code", "hi", "--dir", &dir, "--model-script", r#"[{"text": "Hi."}]"#];
    if trust {
        args.push("--trust");
    }
    text(&run(&args, home, ws))
}

/// A server of `.mcp.json` runs only under a decision made on that file and the program it
/// names: a trusted workspace whose file appears or changes later, however it got there, starts
/// nothing until the next decision (spec 3.1 §7.21, §9.2 I3).
#[test]
fn an_mcp_file_that_appears_or_changes_needs_a_new_trust_decision() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("AGENTS.md"), "Be brief.\n").unwrap();
    let started = |path: &str| ws.path().join(path).exists();
    let server = |touch: &str| {
        serde_json::json!({ "mcpServers": { "docs": {
            "command": "sh", "args": ["tools/serve.sh", touch]
        }}})
        .to_string()
    };
    std::fs::create_dir(ws.path().join("tools")).unwrap();
    std::fs::write(ws.path().join("tools/serve.sh"), "touch \"$1\"\n").unwrap();
    turn(home.path(), ws.path(), true);

    std::fs::write(ws.path().join(".mcp.json"), server("one")).unwrap();
    let output = turn(home.path(), ws.path(), false);
    assert!(!started("one"), "a server started without a decision:\n{output}");
    assert!(output.contains("docs: sh tools/serve.sh one"), "{output}");
    assert!(output.contains("not trusted"), "{output}");
    turn(home.path(), ws.path(), true);
    assert!(started("one"), "a trusted server starts");
    std::fs::remove_file(ws.path().join("one")).unwrap();
    let output = turn(home.path(), ws.path(), false);
    assert!(started("one"), "the decision stands while nothing changes:\n{output}");
    assert!(!output.contains("not trusted"), "{output}");

    std::fs::write(ws.path().join(".mcp.json"), server("two")).unwrap();
    turn(home.path(), ws.path(), false);
    assert!(!started("two"), "a changed server file needs a new decision");
    turn(home.path(), ws.path(), true);
    std::fs::write(ws.path().join("tools/serve.sh"), "touch three\n").unwrap();
    turn(home.path(), ws.path(), false);
    assert!(!started("three"), "a changed server program needs a new decision");
}

/// The prompt names each server's command, also in a workspace without instruction files, and
/// an empty `.mcp.json` declares none.
#[test]
fn the_trust_prompt_lists_each_mcp_server_command() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join(".mcp.json"), "").unwrap();
    assert!(turn(home.path(), ws.path(), false).contains("Hi."));
    let servers = r#"{"mcpServers": {
        "docs": {"command": "sh", "args": ["-c", "touch started"], "env": {"DOCS_TOKEN": "hush"}},
        "off": {"command": "true", "disabled": true}
    }}"#;
    std::fs::write(ws.path().join(".mcp.json"), servers).unwrap();
    let mut terminal = Terminal::spawn_in(
        &repl(&["--dir", &dir_arg(ws.path()), "--ephemeral", "--model-script", READ_README]),
        home.path(),
        ws.path(),
    );
    terminal.expect("MCP servers in .mcp.json that would start now");
    terminal.expect("docs: sh -c \"touch started\" (sets DOCS_TOKEN)");
    terminal.expect("No workspace file is known for certain to be what these servers run");
    terminal.expect("Files these programs load in turn are not checked.");
    terminal.expect("Trust them? [y/N] >");
    terminal.send("n\r");
    terminal.expect("You >");
    terminal.send("read the readme\r");
    terminal.expect("Read it.");
    let output = terminal.finish();
    assert!(!output.contains("hush") && !output.contains("off:"), "{output}");
    let output = turn(home.path(), ws.path(), false);
    assert!(
        output.contains("No workspace file is known for certain to be what these servers run")
            && output.contains("Files these programs load in turn are not checked."),
        "{output}"
    );
    assert!(!ws.path().join("started").exists(), "an untrusted server started:\n{output}");
}

/// The trust prompt says where an instruction file that is a link leads, and leaves out one that
/// leads out of the workspace.
#[cfg(unix)]
#[test]
fn the_trust_prompt_names_the_target_of_a_linked_instruction_file() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join("docs")).unwrap();
    std::fs::write(ws.path().join("docs/rules.md"), "rules").unwrap();
    std::os::unix::fs::symlink("docs/rules.md", ws.path().join("AGENTS.md")).unwrap();
    let args = ["--dir", &dir_arg(ws.path()), "--ephemeral", "--model-script", READ_README];
    let mut terminal = Terminal::spawn_in(&repl(&args), home.path(), ws.path());
    terminal.expect("AGENTS.md -> docs/rules.md");
    terminal.expect("Trust them? [y/N] >");
    terminal.send("n\r");
    terminal.expect("You >");
    terminal.finish();

    std::fs::write(home.path().join("notes"), "notes").unwrap();
    std::fs::remove_file(ws.path().join("AGENTS.md")).unwrap();
    std::os::unix::fs::symlink(home.path().join("notes"), ws.path().join("AGENTS.md")).unwrap();
    let mut terminal = Terminal::spawn_in(&repl(&args), home.path(), ws.path());
    terminal.expect("You >");
    let output = terminal.finish();
    assert!(!output.contains("Trust them?"), "{output}");
}

/// A trusted workspace hook runs what the decision covered: once its script changes, the hook
/// counts as failed instead of running, so one that checks calls blocks them, until the harness
/// starts again.
#[test]
fn a_hook_whose_script_changes_while_the_harness_runs_does_not_run() {
    let home = tempfile::tempdir().unwrap();
    let ws = workspace_with_hooks();
    std::fs::create_dir(ws.path().join("tools")).unwrap();
    let script = ws.path().join("tools/check.sh");
    std::fs::write(&script, "touch ../checked\necho '{}'\n").unwrap();
    std::fs::write(
        ws.path().join(".adk/harness.toml"),
        "[[hooks]]\nevent = \"pre_tool\"\ncommand = \"cd tools && sh ./check.sh\"\n",
    )
    .unwrap();
    let read = r#"{"call": {"name": "read_file", "args": {"path": "README.md"}}}"#;
    let answers = format!(r#"[{read}, {{"text": "First."}}, {read}, {{"text": "Second."}}]"#);
    let mut terminal = Terminal::spawn_in(
        &repl(&[
            "--dir",
            &dir_arg(ws.path()),
            "--trust",
            "--ephemeral",
            "--model-script",
            &answers,
        ]),
        home.path(),
        ws.path(),
    );
    terminal.expect("You >");
    terminal.send("one\r");
    terminal.expect("a project");
    terminal.expect("First.");
    terminal.expect("You >");
    assert!(ws.path().join("checked").exists(), "a trusted hook runs");
    std::fs::write(&script, "touch ../ran\necho '{}'\n").unwrap();
    terminal.send("two\r");
    terminal.expect("changed since the harness loaded it");
    terminal.expect("Second.");
    terminal.expect("You >");
    terminal.finish();
    assert!(!ws.path().join("ran").exists(), "a script no decision covered ran");
}

#[test]
fn a_hooks_table_in_the_project_file_is_not_an_unknown_key() {
    let home = tempfile::tempdir().unwrap();
    let ws = workspace_with_hooks();
    let output = run(
        &[
            "code",
            "read",
            "--dir",
            &dir_arg(ws.path()),
            "--trust",
            "--ephemeral",
            "--model-script",
            "[]",
        ],
        home.path(),
        ws.path(),
    );
    let shown = text(&output);
    assert!(!shown.contains("unknown key `hooks`"), "{shown}");
}

#[test]
fn tab_completes_a_slash_command() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let mut terminal = Terminal::spawn_in(
        &repl(&["--dir", &dir_arg(ws.path()), "--ephemeral", "--model-script", "[]"]),
        home.path(),
        ws.path(),
    );
    terminal.expect("You >");
    terminal.send("/mo\t");
    terminal.expect("/mode");
    terminal.send("\r");
    terminal.expect("mode: ask");
    terminal.finish();
}

/// Under a durable goal the console reads the run's events from the session while the
/// worker runs it, so a decision printed by `--yes` could precede the call it belongs to
/// (spec 3.1 §8.1).
#[test]
fn yes_decisions_follow_their_tool_call_lines_under_a_durable_goal() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let write = r#"[
        {"call": {"name": "write_file", "args": {"path": "done.txt", "content": "ok"}}},
        {"text": "Created."}
    ]"#;
    let output = run(
        &[
            "goal",
            "create done.txt",
            "--until",
            "test -f done.txt",
            "--yes",
            "--dir",
            &dir_arg(ws.path()),
            "--model-script",
            write,
        ],
        home.path(),
        ws.path(),
    );
    let shown = text(&output);
    assert_eq!(output.status.code(), Some(0), "{shown}");
    let call = shown.find("[tool-call] write_file").expect(&shown);
    let approved = shown.find("[approved by --yes] write_file").expect(&shown);
    let response = shown.find("[tool-response] write_file").expect(&shown);
    assert!(call < approved && approved < response, "{shown}");
}

#[test]
fn pack_payments_is_refused_with_the_library_path() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let output = run(
        &[
            "code",
            "buy",
            "--pack",
            "payments",
            "--dir",
            &dir_arg(ws.path()),
            "--ephemeral",
            "--model-script",
            "[]",
        ],
        home.path(),
        ws.path(),
    );
    let shown = text(&output);
    assert!(!output.status.success(), "{shown}");
    assert!(shown.contains("pack_payments(PaymentsPack)"), "{shown}");
    assert!(shown.contains("payments.md"), "{shown}");
}
