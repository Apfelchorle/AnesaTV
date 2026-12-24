/*
 * AnimeTV Torrent UI & Dedicated Player Overlay (anesa-core)
 *
 * Loaded before m.js. Top-level code only defines window.AnesaUI and the
 * window.__ANESA_CALLBACK / window.__ANESA_EVENT hooks; every m.js global is
 * accessed only after m.js has loaded and home.init() calls AnesaUI.init().
 */
(function () {
  "use strict";

  var CALL_TIMEOUT_MS = 130000;
  var ACTIVE_POLL_MS = 1800;
  var CONTROLS_HIDE_MS = 4000;
  var TABS = ["search", "active", "library"];
  var TAB_LABELS = {
    search: "Search",
    active: "Active",
    library: "Downloads"
  };
  var VIDEO_EXTS = [
    ".mkv", ".mp4", ".m4v", ".webm", ".mov", ".avi",
    ".ts", ".m2ts", ".m3u8", ".mpd", ".ogv", ".flv", ".mk3d"
  ];
  var DEFAULT_CLIENT_SETTINGS = {
    torrentPersist: false,
    torrentDht: false,
    torrentStreamedDownload: true,
    torrentSpeed: 40,
    connectionBudget: 500,
    maxConns: 50,
    torrentPort: 0,
    dhtPort: 0,
    torrentPex: false,
    nzbDomain: "",
    nzbLogin: "",
    nzbPassword: "",
    nzbPort: 119,
    nzbPoolSize: 5,
    remoteAccess: "off"
  };

  var pendingCalls = {};
  var callSeq = 1;
  var electronUnsub = null;
  var subtitleWatchers = [];

  var state = {
    initialized: false,
    open: false,
    tab: "search",
    stack: [], // pushed views: { type: 'files'|'details', title, data, sel }
    rootSel: { search: 0, active: 0, library: 0, settings: 0 },
    engineState: "unknown", // unknown | ready | degraded | unavailable
    engineError: "",
    status: null,
    statusLoaded: false,

    // Search
    query: "",
    source: "all",
    limit: 25,
    searchResults: [],
    searchLoading: false,
    searchError: "",

    // Active
    active: [],
    activeLibrary: [],
    activeSig: "",
    activeLoading: false,
    activeError: "",
    activePollTimer: null,
    activePolling: false,

    // Library
    library: [],
    cached: [],
    libraryLoading: false,
    libraryError: "",

    // Settings
    appSettings: null,
    settingsLoading: false,
    settingsError: "",
    incomingStatus: ""
  };

  var player = {
    open: false,
    isElectron: false,
    url: "",
    title: "",
    hash: "",
    fileId: 0,
    posMs: 0,
    durMs: 0,
    bufPct: 0,
    playing: false,
    ended: false,
    iframe: null,
    iframeReady: false,
    cmdQueue: [],
    lastQuality: null,
    lastAudioLang: null,
    pollTimer: null,
    hideTimer: null,
    tracks: [],
    selectedTrack: null, // null = off, number = trackNumber
    cuesByFile: {}, // "hash:id" -> array of { text, time, duration, trackNumber }
    lastSubText: "",
    lastSubAlign: "",
    media: null,
    episode: 0,
    matchCandidates: [],
    skipRanges: [],
    lastSkipLabel: null
  };

  var dom = {
    ui: null,
    statusEl: null,
    tabs: {},
    pane: null,
    player: null,
    playerFrameWrap: null,
    subLayer: null,
    playerTitle: null,
    playerSubStatus: null,
    playerTimeCur: null,
    playerTimeDur: null,
    playerSeekBar: null,
    playerSeekBuf: null,
    playerSeekVal: null,
    playerPlayBtn: null,
    playerSubBtn: null
  };

  // Current rendered selectable rows for key navigation
  var currentRows = [];

  // ----------------------------- Helpers -----------------------------

  function isElectronEnv() {
    if (typeof _ISELECTRON !== "undefined" && _ISELECTRON) return true;
    return typeof _JSAPI !== "undefined" && !!_JSAPI && ("isElectron" in _JSAPI);
  }

  function normalizeError(err) {
    var msg = err && err.message ? String(err.message) : String(err || "Unknown error");
    var prefix = "Error invoking remote method 'anesa-call': ";
    if (msg.indexOf(prefix) === 0) msg = msg.slice(prefix.length);
    if (msg.indexOf("Error: ") === 0) msg = msg.slice(7);
    return msg.trim() || "Unknown error";
  }

  function esc(str) {
    return String(str == null ? "" : str)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function el(tag, className, text) {
    var node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function iconEl(name) {
    var c = document.createElement("c");
    c.textContent = name;
    return c;
  }

  function toast(msg) {
    try {
      if (typeof _API !== "undefined" && _API && _API.showToast) {
        _API.showToast(String(msg));
        return;
      }
    } catch (e) {}
    console.log("[AnesaUI]", msg);
  }

  function clickSfx() {
    try {
      if (typeof clk === "function") clk();
    } catch (e) {}
  }

  function fmtBytes(bytes) {
    var n = Number(bytes) || 0;
    if (n <= 0) return "0 B";
    var units = ["B", "KB", "MB", "GB", "TB"];
    var idx = 0;
    while (n >= 1024 && idx < units.length - 1) {
      n /= 1024;
      idx++;
    }
    return (idx === 0 ? Math.round(n) : n.toFixed(n >= 100 ? 0 : n >= 10 ? 1 : 2)) + " " + units[idx];
  }

  function fmtSpeed(bps) {
    return fmtBytes(bps) + "/s";
  }

  function fmtEta(ms) {
    var n = Number(ms) || 0;
    if (!isFinite(n) || n <= 0) return "--";
    var s = Math.round(n / 1000);
    if (s < 60) return s + "s";
    var m = Math.floor(s / 60);
    s = s % 60;
    if (m < 60) return m + "m " + (s < 10 ? "0" : "") + s + "s";
    var h = Math.floor(m / 60);
    m = m % 60;
    return h + "h " + (m < 10 ? "0" : "") + m + "m";
  }

  function fmtTimeMs(ms) {
    var s = Math.max(0, Math.floor((Number(ms) || 0) / 1000));
    var h = Math.floor(s / 3600);
    var m = Math.floor((s % 3600) / 60);
    var sec = s % 60;
    var mm = m < 10 && h > 0 ? "0" + m : String(m);
    var ss = sec < 10 ? "0" + sec : String(sec);
    return h > 0 ? h + ":" + mm + ":" + ss : mm + ":" + ss;
  }

  function shortHash(hash) {
    var h = String(hash || "");
    return h.length > 12 ? h.slice(0, 8) + "…" + h.slice(-4) : h;
  }

  function isVideoFile(file) {
    if (!file) return false;
    var mime = String(file.type || "").toLowerCase();
    if (mime.indexOf("video/") === 0) return true;
    var name = String(file.name || file.path || "").toLowerCase();
    for (var i = 0; i < VIDEO_EXTS.length; i++) {
      if (name.endsWith(VIDEO_EXTS[i])) return true;
    }
    return false;
  }

  function mergeClientSettings(partial) {
    var out = {};
    var k;
    for (k in DEFAULT_CLIENT_SETTINGS) {
      if (Object.prototype.hasOwnProperty.call(DEFAULT_CLIENT_SETTINGS, k)) {
        out[k] = DEFAULT_CLIENT_SETTINGS[k];
      }
    }
    if (partial && typeof partial === "object") {
      for (k in partial) {
        if (Object.prototype.hasOwnProperty.call(partial, k)) {
          out[k] = partial[k];
        }
      }
    }
    return out;
  }

  function promptText(title, message, maxLen, defVal, cb) {
    if (typeof _API !== "undefined" && _API && _API.textPrompt) {
      _API.textPrompt(title, message, false, maxLen || 512, defVal || "", function (res) {
        if (res === null || res === undefined) {
          cb(null);
        } else if (typeof res === "object" && "value" in res) {
          cb(String(res.value || ""));
        } else {
          cb(String(res));
        }
      }, true);
      return;
    }
    var val = window.prompt(title + "\n" + message, defVal || "");
    cb(val === null ? null : String(val));
  }

  function confirmDialog(title, message, cb) {
    if (typeof _API !== "undefined" && _API && _API.confirm) {
      _API.confirm(title, esc(message), function (ok) {
        cb(!!ok);
      });
      return;
    }
    cb(window.confirm(title + "\n" + message));
  }

  function showMenu(title, items, cb) {
    if (typeof listOrder !== "undefined" && listOrder && listOrder.showMenu) {
      listOrder.showMenu(title, items.map(function (it) {
        return { icon: it.icon || "arrow_right", title: esc(it.title) };
      }), 0, function (idx) {
        if (idx === null || idx === undefined || idx < 0 || idx >= items.length) {
          cb(null);
          return;
        }
        cb(items[idx]);
      });
      return;
    }
    if (items.length > 0) cb(items[0]);
  }

  function showChoiceList(title, labels, selectedIndex, cb) {
    if (typeof listOrder !== "undefined" && listOrder && listOrder.showList) {
      listOrder.showList(title, labels, selectedIndex, function (idx) {
        if (idx === null || idx === undefined) {
          cb(null);
          return;
        }
        cb(idx);
      }, false, "", true);
      return;
    }
    cb(null);
  }

  // ----------------------------- RPC Bridge -----------------------------

  function handleEnvelope(raw) {
    var env = raw;
    if (typeof raw === "string") {
      env = JSON.parse(raw);
    }
    if (!env || typeof env !== "object") {
      throw new Error("Invalid backend response");
    }
    if (env.ok !== true) {
      throw new Error(normalizeError(env.error || "Backend request failed"));
    }
    return env.value;
  }

  function callBackend(method, params) {
    var safeMethod = String(method || "");
    var safeParams = params && typeof params === "object" ? params : {};

    if (typeof _JSAPI === "undefined" || !_JSAPI || typeof _JSAPI.anesaCall !== "function") {
      return Promise.reject(new Error("Torrent bridge is not available"));
    }

    if (isElectronEnv()) {
      try {
        return Promise.resolve(_JSAPI.anesaCall(safeMethod, safeParams)).catch(function (err) {
          throw new Error(normalizeError(err));
        });
      } catch (err) {
        return Promise.reject(new Error(normalizeError(err)));
      }
    }

    // Android JNI bridge (async via window.__ANESA_CALLBACK)
    return new Promise(function (resolve, reject) {
      var id = "c" + (callSeq++);
      var timer = setTimeout(function () {
        if (pendingCalls[id]) {
          delete pendingCalls[id];
          reject(new Error("Torrent request timed out: " + safeMethod));
        }
      }, CALL_TIMEOUT_MS);
      pendingCalls[id] = {
        resolve: resolve,
        reject: reject,
        timer: timer
      };
      try {
        _JSAPI.anesaCall(id, safeMethod, JSON.stringify(safeParams));
      } catch (err) {
        clearTimeout(timer);
        delete pendingCalls[id];
        reject(new Error(normalizeError(err)));
      }
    });
  }

  function onBackendEvent(evt) {
    if (!evt) return;
    if (typeof evt === "string") {
      try { evt = JSON.parse(evt); } catch (e) { return; }
    }
    if (!evt || typeof evt !== "object") return;
    var name = evt.event;
    var payload = evt.payload || {};

    if (name === "core://unavailable") {
      state.engineState = "unavailable";
      state.engineError = normalizeError(payload.error || "Torrent engine unavailable");
      updateStatusBadge();
      if (state.open && state.stack.length === 0) render();
      return;
    }

    if (name === "torrent://subtitle") {
      handleSubtitleEvent(payload);
      return;
    }
  }

  // Global hooks called by Android AnesaBridge
  window.__ANESA_CALLBACK = function (callId, envelopeJson) {
    var entry = pendingCalls[callId];
    if (!entry) return;
    delete pendingCalls[callId];
    clearTimeout(entry.timer);
    try {
      entry.resolve(handleEnvelope(envelopeJson));
    } catch (err) {
      entry.reject(new Error(normalizeError(err)));
    }
  };

  window.__ANESA_EVENT = function (eventJson) {
    onBackendEvent(eventJson);
  };

  // ----------------------------- Status & Init -----------------------------

  function updateStatusBadge() {
    if (!dom.statusEl) return;
    dom.statusEl.className = "anesa_status";
    if (state.engineState === "ready") {
      dom.statusEl.classList.add("ready");
      dom.statusEl.textContent = "Engine Ready" + (state.status && state.status.streamPort ? " :" + state.status.streamPort : "");
    } else if (state.engineState === "degraded") {
      dom.statusEl.classList.add("degraded");
      dom.statusEl.textContent = "Degraded";
    } else if (state.engineState === "unavailable") {
      dom.statusEl.classList.add("unavailable");
      dom.statusEl.textContent = "Unavailable";
    } else {
      dom.statusEl.textContent = "Idle";
    }
  }

  function fetchStatus(cb) {
    callBackend("status", {}).then(function (st) {
      state.status = st || {};
      state.statusLoaded = true;
      if (st && st.engine === false) {
        state.engineState = "degraded";
        state.engineError = "Torrent engine is running in degraded mode (stub backend).";
      } else {
        state.engineState = "ready";
        state.engineError = "";
      }
      updateStatusBadge();
      if (cb) cb(true);
      if (state.open) render();
    }).catch(function (err) {
      state.statusLoaded = true;
      state.engineState = "unavailable";
      state.engineError = normalizeError(err);
      updateStatusBadge();
      if (cb) cb(false);
      if (state.open) render();
    });
  }

  function buildDom() {
    var root = document.getElementById("animetv") || document.body;

    // Main overlay (#anesa_ui)
    var ui = el("div", "");
    ui.id = "anesa_ui";

    var header = el("div", "anesa_header");
    var brand = el("div", "anesa_brand");
    brand.appendChild(iconEl("cloud_download"));
    brand.appendChild(document.createTextNode("Torrents"));
    header.appendChild(brand);

    var statusEl = el("span", "anesa_status", "Idle");
    header.appendChild(statusEl);
    dom.statusEl = statusEl;

    var tabsWrap = el("div", "anesa_tabs");
    TABS.forEach(function (tab) {
      var btn = el("button", "anesa_tab", TAB_LABELS[tab]);
      btn.type = "button";
      btn.onclick = function () {
        clickSfx();
        switchTab(tab);
      };
      tabsWrap.appendChild(btn);
      dom.tabs[tab] = btn;
    });
    header.appendChild(tabsWrap);

    var closeBtn = el("button", "anesa_close");
    closeBtn.type = "button";
    closeBtn.title = "Close";
    closeBtn.appendChild(iconEl("close"));
    closeBtn.onclick = function () {
      clickSfx();
      close();
    };
    header.appendChild(closeBtn);
    ui.appendChild(header);

    var pane = el("div", "anesa_pane");
    ui.appendChild(pane);
    dom.pane = pane;

    root.appendChild(ui);
    dom.ui = ui;

    // Dedicated player overlay (#anesa_player)
    var pl = el("div", "");
    pl.id = "anesa_player";

    var frameWrap = el("div", "");
    frameWrap.id = "anesa_player_frame_wrap";
    pl.appendChild(frameWrap);
    dom.playerFrameWrap = frameWrap;

    var subLayer = el("div", "");
    subLayer.id = "anesa_subtitles";
    pl.appendChild(subLayer);
    dom.subLayer = subLayer;

    var controls = el("div", "");
    controls.id = "anesa_player_controls";

    var top = el("div", "anesa_player_top");
    var pBack = el("button", "anesa_ctrl_btn");
    pBack.type = "button";
    pBack.appendChild(iconEl("arrow_back"));
    pBack.appendChild(document.createTextNode("Back"));
    pBack.onclick = function (e) {
      e.stopPropagation();
      clickSfx();
      closePlayer();
    };
    top.appendChild(pBack);

    var pTitle = el("div", "anesa_player_title", "");
    top.appendChild(pTitle);
    dom.playerTitle = pTitle;

    var pSubStatus = el("div", "anesa_player_sub_status", "Subtitles: Off");
    top.appendChild(pSubStatus);
    dom.playerSubStatus = pSubStatus;
    controls.appendChild(top);

    var bottom = el("div", "anesa_player_bottom");
    var seekWrap = el("div", "anesa_seek_wrap");
    var tCur = el("span", "anesa_time", "0:00");
    var seekBar = el("div", "anesa_seek_bar");
    var seekBuf = el("div", "anesa_seek_buf");
    var seekVal = el("div", "anesa_seek_val");
    seekBar.appendChild(seekBuf);
    seekBar.appendChild(seekVal);
    seekBar.onclick = function (e) {
      e.stopPropagation();
      if (player.durMs <= 0) return;
      var rect = seekBar.getBoundingClientRect();
      var frac = rect.width > 0 ? (e.clientX - rect.left) / rect.width : 0;
      if (frac < 0) frac = 0;
      if (frac > 1) frac = 1;
      seekToMs(Math.round(frac * player.durMs));
      showPlayerControls();
    };
    var tDur = el("span", "anesa_time right", "0:00");
    seekWrap.appendChild(tCur);
    seekWrap.appendChild(seekBar);
    seekWrap.appendChild(tDur);
    bottom.appendChild(seekWrap);

    dom.playerTimeCur = tCur;
    dom.playerTimeDur = tDur;
    dom.playerSeekBar = seekBar;
    dom.playerSeekBuf = seekBuf;
    dom.playerSeekVal = seekVal;

    var ctrlRow = el("div", "anesa_ctrl_row");
    function mkBtn(label, iconName, onClick) {
      var b = el("button", "anesa_ctrl_btn");
      b.type = "button";
      if (iconName) b.appendChild(iconEl(iconName));
      b.appendChild(document.createTextNode(label));
      b.onclick = function (e) {
        e.stopPropagation();
        clickSfx();
        onClick();
        showPlayerControls();
      };
      return b;
    }

    ctrlRow.appendChild(mkBtn("-15s", "replay_10", function () { seekRelativeMs(-15000); }));
    ctrlRow.appendChild(mkBtn("-10s", "fast_rewind", function () { seekRelativeMs(-10000); }));
    var playBtn = mkBtn("Pause", "pause", function () { togglePlayPause(); });
    ctrlRow.appendChild(playBtn);
    dom.playerPlayBtn = playBtn;
    ctrlRow.appendChild(mkBtn("+10s", "fast_forward", function () { seekRelativeMs(10000); }));
    ctrlRow.appendChild(mkBtn("+15s", "forward_10", function () { seekRelativeMs(15000); }));
    var subBtn = mkBtn("Subtitles", "subtitles", function () { openSubtitleMenu(); });
    ctrlRow.appendChild(subBtn);
    dom.playerSubBtn = subBtn;

    var skipBtn = mkBtn("Skip", "fast_forward", function () { skipActiveRange(); });
    skipBtn.style.display = "none";
    ctrlRow.appendChild(skipBtn);
    dom.playerSkipBtn = skipBtn;

    var srcBtn = mkBtn("Sources", "swap_horiz", function () { openReleasePicker(); });
    srcBtn.style.display = "none";
    ctrlRow.appendChild(srcBtn);
    dom.playerSourcesBtn = srcBtn;

    bottom.appendChild(ctrlRow);

    controls.appendChild(bottom);
    pl.appendChild(controls);

    pl.onclick = function () {
      if (player.open) showPlayerControls();
    };
    pl.onmousemove = function () {
      if (player.open) showPlayerControls();
    };

    root.appendChild(pl);
    dom.player = pl;
  }

  function init() {
    if (state.initialized) return;
    state.initialized = true;
    buildDom();

    if (isElectronEnv() && typeof _JSAPI !== "undefined" && _JSAPI && typeof _JSAPI.anesaOnEvent === "function") {
      if (electronUnsub) {
        try { electronUnsub(); } catch (e) {}
      }
      electronUnsub = _JSAPI.anesaOnEvent(onBackendEvent);
    }

    window.addEventListener("message", onPlayerFrameMessage);
    document.addEventListener("visibilitychange", function () {
      if (document.hidden) {
        stopActivePolling();
      } else {
        maybeStartActivePolling();
      }
    });
  }

  // ----------------------------- Overlay Lifecycle -----------------------------

  function open() {
    if (!state.initialized) init();
    state.open = true;
    dom.ui.classList.add("active");
    if (!state.statusLoaded || state.engineState === "unavailable") {
      fetchStatus(function () {
        if (state.open) onTabEntered(state.tab, true);
      });
    } else {
      onTabEntered(state.tab, false);
    }
    render();
    maybeStartActivePolling();
  }

  function close() {
    if (player.open) {
      closePlayer();
    }
    state.open = false;
    stopActivePolling();
    if (dom.ui) dom.ui.classList.remove("active");
  }

  function switchTab(tab) {
    if (TABS.indexOf(tab) === -1) return;
    state.stack = [];
    state.tab = tab;
    onTabEntered(tab, false);
    render();
    maybeStartActivePolling();
  }

  function pushView(view) {
    view.sel = 0;
    state.stack.push(view);
    stopActivePolling();
    render();
  }

  function popView() {
    if (state.stack.length > 0) {
      state.stack.pop();
      render();
      maybeStartActivePolling();
      return true;
    }
    close();
    return true;
  }

  function onTabEntered(tab, force) {
    if (tab === "active") {
      loadActive(force);
    } else if (tab === "library") {
      loadLibrary();
      loadActive(force);
    }
  }

  function getActiveSel() {
    if (state.stack.length > 0) {
      return state.stack[state.stack.length - 1].sel || 0;
    }
    return state.rootSel[state.tab] || 0;
  }

  function setActiveSel(idx) {
    if (currentRows.length === 0) return;
    if (idx < 0) idx = 0;
    if (idx >= currentRows.length) idx = currentRows.length - 1;
    if (state.stack.length > 0) {
      state.stack[state.stack.length - 1].sel = idx;
    } else {
      state.rootSel[state.tab] = idx;
    }
    updateRowSelection();
  }

  function updateRowSelection() {
    var sel = getActiveSel();
    for (var i = 0; i < currentRows.length; i++) {
      var r = currentRows[i];
      if (!r.el) continue;
      if (i === sel) {
        r.el.classList.add("active");
        try {
          r.el.scrollIntoView({ block: "nearest" });
        } catch (e) {}
      } else {
        r.el.classList.remove("active");
      }
    }
  }

  // ----------------------------- Data Loaders -----------------------------

  function loadActive(isManual) {
    if (state.activePolling) return;
    state.activePolling = true;
    if (isManual && state.active.length === 0) {
      state.activeLoading = true;
      state.activeError = "";
      if (state.open && state.stack.length === 0 && (state.tab === "active" || state.tab === "library")) render();
    }
    Promise.all([
      callBackend("torrent_active", {}),
      callBackend("torrent_library", {})
    ]).then(function (pair) {
      var active = Array.isArray(pair[0]) ? pair[0] : [];
      var lib = Array.isArray(pair[1]) ? pair[1] : [];
      var sig = JSON.stringify({
        a: active.map(function (t) {
          return [t.hash, Math.round((t.progress || 0) * 1000), t.speed && t.speed.down, t.speed && t.speed.up, t.peers && t.peers.wires];
        }),
        l: lib.map(function (e) { return [e.hash, e.background ? 1 : 0, Math.round((e.progress || 0) * 1000)]; })
      });
      var prevKey = null;
      if (state.active.length > 0 && state.rootSel.active < state.active.length) {
        prevKey = state.active[state.rootSel.active].hash;
      }
      state.active = active;
      state.activeLibrary = lib;
      state.activeLoading = false;
      state.activeError = "";
      if (prevKey) {
        for (var i = 0; i < active.length; i++) {
          if (active[i].hash === prevKey) {
            state.rootSel.active = i;
            break;
          }
        }
      }
      if (sig !== state.activeSig || isManual) {
        state.activeSig = sig;
        if (state.open && state.stack.length === 0 && (state.tab === "active" || state.tab === "library")) {
          render();
        }
      }
    }).catch(function (err) {
      state.activeLoading = false;
      state.activeError = normalizeError(err);
      if (state.open && state.stack.length === 0 && (state.tab === "active" || state.tab === "library")) {
        render();
      }
    }).then(function () {
      state.activePolling = false;
    });
  }

  function maybeStartActivePolling() {
    if (state.open && state.stack.length === 0 && (state.tab === "active" || state.tab === "library") && !document.hidden) {
      if (!state.activePollTimer) {
        state.activePollTimer = setInterval(function () {
          if (!state.open || state.stack.length > 0 || state.tab !== "active" || document.hidden) {
            stopActivePolling();
            return;
          }
          loadActive(false);
        }, ACTIVE_POLL_MS);
      }
    } else {
      stopActivePolling();
    }
  }

  function stopActivePolling() {
    if (state.activePollTimer) {
      clearInterval(state.activePollTimer);
      state.activePollTimer = null;
    }
  }

  function loadLibrary() {
    state.libraryLoading = true;
    state.libraryError = "";
    if (state.open && state.stack.length === 0 && state.tab === "library") render();
    Promise.all([
      callBackend("torrent_library", {}),
      callBackend("torrent_cached", {})
    ]).then(function (pair) {
      state.library = Array.isArray(pair[0]) ? pair[0] : [];
      state.cached = Array.isArray(pair[1]) ? pair[1] : [];
      state.libraryLoading = false;
      state.libraryError = "";
      if (state.open && state.stack.length === 0 && state.tab === "library") render();
    }).catch(function (err) {
      state.libraryLoading = false;
      state.libraryError = normalizeError(err);
      if (state.open && state.stack.length === 0 && state.tab === "library") render();
    });
  }

  function loadSettings() {
    state.settingsLoading = true;
    state.settingsError = "";
    if (state.open && state.stack.length === 0 && state.tab === "settings") render();
    Promise.all([
      callBackend("get_settings", {}),
      callBackend("status", {})
    ]).then(function (pair) {
      state.appSettings = pair[0] || {};
      if (pair[1]) {
        state.status = pair[1];
        state.statusLoaded = true;
        if (pair[1].engine === false) {
          state.engineState = "degraded";
          state.engineError = "Torrent engine is running in degraded mode (stub backend).";
        } else {
          state.engineState = "ready";
          state.engineError = "";
        }
        updateStatusBadge();
      }
      state.settingsLoading = false;
      state.settingsError = "";
      if (state.open && state.stack.length === 0 && state.tab === "settings") render();
    }).catch(function (err) {
      state.settingsLoading = false;
      state.settingsError = normalizeError(err);
      if (state.open && state.stack.length === 0 && state.tab === "settings") render();
    });
  }

  // ----------------------------- Actions -----------------------------

  function findLibEntry(hash, list) {
    var src = list || state.activeLibrary || state.library || [];
    for (var i = 0; i < src.length; i++) {
      if (src[i] && String(src[i].hash).toLowerCase() === String(hash).toLowerCase()) {
        return src[i];
      }
    }
    return null;
  }

  function runSearch() {
    var q = String(state.query || "").trim();
    if (!q) {
      toast("Enter a search query first");
      return;
    }
    state.searchLoading = true;
    state.searchError = "";
    render();
    callBackend("discover_search", {
      query: q,
      source: state.source,
      limit: state.limit
    }).then(function (results) {
      state.searchResults = Array.isArray(results) ? results : [];
      state.searchLoading = false;
      if (state.searchResults.length === 0) {
        toast("No torrent results found");
      }
      render();
    }).catch(function (err) {
      state.searchLoading = false;
      state.searchError = normalizeError(err);
      toast("Search failed: " + state.searchError);
      render();
    });
  }

  function addTorrent(id, opts) {
    opts = opts || {};
    var background = !!opts.background;
    var mediaId = Number(opts.mediaId) || 0;
    var episode = Number(opts.episode) || 0;
    var title = opts.title || "Torrent Files";
    if (!id || !String(id).trim()) {
      toast("Missing torrent identifier");
      return;
    }
    toast(background ? "Starting background download…" : "Loading torrent metadata…");
    callBackend("add_torrent", {
      id: String(id).trim(),
      media_id: mediaId,
      episode: episode,
      background: background
    }).then(function (files) {
      if (background) {
        toast("Added to background downloads");
        return;
      }
      var list = Array.isArray(files) ? files : [];
      var hash = list.length > 0 && list[0].hash ? list[0].hash : (opts.hash || "");
      pushView({
        type: "files",
        title: title,
        data: { hash: hash, files: list }
      });
    }).catch(function (err) {
      toast("Failed to add torrent: " + normalizeError(err));
    });
  }

  function openTorrentDetails(hash, title, extraFile) {
    var tasks = [
      callBackend("torrent_info", { hash: hash }).catch(function () { return null; }),
      callBackend("torrent_protocol_status", { hash: hash }).catch(function () { return null; })
    ];
    if (extraFile) {
      tasks.push(callBackend("torrent_file_info", { hash: hash }).catch(function () { return []; }));
    }
    toast("Loading details…");
    Promise.all(tasks).then(function (res) {
      var info = res[0];
      var proto = res[1];
      var fileInfoList = res[2] || [];
      var matchedFileInfo = null;
      if (extraFile && Array.isArray(fileInfoList)) {
        for (var i = 0; i < fileInfoList.length; i++) {
          var fi = fileInfoList[i];
          if (i === extraFile.id || (fi && fi.name === extraFile.name)) {
            matchedFileInfo = fi;
            break;
          }
        }
      }
      pushView({
        type: "details",
        title: title || shortHash(hash),
        data: {
          kind: "torrent",
          hash: hash,
          info: info,
          protocol: proto,
          file: extraFile || null,
          fileInfo: matchedFileInfo,
          note: extraFile && !isVideoFile(extraFile) ? "This file is not detected as a playable video." : ""
        }
      });
    });
  }

  function torrentAction(action, hash, name) {
    if (action === "rescan") {
      callBackend("torrent_rescan", { hashes: [hash] }).then(function () {
        toast("Rescan started");
        if ((state.tab === "active" || state.tab === "library")) loadActive(true);
        else if (state.tab === "library") loadLibrary();
      }).catch(function (err) {
        toast("Rescan failed: " + normalizeError(err));
      });
    } else if (action === "remove_bg") {
      callBackend("torrent_remove_background", { hashes: [hash] }).then(function () {
        toast("Removed from background downloads");
        if ((state.tab === "active" || state.tab === "library")) loadActive(true);
        else if (state.tab === "library") loadLibrary();
      }).catch(function (err) {
        toast("Action failed: " + normalizeError(err));
      });
    } else if (action === "delete") {
      confirmDialog("Delete Torrent", "Delete \"" + (name || shortHash(hash)) + "\" from active torrents and library?", function (ok) {
        if (!ok) return;
        callBackend("torrent_delete", { hashes: [hash] }).then(function () {
          toast("Torrent deleted");
          if ((state.tab === "active" || state.tab === "library")) loadActive(true);
          else if (state.tab === "library") loadLibrary();
        }).catch(function (err) {
          toast("Delete failed: " + normalizeError(err));
        });
      });
    }
  }

  function saveClientSettings(patch) {
    var current = mergeClientSettings(state.appSettings && state.appSettings.torrentSettings);
    var k;
    for (k in patch) {
      if (Object.prototype.hasOwnProperty.call(patch, k)) {
        current[k] = patch[k];
      }
    }
    callBackend("update_settings", { settings: current }).then(function (updated) {
      state.appSettings = updated || state.appSettings;
      toast("Settings saved");
      render();
    }).catch(function (err) {
      toast("Failed to save settings: " + normalizeError(err));
      loadSettings();
    });
  }

  // ----------------------------- Rendering -----------------------------

  function render() {
    if (!dom.pane) return;
    TABS.forEach(function (t) {
      if (dom.tabs[t]) {
        dom.tabs[t].classList[t === state.tab && state.stack.length === 0 ? "add" : "remove"]("active");
      }
    });
    updateStatusBadge();

    dom.pane.innerHTML = "";
    currentRows = [];

    if (state.engineState === "unavailable" || state.engineState === "degraded") {
      var banner = el("div", "anesa_banner" + (state.engineState === "degraded" ? " warn" : ""));
      banner.appendChild(el("span", "", state.engineError || "Torrent engine is unavailable."));
      var retryBtn = el("button", "anesa_btn", "Retry");
      retryBtn.type = "button";
      retryBtn.onclick = function () {
        clickSfx();
        fetchStatus(function () {
          if (state.open) onTabEntered(state.tab, true);
        });
      };
      banner.appendChild(retryBtn);
      dom.pane.appendChild(banner);
    }

    if (state.stack.length > 0) {
      var top = state.stack[state.stack.length - 1];
      if (top.type === "files") {
        renderFilesView(top);
      } else if (top.type === "details") {
        renderDetailsView(top);
      }
    } else if (state.tab === "search") {
      renderSearchTab();
    } else if ((state.tab === "active" || state.tab === "library")) {
      renderActiveTab();
    } else if (state.tab === "library") {
      renderLibraryTab();
    }

    if (currentRows.length > 0) {
      var sel = getActiveSel();
      if (sel >= currentRows.length) {
        if (state.stack.length > 0) state.stack[state.stack.length - 1].sel = currentRows.length - 1;
        else state.rootSel[state.tab] = currentRows.length - 1;
      }
      updateRowSelection();
    }
  }

  function addRow(listEl, opts) {
    var idx = currentRows.length;
    var row = el("div", "anesa_row" + (opts.staticRow ? " static" : ""));
    var main = el("div", "anesa_row_main");
    var titleEl = el("div", "anesa_row_title", opts.title || "");
    main.appendChild(titleEl);
    if (opts.subNodes && opts.subNodes.length > 0) {
      var sub = el("div", "anesa_row_sub");
      opts.subNodes.forEach(function (n) { sub.appendChild(n); });
      main.appendChild(sub);
    } else if (opts.subtitle) {
      main.appendChild(el("div", "anesa_row_sub", opts.subtitle));
    }
    if (typeof opts.progress === "number") {
      var prog = el("div", "anesa_prog");
      var bar = document.createElement("b");
      var pct = Math.max(0, Math.min(100, opts.progress * 100));
      bar.style.width = pct.toFixed(1) + "%";
      prog.appendChild(bar);
      main.appendChild(prog);
    }
    row.appendChild(main);

    if (opts.value !== undefined && opts.value !== null) {
      row.appendChild(el("div", "anesa_row_value", opts.value));
    }

    if (opts.actions && opts.actions.length > 0) {
      var actWrap = el("div", "anesa_row_actions");
      opts.actions.forEach(function (act) {
        var btn = el("button", "anesa_btn" + (act.danger ? " danger" : ""), act.label);
        btn.type = "button";
        btn.onclick = function (e) {
          e.stopPropagation();
          clickSfx();
          setActiveSel(idx);
          act.run();
        };
        actWrap.appendChild(btn);
      });
      row.appendChild(actWrap);
    }

    row.onclick = function () {
      clickSfx();
      setActiveSel(idx);
      if (opts.onPrimary) opts.onPrimary();
    };

    listEl.appendChild(row);
    currentRows.push({
      el: row,
      onPrimary: opts.onPrimary || null,
      onMenu: opts.onMenu || null
    });
  }

  function renderViewHeader(title) {
    var bar = el("div", "anesa_view_bar");
    var back = el("button", "anesa_back_btn");
    back.type = "button";
    back.appendChild(iconEl("arrow_back"));
    back.appendChild(document.createTextNode("Back"));
    back.onclick = function () {
      clickSfx();
      popView();
    };
    bar.appendChild(back);
    bar.appendChild(el("div", "anesa_view_title", title));
    dom.pane.appendChild(bar);
  }

  function renderSearchTab() {
    var list = el("div", "anesa_list");
    dom.pane.appendChild(list);

    addRow(list, {
      title: "Search Query",
      subtitle: "Press Enter to type an anime title or release name",
      value: state.query || "(empty)",
      onPrimary: function () {
        promptText("Torrent Search Query", "Enter search query (max 200 chars):", 200, state.query, function (val) {
          if (val === null) return;
          state.query = val.trim();
          render();
        });
      }
    });

    addRow(list, {
      title: "Discovery Source",
      subtitle: "Choose Nyaa RSS, AnimeTosho, or both",
      value: state.source,
      onPrimary: function () {
        var opts = ["all", "nyaa", "animetosho"];
        var cur = opts.indexOf(state.source);
        showChoiceList("Discovery Source", ["All (Nyaa + AnimeTosho)", "Nyaa RSS", "AnimeTosho"], cur < 0 ? 0 : cur, function (idx) {
          if (idx === null) return;
          state.source = opts[idx];
          render();
        });
      }
    });

    addRow(list, {
      title: "Result Limit",
      subtitle: "Number of releases to fetch (1-50)",
      value: String(state.limit),
      onPrimary: function () {
        promptText("Result Limit", "Enter limit between 1 and 50:", 3, String(state.limit), function (val) {
          if (val === null) return;
          var n = parseInt(val, 10);
          if (isNaN(n) || n < 1 || n > 50) {
            toast("Limit must be between 1 and 50");
            return;
          }
          state.limit = n;
          render();
        });
      }
    });

    addRow(list, {
      title: state.searchLoading ? "Searching…" : "Run Search",
      subtitle: "Fetch results from " + state.source,
      value: "Go",
      onPrimary: runSearch
    });

    addRow(list, {
      title: "Add Magnet / Torrent URL / Infohash",
      subtitle: "Open a torrent directly by identifier",
      value: "Add",
      onPrimary: function () {
        promptText("Add Torrent", "Paste magnet URI, .torrent URL, or 40/64-char hex hash:", 4096, "", function (val) {
          if (val === null || !val.trim()) return;
          addTorrent(val.trim(), { title: "Torrent Files" });
        });
      }
    });

    if (state.searchError) {
      dom.pane.appendChild(el("div", "anesa_section_label", "Error"));
      dom.pane.appendChild(el("div", "anesa_empty", state.searchError));
    }

    if (state.searchResults.length > 0) {
      dom.pane.appendChild(el("div", "anesa_section_label", "Results (" + state.searchResults.length + ")"));
      var resList = el("div", "anesa_list");
      dom.pane.appendChild(resList);

      state.searchResults.forEach(function (item) {
        var targetId = item.magnet || item.torrentUrl || item.infoHash || "";
        var subNodes = [el("span", "anesa_badge", item.source || "torrent")];
        if (item.size) subNodes.push(el("span", "", item.size));
        if (item.seeders != null) subNodes.push(el("span", "", "S: " + item.seeders));
        if (item.leechers != null) subNodes.push(el("span", "", "L: " + item.leechers));
        if (item.downloads != null) subNodes.push(el("span", "", "DL: " + item.downloads));
        if (item.published) subNodes.push(el("span", "", item.published));
        if (item.category) subNodes.push(el("span", "", item.category));

        var actions = [
          { label: "BG", run: function () { addTorrent(targetId, { background: true, title: item.title }); } },
          { label: "Info", run: function () { pushView({ type: "details", title: item.title, data: { kind: "discovery", item: item } }); } }
        ];
        addRow(resList, {
          title: item.title,
          subNodes: subNodes,
          actions: actions,
          onPrimary: function () {
            addTorrent(targetId, { title: item.title, hash: item.infoHash || "" });
          },
          onMenu: function () {
            showMenu(item.title, [
              { id: "stream", icon: "play_arrow", title: "Stream (Open Files)" },
              { id: "bg", icon: "download", title: "Background Download" },
              { id: "details", icon: "info", title: "Details" }
            ], function (choice) {
              if (!choice) return;
              if (choice.id === "stream") addTorrent(targetId, { title: item.title, hash: item.infoHash || "" });
              else if (choice.id === "bg") addTorrent(targetId, { background: true, title: item.title });
              else if (choice.id === "details") pushView({ type: "details", title: item.title, data: { kind: "discovery", item: item } });
            });
          }
        });
      });
    }
  }

  function getMediaIndex() {
    try {
      var parsed = JSON.parse(_JSAPI.storeGet("torrent_media_index", "{}"));
      return parsed && typeof parsed === "object" ? parsed : {};
    } catch (e) {
      return {};
    }
  }

  function rememberMedia(media) {
    if (!media || !media.id) return;
    try {
      var index = getMediaIndex();
      index[String(media.id)] = {
        title: media.title || "Anime",
        cover: media.coverImage
          ? (media.coverImage.large || media.coverImage.medium || "")
          : ""
      };
      _JSAPI.storeSet("torrent_media_index", JSON.stringify(index));
    } catch (e) {}
  }

  function playLibraryEntry(entry) {
    if (!entry || !entry.hash) return Promise.resolve(null);
    /* Episodes tied to a media id use the main TV player. */
    if (Number(entry.mediaId) > 0 && typeof pb !== "undefined"
        && pb && typeof pb.open === "function"
        && typeof torrent_source !== "undefined") {
      try {
        pb.open(
          torrent_source.prefix + entry.mediaId + "#" + (Number(entry.episode) || 1),
          entry.mediaId);
        return Promise.resolve(null);
      } catch (e) {}
    }
    return callBackend("add_torrent", {
      id: entry.hash,
      media_id: Number(entry.mediaId) || 0,
      episode: Number(entry.episode) || 1,
      background: false
    }).then(function (files) {
      var file = pickEpisodeFile(files, Number(entry.episode) || 1);
      if (!file) {
        toast("No playable file in this torrent");
        return null;
      }
      return callBackend("status", {}).then(function () {
        openPlayer(file);
        return file;
      });
    });
  }

  function renderActiveTab() {
    if (state.activeLoading) {
      dom.pane.appendChild(el("div", "anesa_empty", "Loading active torrents…"));
      return;
    }
    if (state.activeError) {
      dom.pane.appendChild(el("div", "anesa_empty", "Failed to load active torrents: " + state.activeError));
      return;
    }
    if (state.active.length === 0) {
      dom.pane.appendChild(el("div", "anesa_empty", "No active torrents. Add one from Search."));
      return;
    }
    var list = el("div", "anesa_list");
    dom.pane.appendChild(list);

    state.active.forEach(function (t) {
      var lib = findLibEntry(t.hash, state.activeLibrary);
      var pct = Math.max(0, Math.min(100, (t.progress || 0) * 100)).toFixed(1) + "%";
      var subNodes = [];
      if (lib && lib.background) subNodes.push(el("span", "anesa_badge bg", "Background"));
      subNodes.push(el("span", "", pct));
      subNodes.push(el("span", "", "↓ " + fmtSpeed(t.speed && t.speed.down)));
      subNodes.push(el("span", "", "↑ " + fmtSpeed(t.speed && t.speed.up)));
      subNodes.push(el("span", "", "Peers: " + ((t.peers && t.peers.wires) || 0) + " (S:" + ((t.peers && t.peers.seeders) || 0) + "/L:" + ((t.peers && t.peers.leechers) || 0) + ")"));
      subNodes.push(el("span", "", fmtBytes(t.size && t.size.downloaded) + " / " + fmtBytes(t.size && t.size.total)));
      subNodes.push(el("span", "", "ETA: " + fmtEta(t.time && t.time.remaining)));

      var openFiles = function () {
        addTorrent(t.hash, {
          mediaId: lib && lib.mediaId ? lib.mediaId : 0,
          episode: lib && lib.episode ? lib.episode : 0,
          title: t.name || shortHash(t.hash),
          hash: t.hash
        });
      };

      var menuItems = [
        { id: "files", icon: "folder_open", title: "Open Files" },
        { id: "rescan", icon: "refresh", title: "Rescan" }
      ];
      if (lib && lib.background) {
        menuItems.push({ id: "remove_bg", icon: "stop_circle", title: "Remove Background" });
      }
      menuItems.push({ id: "details", icon: "info", title: "Details" });
      menuItems.push({ id: "delete", icon: "delete", title: "Delete" });

      addRow(list, {
        title: t.name || shortHash(t.hash),
        subNodes: subNodes,
        progress: Number(t.progress) || 0,
        actions: [
          { label: "Info", run: function () { openTorrentDetails(t.hash, t.name); } },
          { label: "Del", danger: true, run: function () { torrentAction("delete", t.hash, t.name); } }
        ],
        onPrimary: openFiles,
        onMenu: function () {
          showMenu(t.name || shortHash(t.hash), menuItems, function (choice) {
            if (!choice) return;
            if (choice.id === "files") openFiles();
            else if (choice.id === "details") openTorrentDetails(t.hash, t.name);
            else torrentAction(choice.id, t.hash, t.name);
          });
        }
      });
    });
  }

  function renderLibraryTab() {
    if (state.libraryLoading) {
      dom.pane.appendChild(el("div", "anesa_empty", "Loading library…"));
      return;
    }
    if (state.libraryError) {
      dom.pane.appendChild(el("div", "anesa_empty", "Failed to load library: " + state.libraryError));
      return;
    }

    var libHashes = {};
    state.library.forEach(function (e) {
      if (e && e.hash) libHashes[String(e.hash).toLowerCase()] = true;
    });
    var cachedOnly = state.cached.filter(function (h) {
      return h && !libHashes[String(h).toLowerCase()];
    });

    if (state.library.length === 0 && cachedOnly.length === 0) {
      dom.pane.appendChild(el("div", "anesa_empty", "Your torrent library is empty."));
      return;
    }

    var list = el("div", "anesa_list");
    dom.pane.appendChild(list);

    var mediaIndex = getMediaIndex();
    var groups = {};
    var groupOrder = [];
    state.library.forEach(function (entry) {
      var key = String(entry.mediaId || 0);
      if (!groups[key]) {
        groups[key] = [];
        groupOrder.push(key);
      }
      groups[key].push(entry);
    });

    groupOrder.forEach(function (key) {
      var entries = groups[key].slice().sort(function (a, b) {
        return (Number(a.episode) || 0) - (Number(b.episode) || 0);
      });
      var meta = mediaIndex[key];
      var groupTitle = meta && meta.title
        ? meta.title
        : (entries[0].name || shortHash(entries[0].hash));
      var header = el("div", "anesa_group_header");
      header.appendChild(el("div", "anesa_group_title", groupTitle));
      header.appendChild(el("div", "anesa_group_sub", entries.length + " episode(s)"));
      dom.pane.appendChild(header);
      var glist = el("div", "anesa_list");
      dom.pane.appendChild(glist);

      entries.forEach(function (entry) {
        var subNodes = [];
        if (entry.background) subNodes.push(el("span", "anesa_badge bg", "Background"));
        subNodes.push(el("span", "", Math.round((entry.progress || 0) * 100) + "%"));
        subNodes.push(el("span", "", fmtBytes(entry.size)));
        if (entry.date) {
          subNodes.push(el("span", "", new Date(entry.date).toLocaleDateString()));
        }

        var openFiles = function () {
          addTorrent(entry.hash, {
            mediaId: entry.mediaId || 0,
            episode: entry.episode || 0,
            title: entry.name || shortHash(entry.hash),
            hash: entry.hash
          });
        };
        var play = function () {
          playLibraryEntry(entry).catch(function (err) {
            toast("Playback failed: " + normalizeError(err));
          });
        };

        var menuItems = [
          { id: "play", icon: "play_arrow", title: "Play Episode" },
          { id: "files", icon: "folder_open", title: "Open Files" },
          { id: "rescan", icon: "refresh", title: "Rescan" }
        ];
        if (entry.background) {
          menuItems.push({ id: "remove_bg", icon: "stop_circle", title: "Remove Background" });
        }
        menuItems.push({ id: "details", icon: "info", title: "Details" });
        menuItems.push({ id: "delete", icon: "delete", title: "Delete" });

        addRow(glist, {
          title: "EP-" + (entry.episode || "?") + " · " + (entry.name || shortHash(entry.hash)),
          subNodes: subNodes,
          progress: Number(entry.progress) || 0,
          actions: [
            { label: "Play", run: play },
            { label: "Info", run: function () { openTorrentDetails(entry.hash, entry.name); } }
          ],
          onPrimary: play,
          onMenu: function () {
            showMenu(entry.name || shortHash(entry.hash), menuItems, function (choice) {
              if (!choice) return;
              if (choice.id === "play") play();
              else if (choice.id === "files") openFiles();
              else if (choice.id === "details") openTorrentDetails(entry.hash, entry.name);
              else torrentAction(choice.id, entry.hash, entry.name);
            });
          }
        });
      });
    });

    if (cachedOnly.length > 0) {
      dom.pane.appendChild(el("div", "anesa_section_label", "Cached Only (" + cachedOnly.length + ")"));
      var cList = el("div", "anesa_list");
      dom.pane.appendChild(cList);
      cachedOnly.forEach(function (hash) {
        var openCached = function () {
          addTorrent(hash, { title: shortHash(hash), hash: hash });
        };
        addRow(cList, {
          title: hash,
          subNodes: [el("span", "anesa_badge cached", "Cached")],
          actions: [
            { label: "Add", run: openCached },
            { label: "Del", danger: true, run: function () { torrentAction("delete", hash, shortHash(hash)); } }
          ],
          onPrimary: openCached,
          onMenu: function () {
            showMenu(shortHash(hash), [
              { id: "add", icon: "add", title: "Add & Open Files" },
              { id: "rescan", icon: "refresh", title: "Rescan" },
              { id: "details", icon: "info", title: "Details" },
              { id: "delete", icon: "delete", title: "Delete" }
            ], function (choice) {
              if (!choice) return;
              if (choice.id === "add") openCached();
              else if (choice.id === "details") openTorrentDetails(hash, shortHash(hash));
              else torrentAction(choice.id, hash, shortHash(hash));
            });
          }
        });
      });
    }
  }

  function renderFilesView(view) {
    renderViewHeader(view.title || "Torrent Files");
    var data = view.data || {};
    var files = Array.isArray(data.files) ? data.files : [];
    if (files.length === 0) {
      dom.pane.appendChild(el("div", "anesa_empty", "No files reported for this torrent."));
      return;
    }
    var list = el("div", "anesa_list");
    dom.pane.appendChild(list);

    files.forEach(function (file) {
      var playable = isVideoFile(file);
      var subNodes = [];
      subNodes.push(el("span", "anesa_badge" + (playable ? " video" : ""), playable ? "Video" : "File"));
      if (file.type) subNodes.push(el("span", "", file.type));
      subNodes.push(el("span", "", fmtBytes(file.size)));

      var openDetails = function () {
        openTorrentDetails(file.hash || data.hash, file.name, file);
      };

      addRow(list, {
        title: file.name || file.path || "File #" + file.id,
        subNodes: subNodes,
        actions: [{ label: "Info", run: openDetails }],
        onPrimary: function () {
          if (playable && file.url) {
            openPlayer(file);
          } else {
            toast("Not a playable video file");
            openDetails();
          }
        },
        onMenu: function () {
          var items = [];
          if (playable && file.url) items.push({ id: "play", icon: "play_arrow", title: "Play" });
          items.push({ id: "details", icon: "info", title: "File Details" });
          showMenu(file.name || "File", items, function (choice) {
            if (!choice) return;
            if (choice.id === "play") openPlayer(file);
            else openDetails();
          });
        }
      });
    });
  }

  function renderDetailsView(view) {
    renderViewHeader("Details — " + (view.title || ""));
    var data = view.data || {};
    if (data.note) {
      var note = el("div", "anesa_banner info");
      note.appendChild(el("span", "", data.note));
      dom.pane.appendChild(note);
    }

    var kv = el("div", "anesa_kv");
    function addKV(k, v) {
      kv.appendChild(el("div", "anesa_kv_k", k));
      kv.appendChild(el("div", "anesa_kv_v", v === undefined || v === null || v === "" ? "-" : String(v)));
    }

    if (data.kind === "discovery" && data.item) {
      var it = data.item;
      addKV("Title", it.title);
      addKV("Source", it.source);
      addKV("Size", it.size + (it.sizeBytes ? " (" + fmtBytes(it.sizeBytes) + ")" : ""));
      addKV("Seeders / Leechers", (it.seeders != null ? it.seeders : "-") + " / " + (it.leechers != null ? it.leechers : "-"));
      if (it.downloads != null) addKV("Downloads", it.downloads);
      if (it.category) addKV("Category", it.category);
      if (it.published) addKV("Published", it.published);
      if (it.infoHash) addKV("Infohash", it.infoHash);
      if (it.link) addKV("Page Link", it.link);
    } else {
      addKV("Infohash", data.hash);
      if (data.info) {
        addKV("Name", data.info.name);
        addKV("Progress", ((data.info.progress || 0) * 100).toFixed(2) + "%");
        addKV("Size", fmtBytes(data.info.size && data.info.size.downloaded) + " / " + fmtBytes(data.info.size && data.info.size.total) + " (↑ " + fmtBytes(data.info.size && data.info.size.uploaded) + ")");
        addKV("Speed", "↓ " + fmtSpeed(data.info.speed && data.info.speed.down) + "  ↑ " + fmtSpeed(data.info.speed && data.info.speed.up));
        addKV("Peers", "Seeders: " + ((data.info.peers && data.info.peers.seeders) || 0) + ", Leechers: " + ((data.info.peers && data.info.peers.leechers) || 0) + ", Wires: " + ((data.info.peers && data.info.peers.wires) || 0));
        addKV("ETA / Elapsed", fmtEta(data.info.time && data.info.time.remaining) + " / " + fmtEta(data.info.time && data.info.time.elapsed));
      }
      if (data.file) {
        addKV("File Path", data.file.path || data.file.name);
        addKV("File Name", data.file.name);
        addKV("MIME Type", data.file.type);
        addKV("File Size", fmtBytes(data.file.size));
      }
      if (data.fileInfo) {
        addKV("File Progress", ((data.fileInfo.progress || 0) * 100).toFixed(2) + "%");
        addKV("Selections", data.fileInfo.selections);
      }
      if (data.protocol) {
        var p = data.protocol;
        addKV("DHT", p.dht ? "Enabled" : "Disabled");
        addKV("LSD", p.lsd ? "Enabled" : "Disabled");
        addKV("PeX", p.pex ? "Enabled" : "Disabled");
        addKV("NAT", p.nat ? "Enabled" : "Disabled");
        addKV("Port Forwarding", p.forwarding ? "Active" : "Inactive");
        addKV("Persisting", p.persisting ? "Yes" : "No");
        addKV("Streaming", p.streaming ? "Yes" : "No");
      }
    }
    dom.pane.appendChild(kv);
  }

  function renderSettingsTab() {
    if (state.settingsLoading && !state.appSettings) {
      dom.pane.appendChild(el("div", "anesa_empty", "Loading settings…"));
      return;
    }
    if (state.settingsError && !state.appSettings) {
      dom.pane.appendChild(el("div", "anesa_empty", "Failed to load settings: " + state.settingsError));
      return;
    }

    var app = state.appSettings || {};
    var cs = mergeClientSettings(app.torrentSettings);
    var activeDownloadDir = app.torrentPath || (state.status && state.status.downloadDir) || "(default)";
    var list = el("div", "anesa_list");
    dom.pane.appendChild(list);

    addRow(list, {
      title: "Download Folder",
      subtitle: "Absolute directory where torrent files are stored",
      value: activeDownloadDir,
      onPrimary: function () {
        promptText("Download Folder", "Enter an existing absolute folder path:", 512, activeDownloadDir === "(default)" ? "" : activeDownloadDir, function (val) {
          if (val === null || !val.trim()) return;
          callBackend("set_download_dir", { path: val.trim() }).then(function (updated) {
            state.appSettings = updated;
            toast("Download folder updated");
            render();
          }).catch(function (err) {
            toast("Invalid folder: " + normalizeError(err));
          });
        });
      }
    });

    addRow(list, {
      title: "Check Available Space",
      subtitle: "Inspect free disk space on the download directory",
      value: "Check",
      onPrimary: function () {
        callBackend("torrent_check_available_space", {}).then(function (bytes) {
          toast("Available space: " + fmtBytes(bytes));
        }).catch(function (err) {
          toast("Check failed: " + normalizeError(err));
        });
      }
    });

    addRow(list, {
      title: "Incoming Port Check",
      subtitle: "Probe whether the torrent port is reachable (~30s)",
      value: state.incomingStatus || "Test",
      onPrimary: function () {
        confirmDialog("Incoming Port Check", "This test can take up to 30 seconds. Check incoming connections on port " + (cs.torrentPort || 0) + "?", function (ok) {
          if (!ok) return;
          state.incomingStatus = "Testing…";
          render();
          callBackend("torrent_check_incoming_connections", { port: cs.torrentPort || 0 }).then(function (openPort) {
            state.incomingStatus = openPort ? "Reachable" : "Blocked / Closed";
            toast("Incoming connections: " + state.incomingStatus);
            render();
          }).catch(function (err) {
            state.incomingStatus = "Error";
            toast("Probe failed: " + normalizeError(err));
            render();
          });
        });
      }
    });

    addRow(list, {
      title: "Disable DHT",
      subtitle: "When ON, Distributed Hash Table is disabled",
      value: cs.torrentDht ? "ON (Disabled)" : "OFF (Enabled)",
      onPrimary: function () { saveClientSettings({ torrentDht: !cs.torrentDht }); }
    });

    addRow(list, {
      title: "Disable PeX",
      subtitle: "When ON, Peer Exchange is disabled",
      value: cs.torrentPex ? "ON (Disabled)" : "OFF (Enabled)",
      onPrimary: function () { saveClientSettings({ torrentPex: !cs.torrentPex }); }
    });

    addRow(list, {
      title: "Streamed Download",
      subtitle: "Prioritize sequential pieces for playback",
      value: cs.torrentStreamedDownload ? "ON" : "OFF",
      onPrimary: function () { saveClientSettings({ torrentStreamedDownload: !cs.torrentStreamedDownload }); }
    });

    addRow(list, {
      title: "Persist Torrents",
      subtitle: "Keep downloaded torrent data across sessions",
      value: cs.torrentPersist ? "ON" : "OFF",
      onPrimary: function () { saveClientSettings({ torrentPersist: !cs.torrentPersist }); }
    });

    addRow(list, {
      title: "Download Speed Limit (MB/s)",
      subtitle: "0 or negative means unlimited",
      value: cs.torrentSpeed <= 0 ? "Unlimited" : cs.torrentSpeed + " MB/s",
      onPrimary: function () {
        var presets = [0, 5, 10, 20, 40, 80];
        var labels = presets.map(function (v) { return v === 0 ? "Unlimited" : v + " MB/s"; });
        labels.push("Custom…");
        showChoiceList("Download Speed Limit", labels, presets.indexOf(cs.torrentSpeed), function (idx) {
          if (idx === null) return;
          if (idx < presets.length) {
            saveClientSettings({ torrentSpeed: presets[idx] });
            return;
          }
          promptText("Custom Speed Limit", "Enter limit in MB/s (0 = unlimited):", 10, String(cs.torrentSpeed), function (val) {
            if (val === null) return;
            var n = parseFloat(val);
            if (!isFinite(n) || n < 0 || n > 10000) {
              toast("Invalid speed limit");
              return;
            }
            saveClientSettings({ torrentSpeed: n });
          });
        });
      }
    });

    addRow(list, {
      title: "Connection Budget",
      subtitle: "Global peer connection limit (10-5000)",
      value: String(cs.connectionBudget),
      onPrimary: function () {
        promptText("Connection Budget", "Enter global limit (10-5000):", 5, String(cs.connectionBudget), function (val) {
          if (val === null) return;
          var n = parseInt(val, 10);
          if (isNaN(n) || n < 10 || n > 5000) {
            toast("Must be between 10 and 5000");
            return;
          }
          saveClientSettings({ connectionBudget: n });
        });
      }
    });

    addRow(list, {
      title: "Max Connections per Torrent",
      subtitle: "Per-torrent peer connection cap (1-1000)",
      value: String(cs.maxConns),
      onPrimary: function () {
        promptText("Max Connections", "Enter per-torrent limit (1-1000):", 4, String(cs.maxConns), function (val) {
          if (val === null) return;
          var n = parseInt(val, 10);
          if (isNaN(n) || n < 1 || n > 1000) {
            toast("Must be between 1 and 1000");
            return;
          }
          saveClientSettings({ maxConns: n });
        });
      }
    });

    addRow(list, {
      title: "Torrent Port",
      subtitle: "TCP/UDP listen port (0 = random, 1-65535)",
      value: String(cs.torrentPort),
      onPrimary: function () {
        promptText("Torrent Port", "Enter port (0-65535):", 5, String(cs.torrentPort), function (val) {
          if (val === null) return;
          var n = parseInt(val, 10);
          if (isNaN(n) || n < 0 || n > 65535) {
            toast("Port must be between 0 and 65535");
            return;
          }
          saveClientSettings({ torrentPort: n });
        });
      }
    });

    addRow(list, {
      title: "DHT Port",
      subtitle: "DHT UDP port (0 = random, 1-65535)",
      value: String(cs.dhtPort),
      onPrimary: function () {
        promptText("DHT Port", "Enter port (0-65535):", 5, String(cs.dhtPort), function (val) {
          if (val === null) return;
          var n = parseInt(val, 10);
          if (isNaN(n) || n < 0 || n > 65535) {
            toast("Port must be between 0 and 65535");
            return;
          }
          saveClientSettings({ dhtPort: n });
        });
      }
    });

    addRow(list, {
      title: "DoH Resolver URL",
      subtitle: "DNS-over-HTTPS endpoint (empty = system DNS)",
      value: app.doh || "System DNS",
      onPrimary: function () {
        promptText("DoH URL", "Enter https:// DoH URL (blank for system DNS):", 256, app.doh || "", function (val) {
          if (val === null) return;
          var trimmed = val.trim();
          if (trimmed && trimmed.indexOf("https://") !== 0) {
            toast("DoH URL must start with https://");
            return;
          }
          callBackend("set_doh", { dns: trimmed }).then(function (updated) {
            state.appSettings = updated;
            toast("DoH updated");
            render();
          }).catch(function (err) {
            toast("DoH update failed: " + normalizeError(err));
          });
        });
      }
    });

    addRow(list, {
      title: "NZB / Usenet",
      subtitle: "Not implemented in anesa-core backend",
      value: "Unsupported",
      staticRow: true
    });
  }

  // ----------------------------- Dedicated Player -----------------------------

  function sendFrameCmd(vcmd, val) {
    if (!player.isElectron || !player.iframe) return;
    if (vcmd === "quality") player.lastQuality = val;
    if (vcmd === "audiolang") player.lastAudioLang = val;
    var msg = JSON.stringify({ vcmd: vcmd, val: val });
    if (!player.iframeReady || !player.iframe.contentWindow) {
      player.cmdQueue.push(msg);
      return;
    }
    try {
      player.iframe.contentWindow.postMessage(msg, window.location.origin);
    } catch (e) {}
  }

  function flushFrameQueue() {
    if (!player.iframe || !player.iframe.contentWindow) return;
    var queue = player.cmdQueue.slice();
    player.cmdQueue = [];
    for (var i = 0; i < queue.length; i++) {
      try {
        player.iframe.contentWindow.postMessage(queue[i], window.location.origin);
      } catch (e) {}
    }
    if (player.lastQuality !== null) {
      try {
        player.iframe.contentWindow.postMessage(JSON.stringify({ vcmd: "quality", val: player.lastQuality }), window.location.origin);
      } catch (e) {}
    }
    if (player.lastAudioLang !== null) {
      try {
        player.iframe.contentWindow.postMessage(JSON.stringify({ vcmd: "audiolang", val: player.lastAudioLang }), window.location.origin);
      } catch (e) {}
    }
  }

  function onPlayerFrameMessage(e) {
    if (!player.open || !player.isElectron || !player.iframe) return;
    if (e.source !== player.iframe.contentWindow) return;
    var data;
    try {
      data = typeof e.data === "string" ? JSON.parse(e.data) : e.data;
    } catch (err) {
      return;
    }
    if (!data || !("vcmd" in data)) return;
    var cmd = data.vcmd;
    var val = data.val;

    if (cmd === "initializing" || cmd === "ready") {
      player.iframeReady = true;
      flushFrameQueue();
      if (val && typeof val === "object") applyFrameTiming(val);
    } else if (cmd === "time" || cmd === "seek") {
      if (val && typeof val === "object") applyFrameTiming(val);
    } else if (cmd === "play") {
      player.playing = true;
      player.ended = false;
      updatePlayerUi();
    } else if (cmd === "pause") {
      player.playing = false;
      updatePlayerUi();
    } else if (cmd === "complete") {
      player.playing = false;
      player.ended = true;
      updatePlayerUi();
      showPlayerControls(true);
    }
  }

  function applyFrameTiming(timing) {
    var pos = Number(timing.position) || 0;
    var dur = Number(timing.duration) || 0;
    var buf = Number(timing.buffer) || 0;
    if (isFinite(pos) && pos >= 0) player.posMs = Math.round(pos * 1000);
    if (isFinite(dur) && dur > 0) player.durMs = Math.round(dur * 1000);
    if (isFinite(buf) && player.durMs > 0) {
      player.bufPct = Math.max(0, Math.min(100, (buf * 1000 / player.durMs) * 100));
    }
    updatePlayerUi();
    renderActiveSubtitle();
  }

  // ------------------- Episode torrent resolution -------------------

  function releaseIdentifier(release) {
    if (!release) return "";
    return release.magnet || release.torrentUrl || release.infoHash || "";
  }

  function releaseStoreKey(mediaId, episode) {
    return "torrent_release_" + mediaId + "_" + episode;
  }

  function storedRelease(mediaId, episode) {
    try {
      return _JSAPI.storeGet(releaseStoreKey(mediaId, episode), "");
    } catch (e) {
      return "";
    }
  }

  function rememberRelease(mediaId, episode, identifier) {
    try {
      _JSAPI.storeSet(releaseStoreKey(mediaId, episode), String(identifier || ""));
    } catch (e) {}
  }

  function releaseLabel(release) {
    var bits = [];
    var parsed = release.parsed || {};
    if (parsed.resolution) bits.push(parsed.resolution + "p");
    if (parsed.group) bits.push(parsed.group);
    if (parsed.batch) bits.push("batch");
    if (release.seeders != null) bits.push(release.seeders + " seeds");
    if (release.size) bits.push(release.size);
    var prefix = bits.length ? "[" + bits.join("] [") + "] " : "";
    return esc(prefix + (release.title || "Untitled release"));
  }

  function chooseRelease(results) {
    return new Promise(function (resolve) {
      if (!results || !results.length) {
        resolve(null);
        return;
      }
      var labels = results.map(releaseLabel);
      if (typeof listOrder !== "undefined" && listOrder && listOrder.showList) {
        listOrder.showList("Select Release", labels, 0, function (selected) {
          var value = selected == null ? null : results[selected];
          /* Let the picker finish closing before starting playback. */
          setTimeout(function () { resolve(value); }, 0);
        }, true, "", true);
      } else {
        resolve(results[0]);
      }
    });
  }

  function matchTorrent(media, episode) {
    var titles = media && media.titles && media.titles.length
      ? media.titles
      : [media && media.title];
    titles = titles.filter(function (title) {
      return title && String(title).trim().length >= 3;
    });
    return callBackend("discover_match", {
      titles: titles,
      episode: episode,
      episode_count: (media && media.episodeCount) || 0,
      year: (media && media.year) || 0,
      format: (media && media.format) || "TV",
      quality: 1080,
      limit: 20
    });
  }

  function parseFileEpisode(name) {
    var text = String(name || "");
    var m = text.match(/S\d{1,2}E(\d{1,4})/i);
    if (m) return { start: Number(m[1]), end: Number(m[1]) };
    m = text.match(/(?:^|[\s\[\(])(\d{1,4})\s*[-~]\s*(\d{1,4})(?:v\d)?(?:[\s\]\)]|$)/);
    if (m && Number(m[1]) < 1900 && Number(m[2]) < 1900) {
      return { start: Number(m[1]), end: Number(m[2]) };
    }
    m = text.match(/\s-\s(\d{1,4})(?:v\d)?(?:\s|\[|\(|$)/) ||
      text.match(/\bE(?:P)?\s?(\d{1,4})(?:v\d)?\b/i) ||
      text.match(/\[(\d{1,4})(?:v\d)?\]/) ||
      text.match(/(?:^|\s)(\d{1,4})(?:v\d)?\s*(?:\[|\(|$)/);
    if (m) {
      var ep = Number(m[1]);
      if (ep > 0 && ep < 1900) return { start: ep, end: ep };
    }
    return null;
  }

  function pickEpisodeFile(files, episode) {
    var videos = (files || []).filter(isVideoFile);
    if (!videos.length) return null;
    var exact = [];
    var ranges = [];
    for (var i = 0; i < videos.length; i++) {
      var parsed = parseFileEpisode(videos[i].name || videos[i].path || "");
      if (!parsed) continue;
      if (parsed.start === episode && parsed.end === episode) exact.push(videos[i]);
      else if (parsed.start <= episode && parsed.end >= episode) ranges.push(videos[i]);
    }
    var bySize = function (a, b) { return (Number(b.size) || 0) - (Number(a.size) || 0); };
    if (exact.length) return exact.sort(bySize)[0];
    if (ranges.length) return ranges.sort(bySize)[0];
    /* A single video is unambiguous; never guess inside a multi-file batch. */
    if (videos.length === 1) return videos[0];
    return null;
  }

  function addRelease(media, episode, release, candidates) {
    var identifier = releaseIdentifier(release);
    if (!identifier) {
      return Promise.reject(new Error("Release has no usable torrent link"));
    }
    return callBackend("add_torrent", {
      id: identifier,
      media_id: media.id,
      episode: episode,
      background: false
    }).then(function (files) {
      var file = pickEpisodeFile(files, episode);
      if (!file || !file.url) {
        throw new Error("No playable video file for episode " + episode);
      }
      rememberRelease(media.id, episode, release.infoHash || identifier);
      rememberMedia(media);
      /* Refresh the active stream port before the native player validates
         the loopback URL. */
      return callBackend("status", {}).then(function () {
        return {
          file: file,
          release: release,
          candidates: candidates || [release],
          media: media,
          episode: episode
        };
      });
    });
  }

  function resolveEpisode(media, episode, forcePicker) {
    if (!media || !media.id) {
      return Promise.reject(new Error("Missing anime data"));
    }
    episode = Math.max(1, Number(episode) || 1);

    function searchFresh() {
      toast("Searching episode " + episode + " torrent...");
      return matchTorrent(media, episode).then(function (results) {
        if (!results || !results.length) {
          throw new Error("No torrent found for episode " + episode);
        }
        var remembered = forcePicker ? "" : storedRelease(media.id, episode);
        var chosen = null;
        if (remembered) {
          for (var i = 0; i < results.length; i++) {
            var key = results[i].infoHash || releaseIdentifier(results[i]);
            if (key && String(key) === remembered) {
              chosen = results[i];
              break;
            }
          }
        }
        if (chosen) {
          return addRelease(media, episode, chosen, results);
        }
        /* Show every match with the best one preselected. */
        return chooseRelease(results).then(function (picked) {
          if (!picked) return null;
          return addRelease(media, episode, picked, results);
        });
      });
    }

    return callBackend("torrent_library", {})
      .catch(function () { return []; })
      .then(function (library) {
        var entries = Array.isArray(library) ? library : [];
        for (var i = 0; i < entries.length; i++) {
          var entry = entries[i];
          if (Number(entry.mediaId) === Number(media.id) &&
              Number(entry.episode) === Number(episode)) {
            /* Already downloaded: no selection needed. */
            return addRelease(media, episode, {
              magnet: entry.hash,
              infoHash: entry.hash,
              title: entry.name || entry.hash,
              parsed: {}
            }, []).catch(function () {
              return searchFresh();
            });
          }
        }
        return searchFresh();
      });
  }

  function openResolvedPlayer(resolved) {
    if (!resolved) return null;
    player.media = resolved.media;
    player.episode = resolved.episode;
    player.matchCandidates = resolved.candidates || [];
    openPlayer(resolved.file, resolved.media, resolved.episode);
    if (dom.playerSourcesBtn) {
      dom.playerSourcesBtn.style.display =
        player.matchCandidates.length > 1 ? "" : "none";
    }
    updatePlayerUi();
    fetchSkipRanges(resolved.media, resolved.episode);
    return resolved.file;
  }

  function playEpisode(media, episode, forcePicker) {
    return resolveEpisode(media, episode, forcePicker).then(function (resolved) {
      return openResolvedPlayer(resolved);
    }).catch(function (err) {
      toast("Torrent playback failed: " + normalizeError(err));
      return null;
    });
  }

  function openReleasePicker() {
    if (!player.matchCandidates || !player.matchCandidates.length) return;
    var media = player.media;
    var episode = player.episode;
    var candidates = player.matchCandidates;
    chooseRelease(candidates).then(function (release) {
      if (!release) return;
      closePlayer();
      addRelease(media, episode, release, candidates).then(function (resolved) {
        openResolvedPlayer(resolved);
      }).catch(function (err) {
        toast("Failed to switch release: " + normalizeError(err));
      });
    });
  }

  function fetchSkipRanges(media, episode) {
    player.skipRanges = [];
    player.lastSkipLabel = null;
    if (!media || !media.idMal || !episode) return;
    var url = "https://api.aniskip.com/v2/skip-times/" + media.idMal + "/" + episode +
      "?episodeLength=0&types%5B%5D=ed&types%5B%5D=mixed-ed&types%5B%5D=mixed-op&types%5B%5D=op&types%5B%5D=recap";
    callBackend("proxy_fetch", { url: url, method: "GET" }).then(function (res) {
      if (!res || res.status !== 200 || !res.bodyBase64) return;
      var text;
      try {
        text = atob(res.bodyBase64);
      } catch (e) {
        return;
      }
      var data;
      try {
        data = JSON.parse(text);
      } catch (e) {
        return;
      }
      if (!data || !data.found || !data.results) return;
      for (var i = 0; i < data.results.length; i++) {
        var item = data.results[i] || {};
        var interval = item.interval || {};
        var start = Number(interval.startTime);
        var end = Number(interval.endTime);
        if (!(end > start)) continue;
        var label = "Skip";
        if (item.skipType === "op" || item.skipType === "mixed-op") label = "Skip Intro";
        else if (item.skipType === "ed" || item.skipType === "mixed-ed") label = "Skip Outro";
        player.skipRanges.push({ start: start * 1000, end: end * 1000, label: label });
      }
    }).catch(function () {});
  }

  function activeSkipRange() {
    var pos = player.posMs;
    for (var i = 0; i < player.skipRanges.length; i++) {
      var range = player.skipRanges[i];
      if (pos >= range.start - 1500 && pos <= range.end) return range;
    }
    return null;
  }

  function skipActiveRange() {
    var range = activeSkipRange();
    if (range) seekToMs(range.end + 500);
  }

  function openPlayer(file, media, episode) {
    if (!file || !file.url) {
      toast("Missing stream URL");
      return;
    }
    player.media = media || null;
    player.episode = Number(episode) || 0;
    /* Prefer the original AnimeTV player for every torrent file. */
    if (typeof pb !== "undefined" && pb && typeof pb.play_torrent_file === "function") {
      var media = player.media;
      var episode = player.episode;
      try {
        if (state.open) close();
      } catch (e) {}
      try {
        pb.play_torrent_file(file, media, episode);
        return;
      } catch (err) {
        toast("Falling back to internal player: " + normalizeError(err));
      }
    }
    stopActivePolling();

    player.open = true;
    player.isElectron = isElectronEnv();
    player.url = String(file.url);
    player.title = String(file.name || file.path || "Torrent Video");
    player.hash = String(file.hash || "");
    player.fileId = Number(file.id) || 0;
    player.posMs = 0;
    player.durMs = 0;
    player.bufPct = 0;
    player.playing = true;
    player.ended = false;
    player.iframeReady = false;
    player.cmdQueue = [];
    player.tracks = [];
    player.selectedTrack = null;
    player.lastSubText = "";
    player.lastSubAlign = "";
    player.matchCandidates = [];
    player.skipRanges = [];
    player.lastSkipLabel = null;
    if (dom.playerSourcesBtn) dom.playerSourcesBtn.style.display = "none";
    if (dom.playerSkipBtn) dom.playerSkipBtn.style.display = "none";

    dom.playerTitle.textContent = player.title;
    dom.subLayer.innerHTML = "";
    dom.playerSubStatus.textContent = "Subtitles: Loading…";
    dom.player.classList.add("active");
    dom.player.classList.remove("controls_hidden");
    document.body.classList.add("anesa_playing");

    if (player.isElectron) {
      dom.player.classList.add("electron_mode");
      dom.playerFrameWrap.innerHTML = "";
      var iframe = document.createElement("iframe");
      iframe.id = "anesa_player_frame";
      iframe.allow = "autoplay; fullscreen";
      var frameUrl = player.url;
      // Keep loopback playback same-origin over https (no mixed content).
      if (/^http:\/\/(127\.0\.0\.1|localhost|\[::1\])(:\d+)?\//.test(frameUrl)) {
        frameUrl = window.location.origin + "/__torrentstream/?url=" + encodeURIComponent(frameUrl);
      }
      iframe.src = "/__view/ui/player.html?" + frameUrl;
      dom.playerFrameWrap.appendChild(iframe);
      player.iframe = iframe;
    } else {
      dom.player.classList.remove("electron_mode");
      document.body.classList.add("playback_on_video");
      try { _JSAPI.setLandscape(true); } catch (e) {}
      try { _JSAPI.videoSetUrl(player.url); } catch (e) {}
      startAndroidPoll();
    }

    loadSubtitles(player.hash, player.fileId);
    updatePlayerUi();
    showPlayerControls();
  }

  function closePlayer() {
    if (!player.open) return;
    player.open = false;
    if (player.pollTimer) {
      clearInterval(player.pollTimer);
      player.pollTimer = null;
    }
    if (player.hideTimer) {
      clearTimeout(player.hideTimer);
      player.hideTimer = null;
    }
    if (player.isElectron) {
      if (dom.playerFrameWrap) dom.playerFrameWrap.innerHTML = "";
      player.iframe = null;
      player.iframeReady = false;
      player.cmdQueue = [];
    } else {
      try { _JSAPI.videoSetUrl(""); } catch (e) {}
      try { _JSAPI.setLandscape(false); } catch (e) {}
      document.body.classList.remove("playback_on_video");
    }
    document.body.classList.remove("anesa_playing");
    dom.player.classList.remove("active");
    dom.player.classList.remove("electron_mode");
    dom.player.classList.remove("controls_hidden");
    dom.subLayer.innerHTML = "";
    maybeStartActivePolling();
  }

  function startAndroidPoll() {
    if (player.pollTimer) clearInterval(player.pollTimer);
    player.pollTimer = setInterval(function () {
      if (!player.open || player.isElectron) return;
      try {
        var pos = Number(_JSAPI.videoGetPosition()) || 0;
        var dur = Number(_JSAPI.videoGetDuration()) || 0;
        var playing = !!_JSAPI.videoIsPlaying();
        var buf = Number(_JSAPI.videoBufferPercent());
        player.posMs = pos >= 0 ? pos : 0;
        if (dur > 0) player.durMs = dur;
        player.playing = playing;
        player.bufPct = buf >= 0 ? Math.max(0, Math.min(100, buf)) : 0;
        if (player.durMs > 0 && !playing && player.posMs >= player.durMs - 1000) {
          player.ended = true;
          showPlayerControls(true);
        }
      } catch (e) {}
      updatePlayerUi();
      renderActiveSubtitle();
    }, 250);
  }

  function togglePlayPause() {
    if (player.ended) {
      player.ended = false;
      seekToMs(0);
      setPlaying(true);
      return;
    }
    setPlaying(!player.playing);
  }

  function setPlaying(play) {
    player.playing = !!play;
    if (player.isElectron) {
      sendFrameCmd(play ? "play" : "pause", play ? 1 : 0);
    } else {
      try { _JSAPI.videoPlay(!!play); } catch (e) {}
    }
    updatePlayerUi();
  }

  function seekToMs(ms) {
    var target = Math.max(0, Math.round(Number(ms) || 0));
    if (player.durMs > 0 && target > player.durMs) target = player.durMs;
    player.posMs = target;
    player.ended = false;
    if (player.isElectron) {
      sendFrameCmd("seek", target / 1000);
    } else {
      try { _JSAPI.videoSetPosition(target); } catch (e) {}
    }
    updatePlayerUi();
    renderActiveSubtitle();
  }

  function seekRelativeMs(delta) {
    seekToMs(player.posMs + delta);
  }

  function updatePlayerUi() {
    if (!dom.playerTimeCur) return;
    dom.playerTimeCur.textContent = fmtTimeMs(player.posMs);
    dom.playerTimeDur.textContent = fmtTimeMs(player.durMs);
    var pct = player.durMs > 0 ? Math.max(0, Math.min(100, (player.posMs / player.durMs) * 100)) : 0;
    dom.playerSeekVal.style.width = pct.toFixed(2) + "%";
    dom.playerSeekBuf.style.width = player.bufPct.toFixed(2) + "%";

    if (dom.playerPlayBtn) {
      dom.playerPlayBtn.innerHTML = "";
      if (player.ended) {
        dom.playerPlayBtn.appendChild(iconEl("replay"));
        dom.playerPlayBtn.appendChild(document.createTextNode("Replay"));
      } else if (player.playing) {
        dom.playerPlayBtn.appendChild(iconEl("pause"));
        dom.playerPlayBtn.appendChild(document.createTextNode("Pause"));
      } else {
        dom.playerPlayBtn.appendChild(iconEl("play_arrow"));
        dom.playerPlayBtn.appendChild(document.createTextNode("Play"));
      }
    }
    if (dom.playerSkipBtn) {
      var range = activeSkipRange();
      var label = range ? range.label : "";
      if (label !== player.lastSkipLabel) {
        player.lastSkipLabel = label;
        dom.playerSkipBtn.style.display = label ? "" : "none";
        if (label) {
          dom.playerSkipBtn.innerHTML = "";
          dom.playerSkipBtn.appendChild(iconEl("fast_forward"));
          dom.playerSkipBtn.appendChild(document.createTextNode(label));
        }
      }
    }
    updateSubtitleLabel();
  }

  function showPlayerControls(keepOpen) {
    if (!dom.player) return;
    dom.player.classList.remove("controls_hidden");
    if (player.hideTimer) {
      clearTimeout(player.hideTimer);
      player.hideTimer = null;
    }
    if (!keepOpen && player.playing) {
      player.hideTimer = setTimeout(function () {
        if (player.open && player.playing) {
          dom.player.classList.add("controls_hidden");
        }
      }, CONTROLS_HIDE_MS);
    }
  }

  // ----------------------------- Subtitles -----------------------------

  function fileKey(hash, id) {
    return String(hash || "").toLowerCase() + ":" + Number(id || 0);
  }

  function loadSubtitles(hash, id) {
    if (!hash) {
      updateSubtitleLabel();
      return;
    }
    callBackend("torrent_tracks", { hash: hash, id: id }).then(function (tracks) {
      if (!player.open || player.hash !== hash || player.fileId !== id) return;
      player.tracks = Array.isArray(tracks) ? tracks : [];
      var defTrack = null;
      for (var i = 0; i < player.tracks.length; i++) {
        if (player.tracks[i] && player.tracks[i].default) {
          defTrack = player.tracks[i];
          break;
        }
      }
      if (!defTrack && player.tracks.length > 0) defTrack = player.tracks[0];
      player.selectedTrack = defTrack ? defTrack.number : null;
      updateSubtitleLabel();
      renderActiveSubtitle();
    }).catch(function () {
      updateSubtitleLabel();
    });

    callBackend("torrent_subtitles", { hash: hash, id: id }).catch(function () {});
  }

  function handleSubtitleEvent(payload) {
    var hash = payload && payload.hash;
    var id = payload && payload.id;
    var sub = payload && payload.subtitle;
    var trackNumber = payload && payload.trackNumber;
    if (!hash || !sub || typeof sub.text !== "string") return;

    var key = fileKey(hash, id);
    if (!player.cuesByFile[key]) player.cuesByFile[key] = [];
    var cues = player.cuesByFile[key];
    var cue = {
      text: sub.text,
      time: Number(sub.time) || 0,
      duration: Number(sub.duration) || 0,
      trackNumber: Number(trackNumber)
    };
    // Avoid duplicates on re-subscribe
    var dup = false;
    for (var i = Math.max(0, cues.length - 50); i < cues.length; i++) {
      var prev = cues[i];
      if (prev.trackNumber === cue.trackNumber && prev.time === cue.time && prev.text === cue.text) {
        dup = true;
        break;
      }
    }
    if (!dup) {
      // Keep cues ordered by timestamp so fallback durations match the next cue.
      if (cues.length === 0 || cues[cues.length - 1].time <= cue.time) {
        cues.push(cue);
      } else {
        var insertAt = cues.length;
        for (var k = cues.length - 1; k >= 0; k--) {
          if (cues[k].time <= cue.time) {
            insertAt = k + 1;
            break;
          }
          insertAt = k;
        }
        cues.splice(insertAt, 0, cue);
      }
      if (cues.length > 10000) cues.splice(0, 2000);
    }

    for (var w = 0; w < subtitleWatchers.length; w++) {
      var watcher = subtitleWatchers[w];
      if (watcher.key === key) {
        try {
          watcher.cb(cues, watcher.trackNumber);
        } catch (e) {}
      }
    }

    if (player.open && fileKey(player.hash, player.fileId) === key) {
      renderActiveSubtitle();
    }
  }

  /* Stream soft-subtitle cues for a torrent file to an external renderer
     (the main pb player). Returns a handle with dispose(). */
  function watchSubtitles(hash, id, cb) {
    var key = fileKey(hash, id);
    var watcher = { key: key, cb: cb, trackNumber: null, disposed: false };
    subtitleWatchers.push(watcher);
    function emit() {
      if (watcher.disposed) return;
      try {
        cb(player.cuesByFile[key] || [], watcher.trackNumber);
      } catch (e) {}
    }
    callBackend("torrent_tracks", { hash: hash, id: id }).then(function (tracks) {
      if (watcher.disposed) return;
      var list = Array.isArray(tracks) ? tracks : [];
      var chosen = null;
      for (var i = 0; i < list.length; i++) {
        if (list[i] && list[i].default) { chosen = list[i]; break; }
      }
      if (!chosen) {
        for (var j = 0; j < list.length; j++) {
          if (list[j] && String(list[j].type || "").toLowerCase().indexOf("text") >= 0) {
            chosen = list[j];
            break;
          }
        }
      }
      if (!chosen && list.length) chosen = list[0];
      watcher.trackNumber = chosen ? Number(chosen.number) : null;
      emit();
    }).catch(function () { emit(); });
    callBackend("torrent_subtitles", { hash: hash, id: id }).catch(function () {});
    setTimeout(emit, 0);
    return {
      dispose: function () {
        watcher.disposed = true;
        var idx = subtitleWatchers.indexOf(watcher);
        if (idx >= 0) subtitleWatchers.splice(idx, 1);
      }
    };
  }

  function updateSubtitleLabel() {
    if (!dom.playerSubStatus) return;
    if (player.selectedTrack === null) {
      dom.playerSubStatus.textContent = player.tracks.length > 0 ? "Subtitles: Off" : "Subtitles: None";
      return;
    }
    for (var i = 0; i < player.tracks.length; i++) {
      var tr = player.tracks[i];
      if (tr && tr.number === player.selectedTrack) {
        var label = tr.name || tr.language || ("Track " + tr.number);
        dom.playerSubStatus.textContent = "Subtitles: " + label;
        return;
      }
    }
    dom.playerSubStatus.textContent = "Subtitles: Track " + player.selectedTrack;
  }

  function openSubtitleMenu() {
    var labels = ["Off"];
    var values = [null];
    var sel = player.selectedTrack === null ? 0 : -1;
    for (var i = 0; i < player.tracks.length; i++) {
      var tr = player.tracks[i];
      var name = (tr.name || tr.language || "Track " + tr.number) + (tr.type ? " (" + tr.type + ")" : "") + (tr.forced ? " [Forced]" : "");
      if (player.selectedTrack === tr.number) sel = values.length;
      labels.push(name);
      values.push(tr.number);
    }
    showChoiceList("Subtitle Track", labels, sel < 0 ? 0 : sel, function (idx) {
      if (idx === null) return;
      player.selectedTrack = values[idx];
      player.lastSubText = "";
      updateSubtitleLabel();
      renderActiveSubtitle();
    });
  }

  function sanitizeAssText(raw) {
    var text = String(raw || "");
    var align = "align-bottom";
    var anMatch = text.match(/\\an([1-9])/);
    if (anMatch) {
      var n = parseInt(anMatch[1], 10);
      if (n >= 7) align = "align-top";
      else if (n >= 4) align = "align-middle";
      else align = "align-bottom";
      if (n === 1 || n === 4 || n === 7) align += " align-left";
      else if (n === 3 || n === 6 || n === 9) align += " align-right";
    }
    text = text.replace(/\{[^}]*\}/g, "");
    text = text.replace(/\\r/g, "");
    text = text.replace(/\\h/g, " ");
    text = text.replace(/\\N|\\n/g, "\n");
    return { text: text.trim(), align: align };
  }

  function renderActiveSubtitle() {
    if (!dom.subLayer) return;
    if (player.selectedTrack === null) {
      if (player.lastSubText !== "") {
        dom.subLayer.innerHTML = "";
        player.lastSubText = "";
      }
      return;
    }
    var cues = player.cuesByFile[fileKey(player.hash, player.fileId)];
    if (!cues || cues.length === 0) return;

    var trackCues = [];
    for (var i = 0; i < cues.length; i++) {
      if (cues[i].trackNumber === player.selectedTrack) trackCues.push(cues[i]);
    }
    var pos = player.posMs;
    var active = [];
    for (var j = 0; j < trackCues.length; j++) {
      var c = trackCues[j];
      var dur = c.duration > 0 ? c.duration : 3000;
      if (c.duration <= 0 && j + 1 < trackCues.length) {
        var delta = trackCues[j + 1].time - c.time;
        if (delta > 0 && delta < dur) dur = delta;
      }
      if (pos >= c.time && pos < c.time + dur) {
        active.push(c.text);
      }
    }

    var joined = active.join("\n---\n");
    if (joined === player.lastSubText) return;
    player.lastSubText = joined;
    dom.subLayer.innerHTML = "";
    if (active.length === 0) return;

    var align = "align-bottom";
    active.forEach(function (raw) {
      var parsed = sanitizeAssText(raw);
      if (!parsed.text) return;
      align = parsed.align;
      var line = el("div", "anesa_sub_cue");
      var parts = parsed.text.split("\n");
      parts.forEach(function (p, idx) {
        if (idx > 0) line.appendChild(document.createElement("br"));
        line.appendChild(document.createTextNode(p));
      });
      dom.subLayer.appendChild(line);
    });
    if (align !== player.lastSubAlign) {
      player.lastSubAlign = align;
      dom.subLayer.className = align;
    }
  }

  // ----------------------------- Key Handler -----------------------------

  function onKey(c) {
    if (!state.open && !player.open) return false;

    var kBack = typeof KBACK !== "undefined" ? KBACK : 27;
    var kEnter = typeof KENTER !== "undefined" ? KENTER : 13;
    var kEnterUp = typeof KENTER_UP !== "undefined" ? KENTER_UP : 1013;
    var kMenu = typeof KMENU !== "undefined" ? KMENU : 93;
    var kPlay = typeof KPLAY !== "undefined" ? KPLAY : 402;
    var kLeft = typeof KLEFT !== "undefined" ? KLEFT : 37;
    var kRight = typeof KRIGHT !== "undefined" ? KRIGHT : 39;
    var kUp = typeof KUP !== "undefined" ? KUP : 38;
    var kDown = typeof KDOWN !== "undefined" ? KDOWN : 40;

    if (c === kEnterUp) return true;

    if (player.open) {
      showPlayerControls();
      if (c === kBack) {
        clickSfx();
        closePlayer();
      } else if (c === kEnter || c === kPlay) {
        clickSfx();
        togglePlayPause();
      } else if (c === kLeft) {
        seekRelativeMs(-10000);
      } else if (c === kRight) {
        seekRelativeMs(10000);
      } else if (c === kUp) {
        seekRelativeMs(15000);
      } else if (c === kDown) {
        seekRelativeMs(-15000);
      } else if (c === kMenu) {
        clickSfx();
        openSubtitleMenu();
      }
      return true;
    }

    if (c === kBack) {
      clickSfx();
      popView();
      return true;
    }
    if (c === kUp) {
      clickSfx();
      setActiveSel(getActiveSel() - 1);
      return true;
    }
    if (c === kDown) {
      clickSfx();
      setActiveSel(getActiveSel() + 1);
      return true;
    }
    if (c === kLeft || c === kRight) {
      if (state.stack.length === 0) {
        clickSfx();
        var ti = TABS.indexOf(state.tab);
        ti += c === kRight ? 1 : -1;
        if (ti < 0) ti = TABS.length - 1;
        if (ti >= TABS.length) ti = 0;
        switchTab(TABS[ti]);
      }
      return true;
    }
    if (c === kEnter) {
      var row = currentRows[getActiveSel()];
      if (row && row.onPrimary) {
        clickSfx();
        row.onPrimary();
      }
      return true;
    }
    if (c === kMenu) {
      var mRow = currentRows[getActiveSel()];
      if (mRow && mRow.onMenu) {
        clickSfx();
        mRow.onMenu();
      }
      return true;
    }
    return true;
  }

  window.AnesaUI = {
    init: init,
    open: open,
    close: close,
    onKey: onKey,
    onBackPressed: function () {
      return onKey(typeof KBACK !== "undefined" ? KBACK : 27);
    },
    isOpen: function () { return state.open || player.open; },
    onNativePlaybackError: function (code, message) {
      try {
        if (typeof pb === "undefined" || !pb || !pb.state) return;
        if (typeof pb.playback_error !== "function") return;
        var msg = message ? String(message) : "Playback failed. Try choosing another release.";
        pb.playback_error("PLAYBACK ERROR", msg);
      } catch (e) {}
    },
    call: callBackend,
    clientDefaults: function () { return mergeClientSettings(null); },
    watchSubtitles: watchSubtitles,
    sanitizeSubtitle: sanitizeAssText,
    resolveEpisode: resolveEpisode,
    playEpisode: playEpisode,
    pickEpisode: function (media, episode) {
      return playEpisode(media, episode, true);
    },
    playLibrary: playLibraryEntry,
    getDownloads: function () {
      return Promise.all([
        callBackend("torrent_active", {}).catch(function () { return []; }),
        callBackend("torrent_library", {}).catch(function () { return []; })
      ]).then(function (out) {
        return { active: out[0] || [], library: out[1] || [] };
      });
    }
  };
})();
