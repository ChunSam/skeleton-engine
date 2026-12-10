//! Test-only helpers shared across module test suites.

/// Env var naming the test a child process should run for real (see [`bounded`]).
const HANG_CHILD_ENV: &str = "ENGINE_HANG_CHILD";

/// Runs the dangerous part of hang test `name` in a **child process** and fails if it does not
/// finish within 10 s, killing the child.
///
/// For tests whose bug is an unbounded (or ~2^32-iteration, allocating) loop: with the guard in
/// place they take milliseconds. A thread cannot be stopped from outside, so a timed-out thread
/// would keep running while the rest of the suite does. A process can be killed.
///
/// `module` is the caller's `module_path!()` (the `tests` module the test lives in) and `name`
/// its test function name. In the parent this re-runs the current test binary with
/// `--exact <module>::<name>` and [`HANG_CHILD_ENV`] set to `name`; in that child the same call
/// runs `f` directly. Wrap it per module as `fn bounded(name, f) { test_util::bounded(module_path!(), name, f) }`.
pub(crate) fn bounded(module: &str, name: &str, f: impl FnOnce()) {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    if std::env::var(HANG_CHILD_ENV).as_deref() == Ok(name) {
        f();
        return;
    }
    // `module_path!()` starts with the crate name, which the test harness's paths do not.
    let path = format!("{}::{name}", module.split_once("::").unwrap().1);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &path, "--nocapture", "--test-threads=1"])
        .env(HANG_CHILD_ENV, name)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the hang-test child");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            use std::io::Read;
            let (mut out, mut err) = (String::new(), String::new());
            let _ = child.stdout.take().unwrap().read_to_string(&mut out);
            let _ = child.stderr.take().unwrap().read_to_string(&mut err);
            assert!(
                status.success(),
                "{name} failed in its child process:\n{err}"
            );
            // A wrong `--exact` path runs zero tests and still exits 0 — refuse that.
            assert!(
                out.contains("test result: ok. 1 passed"),
                "{name}: the child did not run exactly this test:\n{out}"
            );
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait(); // reap — no zombie, no leftover process
            panic!("{name}: did not finish within 10 s — an unbounded loop is back (child killed)");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
