// safeguard-web dashboard client.
// Vanilla ES2020, no build step. The whole script is < 200 lines so a
// reviewer can read it top to bottom in one sitting.
//
// Responsibilities:
//   - Load the bundled examples into the picker on first paint.
//   - POST the textarea body to /api/compile on demand.
//   - Switch between output tabs.
//   - Update the diagnostics-count badge.
//   - Light up the diagnostics pane with minimal coloring (error/help).
//
// Deliberately not here: syntax highlighting, autocomplete, live
// re-compile-on-every-keystroke. Those would belong in a future LSP
// integration; the dashboard's job is "verify and inspect", not "edit".

"use strict";

const $ = (sel) => document.querySelector(sel);

const els = {
  source:        $("#source"),
  compileBtn:    $("#compile-btn"),
  sourceStatus:  $("#source-status"),
  exampleSelect: $("#example-select"),
  badgeDiag:     $("#badge-diag"),
  tabs:          document.querySelectorAll(".tab"),
  panels: {
    simulate:    $("#panel-simulate"),
    diagnostics: $("#panel-diagnostics"),
    "c-header":  $("#panel-c-header"),
    "c-source":  $("#panel-c-source"),
    tla:         $("#panel-tla"),
    dot:         $("#panel-dot"),
  },
};

// ─── Examples ────────────────────────────────────────────────────────

async function loadExamples() {
  const resp = await fetch("/api/examples");
  if (!resp.ok) throw new Error(`GET /api/examples → HTTP ${resp.status}`);
  const data = await resp.json();
  for (const ex of data.examples) {
    const opt = document.createElement("option");
    opt.value = ex.name;
    opt.textContent = ex.name;
    opt.dataset.source = ex.source;
    els.exampleSelect.appendChild(opt);
  }
  // Default to the first example so the user sees real code on load.
  if (data.examples.length) {
    els.source.value = data.examples[0].source;
    els.exampleSelect.value = data.examples[0].name;
  }
}

els && els.exampleSelect && els.exampleSelect.addEventListener("change", (e) => {
  const opt = e.target.selectedOptions[0];
  if (opt && opt.dataset.source !== undefined) {
    els.source.value = opt.dataset.source;
    setStatus("loaded " + opt.value, "");
  }
});

// ─── Compile ─────────────────────────────────────────────────────────

async function compile() {
  setStatus("compiling…", "working");
  els.compileBtn.disabled = true;
  try {
    const resp = await fetch("/api/compile", {
      method:  "POST",
      headers: { "content-type": "application/json" },
      body:    JSON.stringify({ source: els.source.value }),
    });
    if (!resp.ok) throw new Error(`POST /api/compile → HTTP ${resp.status}`);
    const data = await resp.json();
    render(data);
  } catch (e) {
    setStatus(`network error: ${e.message}`, "error");
    els.panels.diagnostics.textContent =
      "Failed to reach /api/compile.\n\n" + e.message;
    switchTab("diagnostics");
  } finally {
    els.compileBtn.disabled = false;
  }
}

function render(data) {
  simulator.load(els.source.value, data.machines, data.sensors);

  // 1) The diagnostics panel.
  if (data.ok) {
    els.panels.diagnostics.innerHTML =
      `<span class="diag-ok">ok</span>  parse + verify both passed.\n\n` +
      `${data.diagnostics.length === 0 ? "No diagnostics emitted." : escapeHtml(data.diagnostics_text)}`;
    setStatus("ok", "ok");
    els.badgeDiag.textContent = "0";
    els.badgeDiag.className = "badge ok";
  } else {
    els.panels.diagnostics.innerHTML = colorizeDiagnostics(data.diagnostics_text);
    const n = data.error_count;
    setStatus(`${n} ${n === 1 ? "error" : "errors"} (${data.stage})`, "error");
    els.badgeDiag.textContent = String(n);
    els.badgeDiag.className = "badge error";
  }

  // 2) The four artefact panels.
  const a = data.artefacts;
  if (a) {
    els.panels["c-header"].textContent = a.c_header;
    els.panels["c-source"].textContent = a.c_source;
    els.panels["tla"].textContent      = a.tla;
    els.panels["dot"].textContent      = a.dot;
  } else {
    const placeholder = "(no artefacts: compilation did not reach codegen)";
    els.panels["c-header"].textContent = placeholder;
    els.panels["c-source"].textContent = placeholder;
    els.panels["tla"].textContent      = placeholder;
    els.panels["dot"].textContent      = placeholder;
  }

  // 3) Always switch the user back to the diagnostics tab on a fresh
  //    compile — that is where their attention should land. Someone who is
  //    already simulating a program that still compiles stays there.
  const simulating = els.panels.simulate.classList.contains("active");
  if (!(simulating && data.ok)) switchTab("diagnostics");
}

// ─── Tabs ────────────────────────────────────────────────────────────

els.tabs.forEach((tab) => {
  tab.addEventListener("click", () => switchTab(tab.dataset.tab));
});

function switchTab(name) {
  els.tabs.forEach((t) => t.classList.toggle("active", t.dataset.tab === name));
  Object.entries(els.panels).forEach(([key, panel]) => {
    panel.classList.toggle("active", key === name);
  });
}

// ─── Helpers ─────────────────────────────────────────────────────────

function setStatus(text, kind) {
  els.sourceStatus.textContent = text;
  els.sourceStatus.className   = "status" + (kind ? " " + kind : "");
}

function escapeHtml(s) {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

// Minimal codespan-style colorizer. We do not try to reproduce the
// terminal's full ANSI output — just enough to draw the eye to error
// codes and the help line.
function colorizeDiagnostics(text) {
  return escapeHtml(text)
    .replace(/^error(\[(SG\d{3})\])?:/gm,
             (_, codeWrap, code) =>
               `<span class="diag-error">error${codeWrap
                 ? `[<span class="diag-code">${code}</span>]`
                 : ""}:</span>`)
    .replace(/^(\s*help: .*)$/gm, '<span class="diag-help">$1</span>')
    .replace(/^(\s*\+ .*)$/gm,    '<span class="diag-help">$1</span>');
}

// ─── Keyboard shortcuts ──────────────────────────────────────────────

document.addEventListener("keydown", (e) => {
  // Cmd+Enter (macOS) or Ctrl+Enter (everywhere else) → compile.
  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
    e.preventDefault();
    compile();
  }
});

els.compileBtn.addEventListener("click", compile);

// ─── Boot ────────────────────────────────────────────────────────────

loadExamples()
  .then(() => setStatus("ready — ⌘↵ to compile", ""))
  .catch((e) => setStatus(`failed to load examples: ${e.message}`, "error"));
