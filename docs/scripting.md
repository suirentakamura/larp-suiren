# Scripting (fork-local, opt-in)

Scripts run inside the larp process, one slice per presented frame. This is a
fork-local feature: it is off unless the binary is built with
`--features scripting` (`apps/larp`), and it is not meant for upstream
(see `AGENTS.md`, non-goals).

## Layout

| Crate | Role |
|---|---|
| `larp-script` | Runtime-agnostic host: manifest and permissions, discovery, cooperative scheduler, reload, bounds-checked game-memory fields. No game, GPU or loader dependency. |
| `larp-script-rune` | The [Rune](https://rune-rs.github.io) runtime, the `larp` / `mem` / `net` script modules, and `start(dir, fields)` / `tick()` for the process. |
| `larp-coop` | Host-side two-player UDP: packet layer, handshake, events, shared store, entity interpolation. No scripting dependency. |
| `larp-game` (`script_fields`) | Per-build table of named memory fields. Empty until offsets are verified. |

`apps/larp/src/run.rs` calls `larp_script_rune::start(<data>/scripts, fields)` and adds
`larp_script_rune::tick` to `larp_gpu::queue::on_present` (a hook list now, not a
single slot). The engine is built on the first tick, on the presenting thread,
because Rune's VM is not `Send`.

## A script

A folder under `<data>/scripts/` (the data dir is `LARP_DATA_DIR`, or the
default), with a `script.toml` and its entry file:

```toml
name = "hello"
version = "0.1"
api = 1              # the host API version; another number is refused
entry = "main.rn"    # plain relative path inside the folder
permissions = []     # any of "memory.read", "memory.write", "net"
```

```rust
pub fn main() {
    larp::log("hello");
    loop {
        let waited = yield 1000;          // sleep 1000 ms; get the real time slept back
        larp::log(`woke after ${waited} ms`);
    }
}
```

- `yield <ms>` is `wait`. The frame tick wakes the script when its time has come.
- Scripts have no files, processes or stdout (Rune's core modules only). Anything else
  needs a permission in the manifest.
- A script that runs 2,000,000 VM instructions without a `yield` is stopped.
- An error stops only that script. Folders are loaded in name order.
- Output goes to the `tracing` log with a `script` field.

## API

`larp` (always): `log(text)`, `warn(text)`, `now_ms()`, and `sin(x)`, `cos(x)`,
`atan2(y, x)` (Rune has no trigonometry of its own).

`mem` (`memory.read`, and `memory.write` to store): named fields of the title's memory.
`mem::get_int(name)`, `mem::get_float(name)`, `mem::set_int(name, v)`, `mem::set_float(name, v)`.
A script never sees an address. A field's offset, type and whether it may be
written come from `larp_game::script_fields` for the running build. A wrong
name, kind, range, or a write to a read-only field stops the script with the
reason. **No fields are listed yet**: adding one means verifying its offset
against the build and nothing less.

`net` (`net`): one two-player link per process, direct UDP.

```text
net::host(7777, "password")                  // listens on every interface (LAN)
net::join("192.168.1.20:7777", "password")
net::status()      // "idle" | "waiting" | "connecting" | "connected" | "closed: why"
net::emit("name", [1, 2.5, "x", true, ()])   // reliable, in order; false if not connected
net::next_event()  // Some(("name", [args])) or None: poll it each slice
net::state_set("k", v)   net::state_get("k") // the host owns the store; () removes a key
net::publish([x, y, z, yaw])                 // your entity: up to 16 numbers, 30 per second
net::remote()      // the other player's entity, about 100 ms in the past, interpolated
net::is_host()  net::rtt_ms()  net::stop()
```

Events are polled (not callbacks) so a script stays one `yield` loop. Disconnected
calls return `false` rather than stopping the script; wrong use (no grant, a bad
address, an unsupported value, a name over 255 bytes) stops it with a message.

### What the link guarantees

- One host, one client. A wrong password or game tag is refused; a third player is told the host is full.
- Reliable messages arrive once, in order, over loss, duplication and reordering (tested at 25% loss).
  Messages are at most 1000 bytes; there is no fragmentation.
- State: the client sees a key change only after the host has applied it and sent it back.
  A joining client first receives the whole store (128 keys at most).
- Entity: full samples, no deltas; a lost one costs a moment of hold.
- The password only keeps strangers and mismatched games out. It is not encryption, and
  anyone on the path can read or forge packets. Use a LAN or VPN you trust.
- No NAT traversal and no relay: the host needs a reachable address (LAN, VPN, or a forwarded port).
- The title's own sockets are untouched (`larp-hle` `net.rs` still pins it to loopback).

Reload is `Engine::reload()`; nothing triggers it yet (a hotkey or console
command is a later step).

## Demo: two players

`docs/examples/scripting-coop/` has a pair of scripts. Copy `coop-host/` to
`<data>/scripts/` on one machine and `coop-join/` on the other (edit the address in
`coop-join/main.rn` to the host's, port 7777). Each player "walks" a circle that the
other sees interpolated; the client announces itself, the host answers with a
welcome, and the host counts rounds in the shared store every 5 seconds. It uses only
the link: no game memory, since no fields are verified yet.

## Status

Done: manifest and permissions, scheduler, Rune runtime, startup wiring, `mem`
(mechanism only, no fields), `larp-coop`, `net`, the two-player demo.
Not done: any game fields (so nothing yet moves a real in-game player), a reload
trigger, and a run on two machines or against the game.

Tested on Linux: `cargo test -p larp-script -p larp-script-rune -p larp-coop -p larp-game`
(the net tests use real UDP on 127.0.0.1).

The Windows-only crates build on Linux for `x86_64-pc-windows-gnu` with the MinGW-w64
toolchain (`rustup target add x86_64-pc-windows-gnu`; the MSVC target does not work there).
With that target, the `larp` binary compiles with and without `--features scripting`,
links, and starts under Wine (`larp.exe --help`). Under Wine the `larp-gpu` queue tests
(including the new present-hook test) and the `larp-hle` gameinput tests pass. Test
executables need `WINEPATH=/usr/x86_64-w64-mingw32/bin` for the MinGW runtime DLLs and
`RUSTFLAGS="-C link-arg=-luuid"` for `larp-gpu` (see CONTRIBUTING.md).

**Not done:** scripts have not run inside the title (this needs the game files and a
GPU), and nothing was run between two machines or two Wine instances.
