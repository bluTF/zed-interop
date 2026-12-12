//! Golden tests: `interop-ls check` and `interop-ls dump` on the fixture workspace.
//!
//! Run with `INTEROP_BLESS=1` to rewrite the expected files after a deliberate change; the test
//! still fails when it rewrote a file, so every change is reviewed with `git diff`.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const TIMEOUT: Duration = Duration::from_secs(30);

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Runs `interop-ls <subcommand> <fixture workspace>` and returns its standard output.
fn run(subcommand: &str) -> String {
    run_in(subcommand, "workspace")
}

/// Runs `interop-ls <subcommand> <fixture directory>` and returns its standard output.
fn run_in(subcommand: &str, directory: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_interop-ls"))
        .arg(subcommand)
        .arg(fixtures().join(directory))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("failed to start interop-ls");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader = thread::spawn(move || {
        let mut output = String::new();
        stdout.read_to_string(&mut output).map(|_| output)
    });
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("failed to wait for interop-ls") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("interop-ls {subcommand} did not finish within {TIMEOUT:?}");
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "interop-ls {subcommand} failed: {status}");
    reader
        .join()
        .expect("reader thread panicked")
        .expect("output is UTF-8")
}

/// Replaces the duration at the end of the first line (`… in 4ms.`) with `<time>`.
fn normalize_time(output: &str) -> String {
    let (first, rest) = output.split_once('\n').unwrap_or((output, ""));
    let first = match first.rfind(" in ") {
        Some(position) if first.ends_with('.') => format!("{} in <time>.", &first[..position]),
        _ => first.to_string(),
    };
    format!("{first}\n{rest}")
}

fn assert_golden(name: &str, actual: &str) {
    let path = fixtures().join(name);
    let expected = fs::read_to_string(&path).unwrap_or_default();
    if env::var_os("INTEROP_BLESS").is_some_and(|value| value == "1") {
        if expected != actual {
            fs::write(&path, actual).expect("failed to write golden file");
            panic!(
                "rewrote {}; review the change with `git diff` and rerun without INTEROP_BLESS",
                path.display()
            );
        }
        return;
    }
    if expected == actual {
        return;
    }
    let mut report = String::new();
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();
    for line in 0..expected_lines.len().max(actual_lines.len()) {
        let (old, new) = (expected_lines.get(line), actual_lines.get(line));
        if old != new {
            report.push_str(&format!(
                "line {}:\n  expected: {}\n  actual:   {}\n",
                line + 1,
                old.unwrap_or(&"<none>"),
                new.unwrap_or(&"<none>"),
            ));
        }
    }
    panic!(
        "{} differs (rerun with INTEROP_BLESS=1 to accept the new output):\n{report}",
        path.display()
    );
}

#[test]
fn check_output_matches_golden_file() {
    assert_golden("workspace.check.txt", &normalize_time(&run("check")));
}

#[test]
fn dump_output_matches_golden_file() {
    assert_golden("workspace.dump.txt", &run("dump"));
}

/// A report has only the lines of what the project uses: no `0/0` ratios.
#[test]
fn check_reports_only_what_a_project_uses() {
    let java = normalize_time(&run_in("check", "reports/java-only"));
    assert_eq!(
        java,
        "Indexed 1 Java file in <time>.\n\n\
         JVM native declarations with an implementation: 0/1 (0.0%)\n\n\
         JVM native declarations without implementation (1, first 1):\n  \
         p/Natives.java:5  load\n"
    );
    let c = normalize_time(&run_in("check", "reports/c-only"));
    assert_eq!(
        c,
        "Indexed 1 C/C++ file in <time>.\n\n\
         No cross-language declarations or implementations found.\n"
    );
}

#[test]
fn cgo_reports_external_calls_only_when_the_workspace_has_no_target() {
    let report = normalize_time(&run_in("check", "reports/cgo"));
    assert_eq!(
        report,
        "Indexed 1 C/C++ and 1 Go files in <time>.\n\n\
        cgo calls with a workspace implementation: 1/2 (50.0%)\n\
        Likely external cgo calls (excluded from ratio): 1 — free (1)\n\n\
        Unresolved cgo calls (1, first 1):\n  calls.go:12  missing\n"
    );
    let dump = run_in("dump", "reports/cgo");
    assert!(dump.contains("import\tfree\tpublic\tkeys=free\tlinks=0"));
    assert!(dump.contains("import\tmalloc\tpublic\tkeys=malloc\tlinks=1"));
}

/// `interop-ls check | head`: when the reader exits first, the report stops quietly with the
/// status of a process killed by SIGPIPE.
#[test]
fn closed_output_ends_quietly() {
    for subcommand in ["check", "dump"] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_interop-ls"))
            .arg(subcommand)
            .arg(fixtures().join("workspace"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to start interop-ls");
        // Close the read end before interop-ls has scanned the workspace and written anything.
        drop(child.stdout.take());
        let mut stderr = child.stderr.take().expect("piped stderr");
        let reader = thread::spawn(move || {
            let mut output = String::new();
            stderr.read_to_string(&mut output).map(|_| output)
        });
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().expect("failed to wait for interop-ls") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("interop-ls {subcommand} did not finish within {TIMEOUT:?}");
            }
            thread::sleep(Duration::from_millis(10));
        };
        let stderr = reader
            .join()
            .expect("reader thread panicked")
            .expect("UTF-8");
        assert_eq!(
            status.code(),
            Some(141),
            "{subcommand}: {status}, stderr: {stderr}"
        );
        assert_eq!(stderr, "", "{subcommand}");
    }
}

#[test]
fn rejects_missing_directories_and_regular_files() {
    for command in ["check", "dump"] {
        for path in ["missing-directory", "workspace.dump.txt"] {
            let output = Command::new(env!("CARGO_BIN_EXE_interop-ls"))
                .arg(command)
                .arg(fixtures().join(path))
                .output()
                .unwrap();
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            assert!(String::from_utf8_lossy(&output.stderr).contains(path));
        }
    }
}
