//! What stops `adk-rust goal`, end to end with a scripted model: its iterations, its budget
//! and the loop guard, each continued by `--resume`; and the kernel it reaches at `--home` or
//! at `[kernel] home` of the user config.
//!
//! ```sh
//! cargo nextest run -p adk-cli --features scripted-model --test goal_limits
//! ```

#![cfg(all(unix, feature = "scripted-model", feature = "harness", feature = "persist"))]

mod common;

use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::text;

/// A home with no provider configured, and a workspace.
struct Place {
    home: tempfile::TempDir,
    ws: tempfile::TempDir,
}

impl Place {
    fn new() -> Self {
        let place = Self { home: tempfile::tempdir().unwrap(), ws: tempfile::tempdir().unwrap() };
        std::fs::write(place.ws.path().join("README.md"), "a project\n").unwrap();
        place
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_adk-rust"));
        command.args(args).current_dir(self.ws.path()).stdin(Stdio::null());
        common::isolate(&mut command, self.home.path());
        for key in ["ANTHROPIC_API_KEY", "GOOGLE_API_KEY", "GEMINI_API_KEY", "OPENAI_API_KEY"] {
            command.env_remove(key);
        }
        command
    }

    /// `adk-rust goal "create done.txt" --until UNTIL` with `script` as its model, if any.
    fn goal(&self, until: &str, script: Option<&str>, flags: &[&str]) -> Output {
        let mut args = vec!["goal", "create done.txt", "--until", until, "--mode", "auto", "--yes"];
        if let Some(script) = script {
            args.extend(["--model-script", script]);
        }
        args.extend(flags);
        self.command(&args).output().expect("adk-rust runs")
    }

    fn lines(&self, file: &str) -> usize {
        std::fs::read_to_string(self.ws.path().join(file)).unwrap_or_default().lines().count()
    }
}

const UNTIL: &str = "test -f done.txt";
const FINISH: &str = r#"[
    {"call": {"name": "write_file", "args": {"path": "done.txt", "content": "ok"}}},
    {"text": "Created."}
]"#;

/// `--resume` without `--max-iters` keeps the cap the goal was started with.
#[test]
fn a_resumed_goal_keeps_its_own_iteration_cap() {
    let place = Place::new();
    let refused = r#"[{"refusal": "Not now."}]"#;
    let first = place.goal(UNTIL, Some(refused), &["--max-iters", "12"]);
    assert_eq!(first.status.code(), Some(1), "{}", text(&first));

    // The first check of the resumed goal fails and names the cap; the second passes.
    let slow = r#"[
        {"text": "Not yet."},
        {"call": {"name": "write_file", "args": {"path": "done.txt", "content": "ok"}}},
        {"text": "Created."}
    ]"#;
    let second = place.goal(UNTIL, Some(slow), &["--resume"]);
    let shown = text(&second);
    assert_eq!(second.status.code(), Some(0), "{shown}");
    assert!(shown.contains("on iteration 1 of 12"), "{shown}");
}

/// A goal that used up its iterations needs `--max-iters` to go on, whatever its cap was.
#[test]
fn an_exhausted_goal_resumes_only_with_more_iterations() {
    let place = Place::new();
    let first = place.goal(UNTIL, Some(r#"[{"text": "Thinking."}]"#), &["--max-iters", "1"]);
    assert_eq!(first.status.code(), Some(1), "{}", text(&first));

    let bare = place.goal(UNTIL, Some(FINISH), &["--resume"]);
    let shown = text(&bare);
    assert_eq!(bare.status.code(), Some(1), "{shown}");
    assert!(shown.contains("used all 1 iterations; resume with a higher --max-iters"), "{shown}");

    let more = place.goal(UNTIL, Some(FINISH), &["--resume", "--max-iters", "2"]);
    assert_eq!(more.status.code(), Some(0), "{}", text(&more));
}

/// `--max-calls` is one total: it stops the goal, holds for `--resume`, and a higher one
/// continues the goal from what it used.
#[test]
fn a_goal_stops_at_its_call_limit_and_resumes_with_a_higher_one() {
    let place = Place::new();
    let restless = r#"[
        {"call": {"name": "write_file", "args": {"path": "a.txt", "content": "a"}}},
        {"text": "One step."},
        {"call": {"name": "write_file", "args": {"path": "b.txt", "content": "b"}}},
        {"text": "Another."}
    ]"#;
    let first = place.goal(UNTIL, Some(restless), &["--max-calls", "2"]);
    let shown = text(&first);
    assert_eq!(first.status.code(), Some(1), "{shown}");
    assert!(shown.contains("8 iterations, 2 model calls"), "the banner:\n{shown}");
    assert!(shown.contains("2 of 2 model calls used"), "{shown}");
    assert!(shown.contains("--resume and a higher --max-cost or --max-calls"), "{shown}");
    assert_eq!((place.lines("a.txt"), place.lines("b.txt")), (1, 0), "{shown}");

    let bare = place.goal(UNTIL, Some(FINISH), &["--resume"]);
    let shown = text(&bare);
    assert_eq!(bare.status.code(), Some(1), "{shown}");
    assert!(shown.contains("no budget left"), "{shown}");
    assert_eq!(place.lines("done.txt"), 0, "{shown}");

    let more = place.goal(UNTIL, Some(FINISH), &["--resume", "--max-calls", "4"]);
    assert_eq!(more.status.code(), Some(0), "{}", text(&more));
}

/// An agent that makes the same call over and over is stopped; `--loop-limit 0` lets it.
#[test]
fn a_goal_that_repeats_one_call_is_stopped() {
    let call = r#"{"call": {"name": "bash", "args": {"command": "echo x >> count.txt"}}}"#;
    let script = format!("[{}, {{\"text\": \"Gave up.\"}}]", vec![call; 15].join(","));
    for (limit, expected) in [(None, 5), (Some("8"), 8), (Some("0"), 15)] {
        let place = Place::new();
        let mut flags = vec!["--max-iters", "1"];
        if let Some(limit) = limit {
            flags.extend(["--loop-limit", limit]);
        }
        let output = place.goal(UNTIL, Some(&script), &flags);
        let shown = text(&output);
        assert_eq!(output.status.code(), Some(1), "{shown}");
        assert_eq!(place.lines("count.txt"), expected, "--loop-limit {limit:?}:\n{shown}");
        assert_eq!(shown.contains("loop"), limit != Some("0"), "{shown}");
    }
}

/// A sequence of calls stops the agent at the same count as one call.
#[test]
fn a_goal_that_repeats_a_sequence_is_stopped_at_the_same_count() {
    let place = Place::new();
    for file in ["a.txt", "b.txt"] {
        std::fs::write(place.ws.path().join(file), "text\n").unwrap();
    }
    let round = r#"
        {"call": {"name": "read_file", "args": {"path": "README.md"}}},
        {"call": {"name": "read_file", "args": {"path": "a.txt"}}},
        {"call": {"name": "read_file", "args": {"path": "b.txt"}}},
        {"call": {"name": "bash", "args": {"command": "echo x >> count.txt"}}}
    "#;
    let script = format!("[{}, {{\"text\": \"Gave up.\"}}]", [round; 7].join(","));
    let output = place.goal(UNTIL, Some(&script), &["--max-iters", "1"]);
    let shown = text(&output);
    assert_eq!(output.status.code(), Some(1), "{shown}");
    assert_eq!(place.lines("count.txt"), 5, "{shown}");
    assert!(shown.contains("loop") && shown.contains("--loop-limit"), "{shown}");
}

/// The same call with a new result is progress: an agent that polls a command in the
/// background, silent or not, or waits for something that prints only its age, is not stopped.
#[test]
fn a_goal_that_polls_a_background_command_is_not_stopped() {
    let place = Place::new();
    let start =
        r#"{"call": {"name": "bash", "args": {"command": "sleep 60", "run_in_background": true}}}"#;
    let poll = r#"{"call": {"name": "shell_output", "args": {"shell_id": "1"}}}"#;
    let count = r#"{"call": {"name": "bash", "args": {"command": "echo x >> count.txt; wc -l < count.txt"}}}"#;
    let age = r#"{"call": {"name": "bash", "args": {"command": "echo x >> age.txt; echo web-0 Pending $((33 * $(wc -l < age.txt)))s"}}}"#;
    let calls = [vec![start], vec![poll; 7], vec![count; 7], vec![age; 12]].concat().join(",");
    let script = format!("[{calls}, {{\"text\": \"Watched the build.\"}}]");
    let output = place.goal(UNTIL, Some(&script), &["--max-iters", "1"]);
    let shown = text(&output);
    assert_eq!(output.status.code(), Some(1), "{shown}");
    assert_eq!((place.lines("count.txt"), place.lines("age.txt")), (7, 12), "{shown}");
    assert!(shown.contains("Watched the build.") && !shown.contains("loop"), "{shown}");
}

/// `adk-rust up` as a child process, killed when dropped.
struct Up(Child);

impl Drop for Up {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts the kernel and returns once it listens.
fn up(place: &Place, script: &str, flags: &[&str]) -> Up {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (bind, dir) = (format!("127.0.0.1:{port}"), place.ws.path().display().to_string());
    let mut args = vec!["up", "--bind", &bind, "--dir", &dir, "--model-script", script];
    args.extend(["--mode", "auto", "--no-memory", "--no-consolidation"]);
    args.extend(flags);
    let child = place.command(&args).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let mut up = Up(child.expect("adk-rust starts"));
    let started = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(up.0.try_wait().unwrap().is_none(), "up exited before it listened");
        assert!(started.elapsed() < common::TIMEOUT, "up did not listen");
        std::thread::sleep(Duration::from_millis(100));
    }
    up
}

/// Queues a goal that is met and one that is not, with no provider configured here, since the
/// kernel's model runs them, on the kernel that `flags` or the user config names. `ps` finds the
/// same kernel and shows the goal that used up its iterations as `exhausted`.
fn queue_goals_on_the_kernel(place: &Place, flags: &[&str]) {
    let script = r#"[
        {"call": {"name": "write_file", "args": {"path": "done.txt", "content": "ok"}}},
        {"text": "Created."},
        {"text": "Tried."}
    ]"#;
    let _up = up(place, script, flags);

    let met = place.goal(UNTIL, None, flags);
    let shown = text(&met);
    assert_eq!(met.status.code(), Some(0), "{shown}");
    assert!(shown.contains("goal mode on the kernel at"), "{shown}");

    let unmet = place.goal("false", None, &[flags, &["--max-iters", "1"]].concat());
    assert_eq!(unmet.status.code(), Some(1), "{}", text(&unmet));

    let listed = place.command(&[&["ps"], flags].concat()).output().unwrap();
    let shown = text(&listed);
    assert!(listed.status.success(), "{shown}");
    let states: Vec<&str> = shown
        .lines()
        .filter(|line| line.contains("goal"))
        .filter_map(|line| line.split_whitespace().nth(1))
        .collect();
    assert!(states.contains(&"exhausted") && states.contains(&"completed"), "{shown}");
}

#[test]
fn a_goal_reaches_the_kernel_at_the_home_it_names() {
    let place = Place::new();
    let kernel = place.home.path().join("kernel").display().to_string();
    queue_goals_on_the_kernel(&place, &["--home", &kernel]);
}

/// `adk-rust up` starts in `[kernel] home` of the user config, so the commands that reach the
/// kernel look there too.
#[test]
fn a_goal_reaches_the_kernel_at_the_configured_home() {
    let place = Place::new();
    let config = common::config_dir(place.home.path());
    std::fs::create_dir_all(&config).unwrap();
    let kernel = place.home.path().join("kernel").display().to_string();
    std::fs::write(config.join("harness.toml"), format!("[kernel]\nhome = {kernel:?}\n")).unwrap();
    queue_goals_on_the_kernel(&place, &[]);
}
