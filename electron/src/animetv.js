/*
 * Copyright 2024 amarullz.com
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 *______________________________________________________________________________
 *
 * Filename    : animetv.js
 * Description : Node/electron main program (TV-style UI shell)
 *
 */
const {
  app,
  BrowserWindow,
  screen,
  ipcMain,
  session,
  shell,
} = require("electron");
const fs = require("fs");
const path = require("path");

/* squirrel install */
if (process.platform === "win32") {
  const args = require("./win/args.js");
  const squirrel = require("./win/squirrel.js");
  const cmd = args.parseArguments(app, process.argv.slice(1)).squirrelCommand;
  if (squirrel.handleCommand(app, cmd)) {
    return;
  }
}

const common = require("./libs/common.js");
const intercept = require("./libs/intercept.js");
const anesa = require("./libs/anesa.js");
const versions = require("./version.js");

/* Persisted renderer state (profile, settings, UI storage) is bounded. */
const MAX_STATE_BYTES = 2 * 1024 * 1024;

/* Only the RPC methods used by the torrent UI are reachable from renderer. */
const ALLOWED_ANESA_METHODS = [
  "status",
  "get_settings",
  "update_settings",
  "set_doh",
  "set_download_dir",
  "add_torrent",
  "discover_search",
  "discover_match",
  "torrent_active",
  "torrent_library",
  "torrent_cached",
  "torrent_info",
  "torrent_file_info",
  "torrent_protocol_status",
  "torrent_rescan",
  "torrent_remove_background",
  "torrent_delete",
  "torrent_check_available_space",
  "torrent_check_incoming_connections",
  "torrent_tracks",
  "torrent_subtitles",
  "proxy_fetch",
];

const forwardAnesaEvent = (event) => {
  try {
    if (main.win && !main.win.isDestroyed()) {
      main.win.webContents.send("anesa-event", event);
    }
  } catch (error) {}
};

const main = {
  initialized: false,
  stateLoaded: false,
  config: {},
  vars: {
    profile_sel: -1,
    profile_prefix: "",
    stream_server: 0,
    stream_type: 0,
    sd: 1,
    httpclient: 0,
    sd_domain: "",
    fullscreen: false,
    initwinstate: 0,
    kiosk: 0,
  },
  appOrigin() {
    return "https://" + common.APP_HOST;
  },
  configPath() {
    return path.join(app.getPath("userData"), "animeview-config.json");
  },
  varsPath() {
    return path.join(app.getPath("userData"), "animeview-vars.json");
  },
  loadStateFile(file) {
    try {
      const stat = fs.statSync(file);
      if (!stat.isFile() || stat.size > MAX_STATE_BYTES) return {};
      const parsed = JSON.parse(fs.readFileSync(file, "utf8"));
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
      return parsed;
    } catch (error) {
      return {};
    }
  },
  saveStateFile(file, value) {
    const raw = JSON.stringify(value);
    if (raw.length > MAX_STATE_BYTES) {
      throw new Error("Renderer state is too large");
    }
    fs.mkdirSync(path.dirname(file), { recursive: true });
    const tmp = file + "." + process.pid + ".tmp";
    fs.writeFileSync(tmp, raw, { mode: 0o600 });
    fs.renameSync(tmp, file);
  },
  parseState(raw) {
    if (typeof raw !== "string" || raw.length > MAX_STATE_BYTES) {
      throw new Error("Invalid renderer state");
    }
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      throw new Error("Invalid renderer state");
    }
    return parsed;
  },
  sanitizeVars() {
    const sd = Number(main.vars.sd);
    main.vars.sd = Number.isInteger(sd) && sd >= 1 && sd <= 8 ? sd : 1;
    const sel = Number(main.vars.profile_sel);
    main.vars.profile_sel = Number.isInteger(sel) && sel >= -1 ? sel : -1;
    main.vars.profile_prefix =
      typeof main.vars.profile_prefix === "string" ? main.vars.profile_prefix : "";
    main.vars.sd_domain =
      typeof main.vars.sd_domain === "string" ? main.vars.sd_domain.slice(0, 512) : "";
  },
  loadState() {
    if (main.stateLoaded) return;
    main.stateLoaded = true;
    main.config = main.loadStateFile(main.configPath());
    const saved = main.loadStateFile(main.varsPath());
    for (const key of Object.keys(saved)) {
      if (key === "__proto__" || key === "constructor" || key === "prototype") {
        continue;
      }
      main.vars[key] = saved[key];
    }
    main.sanitizeVars();
    /* Window mode is owned by the process, never by persisted state. */
    main.vars.fullscreen = false;
    main.vars.kiosk = 0;
  },
  init() {
    main.loadState();
    const mainDisplay = screen.getPrimaryDisplay();
    const dw = Math.floor((mainDisplay.size.width * 3) / 4);
    const dh = Math.floor((mainDisplay.size.height * 3) / 4);

    if (process.argv[process.argv.length - 1] === "kiosk") {
      main.vars.kiosk = 1;
      main.vars.fullscreen = true;
    }

    main.win = new BrowserWindow({
      fullscreen: main.vars.fullscreen,
      autoHideMenuBar: true,
      show: false,
      width: dw,
      height: dh,
      minWidth: 320,
      minHeight: 320,
      backgroundColor: "#000000",
      icon: common.path("/electron/animetv.png"),
      webPreferences: {
        // The renderer only renders local app assets and talks to the Rust
        // core through the minimal contextBridge preload API.
        webSecurity: true,
        nodeIntegration: false,
        nodeIntegrationInSubFrames: false,
        contextIsolation: true,
        sandbox: true,
        devTools: !app.isPackaged,
        webviewTag: false,
        spellcheck: false,
        preload: common.path("/electron/src/preload.js"),
      },
    });

    main.win.setMenu(null);
    main.win.webContents.setUserAgent(common.UAG);

    /* Never navigate the privileged window away from the shell document. */
    const blockNavigation = (event, targetUrl) => {
      if (!main.isAllowedAppUrl(targetUrl)) {
        event.preventDefault();
      }
    };
    main.win.webContents.on("will-navigate", blockNavigation);
    main.win.webContents.on("will-redirect", blockNavigation);
    main.win.webContents.setWindowOpenHandler(() => ({ action: "deny" }));

    main.win.webContents.on("before-input-event", main.handlerKeys);

    if (!main.initialized) {
      const guard = (handler) => (event, ...args) => {
        if (!main.isAppFrame(event)) return;
        return handler(event, ...args);
      };
      ipcMain.on("config-load", guard(main.handlerConfigLoad));
      ipcMain.on("vars-load", guard(main.handlerVarsLoad));
      ipcMain.on("app-info", guard(main.handlerAppInfo));
      ipcMain.handle("config-save", guard(main.handlerConfigSave));
      ipcMain.handle("vars-save", guard(main.handlerVarsSave));
      ipcMain.on("main", guard(main.handlerWin));
      ipcMain.handle("intent-start", guard(main.handlerIntent));
      ipcMain.handle("set-url", guard(main.handlerSetUrl));
      ipcMain.handle(
        "anesa-call",
        guard(async (event, d) => {
          const method = d && typeof d.method === "string" ? d.method : "";
          const params =
            d && d.params && typeof d.params === "object" ? d.params : {};
          if (ALLOWED_ANESA_METHODS.indexOf(method) === -1) {
            throw new Error("Torrent method not allowed: " + method);
          }
          if (!anesa.app) anesa.app = app;
          if (!anesa.eventCallback) anesa.eventCallback = forwardAnesaEvent;
          return await anesa.rpc(method, params);
        })
      );
      main.initialized = true;
    }

    main.goHome();
    main.win.show();
  },
  handlerKeys(event, input) {
    if (input.type !== "keyDown" || !main.win) return;
    if (input.key === "F12") {
      if (!app.isPackaged) {
        main.win.webContents.toggleDevTools();
      }
      event.preventDefault();
    } else if (input.key === "F10" || input.key === "F11") {
      main.fullScreen(!main.isFullScreen());
      event.preventDefault();
    } else if (input.key === "F1") {
      main.win.reload();
      event.preventDefault();
    } else if (input.key === "F5") {
      main.goHome();
      event.preventDefault();
    }
  },
  /* Only the bundled shell / login documents may be navigated to. */
  isAllowedAppUrl(raw) {
    try {
      const target = new URL(raw);
      if (target.origin !== main.appOrigin()) return false;
      if (target.username || target.password || target.search) return false;
      if (target.pathname === "/__view/main.html") return !target.hash;
      if (target.pathname === "/__view/login/login.html") {
        return (
          !target.hash ||
          target.hash === "#appstart" ||
          /^#pp=\d+$/.test(target.hash)
        );
      }
      return false;
    } catch (error) {
      return false;
    }
  },
  goHome() {
    if (!main.win || main.win.isDestroyed()) return;
    main.win.loadURL(main.appOrigin() + "/__view/main.html");
  },
  fullScreen(stat) {
    if (main.vars.kiosk || !main.win || main.win.isDestroyed()) return;
    if (process.platform !== "darwin") {
      main.win.setFullScreen(!!stat);
    } else {
      main.win.setSimpleFullScreen(!!stat);
    }
    main.vars.fullscreen = !!stat;
    if (main.win && !main.win.isDestroyed()) {
      try {
        main.win.webContents.send("fullscreen-changed", !!stat);
      } catch (error) {}
    }
  },
  isFullScreen() {
    if (!main.win || main.win.isDestroyed()) return false;
    if (process.platform !== "darwin") {
      return main.win.isFullScreen();
    }
    return main.win.isSimpleFullScreen();
  },
  isAppFrame(event) {
    try {
      const frame = event && event.senderFrame;
      if (!frame || !frame.url) return false;
      if (!main.win || main.win.isDestroyed()) return false;
      if (event.sender !== main.win.webContents) return false;
      if (frame !== main.win.webContents.mainFrame) return false;
      const url = new URL(frame.url);
      if (url.origin !== main.appOrigin()) return false;
      if (url.username || url.password || url.search) return false;
      if (url.pathname === "/__view/main.html") return !url.hash;
      if (url.pathname === "/__view/login/login.html") {
        return (
          !url.hash || url.hash === "#appstart" || /^#pp=\d+$/.test(url.hash)
        );
      }
      return false;
    } catch (error) {
      return false;
    }
  },
  handlerConfigLoad(event) {
    event.returnValue = main.config;
  },
  handlerVarsLoad(event) {
    event.returnValue = main.vars;
  },
  handlerAppInfo(event) {
    event.returnValue = {
      version: versions.version,
      code: versions.code,
      build: versions.build,
      platform: process.platform,
      arch: process.arch,
      electron: process.versions.electron,
      appHost: common.APP_HOST,
    };
  },
  handlerConfigSave(event, raw) {
    try {
      main.config = main.parseState(raw);
      main.saveStateFile(main.configPath(), main.config);
    } catch (error) {}
  },
  handlerVarsSave(event, raw) {
    try {
      const parsed = main.parseState(raw);
      /* Window mode is process-owned, never renderer-owned. */
      parsed.kiosk = main.vars.kiosk;
      parsed.fullscreen =
        main.win && !main.win.isDestroyed() ? main.isFullScreen() : false;
      main.vars = parsed;
      main.sanitizeVars();
      main.saveStateFile(main.varsPath(), main.vars);
    } catch (error) {}
  },
  handlerWin(event, arg) {
    if (arg === "fullscreen") main.fullScreen(true);
    else if (arg === "no-fullscreen") main.fullScreen(false);
    else if (arg === "toggle-fullscreen") main.fullScreen(!main.isFullScreen());
    else if (arg === "home") main.goHome();
    else if (arg === "quit") {
      if (main.vars.kiosk) return;
      app.exit();
    }
  },
  handlerIntent(event, raw) {
    if (typeof raw !== "string" || raw.length > 2048) return;
    let target;
    try {
      target = new URL(raw);
    } catch (error) {
      return;
    }
    if (target.protocol !== "https:" || target.username || target.password) return;
    const allowed = [
      "github.com",
      "cqn.pages.dev",
      "anilist.co",
      "myanimelist.net",
      "animetv.amarullz.com",
    ];
    if (allowed.indexOf(target.hostname) === -1) return;
    shell.openExternal(target.toString());
  },
  handlerSetUrl(event, raw) {
    if (typeof raw !== "string" || raw.length > 2048) return;
    if (!main.isAllowedAppUrl(raw)) return;
    if (!main.win || main.win.isDestroyed()) return;
    main.win.loadURL(raw);
  },
};

common.main = main;

app.on("web-contents-created", (event, contents) => {
  contents.setWindowOpenHandler(() => ({ action: "deny" }));
  contents.on("will-attach-webview", (attachEvent) => {
    attachEvent.preventDefault();
  });
});

function lockDownSession() {
  const ses = session.defaultSession;
  ses.setPermissionRequestHandler((webContents, permission, callback) => {
    callback(false);
  });
  ses.setPermissionCheckHandler(() => false);
  ses.setDevicePermissionHandler(() => false);
  ses.on("will-download", (event) => {
    event.preventDefault();
  });
}

app.whenReady().then(() => {
  lockDownSession();
  intercept.init();
  main.init();
  anesa.start(app, forwardAnesaEvent);
  app.on("activate", () => {
    if (BrowserWindow.getAllWindows().length === 0) {
      main.init();
    }
  });
});

app.on("window-all-closed", () => {
  if (process.platform !== "darwin") app.quit();
});

app.on("before-quit", () => {
  anesa.stop();
});
