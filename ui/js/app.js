/* ============================================================
   WISP — frontend
   ------------------------------------------------------------
   Vanilla JS on purpose: the whole UI is hand-built, no build
   step. When it runs inside Tauri it talks to the Rust engine;
   when index.html is opened in a browser it runs a lively demo
   so the theme can be previewed without compiling anything.
   ============================================================ */

(() => {
  "use strict";

  const TAURI = window.__TAURI__;
  const invoke = TAURI?.core?.invoke ?? null;
  const listen = TAURI?.event?.listen ?? null;
  const appWindow = TAURI?.window?.getCurrentWindow?.() ?? null;
  const IS_TAURI = Boolean(invoke);
  const PREFS_KEY = "wisp.prefs.v1";

  const $ = (selector, scope = document) => scope.querySelector(selector);
  const $$ = (selector, scope = document) => [...scope.querySelectorAll(selector)];
  const byId = (id) => document.getElementById(id);

  const state = {
    downloads: [],
    sniffing: [],
    filter: "all",
    search: "",
    settings: { default_folder: "", connections: 8 },
    prefs: { mascot: true, confetti: true, dark: false },
    selectedId: null,
    pendingRemoveId: null,
    statuses: new Map(),
    speedHistory: new Map(),
    globalSpeeds: [],
    primed: false,
    lastSampleAt: 0,
    lastFocus: null,
    mascotMood: "",
    mascotTimer: 0,
    demoCounter: 0,
  };

  const rowEls = new Map();
  const sectionTitles = {
    all: ["all downloads", "everything you've asked the gremlin to fetch."],
    active: ["downloading", "hands out, bytes moving, little speed lines."],
    paused: ["paused", "parked mid-fetch. resume whenever you like."],
    completed: ["completed", "the shiny end of the hoard."],
    failed: ["trouble", "servers that bit back. inspect, retry, or toss."],
  };
  const statusLabels = {
    queued: "queued",
    connecting: "connecting",
    downloading: "moving",
    pausing: "pausing",
    paused: "paused",
    completed: "landed",
    error: "trouble",
    cancelled: "stopped",
  };
  const extColors = {
    zip: "pink", iso: "cyan", mp4: "pink-hot", mkv: "pink-hot",
    mp3: "lime", flac: "lime", exe: "yellow", msi: "yellow",
    pdf: "orange", png: "violet", webp: "violet", jpg: "violet",
    gguf: "lime", blend: "orange", torrent: "lime", tor: "lime",
  };

  /* ----------------------------------------------------------
     boot
     ---------------------------------------------------------- */
  document.addEventListener("DOMContentLoaded", init);

  async function init() {
    loadPrefs();
    bindStaticEvents();
    applyPrefs();
    updateClock();
    window.setInterval(updateClock, 1000);
    window.setInterval(() => updateMascotLine(false), 9000);
    window.setInterval(tickSample, 500);

    if (IS_TAURI) {
      try {
        const [settings, downloads] = await Promise.all([
          invoke("get_settings"),
          invoke("list_downloads"),
        ]);
        state.settings = settings || state.settings;
        state.downloads = Array.isArray(downloads) ? downloads : [];
        await bindEngineEvents();
      } catch (error) {
        toast("the engine is shy", friendlyError(error), "bad");
      }
    } else {
      byId("previewChip").hidden = false;
      state.settings = { default_folder: "C:\\Users\\KURIZU\\Downloads", connections: 8 };
      state.downloads = demoSeed();
      window.setInterval(demoTick, 650);
    }

    syncFolderInputs(false);
    render();
    drawGlobalSpark();
  }

  async function bindEngineEvents() {
    if (!listen) return;
    await listen("wisp:downloads", (event) => {
      if (Array.isArray(event.payload)) {
        state.downloads = event.payload;
        render();
      }
    });
    await listen("wisp:sniffing", (event) => {
      state.sniffing = Array.isArray(event.payload) ? event.payload : [];
      renderSniffing();
      updateEmpty(filteredDownloads());
    });
    await listen("wisp:error", (event) => {
      const msg = event.payload && event.payload.error ? event.payload.error : "could not grab that link";
      toast("couldn't grab that link", friendlyError(msg), "bad");
      happyMascot("bad");
    });
  }

  function renderSniffing() {
    const stack = byId("sniffingStack");
    if (!stack) return;
    if (!state.sniffing.length) {
      stack.hidden = true;
      stack.innerHTML = "";
      return;
    }
    stack.hidden = false;
    stack.innerHTML = state.sniffing
      .map(
        (item) => `
      <article class="sniff-card">
        <img class="sniff-card__art" src="assets/wisteria-loading.png" alt="Wisteria loading">
        <div class="sniff-card__body">
          <div class="sniff-card__top">
            <strong class="sniff-card__title">${escapeHtml(item.label || "fetching link…")}</strong>
            <span class="sniff-card__host">${escapeHtml(item.host || "link")}</span>
          </div>
          <div class="sniff-card__bar" aria-hidden="true"><i></i></div>
        </div>
      </article>`
      )
      .join("");
  }

  function loadPrefs() {
    try {
      const saved = JSON.parse(localStorage.getItem(PREFS_KEY) || "{}");
      state.prefs.mascot = saved.mascot !== false;
      state.prefs.confetti = saved.confetti !== false;
      state.prefs.dark = Boolean(saved.dark);
    } catch {
      /* localStorage can be moody; defaults are fine */
    }
  }

  function savePrefs() {
    try {
      localStorage.setItem(PREFS_KEY, JSON.stringify(state.prefs));
    } catch {
      /* no-op */
    }
  }

  function applyPrefs() {
    document.documentElement.dataset.theme = state.prefs.dark ? "dark" : "light";
    const themeBtn = byId("themeBtn");
    if (themeBtn) {
      const useEl = themeBtn.querySelector("use");
      if (useEl) useEl.setAttribute("href", state.prefs.dark ? "#i-sun" : "#i-moon");
      const label = state.prefs.dark ? "Switch to light mode" : "Switch to dark mode";
      themeBtn.title = label;
      themeBtn.setAttribute("aria-label", label);
    }
    const bubble = $(".mascot-card__bubble");
    if (bubble) bubble.hidden = !state.prefs.mascot;
    updateMascotLine(true);
  }

  /* ----------------------------------------------------------
     render
     ---------------------------------------------------------- */
  function render() {
    detectTransitions();
    sampleSpeeds();
    updateStats();
    updateNav();
    updateHeader();

    const visible = filteredDownloads();
    renderList(visible);
    updateEmpty(visible);
    updateMascotLine(false);

    if (state.selectedId) {
      const download = byId2(state.selectedId);
      if (download) updateDetail(download);
      else closeModal("detailOverlay", false);
    }

    state.primed = true;
  }

  function filteredDownloads() {
    const needle = state.search.trim().toLowerCase();
    return state.downloads
      .filter((download) => {
        if (state.filter === "active") {
          return ["queued", "connecting", "downloading", "pausing"].includes(download.status);
        }
        if (state.filter === "paused") return download.status === "paused";
        if (state.filter === "completed") return download.status === "completed";
        if (state.filter === "failed") return ["error", "cancelled"].includes(download.status);
        return true;
      })
      .filter((download) => {
        if (!needle) return true;
        return (
          String(download.file_name || "").toLowerCase().includes(needle) ||
          hostOf(download.url).toLowerCase().includes(needle)
        );
      })
      .sort((a, b) => (b.created_at || 0) - (a.created_at || 0));
  }

  function updateStats() {
    const downloads = state.downloads;
    const live = downloads.filter((d) => ["connecting", "downloading"].includes(d.status));
    const active = downloads.filter((d) =>
      ["queued", "connecting", "downloading", "pausing"].includes(d.status)
    );
    const completed = downloads.filter((d) => d.status === "completed");
    const failed = downloads.filter((d) => ["error", "cancelled"].includes(d.status));
    const paused = downloads.filter((d) => d.status === "paused");
    const speed = live.reduce((sum, d) => sum + (d.speed_bps || 0), 0);
    const hands = live.reduce((sum, d) => sum + (d.connections || 1), 0);
    const doneToday = completed.filter((d) => sameDay(d.completed_at, Date.now())).length;

    byId("statSpeed").textContent = `${formatSpeed(speed)}`;
    byId("statActive").textContent = `${live.length} file${live.length === 1 ? "" : "s"}`;
    byId("statHands").textContent = String(hands);
    byId("statDone").textContent = String(doneToday);
    byId("tbSpeed").textContent = formatSpeed(speed);
    byId("tbHands").textContent = String(hands);
    byId("statusConnections").textContent = `${hands} connection${hands === 1 ? "" : "s"}`;

    const pulse = byId("statusPulse");
    const dot = byId("tbDot");
    pulse.classList.toggle("is-live", live.length > 0);
    dot.classList.toggle("is-live", live.length > 0);

    let status = "wisp is idle…";
    if (live.length) {
      status = `wisp is pulling ${live.length} file${live.length === 1 ? "" : "s"} · ${formatSpeed(speed)}`;
    } else if (paused.length) {
      status = `${paused.length} download${paused.length === 1 ? "" : "s"} parked and waiting`;
    } else if (failed.length) {
      status = "a link is misbehaving — inspect it?";
    } else if (completed.length) {
      status = "the hoard is quiet and shiny";
    }
    byId("statusText").textContent = status;

    const savedBytes = completed.reduce((sum, d) => sum + (d.total_bytes || 0), 0);
    const totalBytes = downloads.reduce((sum, d) => sum + (d.total_bytes || 0), 0);
    const gotBytes = downloads.reduce((sum, d) => sum + Math.min(d.downloaded || 0, d.total_bytes || 0), 0);
    byId("hoardSize").textContent = humanBytes(savedBytes);
    byId("hoardFiles").textContent = completed.length
      ? `${completed.length} file${completed.length === 1 ? "" : "s"} saved`
      : "nothing saved yet";
    byId("hoardMeter").style.width = `${totalBytes ? Math.max(1, (gotBytes / totalBytes) * 100) : 0}%`;
    byId("hoardDone").textContent = String(completed.length);
    byId("hoardActive").textContent = String(live.length);
    byId("hoardHands").textContent = String(hands);
    byId("clearDoneBtn").hidden = completed.length === 0;

    byId("listNote").textContent = live.length
      ? `${live.length} moving · ${formatSpeed(speed)}`
      : "nothing moving";
  }

  function updateNav() {
    const downloads = state.downloads;
    const counts = {
      all: downloads.length,
      active: downloads.filter((d) =>
        ["queued", "connecting", "downloading", "pausing"].includes(d.status)
      ).length,
      paused: downloads.filter((d) => d.status === "paused").length,
      completed: downloads.filter((d) => d.status === "completed").length,
      failed: downloads.filter((d) => ["error", "cancelled"].includes(d.status)).length,
    };
    for (const [key, value] of Object.entries(counts)) {
      const badge = document.querySelector(`[data-count="${key}"]`);
      if (badge) badge.textContent = String(value);
    }
    $$(".nav__item").forEach((item) => {
      item.classList.toggle("is-active", item.dataset.filter === state.filter);
    });
  }

  function updateHeader() {
    const [title, sub] = sectionTitles[state.filter] || sectionTitles.all;
    byId("pageTitle").textContent = title;
    byId("pageSub").textContent = state.search.trim()
      ? `looking for “${state.search.trim()}” in ${title}.`
      : sub;
    const count = filteredDownloads().length;
    byId("listLabel").textContent = `${count} file${count === 1 ? "" : "s"} · newest first`;
  }

  function renderList(visible) {
    const container = byId("downloadList");
    const wanted = new Set(visible.map((d) => d.id));

    for (const [id, row] of rowEls) {
      if (!wanted.has(id)) {
        row.remove();
        rowEls.delete(id);
      }
    }

    for (const download of visible) {
      const row = ensureRow(download);
      updateRow(row, download);
    }

    const currentOrder = [...container.children].map((el) => el.dataset.id);
    const wantedOrder = visible.map((d) => d.id);
    if (currentOrder.join("|") !== wantedOrder.join("|")) {
      const fragment = document.createDocumentFragment();
      for (const id of wantedOrder) {
        const row = rowEls.get(id);
        if (row) fragment.appendChild(row);
      }
      container.appendChild(fragment);
    }
  }

  function ensureRow(download) {
    let row = rowEls.get(download.id);
    if (row) return row;

    row = document.createElement("article");
    row.className = "dl";
    row.dataset.id = download.id;
    row.tabIndex = 0;
    row.setAttribute("role", "button");
    row.setAttribute("aria-label", `Inspect ${download.file_name}`);
    row.innerHTML = `
      <span class="dl__icon" data-ext="file">FILE</span>
      <div class="dl__body">
        <div class="dl__top">
          <h3 class="dl__name"></h3>
          <span class="pill"></span>
          <span class="dl__size"></span>
        </div>
        <div class="dl__meta">
          <span class="host"></span>
          <span class="dotsep">·</span>
          <span class="hand-count"></span>
          <span class="dotsep">·</span>
          <span class="extra"></span>
        </div>
        <div class="dl__rail" role="progressbar" aria-valuemin="0" aria-valuemax="100">
          <span class="dl__seg"></span>
        </div>
      </div>
      <div class="dl__speed"><strong></strong><span></span></div>
      <div class="dl__actions"></div>
    `;
    rowEls.set(download.id, row);
    return row;
  }

  function updateRow(row, download) {
    const ext = extensionOf(download.file_name) || (download.torrent ? "tor" : "");
    const icon = $(".dl__icon", row);
    icon.dataset.ext = ext.toLowerCase();
    icon.textContent = (ext || "FILE").slice(0, 5).toUpperCase();

    row.dataset.status = download.status;
    $(".dl__name", row).textContent = download.file_name;
    $(".dl__name", row).title = download.file_name;
    $(".dl__size", row).textContent = sizeLine(download);
    $(".host", row).textContent = download.torrent && String(download.url || "").startsWith("magnet:") ? "magnet / p2p" : hostOf(download.url);
    $(".hand-count", row).textContent = download.torrent
      ? `${download.connections} peer${download.connections === 1 ? "" : "s"}`
      : `${download.connections} hand${download.connections === 1 ? "" : "s"}`;
    $(".extra", row).textContent = metaLine(download);

    const pill = $(".pill", row);
    pill.className = `pill pill--${download.status}`;
    pill.textContent = statusLabels[download.status] || download.status;

    const rail = $(".dl__rail", row);
    rail.setAttribute("aria-valuenow", String(Math.round(percentOf(download))));
    rail.setAttribute("aria-label", `${download.file_name}, ${Math.round(percentOf(download))}%`);
    const segments = segmentData(download, 26);
    const existing = [...rail.children];
    if (existing.length !== segments.length) {
      rail.innerHTML = segments
        .map(() => '<span class="dl__seg"></span>')
        .join("");
    }
    [...rail.children].forEach((seg, index) => {
      const data = segments[index];
      seg.style.setProperty("--w", String(Math.max(0.01, data.weight)));
      seg.style.setProperty("--fill", data.fill.toFixed(1));
      seg.classList.toggle("is-live", download.status === "downloading" && data.live);
    });

    const speedBox = $(".dl__speed", row);
    speedBox.classList.remove("is-done", "is-bad");
    const [value, unit] = speedFor(download);
    $("strong", speedBox).textContent = value;
    $("span", speedBox).textContent = unit;
    if (download.status === "completed") speedBox.classList.add("is-done");
    if (["error", "cancelled"].includes(download.status)) speedBox.classList.add("is-bad");

    if (row.dataset.actionsFor !== download.status) {
      $(".dl__actions", row).innerHTML = rowActions(download);
      row.dataset.actionsFor = download.status;
    }
  }

  function rowActions(download) {
    const id = escapeHtml(download.id);
    const buttons = [];
    const add = (action, icon, label, extra = "") =>
      buttons.push(
        `<button class="icon-btn ${extra}" data-action="${action}" data-id="${id}" title="${escapeHtml(label)}" aria-label="${escapeHtml(label)}"><svg class="icon"><use href="#${icon}"/></svg></button>`
      );
    add("inspect", "i-graph", "Inspect download");
    if (download.status === "completed") {
      add("open", "i-open", "Open file", "icon-btn--go");
      add("reveal", "i-folder", "Show in folder");
    } else if (["error", "cancelled"].includes(download.status)) {
      add("retry", "i-retry", "Try again", "icon-btn--go");
    } else if (["paused", "queued"].includes(download.status)) {
      add("resume", "i-play", "Resume download", "icon-btn--go");
    } else if (download.status === "pausing") {
      add("pause", "i-pause", "Letting go…");
    } else {
      add("pause", "i-pause", "Pause download");
    }
    add("remove", "i-trash", "Remove from hoard", "icon-btn--danger");
    return buttons.join("");
  }

  function updateEmpty(visible) {
    const empty = byId("emptyState");
    const list = byId("downloadList");
    const button = byId("emptyNewBtn");
    const title = byId("emptyTitle");
    const text = byId("emptyText");

    const isEmpty = visible.length === 0 && state.sniffing.length === 0;
    empty.hidden = !isEmpty;
    list.hidden = visible.length === 0;

    if (!isEmpty) {
      button.dataset.mode = "new";
      button.innerHTML = '<svg class="icon"><use href="#i-download"/></svg> grab your first link';
      return;
    }

    if (state.downloads.length === 0) {
      title.textContent = "nothing in the hoard yet";
      text.textContent = "paste a link and i'll split it into hands. big files, small files, weird little files — all welcome.";
      button.dataset.mode = "new";
      button.innerHTML = '<svg class="icon"><use href="#i-download"/></svg> grab your first link';
    } else {
      title.textContent = "no files in this drawer";
      text.textContent = state.search.trim()
        ? "no matches for that. try another word, or shake the search box empty."
        : "this drawer is empty. try another one — or grab something new.";
      button.dataset.mode = "clear";
      button.innerHTML = '<svg class="icon"><use href="#i-close"/></svg> clear filters';
    }
  }

  /* ----------------------------------------------------------
     details
     ---------------------------------------------------------- */
  function openDetail(id) {
    const download = byId2(id);
    if (!download) return;
    state.selectedId = id;
    updateDetail(download);
    openModal("detailOverlay");
  }

  function updateDetail(download) {
    const ext = extensionOf(download.file_name) || (download.torrent ? "tor" : "");
    const badge = byId("detailIcon");
    badge.dataset.ext = ext.toLowerCase();
    badge.textContent = (ext || "FILE").slice(0, 5).toUpperCase();

    byId("detailName").textContent = download.file_name;
    byId("detailHost").textContent = download.torrent && String(download.url || "").startsWith("magnet:") ? "magnet / p2p" : hostOf(download.url);
    const pill = byId("detailStatus");
    pill.className = `pill pill--${download.status}`;
    pill.textContent = statusLabels[download.status] || download.status;
    byId("detailBadge").textContent =
      download.status === "downloading"
        ? `${Math.round(percentOf(download))}%`
        : statusLabels[download.status] || "inspect";

    const history = state.speedHistory.get(download.id) || [download.speed_bps || 0];
    const peak = Math.max(...history, 0);
    byId("chartMeta").textContent = `${formatSpeed(download.speed_bps || 0)} now · ${formatSpeed(peak)} peak`;
    drawSpeedChart(byId("speedCanvas"), history);

    const blocks = download.blocks || [];
    if (blocks.length) {
      byId("mapMeta").textContent = `${blocks.length} segments · ${download.connections} hand${download.connections === 1 ? "" : "s"}`;
    } else if (download.torrent) {
      byId("mapMeta").textContent = `BitTorrent transfer · ${download.connections} peer${download.connections === 1 ? "" : "s"}`;
    } else if (download.external) {
      byId("mapMeta").textContent = "yt-dlp media stream";
    } else {
      byId("mapMeta").textContent = "waiting for the server";
    }

    const map = byId("fileMap");
    if (!blocks.length) {
      if (download.external || download.torrent) {
        const fill = download.status === "completed" ? 100 : percentOf(download);
        let cls = "";
        if (fill >= 99.9 || download.status === "completed") cls = "is-done";
        else if (["error", "cancelled"].includes(download.status)) cls = "is-bad";
        else if (download.status === "paused" || download.status === "pausing") cls = "is-paused";
        else if (fill > 0 || download.status === "downloading") cls = "is-active";
        map.innerHTML = `<span class="map-block ${cls}" style="--w:1;--fill:${fill.toFixed(1)}" title="${Math.round(fill)}%"></span>`;
      } else {
        map.innerHTML = '<div class="detail-empty">no segments yet — wisp is still sniffing the server.</div>';
      }
    } else {
      map.innerHTML = blocks
        .map((block) => {
          const capacity = block.end - block.start;
          const fill = capacity
            ? Math.max(0, Math.min(100, ((block.cursor - block.start) / capacity) * 100))
            : 100;
          let cls = "";
          if (fill >= 99.9) cls = "is-done";
          else if (["error", "cancelled"].includes(download.status)) cls = "is-bad";
          else if (download.status === "paused" || download.status === "pausing") cls = "is-paused";
          else if (fill > 0) cls = "is-active";
          return `<span class="map-block ${cls}" style="--w:${Math.max(1, capacity)};--fill:${fill.toFixed(1)}" title="${bytesRange(block)}"></span>`;
        })
        .join("");
    }

    const facts = [
      ["status", statusLabels[download.status] || download.status, ""],
      ["size", humanBytes(download.total_bytes)],
      ["on disk", `${humanBytes(download.downloaded)} · ${Math.round(percentOf(download))}%`],
      ["hands", String(download.connections)],
      ["resumable", download.resumable ? "yes — safe to pause" : "no — this server is stubborn", download.resumable ? "is-good" : "is-bad"],
      ["saved to", download.save_path],
      ["started", formatWhen(download.created_at)],
      ["finished", download.completed_at ? formatWhen(download.completed_at) : "not yet"],
    ];
    if (download.error) facts.push(["last error", download.error, "is-bad"]);
    byId("detailFacts").innerHTML = facts
      .map(([term, value, cls]) => `<div><dt>${escapeHtml(term)}</dt><dd class="${cls}">${escapeHtml(value)}</dd></div>`)
      .join("");

    const link = byId("detailUrl");
    link.textContent = download.url;
    link.href = download.url;
    byId("detailActions").innerHTML = detailActions(download);
  }

  function detailActions(download) {
    const id = escapeHtml(download.id);
    const buttons = [];
    const add = (action, icon, label, variant = "") =>
      buttons.push(
        `<button class="btn ${variant}" data-action="${action}" data-id="${id}"><svg class="icon"><use href="#${icon}"/></svg> ${escapeHtml(label)}</button>`
      );

    if (download.status === "completed") {
      add("open", "i-open", "open file", "btn--primary");
      add("reveal", "i-folder", "show in folder", "btn--ghost");
      add("remove", "i-trash", "toss the card", "btn--ghost");
    } else if (download.status === "error" || download.status === "cancelled") {
      add("retry", "i-retry", "try again", "btn--primary");
      add("remove", "i-trash", "delete partial", "btn--ghost");
    } else if (download.status === "paused" || download.status === "queued") {
      add("resume", "i-play", "resume", "btn--primary");
      add("remove", "i-trash", "delete partial", "btn--ghost");
    } else if (download.status === "pausing") {
      add("pause", "i-pause", "letting go…", "btn--ghost");
    } else {
      add("pause", "i-pause", "pause", "btn--primary");
      add("remove", "i-trash", "stop & delete", "btn--ghost");
    }
    return buttons.join("");
  }

  function drawSpeedChart(canvas, values) {
    const prep = prepCanvas(canvas);
    if (!prep) return;
    const { ctx, w, h } = prep;
    const data = values.length ? values.slice(-70) : [0];
    const max = Math.max(...data, 1);
    const gap = 2;
    const barW = Math.max(2, (w - gap * (data.length - 1)) / data.length);

    ctx.strokeStyle = state.prefs.dark ? "rgba(195, 166, 223, .16)" : "rgba(106, 47, 160, .18)";
    ctx.lineWidth = 1;
    for (let y = 0; y <= h; y += 24) {
      ctx.beginPath();
      ctx.moveTo(0, y + 0.5);
      ctx.lineTo(w, y + 0.5);
      ctx.stroke();
    }

    data.forEach((value, index) => {
      const barH = Math.max(1, (value / max) * (h - 6));
      const x = Math.round(index * (barW + gap));
      const y = Math.round(h - barH);
      ctx.fillStyle = index === data.length - 1 ? "#ff4fa0" : "#c8ff64";
      ctx.fillRect(x, y, Math.max(1, Math.floor(barW)), Math.ceil(barH));
      if (barH > 4) {
        ctx.strokeStyle = "#2f0a44";
        ctx.lineWidth = 1;
        ctx.strokeRect(x + 0.5, y + 0.5, Math.max(0, Math.floor(barW) - 1), Math.ceil(barH) - 1);
      }
    });
  }

  function drawGlobalSpark() {
    const canvas = byId("globalSpark");
    if (!canvas) return;
    const prep = prepCanvas(canvas);
    if (!prep) return;
    const { ctx, w, h } = prep;
    const values = state.globalSpeeds.slice(-48);
    while (values.length < 12) values.unshift(0);
    const max = Math.max(...values, 1);
    const gap = 2;
    const barW = Math.max(2, (w - gap * (values.length - 1)) / values.length);
    values.forEach((value, index) => {
      const barH = Math.max(1, (value / max) * (h - 8));
      const x = Math.round(index * (barW + gap));
      ctx.fillStyle = index === values.length - 1 ? "#ff4fa0" : "#b57ae8";
      ctx.fillRect(x, Math.round(h - barH), Math.max(1, Math.floor(barW)), Math.ceil(barH));
    });
  }

  function prepCanvas(canvas) {
    const rect = canvas.getBoundingClientRect();
    if (!rect.width || !rect.height) return null;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const width = Math.floor(rect.width);
    const height = Math.floor(rect.height);
    const targetW = Math.floor(width * dpr);
    const targetH = Math.floor(height * dpr);
    if (canvas.width !== targetW || canvas.height !== targetH) {
      canvas.width = targetW;
      canvas.height = targetH;
    }
    const ctx = canvas.getContext("2d");
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, width, height);
    return { ctx, w: width, h: height };
  }

  function sampleSpeeds() {
    const now = performance.now();
    if (now - state.lastSampleAt < 380) return;
    state.lastSampleAt = now;

    for (const download of state.downloads) {
      let history = state.speedHistory.get(download.id);
      if (!history) {
        history = [];
        state.speedHistory.set(download.id, history);
      }
      history.push(Math.max(0, download.speed_bps || 0));
      if (history.length > 80) history.shift();
    }

    const total = state.downloads
      .filter((d) => ["connecting", "downloading"].includes(d.status))
      .reduce((sum, d) => sum + (d.speed_bps || 0), 0);
    state.globalSpeeds.push(total);
    if (state.globalSpeeds.length > 60) state.globalSpeeds.shift();
    drawGlobalSpark();
  }

  function tickSample() {
    if (IS_TAURI) return; // the engine's events already drive the render
    sampleSpeeds();
    drawGlobalSpark();
    if (state.selectedId) {
      const download = byId2(state.selectedId);
      if (download) updateDetail(download);
    }
  }

  /* ----------------------------------------------------------
     transitions, toast, confetti
     ---------------------------------------------------------- */
  function detectTransitions() {
    if (!state.primed) {
      for (const download of state.downloads) state.statuses.set(download.id, download.status);
      return;
    }

    for (const download of state.downloads) {
      const previous = state.statuses.get(download.id);
      if (previous && previous !== download.status) {
        if (download.status === "completed") {
          toast("landed in the hoard", download.file_name, "good", download.id);
          if (state.prefs.confetti) celebrate();
          happyMascot("done");
        } else if (download.status === "error") {
          toast("that one bit me", download.error || download.file_name, "bad", download.id);
          happyMascot("bad");
        }
      }
      state.statuses.set(download.id, download.status);
    }

    const alive = new Set(state.downloads.map((d) => d.id));
    for (const id of state.statuses.keys()) {
      if (!alive.has(id)) state.statuses.delete(id);
    }
  }

  function celebrate() {
    const layer = byId("fxLayer");
    if (!layer) return;
    const colors = ["", "confetti--lime", "confetti--cyan", "confetti--yellow"];
    for (let i = 0; i < 18; i += 1) {
      const bit = document.createElement("i");
      bit.className = `confetti ${colors[i % colors.length]}`;
      bit.style.left = `${48 + Math.random() * 6}%`;
      bit.style.top = `${52 + Math.random() * 12}%`;
      bit.style.setProperty("--dx", `${(Math.random() - 0.5) * 420}px`);
      bit.style.setProperty("--dy", `${-120 - Math.random() * 240}px`);
      bit.style.setProperty("--rot", `${Math.random() * 540 - 270}deg`);
      bit.style.setProperty("--dur", `${0.9 + Math.random() * 0.6}s`);
      bit.style.setProperty("--delay", `${Math.random() * 0.12}s`);
      layer.appendChild(bit);
      window.setTimeout(() => bit.remove(), 1800);
    }
  }

  function toast(title, message, kind = "info", downloadId = null) {
    const container = byId("toasts");
    const node = document.createElement("div");
    node.className = "toast";
    if (downloadId) node.style.cursor = "pointer";
    const iconClass = kind === "bad" ? "toast__icon--bad" : kind === "info" ? "toast__icon--info" : "";
    const icon = kind === "bad" ? "i-alert" : kind === "good" ? "i-check" : "i-sparkle";
    node.innerHTML = `
      <span class="toast__icon ${iconClass}"><svg class="icon"><use href="#${icon}"/></svg></span>
      <div class="toast__body"><b>${escapeHtml(title)}</b><span>${escapeHtml(message)}</span></div>
      <button class="toast__close" aria-label="Dismiss"><svg class="icon"><use href="#i-x"/></svg></button>
      <i class="toast__bar"></i>
    `;
    const dismiss = () => {
      if (node.classList.contains("is-out")) return;
      node.classList.add("is-out");
      window.setTimeout(() => node.remove(), 240);
    };
    $(".toast__close", node).addEventListener("click", (event) => {
      event.stopPropagation();
      dismiss();
    });
    node.addEventListener("click", () => {
      if (downloadId) openDetail(downloadId);
      dismiss();
    });
    container.appendChild(node);
    while (container.children.length > 4) container.firstElementChild.remove();
    window.setTimeout(dismiss, 4600);
  }

  /* ----------------------------------------------------------
     mascot
     ---------------------------------------------------------- */
  const mascotLines = {
    idle: [
      "nothing's downloading. suspicious.",
      "the hoard is quiet… too quiet.",
      "i could fetch something for you. just saying.",
      "pixel dust is settling. comfy.",
    ],
    active: [
      "mmhm. more bytes. MORE.",
      "look at all those hands go!",
      "one wisp, many hands. that's me.",
      "i'm knitting a file out of little threads.",
    ],
    done: [
      "ooh! shiny. open it?",
      "landed perfectly. i'm amazing.",
      "another one for the hoard. ♡",
      "i barely broke a sweat. pixel sweat.",
    ],
    bad: [
      "one of the links bit me. rude.",
      "that server lied to me.",
      "i'll try again. probably.",
      "trouble in the wires. inspect it?",
    ],
    pat: [
      "pat pat. +1 luck for the next download.",
      "hey!! i'm working here. ...okay, more pats.",
      "purr. er, i mean. downloading.",
      "soft hands only. the internet is sharp.",
    ],
  };

  function currentMood() {
    if (state.downloads.some((d) => d.status === "error")) return "bad";
    if (state.downloads.some((d) => ["connecting", "downloading"].includes(d.status))) return "active";
    if (state.downloads.some((d) => d.status === "completed" && sameDay(d.completed_at, Date.now())))
      return "done";
    return "idle";
  }

  function updateMascotLine(force) {
    if (!state.prefs.mascot) return;
    const mood = currentMood();
    if (!force && mood === state.mascotMood && state.mascotTimer > 0) {
      state.mascotTimer -= 1;
      if (state.mascotTimer > 0) return;
    }
    state.mascotMood = mood;
    state.mascotTimer = 2;
    const pool = mascotLines[mood] || mascotLines.idle;
    const bubble = $(".mascot-card__bubble");
    if (!bubble) return;
    bubble.textContent = pool[Math.floor(Math.random() * pool.length)];
  }

  function happyMascot(mood) {
    const card = byId("mascotBtn");
    const sprite = byId("mascotSprite");
    if (!card || !sprite) return;
    if (mood === "done") {
      sprite.src = "assets/wisteria-happy.webp";
      window.setTimeout(() => {
        sprite.src = "assets/wisteria.webp";
      }, 2400);
    }
    card.classList.add("is-bounce");
    window.setTimeout(() => card.classList.remove("is-bounce"), 700);
    if (state.prefs.mascot) {
      const pool = mascotLines[mood === "done" ? "done" : "bad"];
      $(".mascot-card__bubble").textContent = pool[0];
    }
  }

  function patMascot() {
    const card = byId("mascotBtn");
    const sprite = byId("mascotSprite");
    card.classList.add("is-bounce");
    window.setTimeout(() => card.classList.remove("is-bounce"), 700);
    if (sprite) {
      sprite.src = "assets/wisteria-happy.webp";
      window.setTimeout(() => {
        sprite.src = "assets/wisteria.webp";
      }, 1500);
    }
    if (state.prefs.mascot) {
      const pool = mascotLines.pat;
      $(".mascot-card__bubble").textContent = pool[Math.floor(Math.random() * pool.length)];
      state.mascotMood = "pat";
      state.mascotTimer = 2;
    }
    if (state.prefs.confetti) {
      const layer = byId("fxLayer");
      for (let i = 0; i < 8; i += 1) {
        const heart = document.createElement("i");
        heart.className = "confetti";
        heart.style.left = `${38 + Math.random() * 24}%`;
        heart.style.top = `${76 + Math.random() * 8}%`;
        heart.style.setProperty("--dx", `${(Math.random() - 0.5) * 170}px`);
        heart.style.setProperty("--dy", `${-70 - Math.random() * 110}px`);
        heart.style.setProperty("--dur", `${0.8 + Math.random() * 0.5}s`);
        layer.appendChild(heart);
        window.setTimeout(() => heart.remove(), 1400);
      }
    }
  }

  /* ----------------------------------------------------------
     actions
     ---------------------------------------------------------- */
  async function handleAction(action, id) {
    const download = byId2(id);
    if (!download && action !== "open-folder") return;

    try {
      if (action === "inspect") {
        openDetail(id);
        return;
      }
      if (action === "pause") {
        await pauseDownload(id);
        return;
      }
      if (action === "resume") {
        await resumeDownload(id);
        toast("back to it", `${download.file_name} is moving again.`, "info");
        return;
      }
      if (action === "retry") {
        await retryDownload(id);
        toast("one more go", `${download.file_name} is trying again.`, "info");
        return;
      }
      if (action === "open") {
        await openDownload(download);
        return;
      }
      if (action === "reveal") {
        await revealDownload(download);
        return;
      }
      if (action === "remove") {
        askRemove(download);
      }
    } catch (error) {
      toast("that didn't work", friendlyError(error), "bad");
    }
  }

  async function pauseDownload(id) {
    if (IS_TAURI) {
      await invoke("pause_download", { id });
    } else {
      const download = byId2(id);
      if (download && ["downloading", "connecting"].includes(download.status)) {
        download.status = "paused";
        download.speed_bps = 0;
        render();
      }
    }
  }

  async function resumeDownload(id) {
    if (IS_TAURI) {
      await invoke("resume_download", { id });
    } else {
      const download = byId2(id);
      if (download) {
        download.status = "downloading";
        download.error = null;
        download.speed_bps = demoRate(download);
        render();
      }
    }
  }

  async function retryDownload(id) {
    if (IS_TAURI) {
      await invoke("retry_download", { id });
    } else {
      const download = byId2(id);
      if (download) {
        for (const block of download.blocks) block.cursor = block.start;
        download.downloaded = 0;
        download.completed_at = null;
        download.error = null;
        download.status = "downloading";
        download.speed_bps = demoRate(download);
        render();
      }
    }
  }

  async function openDownload(download) {
    if (IS_TAURI) {
      await invoke("open_download", { id: download.id });
    } else {
      toast("preview mode", `in the real app this would open ${download.file_name}.`, "info");
    }
  }

  async function revealDownload(download) {
    if (IS_TAURI) {
      await invoke("reveal_download", { id: download.id });
    } else {
      toast("preview mode", "the desktop app would open Explorer right here.", "info");
    }
  }

  async function openDownloadsFolder() {
    try {
      if (IS_TAURI) {
        await invoke("open_downloads_folder");
      } else {
        toast("preview mode", "the desktop app would open your downloads folder.", "info");
      }
    } catch (error) {
      toast("couldn't open that folder", friendlyError(error), "bad");
    }
  }

  async function pickFolder(input) {
    try {
      if (IS_TAURI) {
        const start = input.value.trim() || state.settings.default_folder;
        const picked = await invoke("pick_folder", { start: start || null });
        if (picked) input.value = picked;
      } else {
        input.value = state.settings.default_folder;
        toast("preview mode", "the folder picker is a desktop-only thing.", "info");
      }
    } catch (error) {
      toast("folder picker tripped", friendlyError(error), "bad");
    }
  }

  function askRemove(download) {
    state.pendingRemoveId = download.id;
    byId("confirmName").textContent = download.file_name;
    const copy = byId("confirmCopy");
    if (download.status === "completed") {
      copy.textContent = "this only removes the card from the hoard. the actual file stays safe on your disk.";
    } else if (["connecting", "downloading", "pausing"].includes(download.status)) {
      copy.textContent = "this stops the hands and deletes the partial file. no take-backs.";
    } else {
      copy.textContent = "this deletes the partial file from your disk. no take-backs.";
    }
    openModal("confirmOverlay");
  }

  async function confirmRemove() {
    const id = state.pendingRemoveId;
    if (!id) return;
    const download = byId2(id);
    byId("confirmRemove").disabled = true;
    try {
      if (IS_TAURI) {
        await invoke("remove_download", { id });
      } else {
        state.downloads = state.downloads.filter((d) => d.id !== id);
      }
      if (state.selectedId === id) closeModal("detailOverlay", false);
      closeModal("confirmOverlay", false);
      render();
      toast("tossed it", download ? download.file_name : "gone from the hoard.", "info");
    } catch (error) {
      toast("couldn't remove that", friendlyError(error), "bad");
    } finally {
      byId("confirmRemove").disabled = false;
      state.pendingRemoveId = null;
    }
  }

  async function clearCompleted() {
    try {
      if (IS_TAURI) {
        await invoke("clear_completed");
      } else {
        state.downloads = state.downloads.filter((d) => d.status !== "completed");
      }
      render();
      toast("swept up", "finished cards cleared. the files are still on disk.", "info");
    } catch (error) {
      toast("couldn't sweep", friendlyError(error), "bad");
    }
  }

  /* ----------------------------------------------------------
     add + settings forms
     ---------------------------------------------------------- */
  function openAdd() {
    const overlay = byId("addOverlay");
    byId("addError").hidden = true;
    const folder = byId("folderInput");
    if (!folder.value.trim()) folder.value = state.settings.default_folder || "";
    const slider = byId("connInput");
    slider.value = String(state.settings.connections || 8);
    byId("connLabel").textContent = slider.value;
    openModal("addOverlay");
    window.setTimeout(() => byId("urlInput").focus(), 80);
  }

  async function submitAdd(event) {
    event.preventDefault();
    const url = byId("urlInput").value.trim();
    const folder = byId("folderInput").value.trim();
    const connections = Number(byId("connInput").value) || 8;
    const errorBox = byId("addError");
    const submit = byId("addSubmit");
    errorBox.hidden = true;

    if (!url) {
      errorBox.textContent = "paste a link first. i can't download a vibe.";
      errorBox.hidden = false;
      byId("urlInput").focus();
      return;
    }

    const original = submit.innerHTML;
    submit.disabled = true;
    submit.innerHTML = '<svg class="icon spin"><use href="#i-retry"/></svg> sniffing…';

    try {
      if (IS_TAURI) {
        await invoke("add_download", {
          url,
          folder: folder || null,
          connections,
        });
      } else {
        await demoAdd(url, folder || state.settings.default_folder, connections);
      }
      byId("urlInput").value = "";
      byId("addOverlay").hidden = true;
      state.filter = "all";
      state.search = "";
      byId("searchInput").value = "";
      render();
      toast("link grabbed", "wisp is sniffing the server and splitting it up.", "info");
    } catch (error) {
      errorBox.textContent = friendlyError(error);
      errorBox.hidden = false;
    } finally {
      submit.disabled = false;
      submit.innerHTML = original;
    }
  }

  function openSettings() {
    byId("settingsError").hidden = true;
    byId("settingsFolder").value = state.settings.default_folder || "";
    byId("settingsConn").value = String(state.settings.connections || 8);
    byId("settingsConnLabel").textContent = byId("settingsConn").value;
    byId("toggleMascot").checked = state.prefs.mascot;
    byId("toggleConfetti").checked = state.prefs.confetti;
    byId("toggleDark").checked = state.prefs.dark;
    if (IS_TAURI) {
      invoke("get_bridge_port").then((port) => {
        byId("bridgePortLabel").textContent = port ? `127.0.0.1:${port}` : "not running";
      }).catch(() => {});
      invoke("get_autostart").then((enabled) => {
        const el = byId("toggleAutostart");
        if (el) el.checked = Boolean(enabled);
      }).catch(() => {});
    }
    openModal("settingsOverlay");
  }

  async function submitSettings(event) {
    event.preventDefault();
    const errorBox = byId("settingsError");
    const submit = byId("settingsSave");
    errorBox.hidden = true;

    const next = {
      default_folder: byId("settingsFolder").value.trim(),
      connections: Number(byId("settingsConn").value) || 8,
    };
    if (!next.default_folder) {
      errorBox.textContent = "pick a folder first — files need somewhere to land.";
      errorBox.hidden = false;
      return;
    }

    const original = submit.innerHTML;
    submit.disabled = true;
    submit.innerHTML = '<svg class="icon spin"><use href="#i-retry"/></svg> saving…';

    try {
      if (IS_TAURI) {
        state.settings = await invoke("save_settings", { settings: next });
      } else {
        state.settings = next;
      }
      state.prefs.mascot = byId("toggleMascot").checked;
      state.prefs.confetti = byId("toggleConfetti").checked;
      state.prefs.dark = byId("toggleDark").checked;
      savePrefs();
      applyPrefs();
      closeModal("settingsOverlay", false);
      syncFolderInputs(true);
      toast("settings saved", "the hoard is configured.", "good");
    } catch (error) {
      errorBox.textContent = friendlyError(error);
      errorBox.hidden = false;
    } finally {
      submit.disabled = false;
      submit.innerHTML = original;
    }
  }

  async function pasteLink() {
    try {
      const text = await navigator.clipboard.readText();
      if (text) {
        byId("urlInput").value = text.trim();
        byId("urlInput").focus();
      }
    } catch {
      byId("urlInput").focus();
      toast("clipboard is shy", "paste it yourself with ctrl+v.", "info");
    }
  }

  function syncFolderInputs(force) {
    const folder = byId("folderInput");
    const settingsFolder = byId("settingsFolder");
    if (folder && (force || !folder.value.trim())) folder.value = state.settings.default_folder || "";
    if (settingsFolder && (force || !settingsFolder.value.trim()))
      settingsFolder.value = state.settings.default_folder || "";
  }

  /* ----------------------------------------------------------
     demo mode
     ---------------------------------------------------------- */
  function demoSeed() {
    const now = Date.now();
    const rows = [
      {
        id: "demo-ubuntu",
        file_name: "ubuntu-26.04-desktop-amd64.iso",
        url: "https://releases.ubuntu.com/26.04/ubuntu-26.04-desktop-amd64.iso",
        save_path: "C:\\Users\\KURIZU\\Downloads\\ubuntu-26.04-desktop-amd64.iso",
        total_bytes: 5_298_765_824,
        links: 12,
        speed: 23_400_000,
        downloaded: 2_024_000_000,
        status: "downloading",
        content_type: "application/x-iso9660-image",
      },
      {
        id: "demo-ost",
        file_name: "spirited-away-ost-flac.zip",
        url: "https://cdn.example.org/music/spirited-away-ost-flac.zip",
        save_path: "C:\\Users\\KURIZU\\Downloads\\spirited-away-ost-flac.zip",
        total_bytes: 862_452_736,
        links: 8,
        speed: 6_100_000,
        downloaded: 548_000_000,
        status: "downloading",
        content_type: "application/zip",
      },
      {
        id: "demo-wisteria",
        file_name: "wisteria-rig-v3.blend",
        url: "https://files.kurizu.dev/wisteria/wisteria-rig-v3.blend",
        save_path: "C:\\Users\\KURIZU\\Downloads\\wisteria-rig-v3.blend",
        total_bytes: 184_549_376,
        links: 4,
        speed: 0,
        downloaded: 62_400_000,
        status: "paused",
        content_type: "application/octet-stream",
      },
      {
        id: "demo-loop",
        file_name: "pixel-daydream-loop.mp4",
        url: "https://kurizu.carrd.co/assets/pixel-daydream-loop.mp4",
        save_path: "C:\\Users\\KURIZU\\Downloads\\pixel-daydream-loop.mp4",
        total_bytes: 88_080_384,
        links: 6,
        speed: 0,
        downloaded: 88_080_384,
        status: "completed",
        content_type: "video/mp4",
        completed_at: now - 1000 * 60 * 34,
      },
      {
        id: "demo-gguf",
        file_name: "Qwen3.8-27B-Q4_K_M.gguf",
        url: "https://huggingface.co/lmstudio-community/Qwen3.8-27B-GGUF/resolve/main/Qwen3.8-27B-Q4_K_M.gguf",
        save_path: "C:\\Users\\KURIZU\\Downloads\\Qwen3.8-27B-Q4_K_M.gguf",
        total_bytes: 16_492_000_000,
        links: 8,
        speed: 0,
        downloaded: 2_148_000_000,
        status: "error",
        error: "the server answered 503 instead of a byte range",
        content_type: "application/octet-stream",
      },
    ];

    return rows.map((row, index) => {
      const blocks = demoBlocks(row.total_bytes, row.downloaded, row.links);
      const downloaded = blocks.reduce(
        (sum, block) => sum + Math.max(0, block.cursor - block.start),
        0
      );
      return {
        id: row.id,
        url: row.url,
        file_name: row.file_name,
        save_path: row.save_path,
        total_bytes: row.total_bytes,
        downloaded: row.status === "completed" ? row.total_bytes : downloaded,
        status: row.status,
        connections: row.links,
        resumable: true,
        content_type: row.content_type,
        created_at: now - (index + 1) * 1000 * 60 * 4,
        completed_at: row.completed_at || null,
        error: row.error || null,
        blocks,
        speed_bps: row.status === "downloading" ? row.speed : 0,
        _rate: row.speed,
      };
    });
  }

  function demoBlocks(total, downloaded, connections) {
    const count = Math.max(8, Math.min(20, connections + 4));
    const size = Math.ceil(total / count);
    const share = total ? downloaded / total : 0;
    const blocks = [];
    for (let i = 0; i < count; i += 1) {
      const start = i * size;
      if (start >= total) break;
      const end = Math.min(total, start + size);
      const capacity = end - start;
      // Stagger the fills a little so the file map looks alive.
      const factor = Math.max(0, Math.min(1, share * (0.72 + (i % 5) * 0.08)));
      blocks.push({ start, end, cursor: start + Math.round(capacity * factor) });
    }
    return blocks;
  }

  function demoTick() {
    let changed = false;
    const now = Date.now();
    for (const download of state.downloads) {
      if (download.status !== "downloading") continue;
      const budget = (download.speed_bps || download._rate || 4_000_000) * 0.66;
      const open = download.blocks.filter((block) => block.cursor < block.end);
      if (!open.length) {
        download.status = "completed";
        download.completed_at = now;
        download.downloaded = download.total_bytes;
        download.speed_bps = 0;
        changed = true;
        continue;
      }
      const perBlock = budget / open.length;
      for (const block of open) {
        block.cursor = Math.min(block.end, block.cursor + perBlock);
      }
      download.downloaded = download.blocks.reduce(
        (sum, block) => sum + Math.max(0, block.cursor - block.start),
        0
      );
      download.speed_bps = Math.max(
        540_000,
        (download._rate || 4_000_000) * (0.82 + Math.random() * 0.38)
      );
      if (download.downloaded >= download.total_bytes) {
        download.status = "completed";
        download.completed_at = now;
        download.downloaded = download.total_bytes;
        download.speed_bps = 0;
      }
      changed = true;
    }
    if (changed) render();
  }

  async function demoAdd(url, folder, connections) {
    await new Promise((resolve) => window.setTimeout(resolve, 620));
    let parsed;
    try {
      parsed = new URL(url.includes("://") ? url : `https://${url}`);
    } catch {
      throw new Error("that does not look like a link");
    }
    const clean = parsed.pathname.split("/").filter(Boolean).pop();
    const name = clean && clean.includes(".") ? decodeURIComponent(clean) : `mystery-file-${++state.demoCounter}.zip`;
    const total = Math.floor(45 * 1024 * 1024 + Math.random() * 700 * 1024 * 1024);
    const speed = 3_000_000 + Math.random() * 22_000_000;
    const blocks = demoBlocks(total, 0, Math.min(16, connections));
    state.downloads.unshift({
      id: `demo-${Date.now()}`,
      url: parsed.href,
      file_name: name,
      save_path: `${folder}\\${name}`,
      total_bytes: total,
      downloaded: 0,
      status: "downloading",
      connections,
      resumable: true,
      content_type: "application/octet-stream",
      created_at: Date.now(),
      completed_at: null,
      error: null,
      blocks,
      speed_bps: speed,
      _rate: speed,
    });
    render();
  }

  function demoRate(download) {
    return 2_000_000 + Math.random() * 20_000_000;
  }

  /* ----------------------------------------------------------
     UI plumbing
     ---------------------------------------------------------- */
  function bindStaticEvents() {
    byId("newDownloadBtn").addEventListener("click", openAdd);
    byId("emptyNewBtn").addEventListener("click", () => {
      if (byId("emptyNewBtn").dataset.mode === "clear") {
        state.filter = "all";
        state.search = "";
        byId("searchInput").value = "";
        render();
      } else {
        openAdd();
      }
    });
    byId("settingsBtn").addEventListener("click", openSettings);
    byId("settingsBtn2").addEventListener("click", openSettings);
    byId("themeBtn").addEventListener("click", () => {
      state.prefs.dark = !state.prefs.dark;
      savePrefs();
      applyPrefs();
    });
    byId("toggleDark").addEventListener("change", (event) => {
      state.prefs.dark = event.target.checked;
      savePrefs();
      applyPrefs();
    });
    byId("toggleAutostart").addEventListener("change", async (event) => {
      if (!IS_TAURI) return;
      try {
        const res = await invoke("set_autostart", { enabled: event.target.checked });
        event.target.checked = Boolean(res);
      } catch (error) {
        event.target.checked = !event.target.checked;
        toast("startup toggle failed", friendlyError(error), "bad");
      }
    });
    byId("mascotBtn").addEventListener("click", patMascot);
    byId("openFolderBtn").addEventListener("click", openDownloadsFolder);
    byId("openFolderBtn2").addEventListener("click", openDownloadsFolder);
    byId("settingsOpenFolderBtn").addEventListener("click", openDownloadsFolder);
    byId("clearDoneBtn").addEventListener("click", clearCompleted);
    byId("addForm").addEventListener("submit", submitAdd);
    byId("settingsForm").addEventListener("submit", submitSettings);
    byId("pasteBtn").addEventListener("click", pasteLink);
    byId("browseBtn").addEventListener("click", () => pickFolder(byId("folderInput")));
    byId("settingsBrowseBtn").addEventListener("click", () => pickFolder(byId("settingsFolder")));
    byId("confirmRemove").addEventListener("click", confirmRemove);
    byId("copyUrlBtn").addEventListener("click", copySourceUrl);

    byId("connInput").addEventListener("input", (event) => {
      byId("connLabel").textContent = event.target.value;
    });
    byId("settingsConn").addEventListener("input", (event) => {
      byId("settingsConnLabel").textContent = event.target.value;
    });
    byId("searchInput").addEventListener("input", (event) => {
      state.search = event.target.value;
      render();
    });

    $$(".nav__item").forEach((item) => {
      item.addEventListener("click", () => {
        state.filter = item.dataset.filter || "all";
        render();
      });
    });

    byId("downloadList").addEventListener("click", (event) => {
      const actionButton = event.target.closest("[data-action]");
      if (actionButton) {
        event.stopPropagation();
        handleAction(actionButton.dataset.action, actionButton.dataset.id);
        return;
      }
      const row = event.target.closest(".dl");
      if (row) openDetail(row.dataset.id);
    });

    byId("downloadList").addEventListener("keydown", (event) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      const row = event.target.closest(".dl");
      if (!row) return;
      event.preventDefault();
      openDetail(row.dataset.id);
    });

    byId("detailActions").addEventListener("click", (event) => {
      const button = event.target.closest("[data-action]");
      if (button) handleAction(button.dataset.action, button.dataset.id);
    });

    $$("[data-close]").forEach((button) => {
      button.addEventListener("click", () => closeModal(button.dataset.close));
    });
    $$(".overlay").forEach((overlay) => {
      overlay.addEventListener("mousedown", (event) => {
        if (event.target === overlay) closeModal(overlay.id);
      });
    });

    $$("[data-win]").forEach((button) => {
      button.addEventListener("click", async () => {
        if (!appWindow) {
          toast("preview mode", "window controls wake up inside the desktop app.", "info");
          return;
        }
        try {
          if (button.dataset.win === "minimize") await appWindow.minimize();
          if (button.dataset.win === "maximize") await appWindow.toggleMaximize();
          if (button.dataset.win === "close") await appWindow.close();
        } catch {
          /* window gone already */
        }
      });
    });

    // The data attribute only covers the element it sits on, not its text
    // children, so fill the gaps for a reliably draggable titlebar.
    const titlebar = $(".titlebar");
    if (titlebar && appWindow) {
      titlebar.addEventListener("mousedown", async (event) => {
        if (event.button !== 0) return;
        if (event.target.closest("button, input, a")) return;
        if (event.target.hasAttribute?.("data-tauri-drag-region")) return;
        try {
          await appWindow.startDragging();
        } catch {
          /* no-op */
        }
      });
    }

    document.addEventListener("keydown", (event) => {
      const typing = ["INPUT", "TEXTAREA", "SELECT"].includes(document.activeElement?.tagName);

      if (event.key === "Escape") {
        const openOverlay = ["confirmOverlay", "addOverlay", "settingsOverlay", "detailOverlay"].find(
          (id) => !byId(id).hidden
        );
        if (openOverlay) closeModal(openOverlay);
        return;
      }
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "n") {
        event.preventDefault();
        openAdd();
        return;
      }
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "f") {
        event.preventDefault();
        byId("searchInput").focus();
        return;
      }
      if (!typing && event.key === "/") {
        event.preventDefault();
        byId("searchInput").focus();
      }
    });
  }

  async function copySourceUrl() {
    const download = state.selectedId ? byId2(state.selectedId) : null;
    if (!download) return;
    try {
      await navigator.clipboard.writeText(download.url);
      toast("link copied", "the source is on your clipboard.", "good");
    } catch {
      toast("clipboard is shy", "select the link in the details panel and copy it.", "info");
    }
  }

  function openModal(id) {
    const overlay = byId(id);
    if (!overlay) return;
    state.lastFocus = document.activeElement;
    overlay.hidden = false;
    const focusable = overlay.querySelector("input, textarea, button, select, a[href]");
    if (focusable) window.setTimeout(() => focusable.focus(), 60);
  }

  function closeModal(id, restoreFocus = true) {
    const overlay = byId(id);
    if (!overlay) return;
    overlay.hidden = true;
    if (restoreFocus && state.lastFocus && document.contains(state.lastFocus)) {
      try {
        state.lastFocus.focus();
      } catch {
        /* no-op */
      }
    }
  }

  function updateClock() {
    const clock = byId("clock");
    if (!clock) return;
    try {
      clock.textContent = new Intl.DateTimeFormat(undefined, {
        weekday: "short",
        hour: "2-digit",
        minute: "2-digit",
      })
        .format(new Date())
        .toUpperCase();
    } catch {
      clock.textContent = new Date().toLocaleTimeString();
    }
  }

  /* ----------------------------------------------------------
     formatting helpers
     ---------------------------------------------------------- */
  function byId2(id) {
    return state.downloads.find((download) => download.id === id) || null;
  }

  function percentOf(download) {
    if (!download.total_bytes) return 0;
    return Math.max(0, Math.min(100, ((download.downloaded || 0) / download.total_bytes) * 100));
  }

  function sizeLine(download) {
    if (!download.total_bytes) return "size unknown";
    if (download.status === "completed") return humanBytes(download.total_bytes);
    return `${humanBytes(download.downloaded || 0)} / ${humanBytes(download.total_bytes)}`;
  }

  function metaLine(download) {
    const percent = Math.round(percentOf(download));
    if (download.status === "downloading") {
      const remaining = Math.max(0, (download.total_bytes || 0) - (download.downloaded || 0));
      const eta = download.speed_bps > 0 ? formatDuration(remaining / download.speed_bps) : "—";
      return `${percent}% · ${eta} left`;
    }
    if (download.status === "connecting") return "finding the fastest hands…";
    if (download.status === "pausing") return "letting go of the file…";
    if (download.status === "paused") return `parked at ${percent}%`;
    if (download.status === "queued") return "waiting for a spare hand";
    if (download.status === "completed")
      return download.completed_at ? `saved ${timeAgo(download.completed_at)}` : "safe in the hoard";
    if (download.status === "error") return download.error || `${percent}% · something went sideways`;
    if (download.status === "cancelled") return "stopped";
    return `${percent}%`;
  }

  function speedFor(download) {
    if (download.status === "downloading") {
      return splitSpeed(download.speed_bps || 0);
    }
    if (download.status === "connecting") return ["…", "finding"];
    if (download.status === "pausing") return ["…", "letting go"];
    if (download.status === "paused") return ["||", "paused"];
    if (download.status === "queued") return ["…", "queued"];
    if (download.status === "completed") return ["✓", "saved"];
    if (download.status === "error") return ["!", "trouble"];
    return ["—", "stopped"];
  }

  function segmentData(download, max) {
    const blocks = download?.blocks;
    if (!blocks || !blocks.length) {
      if (download && (download.external || download.torrent)) {
        const fill = download.status === "completed" ? 100 : percentOf(download);
        return [{ weight: 1, fill, live: download.status === "downloading" }];
      }
      return Array.from({ length: 8 }, () => ({ weight: 1, fill: 0, live: false }));
    }
    if (blocks.length <= max) {
      return blocks.map((block) => {
        const capacity = Math.max(1, block.end - block.start);
        return {
          weight: capacity,
          fill: Math.max(0, Math.min(100, ((block.cursor - block.start) / capacity) * 100)),
          live: block.cursor > block.start && block.cursor < block.end,
        };
      });
    }
    const chunk = Math.ceil(blocks.length / max);
    const result = [];
    for (let index = 0; index < blocks.length; index += chunk) {
      const group = blocks.slice(index, index + chunk);
      const capacity = group.reduce((sum, block) => sum + Math.max(1, block.end - block.start), 0);
      const got = group.reduce(
        (sum, block) =>
          sum + Math.max(0, Math.min(block.cursor - block.start, block.end - block.start)),
        0
      );
      result.push({
        weight: capacity,
        fill: capacity ? (got / capacity) * 100 : 0,
        live: group.some((block) => block.cursor > block.start && block.cursor < block.end),
      });
    }
    return result;
  }

  function humanBytes(value) {
    const number = Number(value) || 0;
    if (number < 1024) return `${Math.round(number)} B`;
    const units = ["KB", "MB", "GB", "TB"];
    let index = -1;
    let size = number;
    do {
      size /= 1024;
      index += 1;
    } while (size >= 1024 && index < units.length - 1);
    return `${size >= 100 ? Math.round(size) : size.toFixed(size >= 10 ? 1 : 2)} ${units[index]}`;
  }

  function splitSpeed(value) {
    const number = Number(value) || 0;
    const units = ["B/s", "KB/s", "MB/s", "GB/s"];
    let index = 0;
    let size = number;
    while (size >= 1024 && index < units.length - 1) {
      size /= 1024;
      index += 1;
    }
    return [
      size >= 100 ? String(Math.round(size)) : size.toFixed(size >= 10 ? 1 : 2),
      units[index],
    ];
  }

  function formatSpeed(value) {
    const [number, unit] = splitSpeed(value);
    return `${number} ${unit}`;
  }

  function formatDuration(seconds) {
    const safe = Math.max(0, Math.round(seconds));
    if (safe < 60) return `${safe}s`;
    const minutes = Math.floor(safe / 60);
    const secs = safe % 60;
    if (minutes < 60) return `${minutes}m ${String(secs).padStart(2, "0")}s`;
    const hours = Math.floor(minutes / 60);
    return `${hours}h ${String(minutes % 60).padStart(2, "0")}m`;
  }

  function timeAgo(timestamp) {
    if (!timestamp) return "just now";
    const delta = Math.max(0, Date.now() - timestamp);
    const minutes = Math.floor(delta / 60000);
    if (minutes < 1) return "just now";
    if (minutes < 60) return `${minutes}m ago`;
    const hours = Math.floor(minutes / 60);
    if (hours < 24) return `${hours}h ago`;
    return `${Math.floor(hours / 24)}d ago`;
  }

  function formatWhen(timestamp) {
    if (!timestamp) return "—";
    try {
      return new Intl.DateTimeFormat(undefined, {
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      }).format(new Date(timestamp));
    } catch {
      return new Date(timestamp).toLocaleString();
    }
  }

  function sameDay(a, b) {
    if (!a || !b) return false;
    return new Date(a).toDateString() === new Date(b).toDateString();
  }

  function extensionOf(name) {
    const match = String(name || "").match(/\.([a-z0-9]{1,5})$/i);
    return match ? match[1].toLowerCase() : "";
  }

  function hostOf(url) {
    try {
      return new URL(url).hostname.replace(/^www\./, "");
    } catch {
      return "unknown host";
    }
  }

  function bytesRange(block) {
    return `${humanBytes(block.start)} — ${humanBytes(block.end)} · ${Math.round(
      ((block.cursor - block.start) / Math.max(1, block.end - block.start)) * 100
    )}%`;
  }

  function friendlyError(error) {
    if (typeof error === "string") return error;
    if (error && typeof error.message === "string") return error.message;
    return "something knocked the wisp off course.";
  }

  function escapeHtml(value) {
    return String(value ?? "").replace(/[&<>"']/g, (character) => {
      switch (character) {
        case "&": return "&amp;";
        case "<": return "&lt;";
        case ">": return "&gt;";
        case '"': return "&quot;";
        case "'": return "&#39;";
        default: return character;
      }
    });
  }
})();
