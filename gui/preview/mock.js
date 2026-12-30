// Fake Tauri backend for previewing/testing gui/ui in a plain browser.
(function () {
  const q = new URLSearchParams(location.search);
  const state = q.get("state");
  const listeners = [];
  const emit = (p) => listeners.forEach((f) => f({ payload: p }));
  const info = (o) => Object.assign({
    session_id: "ses_demo1234", mode: "safe", provider: "mock", model: "mock-1",
    repo_root: "/home/me/projects/demo", busy: false, turns: 0, max_turns: 8,
    input_tokens: 0, output_tokens: 0, cost_usd: 0 }, o || {});
  const sessions = [
    { session_id: "ses_demo1234", prompt: "review this code under 1.5 minutes", turn: 3, updated_at: "2026-12-30T11:55:00" },
    { session_id: "ses_9ccca77f4319", prompt: "fix the failing tests in tools.rs", turn: 6, updated_at: "2026-12-29T09:00:00" },
  ];
  const commands = [["/help","show commands"],["/session","show the active session"],["/sessions","list stored sessions"],
    ["/resume ","switch to another chat session"],["/new","start a new chat session"],["/mode ","show or change approval mode"],
    ["/model ","show or change the model"],["/cost","token usage and cost"],["/exit","close the session and quit"]];
  const answer = "# Review summary\nI looked at **three files** and found `2` issues:\n\n- **High** — allowlist bypass in `command_allowed`\n- **Medium** — `killpg` race after `waitpid`\n\n```rust\nlet cmd = shlex::split(input)?;\n```\n\n1. fix the allowlist\n2. add a test\n\n> Static analysis only — tests were not run.";
  let history = [];
  let busy = false;

  function play() {
    emit({ type: "episode_started", prompt: "review" });
    emit({ type: "turn", turn: 1, max_turns: 8 });
    emit({ type: "tool_started", name: "read_file", summary: "src/security.rs" });
    emit({ type: "tool_finished", name: "read_file", ok: true, ms: 4, detail: "" });
    emit({ type: "tool_started", name: "read_file", summary: "../../etc/passwd" });
    emit({ type: "tool_finished", name: "read_file", ok: false, ms: 0, detail: "security violation [PATH_OUTSIDE_WORKSPACE]: path '../../etc/passwd' escapes repo_root" });
    emit({ type: "tool_started", name: "run_command", summary: "cargo test --quiet" });
    emit({ type: "turn", turn: 2, max_turns: 8 });
    answer.match(/[\s\S]{1,23}/g).forEach((c) => emit({ type: "delta", text: c }));
    emit({ type: "end_text" });
  }

  window.__TAURI__ = {
    event: { listen: (name, cb) => { listeners.push(cb); return Promise.resolve(() => {}); } },
    core: { invoke: (cmd, args) => {
      if (cmd === "boot") {
        const first = !window.__booted; window.__booted = true;
        const b = { info: info({ busy: state === "chat" ? true : false, turns: 2, input_tokens: 412, output_tokens: 96 }),
          history, sessions, commands };
        if (first && state) Promise.resolve().then(() => Promise.resolve()).then(() => Promise.resolve()).then(() => {
          if (state === "chat" || state === "approval") {
            history = []; emit({ type: "log", message: "session ses_demo1234 · kind=chat · status=awaiting_input" });
            document.getElementById("empty").hidden = true;
            // user message is added by the UI on submit; emulate it here
            const u = document.createElement("div"); u.className = "msg user"; u.textContent = "review this code under 1.5 minutes";
            document.getElementById("messages").appendChild(u);
            play();
            if (state === "chat") {
              emit({ type: "episode_finished", status: "completed", exit_code: 0, turns: 2, final_answer: answer, usage: {} });
              emit({ type: "session", info: info({ turns: 2, input_tokens: 412, output_tokens: 96, cost_usd: 0.0012 }) });
            } else {
              emit({ type: "approval", id: 1, tool: "run_command", mode: "safe", ambiguous: true, summary: "run_command: `cargo test --quiet && git status`" });
            }
          } else if (state === "error") {
            emit({ type: "failed", code: 4, message: "budget exceeded: max_turns reached (8)" });
          } else if (state === "menu") {
            const i = document.getElementById("input"); i.value = "/se"; i.dispatchEvent(new Event("input"));
          }
        });
        return Promise.resolve(b);
      }
      if (cmd === "submit") {
        if (args.text.startsWith("/")) { emit({ type: "log", message: "mock: ran command " + args.text }); return Promise.resolve(); }
        busy = true; emit({ type: "session", info: info({ busy: true }) });
        setTimeout(() => { play(); emit({ type: "approval", id: 7, tool: "run_command", mode: "safe", ambiguous: false, summary: "run_command: `cargo test --quiet`" }); }, 150);
        return Promise.resolve();
      }
      if (cmd === "approve") {
        setTimeout(() => { emit({ type: "tool_finished", name: "run_command", ok: true, ms: 812, detail: "" });
          emit({ type: "episode_finished", status: "completed", exit_code: 0, turns: 2, final_answer: null, usage: {} });
          emit({ type: "session", info: info({ turns: 2, input_tokens: 412, output_tokens: 96 }) }); }, 150);
        return Promise.resolve(true);
      }
      if (cmd === "cancel") { emit({ type: "cancelled" }); emit({ type: "episode_finished", status: "cancelled", exit_code: 3, turns: 1, final_answer: null, usage: {} }); return Promise.resolve(); }
      return Promise.resolve();
    } },
  };
  window.addEventListener("error", (e) => { document.title = "JSERR: " + e.message + " @" + e.lineno; });
})();
