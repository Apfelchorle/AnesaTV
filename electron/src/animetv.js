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
 * Description : Node/electron main program (torrent-first shell)
 *
 */
const {
  app,
  BrowserWindow,
  screen,
  ipcMain,
  session,
} = require("electron");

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

/* Only the RPC methods used by the torrent UI are reachable from renderer. */
const ALLOWED_ANESA_METHODS = [
  "status",
  "get_settings",
  "update_settings",
  "set_doh",
  "set_download_dir",
  "add_torrent",
  "discover_search",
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
  vars: {
    fullscreen: false,
    kiosk: 0,
  },
  appOrigin() {
    return "https://" + common.APP_HOST;
  },
  init() {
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
      icon: common.path(
        "/tools/logo-design/animetv-logo/animetv-logo-square.png"
      ),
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
      if (!main.isAllowedMainUrl(targetUrl)) {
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
  isAllowedMainUrl(raw) {
    try {
      const target = new URL(raw);
      return (
        target.origin === main.appOrigin() &&
        !target.username &&
        !target.password &&
        !target.search &&
        !target.hash &&
        target.pathname === "/__view/main.html"
      );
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
      return (
        url.origin === main.appOrigin() &&
        !url.username &&
        !url.password &&
        !url.search &&
        !url.hash &&
        url.pathname === "/__view/main.html"
      );
    } catch (error) {
      return false;
    }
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
