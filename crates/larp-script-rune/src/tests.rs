//! Real Rune scripts through the real engine.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use larp_script::{Engine, Host, Level, State};

use crate::RuneRuntime;

struct TestHost {
    clock: AtomicU64,
    lines: Mutex<Vec<String>>,
}

impl Host for TestHost {
    fn log(&self, script: &str, level: Level, message: &str) {
        self.lines.lock().unwrap().push(format!("{script}:{level:?}:{message}"));
    }
    fn now_ms(&self) -> u64 {
        self.clock.load(Ordering::Relaxed)
    }
}

impl TestHost {
    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
    fn advance(&self, ms: u64) {
        self.clock.fetch_add(ms, Ordering::Relaxed);
    }
}

/// A script folder under the system temp dir (left behind; tiny).
fn script_root(scripts: &[(&str, &str)]) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let root = std::env::temp_dir().join("larp-script-rune-tests").join(format!(
        "{}-{nanos}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    for (name, source) in scripts {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("script.toml"),
            format!("name = \"{name}\"\napi = 1\nentry = \"main.rn\"\n"),
        )
        .unwrap();
        std::fs::write(dir.join("main.rn"), source).unwrap();
    }
    root
}

fn run(scripts: &[(&str, &str)], budget: usize) -> (Engine, Arc<TestHost>, Vec<larp_script::LoadFailure>) {
    let host = Arc::new(TestHost { clock: AtomicU64::new(0), lines: Mutex::new(Vec::new()) });
    let mut engine =
        Engine::new(Box::new(RuneRuntime::with_budget(budget).unwrap()), host.clone());
    let failures = engine.load_dir(&script_root(scripts));
    (engine, host, failures)
}

fn state_of(engine: &Engine, name: &str) -> State {
    engine.scripts().find(|(n, _, _)| *n == name).map(|(_, _, s)| s.clone()).unwrap()
}

#[test]
fn wait_and_dt_round_trip_through_yield() {
    let (mut e, host, failures) = run(
        &[(
            "w",
            r#"pub fn main() {
                larp::log("start");
                let waited = yield 100;
                larp::log(`woke ${waited}`);
            }"#,
        )],
        DEFAULT,
    );
    assert!(failures.is_empty(), "{failures:?}");
    e.tick();
    host.advance(40);
    e.tick();
    assert_eq!(host.lines().len(), 2, "{:?}", host.lines()); // "loaded", "start"
    host.advance(70);
    e.tick();
    assert!(host.lines().contains(&"w:Info:woke 110".to_owned()), "{:?}", host.lines());
    assert_eq!(state_of(&e, "w"), State::Finished);
}

const DEFAULT: usize = crate::DEFAULT_BUDGET;

#[test]
fn a_script_that_never_yields_is_stopped_by_the_budget() {
    let (mut e, host, _) = run(&[("spin", "pub fn main() { loop {} }")], 50_000);
    e.tick();
    assert_eq!(state_of(&e, "spin"), State::Failed);
    assert!(
        host.lines().iter().any(|l| l.starts_with("spin:Error:stopped: over its budget")),
        "{:?}",
        host.lines()
    );
}

#[test]
fn a_budgeted_script_that_does_yield_keeps_running() {
    let (mut e, host, _) = run(
        &[("ok", "pub fn main() { loop { let n = 0; while n < 1000 { n += 1; } yield 10; } }")],
        50_000,
    );
    for _ in 0..5 {
        e.tick();
        host.advance(10);
    }
    assert_eq!(state_of(&e, "ok"), State::Sleeping { until_ms: 40 + 10 });
}

#[test]
fn runtime_errors_stop_only_that_script() {
    let (mut e, host, _) = run(
        &[
            ("a-bad", "pub fn main() { let x = None; x.unwrap(); }"),
            ("b-good", "pub fn main() { larp::log(\"alive\"); yield 5; larp::log(\"still\"); }"),
        ],
        DEFAULT,
    );
    e.tick();
    host.advance(5);
    e.tick();
    assert_eq!(state_of(&e, "a-bad"), State::Failed);
    assert!(host.lines().contains(&"b-good:Info:still".to_owned()), "{:?}", host.lines());
}

#[test]
fn compile_errors_name_the_problem_and_skip_the_script() {
    let (e, _, failures) = run(
        &[("c", "pub fn main() { not_a_function(); }"), ("d", "pub fn main( {")],
        DEFAULT,
    );
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert!(failures[0].error.to_lowercase().contains("not_a_function"), "{}", failures[0].error);
    assert_eq!(e.scripts().count(), 0);
}

#[test]
fn a_script_without_main_is_refused() {
    let (_, _, failures) = run(&[("n", "pub fn other() {}")], DEFAULT);
    assert_eq!(failures.len(), 1);
    assert!(failures[0].error.contains("main"), "{}", failures[0].error);
}

#[test]
fn a_plain_main_runs_once_and_finishes() {
    let (mut e, host, failures) = run(&[("p", "pub fn main() { larp::log(\"once\"); }")], DEFAULT);
    assert!(failures.is_empty(), "{failures:?}");
    e.tick();
    assert!(host.lines().contains(&"p:Info:once".to_owned()));
    assert_eq!(state_of(&e, "p"), State::Finished);
}

#[test]
fn a_bad_yield_stops_the_script() {
    let (mut e, host, _) = run(
        &[("neg", "pub fn main() { yield -5; }"), ("txt", "pub fn main() { yield \"soon\"; }")],
        DEFAULT,
    );
    e.tick();
    assert_eq!(state_of(&e, "neg"), State::Failed);
    assert_eq!(state_of(&e, "txt"), State::Failed);
    assert!(host.lines().iter().any(|l| l.contains("cannot be negative")));
    assert!(host.lines().iter().any(|l| l.contains("whole number of milliseconds")));
}

#[test]
fn scripts_have_no_stdout_files_or_network() {
    // `println!` is not there without stdio; there is no `std::fs`, `std::io::stdin`
    // and no process or net module in the default modules.
    let (_, _, failures) = run(
        &[
            ("out", "pub fn main() { println!(\"x\"); }"),
            ("fs", "pub fn main() { std::fs::read(\"/etc/passwd\"); }"),
            ("net", "pub fn main() { std::net::TcpStream::connect(\"1.1.1.1:80\"); }"),
        ],
        DEFAULT,
    );
    assert_eq!(failures.len(), 3, "{failures:?}");
}

#[test]
fn now_ms_reads_the_host_clock() {
    let (mut e, host, _) = run(&[("t", "pub fn main() { larp::log(`${larp::now_ms()}`); }")], DEFAULT);
    host.advance(1234);
    e.tick();
    assert!(host.lines().contains(&"t:Info:1234".to_owned()), "{:?}", host.lines());
}

// ---- phase 3: game memory ------------------------------------------------

mod mem {
    use super::*;
    use larp_script::memory::{Field, FieldMap, Memory, Ty};

    struct Bytes(Mutex<Vec<u8>>);
    impl Memory for Bytes {
        fn read(&self, rva: u64, out: &mut [u8]) -> bool {
            let b = self.0.lock().unwrap();
            let s = rva as usize;
            if s + out.len() > b.len() {
                return false;
            }
            out.copy_from_slice(&b[s..s + out.len()]);
            true
        }
        fn write(&self, rva: u64, data: &[u8]) -> bool {
            let mut b = self.0.lock().unwrap();
            let s = rva as usize;
            if s + data.len() > b.len() {
                return false;
            }
            b[s..s + data.len()].copy_from_slice(data);
            true
        }
    }

    struct FieldHost {
        base: TestHost,
        map: FieldMap,
    }
    impl Host for FieldHost {
        fn log(&self, s: &str, l: Level, m: &str) {
            self.base.log(s, l, m)
        }
        fn now_ms(&self) -> u64 {
            self.base.now_ms()
        }
        fn fields(&self) -> Option<&FieldMap> {
            Some(&self.map)
        }
    }

    fn field_host() -> Arc<FieldHost> {
        let mut bytes = vec![0u8; 32];
        bytes[0..4].copy_from_slice(&50i32.to_le_bytes());
        bytes[4..8].copy_from_slice(&2.5f32.to_le_bytes());
        let f = |n: &str, rva, ty, w| Field { name: n.into(), rva, ty, writable: w };
        Arc::new(FieldHost {
            base: TestHost { clock: AtomicU64::new(0), lines: Mutex::new(Vec::new()) },
            map: FieldMap::new(
                [f("hp", 0, Ty::I32, true), f("speed", 4, Ty::F32, false)],
                Box::new(Bytes(Mutex::new(bytes))),
            ),
        })
    }

    fn engine_with(permissions: &str, source: &str) -> (Engine, Arc<FieldHost>) {
        static N: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join("larp-script-rune-tests").join(format!(
            "mem-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let dir = root.join("m");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("script.toml"),
            format!("name = \"m\"\napi = 1\nentry = \"main.rn\"\npermissions = [{permissions}]\n"),
        )
        .unwrap();
        std::fs::write(dir.join("main.rn"), source).unwrap();
        let host = field_host();
        let mut e = Engine::new(Box::new(RuneRuntime::new().unwrap()), host.clone());
        assert!(e.load_dir(&root).is_empty());
        (e, host)
    }

    #[test]
    fn reads_and_writes_with_the_grants() {
        let (mut e, host) = engine_with(
            "\"memory.read\", \"memory.write\"",
            r#"pub fn main() {
                larp::log(`hp ${mem::get_int("hp")} speed ${mem::get_float("speed")}`);
                mem::set_int("hp", 75);
                larp::log(`hp ${mem::get_int("hp")}`);
            }"#,
        );
        e.tick();
        let lines = host.base.lines();
        assert!(lines.contains(&"m:Info:hp 50 speed 2.5".to_owned()), "{lines:?}");
        assert!(lines.contains(&"m:Info:hp 75".to_owned()), "{lines:?}");
    }

    #[test]
    fn no_grant_means_no_access() {
        let (mut e, host) = engine_with("", r#"pub fn main() { mem::get_int("hp"); }"#);
        e.tick();
        assert_eq!(state_of(&e, "m"), State::Failed);
        assert!(host.base.lines().iter().any(|l| l.contains("not been granted `memory.read`")));
    }

    #[test]
    fn reading_does_not_grant_writing() {
        let (mut e, host) = engine_with("\"memory.read\"", r#"pub fn main() { mem::set_int("hp", 1); }"#);
        e.tick();
        assert_eq!(state_of(&e, "m"), State::Failed);
        assert!(host.base.lines().iter().any(|l| l.contains("not been granted `memory.write`")));
        assert_eq!(host.map.read("hp"), Ok(larp_script::memory::Num::Int(50)));
    }

    #[test]
    fn a_read_only_field_stays_read_only_even_with_write_granted() {
        let (mut e, host) = engine_with(
            "\"memory.read\", \"memory.write\"",
            r#"pub fn main() { mem::set_float("speed", 9.0); }"#,
        );
        e.tick();
        assert!(host.base.lines().iter().any(|l| l.contains("is read-only")), "{:?}", host.base.lines());
    }

    #[test]
    fn unknown_fields_and_wrong_kinds_stop_the_script() {
        let (mut e, host) = engine_with("\"memory.read\"", r#"pub fn main() { mem::get_float("hp"); }"#);
        e.tick();
        assert!(host.base.lines().iter().any(|l| l.contains("holds")), "{:?}", host.base.lines());
        let (mut e, host) = engine_with("\"memory.read\"", r#"pub fn main() { mem::get_int("ghost"); }"#);
        e.tick();
        assert!(host.base.lines().iter().any(|l| l.contains("no field named")));
    }
}

// ---- phase 5: net ---------------------------------------------------------

mod net {
    use super::*;
    use std::time::{Duration, Instant};

    struct RealHost {
        start: Instant,
        lines: Mutex<Vec<String>>,
    }
    impl Host for RealHost {
        fn log(&self, script: &str, level: Level, message: &str) {
            self.lines.lock().unwrap().push(format!("{script}:{level:?}:{message}"));
        }
        fn now_ms(&self) -> u64 {
            self.start.elapsed().as_millis() as u64
        }
    }

    fn write_script(name: &str, permissions: &str, source: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join("larp-script-rune-tests").join(format!(
            "net-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("script.toml"),
            format!("name = \"{name}\"\napi = 1\nentry = \"main.rn\"\npermissions = [{permissions}]\n"),
        )
        .unwrap();
        std::fs::write(dir.join("main.rn"), source).unwrap();
        root
    }

    /// Ticks one script on the current thread until a log line contains
    /// `until` (or the script stops, or 8 s pass); returns every line.
    fn drive(name: &str, permissions: &str, source: &str, until: &str) -> Vec<String> {
        let root = write_script(name, permissions, source);
        let host = Arc::new(RealHost { start: Instant::now(), lines: Mutex::new(Vec::new()) });
        let mut engine = Engine::new(Box::new(RuneRuntime::new().unwrap()), host.clone());
        assert!(engine.load_dir(&root).is_empty());
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(8) {
            engine.tick();
            let lines = host.lines.lock().unwrap().clone();
            let all_over = engine.scripts().all(|(_, _, s)| !matches!(s, State::Sleeping { .. }));
            if lines.iter().any(|l| l.contains(until)) || all_over {
                return lines;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        host.lines.lock().unwrap().clone()
    }

    fn free_port() -> u16 {
        std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    #[test]
    fn two_scripts_play_a_round_over_real_udp() {
        let port = free_port();
        let host_src = format!(
            r#"pub fn main() {{
                net::host({port}, "pw");
                while net::status() != "connected" {{ yield 10; }}
                net::state_set("phase", "play");
                net::emit("hi", [1, 2.5, "x", true, ()]);
                loop {{
                    if let Some((name, args)) = net::next_event() {{
                        larp::log(`host got ${{name}} ${{args[0]}}`);
                        break;
                    }}
                    net::publish([1.0, 2.0, 3.0]);
                    yield 10;
                }}
                net::stop();
                larp::log("host done");
            }}"#
        );
        let client_src = format!(
            r#"pub fn main() {{
                net::join("127.0.0.1:{port}", "pw");
                let seen = false;
                loop {{
                    if let Some((name, args)) = net::next_event() {{
                        larp::log(`client got ${{name}} ${{args.len()}} ${{args[0]}} ${{args[1]}} ${{args[2]}} ${{args[3]}}`);
                        seen = true;
                    }}
                    if seen {{
                        if let Some(phase) = net::state_get("phase") {{
                            larp::log(`phase ${{phase}}`);
                            if let Some(r) = net::remote() {{
                                larp::log(`remote ${{r.len()}}`);
                                net::emit("done", [42]);
                                break;
                            }}
                        }}
                    }}
                    yield 10;
                }}
                yield 300;
                larp::log("client done");
            }}"#
        );
        let h = std::thread::spawn(move || drive("host", "\"net\"", &host_src, "host done"));
        let c = std::thread::spawn(move || drive("client", "\"net\"", &client_src, "client done"));
        let (h, c) = (h.join().unwrap(), c.join().unwrap());
        assert!(h.contains(&"host:Info:host got done 42".to_owned()), "host: {h:?}");
        assert!(h.contains(&"host:Info:host done".to_owned()), "host: {h:?}");
        assert!(c.contains(&"client:Info:client got hi 5 1 2.5 x true".to_owned()), "client: {c:?}");
        assert!(c.contains(&"client:Info:phase play".to_owned()), "client: {c:?}");
        assert!(c.contains(&"client:Info:remote 3".to_owned()), "client: {c:?}");
    }

    /// The shipped demo pair: the manifests are valid, and the two scripts,
    /// on the port of this test instead of 7777, reach a shared round.
    #[test]
    fn the_coop_demo_scripts_play_together() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/examples/scripting-coop");
        for name in ["coop-host", "coop-join"] {
            let m = larp_script::Manifest::read(&dir.join(name).join("script.toml")).unwrap();
            assert!(m.allows("net"), "{name}");
        }
        let port = free_port().to_string();
        let read = |name: &str| {
            std::fs::read_to_string(dir.join(name).join("main.rn")).unwrap().replace("7777", &port)
        };
        let (host_src, join_src) = (read("coop-host"), read("coop-join"));
        let h = std::thread::spawn(move || drive("coop-host", "\"net\"", &host_src, "other player at"));
        let c = std::thread::spawn(move || {
            let lines = drive("coop-join", "\"net\"", &join_src, "in the game");
            // The link outlives the script (it belongs to the thread), and the
            // client keeps sending its last position: the host logs once a second.
            std::thread::sleep(Duration::from_millis(2500));
            lines
        });
        let (h, c) = (h.join().unwrap(), c.join().unwrap());
        assert!(h.iter().any(|l| l.contains("player two is ready")), "host: {h:?}");
        assert!(h.iter().any(|l| l.contains("other player at")), "host: {h:?}");
        assert!(c.iter().any(|l| l.contains("welcome from host, round")), "client: {c:?}");
        assert!(c.iter().any(|l| l.contains("in the game: round 1")), "client: {c:?}");
    }

    #[test]
    fn without_the_grant_every_net_call_stops_the_script() {
        let lines = drive("n", "", "pub fn main() { net::status(); }", "not been granted");
        assert!(lines.iter().any(|l| l.contains("not been granted `net`")), "{lines:?}");
    }

    #[test]
    fn misuse_stops_the_script_with_a_reason() {
        let cases = [
            ("pub fn main() { net::emit(\"x\", []); }", "no link"),
            ("pub fn main() { net::host(99999, \"\"); }", "is not a port"),
            ("pub fn main() { net::join(\"not an address\", \"\"); }", "is not an address"),
            (
                "pub fn main() { net::host(0, \"\"); net::emit(\"x\", [[1]]); }",
                "must be (), a bool, an integer, a float or a string",
            ),
            ("pub fn main() { net::host(0, \"\"); net::host(0, \"\"); }", "already active"),
        ];
        for (src, want) in cases {
            let lines = drive("m", "\"net\"", src, want);
            assert!(lines.iter().any(|l| l.contains(want)), "{src}: {lines:?}");
        }
    }

    #[test]
    fn calls_while_disconnected_return_false_instead_of_stopping() {
        let src = r#"pub fn main() {
            net::host(0, "");
            larp::log(`emit ${net::emit("x", [])}`);
            larp::log(`status ${net::status()}`);
            larp::log(`remote none ${net::remote().is_none()}`);
            net::stop();
            larp::log(`after ${net::status()}`);
        }"#;
        let lines = drive("d", "\"net\"", src, "after");
        assert!(lines.contains(&"d:Info:emit false".to_owned()), "{lines:?}");
        assert!(lines.contains(&"d:Info:status waiting".to_owned()), "{lines:?}");
        assert!(lines.contains(&"d:Info:remote none true".to_owned()), "{lines:?}");
        assert!(lines.contains(&"d:Info:after idle".to_owned()), "{lines:?}");
    }
}

#[test]
fn a_host_without_fields_says_so() {
    // The plain test host has no field map.
    let (mut e, host, _) = run(&[("x", r#"pub fn main() { mem::get_int("hp"); }"#)], DEFAULT);
    e.tick();
    assert_eq!(state_of(&e, "x"), State::Failed);
    assert!(host.lines().iter().any(|l| l.contains("not been granted")));
}

#[test]
fn trigonometry_is_available() {
    let (mut e, host, _) = run(
        &[(
            "m",
            r#"pub fn main() {
                larp::log(`${larp::sin(0.0)} ${larp::cos(0.0)} ${larp::atan2(1.0, 1.0) * 4.0}`);
            }"#,
        )],
        DEFAULT,
    );
    e.tick();
    assert!(
        host.lines().iter().any(|l| l.starts_with("m:Info:0.0 1.0 3.14159")),
        "{:?}",
        host.lines()
    );
}

#[test]
fn the_documented_example_loads_and_runs() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/examples/scripting");
    let host = Arc::new(TestHost { clock: AtomicU64::new(0), lines: Mutex::new(Vec::new()) });
    let mut engine = Engine::new(Box::new(RuneRuntime::new().unwrap()), host.clone());
    assert!(engine.load_dir(&root).is_empty());
    engine.tick();
    host.advance(1000);
    engine.tick();
    let lines = host.lines();
    assert!(lines.contains(&"hello:Info:hello from a script".to_owned()), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("one second later (1000 ms)")), "{lines:?}");
}
