// ponytail: dev-only stand-in for the Rust engine so the UI can be previewed in a plain browser.
// Inside the app window.__TAURI__ already exists and this file does nothing. All numbers here
// are made up.
(() => {
  if (window.__TAURI__) return;
  const now = Math.floor(Date.now() / 1000);
  const system = { cpu: "AMD Ryzen 7 7800X3D", cores: 8, threads: 16, ram_gb: 32, ram: "2 x 16 GB @ 6000 MHz", board: "ASUS ROG STRIX B650E-F", gpu: "NVIDIA GeForce RTX 4070 SUPER", os: "Windows 11 Pro 24H2", pc_name: "SAMPLE-PC" };
  const wave = (i, base, amp) => base + amp * Math.sin(i / 9) + (i % 7) * 0.3;
  const phases = [["Each core on its own", 0.18], ["All cores at full heat", 0.2], ["Memory", 0.2], ["Memory and processor together", 0.05], ["Graphics card at full load", 0.1], ["Graphics card at changing load", 0.12], ["Everything at once", 0.15]];
  const tests = [{ id: "full", name: "Full system" }, { id: "cpu", name: "Processor" }, { id: "memory", name: "Memory" }, { id: "gpu", name: "Graphics card" }];
  const P = (test, id, name, blurb) => ({ test, id, name, blurb });
  const profiles = [
    P("full", "balanced", "Balanced", "Any tune, or when you are not sure what was changed"), P("full", "per-core", "Ryzen PBO / Curve Optimizer", "Per-core undervolts: most time on single cores at top boost"),
    P("full", "all-core", "All-core overclock", "Intel or AMD manual overclock: mostly sustained AVX heat"), P("full", "memory", "Memory tune", "XMP, EXPO or manual timings: mostly memory coverage"),
    P("full", "graphics", "Graphics card tune", "GPU overclock or undervolt: mostly graphics, full and changing load"),
    P("cpu", "balanced", "Balanced", "Single cores, all cores and load changes"), P("cpu", "per-core", "Ryzen PBO / Curve Optimizer", "Per-core undervolts: single cores at top boost"), P("cpu", "all-core", "All-core overclock", "Voltage and cooling under sustained AVX"),
    P("memory", "balanced", "Memory", "Pattern coverage, then memory with the processor loaded"),
    P("gpu", "balanced", "Balanced", "Full load and changing load"), P("gpu", "overclock", "Overclock", "Artifacts show at full load and heat"), P("gpu", "undervolt", "Undervolt", "Crashes show at partial load and on load changes"),
  ];
  let at = 0;
  const stability = {
    verdict: "pass", planned_secs: 1800, ran_secs: 1800, faults: [], events: [],
    warnings: [],
    stats: { cpu_temp_max: 84, gpu_temp_max: 71, gpu_hot_max: 83, cpu_clock_max: 5050, cpu_clock_loaded: 4870, gpu_clock_max: 2805, cpu_power_max: 88, gpu_power_max: 214, cpu_vcore_max: 1.212 },
    samples: Array.from({ length: 300 }, (_, i) => ({ t: i * 6, cpu_temp: i < 60 ? wave(i, 62, 4) : i < 135 ? wave(i, 82, 2) : i < 210 ? wave(i, 66, 2) : i < 255 ? wave(i, 55, 2) : wave(i, 80, 4), gpu_temp: i < 210 ? wave(i, 44, 1) : wave(i, 68, 3) })),
    phases: phases.map(([name, share]) => ({ name, start: (at += share * 1800) - share * 1800, secs: share * 1800 })),
    planned: phases.map((p) => p[0]), test: "full", test_name: "Full system", profile: "balanced", profile_name: "Balanced", ram_tested_gb: 22,
    threads: 16, simd: "AVX-512", cpu_checks: 1482300, ram_verified_gb: 412.6, gpu_frames: 61840, gpu_checks: 1288, gpu_name: system.gpu, sensors: true, cpu_temp_read: true,
  };
  const bench = (k) => ({
    score_version: 1, logic_tps: 310 * k, multi_ups: 5200 * k, gpu_fps: 141 * (1 + (k - 1) / 3), game_fps: 187 * k, game_low: 121 * k * k,
    game_runs: [186 * k, 187 * k, 189 * k], frame_ms: Array.from({ length: 300 }, (_, i) => 5.3 / k + (i % 41 === 0 ? 3.2 / (k * k * k) : 0) + (i % 5) * 0.08),
    cpu_score: Math.round(12600 * k), gpu_score: Math.round(11750 * (1 + (k - 1) / 3)), gaming_score: Math.round(10740 * k * 1.06 ** (k > 1 ? 1 : 0)), overall: Math.round(11400 * k * (k > 1 ? 1.02 : 1)),
    gpu_name: system.gpu, gpu_backend: "Dx12",
  });
  const rec = (id, time, extra) => ({ id, time, client: "Sample client", app_version: "1.0.0", system, label: "", ...extra });
  let records = [
    rec(`${now - 600}-benchmark`, now - 600, { kind: "benchmark", label: "After", bench: bench(1.12) }),
    rec(`${now - 2600}-stability`, now - 2600, { kind: "stability", stability }),
    rec(`${now - 9000}-benchmark`, now - 9000, { kind: "benchmark", label: "Before", bench: bench(1) }),
  ];
  if (location.hash === "#empty") records = [];
  if (location.hash === "#fail") {
    Object.assign(stability, { verdict: "fail", ran_secs: 432, faults: [{ secs: 431, source: "CPU integer", detail: "Logical CPU 6 returned a wrong result (got 9f0ae7986997c8bf, expected 9f0ae7986997c8be)" }], samples: stability.samples.slice(0, 72), phases: stability.phases.slice(0, 2), ram_verified_gb: 0, gpu_frames: 0, gpu_checks: 0, cpu_checks: 288100 });
  }

  // Like the engine: the list gets summaries, a report asks for the full record.
  const pick = (o, keys) => o && Object.fromEntries(keys.map((k) => [k, o[k]]));
  const summary = (r) => ({ ...pick(r, ["id", "time", "label", "client"]), stability: pick(r.stability, ["verdict", "ran_secs", "test", "test_name", "profile", "profile_name"]), bench: pick(r.bench, ["overall"]) });
  let run = null;
  const reading = (hot) => ({ pawnio: location.hash !== "#nodriver", cpu_temp: location.hash === "#nodriver" ? null : hot ? 81 + Math.random() * 3 : 41, cpu_clock: hot ? 4870 : 3600, gpu_temp: hot ? 64 : 38, gpu_clock: hot ? 2790 : 210 });
  const api = {
    overview: () => ({ system, records: records.map(summary), tests, profiles, recovered: null, version: "1.0.0", is_windows: false }),
    status: () => {
      if (!run) return { kind: "", reading: reading(false) };
      const elapsed = (Date.now() - run.t0) / 1000 * (run.kind === "stability" ? 60 : 1);
      if (run.stop || elapsed >= run.total) {
        const done = run;
        run = null;
        return { kind: "", finished: done.stop ? null : records[done.kind === "stability" ? 1 : 0]?.id, error: done.stop && done.kind === "benchmark" ? "Stopped" : null };
      }
      const p = run.kind === "stability" ? phases[Math.min(Math.floor((elapsed / run.total) * phases.length), phases.length - 1)][0] : "Gaming: run 2 of 3";
      return { kind: run.kind, phase: p, elapsed: run.kind === "stability" ? elapsed : elapsed / run.total, total: run.kind === "stability" ? run.total : 1, faults: 0, cpu_checks: Math.round(elapsed * 820), ram_verified_gb: elapsed / 5, gpu_fps: 143, reading: reading(true) };
    },
    start_stability: ({ minutes }) => void (run = { kind: "stability", t0: Date.now(), total: minutes * 60 }),
    start_benchmark: () => void (run = { kind: "benchmark", t0: Date.now(), total: 8 }),
    stop: () => void (run && (run.stop = true)),
    acknowledge: () => {},
    get_record: ({ id }) => {
      const r = records.find((x) => x.id === id);
      if (!r) throw "No such record";
      return r;
    },
    delete_record: ({ id }) => void (records = records.filter((r) => r.id !== id)),
    save_report: () => {},
  };
  window.__TAURI__ = {
    core: { invoke: async (cmd, args) => api[cmd](args ?? {}) },
    dialog: { save: async () => null },
    opener: { openUrl: (url) => window.open(url, "_blank") },
  };
})();
