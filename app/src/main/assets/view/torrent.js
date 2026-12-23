/*
 * AnimeTV Torrent UI & Dedicated Player Overlay (anesa-core)
 *
 * Standalone torrent-first shell. Exposes window.AnesaUI, window._KEYEV,
 * window.__ANESA_CALLBACK and window.__ANESA_EVENT; bootstraps itself once
 * the DOM is ready. No provider UI globals are required.
 */
(function () {
  "use strict";

  var CALL_TIMEOUT_MS = 130000;
  var ACTIVE_POLL_MS = 1800;
  var CONTROLS_HIDE_MS = 4000;
  var TABS = ["search", "active", "library", "settings"];
  var TAB_LABELS = {
    search: "Search",
    active: "Active",
    library: "Library",
    settings: "Settings"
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
    lastSubAlign: ""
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
    playerSubBtn: null,
    modalLayer: null,
    modalTitle: null,
    modalMsg: null,
    modalInputWrap: null,
    modalInput: null,
    modalOptions: null,
    modalActions: null,
    toastEl: null
  };

  // Current rendered selectable rows for key navigation
  var currentRows = [];
  var modal = null;
  var toastTimer = null;

  // ----------------------------- Helpers -----------------------------

  function isElectronEnv() {
    if (typeof _ISELECTRON !== "undefined" && _ISELECTRON) return true;
    return typeof _JSAPI !== "undefined" && !!_JSAPI && _JSAPI.isElectron === true;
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
    var text = String(msg == null ? "" : msg);
    console.log("[AnesaUI]", text);
    if (!dom.toastEl) return;
    try {
      dom.toastEl.textContent = text;
      dom.toastEl.classList.add("active");
      if (toastTimer) clearTimeout(toastTimer);
      toastTimer = setTimeout(function () {
        if (dom.toastEl) dom.toastEl.classList.remove("active");
      }, 2600);
    } catch (e) {}
  }

  function clickSfx() {}

  function renderModalSelection() {
    if (!modal) return;
    var i;
    if (modal.kind === "menu" || modal.kind === "list") {
      for (i = 0; i < modal.optionEls.length; i++) {
        if (i === modal.sel) {
          modal.optionEls[i].classList.add("active");
          try { modal.optionEls[i].scrollIntoView({ block: "nearest" }); } catch (e) {}
        } else {
          modal.optionEls[i].classList.remove("active");
        }
      }
    } else {
      for (i = 0; i < modal.buttonEls.length; i++) {
        if (i === modal.btnSel) {
          modal.buttonEls[i].classList.add("active");
        } else {
          modal.buttonEls[i].classList.remove("active");
        }
      }
    }
  }

  function dismissModal(cancelled) {
    if (!modal) return;
    var m = modal;
    modal = null;
    if (dom.modalLayer) dom.modalLayer.classList.remove("active");
    try {
      if (dom.modalInput) dom.modalInput.blur();
      if (!isElectronEnv() && _JSAPI && _JSAPI.showIme) _JSAPI.showIme(false);
    } catch (e) {}
    if (cancelled && m.onCancel) {
      try { m.onCancel(); } catch (err) { console.error("[AnesaUI] modal cancel", err); }
    }
  }

  function pickModalOption(idx) {
    if (!modal || (modal.kind !== "menu" && modal.kind !== "list")) return;
    if (!modal.options || idx < 0 || idx >= modal.options.length) return;
    var opt = modal.options[idx];
    var cb = modal.onPick;
    dismissModal(false);
    if (cb) cb(opt.value);
  }

  function activateModalButton(idx) {
    if (!modal || !modal.buttons || idx < 0 || idx >= modal.buttons.length) return;
    if (modal.kind === "confirm") {
      var val = modal.buttons[idx].value;
      var cb = modal.onPick;
      dismissModal(false);
      if (cb) cb(!!val);
      return;
    }
    if (modal.kind === "prompt") {
      if (modal.buttons[idx].value === "ok") {
        submitPrompt();
      } else {
        dismissModal(true);
      }
    }
  }

  function submitPrompt() {
    if (!modal || modal.kind !== "prompt" || !dom.modalInput) return;
    var val = String(dom.modalInput.value || "");
    var maxLen = modal.input && modal.input.maxLen ? modal.input.maxLen : 0;
    if (maxLen > 0 && val.length > maxLen) val = val.slice(0, maxLen);
    var cb = modal.onPick;
    dismissModal(false);
    if (cb) cb(val);
  }

  function openModal(cfg) {
    if (modal) dismissModal(true);
    modal = {
      kind: cfg.kind,
      options: cfg.options || [],
      buttons: cfg.buttons || [],
      sel: Math.max(0, Number(cfg.selectedIndex) || 0),
      btnSel: Math.max(0, Number(cfg.initialButton) || 0),
      input: cfg.input || null,
      onPick: cfg.onPick || null,
      onCancel: cfg.onCancel || null,
      optionEls: [],
      buttonEls: []
    };
    if (modal.sel >= modal.options.length) modal.sel = Math.max(0, modal.options.length - 1);
    if (modal.btnSel >= modal.buttons.length) modal.btnSel = Math.max(0, modal.buttons.length - 1);

    dom.modalTitle.textContent = cfg.title || "";
    dom.modalMsg.textContent = cfg.message || "";
    dom.modalMsg.style.display = cfg.message ? "" : "none";
    dom.modalOptions.innerHTML = "";
    dom.modalActions.innerHTML = "";
    dom.modalInputWrap.innerHTML = "";
    dom.modalInputWrap.style.display = "none";
    dom.modalInput = null;

    if (cfg.input) {
      dom.modalInputWrap.style.display = "";
      var inp = el("input", "anesa_modal_input");
      inp.type = "text";
      inp.autocomplete = "off";
      inp.spellcheck = false;
      if (cfg.input.maxLen) inp.maxLength = cfg.input.maxLen;
      inp.value = cfg.input.value != null ? String(cfg.input.value) : "";
      inp.addEventListener("keydown", function (ev) {
        if (ev.key === "Enter") {
          ev.preventDefault();
          submitPrompt();
        } else if (ev.key === "Escape") {
          ev.preventDefault();
          dismissModal(true);
        }
      });
      inp.addEventListener("focus", function () {
        try { if (!isElectronEnv() && _JSAPI && _JSAPI.showIme) _JSAPI.showIme(true); } catch (e) {}
      });
      dom.modalInputWrap.appendChild(inp);
      dom.modalInput = inp;
    }

    if (modal.options.length > 0) {
      modal.options.forEach(function (opt, idx) {
        var row = el("button", "anesa_modal_option");
        row.type = "button";
        if (opt.icon) row.appendChild(iconEl(opt.icon));
        row.appendChild(el("span", "anesa_modal_option_label", opt.text));
        row.onmouseenter = function () {
          modal.sel = idx;
          renderModalSelection();
        };
        row.onclick = function () {
          clickSfx();
          pickModalOption(idx);
        };
        dom.modalOptions.appendChild(row);
        modal.optionEls.push(row);
      });
    }
    if (modal.buttons.length > 0) {
      modal.buttons.forEach(function (btn, idx) {
        var b = el("button", "anesa_modal_btn" + (btn.primary ? " primary" : ""), btn.label);
        b.type = "button";
        b.onclick = function () {
          clickSfx();
          activateModalButton(idx);
        };
        dom.modalActions.appendChild(b);
        modal.buttonEls.push(b);
      });
    }

    dom.modalLayer.classList.add("active");
    renderModalSelection();
    if (dom.modalInput) {
      setTimeout(function () {
        try { dom.modalInput.focus(); } catch (e) {}
      }, 30);
    }
  }

  function promptText(title, message, maxLen, defVal, cb) {
    openModal({
      kind: "prompt",
      title: title,
      message: message,
      input: { value: defVal || "", maxLen: maxLen || 512 },
      buttons: [
        { label: "Cancel", value: "cancel" },
        { label: "OK", value: "ok", primary: true }
      ],
      initialButton: 1,
      onPick: function (val) { cb(val === null ? null : String(val)); },
      onCancel: function () { cb(null); }
    });
  }

  function confirmDialog(title, message, cb) {
    openModal({
      kind: "confirm",
      title: title,
      message: message,
      buttons: [
        { label: "Cancel", value: false },
        { label: "OK", value: true, primary: true }
      ],
      initialButton: 1,
      onPick: function (ok) { cb(!!ok); },
      onCancel: function () { cb(false); }
    });
  }

  function showMenu(title, items, cb) {
    items = items || [];
    if (items.length === 0) {
      cb(null);
      return;
    }
    openModal({
      kind: "menu",
      title: title,
      options: items.map(function (it, idx) {
        return {
          icon: it && it.icon ? it.icon : "arrow_right",
          text: String(it && it.title != null ? it.title : it),
          value: idx
        };
      }),
      selectedIndex: 0,
      onPick: function (idx) {
        cb(idx >= 0 && idx < items.length ? items[idx] : null);
      },
      onCancel: function () { cb(null); }
    });
  }

  function showChoiceList(title, labels, selectedIndex, cb) {
    labels = labels || [];
    if (labels.length === 0) {
      cb(null);
      return;
    }
    var sel = Number(selectedIndex);
    if (!isFinite(sel) || sel < 0 || sel >= labels.length) sel = 0;
    openModal({
      kind: "list",
      title: title,
      options: labels.map(function (label, idx) {
        return { icon: "", text: String(label), value: idx };
      }),
      selectedIndex: sel,
      onPick: function (idx) { cb(idx); },
      onCancel: function () { cb(null); }
    });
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

    var footer = el("div", "anesa_footer");
    footer.innerHTML =
      "<span><b>Up/Down</b> Navigate</span>" +
      "<span><b>Left/Right</b> Switch Tab</span>" +
      "<span><b>Enter</b> Primary Action</span>" +
      "<span><b>Menu</b> Secondary Actions</span>" +
      "<span><b>Back</b> Return / Close</span>";
    ui.appendChild(footer);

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

    // Internal modal dialog layer (prompt / confirm / menu / choice list)
    var modalLayer = el("div", "");
    modalLayer.id = "anesa_modal_layer";
    var modalBox = el("div", "anesa_modal");
    var modalTitle = el("div", "anesa_modal_title");
    var modalMsg = el("div", "anesa_modal_msg");
    var modalInputWrap = el("div", "anesa_modal_input_wrap");
    var modalOptions = el("div", "anesa_modal_options");
    var modalActions = el("div", "anesa_modal_actions");
    modalBox.appendChild(modalTitle);
    modalBox.appendChild(modalMsg);
    modalBox.appendChild(modalInputWrap);
    modalBox.appendChild(modalOptions);
    modalBox.appendChild(modalActions);
    modalLayer.appendChild(modalBox);
    root.appendChild(modalLayer);
    dom.modalLayer = modalLayer;
    dom.modalTitle = modalTitle;
    dom.modalMsg = modalMsg;
    dom.modalInputWrap = modalInputWrap;
    dom.modalOptions = modalOptions;
    dom.modalActions = modalActions;

    // Toast layer
    var toastEl = el("div", "anesa_toast");
    root.appendChild(toastEl);
    dom.toastEl = toastEl;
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
    if (isElectronEnv()) {
      document.addEventListener("keydown", function (ev) {
        var tag = ev.target && ev.target.tagName ? String(ev.target.tagName).toUpperCase() : "";
        if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
        var map = {
          ArrowUp: 38,
          ArrowDown: 40,
          ArrowLeft: 37,
          ArrowRight: 39,
          Enter: 13,
          Escape: 27,
          Backspace: 8
        };
        var code = map[ev.key];
        if (code === undefined && ev.key === "ContextMenu") code = 93;
        if (code === undefined) return;
        ev.preventDefault();
        onKey(code);
      });
    }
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
    } else if (tab === "settings") {
      loadSettings();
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
      if (state.open && state.stack.length === 0 && state.tab === "active") render();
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
        if (state.open && state.stack.length === 0 && state.tab === "active") {
          render();
        }
      }
    }).catch(function (err) {
      state.activeLoading = false;
      state.activeError = normalizeError(err);
      if (state.open && state.stack.length === 0 && state.tab === "active") {
        render();
      }
    }).then(function () {
      state.activePolling = false;
    });
  }

  function maybeStartActivePolling() {
    if (state.open && state.stack.length === 0 && state.tab === "active" && !document.hidden) {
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
        if (state.tab === "active") loadActive(true);
        else if (state.tab === "library") loadLibrary();
      }).catch(function (err) {
        toast("Rescan failed: " + normalizeError(err));
      });
    } else if (action === "remove_bg") {
      callBackend("torrent_remove_background", { hashes: [hash] }).then(function () {
        toast("Removed from background downloads");
        if (state.tab === "active") loadActive(true);
        else if (state.tab === "library") loadLibrary();
      }).catch(function (err) {
        toast("Action failed: " + normalizeError(err));
      });
    } else if (action === "delete") {
      confirmDialog("Delete Torrent", "Delete \"" + (name || shortHash(hash)) + "\" from active torrents and library?", function (ok) {
        if (!ok) return;
        callBackend("torrent_delete", { hashes: [hash] }).then(function () {
          toast("Torrent deleted");
          if (state.tab === "active") loadActive(true);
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
    } else if (state.tab === "active") {
      renderActiveTab();
    } else if (state.tab === "library") {
      renderLibraryTab();
    } else if (state.tab === "settings") {
      renderSettingsTab();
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

    state.library.forEach(function (entry) {
      var subNodes = [];
      if (entry.background) subNodes.push(el("span", "anesa_badge bg", "Background"));
      subNodes.push(el("span", "", Math.round((entry.progress || 0) * 100) + "%"));
      subNodes.push(el("span", "", fmtBytes(entry.size)));
      subNodes.push(el("span", "", (entry.files || 0) + " file(s)"));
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

      var menuItems = [
        { id: "files", icon: "folder_open", title: "Open Files" },
        { id: "rescan", icon: "refresh", title: "Rescan" }
      ];
      if (entry.background) {
        menuItems.push({ id: "remove_bg", icon: "stop_circle", title: "Remove Background" });
      }
      menuItems.push({ id: "details", icon: "info", title: "Details" });
      menuItems.push({ id: "delete", icon: "delete", title: "Delete" });

      addRow(list, {
        title: entry.name || shortHash(entry.hash),
        subNodes: subNodes,
        progress: Number(entry.progress) || 0,
        actions: [
          { label: "Info", run: function () { openTorrentDetails(entry.hash, entry.name); } },
          { label: "Del", danger: true, run: function () { torrentAction("delete", entry.hash, entry.name); } }
        ],
        onPrimary: openFiles,
        onMenu: function () {
          showMenu(entry.name || shortHash(entry.hash), menuItems, function (choice) {
            if (!choice) return;
            if (choice.id === "files") openFiles();
            else if (choice.id === "details") openTorrentDetails(entry.hash, entry.name);
            else torrentAction(choice.id, entry.hash, entry.name);
          });
        }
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
      title: "DHT",
      subtitle: "Always disabled: UDP DHT bypasses the local egress filter",
      value: "Disabled",
      staticRow: true
    });

    addRow(list, {
      title: "PeX",
      subtitle: "Peer exchange reuses proxied peer connections",
      value: "Enabled for public torrents",
      staticRow: true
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
      subtitle: "TCP/UDP listen port (0 = loopback-only random, 1-65535 = all interfaces)",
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
    if (e.origin !== window.location.origin) return;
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

  function openPlayer(file) {
    if (!file || !file.url) {
      toast("Missing stream URL");
      return;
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
      document.documentElement.classList.add("playback_on_video");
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
      document.documentElement.classList.remove("playback_on_video");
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

    if (player.open && fileKey(player.hash, player.fileId) === key) {
      renderActiveSubtitle();
    }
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
    if (c === 1013) return true;

    if (modal) {
      if (modal.kind === "prompt") {
        if (c === 27) {
          dismissModal(true);
        } else if (c === 13) {
          submitPrompt();
        } else if (c === 8 && dom.modalInput) {
          dom.modalInput.value = String(dom.modalInput.value || "").slice(0, -1);
        } else if (c >= 48 && c <= 57 && dom.modalInput) {
          var maxLen = modal.input && modal.input.maxLen ? modal.input.maxLen : 0;
          var cur = String(dom.modalInput.value || "");
          if (!maxLen || cur.length < maxLen) {
            dom.modalInput.value = cur + String.fromCharCode(c);
          }
        }
        return true;
      }
      if (modal.kind === "confirm") {
        if (c === 27) {
          dismissModal(true);
        } else if (c === 37 || c === 38) {
          modal.btnSel = modal.btnSel > 0 ? modal.btnSel - 1 : modal.buttons.length - 1;
          renderModalSelection();
        } else if (c === 39 || c === 40) {
          modal.btnSel = modal.btnSel < modal.buttons.length - 1 ? modal.btnSel + 1 : 0;
          renderModalSelection();
        } else if (c === 13) {
          activateModalButton(modal.btnSel);
        }
        return true;
      }
      if (modal.kind === "menu" || modal.kind === "list") {
        if (c === 27) {
          dismissModal(true);
        } else if (c === 38) {
          modal.sel = modal.sel > 0 ? modal.sel - 1 : modal.options.length - 1;
          renderModalSelection();
        } else if (c === 40) {
          modal.sel = modal.sel < modal.options.length - 1 ? modal.sel + 1 : 0;
          renderModalSelection();
        } else if (c === 13) {
          pickModalOption(modal.sel);
        }
        return true;
      }
    }

    if (!state.open && !player.open) return false;

    var kBack = 27;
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

  /** Native Back key: close topmost modal/player/view; false means exit. */
  function onBackPressed() {
    if (modal) {
      dismissModal(true);
      return true;
    }
    if (player.open) {
      closePlayer();
      return true;
    }
    if (state.open && state.stack.length > 0) {
      popView();
      return true;
    }
    return false;
  }

  window.AnesaUI = {
    init: init,
    open: open,
    close: close,
    closePlayer: closePlayer,
    onKey: onKey,
    onBackPressed: onBackPressed,
    isOpen: function () { return state.open || player.open; }
  };

  window._KEYEV = function (c) {
    try {
      return window.AnesaUI.onKey(Number(c));
    } catch (err) {
      console.error("[AnesaUI] key error", err);
      return false;
    }
  };

  function boot() {
    try {
      init();
      open();
    } catch (err) {
      console.error("[AnesaUI] boot failed", err);
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", boot);
  } else {
    boot();
  }
})();
