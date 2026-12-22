/* Runmate 主窗口逻辑（命令 / 运行记录 / 设置） */
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (sel) => document.querySelector(sel);
const $$ = (sel) => document.querySelectorAll(sel);

let commands = [];
let editingId = null;

// ---------- 工具 ----------

function toast(msg, isError = false) {
  const el = $("#toast");
  el.textContent = msg;
  el.classList.toggle("error", isError);
  el.hidden = false;
  clearTimeout(el._timer);
  el._timer = setTimeout(() => (el.hidden = true), isError ? 4000 : 2200);
}

async function call(name, args) {
  try {
    return await invoke(name, args);
  } catch (e) {
    const msg = typeof e === "string" ? e : e?.message ?? JSON.stringify(e);
    toast(msg, true);
    throw e;
  }
}

function fmtTime(unix) {
  if (!unix) return "-";
  return new Date(unix * 1000).toLocaleString("zh-CN", { hour12: false });
}

const STATUS_TEXT = { running: "运行中", exited: "已退出", failed: "失败", stopped: "已停止" };

function badge(status) {
  return `<span class="badge ${status}">${STATUS_TEXT[status] ?? status}</span>`;
}

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

// 应用内确认框（macOS WKWebView 不支持 window.confirm，调用即返回 false）
function confirmDialog(message) {
  return new Promise((resolve) => {
    const dlg = $("#confirm-dialog");
    $("#confirm-message").textContent = message;
    const done = (ok) => {
      dlg.close();
      $("#confirm-ok").removeEventListener("click", onOk);
      $("#confirm-cancel").removeEventListener("click", onCancel);
      dlg.removeEventListener("close", onCancel);
      dlg.removeEventListener("click", onBackdrop);
      resolve(ok);
    };
    const onOk = () => done(true);
    const onCancel = () => done(false);
    const onBackdrop = (e) => e.target === dlg && done(false);
    $("#confirm-ok").addEventListener("click", onOk);
    $("#confirm-cancel").addEventListener("click", onCancel);
    dlg.addEventListener("close", onCancel);
    dlg.addEventListener("click", onBackdrop);
    dlg.showModal();
  });
}

// ---------- 页签 ----------

$("#tabs").addEventListener("click", (e) => {
  const tab = e.target.closest(".tab");
  if (!tab) return;
  $$(".tab").forEach((t) => t.classList.toggle("active", t === tab));
  $$(".page").forEach((p) => p.classList.toggle("active", p.id === `page-${tab.dataset.page}`));
  if (tab.dataset.page === "runs") loadRuns();
  if (tab.dataset.page === "settings") loadSettings();
});

// ---------- 命令 ----------

async function loadCommands() {
  commands = await call("command_list");
  renderCommands();
}

function renderCommands() {
  const kw = $("#cmd-search").value.trim().toLowerCase();
  const list = commands.filter(
    (c) => !kw || c.name.toLowerCase().includes(kw) || c.command.toLowerCase().includes(kw)
  );
  const root = $("#cmd-list");
  if (!list.length) {
    root.innerHTML = `<div class="empty">
      <span class="empty-icon">&gt;_</span>
      <span>${kw ? "没有匹配的命令，换个关键词试试" : "还没有命令"}</span>
      ${kw ? "" : `<button class="btn primary" id="empty-new">新建命令</button>`}
    </div>`;
    return;
  }
  root.innerHTML = list
    .map((c, i) => {
      const running = !!c.runningRunId;
      const envCount = c.env ? Object.keys(c.env).length : 0;
      // 搜索过滤时隐藏排序按钮（顺序只针对完整列表有意义）
      const reorder = kw
        ? ""
        : `<button class="btn small icon" data-act="up" ${i === 0 ? "disabled" : ""} title="上移（影响托盘显示顺序）">↑</button>
           <button class="btn small icon" data-act="down" ${i === list.length - 1 ? "disabled" : ""} title="下移（影响托盘显示顺序）">↓</button>`;
      return `
      <div class="cmd-card${running ? " running" : ""}" data-id="${c.id}">
        <div class="cmd-main">
          <div class="cmd-name">${escapeHtml(c.name)} ${running ? badge("running") : badge("idle")}</div>
          <div class="cmd-line" title="${escapeHtml(c.command)}">${escapeHtml(c.command)}</div>
          <div class="cmd-meta">
            ${c.workdir ? `目录 ${escapeHtml(c.workdir)}` : "默认目录"}
            ${envCount ? ` · ${envCount} 个环境变量` : ""}
            ${c.autoRestart ? " · 自动重启" : ""}
            ${c.autoStart ? " · 随应用启动" : ""}
            ${c.remark ? ` · ${escapeHtml(c.remark)}` : ""}
          </div>
        </div>
        <div class="cmd-actions">
          ${reorder}
          ${running
            ? `<button class="btn small" data-act="stop">退出</button>`
            : `<button class="btn small primary" data-act="start">启动</button>`}
          <button class="btn small" data-act="edit" ${running ? "disabled" : ""}>编辑</button>
          <button class="btn small danger" data-act="delete" ${running ? "disabled" : ""}>删除</button>
        </div>
      </div>`;
    })
    .join("");
}

$("#cmd-search").addEventListener("input", renderCommands);
$("#btn-new").addEventListener("click", () => openDialog(null));

// 上移 / 下移：调整完整列表顺序并落库（影响托盘「命令」菜单显示顺序）
function moveCommand(id, dir) {
  const idx = commands.findIndex((c) => c.id === id);
  const to = idx + dir;
  if (idx < 0 || to < 0 || to >= commands.length) return;
  const [c] = commands.splice(idx, 1);
  commands.splice(to, 0, c);
  call("command_reorder", { ids: commands.map((x) => x.id) }).catch(() => loadCommands());
  renderCommands();
}

$("#cmd-list").addEventListener("click", async (e) => {
  if (e.target.closest("#empty-new")) {
    openDialog(null);
    return;
  }
  const btn = e.target.closest("button[data-act]");
  if (!btn) return;
  const card = btn.closest(".cmd-card");
  const id = Number(card.dataset.id);
  const cmd = commands.find((c) => c.id === id);
  const act = btn.dataset.act;
  if (act === "up" || act === "down") {
    moveCommand(id, act === "up" ? -1 : 1);
  } else if (act === "start") {
    await call("run_start", { commandId: id });
    toast(`已启动「${cmd.name}」，托盘图标已创建`);
    await loadCommands();
  } else if (act === "stop") {
    await call("run_stop", { runId: cmd.runningRunId });
    toast(`正在停止「${cmd.name}」…`);
  } else if (act === "edit") {
    openDialog(cmd);
  } else if (act === "delete") {
    if (await confirmDialog(`确定删除命令「${cmd.name}」？运行记录将保留。`)) {
      await call("command_delete", { id });
      toast("已删除");
      await loadCommands();
      loadRuns();
    }
  }
});

// ---------- 新建 / 编辑 ----------

function envToText(env) {
  return env ? Object.entries(env).map(([k, v]) => `${k}=${v}`).join("\n") : "";
}

function openDialog(cmd) {
  editingId = cmd ? cmd.id : null;
  $("#dialog-title").textContent = cmd ? "编辑命令" : "新建命令";
  $("#f-name").classList.remove("invalid");
  $("#f-command").classList.remove("invalid");
  $("#f-name").value = cmd?.name ?? "";
  $("#f-command").value = cmd?.command ?? "";
  $("#f-workdir").value = cmd?.workdir ?? "";
  $("#f-env").value = envToText(cmd?.env);
  $("#f-inherit-env").checked = cmd ? cmd.inheritEnv !== false : true;
  $("#f-auto-restart").checked = !!cmd?.autoRestart;
  $("#f-auto-start").checked = !!cmd?.autoStart;
  $("#f-remark").value = cmd?.remark ?? "";
  $("#cmd-dialog").showModal();
}

$("#btn-cancel").addEventListener("click", () => $("#cmd-dialog").close());

// 点击遮罩关闭弹窗
$("#cmd-dialog").addEventListener("click", (e) => {
  if (e.target === e.currentTarget) $("#cmd-dialog").close();
});

// ⌘K / Ctrl+K 或 "/" 聚焦搜索框
window.addEventListener("keydown", (e) => {
  const typing = /^(INPUT|TEXTAREA)$/.test(document.activeElement?.tagName ?? "");
  if ((e.key === "k" && (e.metaKey || e.ctrlKey)) || (e.key === "/" && !typing)) {
    e.preventDefault();
    $$(".tab").forEach((t) => t.classList.toggle("active", t.dataset.page === "commands"));
    $$(".page").forEach((p) => p.classList.toggle("active", p.id === "page-commands"));
    $("#cmd-search").focus();
    $("#cmd-search").select();
  }
});

$("#btn-save").addEventListener("click", async () => {
  // 必填校验：名称与启动命令
  const nameEl = $("#f-name");
  const cmdEl = $("#f-command");
  nameEl.classList.toggle("invalid", !nameEl.value.trim());
  cmdEl.classList.toggle("invalid", !cmdEl.value.trim());
  if (!nameEl.value.trim() || !cmdEl.value.trim()) {
    toast("请填写名称和启动命令", true);
    (nameEl.value.trim() ? cmdEl : nameEl).focus();
    return;
  }
  const env = {};
  for (const line of $("#f-env").value.split("\n")) {
    const t = line.trim();
    if (!t) continue;
    const i = t.indexOf("=");
    if (i <= 0) {
      toast(`环境变量格式错误：${t}（应为 KEY=VALUE）`, true);
      return;
    }
    env[t.slice(0, i).trim()] = t.slice(i + 1);
  }
  const input = {
    name: $("#f-name").value,
    command: $("#f-command").value,
    workdir: $("#f-workdir").value.trim() || null,
    env: Object.keys(env).length ? env : null,
    inheritEnv: $("#f-inherit-env").checked,
    autoRestart: $("#f-auto-restart").checked,
    autoStart: $("#f-auto-start").checked,
    remark: $("#f-remark").value.trim() || null,
  };
  if (editingId == null) {
    await call("command_create", { input });
    toast("已创建");
  } else {
    await call("command_update", { id: editingId, input });
    toast("已保存");
  }
  $("#cmd-dialog").close();
  await loadCommands();
});

// ---------- 运行记录 ----------

async function loadRuns() {
  const activeOnly = $("#runs-active-only").checked;
  const runs = await call("run_list", { activeOnly, limit: 200 });
  const tbody = $("#runs-table tbody");
  if (!runs.length) {
    tbody.innerHTML = `<tr><td colspan="8" class="empty">暂无运行记录</td></tr>`;
    updateRunsSelection();
    return;
  }
  tbody.innerHTML = runs
    .map(
      (r) => `
      <tr data-run="${r.id}">
        <td class="col-check"><input type="checkbox" class="run-check" data-run="${r.id}" ${r.status === "running" ? "disabled" : ""} /></td>
        <td>${escapeHtml(r.commandName)}</td>
        <td>${badge(r.status)}</td>
        <td>${fmtTime(r.startedAt)}</td>
        <td>${fmtTime(r.stoppedAt)}</td>
        <td class="mono">${r.exitCode ?? "-"}</td>
        <td>${escapeHtml(r.error ?? "")}</td>
        <td><button class="btn small" data-act="log">日志</button></td>
      </tr>`
    )
    .join("");
  updateRunsSelection();
}

// ---------- 运行记录删除（批量 / 清空） ----------

function selectedRunIds() {
  return [...$$(".run-check:checked")].map((c) => c.dataset.run);
}

function updateRunsSelection() {
  const checks = [...document.querySelectorAll(".run-check")];
  $("#btn-runs-delete").disabled = checks.length === 0;
  const allChecked = checks.length > 0 && checks.every((c) => c.checked);
  $("#runs-check-all").checked = allChecked;
}

$("#runs-table").addEventListener("change", (e) => {
  if (e.target.id === "runs-check-all") {
    $$(".run-check").forEach((c) => {
      if (!c.disabled) c.checked = e.target.checked;
    });
  }
  updateRunsSelection();
});

$("#btn-runs-delete").addEventListener("click", async () => {
  const ids = selectedRunIds();
  if (!ids.length) return;
  if (!(await confirmDialog(`确定删除选中的 ${ids.length} 条运行记录？对应日志文件将一并删除。`))) return;
  const res = await call("runs_delete", { runIds: ids });
  toast(res.deleted ? `已删除 ${res.deleted} 条` : "没有可删除的记录");
  loadRuns();
});

$("#btn-runs-clear").addEventListener("click", async () => {
  if (!(await confirmDialog("确定清空全部历史运行记录？运行中的不受影响，对应日志文件将一并删除。"))) return;
  const res = await call("runs_delete", { runIds: null });
  toast(res.deleted ? `已清空 ${res.deleted} 条历史` : "没有可清空的历史");
  loadRuns();
});

$("#runs-active-only").addEventListener("change", loadRuns);
$("#btn-runs-refresh").addEventListener("click", loadRuns);

$("#runs-table").addEventListener("click", (e) => {
  const btn = e.target.closest("button[data-act=log]");
  if (!btn) return;
  const runId = btn.closest("tr").dataset.run;
  call("run_log_open", { runId });
});

// ---------- 设置 ----------

async function loadSettings() {
  const s = await call("settings_get");
  $("#set-autostart").checked = s.autostart;
  $(`#set-close-action input[value="${s.closeAction}"]`).checked = true;
  $("#set-keep-days").value = s.keepDays;
  $("#set-tray-max").value = s.trayMaxCommands;
  const isMac = /Mac/i.test(navigator.platform || navigator.userAgent);
  $("#row-hide-dock").hidden = !isMac;
  $("#set-hide-dock").checked = s.hideDockIcon;
}

$("#set-autostart").addEventListener("change", async (e) => {
  const actual = await call("autostart_set", { enabled: e.target.checked });
  $("#set-autostart").checked = actual;
  toast(actual ? "已开启开机启动" : "已关闭开机启动");
});

$("#set-close-action").addEventListener("change", async (e) => {
  await call("settings_set", { key: "close_action", value: e.target.value });
  toast("已保存");
});

$("#set-keep-days").addEventListener("change", async (e) => {
  await call("settings_set", { key: "keep_days", value: Number(e.target.value) });
  toast("已保存（下次启动清理时生效）");
});

$("#set-tray-max").addEventListener("change", async (e) => {
  await call("settings_set", { key: "tray_max_commands", value: Number(e.target.value) });
  toast("已保存（重新打开托盘菜单生效）");
});

$("#set-hide-dock").addEventListener("change", async (e) => {
  await call("settings_set", { key: "hide_dock_icon", value: e.target.checked });
  toast("已保存（重启应用后生效）");
});

// ---------- 运行状态事件（03 §9） ----------

listen("run:status", async (event) => {
  await loadCommands();
  if ($("#page-runs").classList.contains("active")) loadRuns();
  // 运行中的命令被停止时同步刷新设置页无关状态
  void event;
});

// 初始化
loadCommands();
