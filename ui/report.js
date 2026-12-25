// Builds the client report as one self-contained HTML string. The same markup is shown inside
// the app and written to disk by "Save report", so what the client gets is what was on screen.

const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const fmtDur = (secs) => {
  const s = Math.round(secs);
  if (s >= 3600) return `${+(s / 3600).toFixed(1)} h`;
  if (s >= 600 || s % 60 === 0) return `${Math.round(s / 60)} min`;
  return s >= 60 ? `${Math.floor(s / 60)} min ${s % 60} s` : `${s} s`;
};
const fmtTemp = (v) => (v == null ? "–" : `${Math.round(v)}°C`);
const fmtGhz = (mhz) => (mhz == null ? "–" : `${(mhz / 1000).toFixed(2)} GHz`);
const fmtMhz = (mhz) => (mhz == null ? "–" : `${Math.round(mhz)} MHz`);
const fmtW = (v) => (v == null ? "–" : `${Math.round(v)} W`);
const fmtInt = (v) => (v == null ? "–" : Math.round(v).toLocaleString());
const fmtDate = (unix) => new Date(unix * 1000).toLocaleString(undefined, { year: "numeric", month: "long", day: "numeric", hour: "numeric", minute: "2-digit" });

/** Changes smaller than this are run-to-run noise, not a result. */
const MARGIN_PCT = 3;

const REPORT_CSS = `
.rep { --ink:#16161c; --ink2:#55556a; --line:#e3e3ec; --violet:#6d28d9; --ok:#15803d; --bad:#b91c1c; --warn:#a16207;
  background:#fff; color:var(--ink); font:400 14px/1.5 Inter,"Segoe UI",system-ui,sans-serif; padding:40px 44px; }
.rep * { box-sizing:border-box; margin:0; }
.rep header { display:flex; align-items:center; gap:14px; padding-bottom:20px; border-bottom:2px solid var(--ink); }
.rep header img { width:44px; height:44px; border-radius:8px; }
.rep header div { flex:1; }
.rep h1 { font-size:20px; font-weight:800; letter-spacing:-0.01em; }
.rep h2 { font-size:13px; font-weight:700; text-transform:uppercase; letter-spacing:.06em; color:var(--ink2); margin:28px 0 10px; }
.rep .sub { color:var(--ink2); font-size:13px; }
.rep .right { text-align:right; }
.rep .verdict { display:flex; gap:16px; align-items:center; margin-top:24px; padding:20px 22px; border-radius:10px; border:2px solid; }
.rep .verdict b { font-size:26px; font-weight:800; line-height:1.15; display:block; }
.rep .verdict .mark { width:52px; height:52px; border-radius:50%; display:grid; place-items:center; color:#fff; font-size:28px; font-weight:800; flex-shrink:0; }
.rep .pass { border-color:var(--ok); background:#f0fdf4; } .rep .pass .mark { background:var(--ok); } .rep .pass b { color:var(--ok); }
.rep .fail { border-color:var(--bad); background:#fef2f2; } .rep .fail .mark { background:var(--bad); } .rep .fail b { color:var(--bad); }
.rep .part { border-color:var(--warn); background:#fefce8; } .rep .part .mark { background:var(--warn); } .rep .part b { color:var(--warn); }
.rep table { width:100%; border-collapse:collapse; font-size:13px; }
.rep th { text-align:left; font-weight:600; color:var(--ink2); font-size:12px; padding:6px 10px 6px 0; border-bottom:1px solid var(--line); }
.rep td { padding:8px 10px 8px 0; border-bottom:1px solid var(--line); vertical-align:top; }
.rep td.n, .rep th.n { text-align:right; font-variant-numeric:tabular-nums; }
.rep .yes { color:var(--ok); font-weight:700; } .rep .no { color:var(--bad); font-weight:700; } .rep .na { color:var(--ink2); }
.rep .up { color:var(--ok); font-weight:700; } .rep .down { color:var(--bad); font-weight:700; }
.rep .tiles { display:grid; grid-template-columns:repeat(4,1fr); gap:10px; }
.rep .tile { border:1px solid var(--line); border-radius:8px; padding:12px 14px; }
.rep .tile b { display:block; font-size:22px; font-weight:800; font-variant-numeric:tabular-nums; }
.rep .tile span { font-size:12px; color:var(--ink2); }
.rep .big { display:flex; align-items:baseline; gap:14px; margin-bottom:12px; }
.rep .big b { font-size:40px; font-weight:800; color:var(--violet); line-height:1; }
.rep svg { display:block; width:100%; height:auto; margin-top:6px; }
.rep ul { padding-left:18px; } .rep li { margin:4px 0; }
.rep .fine { margin-top:28px; padding-top:14px; border-top:1px solid var(--line); font-size:12px; color:var(--ink2); }
.rep .legend { display:flex; gap:16px; font-size:12px; color:var(--ink2); margin-top:4px; }
.rep .legend i { display:inline-block; width:14px; height:3px; border-radius:2px; vertical-align:middle; margin-right:5px; }
@media print { .rep { padding:0; } .rep .verdict, .rep .tile { break-inside:avoid; } .rep h2 { break-after:avoid; } }
`;

/** Line chart as inline SVG. series: [{color, points:[[x,y]...]}], bands: [{from,to,label}] */
function chartSvg({ series, bands = [], xMax, yMin, yMax, yUnit, ink = "#55556a", grid = "#e3e3ec", height = 220 }) {
  const W = 760, H = height, L = 44, R = 8, T = 18, B = 22;
  const x = (v) => L + (v / (xMax || 1)) * (W - L - R);
  const y = (v) => T + (1 - (v - yMin) / (yMax - yMin || 1)) * (H - T - B);
  let out = `<svg viewBox="0 0 ${W} ${H}" role="img" font-family="Inter,Segoe UI,sans-serif" font-size="10">`;
  bands.forEach((b, i) => {
    const x0 = x(b.from), x1 = x(Math.min(b.to, xMax));
    if (i % 2) out += `<rect x="${x0}" y="${T}" width="${Math.max(x1 - x0, 0)}" height="${H - T - B}" fill="${grid}" opacity=".45"/>`;
    if (x1 - x0 > 60) out += `<text x="${(x0 + x1) / 2}" y="11" text-anchor="middle" fill="${ink}">${esc(b.label)}</text>`;
  });
  for (let i = 0; i <= 4; i++) {
    const v = yMin + ((yMax - yMin) * i) / 4;
    out += `<line x1="${L}" x2="${W - R}" y1="${y(v)}" y2="${y(v)}" stroke="${grid}"/><text x="${L - 6}" y="${y(v) + 3}" text-anchor="end" fill="${ink}">${Math.round(v)}${yUnit}</text>`;
  }
  for (const s of series) {
    const pts = s.points.filter((p) => p[1] != null);
    if (pts.length > 1) out += `<polyline fill="none" stroke="${s.color}" stroke-width="1.8" stroke-linejoin="round" points="${pts.map((p) => `${x(p[0]).toFixed(1)},${y(Math.min(Math.max(p[1], yMin), yMax)).toFixed(1)}`).join(" ")}"/>`;
  }
  return out + "</svg>";
}

function tempChart(st, colors = {}) {
  if (!st.samples?.some((s) => s.cpu_temp != null || s.gpu_temp != null)) return "";
  return chartSvg({
    xMax: Math.max(st.ran_secs, 1), yMin: 20, yMax: 110, yUnit: "°",
    bands: (st.phases ?? []).map((p) => ({ from: p.start, to: p.start + p.secs, label: p.name })),
    series: [
      { color: colors.cpu ?? "#6d28d9", points: st.samples.map((s) => [s.t, s.cpu_temp]) },
      { color: colors.gpu ?? "#0d9488", points: st.samples.map((s) => [s.t, s.gpu_temp]) },
    ],
    ...colors,
  });
}

// A single-part test only speaks for that part, and the headline has to say so.
const part = (st) => (st.test && st.test !== "full" ? `${st.test_name}: ` : "");
const cap = (s) => s.charAt(0).toUpperCase() + s.slice(1);
const VERDICTS = {
  pass: (st) => ["pass", "✓", cap(`${part(st)}stable`), `Zero errors in ${fmtDur(st.ran_secs)} of verified load.`],
  fail: (st) => ["fail", "✕", cap(`${part(st)}not stable`), `Failed ${fmtDur(st.ran_secs)} into a ${fmtDur(st.planned_secs)} test.`],
  crashed: (st) => ["fail", "✕", "Not stable", `The PC crashed or restarted ${fmtDur(st.ran_secs)} into the test.`],
  stopped: (st) => ["part", "!", "Test stopped early", `No errors in the ${fmtDur(st.ran_secs)} it ran, out of ${fmtDur(st.planned_secs)} planned. Not a full result.`],
  incomplete: (st) => ["part", "!", "Memory not tested", `No errors in the ${fmtDur(st.ran_secs)} it ran, but memory could not be tested. Not a full result.`],
};

const WHAT = {
  "Each core on its own": "One core at a time at its top clock speed. Catches a core that is undervolted too far.",
  "All cores at full heat": "Every core on heavy AVX math. Catches voltage and cooling problems.",
  "Memory": "Fills free memory with a pattern and reads it back. Catches unstable RAM timings.",
  "Memory and processor together": "Memory test with the processor loaded and hot. Catches memory controller problems.",
  "Graphics card at full load": "Full graphics load with frames compared pixel for pixel. Catches artifacts and overheating.",
  "Graphics card at changing load": "Steps the card between 30% and 100% load. Catches undervolts that only crash at partial load.",
  "Processor switching on and off": "All cores jumping between idle and full load. Catches voltage dips on load changes.",
  "Everything at once": "Processor and graphics card together, switching on and off. Catches power delivery problems.",
};

function stabilitySection(st) {
  const [cls, mark, title, line] = (VERDICTS[st.verdict] ?? VERDICTS.stopped)(st);
  const problems = [...st.faults.map((f) => `${f.source}: ${f.detail} (${fmtDur(f.secs)} in)`), ...st.events.filter((e) => e.severity === "fail").map((e) => `Windows error log: ${e.what}`)];
  const bad = st.verdict === "fail" || st.verdict === "crashed";

  // Long tests repeat each phase in rounds, so add the rounds up per phase.
  const phases = st.phases ?? [];
  const names = [...new Set([...(st.planned ?? []), ...phases.map((p) => p.name)])];
  const rows = names.map((name) => {
    const mine = phases.filter((p) => p.name === name);
    const ran = mine.reduce((sum, p) => sum + Math.min(p.secs, Math.max(st.ran_secs - p.start, 0)), 0);
    const cut = mine.some((p) => p.start + p.secs > st.ran_secs + 1); // the test ended inside this phase
    const last = phases[phases.length - 1]?.name === name;
    const state = !mine.length ? `<span class="na">Not reached</span>`
      : st.verdict === "incomplete" && name.startsWith("Memory") ? `<span class="na">Not tested</span>`
      : cut && last && st.verdict !== "pass" ? (bad ? `<span class="no">✕ Failed here</span>` : `<span class="na">Stopped here</span>`)
      : `<span class="yes">✓ Passed</span>`;
    return `<tr><td><strong>${esc(name)}</strong><br><span class="sub">${esc(WHAT[name] ?? "")}</span></td><td class="n">${mine.length ? fmtDur(ran) : "–"}</td><td class="n">${state}</td></tr>`;
  });
  const failEvents = st.events.filter((e) => e.severity === "fail").length;
  rows.push(`<tr><td><strong>Windows hardware error log</strong><br><span class="sub">Windows records it when the processor or memory catches itself making a mistake.</span></td><td class="n">whole test</td><td class="n">${failEvents ? `<span class="no">✕ ${failEvents} logged</span>` : `<span class="yes">✓ 0 errors</span>`}</td></tr>`);

  const s = st.stats ?? {};
  const tiles = [
    [fmtTemp(s.cpu_temp_max), "Hottest the processor got"],
    [fmtTemp(s.gpu_temp_max), "Hottest the graphics card got"],
    [fmtGhz(s.cpu_clock_max), "Top processor clock"],
    [fmtGhz(s.cpu_clock_loaded), "Clock with all cores loaded"],
    [fmtW(s.cpu_power_max), "Peak processor power"],
    [fmtW(s.gpu_power_max), "Peak graphics card power"],
    [fmtMhz(s.gpu_clock_max), "Top graphics card clock"],
    [s.cpu_vcore_max == null ? "–" : `${s.cpu_vcore_max.toFixed(3)} V`, "Peak processor voltage"],
  ].filter((t) => t[0] !== "–");

  const work = [
    st.cpu_checks ? `${fmtInt(st.cpu_checks)} processor results checked against known answers (${esc(st.simd)}, ${st.threads} threads)` : "",
    st.ram_verified_gb >= 0.1 ? `${st.ram_verified_gb.toFixed(st.ram_verified_gb < 10 ? 1 : 0)} GB of memory written and read back${st.ram_tested_gb ? ` (${fmtInt((st.ram_verified_gb / st.ram_tested_gb) * 100)}% coverage of ${st.ram_tested_gb.toFixed(0)} GB)` : ""}` : "",
    st.gpu_checks ? `${fmtInt(st.gpu_frames)} frames rendered, ${fmtInt(st.gpu_checks)} compared pixel for pixel` : "",
  ].filter(Boolean);

  const chart = tempChart(st);
  return `
  <div class="verdict ${cls}"><span class="mark">${mark}</span><div><b>${title}</b>${esc(line)}</div></div>
  ${problems.length ? `<h2>What went wrong</h2><ul>${problems.map((p) => `<li>${esc(p)}</li>`).join("")}</ul>` : ""}
  <h2>What was tested</h2>
  ${st.test_name ? `<p class="sub" style="margin-bottom:8px">${esc(st.test_name)} test${st.profile_name && st.profile_name !== st.test_name ? `, ${esc(st.profile_name)} profile` : ""}, ${fmtDur(st.planned_secs)} planned.${st.test !== "full" ? ` Only the ${esc(st.test_name.toLowerCase())} was tested.` : ""}</p>` : ""}
  <table><tr><th>Test</th><th class="n">Time</th><th class="n">Result</th></tr>${rows.join("")}</table>
  ${work.length ? `<p class="sub" style="margin-top:10px">${work.join(" · ")}</p>` : ""}
  ${tiles.length ? `<h2>Temperatures and clocks</h2><div class="tiles">${tiles.map((t) => `<div class="tile"><b>${t[0]}</b><span>${t[1]}</span></div>`).join("")}</div>` : ""}
  ${chart ? `${chart}<div class="legend"><span><i style="background:#6d28d9"></i>Processor °C</span><span><i style="background:#0d9488"></i>Graphics card °C</span></div>` : ""}
  ${st.warnings?.length ? `<h2>Notes</h2><ul>${st.warnings.map((w) => `<li>${esc(w)}</li>`).join("")}</ul>` : ""}`;
}

function change(before, after) {
  if (before == null || after == null || !before) return `<span class="na">–</span>`;
  const pct = (after / before - 1) * 100;
  const text = `${pct >= 0 ? "+" : ""}${pct.toFixed(1)}%`;
  if (Math.abs(pct) < MARGIN_PCT) return `<span class="na">${text} (no real change)</span>`;
  return `<span class="${pct > 0 ? "up" : "down"}">${text}</span>`;
}

function benchSection(before, after) {
  const one = after ?? before;
  const both = before && after;
  const fps = (v) => (v == null ? "–" : v.toFixed(v < 100 ? 1 : 0));
  const metrics = [
    ["Overall score", (b) => b.overall, fmtInt, "All four tests combined."],
    ["Gaming test: average FPS", (b) => b.game_fps, fps, "Game logic, 4,000 draw calls and shading every frame, at 1080p."],
    ["Gaming test: 1% low FPS", (b) => b.game_low, fps, "The frame rate in the worst moments. This is what stutter feels like."],
    ["Graphics score", (b) => b.gpu_score, fmtInt, "Heavy shading with almost no processor work."],
    ["Processor score", (b) => b.cpu_score, fmtInt, "Game logic on one core, plus all cores together."],
  ];
  const rows = metrics.map(([name, get, fmt, why]) => {
    const [b, a] = [before && get(before.bench), after && get(after.bench)];
    return `<tr><td><strong>${name}</strong><br><span class="sub">${why}</span></td>${both ? `<td class="n">${fmt(b)}</td><td class="n">${fmt(a)}</td><td class="n">${change(b, a)}</td>` : `<td class="n">${fmt(get(one.bench))}</td>`}</tr>`;
  });

  let head = "";
  if (both) {
    const pct = (after.bench.overall / before.bench.overall - 1) * 100;
    head = Math.abs(pct) < MARGIN_PCT
      ? `<div class="big"><b>${pct >= 0 ? "+" : ""}${pct.toFixed(1)}%</b><span>overall. That is inside the ${MARGIN_PCT}% run-to-run margin, so no measurable change.</span></div>`
      : `<div class="big"><b>${pct >= 0 ? "+" : ""}${pct.toFixed(1)}%</b><span>overall performance after the tune, measured on this PC.</span></div>`;
  }

  const ft = (rec) => (rec?.bench.frame_ms ?? []).map((v, i, all) => [i / Math.max(all.length - 1, 1), v]);
  const all = [...ft(before), ...ft(after)].map((p) => p[1]);
  const frames = all.length > 2
    ? chartSvg({ xMax: 1, yMin: 0, yMax: Math.max(...all) * 1.15, yUnit: "ms", height: 170, series: [{ color: "#9ca3af", points: both ? ft(before) : [] }, { color: "#6d28d9", points: ft(one) }] }) +
      `<div class="legend">${both ? `<span><i style="background:#9ca3af"></i>Before</span>` : ""}<span><i style="background:#6d28d9"></i>${both ? "After" : esc(one.label || "This run")}</span><span>Frame time across the gaming test. Lower and flatter is smoother.</span></div>`
    : "";

  const b = one.bench;
  const method = `Rendered off-screen at a fixed 1920×1080, so the monitor, V-Sync and frame caps cannot change the result. Gaming numbers are the median of ${b.game_runs?.length || 1} runs. Changes under ${MARGIN_PCT}% are within run-to-run variation. Scores compare this PC with itself; they are not 3DMark or in-game FPS.`;
  return `
  <h2>Performance${both ? ": before and after" : ""}</h2>
  ${head}
  <table><tr><th>Measurement</th>${both ? `<th class="n">Before</th><th class="n">After</th><th class="n">Change</th>` : `<th class="n">${esc(one.label || "Result")}</th>`}</tr>${rows.join("")}</table>
  ${frames}
  ${b.gpu_note ? `<p class="sub" style="margin-top:10px">${esc(b.gpu_note)}</p>` : ""}
  <p class="sub" style="margin-top:10px">${method}</p>`;
}

/** parts: { stability?, before?, after? } records. Returns the report body markup. */
function reportHtml(parts, logo) {
  const main = parts.stability ?? parts.after ?? parts.before;
  const sys = main.system ?? {};
  const kind = parts.stability ? (parts.before || parts.after ? "Stability and Performance Report" : "Stability Report") : "Performance Report";
  const system = [
    ["Processor", sys.cpu && `${sys.cpu} (${sys.cores} cores, ${sys.threads} threads)`],
    ["Graphics card", sys.gpu ?? parts.stability?.stability.gpu_name ?? (parts.after ?? parts.before)?.bench.gpu_name],
    ["Memory", sys.ram ?? (sys.ram_gb ? `${sys.ram_gb} GB` : null)],
    ["Motherboard", sys.board],
    ["Windows", sys.os],
  ].filter((r) => r[1]);
  const st = parts.stability?.stability;
  const scope = st
    ? `A pass means this PC produced zero errors for the full length of the test above. No test of any length can promise a PC will never crash; longer tests catch rarer faults. Temperatures and clocks are read from the hardware's own sensors.`
    : "";
  return `<article class="rep">
  <header>
    ${logo ? `<img src="${logo}" alt="">` : ""}
    <div><h1>ChamberTech ${kind}</h1><span class="sub">${esc(main.client || sys.pc_name || "")}${main.client && sys.pc_name ? ` · ${esc(sys.pc_name)}` : ""}</span></div>
    <div class="right sub">${esc(fmtDate(main.time))}<br>Report ${esc(main.id)}</div>
  </header>
  ${st ? stabilitySection(st) : ""}
  ${parts.before || parts.after ? benchSection(parts.before, parts.after) : ""}
  <h2>This PC</h2>
  <table>${system.map((r) => `<tr><td class="sub" style="width:140px">${r[0]}</td><td>${esc(r[1])}</td></tr>`).join("")}</table>
  <p class="fine">${scope} Tested with ChamberTech Stress Test v${esc(main.app_version)} · chambertech.net</p>
</article>`;
}

function reportDocument(body, title) {
  return `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>${esc(title)}</title><style>body{margin:0;background:#f3f3f7}main{max-width:860px;margin:24px auto;box-shadow:0 4px 24px rgba(0,0,0,.08)}@media print{body{background:#fff}main{margin:0;max-width:none;box-shadow:none}}${REPORT_CSS}</style></head><body><main>${body}</main></body></html>`;
}

// One runnable check (node ui/report.js): the pieces a client's trust rests on.
if (typeof module !== "undefined" && require.main === module) {
  const assert = require("assert");
  assert.equal(fmtDur(192), "3 min 12 s");
  assert.equal(fmtDur(1800), "30 min");
  assert.match(change(100, 112), /class="up">\+12\.0%/);
  assert.match(change(100, 101), /no real change/);
  assert.match(change(100, 90), /class="down">-10\.0%/);
  assert.equal(esc(`<a onclick="x">`), "&lt;a onclick=&quot;x&quot;&gt;");
  const st = { verdict: "fail", ran_secs: 192, planned_secs: 1800, faults: [{ secs: 190, source: "RAM", detail: "<b>bad</b>" }], events: [], phases: [{ name: "Each core on its own", start: 0, secs: 360 }], stats: {}, samples: [] };
  const html = reportHtml({ stability: { id: "1-stability", time: 1, client: "<script>", system: {}, app_version: "1", stability: st } });
  assert(!html.includes("Not reached") && html.includes("Not stable") && html.includes("Failed here") && !html.includes("<script>") && !html.includes("<b>bad</b>"));
  // A processor-only pass must not read as "the PC is stable", and unreached phases must show.
  const cpu = { ...st, verdict: "stopped", faults: [], test: "cpu", test_name: "Processor", profile_name: "Balanced", planned: ["Each core on its own", "All cores at full heat"], phases: [{ name: "Each core on its own", start: 0, secs: 100 }, { name: "Each core on its own", start: 150, secs: 100 }] };
  const partial = stabilitySection(cpu);
  assert(partial.includes("Stopped here") && partial.includes("Not reached") && partial.includes("Only the processor was tested"));
  assert(stabilitySection({ ...cpu, verdict: "pass", ran_secs: 250 }).includes("<b>Processor: stable</b>"));
  assert.match(stabilitySection({ ...cpu, verdict: "pass", ram_verified_gb: 100, ram_tested_gb: 25 }), /400% coverage of 25 GB/);
  // Memory that Windows refused to hand out was never tested, so nothing may call it stable or passed.
  const noRam = stabilitySection({ ...cpu, verdict: "incomplete", planned: ["Memory"], phases: [{ name: "Memory", start: 0, secs: 100 }] });
  assert(noRam.includes("<b>Memory not tested</b>") && noRam.includes("Not tested</span>") && !noRam.includes("✓ Passed"));
  console.log("report.js ok");
}
