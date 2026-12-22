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
 * Filename    : common.js
 * Description : Shared app paths/constants for the torrent-first shell
 *
 */
const { app } = require("electron");
const path = require("path");
const fs = require("fs");

const VIEW_DIR = "app/src/main/assets/view/";

const common = {
  UAG:
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 " +
    "(KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36",
  /* Virtual app origin used by the local asset interceptor. */
  APP_HOST: "1.1.1.1",
  main: {},
  path(filename) {
    return path.join(app.getAppPath(), filename);
  },
  viewDir() {
    return path.resolve(app.getAppPath(), VIEW_DIR);
  },
  /* Resolve a /__view/ asset safely inside the bundled view directory. */
  viewRequest(relPath) {
    let decoded;
    try {
      decoded = decodeURIComponent(String(relPath || ""));
    } catch (error) {
      return null;
    }
    if (
      !decoded ||
      decoded.indexOf("\0") !== -1 ||
      decoded.indexOf("\\") !== -1 ||
      decoded.charAt(0) === "/"
    ) {
      return null;
    }
    const root = common.viewDir();
    let candidate;
    let realRoot;
    let realCandidate;
    try {
      candidate = path.resolve(root, decoded);
      if (candidate !== root && !candidate.startsWith(root + path.sep)) {
        return null;
      }
      realRoot = fs.realpathSync(root);
      realCandidate = fs.realpathSync(candidate);
      if (!realCandidate.startsWith(realRoot + path.sep)) return null;
      if (!fs.statSync(realCandidate).isFile()) return null;
    } catch (error) {
      return null;
    }
    return realCandidate;
  },
};

module.exports = common;
