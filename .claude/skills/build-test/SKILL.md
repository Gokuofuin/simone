---
name: build-test
description: Build simone.exe (release, diag or tracy profile), run the workspace tests, clippy and the format check, and read the results. Use after any code change and before you say that a change is done.
---

# build-test

> **STATUS: UNVERIFIED.** Nobody ran these commands on this PC yet (8 December 2026). The commands come from `README.md`, `Cargo.toml` and `apps/simone/Cargo.toml`. At the first run, correct this file and remove this banner.

## 1. Requirements

- Windows 10 or 11 x64.
- Visual Studio 2022 C++ build tools (the MSVC linker).
- The Windows SDK. It supplies `dxc.exe`. On 8 December 2026 `dxc` was not on `PATH` on the owner's PC, but the Windows Kits folder exists. If the build cannot find `dxc.exe`, find it under `C:\Program Files (x86)\Windows Kits\10\bin\<version>\x64\` and record here how the build finds it.
- rustup. `rust-toolchain.toml` pins Rust **1.98.1** (`x86_64-pc-windows-msvc`, rustfmt and clippy). The owner's PC had 1.95.0 as its default on 8 December 2026. The first cargo command in this folder downloads 1.98.1. Expect a wait the first time.

Run every command from the repository root.

## 2. Builds

```powershell
cargo build --release -p simone                                  # target\release\simone.exe
cargo build --profile diag -p simone --features diagnostics      # target\diag\simone.exe: debug logs and debug switches
cargo build --profile tracy -p simone --features tracy           # target\tracy\simone.exe: Tracy client on 127.0.0.1:8086
```

- Add `--features aftermath` for NVIDIA Aftermath.
- Each profile has its own folder under `target\`, so the builds do not replace each other.
- The release profile uses thin LTO across crates, so a release build is slow. For a quick compile check, use `cargo check -p <crate>`.
- To keep the PC usable, limit the jobs: add `-j 6` (or about 75% of the CPU threads).

## 3. Tests and checks

```powershell
cargo test -p <crate>                      # the crates that you changed
cargo test --workspace                     # all tests
cargo clippy --workspace --all-targets     # lints: no new warning
cargo fmt --all --check                    # format check (max_width 100)
```

- Tests in files: `crates/simone-shader/tests/gfx10_decode.rs`, `crates/simone-formats/tests/volume_depth_pitch.rs`, and unit tests in about 60 source files.
- `tools/audio-tests` (`simone-audio-tests`) tests the real HLE audio module natively.
- Read the summary line `test result: ok. N passed; 0 failed` of each test binary. Do not read the exit code through a pipe, because a pipe hides it.

## 4. Traps

- **Shader cache keys.** `crates/simone-shader/src/**/*.rs` and `crates/simone-gpu/src/shader_cache.rs` must stay LF. The cache hashes them byte for byte. Do not run `cargo fmt` (without `--check`) on them unless the task changes them. A change there means that every user builds all shaders again.
- **Game data.** Never give a test or a tool an output path inside the repository. `ensure_outside_repo` refuses it, and git must never see game data.
- **A compile is not a run.** These checks do not start a title. Say so in the report.

## 5. Verification record

Add one line for each real run: date, command, result.

- 2026-12-09, in a copy of the tree outside the repository (Controlled Folder Access stops in-repo builds), with `CARGO_TARGET_DIR` outside the repository: `cargo build --release -p simone -j 6` passed (3 min 21 s). `cargo test --workspace --no-fail-fast` passed, except 4 tests in `simone-shader` `emit::buffer_tests::gpu` that need an SM 6.6 GPU device (they fail the same way before the rename). `cargo clippy --workspace --all-targets` gave the same warnings per crate as before the rename.
- 2026-12-27: `simone-shader` has 6 tests that need an SM 6.6 GPU device (4 in `emit::buffer_tests::gpu`, 2 in `emit::packed_tests::drawn`). Windows 10 without the Agility SDK stops at SM 6.5, and a plain `cargo test` fails there with `no SM 6.6 device`. To run them on Windows 10: build with `cargo rustc -p simone-shader --lib --profile test -- -C link-arg=/EXPORT:D3D12SDKVersion,DATA -C link-arg=/EXPORT:D3D12SDKPath,DATA`, copy the Agility DLLs of the release package (`bin\D3D12\*.dll`) to a folder `D3D12` beside the test program in `target\debug\deps`, and start the test program with `--test-threads=1`.
