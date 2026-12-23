# Setup, Quick Start & Save Migration Guide

> **Important:** This repository contains **only** the open-source `simone.exe` compatibility layer (`GPL-3.0-or-later`). It contains **no** game files, assets, or proprietary SDK DLLs.

---

## 1. Prerequisites & Folder Layout

To run the game, you need **two things**:
1. **The game folder of your own copy**, with `game_scarlett_master.exe` and all of the game's archive files in it.
2. **The full Simone runtime folder** (which includes `configure.cmd`, `series-s.cmd`, `series-x.cmd`, `options.ini`, `bin\dlss\`, `bin\fsr\`, `bin\shader-replace\`, and `bin\SDL3.dll`).

> [!WARNING]
> **Do not run `simone.exe` in an empty folder!**
> Downloading *only* `simone.exe` from GitHub Releases without the base Simone folder structure will fail immediately with:
> `Error: no replacement shaders: none of these folders exists: ...\shader-replace`
> Always extract the base Simone package first, then copy the enhanced `simone.exe` into `Simone\bin\simone.exe` (overwriting the existing file).

Expected `Simone\` folder layout:
```text
Simone\
├── configure.cmd
├── series-s.cmd
├── series-x.cmd
├── options.ini
├── controls.ini          (optional — see docs/controls.example.ini)
├── game-dir.txt          (created by configure.cmd)
├── mods\                 (optional — drop .dll / .asi trainers here)
├── mfg\                  (optional — drop MFGUnlocker winmm.dll here)
└── bin\
    ├── simone.exe          <-- replace this with the Enhanced release binary
    ├── launch.ps1
    ├── SDL3.dll
    ├── dlss\
    ├── fsr\
    └── shader-replace\
```

---

## 2. Step-by-Step First Launch

### Step 1 — Point Simone to your game folder
Double-click **`configure.cmd`** inside your `Simone\` folder and select your unpacked game directory (the folder containing `game_scarlett_master.exe`). This writes `game-dir.txt`.

### Step 2 — Apply the NVIDIA Shader Heap Fix (NVIDIA GPUs only)
By default, NVIDIA's D3D12 driver limits the shader heap to **512 MiB**, which causes **`exit -2005270523` (`0x887A0005` Device Removed)** right after the loading screen.

With the Enhanced `simone.exe`, you **do not** need NVIDIA Profile Inspector. Open **Windows PowerShell as Administrator** and run **one** line (replace the path with your actual `Simone\bin\simone.exe` path):

- **For 12 GB+ VRAM cards** (RTX 3060 12GB, 3080 12GB, 3090, 4070+, 5070+, 5080, 5090):
  ```powershell
  & "C:\path\to\Simone\bin\simone.exe" nv-profile --mb 2048
  ```
- **For 8–10 GB VRAM cards** (RTX 3060 Ti, 3070, 3070 Ti, 3080 10GB, 4060, 4060 Ti 8GB):
  ```powershell
  & "C:\path\to\Simone\bin\simone.exe" nv-profile --mb 1024
  ```

*(You can check the current setting anytime without admin rights using `& "C:\path\to\Simone\bin\simone.exe" nv-profile`.)*

### Step 3 — Laptop / Dual-GPU Users: Force Dedicated GPU
If your PC has both an Intel/AMD integrated GPU and a dedicated NVIDIA/AMD GPU, Windows may route `simone.exe` to the integrated GPU, causing **`exit -1073740791` (`WaterTarget`)** on startup:
1. Open **Windows Settings > System > Display > Graphics**.
2. Click **Add desktop app** and select `Simone\bin\simone.exe`.
3. Set GPU preference to **High Performance** (your dedicated RTX / Radeon GPU).

### Step 4 — Choose `series-s.cmd` or `series-x.cmd` by VRAM

| GPU VRAM | Recommended Launcher | Recommended `options.ini` | Recommended `F10` Menu Settings |
|---|---|---|---|
| **16–32 GB** (RTX 4080/4090/5070 Ti/5080/5090, RX 7900/9070 XT) | `series-x.cmd` | `stream_budget = default` | DLSS/FSR Quality, Frame Gen 2x–4x, Reflex On |
| **12 GB** (RTX 3060 12GB, 4070, 5070, RX 6700 XT / 9060 XT) | `series-s.cmd` *(or `series-x.cmd` w/ budget)* | `stream_budget = 3000` (if Series X) | DLSS/FSR Quality or Balanced, Frame Gen 2x |
| **8–10 GB** (RTX 3070, 3070 Ti, 3080 10GB, 4060 Ti 8GB) | **`series-s.cmd`** | `stream_budget = 2500` (8 GB cards: auto ≈2500 if unset) | DLSS Quality or Balanced, Frame Gen 2x, Texture Detail Default/-1 |
| **6 GB** (RTX 2060, 3060 Laptop, 4050 Laptop — *tight!*) | **`series-s.cmd`** | `stream_budget = 1500` | DLSS Performance, Texture Detail -2, close browsers/overlays |

> [!NOTE]
> **Do I always launch via `series-s.cmd` or `series-x.cmd`?**
> Yes! Do **not** double-click `simone.exe` directly — `series-s.cmd` and `series-x.cmd` set `SIMONE_CACHE_DIR`, `SIMONE_DATA_DIR`, `SIMONE_DLSS_PATH`, and `SIMONE_FSR_PATH`. You can right-click `series-s.cmd` or `series-x.cmd` and click **Send to > Desktop (create shortcut)** for one-click launching.

### Step 5 — Wait for Shader Precompilation at Startup!
On first launch (or after clearing `Simone\cache`), **all keyboard, mouse, and controller input is intentionally held** until the pipeline compilation counter at the top of the window reaches 100%. Once `play.log` prints:
```text
pipelines: every queued one is made, the title gets its input
```
your controller, keyboard, and mouse will immediately work!

---

## 3. Updating GPU Drivers or `simone.exe` (Clearing Shader Cache)

Whenever you:
- Update your **NVIDIA or AMD GPU driver**, OR
- Update `simone.exe` to a version with shader translator fixes (such as the **AMD `amdxc64` crash fix**),

**delete the `Simone\cache` folder** before launching! Old cached DXIL/pipeline blobs will otherwise continue to be loaded and can cause stutters or repeat crashes. *(Deleting `Simone\cache` never touches your saves — saves live in `Simone\data`.)*

---

## 4. Migrating Game Saves (from another port to Simone)

Saves are **100% compatible** with other ports of the same title and Simone because they all use the same Xbox save container format — **as long as you copy BOTH `saves` and `storage` into the exact folder level**:

1. **Close the game completely.**
2. Open your source save directory:
   - The `data\7952987A\` folder of the other port (a folder in `%LOCALAPPDATA%` or in the port's own folder).
3. Copy **both** the **`saves`** folder and the **`storage`** folder.
4. Paste them directly into **`Simone\data\7952987A\`** so the final paths are:
   - `Simone\data\7952987A\saves\`
   - `Simone\data\7952987A\storage\`

> [!IMPORTANT]
> If you only copy `saves` without `storage`, or accidentally create an extra nested folder (`Simone\data\7952987A\7952987A\saves`), the game will treat the profile as empty, start from scratch, and overwrite it! Always keep a backup copy first.
