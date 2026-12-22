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
 * Description : Minimal torrent-only contextBridge API
 *
 */
const { contextBridge, ipcRenderer } = require("electron");

const api = {
  isElectron: true,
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

/* Expose the bridge to the top-level app frame only. */
if (process.isMainFrame) {
  contextBridge.exposeInMainWorld("_JSAPI", api);
}
