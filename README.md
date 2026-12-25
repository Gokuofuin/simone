# simone

simone is a compatibility layer. It runs Xbox Series titles natively on Windows, from files that you supply. The title's own x86-64 code runs unchanged in the simone process. simone supplies the platform under that code: the system APIs, D3D12.X on host D3D12, the shaders and the data formats.

simone runs on NVIDIA, AMD Radeon and Intel Arc cards.

Website and download: <https://getsimone.pages.dev>

**This repository contains no game files, game code or game assets.** You supply your own files. simone is not affiliated with or endorsed by any game developer or publisher.

---

## Requirements

| Part | Minimum |
|---|---|
| Operating system | Windows 10 or Windows 11, 64-bit |
| Graphics card | A card with mesh shaders: NVIDIA RTX 2000 or newer, AMD Radeon RX 6000 or newer, Intel Arc |
| Graphics memory | 8 GB. 12 GB or more for the full picture. |
| Memory | 16 GB. simone needs about 11 GB. Set the Windows page file to "System managed". |
| Files | Your own copy of the title |

RX 5000, Vega and GTX 10 cards do not have mesh shaders. simone does not run on them.

---

## Quick start

1. Unpack the release package into a new, empty folder. To update, use a new folder too, and copy your old `data\` folder into it. That folder holds your saves and settings.
2. Open `launcher.cmd`.
3. On the **Start** tab, click **Browse...** and select the folder with your files.
4. Click **Use the recommended settings for this PC**.
5. Click **Start game**.

At the first start, simone builds the shaders for your card. This takes 10 to 30 minutes. A panel at the top of the screen counts the shaders. The game is not frozen. Later starts take seconds. An update that changes the shader translation builds the shaders again.

While the game runs:

| Key | What it does |
|---|---|
| **F10** | Opens the graphics settings. A change takes effect at once. |
| **F9** | Shows the frame rate, the frame times and the memory use. |
| **F6** | Releases the mouse, or captures it again. |

On a laptop, or on a PC that also has graphics in the CPU, open **Windows Settings → System → Display → Graphics**. Set `bin\simone.exe` to **High performance**.

### Which console the launcher picks

| Graphics memory | Console | Result |
|---|---|---|
| 12 GB or more | Xbox Series X | The full picture |
| 8 to 10 GB | Xbox Series S | Lower detail. Textures are one level lower. |

---

## Settings

### The launcher

| Tab | What it holds |
|---|---|
| **Start** | The folder with your files, the recommended settings, the console, the language |
| **Graphics** | Resolution (ultrawide too), display, frame rate cap, upscaler, frame generation, low latency, detail |
| **Controls** | Mouse and keyboard, button prompts (key caps, PlayStation, Xbox), your keys |
| **Problems** | One fix for each symptom, the expert settings, and one button that sets all values back to the defaults |

Each setting has a short text that tells what it does. The launcher hides the options that have no effect on your card.

### Upscalers and frame generation

- Upscalers: NVIDIA DLSS, AMD FSR and Intel XeSS.
- Frame generation: DLSS (NVIDIA RTX 4000 and newer), FSR and XeSS. Frame generation needs an upscaler.
- NVIDIA Reflex and AMD Anti-Lag 2 lower the input lag.

Frame generation doubles the frames that you see. It does not make the game react faster. For 60 frames a second with 2x frame generation, the game itself must make 30.

### options.ini

`options.ini` in the package folder holds the settings that apply at the start: the frame rate cap, the stream budget for 8 GB cards, the CPU cores, the pipeline wait and the crash fixes. Each line has a comment that tells what it does. `docs/environment-variables.md` lists every `SIMONE_*` switch that these settings set.

### Lower the load on your PC

These settings lower the processor load and make the frame times more even. They do not raise the frame rate. Set them in `options.ini` in the package folder. Without the package, set the switches. `docs/environment-variables.md` has the full text for each switch.

| Key in `options.ini` | Example | Switch | What it does |
|---|---|---|---|
| `frame_cap` | `20` | `SIMONE_FRAME_CAP`, `SIMONE_EVEN_PACING` | A frame cap of simone (15 to 60) with even frame times. The processor and the card rest between frames. With 2x frame generation you see two times this number. |
| `cpu_reserve` | `1` | `SIMONE_CPU_RESERVE` | Leaves this many processor cores to Windows and other programs. |
| `keep_resident` | `on` (default) | `SIMONE_KEEP_RESIDENT` | Keeps the memory of the game in RAM when its window loses the focus. |
| `lod_scale` | `0.5` | `SIMONE_LOD_SCALE` | Distance scale of object detail. Below 1, detail shows later at a distance. |
| `ped_density` | `0.25` | `SIMONE_PED_DENSITY` | People that the game puts in the world by itself (0 to 1). |
| `vehicle_density` | `0.25` | `SIMONE_VEHICLE_DENSITY` | Vehicles that the game puts in the world by itself (0 to 1). |
| `stream_adapt` | `on` (default) | `SIMONE_STREAM_BUDGET_ADAPT` | The stream memory for 8 GB cards grows while the card has room. Fewer textures arrive late. |

On a 6-core processor at a cap of 20, `lod_scale` and the two densities with the example values lowered the load from about 7.8 to about 6.2 processor cores. They did not lower the load of the graphics card. If a mission needs people or traffic and they are missing, set the two densities to `1`.

These changes work without a setting, and each has an off switch in `docs/environment-variables.md`:

- The replay threads and the audio decoder run at a higher priority, so a drive has fewer long frames (`SIMONE_REPLAY_PRIORITY`, `SIMONE_XMA_PRIORITY`).
- The audio decode runs on threads of simone (`SIMONE_AUDIO_DECODE_THREAD`).
- The priorities of the game threads have a cap on processors with 12 threads or fewer (`SIMONE_TITLE_PRIORITY_CAP`).
- The file reads use fewer workers and inflate whole buffers (`SIMONE_DSTORAGE_WORKERS`, `SIMONE_DSTORAGE_INFLATE`).
- The pipeline cache has one folder for each graphics driver version, so a driver update does not cause stalls in play. The first start after a driver update builds the cache again.

---

## Problems

| Symptom | What to do |
|---|---|
| Crash while the shaders are built (RX 9000, `amdxc64.dll`) | Set **Problems → Shader wave width → 32**. |
| Crash after the shader build, or later, with `exit -2005270523` (the graphics card is lost) | Keep **Problems → GPU crash data** on. simone learns from the crash, and the next start avoids it. If the crash comes again, send the logs. |
| Short stutters while you drive | Set **Problems → Pipeline wait → 8 ms**. |
| The map or the pause menu stays blue (8 GB cards) | Set `stream_budget = default` in `options.ini`. |
| FSR frame generation stutters, flickers or shows black frames | Set **Problems → Frame generation pacing → simone**. Turn off the global Anti-Lag of AMD Adrenalin for simone. |
| "memory allocation of ... bytes failed" | Set the Windows page file to "System managed". |
| Your saves are gone after an update | Copy both `data\<title id>\saves\` and `data\<title id>\storage\` from the old folder. Do not put an extra folder level between them. Keep a backup first. |

### Report a bug

1. In the launcher, click **Zip logs for a report**. You can also run `bin\simone.exe zip-logs`. simone removes your Windows user name from the logs.
2. Open an issue in this repository.
3. Attach the zip. Give your graphics card, driver version, CPU, memory and the console that you play as.

> ⚠️ **Do not run commands or scripts from issue comments.** This applies most of all to lines with `iex`, `irm` or `powershell`. Bot accounts post malware as "fixes". Real fixes come in a release.
>
> Do not download "PC versions" or installers of console games from other sites. Many of them carry malware that steals accounts and passwords. simone contains no game, and the only way to play is with your own files.

---

## Build from source

Requirements:

- Windows 10 or Windows 11, 64-bit
- Visual Studio 2022 C++ build tools
- The Windows SDK (it supplies `dxc.exe`)
- rustup. `rust-toolchain.toml` sets the Rust version. rustup installs it at the first build.

Commands:

| Job | Command |
|---|---|
| Release build | `cargo build --release -p simone` |
| Development build (debug logs, debug switches) | `cargo build --profile diag -p simone --features diagnostics` |
| Profiling build (Tracy) | `cargo build --profile tracy -p simone --features tracy` |
| Fast build for your own PC (fat LTO, one codegen unit) | `cargo build --profile fast -p simone` |
| Tests | `cargo test --workspace` |
| Lints | `cargo clippy --workspace --all-targets` |

Copy `target\release\simone.exe` into the `bin\` folder of a release package.

simone reads the BCPack decode tables at run time from the file `bcpack-tables.bin`. The repository does not hold this file, and the exe does not contain it. The release package ships it in its `bin\` folder. A self-built `simone.exe` needs this file beside it. To use another place, set `SIMONE_BCPACK_TABLES` to the path of the file.

For a faster build on your own PC (target CPU with AVX2, the mimalloc allocator, PGO), read [docs/build-options.md](docs/build-options.md).

### Repository map

| Path | What it holds |
|---|---|
| `apps/simone` | The command-line front end (`simone.exe`): inspect, census, convert, run, zip-logs |
| `crates/simone-core` | Shared parts: paths, logs, and the guard that keeps game data out of the source tree |
| `crates/simone-pe` | Read-only analysis of PE32+ images and COFF import libraries |
| `crates/simone-loader` | Runs the title's x86-64 image natively. All patches of the image are here. |
| `crates/simone-hle` | The Xbox system APIs that the title imports |
| `crates/simone-gpu` | D3D12.X command streams and GPU memory on host D3D12, the upscalers, the overlay, the shader cache |
| `crates/simone-shader` | Xbox shader containers to host shaders |
| `crates/simone-formats` | Pure data formats: tiled textures, compressed textures, audio codecs |
| `crates/simone-pipeline` | Offline conversion of your data, with a cache outside the repository |
| `crates/simone-game` | All that is specific to one title: hooks, settings, button prompts |
| `crates/simone-tracy` | Tracy profiler instrumentation |
| `docs/` | Documents for players and testers |

### Rules for contributors

- Do not add game files, game code, game assets, shader caches, crash dumps or logs with game data to the repository. The file `.simone-root` marks the root of the source tree, and simone refuses to write output from your files below it. Do not move, rename or delete that file.
- Do not change the line endings of the shader sources. The shader cache hashes these files byte for byte.
- `AGENTS.md` holds all the project rules.

---

## Licence

Licence: GPL-3.0-or-later, see [LICENSE](LICENSE) and [NOTICE.md](NOTICE.md).
