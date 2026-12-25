//! The benchmark: four fixed tests that behave like a game does, scored so a tune shows up as a
//! higher number.
//!
//! 1. Game logic    - one thread walking a 150 MB world. Rewards clock speed and fast RAM.
//! 2. All cores     - the verified math workloads on every thread. Rewards all-core overclocks.
//! 3. Graphics      - heavy pixel shading at 1080p, almost no CPU work. Rewards the GPU.
//! 4. Gaming        - game logic + 4,000 draw calls + shading every frame, the way a real game
//!                    frame is built. Average FPS and 1% low, median of several runs.

use crate::gpu::{Gpu, Sim, MAX_DRAWS};
use crate::stress::{heat_unit, int_unit, Scratch};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

const WORLD: usize = 600_000; // x 256 B = ~150 MB, bigger than any L3 (X3D included)
const LOGIC_UPDATES: usize = 40_000;
const GAME_UPDATES: usize = 80_000;
const GPU_LOAD: u32 = 96;
const GAME_LOAD: u32 = 16;

// Calibration: what a reference midrange gaming PC scores 10,000 with. Changing these rescales
// every score, so old and new reports stop being comparable. Bump SCORE_VERSION if you do.
pub const SCORE_VERSION: u32 = 1;
const REF_LOGIC_TPS: f64 = 250.0;
const REF_MULTI_UPS: f64 = 4000.0;
const REF_GPU_FPS: f64 = 120.0;
const REF_GAME_FPS: f64 = 140.0;

#[derive(Clone, Copy)]
pub struct BenchCfg {
    pub cpu_secs: f64,
    pub gpu_secs: f64,
    pub game_secs: f64,
    pub game_runs: usize,
}

impl BenchCfg {
    pub const FULL: BenchCfg = BenchCfg { cpu_secs: 8.0, gpu_secs: 15.0, game_secs: 12.0, game_runs: 3 };
    pub const SMOKE: BenchCfg = BenchCfg { cpu_secs: 0.5, gpu_secs: 1.0, game_secs: 1.0, game_runs: 1 };
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BenchResult {
    pub score_version: u32,
    pub logic_tps: f64,
    pub multi_ups: f64,
    pub gpu_fps: Option<f64>,
    pub game_fps: Option<f64>,
    /// 1st-percentile FPS: 99% of frames were faster than this.
    pub game_low: Option<f64>,
    /// Average FPS of each gaming run, to show the run-to-run spread.
    pub game_runs: Vec<f64>,
    /// Frame times (ms) of the median gaming run, thinned to at most 600 points for the chart.
    pub frame_ms: Vec<f32>,
    pub cpu_score: u32,
    pub gpu_score: Option<u32>,
    pub gaming_score: Option<u32>,
    pub overall: u32,
    pub gpu_name: Option<String>,
    pub gpu_backend: Option<String>,
    pub gpu_driver: Option<String>,
    pub gpu_note: Option<String>,
}

fn pts(value: f64, reference: f64) -> f64 {
    10_000.0 * value / reference
}

/// Scores are ratios to the reference PC; combining with a geometric mean keeps "+10% in every
/// test" equal to "+10% overall".
pub fn score(r: &mut BenchResult) {
    let cpu = (pts(r.logic_tps, REF_LOGIC_TPS).powf(0.6) * pts(r.multi_ups, REF_MULTI_UPS).powf(0.4)).max(1.0);
    r.cpu_score = cpu.round() as u32;
    r.gpu_score = r.gpu_fps.map(|f| pts(f, REF_GPU_FPS).round() as u32);
    r.gaming_score = match (r.game_fps, r.game_low) {
        (Some(avg), Some(low)) => Some(pts((avg * low).sqrt(), REF_GAME_FPS).round() as u32),
        _ => None,
    };
    r.overall = match (r.gpu_score, r.gaming_score) {
        (Some(g), Some(gm)) => (cpu.powf(0.25) * (g.max(1) as f64).powf(0.25) * (gm.max(1) as f64).powf(0.5)).round() as u32,
        _ => r.cpu_score,
    };
    r.score_version = SCORE_VERSION;
}

/// (average FPS, 1% low FPS) from frame times in seconds.
pub fn fps_stats(times: &[f64]) -> (f64, f64) {
    let total: f64 = times.iter().sum();
    let mut sorted = times.to_vec();
    sorted.sort_by(|a, b| b.total_cmp(a));
    let slow = sorted[(sorted.len() / 100).min(sorted.len() - 1)];
    (times.len() as f64 / total, 1.0 / slow)
}

pub fn run(cfg: BenchCfg, progress: &dyn Fn(&str, f64), cancel: &AtomicBool) -> Result<BenchResult, String> {
    let stopped = || if cancel.load(Relaxed) { Err("Stopped".to_string()) } else { Ok(()) };
    let total = cfg.cpu_secs * 2.0 + cfg.gpu_secs + cfg.game_secs * cfg.game_runs as f64;
    let mut done = 0.0;
    let mut r = BenchResult::default();

    // 1. Game logic, one thread
    let mut sim = Sim::new(WORLD);
    sim.tick(LOGIC_UPDATES * 4); // warm-up: page everything in, let the clock ramp
    let (start, mut ticks, mut sink) = (Instant::now(), 0u32, 0u64);
    while start.elapsed().as_secs_f64() < cfg.cpu_secs {
        sink ^= sim.tick(LOGIC_UPDATES);
        ticks += 1;
        progress("Processor: game logic", (done + start.elapsed().as_secs_f64()) / total);
        stopped()?;
    }
    std::hint::black_box(sink);
    r.logic_tps = ticks as f64 / start.elapsed().as_secs_f64();
    done += cfg.cpu_secs;

    // 2. All cores
    let units = AtomicU64::new(0);
    let start = Instant::now();
    let deadline = Duration::from_secs_f64(cfg.cpu_secs);
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(1, |n| n.get()) {
            s.spawn(|| {
                let (mut scratch, mut i) = (Scratch::new(), 0u64);
                while start.elapsed() < deadline && !cancel.load(Relaxed) {
                    std::hint::black_box(if i % 2 == 0 { heat_unit(&mut scratch, i % 8) } else { int_unit(&mut scratch, i % 8) });
                    units.fetch_add(1, Relaxed);
                    i += 1;
                }
            });
        }
        while start.elapsed() < deadline && !cancel.load(Relaxed) {
            progress("Processor: all cores", (done + start.elapsed().as_secs_f64()) / total);
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    stopped()?;
    r.multi_ups = units.load(Relaxed) as f64 / start.elapsed().as_secs_f64();
    done += cfg.cpu_secs;

    // 3 + 4 need a graphics card
    match Gpu::new() {
        Err(e) => r.gpu_note = Some(e),
        Ok(mut gpu) => {
            r.gpu_name = Some(gpu.name.clone());
            r.gpu_backend = Some(gpu.backend.clone());
            r.gpu_driver = Some(gpu.driver.clone());
            if gpu.software {
                r.gpu_note = Some("No graphics driver is active, Windows is drawing on the processor. Graphics results are not meaningful.".into());
            }
            let mut inst = Vec::new();
            sim.instances(200, &mut inst);

            // Timed loop shared by both tests: 1 s warm-up (shader compile, clocks), then measure.
            let timed = |gpu: &mut Gpu, label: &str, secs: f64, done: f64, frame: &mut dyn FnMut(&mut Gpu, u32) -> Result<(), String>| {
                let mut times = Vec::new();
                let warm = secs.min(1.0);
                let (start, mut last, mut n) = (Instant::now(), Instant::now(), 0u32);
                loop {
                    frame(gpu, n)?;
                    n += 1;
                    let now = Instant::now();
                    let t = now.duration_since(start).as_secs_f64();
                    if t >= warm {
                        times.push(now.duration_since(last).as_secs_f64());
                    }
                    last = now;
                    if t >= warm + secs {
                        break;
                    }
                    progress(label, (done + (t - warm).max(0.0)) / total);
                    stopped()?;
                }
                gpu.flush()?;
                Ok::<_, String>(times)
            };

            let times = timed(&mut gpu, "Graphics", cfg.gpu_secs, done, &mut |g, n| g.frame(n, GPU_LOAD, &inst, false).map(|_| ()))?;
            r.gpu_fps = Some(fps_stats(&times).0);
            done += cfg.gpu_secs;

            let mut runs = Vec::new();
            for run in 0..cfg.game_runs {
                let mut world = Sim::new(WORLD); // fresh world: every run does identical work
                world.tick(GAME_UPDATES * 4);
                let label = format!("Gaming: run {} of {}", run + 1, cfg.game_runs);
                let times = timed(&mut gpu, &label, cfg.game_secs, done, &mut |g, n| {
                    std::hint::black_box(world.tick(GAME_UPDATES));
                    world.instances(MAX_DRAWS, &mut inst);
                    g.frame(n, GAME_LOAD, &inst, false).map(|_| ())
                })?;
                done += cfg.game_secs;
                let (avg, low) = fps_stats(&times);
                runs.push((avg, low, times));
            }
            r.game_runs = runs.iter().map(|x| x.0).collect();
            runs.sort_by(|a, b| a.0.total_cmp(&b.0));
            let (avg, low, times) = &runs[runs.len() / 2];
            (r.game_fps, r.game_low) = (Some(*avg), Some(*low));
            let step = times.len().div_ceil(600).max(1);
            r.frame_ms = times.chunks(step).map(|c| (c.iter().cloned().fold(0.0, f64::max) * 1000.0) as f32).collect();
        }
    }
    score(&mut r);
    progress("Done", 1.0);
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_is_the_99th_percentile_frame() {
        let mut t = vec![0.010; 197];
        t.extend([0.050, 0.040, 0.030]);
        let (avg, low) = fps_stats(&t);
        assert!((avg - 200.0 / 2.09).abs() < 1e-6);
        assert!((low - 1.0 / 0.030).abs() < 1e-6); // 200 frames: the 3rd slowest
    }

    #[test]
    fn ten_percent_everywhere_is_ten_percent_overall() {
        let mut a = BenchResult { logic_tps: 200.0, multi_ups: 3000.0, gpu_fps: Some(90.0), game_fps: Some(120.0), game_low: Some(80.0), ..Default::default() };
        let mut b = BenchResult { logic_tps: 220.0, multi_ups: 3300.0, gpu_fps: Some(99.0), game_fps: Some(132.0), game_low: Some(88.0), ..Default::default() };
        score(&mut a);
        score(&mut b);
        let gain = b.overall as f64 / a.overall as f64;
        assert!((gain - 1.10).abs() < 0.002, "{gain}");
    }

    #[test]
    fn smoke_run_produces_scores() {
        let r = run(BenchCfg::SMOKE, &|_, _| {}, &AtomicBool::new(false)).unwrap();
        println!("{}", serde_json::to_string_pretty(&BenchResult { frame_ms: vec![], ..r.clone() }).unwrap());
        assert!(r.logic_tps > 0.0 && r.multi_ups > 0.0 && r.overall > 0);
    }

    #[test]
    fn stop_during_all_cores_does_not_wait_for_the_window() {
        let (stop, pressed) = (AtomicBool::new(false), std::cell::Cell::new(None));
        let progress = |label: &str, _| {
            if label == "Processor: all cores" && !stop.swap(true, Relaxed) {
                pressed.set(Some(Instant::now()));
            }
        };
        let res = run(BenchCfg { cpu_secs: 2.0, ..BenchCfg::SMOKE }, &progress, &stop);
        assert_eq!(res.unwrap_err(), "Stopped");
        let waited = pressed.get().unwrap().elapsed();
        assert!(waited < Duration::from_secs(1), "{waited:?}");
    }
}
