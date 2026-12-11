# larp-suiren

A personal fork of [larpcity/larp](https://github.com/larpcity/larp) (itself descended from
[VIctory](https://github.com/Marvisak/VIctory)), a compatibility layer that runs an Xbox Series title
natively from files the user supplies. This fork is aimed at **Linux, under Wine, on AMD GPUs (RADV)**.

[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)

**This repository contains no game files, code or assets.** You need your own copy of the game. It is not
affiliated with or endorsed by the game's developer or publisher.

> **This is a fork, not the project.** For releases, support, Discord/Fluxer, the bug tracker and the normal
> install guides, go to **[larpcity/larp](https://github.com/larpcity/larp)**. Please do not report problems
> from this fork there. The upstream README is kept unchanged in
> [`docs/UPSTREAM-README.md`](docs/UPSTREAM-README.md), and its guides (`docs/`) still apply except where this
> file says otherwise. Upstream's `AGENTS.md` and `CONTRIBUTING.md` are the rules for contributing **to
> upstream**; they are kept here for reference.

## Why this fork exists

I used to maintain a fork of VIctory. Larp's history was rewritten when it split from VIctory, so the two no
longer share commits, and larp has since moved far ahead (it reaches a steady 30 fps in the world on this
setup, where my VIctory fork reached about 1.6 fps). This repository is the **new base**: larp's `main`, plus
the fixes and ports I still need that larp does not have. Everything I add is meant to be small, separate and
easy to take upstream.

## What I am trying to do

1. **Run the game well on Linux with an AMD card.** The test machine is a Ryzen 9 9900X with a Radeon RX 9060
   XT, Wine 11.x and Mesa RADV, on a spinning disk (which is a hard test for streaming).
2. **Carry over my VIctory-fork fixes, one at a time**, checking each against larp first, so that nothing is
   ported that larp already does. A list of the remaining ones is below.
3. **Keep upstream's rules for the parts that run on every platform**: anything specific to AMD, Linux or Wine
   stays behind runtime gates, and nothing here is meant to change behaviour on Windows NVIDIA.
4. **Run a Linux launcher that never deletes.** Upstream's `linux/setup.sh` and `common.sh` use `rm -rf` on
   variable paths, so I do not run them. I am replacing them with a launcher that only creates and links.

## What has been done so far

Each change lives on its own branch on top of `main`, so it can be reviewed or taken separately.

| Branch | What it does | State |
|---|---|---|
| `port/coherent-uavs` | `LARP_COHERENT_UAVS=off\|on\|only:<file>\|except:<file>`. Typed UAVs that a compute program shares across a barrier are made globally coherent. This fixes broken face and jaw animation on RADV. | Tested in game: Lucia's face is right. Other characters' scripted mouth animations are still wrong (see below). |
| `port/leave-out-lists` | `LARP_LEAVE_OUT` accepts `@file` lists (nested up to 4 deep), `#` comments and whitespace. | Unit-tested, not exercised in a long run. |
| `port/shader-small-fixes` | Three small shader fixes: refuse a second barycentrics interpolation mode, declare `UAVsAtEveryStage` for vertex and geometry programs with bound UAVs, and add `buffer_store_{byte,short}_d16_hi`. | Unit-tested. |
| `integration/uav-rt-smallfixes` | All of the above plus a fix for host ray tracing under Wine (next paragraph), rebased into one straight line on `main`. This is the branch I play on. | Built and played. |
| `play/linux-v1.3.0` | A copy of upstream's `release/linux-v1.3.0`, which is where larp keeps its Linux scripts. | Unchanged from upstream. |

**Ray tracing under Wine.** Wine's built-in `d3dcompiler_47` has no `InterlockedAdd` on
`RWByteAddressBuffer`. Larp's instance-copy pass used it, failed to compile, and host ray tracing stayed off, so
the world was drawn with no ray-traced lighting. Declaring the miss counter as a structured UAV (the same
workaround larp already applies to its copy pass) makes the pass compile; the world is then lit. A test that
compiles the shader under Wine covers it.

`main` is upstream's `main` plus this README only.

## Known problems

- **NPC scripted mouth animation** is still partly wrong, in a different way from before: the mouth no longer
  hangs open but stops partway. Two compute shaders are still refused by the converter ("a wave sum of 16-bit
  floats where not every lane runs"), and I suspect they belong to the face pipeline. Not confirmed.
- **Loading from a hard disk is slow** (about 15 MB/s when anything else reads the same disk), and in one
  scene change the cutscene ran ahead of the streaming and left the player in an unloaded area. Whether that is
  only slowness or a real streaming bug is not settled; it needs a repeat with a quiet disk.
- `LARP_WINE_NO_SPARSE` logs an NVIDIA-specific message on AMD under Wine. It is harmless here.

## Still to port from my VIctory fork

Root CBV read as a bounded raw view; `write_mapped` walking regions; missing carry-in and mask phi on an
untracked mask; loop report round and lane counts; indexed byte and 16-bit buffer loads and stores; `readlane`
after a reduction; a per-frame "left out" count for `LARP_LEAVE_OUT`; and the no-delete Linux launcher above.
A few more are marked "check that they are still needed".

## Building and testing on Linux

The game is a Windows program, so it is cross-built for `x86_64-pc-windows-msvc` and run under Wine.

- Toolchain: Rust (pinned by `rust-toolchain.toml`), `clang-cl`, `lld-link`, `llvm-lib`, and the MSVC CRT and
  Windows SDK fetched with [`xwin`](https://github.com/Jake-Shadle/xwin) (`splat --use-winsysroot-style`).
  Point the cargo `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_*` and `CC_x86_64_pc_windows_msvc` variables at them.
  `dxc` comes from your distribution.
- Build: `cargo build --release -p larp --target x86_64-pc-windows-msvc`
- Tests: `cargo test -p larp-shader --target x86_64-pc-windows-msvc --lib`, run under Wine
  (`CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER=wine`). The GPU tests need vkd3d-proton's `d3d12.dll`,
  `d3d12core.dll` and `dxgi.dll` beside the test binary and `WINEDLLOVERRIDES="d3d12,d3d12core,dxgi=n"`.
  Four GPU tests currently fail on `main` and on these branches alike: `a7_mbcnt_all_ones…`, `med3_bit2…`,
  `legacy_mul_of_zero…` and `point_samples_on_a_texel_edge…`.
- The Windows build instructions and the runtime files (Agility SDK, DLSS, FSR) are in
  [`docs/UPSTREAM-README.md`](docs/UPSTREAM-README.md).

## Credits and license

Almost everything here is other people's work: larp's maintainers and contributors, VIctory by Marvisak and
contributors, CNF's original `larp`, Darner, and XCL as a behavioural reference. The full list and thanks are in
[`docs/UPSTREAM-README.md`](docs/UPSTREAM-README.md#credits-contributors--license). Do not port code from
projects under licenses that are not compatible with GPL-3.0-or-later.

Licensed under **GPL-3.0-or-later**. See [LICENSE](LICENSE).
