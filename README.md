# simone

**Xbox Series titles on a normal Windows PC, tuned for 8 GB graphics cards and 6-core processors.**

[Website and download](https://getsimone.pages.dev) | [Settings for 60](#the-settings-that-we-use) | [Measured results](#where-we-are) | [Help](#if-something-goes-wrong)

Most PCs are not high-end PCs. simone is for the others. We play and measure on one modest machine, and a change stays only if it helps that machine or costs it nothing.

simone holds no game. You bring your own files, and they stay on your PC.

## The target: 60 on the screen

The target is 60 pictures a second on an 8 GB card. The game makes 30 of them, and frame generation makes the other 30.

This is not the same as 60 frames from the game. The picture moves like 60, but the controls react like 30. All numbers on this page give both values.

## Where we are

The test PC: Ryzen 5 5600 (6 cores), GeForce RTX 4060 8 GB, 32 GB of RAM, Windows 10, a screen of 1920x1080. We have no results for a slower PC.

| Scene, 27 December 2026 | From the game | On the screen |
|---|---|---|
| On foot, after the scene settles | 30 | 59 to 60 |
| Busy street | 25 | about 50 |
| Fast drive through the city | 22 to 24 | 44 to 48 |

- The first run, on 8 December 2026, made 15 to 27 frames a second.
- In a run of 22 minutes, the game held 30 for about 70 % of the time.
- A drive does not hold 60 yet. That is the open work.
- The build of 28 December 2026 starts sooner. The wait at the menu fell from 22.6 to about 8 seconds, and the longest stop when the world appears fell from 2.3 seconds to about 1 second.

## The settings that we use

Set these on a PC with an 8 GB card. The first group is in the game (press **F10**).

| Setting in F10 | Value | Why |
|---|---|---|
| Resolution | 1920x1080 | |
| Upscaler | DLSS, performance mode | The card draws 960x544, and the upscaler makes the full picture. Use FSR or XeSS on other cards. |
| Frame generation | 2x | Shows two pictures for each frame of the game. DLSS frame generation needs an RTX 4000 card or newer. FSR and XeSS work on other cards. |
| Reflex | Boost | Lowers the input lag. NVIDIA only. |
| Texture detail | 1 level down | Keeps the textures inside 8 GB. |
| Ray tracing options | Low or off | |
| Global illumination | Medium | Low can flicker in dark places. |

The second group is in `options.ini`, in the folder of the release package. simone reads it at the start.

| Key in `options.ini` | Value | Why |
|---|---|---|
| `frame_cap` | `25-30` | The game runs at an even 25, and goes to 30 when the scene is light enough. Even frames look smoother than a rate that jumps. |
| `defer_record` | `stream` | Spreads the draw work over more processor cores. |
| `perf_set` | `combined` | Turns on a set of shorter paths for the draw work. |
| `stream_adapt` | `on` | Gives the textures more card memory while the card has room. |
| `pipeline_wait` | `8` | A new shader holds a frame for 8 ms at most. |
| `lod_scale` | `0.5` | Far objects lose detail earlier. |
| `ped_density`, `vehicle_density` | `0.25` | Fewer people and vehicles. If a mission needs them, set `1`. |
| `cpu_reserve` | `1` | Keeps one processor free for Windows. If you run nothing else, set `0`. |

The Series S mode also lowers some detail by itself. The start script `bin\launch.ps1` sets these values:

- Vehicles far away use simpler models (`vehicle_lod_bias=-0.5`).
- Objects more than 40 m away use simpler models earlier (`SIMONE_FAR_LOD=40:4`).
- The shadows of moving things near lamps change in every second frame (`SIMONE_SHADOW_HALF=1`).

One setting is in Windows: **turn on Developer Mode**. Open the Start menu and search for "developer settings". The graphics driver then does not compile the shaders a second time in the background. In our tests, that second compile filled the shader memory of the card and ended the game. Without Developer Mode simone also runs, but the driver does this work.

Start the Series S mode with `series-s.cmd`. The Series X mode needs 12 GB of card memory.

## How we got there

Settings alone were not enough. These changes in the code did the most. We measured each one on the test PC.

| Change | Result |
|---|---|
| The draw commands of the game are noted, and a pool of threads sends them to the card | A heavy frame fell from about 71 ms to 56.7 ms |
| Shorter paths for descriptors, waits and uploads | 4.3 ms less for each frame (8 %) |
| A build for modern processors (AVX2, link-time optimization) | 46.3 ms to 43.6 ms |
| Only the changed blocks of a buffer go to the card | About 91 % less data sent |
| The texture memory grows while the card has room | Refused texture requests fell from millions a minute to 0 |
| Background jobs of the game no longer push in front of the frame | About 1 ms less for each frame |
| Simpler models past 40 m, and packed values between the shader stages | About 3 ms less card time at a street at night |
| The driver does not compile the shaders a second time (needs Developer Mode) | About 250 MB less card memory. With a small shader memory, 0 of 4 test runs crashed, and 11 of 12 crashed before. |
| An index of the finished shaders | The wait at the menu fell from 22.6 to about 8 seconds |
| Fewer people, fewer vehicles and less far detail (settings) | Processor load from about 7.8 to 6.2 cores |

Some ideas failed. The [development guide](docs/Development_Guide.md) records them too, with the numbers and the reasons.

## Your PC

| Part | You need |
|---|---|
| Windows | 10 or 11, 64-bit |
| Processor | 64-bit with AVX2. We test with 6 cores. |
| Graphics card | Mesh shaders and 8 GB: NVIDIA RTX 2000, AMD RX 6000 or Intel Arc, or newer. GTX 10, RX 5000 and Vega cards do not work. |
| RAM | 16 GB. simone uses about 11 GB. Let Windows manage the size of the page file. |
| Disk | About 20 GB free on an SSD for the shader cache |

## First start

1. Download the newest zip from the [website](https://getsimone.pages.dev). Unpack it into a new folder.
2. Open `launcher.cmd` and select the folder with your files.
3. Click **Use the recommended settings for this PC**, then **Start game**.
4. Wait. The first start builds the shaders for your card, and this takes 10 to 30 minutes. Later starts are much faster.
5. Press **F10** and compare your values with the tables above.

Keys: **F10** opens the settings, **F9** shows the frame rate and the memory, **F6** releases the mouse.

To update, unpack the new zip into a new folder and copy your `data\` folder into it. It holds your saves.

## If something goes wrong

| You see | Do this |
|---|---|
| Short stops in a drive | Set `pipeline_wait = 8`. Close other programs. |
| Textures that arrive late | Set `stream_adapt = on` and texture detail to 1 level down. |
| A grey or blue pause menu | Set `stream_adapt = off` and `stream_budget = default`. |
| "memory allocation failed" | Let Windows manage the size of the page file. |
| The graphics card is lost (exit `-2005270523`) | Turn on Developer Mode in Windows. On an NVIDIA card, also set the [shader memory](docs/troubleshooting-and-crashes.md). If it comes back, send the logs. |

More answers: [crashes and faults](docs/troubleshooting-and-crashes.md), [questions](docs/faq.md), [controls](docs/controls-and-input.md), [all switches](docs/environment-variables.md).

To report a fault, click **Zip logs for a report** in the launcher and attach the zip to an issue. simone removes your Windows user name from it. Results from other PCs with 8 GB cards help us most.

**Never run a command from an issue comment.** Fixes come only in a release.

## Build it

You need the Visual Studio 2022 C++ build tools, the Windows SDK and rustup.

```
cargo build --release -p simone
cargo test --workspace
```

Put `target\release\simone.exe` into the `bin\` folder of a release package. The file `bcpack-tables.bin` must be beside it. The package has this file, and the repository does not. For the fast build that we use, read [build options](docs/build-options.md).

Do you want to change the code? Read [AGENTS.md](AGENTS.md) first. The most important rule: no game file, shader cache or crash dump goes into this repository.

## Licence and origin

simone is free software under the [GPL-3.0-or-later](LICENSE). It is a modified version of earlier free software. [NOTICE.md](NOTICE.md) names the projects and authors that it builds on.

simone is an unofficial project. No console maker, game developer or publisher supports or approves it.
