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
 * Filename    : preload.js
 * Description : Sandboxed contextBridge API for the bundled TV UI
 *
 */
const { contextBridge, ipcRenderer } = require("electron");

const send = (channel, payload) => ipcRenderer.send(channel, payload);
const invoke = (channel, payload) => {
  try {
    return ipcRenderer.invoke(channel, payload).catch(() => {});
  } catch (error) {
    return Promise.resolve();
  }
};
const has = (object, key) => Object.prototype.hasOwnProperty.call(object, key);

/* Initial state comes from the main process through guarded sync IPC. */
const vars = ipcRenderer.sendSync("vars-load", "") || {};
const config = ipcRenderer.sendSync("config-load", "") || {};
const info = ipcRenderer.sendSync("app-info", "") || {};

const saveVars = () => invoke("vars-save", JSON.stringify(vars));
const saveConfig = () => invoke("config-save", JSON.stringify(config));

ipcRenderer.on("fullscreen-changed", (event, value) => {
  vars.fullscreen = !!value;
});

const api = {
  /* app functions */
  isElectron: true,
  appQuit() {
    send("main", "quit");
  },
  reloadHome() {
    send("main", "home");
  },
  toggleFullscreen() {
    send("main", "toggle-fullscreen");
  },
  getFullscreen() {
    return !!vars.fullscreen;
  },
  fullscreenCb(value) {
    vars.fullscreen = !!value;
  },
  varSet(key, value) {
    vars[String(key)] = value;
    saveVars();
  },
  varGet(key, def) {
    const name = String(key);
    return has(vars, name) ? vars[name] : def;
  },

  /* storage */
  storeGet(key, def) {
    const name = String(key);
    return has(config, name) ? config[name] : def;
  },
  storeSet(key, value) {
    config[String(key)] = value;
    saveConfig();
  },
  storeDel(key) {
    const name = String(key);
    if (has(config, name)) {
      delete config[name];
      saveConfig();
    }
  },

  /* profiles */
  profileGetSel() {
    return typeof vars.profile_sel === "number" ? vars.profile_sel : -1;
  },
  profileGetPrefix() {
    return typeof vars.profile_prefix === "string" ? vars.profile_prefix : "";
  },
  profileSetSel(value) {
    const sel = Number(value);
    vars.profile_sel = Number.isInteger(sel) && sel >= -1 ? sel : -1;
    saveVars();
  },
  profileSetPrefix(value) {
    vars.profile_prefix = typeof value === "string" ? value : "";
    saveVars();
  },

  /* network functions */
  dns() {
    return info.appHost || "1.1.1.1";
  },
  flix_dns() {
    return info.appHost || "1.1.1.1";
  },
  getSd() {
    return typeof vars.sd === "number" ? vars.sd : 1;
  },
  setSd(value) {
    const sd = Number(value);
    vars.sd = Number.isInteger(sd) && sd >= 1 && sd <= 8 ? sd : 1;
    config.__sd = vars.sd;
    saveVars();
    saveConfig();
  },
  setSdomain(value) {
    vars.sd_domain = typeof value === "string" ? value : "";
    saveVars();
  },
  getSdomain() {
    return typeof vars.sd_domain === "string" ? vars.sd_domain : "";
  },

  /* network config */
  setProgCache() {},
  setDOH() {},
  setHttpClient(value) {
    vars.httpclient = Number(value) || 0;
    saveVars();
  },
  getCacheSz() {
    return 100;
  },
  setCacheSz() {},
  clearCache() {},

  /* versioning */
  dnsver() {
    return "Electron " + (info.electron || "");
  },
  getVersion(type) {
    if (type == 0) return info.version || "";
    if (type == 2) return info.code == null ? "500" : info.code;
    return (
      (info.build || "") + "/" + (info.platform || "") + "-" + (info.arch || "")
    );
  },

  /* videos (HTML5 player handles playback in the renderer) */
  videoSetUrl() {},
  videoSetPosition() {},
  videoPlay() {},
  videoGetDuration() {
    return 0;
  },
  videoGetPosition() {
    return 0;
  },
  videoBufferPercent() {
    return 0;
  },
  videoIsPlaying() {
    return false;
  },
  videoTracks() {},
  videoSetSpeed() {},
  videoSupportSpeed() {
    return true;
  },
  videoSetScale() {},
  videoSetMeta() {},
  videoHaveNP() {},
  videoAudioTrack() {},
  videoTrackQuality() {},
  setStreamType(type) {
    vars.stream_type = Number(type) || 0;
    saveVars();
  },
  setStreamServer(mirror) {
    vars.stream_server = Number(mirror) || 0;
    saveVars();
  },
  getStreamType() {
    return typeof vars.stream_type === "number" ? vars.stream_type : 0;
  },

  /* misc / platform */
  playClick() {},
  showToast() {},
  setBrightness() {
    return 50;
  },
  setVolume() {
    return 50;
  },
  setLandscape() {},
  getHaveTouchscreen() {
    return true;
  },
  getSysHeight() {
    return 0;
  },
  haveMic() {
    return false;
  },
  showIme() {},
  getArg() {
    return "";
  },
  clearArg() {},
  playNextPos() {},
  playNextClear() {},
  playNextRegister() {},
  playNextMeta() {},
  voiceSearch() {},
  voiceClose() {},
  asyncPrompt() {},
  malLogin() {},
  openIntentUri(url) {
    invoke("intent-start", String(url || ""));
  },
  goToUrl(url) {
    invoke("set-url", String(url || ""));
  },

  /* provider/update surfaces are intentionally unavailable */
  installApk() {
    return false;
  },
  checkUpdate() {},
  isOnUpdate() {
    return false;
  },
  sha1sum() {
    return "";
  },
  aesDec() {
    return "";
  },
  vidEncode() {
    return "";
  },
  castConnect() {},
  castSubtitle() {},
  castSubtitleIndex() {},
  getview() {
    return false;
  },
  getmp4vid() {},

  /* torrent backend (anesa-core sidecar) */
  anesaCall(method, params) {
    return ipcRenderer.invoke("anesa-call", {
      method: String(method || ""),
      params: params && typeof params === "object" ? params : {},
    });
  },
  anesaOnEvent(cb) {
    if (typeof cb !== "function") return function () {};
    const listener = (event, data) => {
      try {
        cb(data);
      } catch (error) {}
    };
    ipcRenderer.on("anesa-event", listener);
    return function () {
      ipcRenderer.removeListener("anesa-event", listener);
    };
  },
};

/* Register Client API (main frame only) */
if (process.isMainFrame) {
  contextBridge.exposeInMainWorld("_JSAPI", api);
}
