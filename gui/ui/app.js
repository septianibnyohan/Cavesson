/* Cavesson GUI — renders the engine's event stream and sends user actions.
 *
 * Backend contract (see src/engine.rs and gui/src/main.rs):
 *   invoke("boot")                    -> { info, history, sessions, commands }
 *   invoke("submit", { text })        -> prompt or "/command"
 *   invoke("cancel")                  -> stop the running turn
 *   invoke("approve", { id, choice }) -> choice: approve | always | deny
 *   listen("cavesson-event", ev)      -> ev.payload is a UiEvent {type, ...}
 */
(function () {
  "use strict";

  const tauri = window.__TAURI__;
  const invoke = tauri.core.invoke;
  const listen = tauri.event.listen;

  const $ = (id) => document.getElementById(id);
  const el = {
    messages: $("messages"), chat: $("chat"), empty: $("empty"), jump: $("jump"),
    input: $("input"), composer: $("composer"), send: $("send"), stop: $("stop"),
    menu: $("slash-menu"), sessions: $("sessions"), newSession: $("new-session"),
    sessionId: $("session-id"), copy: $("copy-session"), mode: $("badge-mode"),
    model: $("badge-model"), usage: $("usage"), busyLabel: $("busy-label"),
    busyText: $("busy-text"), repo: $("repo-name"),
    approval: $("approval"), apTool: $("approval-tool"), apMode: $("approval-mode"),
    apSummary: $("approval-summary"), apWarn: $("approval-warn"),
    fatal: $("fatal"), fatalText: $("fatal-text"),
  };

  const state = {
    info: null,
    busy: false,
    commands: [],
    streamEl: null, streamText: "", streamedThisEpisode: false,
    tools: [],            // running tool elements, oldest first
    approvalId: null,
    sent: [], sentIdx: -1, draft: "",
    menuItems: [], menuSel: 0,
    stick: true,
    turn: null,
  };

  // ------------------------------------------------------------------ helpers
  function esc(s) {
    return String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  }
  function node(tag, cls, text) {
    const n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined) n.textContent = text;
    return n;
  }
  function fmtUsage(i) {
    return `${i.turns} turn(s) · ${i.input_tokens} in / ${i.output_tokens} out tokens · $${Number(i.cost_usd).toFixed(4)}`;
  }

  // ----------------------------------------------------------------- markdown
  // Small, safe renderer: everything is escaped first; only known constructs
  // produce tags. Links are shown but never navigated.
  function inline(text) {
    let s = esc(text);
    const codes = [];
    s = s.replace(/`([^`\n]+)`/g, (_, c) => { codes.push(c); return `\u0000${codes.length - 1}\u0000`; });
    s = s.replace(/\*\*([^*\n]+)\*\*/g, "<strong>$1</strong>");
    s = s.replace(/(^|[\s(])\*([^*\n]+)\*(?=[\s).,;:!?]|$)/g, "$1<em>$2</em>");
    s = s.replace(/\[([^\]\n]+)\]\(([^)\s]+)\)/g, '<span class="link" title="$2">$1</span>');
    return s.replace(/\u0000(\d+)\u0000/g, (_, i) => `<code>${codes[Number(i)]}</code>`);
  }

  function markdown(src) {
    const lines = String(src).replace(/\r\n?/g, "\n").split("\n");
    const out = [];
    let i = 0;
    let list = null; // "ul" | "ol"
    const closeList = () => { if (list) { out.push(`</${list}>`); list = null; } };
    while (i < lines.length) {
      const line = lines[i];
      const fence = line.match(/^\s*```\s*([\w+#.-]*)\s*$/);
      if (fence) {
        closeList();
        const code = [];
        i++;
        while (i < lines.length && !/^\s*```\s*$/.test(lines[i])) code.push(lines[i++]);
        i++; // closing fence (or end of a still-streaming block)
        const lang = fence[1] ? `<span class="lang">${esc(fence[1])}</span>` : "";
        out.push(`<pre>${lang}<code>${esc(code.join("\n"))}</code></pre>`);
        continue;
      }
      let m;
      if ((m = line.match(/^(#{1,3})\s+(.*)$/))) {
        closeList();
        out.push(`<h${m[1].length}>${inline(m[2])}</h${m[1].length}>`);
      } else if ((m = line.match(/^\s*[-*•]\s+(.*)$/))) {
        if (list !== "ul") { closeList(); out.push("<ul>"); list = "ul"; }
        out.push(`<li>${inline(m[1])}</li>`);
      } else if ((m = line.match(/^\s*\d+[.)]\s+(.*)$/))) {
        if (list !== "ol") { closeList(); out.push("<ol>"); list = "ol"; }
        out.push(`<li>${inline(m[1])}</li>`);
      } else if ((m = line.match(/^>\s?(.*)$/))) {
        closeList();
        out.push(`<blockquote>${inline(m[1])}</blockquote>`);
      } else if (line.trim() === "") {
        closeList();
      } else {
        closeList();
        // consecutive text lines form one paragraph
        const para = [line];
        while (i + 1 < lines.length && lines[i + 1].trim() !== "" &&
               !/^(\s*```|#{1,3}\s|\s*[-*•]\s|\s*\d+[.)]\s|>)/.test(lines[i + 1])) para.push(lines[++i]);
        out.push(`<p>${para.map(inline).join("<br>")}</p>`);
      }
      i++;
    }
    closeList();
    return out.join("");
  }

  // ------------------------------------------------------------------- render
  function nearBottom() {
    const c = el.chat;
    return c.scrollHeight - c.scrollTop - c.clientHeight < 60;
  }
  function scrollDown(force) {
    if (force || state.stick) {
      el.chat.scrollTop = el.chat.scrollHeight;
      el.jump.hidden = true;
    } else {
      el.jump.hidden = false;
    }
  }
  function add(n) {
    el.empty.hidden = true;
    state.stick = state.stick || nearBottom();
    el.messages.appendChild(n);
    scrollDown(false);
    return n;
  }
  const addUser = (t) => add(node("div", "msg user", t));
  const addNotice = (t) => add(node("div", "msg notice", t));
  const addError = (t) => add(node("div", "msg error", t));
  const addDivider = (t) => add(node("div", "msg divider", t));

  function addAssistant(text) {
    const n = node("div", "msg assistant");
    n.innerHTML = markdown(text);
    return add(n);
  }

  function addTool(name, summary, status, detail) {
    const n = node("div", "msg tool");
    const ico = node("span", "ico");
    const body = node("div", "body");
    const head = node("div", "head");
    head.appendChild(node("span", "name", name));
    head.appendChild(node("span", "sum", summary || ""));
    const res = node("div", "res");
    body.append(head, res);
    n.append(ico, body);
    setToolStatus(n, status, detail);
    return add(n);
  }
  function setToolStatus(n, status, detail) {
    const ico = n.querySelector(".ico");
    const res = n.querySelector(".res");
    n.classList.remove("ok", "fail");
    ico.textContent = "";
    res.textContent = "";
    if (status === "running") {
      ico.appendChild(node("i", "spinner"));
      res.textContent = "running…";
    } else if (status === "ok") {
      n.classList.add("ok");
      ico.textContent = "✓";
      res.textContent = detail || "";
    } else if (status === "fail") {
      n.classList.add("fail");
      ico.textContent = "✗";
      res.textContent = (detail || "failed") + " — the agent will retry";
    } else {
      ico.textContent = "▸";
      res.remove();
    }
  }

  // Streaming assistant text: re-render the whole block on each frame.
  let renderQueued = false;
  function appendDelta(text) {
    state.streamedThisEpisode = true;
    if (!state.streamEl) {
      state.streamText = "";
      state.streamEl = addAssistant("");
    }
    state.streamText += text;
    if (!renderQueued) {
      renderQueued = true;
      requestAnimationFrame(() => {
        renderQueued = false;
        if (state.streamEl) {
          state.stick = state.stick || nearBottom();
          state.streamEl.innerHTML = markdown(state.streamText);
          scrollDown(false);
        }
      });
    }
  }
  function endStream() {
    if (state.streamEl) state.streamEl.innerHTML = markdown(state.streamText);
    state.streamEl = null;
    state.streamText = "";
  }

  // --------------------------------------------------------------- top / side
  function setBusy(b) {
    state.busy = b;
    el.stop.hidden = !b;
    el.send.hidden = b;
    el.input.disabled = false;
    el.busyLabel.hidden = !b;
    el.newSession.disabled = b;
    el.sessions.classList.toggle("locked", b);
    if (!b) state.turn = null;
    updateBusyText();
  }
  function updateBusyText() {
    el.busyText.textContent = state.turn ? `working · turn ${state.turn[0]}/${state.turn[1]}` : "working";
  }

  function applyInfo(info) {
    state.info = info;
    el.sessionId.textContent = info.session_id;
    el.mode.textContent = info.mode;
    el.mode.className = "badge " + info.mode;
    el.model.textContent = `${info.provider}:${info.model}`;
    el.usage.textContent = fmtUsage(info);
    el.repo.textContent = info.repo_root;
    el.repo.title = info.repo_root;
    document.title = `Cavesson — ${info.repo_root.split("/").filter(Boolean).pop() || ""}`;
    setBusy(info.busy);
  }

  function renderSessions(list) {
    el.sessions.textContent = "";
    if (!list.length) {
      el.sessions.appendChild(node("li", "none", "No sessions yet"));
      return;
    }
    for (const s of list) {
      const li = node("li");
      if (state.info && s.session_id === state.info.session_id) li.classList.add("active");
      li.dataset.id = s.session_id;
      li.tabIndex = 0;
      li.setAttribute("role", "button");
      li.appendChild(node("div", "s-title", (s.prompt || "").replace(/\s+/g, " ").trim() || "(empty session)"));
      const meta = node("div", "s-meta");
      meta.appendChild(node("span", "", s.session_id.replace(/^ses_/, "")));
      meta.appendChild(node("span", "", `${s.turn} turn(s)`));
      meta.appendChild(node("span", "", (s.updated_at || "").slice(0, 10)));
      li.appendChild(meta);
      el.sessions.appendChild(li);
    }
  }

  function loadHistory(history) {
    el.messages.textContent = "";
    state.streamEl = null;
    state.tools = [];
    el.empty.hidden = history.length > 0;
    for (const h of history) {
      if (h.role === "user") addUser(h.text);
      else if (h.role === "assistant") addAssistant(h.text);
      else if (h.role === "tool_call") {
        const [name, ...rest] = h.text.split("  ");
        addTool(name, rest.join("  "), "done");
      } else addNotice(h.text);
    }
    state.stick = true;
    scrollDown(true);
  }

  async function reload() {
    try {
      const b = await invoke("boot");
      state.commands = b.commands.map(([cmd, desc]) => ({ cmd, desc }));
      applyInfo(b.info);
      renderSessions(b.sessions);
      loadHistory(b.history);
    } catch (e) {
      showFatal(e);
    }
  }
  async function refreshSessions() {
    try { renderSessions((await invoke("boot")).sessions); } catch (_) { /* ignore */ }
  }

  function showFatal(e) {
    el.fatalText.textContent = String(e);
    el.fatal.hidden = false;
  }

  // ------------------------------------------------------------------- events
  function onEvent(ev) {
    switch (ev.type) {
      case "log": endStream(); addNotice(ev.message); break;
      case "delta": appendDelta(ev.text); break;
      case "end_text": endStream(); break;
      case "turn": state.turn = [ev.turn, ev.max_turns]; updateBusyText(); break;
      case "tool_started": {
        endStream();
        const n = addTool(ev.name, ev.summary, "running");
        n.dataset.tool = ev.name;
        state.tools.push(n);
        break;
      }
      case "tool_finished": {
        const idx = state.tools.findIndex((n) => n.dataset.tool === ev.name);
        if (idx >= 0) {
          const [n] = state.tools.splice(idx, 1);
          setToolStatus(n, ev.ok ? "ok" : "fail", ev.ok ? `${ev.ms} ms` : ev.detail);
        }
        break;
      }
      case "failed": endStream(); addError(`Stopped (exit ${ev.code}): ${ev.message}`); break;
      case "cancelled": endStream(); addNotice("■ Turn cancelled"); break;
      case "episode_started": state.streamedThisEpisode = false; state.tools = []; setBusy(true); break;
      case "episode_finished":
        endStream();
        if (ev.final_answer && !state.streamedThisEpisode && ev.final_answer.trim()) addAssistant(ev.final_answer);
        if (ev.status === "completed") addDivider(`done · ${ev.turns} turn(s)`);
        state.tools.forEach((n) => setToolStatus(n, "done"));
        state.tools = [];
        setBusy(false);
        refreshSessions();
        break;
      case "approval": showApproval(ev); break;
      case "session": {
        const changed = !state.info || state.info.session_id !== ev.info.session_id;
        applyInfo(ev.info);
        if (changed && state.info) reload();
        break;
      }
      case "exit_requested": invoke("quit"); break;
      default: break; // metrics etc.
    }
  }

  // ----------------------------------------------------------------- approval
  function showApproval(ev) {
    state.approvalId = ev.id;
    el.apTool.textContent = ev.tool;
    el.apMode.textContent = `mode: ${ev.mode}`;
    el.apSummary.textContent = ev.summary;
    el.apWarn.hidden = !ev.ambiguous;
    el.approval.hidden = false;
    $("ap-approve").focus();
  }
  async function answer(choice) {
    if (state.approvalId == null) return;
    const id = state.approvalId;
    state.approvalId = null;
    el.approval.hidden = true;
    addNotice(`${{ approve: "approved", always: "always allowed", deny: "denied" }[choice]} · ${el.apTool.textContent}`);
    try { await invoke("approve", { id, choice }); } catch (e) { addError(String(e)); }
    el.input.focus();
  }

  // -------------------------------------------------------------- slash menu
  function updateMenu() {
    const v = el.input.value;
    if (!v.startsWith("/") || /[\s]/.test(v)) { hideMenu(); return; }
    state.menuItems = state.commands.filter((c) => c.cmd.startsWith(v));
    if (!state.menuItems.length || (state.menuItems.length === 1 && state.menuItems[0].cmd === v)) { hideMenu(); return; }
    state.menuSel = Math.min(state.menuSel, state.menuItems.length - 1);
    el.menu.textContent = "";
    state.menuItems.forEach((c, i) => {
      const it = node("div", "item" + (i === state.menuSel ? " sel" : ""));
      it.setAttribute("role", "option");
      it.append(node("span", "cmd", c.cmd.trim()), node("span", "desc", c.desc));
      it.addEventListener("mousedown", (e) => { e.preventDefault(); pickMenu(i); });
      el.menu.appendChild(it);
    });
    el.menu.hidden = false;
  }
  function hideMenu() { el.menu.hidden = true; state.menuItems = []; state.menuSel = 0; }
  function pickMenu(i) {
    const c = state.menuItems[i];
    if (!c) return;
    el.input.value = c.cmd;
    hideMenu();
    el.input.focus();
    autosize();
  }

  // ------------------------------------------------------------------ actions
  function autosize() {
    el.input.style.height = "auto";
    el.input.style.height = Math.min(el.input.scrollHeight, 220) + "px";
  }
  async function submit(text) {
    text = text.trim();
    if (!text) return;
    if (state.busy) { addNotice("The agent is busy — press Esc to stop it first."); return; }
    if (state.sent[state.sent.length - 1] !== text) state.sent.push(text);
    state.sentIdx = -1;
    addUser(text);
    state.stick = true;
    scrollDown(true);
    try { await invoke("submit", { text }); } catch (e) { addError(String(e)); }
  }

  el.composer.addEventListener("submit", (e) => {
    e.preventDefault();
    const t = el.input.value;
    el.input.value = "";
    hideMenu();
    autosize();
    submit(t);
  });
  el.input.addEventListener("input", () => { state.menuSel = 0; updateMenu(); autosize(); });
  el.input.addEventListener("keydown", (e) => {
    if (e.isComposing) return;
    const menuOpen = !el.menu.hidden;
    if (menuOpen) {
      if (e.key === "ArrowDown") { e.preventDefault(); state.menuSel = (state.menuSel + 1) % state.menuItems.length; updateMenu(); return; }
      if (e.key === "ArrowUp") { e.preventDefault(); state.menuSel = (state.menuSel - 1 + state.menuItems.length) % state.menuItems.length; updateMenu(); return; }
      if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey && state.menuItems[state.menuSel].cmd !== el.input.value)) {
        e.preventDefault(); pickMenu(state.menuSel); return;
      }
      if (e.key === "Escape") { e.preventDefault(); hideMenu(); return; }
    }
    if (e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      el.composer.requestSubmit();
    } else if (e.key === "ArrowUp" && el.input.selectionStart === 0 && el.input.selectionEnd === 0 && state.sent.length) {
      e.preventDefault();
      if (state.sentIdx === -1) { state.draft = el.input.value; state.sentIdx = state.sent.length - 1; }
      else state.sentIdx = Math.max(0, state.sentIdx - 1);
      el.input.value = state.sent[state.sentIdx];
      autosize();
    } else if (e.key === "ArrowDown" && state.sentIdx !== -1 && el.input.selectionStart === el.input.value.length) {
      e.preventDefault();
      state.sentIdx++;
      if (state.sentIdx >= state.sent.length) { state.sentIdx = -1; el.input.value = state.draft; }
      else el.input.value = state.sent[state.sentIdx];
      autosize();
    }
  });

  el.stop.addEventListener("click", () => invoke("cancel"));
  el.newSession.addEventListener("click", () => submit("/new"));
  el.copy.addEventListener("click", async () => {
    try { await navigator.clipboard.writeText(el.sessionId.textContent); el.copy.textContent = "✓"; }
    catch (_) { el.copy.textContent = "!"; }
    setTimeout(() => (el.copy.textContent = "⧉"), 1200);
  });
  function sessionClick(e) {
    const li = e.target.closest("li[data-id]");
    if (!li || state.busy || (state.info && li.dataset.id === state.info.session_id)) return;
    submit(`/resume ${li.dataset.id}`);
  }
  el.sessions.addEventListener("click", sessionClick);
  el.sessions.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); sessionClick(e); } });

  el.chat.addEventListener("scroll", () => { state.stick = nearBottom(); if (state.stick) el.jump.hidden = true; });
  el.jump.addEventListener("click", () => { state.stick = true; scrollDown(true); });

  $("ap-approve").addEventListener("click", () => answer("approve"));
  $("ap-always").addEventListener("click", () => answer("always"));
  $("ap-deny").addEventListener("click", () => answer("deny"));

  document.addEventListener("keydown", (e) => {
    if (!el.approval.hidden) {
      const k = e.key.toLowerCase();
      if (k === "y") { e.preventDefault(); answer("approve"); }
      else if (k === "a") { e.preventDefault(); answer("always"); }
      else if (k === "n" || e.key === "Escape") { e.preventDefault(); answer("deny"); }
      return;
    }
    if (e.key === "Escape" && state.busy && el.menu.hidden) { e.preventDefault(); invoke("cancel"); }
  });

  // -------------------------------------------------------------------- start
  window.addEventListener("error", (e) => { try { addError("UI error: " + e.message); } catch (_) { /* ignore */ } });
  listen("cavesson-event", (e) => onEvent(e.payload)).then(reload);
  el.input.focus();
})();
