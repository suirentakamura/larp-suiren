//! Scheduler tests with a fake language: each source line is `wait N`,
//! `fail` or `log TEXT`, run in order.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::*;

struct TestHost {
    clock: AtomicU64,
    lines: Mutex<Vec<String>>,
}

impl TestHost {
    fn new() -> Arc<Self> {
        Arc::new(Self { clock: AtomicU64::new(0), lines: Mutex::new(Vec::new()) })
    }
    fn advance(&self, ms: u64) {
        self.clock.fetch_add(ms, Ordering::Relaxed);
    }
    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

impl Host for TestHost {
    fn log(&self, script: &str, level: Level, message: &str) {
        self.lines.lock().unwrap().push(format!("{script}:{level:?}:{message}"));
    }
    fn now_ms(&self) -> u64 {
        self.clock.load(Ordering::Relaxed)
    }
}

struct Fake;

struct FakeCo {
    name: String,
    host: Arc<dyn Host>,
    ops: Vec<String>,
    next: usize,
}

impl Coroutine for FakeCo {
    fn resume(&mut self, dt_ms: u64) -> Result<Step, ScriptError> {
        loop {
            let Some(op) = self.ops.get(self.next).cloned() else { return Ok(Step::Done) };
            self.next += 1;
            if let Some(n) = op.strip_prefix("wait ") {
                return Ok(Step::Wait(n.parse().unwrap()));
            } else if op == "fail" {
                return Err(ScriptError::Run("boom".into()));
            } else if let Some(t) = op.strip_prefix("log ") {
                self.host.log(&self.name, Level::Info, &format!("{t} dt={dt_ms}"));
            }
        }
    }
}

impl ScriptRuntime for Fake {
    fn load(
        &self,
        manifest: &Manifest,
        source: &str,
        host: Arc<dyn Host>,
    ) -> Result<Box<dyn Coroutine>, ScriptError> {
        if source.contains("syntax error") {
            return Err(ScriptError::Load("syntax error".into()));
        }
        Ok(Box::new(FakeCo {
            name: manifest.name.clone(),
            host,
            ops: source.lines().map(str::to_owned).collect(),
            next: 0,
        }))
    }
    fn extension(&self) -> &'static str {
        "fk"
    }
}

/// A fresh folder under the system temp dir. Test folders are left behind
/// (the repo's rules keep tests from deleting trees); they are tiny.
fn fresh_root() -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let root = std::env::temp_dir().join("larp-script-tests").join(format!(
        "{}-{nanos}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn add(root: &Path, folder: &str, name: &str, source: &str) {
    let dir = root.join(folder);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("script.toml"),
        format!("name = \"{name}\"\napi = 1\nentry = \"main.fk\"\n"),
    )
    .unwrap();
    std::fs::write(dir.join("main.fk"), source).unwrap();
}

fn engine(host: &Arc<TestHost>) -> Engine {
    Engine::new(Box::new(Fake), host.clone())
}

#[test]
fn wait_sleeps_until_its_time_and_the_script_sees_the_elapsed_time() {
    let root = fresh_root();
    add(&root, "a", "a", "log start\nwait 100\nlog woke");
    let host = TestHost::new();
    let mut e = engine(&host);
    assert!(e.load_dir(&root).is_empty());

    e.tick(); // t=0: runs to the wait
    host.advance(60);
    e.tick(); // t=60: still asleep
    assert!(!host.lines().iter().any(|l| l.contains("woke")));
    host.advance(50);
    e.tick(); // t=110: wakes; 110 ms since its last slice
    assert!(host.lines().contains(&"a:Info:woke dt=110".to_owned()), "{:?}", host.lines());
    e.tick();
    assert!(matches!(e.scripts().next().unwrap().2, State::Finished));
}

#[test]
fn one_failing_script_does_not_stop_the_others() {
    let root = fresh_root();
    add(&root, "a", "bad", "fail");
    add(&root, "b", "good", "log one\nwait 10\nlog two");
    let host = TestHost::new();
    let mut e = engine(&host);
    e.load_dir(&root);
    e.tick();
    host.advance(10);
    e.tick();
    let lines = host.lines();
    assert!(lines.iter().any(|l| l == "bad:Error:stopped: run: boom"), "{lines:?}");
    assert!(lines.contains(&"good:Info:two dt=10".to_owned()), "{lines:?}");
    let states: Vec<_> = e.scripts().map(|(n, _, s)| (n.to_owned(), s.clone())).collect();
    assert_eq!(states[0], ("bad".to_owned(), State::Failed));
}

#[test]
fn a_failed_script_is_not_run_again() {
    let root = fresh_root();
    add(&root, "a", "bad", "fail");
    let host = TestHost::new();
    let mut e = engine(&host);
    e.load_dir(&root);
    for _ in 0..3 {
        e.tick();
        host.advance(1000);
    }
    assert_eq!(host.lines().iter().filter(|l| l.contains("stopped")).count(), 1);
}

#[test]
fn bad_folders_are_reported_and_skipped_in_name_order() {
    let root = fresh_root();
    add(&root, "02-ok", "second", "log hi");
    add(&root, "01-ok", "first", "log hi");
    add(&root, "03-broken", "broken", "syntax error");
    // A manifest for another api version.
    let dir = root.join("04-old");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("script.toml"), "name = \"old\"\napi = 9\nentry = \"main.fk\"\n").unwrap();
    // A folder without a manifest is not a script.
    std::fs::create_dir_all(root.join("05-nothing")).unwrap();

    let host = TestHost::new();
    let mut e = engine(&host);
    let failures = e.load_dir(&root);
    assert_eq!(failures.len(), 2, "{failures:?}");
    let names: Vec<_> = e.scripts().map(|(n, _, _)| n.to_owned()).collect();
    assert_eq!(names, ["first", "second"]);
}

#[test]
fn an_entry_of_the_wrong_language_is_refused() {
    let root = fresh_root();
    let dir = root.join("a");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("script.toml"), "name = \"a\"\napi = 1\nentry = \"main.rn\"\n").unwrap();
    std::fs::write(dir.join("main.rn"), "log x").unwrap();
    let host = TestHost::new();
    let mut e = engine(&host);
    let failures = e.load_dir(&root);
    assert_eq!(failures.len(), 1);
    assert!(failures[0].error.contains("not a .fk file"), "{}", failures[0].error);
}

#[test]
fn reload_starts_scripts_over_and_picks_up_changes() {
    let root = fresh_root();
    add(&root, "a", "a", "log v1");
    let host = TestHost::new();
    let mut e = engine(&host);
    e.load_dir(&root);
    e.tick();
    assert!(host.lines().contains(&"a:Info:v1 dt=0".to_owned()));

    add(&root, "a", "a", "log v2");
    assert!(e.reload().is_empty());
    e.tick();
    assert!(host.lines().contains(&"a:Info:v2 dt=0".to_owned()), "{:?}", host.lines());
}

#[test]
fn a_missing_scripts_folder_is_a_warning_not_an_error() {
    let host = TestHost::new();
    let mut e = engine(&host);
    let failures = e.load_dir(&fresh_root().join("not-there"));
    assert!(failures.is_empty());
    assert!(host.lines().iter().any(|l| l.contains("no scripts at")));
    e.tick(); // nothing to run, nothing to break
}
