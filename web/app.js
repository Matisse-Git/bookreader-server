"use strict";
const $app = document.getElementById("app");
const LOGO = `<svg width="60%" height="60%" viewBox="0 0 32 32"><path d="M5 6h7a4 4 0 0 1 4 4v16a3 3 0 0 0-3-3H5zM27 6h-7a4 4 0 0 0-4 4v16a3 3 0 0 1 3-3h8z" fill="#fff"/></svg>`;
let state = null, tab = "status", timer = null, pairTimer = null;

const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const n = (x) => Number(x || 0).toLocaleString();
function bytes(b) { b = Number(b || 0); const u = ["B", "KB", "MB", "GB", "TB"]; let i = 0; while (b >= 1024 && i < u.length - 1) { b /= 1024; i++; } return `${b.toFixed(b < 10 && i ? 1 : 0)} ${u[i]}`; }
function ago(ms) {
  if (!ms) return "never";
  const s = Math.max(0, (Date.now() - ms) / 1000);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  if (s < 7 * 86400) return `${Math.floor(s / 86400)} d ago`;
  return new Date(ms).toLocaleDateString();
}
function uptime(s) { const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60); return d ? `${d} d ${h} h` : h ? `${h} h ${m} min` : `${m} min`; }

async function api(path, body, method) {
  const opt = { method: method || (body === undefined ? "GET" : "POST"), headers: {} };
  if (body !== undefined) { opt.headers["Content-Type"] = "application/json"; opt.body = JSON.stringify(body); }
  const r = await fetch(path, opt);
  let j = {};
  try { j = await r.json(); } catch {}
  if (r.status === 401 && !path.endsWith("/login") && !path.endsWith("/account")) { await boot(); throw new Error(j.error || "Sign in first."); }
  if (!r.ok) throw new Error(j.error || `Something went wrong (${r.status}).`);
  return j;
}

function toast(msg) {
  let t = document.querySelector(".toast");
  if (!t) { t = document.createElement("div"); t.className = "toast"; document.body.appendChild(t); }
  t.textContent = msg; t.classList.add("on");
  clearTimeout(t._h); t._h = setTimeout(() => t.classList.remove("on"), 2600);
}

function form(id, handler) {
  const f = document.getElementById(id);
  f.addEventListener("submit", async (e) => {
    e.preventDefault();
    const btn = f.querySelector("button[type=submit]"), out = f.querySelector(".err");
    const data = Object.fromEntries(new FormData(f).entries());
    btn.disabled = true; if (out) out.textContent = "";
    try { await handler(data); } catch (er) { if (out) out.textContent = er.message; } finally { btn.disabled = false; }
  });
}

// ---------- signed out ----------

function authPage(title, lead, inner) {
  $app.innerHTML = `<div class="auth"><div class="card"><div class="logo">${LOGO}</div><h1>${title}</h1><p class="lead">${lead}</p>${inner}</div>
    <p class="muted small" style="text-align:center;margin-top:14px">BookReader Server ${esc(state.server.version)}</p></div>`;
}

function setupPage() {
  if (!state.local) {
    return authPage("Finish setup on the PC", "For safety, the first setup only works on the computer the server runs on.",
      `<p class="muted" style="text-align:center">Open <b>http://localhost:${state.server.port}</b> in a browser on that PC.</p>`);
  }
  authPage("Welcome to BookReader Server", "Your books, streamed to BookReader on your iPhone and iPad.", `
    <form id="f">
      <label>Your name</label><input name="name" autocomplete="name" required placeholder="Shown in the app">
      <label>Password for this page</label><input name="password" type="password" autocomplete="new-password" minlength="8" required>
      <label>Password again</label><input name="password2" type="password" autocomplete="new-password" minlength="8" required>
      <p class="hint">Only needed to open this page from another device. Your iPhone and iPad pair with a code instead.</p>
      <label>Book folder</label><input name="root" value="${esc(state.server.root)}" required class="mono">
      <p class="hint">Each folder inside is a library, such as Manga or Magazines, with a folder per series inside that.</p>
      <label>Server name</label><input name="serverName" value="${esc(state.server.name)}">
      <div class="err"></div>
      <div class="actions"><button class="primary" type="submit">Set Up</button></div>
    </form>`);
  form("f", async (d) => {
    if (d.password !== d.password2) throw new Error("The passwords don’t match.");
    await api("/admin/api/setup", { name: d.name, password: d.password, root: d.root, serverName: d.serverName });
    tab = "devices"; await boot();
  });
}

function loginPage() {
  authPage(esc(state.server.name), "Sign in to manage your server.", `
    <form id="f">
      <label>Password</label><input name="password" type="password" autocomplete="current-password" autofocus required>
      <div class="err"></div>
      <div class="actions"><button class="primary" type="submit" style="width:100%">Sign In</button></div>
      <p class="hint" style="text-align:center;margin-top:14px">Forgot it? On the server PC, open Start › BookReader Server › Reset Password.</p>
    </form>`);
  form("f", async (d) => { await api("/admin/api/login", { password: d.password }); await boot(); });
}

function resetPage() {
  if (!state.local) {
    return authPage("Reset on the PC", "The password can only be reset on the computer the server runs on.",
      `<p class="muted" style="text-align:center">On that PC, open Start › BookReader Server › Reset Password.</p>`);
  }
  if (state.setupNeeded) { history.replaceState(null, "", "/"); return setupPage(); }
  authPage("Reset Password", "Choose a new password for this page. Paired devices stay paired.", `
    <form id="f">
      <label>New password</label><input name="password" type="password" autocomplete="new-password" minlength="8" required autofocus>
      <label>New password again</label><input name="password2" type="password" autocomplete="new-password" minlength="8" required>
      <div class="err"></div>
      <div class="actions"><button class="primary" type="submit">Reset Password</button></div>
    </form>`);
  form("f", async (d) => {
    if (d.password !== d.password2) throw new Error("The passwords don’t match.");
    await api("/admin/api/reset", { password: d.password });
    history.replaceState(null, "", "/"); toast("Password changed"); await boot();
  });
}

// ---------- signed in ----------

function shell(content) {
  const tabs = [["status", "Status"], ["devices", "Devices"], ["libraries", "Libraries"], ["settings", "Settings"]];
  $app.innerHTML = `<header class="top"><div class="in"><div class="logo">${LOGO}</div>
    <div class="brand">${esc(state.server.name)}<span class="muted">BookReader Server ${esc(state.server.version)}</span></div>
    <nav class="tabs">${tabs.map(([k, l]) => `<a href="#${k}" class="${k === tab ? "on" : ""}">${l}</a>`).join("")}</nav></div></header>
    <main>${content}</main>`;
}

async function render() {
  clearTimeout(timer); clearInterval(pairTimer);
  try {
    if (tab === "devices") await devicesView();
    else if (tab === "libraries") await librariesView();
    else if (tab === "settings") await settingsView();
    else await statusView();
  } catch (e) { if (state.signedIn) shell(`<div class="card"><b>Couldn’t load this page.</b><p class="muted">${esc(e.message)}</p></div>`); }
}

function updateBanner(u) {
  if (!u) return "";
  if (u.installing) {
    return `<div class="banner"><div class="grow"><b>Installing ${esc(u.version)}…</b><div class="muted small">The server restarts by itself; this page reconnects when it’s back.</div>
      ${u.progress != null ? `<div class="bar"><i style="width:${u.progress}%"></i></div>` : ""}</div></div>`;
  }
  return `<div class="banner"><div class="grow"><b>Version ${esc(u.version)} is available</b>
    <div class="muted small">${u.error ? `<span style="color:var(--bad)">${esc(u.error)}</span>` : `You have ${esc(state.server.version)}. Installing takes about a minute; reading pauses briefly.`}
    ${u.url ? ` <a href="${esc(u.url)}" target="_blank" rel="noopener">What’s new</a>` : ""}</div></div>
    <button class="primary" data-act="install">Install Update</button></div>`;
}

async function statusView() {
  const s = await api("/admin/api/status");
  const libs = s.libraries;
  const tot = libs.reduce((a, l) => ({ series: a.series + l.series, volumes: a.volumes + l.volumes, size: a.size + l.size }), { series: 0, volumes: 0, size: 0 });
  const sc = s.scan;
  const m = s.matches || {};
  const matched = (m.auto || 0) + (m.manual || 0), review = (m.review || 0) + (m.none || 0), pending = m.pending || 0;
  const addr = s.addresses;
  shell(`${updateBanner(s.update)}
    <h1>Status</h1>
    <div class="grid">
      <div class="card"><h3><span class="dot ${s.server.rootExists ? "" : "bad"}"></span>${s.server.rootExists ? "Running" : "Book folder missing"}</h3>
        <div class="muted small">Up ${uptime(s.server.uptime)} · ${s.devices} device${s.devices === 1 ? "" : "s"} paired</div>
        <div class="small" style="margin-top:10px">${addr.lan.map((a) => `<div><span class="muted">Home</span> <code>${esc(a)}</code></div>`).join("")}
        ${addr.tailscale || addr.tailscale_ip ? `<div><span class="muted">Tailscale</span> <code>${esc(addr.tailscale || addr.tailscale_ip)}</code></div>` : `<div class="muted">Tailscale isn’t running, so the apps only reach this PC at home.</div>`}</div></div>
      <div class="card"><h3>Library</h3>
        <div class="stats"><div><b class="big">${n(tot.series)}</b><span>series</span></div><div><b class="big">${n(tot.volumes)}</b><span>volumes</span></div><div><b class="big">${bytes(tot.size)}</b><span>on disk</span></div></div>
        <div class="muted small" style="margin-top:8px;word-break:break-all">${esc(s.server.root)}</div></div>
      <div class="card"><h3>${sc.running ? "Scanning…" : "Scan"}</h3>
        ${sc.running ? `<div class="small">${esc(sc.library)} · ${n(sc.done)} of ${n(sc.total)}</div><div class="bar"><i style="width:${sc.total ? (100 * sc.done) / sc.total : 0}%"></i></div>`
          : `<div class="small muted">Last scan ${ago(sc.lastFinished)}${sc.lastDurationMs >= 1000 ? ` · took ${(sc.lastDurationMs / 1000).toFixed(1)} s` : ""}</div>
             <div class="small muted">New files show up by themselves; scan only if something looks off.</div>`}
        <div class="actions"><button data-act="scan" ${sc.running ? "disabled" : ""}>Scan Now</button></div></div>
      <div class="card"><h3>AniList</h3>
        <div class="stats"><div><b class="big">${n(matched)}</b><span>matched</span></div><div><b class="big">${n(review)}</b><span>to review in the app</span></div>${pending ? `<div><b class="big">${n(pending)}</b><span>matching…</span></div>` : ""}</div>
        <div class="muted small" style="margin-top:8px">${s.anilist ? `Syncing to ${esc(s.anilist.viewer)} · ${s.anilist.error ? `<span style="color:var(--bad)">${esc(s.anilist.error)}</span>` : `last sync ${ago(s.anilist.lastSync)}`}` : "Sign in to AniList in the app to sync your progress."}</div></div>
    </div>
    <h2>Libraries</h2>
    <div class="list">${libs.length ? libs.map((l) => `<div class="row"><div class="grow"><div class="title">${esc(l.name)}</div>
        <div class="sub">${n(l.series)} ${l.magazines && l.magazines === l.series ? "magazines" : "series"} · ${n(l.volumes)} ${l.magazines === l.series && l.series ? "issues" : "volumes"}</div></div><span class="pill">${bytes(l.size)}</span></div>`).join("")
      : `<div class="empty">${s.server.rootExists ? "No libraries yet. Make a folder such as Manga inside the book folder, with a folder per series inside it." : "The book folder can’t be found. Change it in Settings."}</div>`}</div>
    <h2>Warnings</h2>
    <div class="list">${s.warnings.length ? s.warnings.map((w) => `<div class="row warn-row"><span class="dot warn"></span><div class="grow"><div class="title">${esc(w.title)}</div><div class="sub">${esc(w.detail)}</div></div></div>`).join("")
      : `<div class="empty">Nothing needs your attention.</div>`}</div>`);
  timer = setTimeout(render, sc.running || s.update?.installing ? 2000 : 15000);
}

async function devicesView() {
  const [p, d] = await Promise.all([api("/admin/api/pairing"), api("/admin/api/devices")]);
  const a = p.addresses;
  shell(`<h1>Devices</h1>
    <div class="card"><div class="pair"><div class="qr">${p.qr}</div><div>
      <h3>Pair an iPhone or iPad</h3>
      <ol class="steps"><li>In BookReader, open Library › Add Home Server.</li><li>Scan this code, or pick this PC from the list and enter the code below.</li></ol>
      <div class="code">${esc(p.code.slice(0, 3))} ${esc(p.code.slice(3))}</div>
      <div class="muted small" id="expiry"></div>
      <div class="small" style="margin-top:12px">${a.lan.map((x) => `<div><span class="muted">Home</span> <code>${esc(x)}</code></div>`).join("")}
        ${a.tailscale || a.tailscale_ip ? `<div><span class="muted">Tailscale</span> <code>${esc(a.tailscale || a.tailscale_ip)}</code></div>` : ""}</div>
      <div class="actions" style="justify-content:flex-start"><button data-act="newcode">New Code</button></div>
    </div></div></div>
    <h2>Paired</h2>
    <div class="list">${d.devices.length ? d.devices.map((x) => `<div class="row"><span class="dot ${x.lastSeen && Date.now() - x.lastSeen < 5 * 60000 ? "" : "off"}"></span><div class="grow">
        <div class="title">${esc(x.name)}</div><div class="sub">${esc(x.kind)} · last seen ${ago(x.lastSeen)}${x.lastAddr ? ` from ${esc(x.lastAddr)}` : ""} · paired ${ago(x.created)}</div></div>
        <button class="danger" data-act="revoke" data-id="${x.id}" data-name="${esc(x.name)}">Sign Out</button></div>`).join("")
      : `<div class="empty">No devices yet.</div>`}</div>`);
  const tick = () => {
    const left = Math.round((p.expires - Date.now()) / 1000), el = document.getElementById("expiry");
    if (!el) return;
    if (left <= 0) { render(); return; }
    el.textContent = `Code works for ${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")} and changes after each pairing.`;
  };
  tick(); pairTimer = setInterval(tick, 1000);
  timer = setTimeout(render, 20000);
}

async function librariesView() {
  const l = await api("/admin/api/libraries");
  shell(`<h1>Libraries</h1>
    <h2>Hidden in the app</h2>
    <div class="list">${l.hidden.length ? l.hidden.map((x) => `<div class="row"><div class="grow"><div class="title">${esc(x.title)}</div>
        <div class="sub">${esc(x.library)}${x.by ? ` · hidden on ${esc(x.by)}` : ""} · ${ago(x.at)}</div></div><button data-act="unhide" data-id="${x.id}">Unhide</button></div>`).join("")
      : `<div class="empty">Nothing hidden. Series hidden in the app show up here.</div>`}</div>
    <h2>Deleted from the app</h2>
    <div class="list">${l.deletedFromApp.length ? l.deletedFromApp.map((x) => `<div class="row"><div class="grow"><div class="title">${esc(x.title)}</div>
        <div class="sub">${esc(x.library)} · moved to the Recycle Bin ${ago(x.at)}</div></div></div>`).join("")
      : `<div class="empty">Nothing deleted. Restore anything deleted from the app from the Recycle Bin on this PC.</div>`}</div>
    <h2>Recent edits</h2>
    <div class="list">${l.edits.length ? l.edits.map((x) => `<div class="row"><div class="grow"><div class="title">${esc(x.title || "Removed series")}</div>
        <div class="sub">${esc(x.summary)}${x.device ? ` · ${esc(x.device)}` : ""} · ${ago(x.at)}</div></div></div>`).join("")
      : `<div class="empty">Names, numbers and matches changed in the app are listed here. Your files are never renamed.</div>`}</div>`);
}

async function settingsView() {
  const s = await api("/admin/api/status");
  shell(`<h1>Settings</h1>
    <div class="grid">
      <form class="card" id="fs"><h3>Server</h3>
        <label>Book folder</label><input name="root" class="mono" value="${esc(s.server.root)}">
        <label>Server name</label><input name="name" value="${esc(s.server.name)}">
        <p class="hint">Port ${s.server.port}. Data, cache and backups: <span class="mono">${esc(s.server.data)}</span></p>
        <div class="err"></div><div class="actions"><button class="primary" type="submit">Save</button></div></form>
      <form class="card" id="fa"><h3>Account</h3>
        <label>Your name</label><input name="name" value="${esc(state.userName || "")}">
        <label>Current password</label><input name="current" type="password" autocomplete="current-password">
        <label>New password</label><input name="password" type="password" autocomplete="new-password" minlength="8">
        <div class="err"></div><div class="actions"><button data-act="logout" type="button">Sign Out</button><button class="primary" type="submit">Save</button></div></form>
      <div class="card"><h3>AniList</h3>
        <p class="muted small">${s.anilist ? `Connected as <b>${esc(s.anilist.viewer)}</b>. Volumes you finish on any device are added to your AniList list.` : "Not connected. Sign in to AniList in BookReader and the server keeps your list up to date from then on."}</p>
        ${s.anilist ? `<div class="actions"><button class="danger" data-act="anilist-off">Disconnect</button></div>` : ""}</div>
      <div class="card"><h3>Backups</h3>
        <p class="muted small">Your reading progress, edits and settings are backed up every day; the last 7 are kept. Last backup ${ago(s.lastBackup)}.</p>
        <div class="actions"><button data-act="backup">Back Up Now</button></div></div>
      <div class="card"><h3>Updates</h3>
        <p class="muted small">${s.update ? `Version ${esc(s.update.version)} is available.` : `BookReader Server ${esc(s.server.version)} is up to date.`} The server checks every 6 hours.</p>
        <div class="actions">${s.update && !s.update.installing ? `<button class="primary" data-act="install">Install ${esc(s.update.version)}</button>` : `<button data-act="check">Check Now</button>`}</div></div>
    </div>`);
  form("fs", async (d) => { await api("/admin/api/settings", d); await boot(true); toast("Saved"); });
  form("fa", async (d) => { await api("/admin/api/account", d); await boot(true); toast("Saved"); });
}

// ---------- actions ----------

document.addEventListener("click", async (e) => {
  const b = e.target.closest("[data-act]");
  if (!b) return;
  const act = b.dataset.act, id = b.dataset.id;
  b.disabled = true;
  try {
    if (act === "scan") { await api("/admin/api/scan", {}); toast("Scanning"); }
    else if (act === "newcode") { await api("/admin/api/pairing/new", {}); }
    else if (act === "revoke") {
      if (!confirm(`Sign out ${b.dataset.name}? It stops reaching this server until you pair it again.`)) return;
      await api(`/admin/api/devices/${id}/revoke`, {}); toast("Signed out");
    }
    else if (act === "unhide") { await api(`/admin/api/series/${id}/unhide`, {}); toast("Back in the library"); }
    else if (act === "backup") { await api("/admin/api/backup", {}); toast("Backed up"); }
    else if (act === "check") { const r = await api("/admin/api/update/check", {}); toast(r.update ? `Version ${r.update.version} is available` : "You’re up to date"); }
    else if (act === "install") { await api("/admin/api/update/install", {}); tab = "status"; location.hash = "status"; watchRestart(); }
    else if (act === "anilist-off") { if (!confirm("Stop syncing to AniList? Your AniList list stays as it is.")) return; await api("/admin/api/anilist/disconnect", {}); }
    else if (act === "logout") { await api("/admin/api/logout", {}); await boot(); return; }
    await render();
  } catch (er) { toast(er.message); } finally { b.disabled = false; }
});

// After an update the server goes away for a moment; reload once it answers with a new version.
function watchRestart() {
  const was = state.server.version;
  const poll = async () => {
    try { const r = await fetch("/admin/api/state"); const j = await r.json(); if (j.server.version !== was) { location.reload(); return; } } catch {}
    setTimeout(poll, 3000);
  };
  setTimeout(poll, 5000);
}

window.addEventListener("hashchange", () => { tab = location.hash.slice(1) || "status"; if (state?.signedIn) render(); });

async function boot(quiet) {
  try { state = await (await fetch("/admin/api/state")).json(); }
  catch { if (!quiet) $app.innerHTML = `<div class="center muted">Can’t reach the server. Is it running?</div>`; setTimeout(() => boot(quiet), 4000); return; }
  if (location.pathname === "/reset") return resetPage();
  if (state.setupNeeded) return setupPage();
  if (!state.signedIn) return loginPage();
  tab = location.hash.slice(1) || tab;
  if (!quiet) render();
}
boot();
