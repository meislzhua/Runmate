/* 日志窗口逻辑：回放环形缓冲 + 实时追加 + 自动滚动（03 §4） */
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const current = window.__TAURI__.window.getCurrentWindow();

const $ = (sel) => document.querySelector(sel);
const view = $("#log-view");

// label 形如 log-{run_id}
const runId = current.label.startsWith("log-") ? current.label.slice(4) : null;

const STATUS_TEXT = { running: "运行中", exited: "已退出", failed: "失败", stopped: "已停止" };

function nearBottom() {
  return view.scrollHeight - view.scrollTop - view.clientHeight < 40;
}

function appendLine(line) {
  const stick = nearBottom();
  view.append(line, "\n");
  if (stick) view.scrollTop = view.scrollHeight;
}

function setStatus(status, exitCode, error) {
  const parts = [STATUS_TEXT[status] ?? status];
  if (exitCode != null) parts.push(`退出码 ${exitCode}`);
  if (error) parts.push(error);
  const el = $("#log-status");
  el.textContent = parts.join(" · ");
  el.className = "status " + (["running", "failed", "stopped"].includes(status) ? status : "");
  const running = status === "running";
  $("#btn-stop").disabled = !running;
  $("#btn-restart").disabled = !running;
}

async function load() {
  if (!runId) {
    $("#log-status").textContent = "无效的运行标识";
    return;
  }
  const snap = await invoke("run_log_snapshot", { runId });
  view.textContent = "";
  for (const line of snap.lines) appendLine(line);
  setStatus(snap.status, snap.exitCode, snap.error);
  view.scrollTop = view.scrollHeight;
}

listen("run:log", (event) => {
  if (event.payload.runId === runId) appendLine(event.payload.line);
});

listen("run:status", (event) => {
  const p = event.payload;
  if (p.runId === runId) setStatus(p.status, p.exitCode ?? null, null);
});

$("#btn-stop").addEventListener("click", () => invoke("run_stop", { runId }));
$("#btn-restart").addEventListener("click", () => invoke("run_restart", { runId }));
$("#btn-clear").addEventListener("click", () => (view.textContent = ""));
$("#btn-close").addEventListener("click", () => current.close());

load();
