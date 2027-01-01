/* Cavesson UI/UX prototype interactions.
   Plain script, no dependencies, no network. Every behavior demonstrates a
   rule owned by docs/ui-ux.md (UX-*) and docs/PRD-2.0.md (PR-*); nothing here
   is runtime code. */

(function () {
  "use strict";

  var root = document.documentElement;

  /* ---------- preview controls: theme, direction, density ---------- */

  function bindToggle(id, attr, values, labels) {
    var btn = document.getElementById(id);
    if (!btn) return;
    var i = 0;
    btn.addEventListener("click", function () {
      i = (i + 1) % values.length;
      root.setAttribute(attr, values[i]);
      var pressed = values[i] !== values[0];
      btn.setAttribute("aria-pressed", String(pressed));
      btn.textContent = labels[i];
    });
  }

  bindToggle("btn-theme", "data-theme", ["dark", "light"], ["Light", "Dark"]);
  bindToggle("btn-dir", "dir", ["ltr", "rtl"], ["RTL", "LTR"]);
  bindToggle("btn-density", "data-density", ["comfortable", "compact"], ["Compact", "Comfortable"]);

  /* ---------- terminal run player (UX-1, UX-3, UX-5) ---------- */

  var body = document.getElementById("term-body");
  var playBtn = document.getElementById("btn-play");
  var resetBtn = document.getElementById("btn-reset");
  var dialog = document.getElementById("approval-dialog");
  var pendingResolve = null;
  var timers = [];

  function line(html, cls) {
    var div = document.createElement("div");
    if (cls) div.className = cls;
    div.innerHTML = html;
    body.appendChild(div);
    return div;
  }

  function schedule(fn, ms) {
    timers.push(setTimeout(fn, ms));
  }

  function clearTimers() {
    while (timers.length) clearTimeout(timers.pop());
  }

  function reset() {
    clearTimers();
    pendingResolve = null;
    if (dialog.open) dialog.close();
    body.innerHTML = '<span class="muted">press “Play run” to replay the event stream</span>';
    playBtn.disabled = false;
  }

  function waitForApproval() {
    /* blocks the run until a decision; deny on close = timeout semantics (UX-4) */
    return new Promise(function (resolve) {
      pendingResolve = resolve;
      dialog.showModal();
    });
  }

  ["dlg-yes", "dlg-always", "dlg-no"].forEach(function (id) {
    var btn = document.getElementById(id);
    if (!btn) return;
    btn.addEventListener("click", function () {
      var verdict = id === "dlg-no" ? "deny" : id === "dlg-always" ? "always" : "once";
      dialog.close();
      if (pendingResolve) pendingResolve(verdict);
      pendingResolve = null;
    });
  });

  dialog.addEventListener("close", function () {
    if (pendingResolve) pendingResolve("deny"); /* closed without choice = deny (UX-4) */
    pendingResolve = null;
  });

  var demoBtn = document.getElementById("btn-approve-demo");
  if (demoBtn) demoBtn.addEventListener("click", function () { waitForApproval(); });

  function playRun() {
    reset();
    playBtn.disabled = true;
    var t = 0;
    function at(ms, fn) { schedule(fn, ms); }

    at(t += 300, function () { line('<span class="accent">◆</span> turn 1 <span class="muted">claude-sonnet · anthropic</span>'); });
    at(t += 700, function () { line('<span class="muted">…</span> <span class="muted">streaming: reading the crate manifest first…</span>'); });
    at(t += 900, function () {
      line('<span class="muted">  → persisted as AssistantText (UX-3: provisional until durable)</span>', "muted");
    });
    at(t += 600, function () { line('<span class="accent">▶</span> read_file Cargo.toml <span class="muted">[read-only]</span>'); });
    at(t += 800, function () { line('  <span class="ok">✓</span> 2.1 KB <span class="muted">(exit 0)</span>'); });
    at(t += 600, function () { line('<span class="warn">▲</span> budget: max_cost_usd 60% used <span class="muted">(cap $0.50)</span>', "warn"); });
    at(t += 600, function () { line('<span class="accent">▶</span> apply_patch src/engine.rs <span class="muted">[mutating]</span>'); });
    at(t += 400, function () {
      line('  <span class="muted">? approval required</span> <span class="muted">— decision blocks the run (deny on timeout)</span>');
      waitForApproval().then(function (verdict) {
        if (verdict === "deny") {
          line('  <span class="danger">✗ denied by user</span> <span class="muted">— recorded as event (UX-5: no silent loss)</span>');
          at(t += 600, function () {
            line('<span class="accent">▶</span> read_file src/engine.rs <span class="muted">[read-only, adapt]</span>');
          });
          at(t += 800, function () { line('  <span class="ok">✓</span> 4.8 KB'); });
          finish(0);
        } else {
          var note = verdict === "always" ? "approved always (recorded)" : "approved once (recorded)";
          line('  <span class="ok">✓ ' + note + "</span>");
          line('  --- a/src/engine.rs\n  +++ b/src/engine.rs\n  <span class="ok">+ bounded retry applied</span>');
          line('  <span class="muted">▮ redacted (1)</span> <span class="muted">— api_key, category only (UX-2)</span>');
          finish(0);
        }
      });
    });

    function finish(code) {
      at(t += 700, function () { line('<span class="accent">◆</span> checkpoint 0190a3f2-7'); });
      at(t += 500, function () {
        line('<span class="muted">──────────────────────────────────────────────</span>');
        line('done · <span class="ok">exit ' + code + '</span> · 12.4k in / 1.8k out · est. $0.043 · 8.2s');
        playBtn.disabled = false;
      });
    }
  }

  if (playBtn) playBtn.addEventListener("click", playRun);
  if (resetBtn) resetBtn.addEventListener("click", reset);
  reset();

  /* ---------- export/import preview (PR-REQ-1) ---------- */

  var expPreview = document.getElementById("export-preview");
  var optNosan = document.getElementById("opt-nosan");

  function renderExport() {
    if (!expPreview) return;
    if (optNosan && optNosan.checked) {
      expPreview.innerHTML =
        '$ cavesson sessions export 0190a3f2 --format ndjson &gt; session.ndjson\n' +
        'exported 214 events -> session.ndjson \u00b7 <span class="danger">' +
        "no --sanitize: file may contain provider output verbatim</span>\n" +
        '<span class="muted">review before committing (PR-PRI-8); redaction covers known shapes only (PR-REQ-9)</span>';
    } else {
      expPreview.innerHTML =
        '<span class="muted">sanitized export: the SecretRedactor ran over every event.\n' +
        "Markers report count and category only \u2014 never the value (UX-2).</span>";
    }
  }
  if (optNosan) optNosan.addEventListener("change", renderExport);
  renderExport();

  /* ---------- steering & queueing prototype (PR-REQ-3) ---------- */

  var steerBody = document.getElementById("term-steer");
  var btnStream = document.getElementById("btn-stream");
  var btnEnqueue = document.getElementById("btn-enqueue");
  var btnEsc = document.getElementById("btn-esc");
  var btnSteerReset = document.getElementById("btn-steer-reset");
  var escPresses = 0;
  var streamTimer = null;

  function sline(html, cls) {
    var div = document.createElement("div");
    if (cls) div.className = cls;
    div.innerHTML = html;
    steerBody.appendChild(div);
  }

  function steerReset() {
    if (streamTimer) { clearInterval(streamTimer); streamTimer = null; }
    escPresses = 0;
    if (btnEnqueue) btnEnqueue.disabled = true;
    if (btnEsc) btnEsc.disabled = true;
    steerBody.innerHTML =
      '<span class="muted">press \u201cStart streaming turn\u201d, then try Enter (enqueue) and Esc (interrupt / cancel)</span>';
  }

  if (btnStream) btnStream.addEventListener("click", function () {
    steerReset();
    sline('<span class="accent">\u25c6</span> turn 4 <span class="muted">claude-sonnet \u00b7 anthropic</span>');
    var el = sline("");
    var text = "editing src/engine.rs \u2026";
    var i = 0;
    streamTimer = setInterval(function () {
      i += 2;
      el.innerHTML =
        '<span class="muted">\u2026 ' + text.slice(0, i) + '</span><span class="caret"></span>' +
        ' <span class="muted">(provisional until persisted, UX-3)</span>';
      if (i >= text.length) { clearInterval(streamTimer); streamTimer = null; }
    }, 60);
    sline('<span class="muted">run streaming \u2014 Enter enqueues; first Esc interrupts, second cancels</span>');
    if (btnEnqueue) btnEnqueue.disabled = false;
    if (btnEsc) btnEsc.disabled = false;
  });

  if (btnEnqueue) btnEnqueue.addEventListener("click", function () {
    if (btnEnqueue.disabled) return;
    sline('<span class="warn">\u25b2 queued</span> \u201calso run cargo test after this\u201d ' +
      '<span class="muted">\u2014 delivered after the current turn (recorded as event)</span>', "warn");
  });

  if (btnEsc) btnEsc.addEventListener("click", function () {
    if (btnEsc.disabled) return;
    escPresses += 1;
    if (escPresses === 1) {
      sline('<span class="warn">? interrupt requested</span> \u2014 will stop after the current tool call ' +
        '<span class="muted">(second Esc cancels outright)</span>', "warn");
    } else {
      sline('<span class="danger">\u2717 cancelled</span> \u2014 exit 3; completed work listed from the ' +
        'idempotency journal <span class="muted">(UX-5: no silent loss)</span>', "danger");
    }
  });

  if (btnSteerReset) btnSteerReset.addEventListener("click", steerReset);
  steerReset();
})();
