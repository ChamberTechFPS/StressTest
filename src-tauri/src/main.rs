#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bench;
#[cfg_attr(not(windows), allow(dead_code))] // the log reader is Windows-only
mod events;
mod gpu;
mod run;
mod sensors;
mod stress;

use bench::BenchCfg;
use run::{Ctx, Live, Record, Store};
use sensors::Sensors;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use tauri::{Manager, State};

struct App {
    store: Arc<Store>,
    sensors: Arc<Sensors>,
    live: Arc<Mutex<Live>>,
    stop: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    /// Graphics card name from the last run, for PCs where the sensor helper can't name it.
    recovered: Mutex<Option<Record>>,
}

fn new_record(kind: &str, label: String, client: String, sensors: &Sensors, gpu: Option<String>) -> Record {
    let time = run::now_unix();
    Record {
        id: format!("{time}-{kind}"),
        time,
        kind: kind.into(),
        label,
        client,
        app_version: env!("CARGO_PKG_VERSION").into(),
        system: run::system_info(sensors.read().as_ref(), gpu),
        ..Default::default()
    }
}

/// Runs `job` on its own thread; one job at a time.
fn launch(app: &App, kind: &str, job: impl FnOnce(&Sensors, &Mutex<Live>, &AtomicBool, &Store) -> Result<Record, String> + Send + 'static) -> Result<(), String> {
    if app.busy.swap(true, Relaxed) {
        return Err("A test is already running.".into());
    }
    app.stop.store(false, Relaxed);
    *app.live.lock().unwrap() = Live { kind: kind.into(), phase: "Starting".into(), ..Default::default() };
    let (store, sensors, live, stop, busy) = (app.store.clone(), app.sensors.clone(), app.live.clone(), app.stop.clone(), app.busy.clone());
    std::thread::spawn(move || {
        let outcome = job(&sensors, &live, &stop, &store).and_then(|rec| store.save(&rec).map(|_| rec.id));
        let mut l = live.lock().unwrap();
        l.kind.clear();
        match outcome {
            Ok(id) => l.finished = Some(id),
            Err(e) => l.error = Some(e),
        }
        busy.store(false, Relaxed);
    });
    Ok(())
}

#[tauri::command]
fn start_stability(app: State<'_, App>, minutes: f64, client: String, test: String, profile: String) -> Result<(), String> {
    let profile = run::profile(&test, &profile)?;
    if !(1.0..=24.0 * 60.0).contains(&minutes) {
        return Err("Pick a length between 1 minute and 24 hours.".into());
    }
    launch(&app, "stability", move |sensors, live, stop, store| {
        let marker = store.marker();
        std::fs::create_dir_all(&store.0).map_err(|e| e.to_string())?;
        let ctx = Ctx { sensors, live, stop, marker: Some(&marker), client: &client, inject_at: None, allow_software_gpu: false };
        let res = run::stability(&ctx, minutes * 60.0, profile)?;
        let mut rec = new_record("stability", String::new(), client.clone(), sensors, res.gpu_name.clone());
        rec.stability = Some(res);
        Ok(rec)
    })
}

#[tauri::command]
fn start_benchmark(app: State<'_, App>, label: String, client: String) -> Result<(), String> {
    launch(&app, "benchmark", move |sensors, live, stop, _| {
        let progress = |phase: &str, frac: f64| {
            let mut l = live.lock().unwrap();
            l.phase = phase.into();
            (l.elapsed, l.total) = (frac, 1.0);
            l.reading = sensors.read();
        };
        let res = bench::run(BenchCfg::FULL, &progress, stop)?;
        let mut rec = new_record("benchmark", label, client, sensors, res.gpu_name.clone());
        rec.bench = Some(res);
        Ok(rec)
    })
}

#[tauri::command]
fn stop(app: State<'_, App>) {
    app.stop.store(true, Relaxed);
}

#[tauri::command]
fn status(app: State<'_, App>) -> Live {
    let mut live = app.live.lock().unwrap().clone();
    if live.kind.is_empty() {
        live.reading = app.sensors.read();
    }
    live
}

/// Clears the "finished"/"error" flags once the UI has shown them.
#[tauri::command]
fn acknowledge(app: State<'_, App>) {
    let mut l = app.live.lock().unwrap();
    (l.finished, l.error) = (None, None);
}

#[tauri::command]
fn overview(app: State<'_, App>) -> serde_json::Value {
    serde_json::json!({
        "system": run::system_info(app.sensors.read().as_ref(), None),
        "records": app.store.list(),
        "tests": run::TESTS.iter().map(|t| serde_json::json!({ "id": t.0, "name": t.1 })).collect::<Vec<_>>(),
        "profiles": run::PROFILES.iter().map(|p| serde_json::json!({ "test": p.test, "id": p.id, "name": p.name, "blurb": p.blurb })).collect::<Vec<_>>(),
        "recovered": app.recovered.lock().unwrap().take().map(|r| r.id),
        "version": env!("CARGO_PKG_VERSION"),
        "is_windows": cfg!(windows),
    })
}

/// The whole record behind a row of the home list, for its report. As a JSON value, because that
/// widens the f32 readings: sent directly they round differently, and a report opened again would change.
#[tauri::command]
fn get_record(app: State<'_, App>, id: String) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!(app.store.get(&id)?))
}

#[tauri::command]
fn update_record(app: State<'_, App>, id: String, label: String, client: String) -> Result<(), String> {
    let mut rec = app.store.get(&id)?;
    (rec.label, rec.client) = (label, client);
    app.store.save(&rec)
}

#[tauri::command]
fn delete_record(app: State<'_, App>, id: String) -> Result<(), String> {
    app.store.delete(&id)
}

/// Writes the report the UI built to the place the user picked in the save dialog.
#[tauri::command]
fn save_report(path: PathBuf, html: String) -> Result<(), String> {
    if path.extension().is_none_or(|e| e != "html") {
        return Err("Reports are saved as .html files.".into());
    }
    std::fs::write(&path, html).map_err(|e| format!("Could not save the report: {e}"))
}

/// Headless check used by CI on a real Windows machine: a clean run must pass, a run with one
/// corrupted result must fail, and the benchmark must produce scores. Exit code 0 = all true.
fn selftest(out: Option<String>) -> i32 {
    let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_default();
    let sensors = Sensors::start(&dir);
    let (live, stop) = (Mutex::new(Live::default()), AtomicBool::new(false));
    let ctx = |inject_at| Ctx { sensors: &sensors, live: &live, stop: &stop, marker: None, client: "", inject_at, allow_software_gpu: true };
    let t = std::time::Instant::now();
    let full = run::profile("full", "balanced").expect("built-in profile");
    let clean = run::stability(&ctx(None), 40.0, full).unwrap_or_default();
    let t_clean = t.elapsed().as_secs_f64();
    let faulty = run::stability(&ctx(Some(3.0)), 20.0, full).unwrap_or_default();
    let t_faulty = t.elapsed().as_secs_f64() - t_clean;
    // Every other profile gets a short run: it must start, do its own kind of work, and pass.
    let others: Vec<serde_json::Value> = run::PROFILES
        .iter()
        .filter(|p| !(p.test == "full" && p.id == "balanced"))
        .map(|p| {
            let r = run::stability(&ctx(None), 8.0, p);
            serde_json::json!({
                "profile": format!("{}/{}", p.test, p.id),
                "verdict": r.as_ref().map_or_else(|e| e.clone(), |r| r.verdict.clone()),
                "phases": r.as_ref().map_or(0, |r| r.phases.len()),
                "cpu_checks": r.as_ref().map_or(0, |r| r.cpu_checks),
                "ram_verified_gb": r.as_ref().map_or(0.0, |r| r.ram_verified_gb),
                "gpu_frames": r.as_ref().map_or(0, |r| r.gpu_frames),
            })
        })
        .collect();
    let others_ok = others.iter().all(|o| o["verdict"] == "pass");
    let t_bench0 = t.elapsed().as_secs_f64();
    let bench = bench::run(BenchCfg::SMOKE, &|_, _| {}, &stop);
    let t_bench = t.elapsed().as_secs_f64() - t_bench0;
    let ok = others_ok && clean.verdict == "pass" && faulty.verdict == "fail" && bench.as_ref().is_ok_and(|b| b.overall > 0);
    let report = serde_json::json!({
        "ok": ok,
        "wall_secs": { "clean": t_clean, "faulty": t_faulty, "bench": t_bench },
        "system": run::system_info(sensors.read().as_ref(), None),
        "reading": sensors.read(),
        "events_last_day": events::since(run::now_unix().saturating_sub(86_400)).len(),
        "clean": run::StabilityResult { samples: clean.samples.iter().take(3).cloned().collect(), ..clean },
        "profiles": others,
        "faulty": { "verdict": faulty.verdict, "faults": faulty.faults, "ran_secs": faulty.ran_secs },
        "bench": bench.map(|b| bench::BenchResult { frame_ms: vec![], ..b }).map_err(|e| e),
    });
    let text = serde_json::to_string_pretty(&report).unwrap_or_default();
    match out {
        Some(path) => drop(std::fs::write(path, &text)),
        None => println!("{text}"),
    }
    if ok { 0 } else { 1 }
}

fn main() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--selftest") {
        std::process::exit(selftest(args.next()));
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let store = Arc::new(Store(app.path().local_data_dir()?.join("ChamberTech").join("StressTest")));
            let sensors = Arc::new(Sensors::start(&app.path().resource_dir()?.join("sensors")));
            let recovered = store.recover(run::system_info(None, None));
            app.manage(App {
                store,
                sensors,
                live: Arc::new(Mutex::new(Live::default())),
                stop: Arc::new(AtomicBool::new(false)),
                busy: Arc::new(AtomicBool::new(false)),
                recovered: Mutex::new(recovered),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_stability,
            start_benchmark,
            stop,
            status,
            acknowledge,
            overview,
            get_record,
            update_record,
            delete_record,
            save_report
        ])
        .run(tauri::generate_context!())
        .expect("error while running ChamberTech Stress Test");
}
