# Scripting runtime: Rune

Decision (Phase 0 spike, 2026-12-10): **Rune 0.14.2**, pinned `=0.14.2`.

## What the spike showed

- The host resumes a script generator once per frame from synchronous code:
  `vm.execute(["main"], ())?.into_generator().into_owned()`, then
  `Generator::resume(value)`. The value passed in is the result of the
  script's last `yield`. No async runtime is involved.
- Pure Rust: no C compiler step on Linux. `cargo check --target x86_64-pc-windows-msvc`
  passes. Not run on Windows itself or under Wine.
- Default modules have no filesystem, network or process access. With
  `Context::with_config(false)` there is no stdout either (`println!` does not compile).
- A per-slice instruction budget (`rune::runtime::budget`) stops a script that
  never yields. Rune reports it as ``Halted for unexpected reason `limited` ``;
  a test pins that text.
- One slice of a tiny script resumed in about 140 µs in a debug build including
  the first call; no release-build numbers yet, and nothing compared with Lua.

## Costs to keep in mind

- Pre-1.0: 0.14.0 rewrote the VM. Upgrades need a review; keep the exact pin.
- The VM is not `Send`: the engine lives on the thread that ticks it.
- Fallback if Rune stops fitting: `mlua` with Luau behind the same
  `ScriptRuntime` trait (`larp-script`).
