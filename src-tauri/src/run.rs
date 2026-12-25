//! The stability test: walks the load phases, watches sensors and the Windows error log, and
//! turns everything into one verdict. Also owns saved results and crash recovery.

use crate::bench::BenchResult;
use crate::events::{self, HwEvent};
use crate::gpu::GpuStress;
use crate::sensors::{Reading, Sensors};
use crate::stress::{self, Fault, Stress, HEAT, IDLE, INT, MEM};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// Temperature limits (°C). Hardware differs: Ryzen 7000/9000 sit at 95 by design, Intel
// throttles at 100. Warnings are notes on a passing report; the stop limits end the test.
pub const CPU_WARN_C: f32 = 95.0;
pub const CPU_STOP_C: f32 = 105.0;
pub const GPU_WARN_C: f32 = 85.0;
pub const GPU_STOP_C: f32 = 95.0;
pub const GPU_HOT_WARN_C: f32 = 100.0;
/// Share of free RAM the memory phase claims. Higher tests more but risks Windows paging.
const RAM_SHARE: f64 = 0.8;

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// One core at a time at its top boost clock.
    Cycle,
    /// Every core on AVX math.
    Heat,
    /// Pattern write and read-back over free RAM.
    Mem,
    /// Half the threads on RAM, half on AVX: heats the DIMMs and loads the memory controller.
    MemMix,
    /// Graphics card held at full load.
    Gpu,
    /// Graphics card stepped through partial loads, where many overclocks and undervolts fail.
    GpuVar,
    /// All cores switching on and off (no graphics load).
    Burst,
    /// Processor and graphics card together, switching on and off.
    All,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Cycle => "Each core on its own",
            Kind::Heat => "All cores at full heat",
            Kind::Mem => "Memory",
            Kind::MemMix => "Memory and processor together",
            Kind::Gpu => "Graphics card at full load",
            Kind::GpuVar => "Graphics card at changing load",
            Kind::Burst => "Processor switching on and off",
            Kind::All => "Everything at once",
        }
    }

    fn needs_gpu(self) -> bool {
        matches!(self, Kind::Gpu | Kind::GpuVar | Kind::All)
    }
}

/// A profile is a mix of phases. `mix` shares add up to 1.
///
/// Why these mixes (from how the community validates each kind of tune):
/// - Curve Optimizer / undervolts fail on a single core at top boost and light load, not under
///   all-core load, so that profile spends most of its time one core at a time.
/// - All-core overclocks fail on voltage and heat, so that profile is mostly sustained AVX.
/// - Memory tunes are judged by coverage (how many times all tested RAM was verified), and the
///   memory controller only shows faults with the CPU loaded too.
/// - Graphics overclocks artifact at full load and heat; undervolts crash at 40-60% load and on
///   load changes, which a flat full-load test never visits.
pub struct Profile {
    /// "full", "cpu", "memory" or "gpu"
    pub test: &'static str,
    pub id: &'static str,
    pub name: &'static str,
    pub blurb: &'static str,
    pub mix: &'static [(Kind, f64)],
}

use Kind::*;
#[rustfmt::skip]
pub const PROFILES: &[Profile] = &[
    Profile { test: "full", id: "balanced", name: "Balanced", blurb: "Any tune, or when you are not sure what was changed",
        mix: &[(Cycle, 0.18), (Heat, 0.20), (Mem, 0.20), (MemMix, 0.05), (Gpu, 0.10), (GpuVar, 0.12), (All, 0.15)] },
    Profile { test: "full", id: "per-core", name: "Ryzen PBO / Curve Optimizer", blurb: "Per-core undervolts: most time on single cores at top boost",
        mix: &[(Cycle, 0.40), (Heat, 0.12), (Mem, 0.13), (MemMix, 0.05), (Gpu, 0.08), (GpuVar, 0.10), (All, 0.12)] },
    Profile { test: "full", id: "all-core", name: "All-core overclock", blurb: "Intel or AMD manual overclock: mostly sustained AVX heat",
        mix: &[(Cycle, 0.12), (Heat, 0.38), (Mem, 0.12), (MemMix, 0.08), (Gpu, 0.08), (GpuVar, 0.07), (All, 0.15)] },
    Profile { test: "full", id: "memory", name: "Memory tune", blurb: "XMP, EXPO or manual timings: mostly memory coverage",
        mix: &[(Cycle, 0.08), (Heat, 0.10), (Mem, 0.42), (MemMix, 0.20), (Gpu, 0.05), (GpuVar, 0.05), (All, 0.10)] },
    Profile { test: "full", id: "graphics", name: "Graphics card tune", blurb: "GPU overclock or undervolt: mostly graphics, full and changing load",
        mix: &[(Cycle, 0.08), (Heat, 0.10), (Mem, 0.10), (Gpu, 0.25), (GpuVar, 0.32), (All, 0.15)] },

    Profile { test: "cpu", id: "balanced", name: "Balanced", blurb: "Single cores, all cores and load changes",
        mix: &[(Cycle, 0.45), (Heat, 0.40), (Burst, 0.15)] },
    Profile { test: "cpu", id: "per-core", name: "Ryzen PBO / Curve Optimizer", blurb: "Per-core undervolts: single cores at top boost",
        mix: &[(Cycle, 0.70), (Heat, 0.15), (Burst, 0.15)] },
    Profile { test: "cpu", id: "all-core", name: "All-core overclock", blurb: "Voltage and cooling under sustained AVX",
        mix: &[(Cycle, 0.20), (Heat, 0.60), (Burst, 0.20)] },

    Profile { test: "memory", id: "balanced", name: "Memory", blurb: "Pattern coverage, then memory with the processor loaded",
        mix: &[(Mem, 0.70), (MemMix, 0.30)] },

    Profile { test: "gpu", id: "balanced", name: "Balanced", blurb: "Full load and changing load",
        mix: &[(Gpu, 0.45), (GpuVar, 0.55)] },
    Profile { test: "gpu", id: "overclock", name: "Overclock", blurb: "Artifacts show at full load and heat",
        mix: &[(Gpu, 0.65), (GpuVar, 0.35)] },
    Profile { test: "gpu", id: "undervolt", name: "Undervolt", blurb: "Crashes show at partial load and on load changes",
        mix: &[(Gpu, 0.25), (GpuVar, 0.75)] },
];

pub const TESTS: &[(&str, &str)] = &[("full", "Full system"), ("cpu", "Processor"), ("memory", "Memory"), ("gpu", "Graphics card")];

pub fn profile(test: &str, id: &str) -> Result<&'static Profile, String> {
    PROFILES.iter().find(|p| p.test == test && p.id == id).ok_or_else(|| "Unknown test profile.".to_string())
}

/// Phases and their length in seconds. Long runs repeat the mix in ~30 minute rounds, so every
/// phase is visited cold and heat-soaked instead of once.
pub fn plan(total: f64, profile: &Profile, has_gpu: bool) -> Result<Vec<(Kind, f64)>, String> {
    let mix: Vec<(Kind, f64)> = profile
        .mix
        .iter()
        .filter(|(k, _)| has_gpu || !matches!(k, Kind::Gpu | Kind::GpuVar))
        .map(|&(k, share)| (if k == Kind::All && !has_gpu { Kind::Burst } else { k }, share))
        .collect();
    let sum: f64 = mix.iter().map(|m| m.1).sum();
    if sum <= 0.0 {
        return Err("This PC has no graphics card this test can use.".into());
    }
    let rounds = (total / 1800.0).round().max(1.0) as usize;
    Ok((0..rounds).flat_map(|_| mix.iter().map(move |&(k, share)| (k, total * share / sum / rounds as f64))).collect())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Sample {
    pub t: u32,
    pub cpu_temp: Option<f32>,
    pub gpu_temp: Option<f32>,
    pub cpu_clock: Option<f32>,
    pub gpu_clock: Option<f32>,
    pub cpu_power: Option<f32>,
    pub gpu_power: Option<f32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PhaseLog {
    pub name: String,
    pub start: f64,
    pub secs: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Stats {
    pub cpu_temp_max: Option<f32>,
    pub gpu_temp_max: Option<f32>,
    pub gpu_hot_max: Option<f32>,
    /// Fastest any core ran (MHz).
    pub cpu_clock_max: Option<f32>,
    /// Average clock while every core was loaded (MHz): the sustained all-core speed.
    pub cpu_clock_loaded: Option<f32>,
    pub gpu_clock_max: Option<f32>,
    pub cpu_power_max: Option<f32>,
    pub gpu_power_max: Option<f32>,
    pub cpu_vcore_max: Option<f32>,
    #[serde(skip)]
    loaded_sum: f64,
    #[serde(skip)]
    loaded_n: u32,
}

fn up(slot: &mut Option<f32>, v: Option<f32>) {
    if let Some(v) = v {
        *slot = Some(slot.map_or(v, |s| s.max(v)));
    }
}

impl Stats {
    fn add(&mut self, r: &Reading, all_cores_loaded: bool) {
        up(&mut self.cpu_temp_max, r.cpu_temp);
        up(&mut self.gpu_temp_max, r.gpu_temp);
        up(&mut self.gpu_hot_max, r.gpu_hot);
        up(&mut self.cpu_clock_max, r.cpu_clock_max.or(r.cpu_clock));
        up(&mut self.gpu_clock_max, r.gpu_clock);
        up(&mut self.cpu_power_max, r.cpu_power);
        up(&mut self.gpu_power_max, r.gpu_power);
        up(&mut self.cpu_vcore_max, r.cpu_vcore);
        if let (true, Some(c)) = (all_cores_loaded, r.cpu_clock) {
            self.loaded_sum += c as f64;
            self.loaded_n += 1;
            self.cpu_clock_loaded = Some((self.loaded_sum / self.loaded_n as f64) as f32);
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StabilityResult {
    /// "pass", "fail", "stopped" or "crashed"
    pub verdict: String,
    pub planned_secs: f64,
    pub ran_secs: f64,
    pub faults: Vec<Fault>,
    pub events: Vec<HwEvent>,
    pub warnings: Vec<String>,
    pub stats: Stats,
    pub samples: Vec<Sample>,
    pub phases: Vec<PhaseLog>,
    /// Every phase the profile planned, in order, so the report can say what was not reached.
    pub planned: Vec<String>,
    /// Which test and profile ran, as shown to the user.
    pub test: String,
    pub test_name: String,
    pub profile: String,
    pub profile_name: String,
    pub threads: usize,
    pub simd: String,
    /// Verified result checks the CPU got right.
    pub cpu_checks: u64,
    pub ram_verified_gb: f64,
    /// RAM the memory phases claimed. verified / tested = coverage.
    pub ram_tested_gb: f64,
    pub gpu_frames: u64,
    pub gpu_checks: u64,
    pub gpu_name: Option<String>,
    pub gpu_note: Option<String>,
    pub sensors: bool,
    pub cpu_temp_read: bool,
}

/// What the UI polls once a second.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Live {
    /// "", "stability" or "benchmark"
    pub kind: String,
    pub phase: String,
    pub elapsed: f64,
    pub total: f64,
    pub faults: usize,
    pub cpu_checks: u64,
    pub ram_verified_gb: f64,
    pub gpu_fps: Option<f32>,
    pub reading: Option<Reading>,
    /// Id of the record the last run saved.
    pub finished: Option<String>,
    pub error: Option<String>,
}

pub struct Ctx<'a> {
    pub sensors: &'a Sensors,
    pub live: &'a Mutex<Live>,
    pub stop: &'a AtomicBool,
    /// Where to keep the "test in progress" marker used for crash detection.
    pub marker: Option<&'a Path>,
    pub client: &'a str,
    /// Self-test only: corrupt one result this many seconds in, to prove a fault fails the run.
    pub inject_at: Option<f64>,
    /// Self-test only: run the graphics phases on a software renderer too.
    pub allow_software_gpu: bool,
}

#[derive(Serialize, Deserialize)]
struct Marker {
    start_unix: u64,
    planned_secs: f64,
    elapsed: f64,
    phase: String,
    client: String,
}

/// Partial loads the "changing load" phase steps through, 6 s each.
const GPU_DUTY: [u32; 8] = [40, 60, 80, 100, 50, 70, 30, 100];

pub fn stability(ctx: &Ctx, secs: f64, profile: &Profile) -> Result<StabilityResult, String> {
    let start_unix = now_unix();
    let t0 = Instant::now();
    let stress = Stress::start();
    let n = stress.workers.len();
    let mut res = StabilityResult {
        planned_secs: secs,
        threads: n,
        simd: stress::simd_level().into(),
        test: profile.test.into(),
        test_name: TESTS.iter().find(|t| t.0 == profile.test).map_or("", |t| t.1).into(),
        profile: profile.id.into(),
        profile_name: profile.name.into(),
        ..Default::default()
    };

    let wants_gpu = profile.mix.iter().any(|m| m.0.needs_gpu());
    let gpu = match wants_gpu.then(|| GpuStress::start(stress.clone())) {
        None => None,
        Some(started) => match started {
            Ok((g, name, software)) => {
                res.gpu_name = Some(name);
                if software && !ctx.allow_software_gpu {
                    g.stop();
                    res.gpu_note = Some("No graphics driver is active, so the graphics card was not tested.".into());
                    None
                } else {
                    Some(g)
                }
            }
            Err(e) => {
                res.gpu_note = Some(format!("Graphics card not tested: {e}"));
                None
            }
        },
    };
    let phases = match plan(secs, profile, gpu.is_some()) {
        Ok(p) => p,
        Err(e) => {
            stress.stop();
            return Err(e);
        }
    };

    // If free RAM can't be measured, test a conservative 2 GB.
    let free = sysinfo::System::new().map_or(2 << 30, |mut sys| {
        sys.refresh_memory();
        sys.available_memory()
    });
    stress.mem_words.store((free as f64 * RAM_SHARE / 8.0 / n as f64) as u64, Relaxed);
    for (kind, _) in &phases {
        if !res.planned.iter().any(|n| n == kind.name()) {
            res.planned.push(kind.name().into());
        }
    }
    if phases.iter().any(|p| matches!(p.0, Kind::Mem | Kind::MemMix)) {
        res.ram_tested_gb = free as f64 * RAM_SHARE / 1e9;
    }

    let every = (secs / 1200.0).ceil().max(1.0) as u64; // keep at most ~1200 chart samples
    let (mut ticks, mut hot_streak, mut injected) = (0u64, 0u32, false);
    let mut stopped = false;

    'run: for (kind, dur) in phases {
        let name = kind.name();
        let p0 = Instant::now();
        res.phases.push(PhaseLog { name: name.into(), start: t0.elapsed().as_secs_f64(), secs: dur });
        if let Some(g) = &gpu {
            g.duty.store(100, Relaxed);
            g.active.store(kind.needs_gpu(), Relaxed);
        }
        match kind {
            Kind::Heat | Kind::All | Kind::Burst => stress.set_all(HEAT),
            Kind::Mem => stress.set_all(MEM),
            Kind::MemMix => stress.workers.iter().enumerate().for_each(|(i, w)| w.mode.store(if i % 2 == 0 { MEM } else { HEAT }, Relaxed)),
            Kind::Gpu | Kind::GpuVar => stress.set_all(IDLE),
            Kind::Cycle => {}
        }
        let dwell = (dur / n as f64).max(2.0);
        let mut last_slot = (usize::MAX, false);

        while p0.elapsed().as_secs_f64() < dur {
            std::thread::sleep(Duration::from_millis(100));
            let pe = p0.elapsed().as_secs_f64();
            match kind {
                // One core at a time so it boosts to its top clock; integer first, then AVX.
                // Each visit ends with a short idle: undervolted cores also fail on the way down.
                Kind::Cycle => {
                    let slot = (pe / dwell) as usize;
                    let on = (pe % dwell) / dwell < 0.85;
                    if (slot, on) != last_slot {
                        last_slot = (slot, on);
                        match on {
                            true => stress.set_only(slot % n, if (slot / n) % 2 == 0 { INT } else { HEAT }),
                            false => stress.set_all(IDLE),
                        }
                    }
                }
                // 10 s on, 2 s off: sudden load changes are their own kind of stress.
                Kind::All | Kind::Burst => {
                    let on = pe % 12.0 < 10.0;
                    stress.set_all(if on { HEAT } else { IDLE });
                    if let (Some(g), Kind::All) = (&gpu, kind) {
                        g.active.store(on, Relaxed);
                    }
                }
                Kind::GpuVar => {
                    if let Some(g) = &gpu {
                        g.duty.store(GPU_DUTY[(pe / 6.0) as usize % GPU_DUTY.len()], Relaxed);
                    }
                }
                _ => {}
            }
            if let (Some(at), false) = (ctx.inject_at, injected) {
                if t0.elapsed().as_secs_f64() >= at {
                    injected = true;
                    stress.inject.store(true, Relaxed);
                }
            }

            let elapsed = t0.elapsed().as_secs_f64();
            if elapsed as u64 >= ticks {
                ticks = elapsed as u64 + 1;
                let reading = ctx.sensors.read();
                if let Some(r) = &reading {
                    res.sensors = true;
                    res.cpu_temp_read |= r.cpu_temp.is_some();
                    res.stats.add(r, matches!(kind, Kind::Heat));
                    if ticks % every == 0 {
                        res.samples.push(Sample {
                            t: elapsed as u32,
                            cpu_temp: r.cpu_temp,
                            gpu_temp: r.gpu_temp,
                            cpu_clock: r.cpu_clock,
                            gpu_clock: r.gpu_clock,
                            cpu_power: r.cpu_power,
                            gpu_power: r.gpu_power,
                        });
                    }
                    let too_hot = r.cpu_temp.is_some_and(|t| t >= CPU_STOP_C) || r.gpu_temp.is_some_and(|t| t >= GPU_STOP_C);
                    hot_streak = if too_hot { hot_streak + 1 } else { 0 };
                    if hot_streak >= 5 {
                        stress.fault("Temperature", "Stopped for safety: a component stayed above its temperature limit".into());
                    }
                }
                {
                    let mut live = ctx.live.lock().unwrap();
                    live.phase = name.into();
                    live.elapsed = elapsed;
                    live.total = secs;
                    live.faults = stress.fault_count();
                    live.cpu_checks = stress.units();
                    live.ram_verified_gb = stress.mem_verified.load(Relaxed) as f64 / 1e9;
                    live.gpu_fps = gpu.as_ref().filter(|g| g.active.load(Relaxed)).map(|g| f32::from_bits(g.fps.load(Relaxed)));
                    live.reading = reading;
                }
                if ticks % 10 == 0 || ticks == 1 {
                    res.events = events::since(start_unix);
                    if let Some(path) = ctx.marker {
                        let m = Marker { start_unix, planned_secs: secs, elapsed, phase: name.into(), client: ctx.client.into() };
                        let _ = std::fs::write(path, serde_json::to_vec(&m).unwrap_or_default());
                    }
                }
            }
            if ctx.stop.load(Relaxed) {
                stopped = true;
                break 'run;
            }
            // The first error ends the test: one wrong answer already means "not stable".
            if stress.fault_count() > 0 || res.events.iter().any(|e| e.severity == "fail") {
                break 'run;
            }
        }
    }

    res.ran_secs = t0.elapsed().as_secs_f64();
    res.cpu_checks = stress.units();
    res.ram_verified_gb = stress.mem_verified.load(Relaxed) as f64 / 1e9;
    if let Some(g) = &gpu {
        g.stop();
        res.gpu_frames = g.frames.load(Relaxed);
        res.gpu_checks = g.checks.load(Relaxed);
    }
    stress.stop();
    res.faults = stress.faults.lock().unwrap().clone();
    res.events = events::since(start_unix);
    if let Some(path) = ctx.marker {
        let _ = std::fs::remove_file(path);
    }
    judge(&mut res, stopped);
    Ok(res)
}

/// Sets the verdict and the notes that go on the report.
pub fn judge(res: &mut StabilityResult, stopped: bool) {
    let failed = !res.faults.is_empty() || res.events.iter().any(|e| e.severity == "fail");
    res.verdict = if failed { "fail" } else if stopped { "stopped" } else { "pass" }.into();
    let s = &res.stats;
    let mut w = Vec::new();
    if let Some(t) = s.cpu_temp_max.filter(|t| *t >= CPU_WARN_C) {
        w.push(format!("The processor reached {t:.0}°C. That is its thermal limit, so better cooling would add performance."));
    }
    if let Some(t) = s.gpu_temp_max.filter(|t| *t >= GPU_WARN_C) {
        w.push(format!("The graphics card reached {t:.0}°C. It is running hot; check case airflow and the fan curve."));
    }
    if let Some(t) = s.gpu_hot_max.filter(|t| *t >= GPU_HOT_WARN_C) {
        w.push(format!("The graphics card hot spot reached {t:.0}°C."));
    }
    if res.events.iter().any(|e| e.severity == "warn") {
        w.push("Windows logged corrected PCIe bus errors during the test. These usually come from a device or driver, not the tune.".into());
    }
    if !res.cpu_temp_read {
        w.push("Processor temperature could not be read on this PC, so it is not part of this result.".into());
    }
    if let Some(note) = &res.gpu_note {
        w.push(note.clone());
    }
    res.warnings = w;
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SystemInfo {
    pub cpu: String,
    pub cores: usize,
    pub threads: usize,
    pub ram_gb: f64,
    pub ram: Option<String>,
    pub board: Option<String>,
    pub gpu: Option<String>,
    pub os: String,
    pub pc_name: String,
}

pub fn system_info(reading: Option<&Reading>, gpu: Option<String>) -> SystemInfo {
    let Ok(mut sys) = sysinfo::System::new() else { return SystemInfo::default() };
    sys.refresh_memory();
    sys.refresh_cpu_all();
    SystemInfo {
        cpu: sys.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default(),
        cores: sysinfo::System::physical_core_count().unwrap_or(0),
        threads: sys.cpus().len(),
        ram_gb: (sys.total_memory() as f64 / (1u64 << 30) as f64).round(),
        ram: reading.and_then(|r| r.ram.clone()),
        board: reading.and_then(|r| r.board.clone()),
        gpu: reading.and_then(|r| r.gpu_name.clone()).or(gpu),
        os: sysinfo::System::long_os_version().unwrap_or_default(),
        pc_name: sysinfo::System::host_name().unwrap_or_default(),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub time: u64,
    /// "stability" or "benchmark"
    pub kind: String,
    /// "Before", "After" or empty
    pub label: String,
    pub client: String,
    pub app_version: String,
    pub system: SystemInfo,
    pub stability: Option<StabilityResult>,
    pub bench: Option<BenchResult>,
}

/// What the home list shows of a record: the same field names, without the samples and frame
/// times. The report asks for the whole record.
#[derive(Debug, Serialize)]
pub struct Summary {
    pub id: String,
    pub time: u64,
    pub label: String,
    pub client: String,
    pub stability: Option<StabilitySummary>,
    pub bench: Option<BenchSummary>,
}

#[derive(Debug, Serialize)]
pub struct StabilitySummary {
    pub verdict: String,
    pub ran_secs: f64,
    pub test: String,
    pub test_name: String,
    pub profile: String,
    pub profile_name: String,
}

#[derive(Debug, Serialize)]
pub struct BenchSummary {
    pub overall: u32,
}

impl From<Record> for Summary {
    fn from(r: Record) -> Self {
        Summary {
            id: r.id,
            time: r.time,
            label: r.label,
            client: r.client,
            stability: r.stability.map(|s| StabilitySummary {
                verdict: s.verdict,
                ran_secs: s.ran_secs,
                test: s.test,
                test_name: s.test_name,
                profile: s.profile,
                profile_name: s.profile_name,
            }),
            bench: r.bench.map(|b| BenchSummary { overall: b.overall }),
        }
    }
}

pub struct Store(pub PathBuf);

impl Store {
    fn path(&self, id: &str) -> Result<PathBuf, String> {
        // ids come back from the UI; never let one name a path outside the folder
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err("Bad record id".into());
        }
        Ok(self.0.join(format!("{id}.json")))
    }

    pub fn marker(&self) -> PathBuf {
        self.0.join("in-progress.marker")
    }

    pub fn save(&self, rec: &Record) -> Result<(), String> {
        std::fs::create_dir_all(&self.0).map_err(|e| e.to_string())?;
        let json = serde_json::to_vec(rec).map_err(|e| e.to_string())?;
        std::fs::write(self.path(&rec.id)?, json).map_err(|e| format!("Could not save the result: {e}"))
    }

    /// Newest first. Unreadable files are skipped. Each file is parsed as a whole record, so
    /// every listed result can also be opened, but only its summary is kept.
    pub fn list(&self) -> Vec<Summary> {
        let mut all: Vec<Summary> = std::fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| serde_json::from_slice::<Record>(&std::fs::read(e.path()).ok()?).ok())
            .map(Summary::from)
            .collect();
        all.sort_by(|a, b| b.time.cmp(&a.time).then(b.id.cmp(&a.id)));
        all
    }

    pub fn get(&self, id: &str) -> Result<Record, String> {
        let bytes = std::fs::read(self.path(id)?).map_err(|e| e.to_string())?;
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        std::fs::remove_file(self.path(id)?).map_err(|e| e.to_string())
    }

    /// A marker left behind means the last test never finished: the PC crashed, froze or
    /// rebooted mid-test. That is the clearest failure there is, so it becomes a saved result.
    pub fn recover(&self, system: SystemInfo) -> Option<Record> {
        let path = self.marker();
        let m: Marker = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
        let _ = std::fs::remove_file(&path);
        let stability = StabilityResult {
            verdict: "crashed".into(),
            planned_secs: m.planned_secs,
            ran_secs: m.elapsed,
            faults: vec![Fault {
                secs: m.elapsed as u64,
                source: "System".into(),
                detail: format!("The PC crashed, froze or restarted during \"{}\"", m.phase),
            }],
            events: events::since(m.start_unix),
            ..Default::default()
        };
        let rec = Record {
            id: format!("{}-stability", m.start_unix),
            time: m.start_unix,
            kind: "stability".into(),
            client: m.client,
            app_version: env!("CARGO_PKG_VERSION").into(),
            system,
            stability: Some(stability),
            ..Default::default()
        };
        self.save(&rec).ok()?;
        Some(rec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stability runs claim most of free RAM and every core; two at once starve each other.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn ctx<'a>(sensors: &'a Sensors, live: &'a Mutex<Live>, stop: &'a AtomicBool, inject_at: Option<f64>) -> Ctx<'a> {
        Ctx { sensors, live, stop, marker: None, client: "", inject_at, allow_software_gpu: true }
    }

    #[test]
    fn every_profile_plans_the_full_length() {
        for p in PROFILES {
            let share: f64 = p.mix.iter().map(|m| m.1).sum();
            assert!((share - 1.0).abs() < 1e-9, "{} / {} shares add up to {share}", p.test, p.id);
            assert!(TESTS.iter().any(|t| t.0 == p.test));
            for (gpu, total) in [(true, 600.0), (false, 600.0), (true, 8.0 * 3600.0)] {
                match plan(total, p, gpu) {
                    Ok(phases) => {
                        assert!((phases.iter().map(|x| x.1).sum::<f64>() - total).abs() < 1e-6);
                        assert!(gpu || !phases.iter().any(|x| x.0.needs_gpu()));
                    }
                    Err(_) => assert!(p.test == "gpu" && !gpu, "only a GPU test without a GPU may refuse"),
                }
            }
        }
        // 8 hours = 16 rounds of the mix, not one long pass
        assert_eq!(plan(8.0 * 3600.0, profile("cpu", "balanced").unwrap(), true).unwrap().len(), 16 * 3);
        assert!(profile("cpu", "nope").is_err());
    }

    #[test]
    fn single_part_tests_only_touch_their_part() {
        let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let sensors = Sensors::start(Path::new("/nonexistent"));
        let (live, stop) = (Mutex::new(Live::default()), AtomicBool::new(false));
        let cpu = stability(&ctx(&sensors, &live, &stop, None), 4.0, profile("cpu", "per-core").unwrap()).unwrap();
        assert_eq!((cpu.verdict.as_str(), cpu.gpu_frames, cpu.ram_tested_gb), ("pass", 0, 0.0));
        assert!(cpu.cpu_checks > 0 && cpu.gpu_name.is_none());
        let mem = stability(&ctx(&sensors, &live, &stop, None), 4.0, profile("memory", "balanced").unwrap()).unwrap();
        assert_eq!((mem.verdict.as_str(), mem.gpu_frames), ("pass", 0));
        assert!(mem.ram_verified_gb > 0.0 && mem.ram_tested_gb > 0.0);
    }

    #[test]
    fn clean_run_passes_and_injected_fault_fails() {
        let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let sensors = Sensors::start(Path::new("/nonexistent"));
        let (live, stop) = (Mutex::new(Live::default()), AtomicBool::new(false));
        let full = profile("full", "balanced").unwrap();
        let ok = stability(&ctx(&sensors, &live, &stop, None), 10.0, full).unwrap();
        assert_eq!(ok.verdict, "pass", "{:?}", ok.faults);
        assert!(ok.cpu_checks > 0 && ok.ram_verified_gb > 0.0);
        assert!(ok.ran_secs >= 10.0 && ok.phases.len() >= 3);

        let bad = stability(&ctx(&sensors, &live, &stop, Some(1.0)), 10.0, full).unwrap();
        assert_eq!(bad.verdict, "fail");
        assert_eq!(bad.faults.len(), 1);
        assert!(bad.ran_secs < 9.0, "a fault should end the test early");
    }

    #[test]
    fn whea_event_fails_and_heat_only_warns() {
        let mut r = StabilityResult { cpu_temp_read: true, ..Default::default() };
        r.stats.cpu_temp_max = Some(97.0);
        judge(&mut r, false);
        assert_eq!((r.verdict.as_str(), r.warnings.len()), ("pass", 1));
        r.events.push(HwEvent { time: String::new(), id: 19, severity: "fail".into(), what: String::new() });
        judge(&mut r, false);
        assert_eq!(r.verdict, "fail");
    }

    #[test]
    fn leftover_marker_becomes_a_crashed_record() {
        let dir = std::env::temp_dir().join(format!("chamber-st-test-{}", std::process::id()));
        let store = Store(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();
        assert!(store.recover(SystemInfo::default()).is_none());
        let m = Marker { start_unix: 1_700_000_000, planned_secs: 1800.0, elapsed: 412.0, phase: "Memory".into(), client: "Sam".into() };
        std::fs::write(store.marker(), serde_json::to_vec(&m).unwrap()).unwrap();
        let rec = store.recover(SystemInfo::default()).unwrap();
        assert_eq!(rec.stability.unwrap().verdict, "crashed");
        assert_eq!(store.list().len(), 1);
        assert!(!store.marker().exists());
        assert!(store.delete("../evil").is_err());
        store.delete(&rec.id).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn list_gives_summaries_of_records_that_can_be_opened() {
        let dir = std::env::temp_dir().join(format!("chamber-st-list-{}", std::process::id()));
        let store = Store(dir.clone());
        assert!(store.list().is_empty(), "no folder yet");
        let stability = StabilityResult { verdict: "pass".into(), test: "cpu".into(), test_name: "Processor".into(), profile: "balanced".into(), profile_name: "Balanced".into(), ran_secs: 60.5, samples: vec![Sample::default(); 3], ..Default::default() };
        let bench = BenchResult { overall: 11_400, frame_ms: vec![5.25; 3], ..Default::default() };
        let old = Record { id: "100-stability".into(), time: 100, client: "Sam".into(), stability: Some(stability), ..Default::default() };
        let new = Record { id: "200-benchmark".into(), time: 200, label: "Before".into(), bench: Some(bench), ..Default::default() };
        store.save(&old).unwrap();
        store.save(&new).unwrap();
        // Damaged files and files that are not a whole record are not listed.
        let whole = std::fs::read(dir.join("100-stability.json")).unwrap();
        std::fs::write(dir.join("300-stability.json"), &whole[..whole.len() / 2]).unwrap();
        std::fs::write(dir.join("301-stability.json"), b"").unwrap();
        std::fs::write(dir.join("302-stability.json"), serde_json::to_vec(&store.list()[1]).unwrap()).unwrap();

        let list = store.list();
        assert_eq!(list.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["200-benchmark", "100-stability"], "newest first");
        // Every summary field has the name and value it has in the record: the UI reads both.
        for row in &list {
            let full = serde_json::json!(store.get(&row.id).unwrap());
            for (key, value) in serde_json::json!(row).as_object().unwrap() {
                match value.as_object() {
                    Some(part) => assert!(part.iter().all(|(k, v)| full[key].get(k) == Some(v)), "{key}"),
                    None => assert_eq!(full.get(key), Some(value), "{key}"),
                }
            }
        }
        assert_eq!(store.get("100-stability").unwrap().stability.unwrap().samples.len(), 3);
        store.delete("100-stability").unwrap();
        assert!(store.get("100-stability").is_err() && store.get("300-stability").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
