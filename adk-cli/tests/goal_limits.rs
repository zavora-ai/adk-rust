//! What stops `adk-rust goal`, end to end with a scripted model: its iterations, its budget
//! and the loop guard, each continued by `--resume`; and the kernel it reaches at `--home` or
//! at `[kernel] home` of the user config.
//!
//! ```sh
//! cargo nextest run -p adk-cli --features scripted-model --test goal_limits
//! ```

#![cfg(all(unix, feature = "scripted-model", feature = "harness", feature = "persist"))]

mod common;

use std::path::Path;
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

fn name_kernel_home(place: &Place, kernel: &Path) {
    let config = common::config_dir(place.home.path());
    std::fs::create_dir_all(&config).unwrap();
    let table = format!("[kernel]\nhome = {:?}\n", kernel.display().to_string());
    std::fs::write(config.join("harness.toml"), table).unwrap();
}

/// A goal is queued on the kernel at `--home`, or at the user config's `[kernel] home`, with
/// no provider configured here, since the kernel's model runs it. `ps` finds the same kernel
/// and shows a goal that used up its iterations as `exhausted`.
#[test]
fn a_goal_reaches_the_kernel_at_the_home_that_names_it() {
    let script = r#"[
        {"call": {"name": "write_file", "args": {"path": "done.txt", "content": "ok"}}},
        {"text": "Created."},
        {"text": "Tried."}
    ]"#;
    for configured in [false, true] {
        let place = Place::new();
        let kernel = place.home.path().join("kernel");
        let kernel_arg = kernel.display().to_string();
        let home: &[&str] = if configured { &[] } else { &["--home", &kernel_arg] };
        if configured {
            name_kernel_home(&place, &kernel);
        }
        let _up = up(&place, script, home);

        let met = place.goal(UNTIL, None, home);
        let shown = text(&met);
        assert_eq!(met.status.code(), Some(0), "configured {configured}:\n{shown}");
        assert!(shown.contains("goal mode on the kernel at"), "{shown}");

        let unmet = place.goal("false", None, &[home, &["--max-iters", "1"]].concat());
        let shown = text(&unmet);
        assert_eq!(unmet.status.code(), Some(1), "configured {configured}:\n{shown}");

        let listed = place.command(&[&["ps"], home].concat()).output().unwrap();
        let shown = text(&listed);
        assert!(listed.status.success(), "configured {configured}:\n{shown}");
        let states: Vec<&str> = shown
            .lines()
            .filter(|line| line.contains("goal"))
            .filter_map(|line| line.split_whitespace().nth(1))
            .collect();
        assert!(states.contains(&"exhausted") && states.contains(&"completed"), "{shown}");
    }
}
