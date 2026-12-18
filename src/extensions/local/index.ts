// 本地扩展：邮箱助手标签页（批量微软邮箱：检测令牌、收件箱+垃圾箱、提验证码）。
// 由叠号 fork 增加。后端命令在 src-tauri/src/mailbox.rs。
import { invoke } from "@tauri-apps/api/core";
import type {
  DesktopExtension,
  DesktopExtensionContext,
  DesktopExtensionHost,
  DesktopExtensionTab,
} from "../index";

interface ListRow {
  email: string;
  status: string;
  checked_at: string;
}
interface MailMsg {
  email: string;
  folder: string;
  subject: string;
  from: string;
  date: string;
  ts: number;
  code: string;
  preview: string;
}

const S = {
  subtab: "accounts" as "accounts" | "inbox",
  rows: [] as ListRow[],
  total: 0,
  valid: 0,
  filter: "all" as string,
  search: "",
  selected: new Set<string>(),
  mails: [] as MailMsg[],
  history: null as { email: string; list: MailMsg[] } | null,
  note: "",
  loading: false,
  importText: "",
  inboxSearch: "",
};

let host: DesktopExtensionHost | null = null;
let lastCtx: DesktopExtensionContext | null = null;
let bound = false;

function esc(s: string): string {
  return (s || "").replace(/[&<>"]/g, (c) =>
    ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c] as string)
  );
}

function rerender() {
  host?.rerender();
  lastCtx?.rerender();
}

async function refreshList() {
  try {
    const r = await invoke<{ rows: ListRow[]; total: number; valid: number }>("mailbox_list");
    S.rows = r.rows;
    S.total = r.total;
    S.valid = r.valid;
  } catch (e) {
    S.note = "读取列表失败：" + String(e);
  }
  rerender();
}

async function doImport() {
  const ta = document.getElementById("mbx-import") as HTMLTextAreaElement | null;
  const text = ta ? ta.value : S.importText;
  if (!text.trim()) return;
  S.note = "导入中…";
  rerender();
  try {
    const r = await invoke<{ added: number; updated: number; total: number }>("mailbox_import", {
      text,
    });
    S.note = `新增 ${r.added}，更新 ${r.updated}，共 ${r.total}`;
    if (ta) ta.value = "";
  } catch (e) {
    S.note = "导入失败：" + String(e);
  }
  await refreshList();
}

async function doCheck(email?: string) {
  S.note = email ? "检测中…" : "全部检测中（可能要一会儿）…";
  S.loading = true;
  rerender();
  try {
    const r = await invoke<{ done: number; total: number; valid: number }>("mailbox_check", {
      email: email ?? null,
    });
    S.note = `检测完成：${r.done}/${r.total}，有效 ${r.valid}`;
  } catch (e) {
    S.note = "检测失败：" + String(e);
  }
  S.loading = false;
  await refreshList();
}

async function doCollect() {
  S.note = "收件中（所有有效号最新一封）…";
  S.loading = true;
  rerender();
  try {
    S.mails = await invoke<MailMsg[]>("mailbox_collect");
    S.note = `已更新，共 ${S.mails.length} 封`;
  } catch (e) {
    S.note = "收件失败：" + String(e);
  }
  S.loading = false;
  await refreshList();
}

async function openHistory(email: string) {
  S.subtab = "inbox";
  S.history = { email, list: [] };
  S.note = "读取历史中… " + email;
  rerender();
  try {
    const r = await invoke<{ ok: boolean; msg?: string; history: MailMsg[] }>("mailbox_mail", {
      email,
    });
    if (!r.ok) {
      S.note = email + "：" + (r.msg || "读取失败");
      S.history = { email, list: [] };
    } else {
      S.history = { email, list: r.history };
      S.note = "";
    }
  } catch (e) {
    S.note = "读取失败：" + String(e);
  }
  await refreshList();
}

async function delMany(emails: string[]) {
  if (!emails.length) return;
  try {
    await invoke("mailbox_delete", { emails });
    S.selected.clear();
  } catch (e) {
    S.note = "删除失败：" + String(e);
  }
  await refreshList();
}

async function clearAll() {
  try {
    await invoke("mailbox_clear");
    S.selected.clear();
    S.mails = [];
  } catch (e) {
    S.note = "清空失败：" + String(e);
  }
  await refreshList();
}

async function doExport(emails?: string[]) {
  try {
    const text = await invoke<string>("mailbox_export", { emails: emails ?? null });
    const blob = new Blob([text], { type: "text/plain" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download = "mailboxes.txt";
    a.click();
  } catch (e) {
    S.note = "导出失败：" + String(e);
  }
}

function shownEmails(): string[] {
  let rows = S.rows;
  if (S.filter !== "all") rows = rows.filter((r) => r.status === S.filter);
  const q = S.search.trim().toLowerCase();
  if (q) rows = rows.filter((r) => r.email.toLowerCase().includes(q));
  return rows.map((r) => r.email);
}

function copyText(t: string) {
  navigator.clipboard?.writeText(t);
}

// ---------- 渲染 ----------
function tag(status: string): string {
  const cls =
    status === "有效" ? "mbx-ok" : status === "需手动重登" ? "mbx-bad" : "mbx-na";
  return `<span class="mbx-tag ${cls}">${esc(status)}</span>`;
}

function renderAccounts(): string {
  let rows = S.rows;
  if (S.filter !== "all") rows = rows.filter((r) => r.status === S.filter);
  const q = S.search.trim().toLowerCase();
  if (q) rows = rows.filter((r) => r.email.toLowerCase().includes(q));
  const tbody = rows
    .map((r, i) => {
      const checked = S.selected.has(r.email) ? "checked" : "";
      return `<tr>
      <td><input type="checkbox" data-mbx="sel" data-email="${esc(r.email)}" ${checked}></td>
      <td>${i + 1}</td>
      <td class="mbx-link" data-mbx="hist" data-email="${esc(r.email)}">${esc(r.email)}</td>
      <td>${tag(r.status)}</td>
      <td>${esc(r.checked_at)}</td>
      <td>
        <button class="mbx-b2" data-mbx="check1" data-email="${esc(r.email)}">检测</button>
        <button class="mbx-b1" data-mbx="hist" data-email="${esc(r.email)}">收件</button>
        <button class="mbx-bd" data-mbx="del1" data-email="${esc(r.email)}">删除</button>
      </td></tr>`;
    })
    .join("");
  const fbtn = (v: string, label: string) =>
    `<button class="${S.filter === v ? "mbx-b1" : "mbx-b3"}" data-mbx="filter" data-v="${v}">${label}</button>`;
  return `
  <div class="mbx-card">
    <b>导入邮箱</b>
    <div class="mbx-hint">格式：邮箱----密码----client_id----refresh_token（一行一个；也支持 Tab / | / 空格）</div>
    <textarea id="mbx-import" class="mbx-ta" placeholder="example@outlook.com----密码----client_id----refresh_token"></textarea>
    <div class="mbx-row">
      <button class="mbx-b1" data-mbx="import">导入</button>
      <button class="mbx-b2" data-mbx="checkall">全部检测</button>
      <button class="mbx-b3" data-mbx="export-shown">导出(所选/当前)</button>
      <button class="mbx-bd" data-mbx="del-shown">删除(所选/当前)</button>
      <button class="mbx-bd" data-mbx="clear">清空</button>
      <span class="mbx-hint">${esc(S.note)}</span>
    </div>
  </div>
  <div class="mbx-card">
    <div class="mbx-row">
      <span class="mbx-hint">共 ${S.total} 个，有效 ${S.valid} 个 · 显示 ${rows.length}</span>
      <span style="flex:1"></span>
      ${fbtn("all", "全部")}${fbtn("有效", "有效")}${fbtn("需手动重登", "需手动重登")}${fbtn("未检测", "未检测")}
      <input type="text" class="mbx-input" data-mbx="search" placeholder="搜索账号" value="${esc(S.search)}">
    </div>
    <table class="mbx-table">
      <thead><tr><th><input type="checkbox" data-mbx="selall"></th><th>#</th><th>邮箱</th><th>状态</th><th>检测时间</th><th>操作</th></tr></thead>
      <tbody>${tbody}</tbody>
    </table>
  </div>`;
}

function mailCard(m: MailMsg): string {
  const code = m.code
    ? ` <span class="mbx-code" data-mbx="copy" data-v="${esc(m.code)}">${esc(m.code)}</span>`
    : "";
  const fcls = m.folder === "垃圾箱" ? "mbx-badge j" : "mbx-badge";
  return `<div class="mbx-mail">
    <div class="mbx-mail-top">
      <div><span class="mbx-sub">${esc(m.subject) || "(无主题)"}</span>${code}</div>
      <div><span class="${fcls}">${esc(m.folder)}</span></div>
    </div>
    <div class="mbx-meta">📧 <span class="mbx-chip" data-mbx="copy" data-v="${esc(m.email)}">${esc(m.email)}</span> · 来自 ${esc(m.from)} · ${esc(m.date)}</div>
    <div class="mbx-pre">${esc(m.preview)}</div>
  </div>`;
}

function renderInbox(): string {
  if (S.history) {
    const list = S.history.list.length
      ? S.history.list.map(mailCard).join("")
      : `<div class="mbx-hint">${S.note ? esc(S.note) : "没有邮件"}</div>`;
    return `<div class="mbx-card">
      <div class="mbx-row"><b>📜 ${esc(S.history.email)} · 历史邮件（${S.history.list.length}）</b>
      <span style="flex:1"></span>
      <button class="mbx-b3" data-mbx="closehist">返回最新列表</button></div>
      ${list}</div>`;
  }
  const q = S.inboxSearch.trim().toLowerCase();
  let list = S.mails;
  if (q)
    list = S.mails.filter((m) =>
      (m.email + m.subject + m.from + m.preview + m.code).toLowerCase().includes(q)
    );
  const body = list.length
    ? list.map(mailCard).join("")
    : '<div class="mbx-hint">暂无邮件。点「收取全部有效邮箱」开始。</div>';
  return `<div class="mbx-card">
    <div class="mbx-row">
      <button class="mbx-b2" data-mbx="collect">🔄 收取全部有效邮箱</button>
      <input type="text" class="mbx-input" data-mbx="isearch" placeholder="搜索：邮箱/关键词/验证码" value="${esc(S.inboxSearch)}">
      <span class="mbx-hint">${esc(S.note)}</span>
    </div>
    <div class="mbx-hint">只显示每个有效邮箱「当前最新一封」（含垃圾箱）。看历史：账号页点它的「收件」。</div>
  </div>
  ${body}`;
}

function renderInner(): string {
  const sub = (v: string, label: string) =>
    `<button class="mbx-subtab ${S.subtab === v ? "on" : ""}" data-mbx="subtab" data-v="${v}">${label}</button>`;
  const inner = S.subtab === "accounts" ? renderAccounts() : renderInbox();
  return `${STYLE}
  <div class="mbx-wrap">
    <div class="mbx-subtabs">${sub("accounts", "账号管理")}${sub("inbox", "收件中心")}</div>
    ${inner}
  </div>`;
}

// ---------- 事件（委托，仅绑定一次） ----------
function ensureBound() {
  if (bound) return;
  bound = true;
  document.addEventListener("click", (ev) => {
    const el = (ev.target as HTMLElement)?.closest("[data-mbx]") as HTMLElement | null;
    if (!el) return;
    const act = el.getAttribute("data-mbx");
    const email = el.getAttribute("data-email") || "";
    const v = el.getAttribute("data-v") || "";
    switch (act) {
      case "subtab":
        S.subtab = v as any;
        if (v === "inbox") S.history = null;
        rerender();
        break;
      case "filter":
        S.filter = v;
        rerender();
        break;
      case "import":
        void doImport();
        break;
      case "checkall":
        void doCheck();
        break;
      case "check1":
        void doCheck(email);
        break;
      case "hist":
        void openHistory(email);
        break;
      case "closehist":
        S.history = null;
        rerender();
        break;
      case "collect":
        void doCollect();
        break;
      case "del1":
        if (confirm("删除该邮箱？")) void delMany([email]);
        break;
      case "del-shown": {
        const t = S.selected.size ? [...S.selected] : shownEmails();
        if (t.length && confirm(`确认删除这 ${t.length} 个邮箱？`)) void delMany(t);
        break;
      }
      case "export-shown": {
        const t = S.selected.size ? [...S.selected] : shownEmails();
        void doExport(t);
        break;
      }
      case "clear":
        if (confirm("清空全部邮箱？")) void clearAll();
        break;
      case "copy":
        copyText(v);
        break;
      case "sel":
        if ((el as HTMLInputElement).checked) S.selected.add(email);
        else S.selected.delete(email);
        break;
      case "selall": {
        const on = (el as HTMLInputElement).checked;
        for (const e of shownEmails()) {
          if (on) S.selected.add(e);
          else S.selected.delete(e);
        }
        rerender();
        break;
      }
    }
  });
  document.addEventListener("input", (ev) => {
    const el = ev.target as HTMLElement;
    const act = el?.getAttribute?.("data-mbx");
    if (act === "search") {
      S.search = (el as HTMLInputElement).value;
      // 不整体 rerender（避免输入打断），只在失焦/下一次动作时生效
    } else if (act === "isearch") {
      S.inboxSearch = (el as HTMLInputElement).value;
      const box = document.getElementById("mbx-inbox-body");
      if (box) box.innerHTML = ""; // 轻量：由下次 rerender 刷新
      rerender();
    }
  });
}

const tab: DesktopExtensionTab = {
  id: "mailbox",
  label: () => "邮箱",
  railLabel: () => "邮箱",
  searchPlaceholder: () => "搜索邮箱账号",
  plusTitle: () => "导入邮箱",
  hidesNativeWebview: true,
  fullWidthStage: true,
  renderList: () => "",
  renderStage: (ctx: DesktopExtensionContext) => {
    lastCtx = ctx;
    ensureBound();
    if (!S.rows.length && !S.loading) {
      void refreshList();
    }
    return `<div id="mbx-root">${renderInner()}</div>`;
  },
  onPlusClick: () => {
    S.subtab = "accounts";
    rerender();
  },
  onSelect: () => {
    void refreshList();
  },
};

const mailboxExtension: DesktopExtension = {
  id: "mailbox-local",
  desktopTabs: [tab],
  init: (h: DesktopExtensionHost) => {
    host = h;
    ensureBound();
  },
};

export const extensions: DesktopExtension[] = [mailboxExtension];
export default mailboxExtension;

const STYLE = `<style>
.mbx-wrap{max-width:1100px;margin:0 auto;padding:12px 16px;font-family:-apple-system,"Microsoft YaHei",sans-serif}
.mbx-subtabs{margin-bottom:10px;display:flex;gap:6px}
.mbx-subtab{background:none;border:none;font-size:15px;padding:6px 12px;cursor:pointer;color:#888;border-bottom:2px solid transparent}
.mbx-subtab.on{color:#5b7cfa;border-bottom-color:#5b7cfa;font-weight:600}
.mbx-card{background:var(--mbx-card,#fff);border:1px solid rgba(128,128,128,.2);border-radius:12px;padding:14px;margin-bottom:14px}
.mbx-ta{width:100%;height:100px;border:1px solid rgba(128,128,128,.3);border-radius:8px;padding:10px;font-family:monospace;background:transparent;color:inherit}
.mbx-row{display:flex;align-items:center;gap:8px;flex-wrap:wrap;margin-top:10px}
.mbx-input{border:1px solid rgba(128,128,128,.3);border-radius:8px;padding:7px 10px;font-size:14px;background:transparent;color:inherit;min-width:200px}
.mbx-hint{color:#999;font-size:12px}
.mbx-table{width:100%;border-collapse:collapse;margin-top:8px}
.mbx-table th,.mbx-table td{text-align:left;padding:7px 9px;border-bottom:1px solid rgba(128,128,128,.12);font-size:13px}
.mbx-link{color:#5b7cfa;cursor:pointer}
.mbx-tag{padding:2px 8px;border-radius:10px;font-size:12px}
.mbx-ok{background:#e6f7ee;color:#1a9a5a}.mbx-bad{background:#fdecec;color:#d14343}.mbx-na{background:#eee;color:#888}
.mbx-b1{background:#5b7cfa;color:#fff;border:none;border-radius:8px;padding:7px 12px;cursor:pointer;font-size:13px}
.mbx-b2{background:#2bb673;color:#fff;border:none;border-radius:8px;padding:7px 12px;cursor:pointer;font-size:13px}
.mbx-b3{background:rgba(128,128,128,.18);color:inherit;border:none;border-radius:8px;padding:7px 12px;cursor:pointer;font-size:13px}
.mbx-bd{background:#ff5a5a;color:#fff;border:none;border-radius:8px;padding:7px 12px;cursor:pointer;font-size:13px}
.mbx-mail{border:1px solid rgba(128,128,128,.2);border-radius:8px;padding:10px;margin:8px 0}
.mbx-mail-top{display:flex;justify-content:space-between;gap:10px;flex-wrap:wrap}
.mbx-sub{font-weight:600}
.mbx-meta{color:#999;font-size:12px;margin:3px 0}
.mbx-badge{font-size:11px;padding:1px 6px;border-radius:6px;background:#eef;color:#5b7cfa}
.mbx-badge.j{background:#fff0e6;color:#e2771a}
.mbx-code{display:inline-block;background:#fff3cd;color:#b8860b;font-weight:700;padding:1px 10px;border-radius:6px;font-size:16px;letter-spacing:2px;cursor:pointer}
.mbx-chip{display:inline-block;background:#fdecec;color:#d14343;font-weight:600;padding:1px 8px;border-radius:6px;cursor:pointer}
.mbx-pre{white-space:pre-wrap;color:#888;font-size:12px;margin-top:6px}
</style>`;
