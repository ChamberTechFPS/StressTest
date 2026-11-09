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
    Cycle,
    Heat,
    Mem,
    Gpu,
    All,
}

/// Phases and their length in seconds.
pub fn plan(total: f64, has_gpu: bool) -> Vec<(Kind, &'static str, f64)> {
    let shares: &[(Kind, &str, f64)] = if has_gpu {
        &[
            (Kind::Cycle, "Each core on its own", 0.20),
            (Kind::Heat, "All cores at full heat", 0.25),
            (Kind::Mem, "Memory", 0.25),
            (Kind::Gpu, "Graphics card", 0.15),
            (Kind::All, "Everything at once", 0.15),
        ]
    } else {
        &[(Kind::Cycle, "Each core on its own", 0.25), (Kind::Heat, "All cores at full heat", 0.40), (Kind::Mem, "Memory", 0.35)]
    };
    shares.iter().map(|&(k, name, share)| (k, name, total * share)).collect()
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
    pub threads: usize,
    pub simd: String,
    /// Verified result checks the CPU got right.
    pub cpu_checks: u64,
    pub ram_verified_gb: f64,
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

pub fn stability(ctx: &Ctx, secs: f64) -> StabilityResult {
    let start_unix = now_unix();
    let t0 = Instant::now();
    let stress = Stress::start();
    let n = stress.workers.len();
    let mut res = StabilityResult { planned_secs: secs, threads: n, simd: stress::simd_level().into(), ..Default::default() };

    let gpu = match GpuStress::start(stress.clone()) {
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
    };

    // If free RAM can't be measured, test a conservative 2 GB.
    let free = sysinfo::System::new().map_or(2 << 30, |mut sys| {
        sys.refresh_memory();
        sys.available_memory()
    });
    stress.mem_words.store((free as f64 * RAM_SHARE / 8.0 / n as f64) as u64, Relaxed);

    let every = (secs / 1200.0).ceil().max(1.0) as u64; // keep at most ~1200 chart samples
    let (mut ticks, mut hot_streak, mut injected) = (0u64, 0u32, false);
    let mut stopped = false;

    'run: for (kind, name, dur) in plan(secs, gpu.is_some()) {
        let p0 = Instant::now();
        res.phases.push(PhaseLog { name: name.into(), start: t0.elapsed().as_secs_f64(), secs: dur });
        if let Some(g) = &gpu {
            g.active.store(matches!(kind, Kind::Gpu | Kind::All), Relaxed);
        }
        match kind {
            Kind::Heat | Kind::All => stress.set_all(HEAT),
            Kind::Mem => stress.set_all(MEM),
            Kind::Gpu => stress.set_all(IDLE),
            Kind::Cycle => {}
        }
        let dwell = (dur / n as f64).max(2.0);
        let mut last_slot = usize::MAX;

        while p0.elapsed().as_secs_f64() < dur {
            std::thread::sleep(Duration::from_millis(100));
            let pe = p0.elapsed().as_secs_f64();
            match kind {
                // One core at a time so it boosts to its top clock; integer first, then AVX.
                Kind::Cycle => {
                    let slot = (pe / dwell) as usize;
                    if slot != last_slot {
                        last_slot = slot;
                        stress.set_only(slot % n, if (slot / n) % 2 == 0 { INT } else { HEAT });
                    }
                }
                // 10 s on, 2 s off: sudden load changes are their own kind of stress.
                Kind::All => {
                    let on = pe % 12.0 < 10.0;
                    stress.set_all(if on { HEAT } else { IDLE });
                    if let Some(g) = &gpu {
                        g.active.store(on, Relaxed);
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
    res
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

    /// Newest first. Unreadable files are skipped.
    pub fn list(&self) -> Vec<Record> {
        let mut all: Vec<Record> = std::fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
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

    fn ctx<'a>(sensors: &'a Sensors, live: &'a Mutex<Live>, stop: &'a AtomicBool, inject_at: Option<f64>) -> Ctx<'a> {
        Ctx { sensors, live, stop, marker: None, client: "", inject_at, allow_software_gpu: true }
    }

    #[test]
    fn plan_adds_up() {
        for gpu in [true, false] {
            let total: f64 = plan(600.0, gpu).iter().map(|p| p.2).sum();
            assert!((total - 600.0).abs() < 1e-9);
        }
    }

    #[test]
    fn clean_run_passes_and_injected_fault_fails() {
        let sensors = Sensors::start(Path::new("/nonexistent"));
        let (live, stop) = (Mutex::new(Live::default()), AtomicBool::new(false));
        let ok = stability(&ctx(&sensors, &live, &stop, None), 10.0);
        assert_eq!(ok.verdict, "pass", "{:?}", ok.faults);
        assert!(ok.cpu_checks > 0 && ok.ram_verified_gb > 0.0);
        assert!(ok.ran_secs >= 10.0 && ok.phases.len() >= 3);

        let bad = stability(&ctx(&sensors, &live, &stop, Some(1.0)), 10.0);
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
}
