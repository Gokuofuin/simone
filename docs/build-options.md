# Build options for a faster simone.exe

This document is for people who build simone from source for their own PC. The normal release build (`cargo build --release -p simone`) is not changed. The options below are extra.

The title is limited by the CPU. Faster code from the compiler is a direct gain. These options do not change what simone does. They change how it is compiled.

## 1. The `fast` profile

```powershell
cargo build --profile fast -p simone -j 6
```

- `fast` inherits `release`. It adds fat LTO (whole-program, across all crates and the standard library) and one codegen unit.
- The output is `target\fast\simone.exe`, in its own folder. It does not replace the release build.
- The build is slower than the release build (fat LTO and one codegen unit use one thread for the long code-generation step). Do not use it for quick checks.
- `debug = "line-tables-only"` stays on, so the `.pdb` file can still name functions and lines in a crash report.

## 2. Target CPU (`x86-64-v3`)

For a CPU with AVX2 (Intel Haswell and later, AMD Zen and later), let the compiler use AVX2, BMI1, BMI2, FMA, LZCNT and MOVBE:

```powershell
$env:RUSTFLAGS = "-C target-cpu=x86-64-v3"
cargo build --profile fast -p simone -j 6
Remove-Item Env:RUSTFLAGS
```

- Set `RUSTFLAGS` in the environment for this build only. Do not put it in a committed `.cargo\config.toml`, because the exe then fails on a CPU without AVX2 (it stops with an illegal instruction).
- Cargo builds again from the start when `RUSTFLAGS` changes. Use a separate `CARGO_TARGET_DIR` for each flag set if you switch often.
- The title needs AVX2 itself, so every PC that can run the title can run this build.

Known effects of AVX2 in simone's own code:

- Some libraries pick AVX2 code at compile time when the flag is on (`zlib-rs`, `memchr`). They pick it at run time otherwise. The result is the same.
- Rust does not fuse multiply and add by itself, so floating-point results do not change.
- The hooks and trampolines that run inside the title's own functions (`apps/simone/src/hooks.rs`, `subrender.rs`, `crates/simone-loader/src/after.rs` and `replay.rs`) save only the low 128 bits of `xmm0` to `xmm5`. Code compiled for AVX2 writes its 128-bit results with VEX encoding, and that clears the upper half of the `ymm` register. A hook placed in the middle of a title function (not at its entry) could see the upper half of a live `ymm` value cleared. The title calls at function entries are safe, because the calling convention makes the upper halves volatile. If a run with this build shows wrong pictures or crashes that the plain build does not show, build again without the flag first.

## 3. The `mimalloc` feature

```powershell
cargo build --profile fast -p simone --features mimalloc -j 6
```

- Makes mimalloc (Microsoft) the allocator of the Rust code in the process. The default is off.
- Only memory that goes through the Rust allocator moves. The title's own `malloc`, `VirtualAlloc`, the graphics runtime and the driver keep the system heaps.
- With `--features diagnostics` too, the counting allocator of the memory lines wraps mimalloc.
- The first build needs the `mimalloc` crate (cargo fetches it) and a C++ compiler (the Visual Studio build tools).
- Expect more committed memory (mimalloc keeps freed pages for about one second before it returns them).

## 4. PGO (profile-guided optimization)

PGO builds the program twice. The first build counts what the code does. You run it, and the counts go to files. The second build uses the counts to place and inline code for the real workload.

Rules:

- The instrumented build and the final build must come from the same source and the same compiler.
- Use the same `RUSTFLAGS` (apart from the PGO flag) and the same features in both builds.
- Do not build the final build while a game run is in progress. A compile makes a CPU-bound run slow.

### 4.1 One-time set-up

```powershell
rustup component add llvm-tools --toolchain 1.98.1
```

The tool is `llvm-profdata.exe` in
`%USERPROFILE%\.rustup\toolchains\1.98.1-x86_64-pc-windows-msvc\lib\rustlib\x86_64-pc-windows-msvc\bin\`.

### 4.2 Instrumented build

```powershell
$data = "$env:TEMP\simone-pgo-data"
New-Item -ItemType Directory -Force $data | Out-Null
$env:RUSTFLAGS = "-C target-cpu=x86-64-v3 -C profile-generate=$data"
cargo build --profile fast -p simone --features "mimalloc pgo-dump" -j 6
Remove-Item Env:RUSTFLAGS
```

- The feature `pgo-dump` is needed only here. It links the profiler runtime's write function and writes the profile at every clean end of the process and every 60 seconds.
- Without this feature the profile is written only when the process leaves through `exit`. The title ends the process with `TerminateProcess`, and then nothing is written.
- `SIMONE_PGO_DUMP=0` turns the writing off. `SIMONE_PGO_DUMP=30` writes every 30 seconds instead of 60.
- The instrumented exe is slower than the normal one. Play a normal session (start, a walk in the world, the menu), then close the window.
- Cargo also runs build scripts and procedural macros with the instrumentation, and they write `.profraw` files into the same folder at build time. Delete all files in the folder after the build. Before the run, set `LLVM_PROFILE_FILE` so that the profile of simone has its own name:
  `$env:LLVM_PROFILE_FILE = "$data\simone_%m.profraw"`.
- The runtime merges every run into the same file (`simone_<id>_0.profraw`), so more runs make a better profile. Delete the file to start again.

### 4.3 Merge

```powershell
$prof = "$env:USERPROFILE\.rustup\toolchains\1.98.1-x86_64-pc-windows-msvc\lib\rustlib\x86_64-pc-windows-msvc\bin\llvm-profdata.exe"
$files = (Get-ChildItem "$data\simone_*.profraw").FullName
& $prof merge -o "$data\merged.profdata" $files
```

### 4.4 Final build

```powershell
$env:RUSTFLAGS = "-C target-cpu=x86-64-v3 -C profile-use=$data\merged.profdata -C llvm-args=-pgo-warn-missing-function"
cargo build --profile fast -p simone --features mimalloc -j 6
Remove-Item Env:RUSTFLAGS
```

- Do not add `pgo-dump` to the final build.
- A few "profile data mismatch" or "no profile data" warnings for functions that differ between the two builds are normal.

## 5. Tests with the `fast` profile

`cargo test --profile fast -p simone-hle` fails two tests: `modules::audio::tests::the_coprocessor_table_has_room_after_its_last_method` and `modules::dstorage::queue_tests::the_queue_table_has_room_after_its_last_method`. They check that the spare entries of a method table are different functions. With fat LTO and one codegen unit the compiler makes the identical stubs one function. The tests pass with the `release` profile. The merged stubs return the same result, but a log line about an unknown method then cannot tell the slots apart.
