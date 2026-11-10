# ChamberTech Stress Test

A Windows app that answers two questions about a tuned PC, and puts the answers on one report a
client can read:

1. **Is it stable?** Every core, the memory and the graphics card run under load while every
   answer is checked. One wrong result, one hardware error in the Windows log, or a crash fails
   the test.
2. **Is it faster?** A built-in, game-style benchmark run before and after the tune. The report
   shows the difference as a percentage, and says so when the difference is too small to be real.

## How I use it on a client PC

1. Type the client's name.
2. **Benchmark → Before the tune.** About 90 seconds.
3. Do the tune.
4. **Stability test → Full system**, the profile that matches the tune, 30 minutes or longer.
5. **Benchmark → After the tune.**
6. **Open client report → Save report.** One `.html` file that opens in any browser, or print it
   to PDF.

If the PC crashes or reboots mid-test, the next launch records that run as a failed result.

## Tests and profiles

Pick **what to test**, then a **profile** that matches what was tuned, then **how long**.

| Test | Profiles | Use it when |
|---|---|---|
| Full system | Balanced, Ryzen PBO / Curve Optimizer, All-core overclock, Memory tune, Graphics card tune | Final sign-off. The profile shifts time toward the part that was tuned |
| Processor | Balanced, Ryzen PBO / Curve Optimizer, All-core overclock | Dialling in a CPU tune without waiting on RAM and GPU phases |
| Memory | Memory | Dialling in XMP, EXPO or manual timings |
| Graphics card | Balanced, Overclock, Undervolt | Dialling in a GPU tune |

A single-part test only speaks for that part. Its report says "Processor: stable", not "Stable".

**Why the profiles differ** (from how the overclocking community validates each kind of tune):

- **Curve Optimizer and undervolts** fail on one core at top boost and light load, not under
  all-core load. That profile spends most of its time on single cores, each visit ending in a
  short idle.
- **All-core overclocks** fail on voltage and heat. That profile is mostly sustained AVX.
- **Memory tunes** are judged by coverage: how many times all tested RAM was written and read
  back. The report shows it as a percentage. Reviewers use about 2,000% as a pass bar and
  enthusiasts 4,000% or more, which takes hours, so use the 3 or 8 hour length for manual timings.
- **Graphics overclocks** artifact at full load and heat. **Undervolts** crash at 40-60% load and
  on load changes, which a flat full-load test never visits, so that profile steps the load.

**How long**

| Length | What it is good for |
|---|---|
| 10 min | Quick check. Obvious problems only |
| 30 min | Standard. A mild tune: XMP or EXPO, PBO, a small undervolt |
| 1 hour | Extended. A manual overclock or Curve Optimizer |
| 3 hours | Deep. Manual memory timings, aggressive per-core undervolts |
| 8 hours | Overnight. The enthusiast bar |

Runs longer than 45 minutes repeat the profile in rounds of about 30 minutes, so every phase is
visited cold and heat-soaked.

## The phases

| Phase | What it catches |
|---|---|
| Each core on its own | One core at a time at its top boost clock, integer then AVX, with an idle gap: per-core undervolts set too far |
| All cores at full heat | AVX2 or AVX-512 math on every thread: Vcore, load-line and cooling problems |
| Processor switching on and off | All cores, 10 s on / 2 s off: voltage dips on load changes |
| Memory | 80% of free RAM filled with a pattern and read back, then the inverse: unstable RAM timings |
| Memory and processor together | Half the threads on RAM, half on AVX: memory controller and hot-DIMM faults |
| Graphics card at full load | Full shading load, one frame per loop compared pixel for pixel: artifacts, overheating |
| Graphics card at changing load | Load stepped between 30% and 100% every 6 s: undervolts that crash at partial load |
| Everything at once | CPU and GPU together, 10 s on / 2 s off: power delivery problems |

The whole time, it watches the Windows System log for WHEA hardware errors, and reads
temperatures, clocks, power and voltage once a second.

**A fail is any of:** a wrong CPU result, a memory mismatch, a changed pixel, a graphics driver
stall, a WHEA error (corrected PCIe errors only warn), a temperature held above the stop limit,
or a crash. The test stops at the first one.

CPU results are compared with answers computed on a known-good machine and shipped inside the
app. They are never compared with a reference made on the PC being tested.

## What the benchmark measures

Everything renders off-screen at a fixed 1920×1080, so the monitor, V-Sync, G-Sync and frame caps
cannot change the result.

| Test | What it is | Rewards |
|---|---|---|
| Game logic | One thread updating a 150 MB world in an unpredictable order | CPU clock, RAM speed and timings |
| All cores | The verified math workloads on every thread | All-core overclock |
| Graphics | Heavy pixel shading, almost no CPU work | GPU overclock |
| Gaming | Game logic + 4,000 draw calls + shading every frame; median of 3 runs | Everything, like a real game |

The report shows average FPS and 1% low for the Gaming test, three sub-scores and one overall
score. Changes under 3% are labelled "no real change".

## What it does not prove

- A pass means zero errors for the length of that test. No test of any length proves a PC will
  never crash. Longer runs catch rarer faults.
- The CPU load is lighter than Prime95 Small FFTs or y-cruncher. For an overclock at the edge,
  still finish with those and with TM5 or Karhu for RAM.
- It cannot test RAM that Windows itself is using, cold-boot memory training, or idle stability.
- Scores compare a PC with itself. They are not 3DMark scores or in-game FPS.

## Temperatures need PawnIO

Windows only exposes CPU temperature, power and voltage through a kernel driver. The app reads
them through [LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor)
and the signed [PawnIO](https://github.com/namazso/PawnIO.Setup/releases/latest) driver. PawnIO is
a separate install; the app shows a notice with a link when it is missing. Without it, graphics
card sensors still work, CPU clock is estimated from Windows, and the stability verdict is
unaffected.

The app asks for administrator rights at launch for the same reason.

## Building

Builds run on GitHub Actions (`.github/workflows/build.yml`): it compiles the sensor helper,
runs the unit tests, builds the installer, then runs `chamber-stress-test.exe --selftest` on the
Windows runner. The self-test needs a clean run to pass, a run with one deliberately corrupted
result to fail, and the benchmark to produce scores.

Locally (macOS works for everything except the sensors):

```
cd src-tauri
cargo test
cargo run -- --selftest
```

`ui/` is plain HTML/CSS/JS. Open `ui/index.html` through any static server to preview it with
sample data (`mock.js`).

## Tuning knobs

| What | Where |
|---|---|
| Temperature warn / stop limits | `src-tauri/src/run.rs` (top) |
| Profiles and their phase mix | `PROFILES` in `run.rs` |
| Share of free RAM tested | `RAM_SHARE` in `run.rs` |
| Score reference values | `src-tauri/src/bench.rs` (top). Changing them breaks comparison with old reports |
| "No real change" margin | `MARGIN_PCT` in `ui/report.js` |
