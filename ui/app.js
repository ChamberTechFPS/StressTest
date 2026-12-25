// ChamberTech Stress Test UI: starts runs, shows live numbers, renders reports.
// The Rust engine does all testing and judging; nothing here decides pass or fail.
const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);

let records = [];
let system = {};
let catalog = { tests: [], profiles: [] };

// How sure each length makes you, from how the overclocking community validates tunes.
const LENGTHS = {
  10: "Quick check. Catches obvious problems only.",
  30: "Standard. Enough after a mild tune: XMP or EXPO, PBO, a small undervolt.",
  60: "Extended. For a manual overclock or Curve Optimizer.",
  180: "Deep. For manual memory timings or aggressive per-core undervolts. These faults can take hours to show.",
  480: "Overnight. The enthusiast bar. Every phase repeats in 30-minute rounds.",
};
let rowLimit = 50; // saved results on screen; "Show more" doubles it
let live = {};
let runSamples = []; // live chart points for the run on screen
let shown = null; // { parts, title } of the open report
let logo = "";

const errText = (e) => String(e?.message ?? e).split("\n")[0].slice(0, 200);

let toastTimer;
function toast(text, error) {
  const t = $("toast");
  t.textContent = text;
  t.className = `toast${error ? " error" : ""}`;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.hidden = true), 5000);
}

function show(view) {
  for (const id of ["home", "running", "report"]) $(id).hidden = id !== view;
}

// ---------- home ----------

const VERDICT_BADGE = { pass: ["ok", "Stable"], fail: ["bad", "Not stable"], crashed: ["bad", "Crashed"], stopped: ["warn", "Stopped early"] };

/** Newest record matching `test`. Records arrive newest first. */
const newest = (test) => records.find(test);

/** The combined client report: newest stability test plus the newest Before and After benchmarks. */
function clientParts() {
  const after = newest((r) => r.bench && r.label === "After");
  // A "Before" only counts if it was run before the "After" it is compared with.
  const before = newest((r) => r.bench && r.label === "Before" && (!after || r.time <= after.time));
  return { stability: newest((r) => r.stability), before, after };
}

function renderHome() {
  $("pc").textContent = [system.cpu, system.gpu, system.ram ?? (system.ram_gb ? `${system.ram_gb} GB` : "")].filter(Boolean).join(" · ");
  const box = $("records");
  box.textContent = "";
  if (!records.length) {
    const e = document.createElement("p");
    e.className = "empty";
    e.textContent = "No results yet. Run the benchmark before you tune, then the stability test and the benchmark again after.";
    box.append(e);
  }
  addRows();
  const parts = clientParts();
  $("open-report").hidden = !(parts.stability || (parts.before && parts.after));
}

/** Adds the rows that rowLimit allows and the list does not have yet, newest first. */
function addRows() {
  const box = $("records");
  const dates = dateFormat();
  for (const r of records.slice(box.children.length, rowLimit)) {
    const row = document.createElement("div");
    row.className = "row";
    row.tabIndex = -1; // focus lands here after "Show more" or a delete
    row.role = "group"; // so a screen reader reads the label below when it does
    const [cls, text] = r.stability ? VERDICT_BADGE[r.stability.verdict] ?? ["", r.stability.verdict] : ["violet", `${fmtInt(r.bench.overall)} pts`];
    const st = r.stability;
    const what = st ? [`${st.test_name || "Stability"} test`, st.test === "full" && st.profile === "balanced" ? "" : st.profile_name, fmtDur(st.ran_secs)].filter(Boolean).join(" · ") : `Benchmark${r.label ? ` · ${r.label}` : ""}`;
    const when = fmtDate(r.time, dates);
    row.ariaLabel = `${text}, ${what}, ${when}`;
    row.innerHTML = `<span class="badge ${cls}">${esc(text)}</span><div class="row-info"><strong>${esc(what)}</strong><div class="meta">${esc(when)}${r.client ? ` · ${esc(r.client)}` : ""}</div></div>`;
    const view = document.createElement("button");
    view.className = "btn";
    view.type = "button";
    view.textContent = "View";
    view.onclick = () => openReport(r.stability ? { stability: r } : { [r.label === "Before" ? "before" : "after"]: r });
    const del = document.createElement("button");
    del.className = "btn btn-ghost btn-icon";
    del.type = "button";
    del.title = "Delete this result";
    del.setAttribute("aria-label", "Delete this result");
    del.innerHTML = `<svg class="icon" aria-hidden="true"><use href="#i-x"/></svg>`;
    // Two-step delete: first click arms it for 3 s.
    del.onclick = async () => {
      if (!del.classList.contains("btn-danger")) {
        del.classList.add("btn-danger");
        del.title = "Click again to delete";
        return setTimeout(() => del.classList.remove("btn-danger"), 3000);
      }
      await invoke("delete_record", { id: r.id }).catch((e) => toast(errText(e), true));
      const at = [...box.children].indexOf(row);
      await refresh();
      // The focused button went with its row. Stay at that place in the list, but not on a delete button:
      // a held Enter key would go on deleting.
      if (at >= 0 && document.activeElement === document.body) box.children[Math.min(at, box.children.length - 1)].focus();
    };
    row.append(view, del);
    box.append(row);
  }
  $("more").hidden = records.length <= rowLimit;
  $("more").textContent = `Show more (${fmtInt(rowLimit)} of ${fmtInt(records.length)})`;
}

/** Radio choices built from the engine's catalog, so the UI never lists a test the engine lacks. */
function radios(box, name, items, render, checked) {
  box.textContent = "";
  for (const it of items) {
    const label = document.createElement("label");
    label.innerHTML = `<input type="radio" name="${name}" value="${esc(it.id)}"${it.id === checked ? " checked" : ""}>${render(it)}`;
    box.append(label);
  }
}

function renderProfiles() {
  const list = catalog.profiles.filter((p) => p.test === picked("test"));
  // One profile means there is nothing to choose.
  radios($("profiles"), "profile", list.length > 1 ? list : [], (p) => `<strong>${esc(p.name)}</strong><span>${esc(p.blurb)}</span>`, list[0]?.id);
}

const pickedProfile = () => document.querySelector('input[name="profile"]:checked')?.value ?? catalog.profiles.find((p) => p.test === picked("test")).id;

async function refresh() {
  const o = await invoke("overview");
  ({ records, system } = o);
  if (!catalog.tests.length) {
    catalog = { tests: o.tests, profiles: o.profiles };
    radios($("tests"), "test", catalog.tests, (t) => `<span>${esc(t.name)}</span>`, "full");
    $("tests").onchange = renderProfiles;
    renderProfiles();
  }
  $("version").textContent = o.version;
  renderHome();
  return o;
}

// ---------- report ----------

function openReport(parts) {
  const main = parts.stability ?? parts.after ?? parts.before;
  shown = { parts, title: `ChamberTech report ${main.client || main.system?.pc_name || ""} ${new Date(main.time * 1000).toISOString().slice(0, 10)}`.replace(/\s+/g, " ").trim() };
  $("report-sheet").innerHTML = `<style>${REPORT_CSS}</style>${reportHtml(parts, logo)}`;
  show("report");
  window.scrollTo(0, 0);
}

async function saveReport() {
  const name = `${shown.title.replace(/[^\w .-]/g, "")}.html`;
  try {
    const path = await window.__TAURI__.dialog.save({ defaultPath: name, filters: [{ name: "Report", extensions: ["html"] }] });
    if (!path) return;
    await invoke("save_report", { path, html: reportDocument(reportHtml(shown.parts, logo), shown.title) });
    toast("Report saved. It opens in any browser.");
  } catch (e) {
    toast(errText(e), true);
  }
}

// ---------- running ----------

function tile(value, label, cls = "") {
  return `<div class="stat ${cls}"><b>${value}</b><span>${label}</span></div>`;
}

function renderRunning() {
  const r = live.reading ?? {};
  const stability = live.kind === "stability";
  $("run-kind").textContent = stability ? `${runTitle} · ${fmtDur(live.total)}` : "Benchmark";
  $("run-phase").textContent = live.phase || "Starting";
  $("run-bar").style.width = `${Math.min((live.elapsed / (live.total || 1)) * 100, 100)}%`;
  $("run-time").textContent = stability ? `${fmtDur(Math.max(live.total - live.elapsed, 0))} left` : "About 90 seconds in total";
  $("stop").textContent = stability ? "Stop test" : "Stop benchmark";
  const tiles = stability
    ? [tile(live.faults, live.faults ? "errors found" : "errors so far", live.faults ? "bad" : "good"), tile(fmtInt(live.cpu_checks), "results checked")]
    : [];
  tiles.push(tile(fmtTemp(r.cpu_temp), "processor"), tile(fmtGhz(r.cpu_clock), r.clock_estimated ? "processor clock (estimate)" : "processor clock"));
  tiles.push(tile(fmtTemp(r.gpu_temp), "graphics card"), tile(fmtMhz(r.gpu_clock), "graphics clock"));
  if (stability) tiles.push(tile(live.ram_verified_gb ? `${live.ram_verified_gb.toFixed(1)} GB` : "–", "memory verified"), tile(live.gpu_fps ? `${Math.round(live.gpu_fps)} fps` : "–", "graphics load"));
  $("run-tiles").innerHTML = tiles.join("");

  if (stability && (r.cpu_temp != null || r.gpu_temp != null)) {
    runSamples.push({ t: live.elapsed, cpu_temp: r.cpu_temp, gpu_temp: r.gpu_temp });
    if (runSamples.length > 1500) runSamples = runSamples.filter((_, i) => i % 2 === 0);
    $("run-chart").hidden = false;
    $("run-chart").innerHTML = tempChart({ ran_secs: live.total, samples: runSamples, phases: [] }, { cpu: "#a78bfa", gpu: "#2dd4bf", ink: "#8a8a99", grid: "#353541" });
  } else {
    $("run-chart").hidden = true;
  }
}

// ---------- poll ----------

async function poll() {
  try {
    live = await invoke("status");
  } catch {
    return;
  }
  const r = live.reading ?? {};
  $("chip-cpu").textContent = fmtTemp(r.cpu_temp);
  $("chip-gpu").textContent = fmtTemp(r.gpu_temp);
  $("chip-clock").textContent = fmtGhz(r.cpu_clock);
  // Only nag once the helper is talking and says the driver is missing.
  $("driver-notice").hidden = !(live.reading && !r.pawnio && r.cpu_temp == null);

  if (live.kind) {
    if ($("running").hidden) {
      runSamples = [];
      show("running");
    }
    renderRunning();
  } else if (!$("running").hidden || live.finished || live.error) {
    const { finished, error } = live;
    await invoke("acknowledge");
    await refresh();
    show("home");
    if (error) toast(error === "Stopped" ? "Benchmark stopped. Nothing was saved." : error, error !== "Stopped");
    const rec = records.find((x) => x.id === finished);
    if (rec) openReport(rec.stability ? { stability: rec } : { [rec.label === "Before" ? "before" : "after"]: rec });
  }
}

// ---------- wiring ----------

async function start(command, args) {
  try {
    await invoke(command, args);
    await poll();
  } catch (e) {
    toast(errText(e), true);
  }
}

const picked = (name) => document.querySelector(`input[name="${name}"]:checked`).value;

$("client").value = localStorage.getItem("client") ?? "";
$("client").oninput = () => localStorage.setItem("client", $("client").value);
let runTitle = "Stability test";
$("start-stability").onclick = () => {
  runTitle = `${catalog.tests.find((t) => t.id === picked("test")).name} test`;
  start("start_stability", { minutes: Number(picked("len")), client: $("client").value.trim(), test: picked("test"), profile: pickedProfile() });
};
const lengthNote = () => ($("length-note").textContent = LENGTHS[picked("len")]);
$("lengths").onchange = lengthNote;
lengthNote();
$("start-benchmark").onclick = () => start("start_benchmark", { label: picked("label"), client: $("client").value.trim() });
$("stop").onclick = () => invoke("stop");
$("more").onclick = () => {
  const firstNew = rowLimit;
  rowLimit *= 2;
  addRows();
  $("records").children[firstNew].focus();
};
$("open-report").onclick = () => openReport(clientParts());
$("report-back").onclick = () => show("home");
$("report-print").onclick = () => window.print();
$("report-save").onclick = saveReport;
document.querySelectorAll("[data-url]").forEach((b) => (b.onclick = () => window.__TAURI__.opener.openUrl(b.dataset.url)));

(async () => {
  // Inline the logo so saved reports carry it without a second file.
  try {
    const blob = await (await fetch("ct.png")).blob();
    logo = await new Promise((done) => {
      const fr = new FileReader();
      fr.onload = () => done(fr.result);
      fr.readAsDataURL(blob);
    });
  } catch {}
  const o = await refresh();
  // After a benchmark labelled Before exists, the next one is most likely the After run.
  if (records.some((r) => r.bench && r.label === "Before")) document.querySelector('input[name="label"][value="After"]').checked = true;
  if (o.recovered) {
    const rec = records.find((r) => r.id === o.recovered);
    if (rec) {
      openReport({ stability: rec });
      toast("The last stability test never finished: the PC crashed or restarted. Saved as a failed result.", true);
    }
  }
  poll();
  setInterval(poll, 1000);
})();
