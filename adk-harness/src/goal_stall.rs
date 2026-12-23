//! Whether a goal's checks still make progress (spec 3.2 §7.3, §10 HK3).
//!
//! Test runners print how long they took, when they started and which thread panicked, so two
//! runs of the same failing check never print the same bytes. A check is compared by what it
//! found:
//!
//! | In the output | Compared |
//! |---|---|
//! | Text and plain numbers | As printed: "2 of 10 tests failed" after "3 of 10" is progress |
//! | Times and dates, thread and process ids, seeds, addresses, UUIDs, temporary names | Not at all |
//! | Durations | Only for a trend: a goal about speed makes progress while its times keep falling |
//!
//! A graded round is compared by the criteria that fail and the deliverable that was graded:
//! a revised deliverable is progress even while the same criteria fail.

use std::sync::OnceLock;

use regex::{Captures, Regex};

/// How much each duration must change from check to check to count as a trend.
const TREND_STEP: f64 = 0.10;

/// One check, as the next ones are compared with it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CheckResult {
    digest: String,
    /// The durations the output named, in seconds and in order.
    durations: Vec<f64>,
}

impl CheckResult {
    /// The result of an `until` command.
    pub(crate) fn command(exit_code: Option<i32>, output: &str) -> Self {
        let (text, durations) = normalize(output);
        Self { digest: crate::fsutil::sha256_hex(&format!("{exit_code:?}\n{text}")), durations }
    }

    /// The result of a grading round: the criteria that failed, by number, and what was
    /// graded.
    pub(crate) fn graded(failed: &[usize], deliverable: &str) -> Self {
        Self {
            digest: crate::fsutil::sha256_hex(&format!("graded {failed:?}\n{deliverable}")),
            durations: Vec::new(),
        }
    }
}

/// Whether the checks in `window`, oldest first, all found the same.
pub(crate) fn unchanged<'a>(window: impl IntoIterator<Item = &'a CheckResult>) -> bool {
    let window: Vec<&CheckResult> = window.into_iter().collect();
    let Some(first) = window.first() else { return false };
    if window
        .iter()
        .any(|check| check.digest != first.digest || check.durations.len() != first.durations.len())
    {
        return false;
    }
    // Noise moves durations up and down; half of them moving one way at every check is a trend.
    let trending = (0..first.durations.len())
        .filter(|&index| {
            let steps =
                window.windows(2).map(|pair| (pair[0].durations[index], pair[1].durations[index]));
            let falls = |(before, after): (f64, f64)| {
                after <= before * (1.0 - TREND_STEP) && after < before
            };
            let rises = |(before, after): (f64, f64)| falls((after, before));
            window.len() > 1 && (steps.clone().all(falls) || steps.clone().all(rises))
        })
        .count();
    trending == 0 || 2 * trending < first.durations.len()
}

/// Whether results with equal text come from something that goes on, such as a pod that starts:
/// of the durations that changed, at least half rise from each result to the next. `runs` holds
/// the durations of each result, oldest first, as many in each.
///
/// Any rise counts, not only [`TREND_STEP`]: after ten polls the time waited grows by less than
/// a tenth. The durations of a failing test suite go up and down.
#[cfg(feature = "observe")]
pub(crate) fn elapsing(runs: &[&[f64]]) -> bool {
    let (mut changed, mut rising) = (0, 0);
    for index in 0..runs.first().map_or(0, |run| run.len()) {
        let mut steps = runs.windows(2).map(|pair| (pair[0][index], pair[1][index]));
        changed += usize::from(steps.clone().any(|(before, after)| before != after));
        rising += usize::from(steps.all(|(before, after)| before < after));
    }
    rising > 0 && 2 * rising >= changed
}

/// `output` with what differs between two runs of an unchanged check replaced, and the
/// durations it named in seconds.
pub(crate) fn normalize(output: &str) -> (String, Vec<f64>) {
    static VOLATILE: OnceLock<Regex> = OnceLock::new();
    static DURATION: OnceLock<Regex> = OnceLock::new();
    static BARE: OnceLock<Regex> = OnceLock::new();
    let volatile = VOLATILE.get_or_init(|| {
        Regex::new(concat!(
            // 2026-12-22, 2026-12-22T10:11:12.345Z, 10:11:12; not `main.rs:12:34`. A file name has
            // `_` in the time: npm's log is `2026-12-22T10_11_12_345Z-debug-0.log`.
            r"(?x)\b\d{4}-\d{2}-\d{2}",
            r"(?:[T\x20]\d{2}[:_]\d{2}(?:[:_]\d{2}(?:[.,_]\d+)?)?(?:Z|\x20?[+-]\d{2}:?\d{2})?)?\b",
            r"|\b(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:[.,]\d+)?\b",
            // UUIDs and addresses.
            r"|\b[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}\b",
            r"|\b0x[0-9a-fA-F]+\b",
            // `thread 'main' (123456) panicked`, `pid 4242`, `seed: 99`.
            r"|(?P<thread>\bthread\x20'[^'\n]*'\x20)\(\d+\)",
            r"|(?P<label>(?i:\b(?:pid|tid|seed|(?:process|thread)\x20id))[\x20:=\#]{1,3})\d+\b",
            // The id a cut output is kept under, in the note that names it.
            r#"|(?P<kept>"shell_id":\x20")\d+"#,
            // `/tmp/.tmpAb12Cd`, `tmp.Ab12Cd`, `tmpab12cd34`.
            r"|(?P<temp>[/\\.]tmp[.\-_]?)[A-Za-z0-9_]{6,}",
        ))
        .expect("the volatile pattern compiles")
    });
    let duration = DURATION.get_or_init(|| {
        Regex::new(concat!(
            r"(?x)\b(?:(?P<h>\d+)h\x20?)?(?:(?P<m>\d+)m\x20?)?(?P<n>\d+(?:[.,]\d+)?)\x20?",
            r"(?P<unit>ns|nanoseconds?|us|µs|μs|microseconds?|ms|msecs?|milliseconds?",
            r"|s|secs?|seconds?|mins?|minutes?|h|hrs?|hours?)\b",
        ))
        .expect("the duration pattern compiles")
    });
    // `elapsed: 0.53`, a duration without its unit.
    let bare = BARE.get_or_init(|| {
        Regex::new(concat!(
            r"(?P<label>(?i:\b(?:time|elapsed|duration|took)(?: (?:elapsed|taken))?)[ :=]{1,3})",
            r"(?P<n>\d+(?:[.,]\d+)?)\b",
        ))
        .expect("the bare duration pattern compiles")
    });
    let number = |found: &Captures<'_>, name: &str| {
        found
            .name(name)
            .and_then(|number| number.as_str().replace(',', ".").parse::<f64>().ok())
            .unwrap_or_default()
    };
    let text = volatile.replace_all(output, |found: &Captures<'_>| {
        let kept = ["thread", "label", "kept", "temp"].iter().find_map(|name| found.name(name));
        format!("{}<volatile>", kept.map_or("", |kept| kept.as_str()))
    });
    let mut durations = Vec::new();
    let text = duration.replace_all(&text, |found: &Captures<'_>| {
        let factor = match &found["unit"] {
            unit if unit.starts_with('n') => 1e-9,
            "ms" => 1e-3,
            unit if unit.starts_with("msec") || unit.starts_with("milli") => 1e-3,
            unit if unit.starts_with('u') || unit.starts_with("micro") => 1e-6,
            "µs" | "μs" => 1e-6,
            unit if unit.starts_with('m') => 60.0,
            unit if unit.starts_with('h') => 3600.0,
            _ => 1.0,
        };
        durations.push(
            number(found, "h") * 3600.0 + number(found, "m") * 60.0 + number(found, "n") * factor,
        );
        "<duration>".to_string()
    });
    let text = bare.replace_all(&text, |found: &Captures<'_>| {
        durations.push(number(found, "n"));
        format!("{}<duration>", &found["label"])
    });
    (text.into_owned(), durations)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stalled(outputs: [&str; 3]) -> bool {
        unchanged(&outputs.map(|output| CheckResult::command(Some(101), output)))
    }

    #[test]
    fn a_repeated_failure_is_the_same_whatever_the_run_took() {
        for outputs in [
            [
                "test result: FAILED. 3 passed; 1 failed; finished in 0.53s",
                "test result: FAILED. 3 passed; 1 failed; finished in 0.61s",
                "test result: FAILED. 3 passed; 1 failed; finished in 0.48s",
            ],
            [
                "=== 1 failed, 9 passed in 12.31s ===",
                "=== 1 failed, 9 passed in 11.90s ===",
                "=== 1 failed, 9 passed in 12.40s ===",
            ],
            [
                "Tests: 1 failed\nTime: 1.234 s",
                "Tests: 1 failed\nTime: 2 s",
                "Tests: 1 failed\nTime: 1.9 s",
            ],
            [
                "[2026-12-22T10:11:12.345Z] build failed (12ms)",
                "[2026-12-22T10:12:40.001Z] build failed (15ms)",
                "[2026-12-22T10:14:02.900Z] build failed (12ms)",
            ],
            [
                "thread 'tests::adds' (1180551) panicked at src/lib.rs:5:9:",
                "thread 'tests::adds' (1181732) panicked at src/lib.rs:5:9:",
                "thread 'tests::adds' (1190004) panicked at src/lib.rs:5:9:",
            ],
            [
                "complete log: /root/.npm/_logs/2026-12-23T10_11_12_345Z-debug-0.log",
                "complete log: /root/.npm/_logs/2026-12-23T10_12_40_001Z-debug-0.log",
                "complete log: /root/.npm/_logs/2026-12-23T10_14_02_900Z-debug-0.log",
            ],
            ["no file /tmp/.tmpAb12Cd/a", "no file /tmp/.tmpZz98Yy/a", "no file /tmp/.tmpQq55Rr/a"],
            ["real 0m1.204s", "real 0m1.310s", "real 0m1.190s"],
            ["exit 1", "exit 1", "exit 1"],
        ] {
            assert!(stalled(outputs), "{outputs:?}");
        }
    }

    #[test]
    fn a_changed_count_is_progress() {
        for outputs in [
            [
                "3 of 10 tests failed in 1.0s",
                "2 of 10 tests failed in 1.1s",
                "2 of 10 tests failed in 1.0s",
            ],
            ["41 errors", "17 errors", "16 errors"],
            ["bundle is 204800 bytes", "bundle is 180224 bytes", "bundle is 180100 bytes"],
            [
                "error at src/main.rs:12:34",
                "error at src/main.rs:40:02",
                "error at src/main.rs:40:02",
            ],
            ["coverage 71.2%", "coverage 74.0%", "coverage 74.0%"],
        ] {
            assert!(!stalled(outputs), "{outputs:?}");
        }
    }

    #[test]
    fn a_time_that_keeps_falling_is_progress() {
        assert!(!stalled([
            "p99 is 120ms, want 50ms",
            "p99 is 90ms, want 50ms",
            "p99 is 70ms, want 50ms"
        ]));
        // Up and down again is noise.
        assert!(stalled([
            "p99 is 120ms, want 50ms",
            "p99 is 90ms, want 50ms",
            "p99 is 118ms, want 50ms"
        ]));
    }

    #[test]
    fn a_graded_round_is_the_same_only_for_an_unchanged_deliverable() {
        let round = CheckResult::graded;
        assert!(unchanged(&[round(&[2], "draft"), round(&[2], "draft"), round(&[2], "draft")]));
        assert!(!unchanged(&[
            round(&[2], "draft"),
            round(&[2], "shorter"),
            round(&[2], "shortest")
        ]));
        assert!(!unchanged(&[round(&[1, 2], "draft"), round(&[2], "draft"), round(&[2], "draft")]));
    }

    #[test]
    fn durations_are_read_in_seconds() {
        let (text, durations) = normalize("took 1m 30s, then 250ms, then 2 minutes; elapsed: 0.5");
        assert_eq!(text, "took <duration>, then <duration>, then <duration>; elapsed: <duration>");
        assert_eq!(durations, vec![90.0, 0.25, 120.0, 0.5]);
    }
}
