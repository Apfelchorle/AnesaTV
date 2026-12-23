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
 * Filename    : intercept.js
 * Description : Electron https protocol handler for the bundled AnimeTV UI
 *
 */
const { app, net, protocol } = require("electron");
const fs = require("fs");
const path = require("path");
const common = require("./common.js");
const anesa = require("./anesa.js");

const PROXY_PREFIX = "/__proxy/";
const MAX_PROXY_REQUEST = 1024 * 1024;
// Only metadata headers the UI needs; never cookies, origin or transport headers.
const PROXY_REQUEST_HEADERS = [
  "accept",
  "content-type",
  "authorization",
  "x-mal-client-id",
];
const STREAM_PATH_RE =
  /^(?:\/stream\/[A-Za-z0-9_-]+\/[A-Za-z0-9]+\/\d+\/[^/]+|\/attachment\/[A-Za-z0-9_-]+\/[A-Za-z0-9]+\/\d+\/\d+\/[^/]+)$/;
const LOOPBACK_HOSTS = ["127.0.0.1", "localhost", "[::1]", "::1"];
const MAIN_CSP =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; media-src 'self' blob:; connect-src 'self'; frame-src 'self'; worker-src 'self' blob:; object-src 'none'; base-uri 'none'; form-action 'none'";
const LOGIN_CSP =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; media-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'";
/* The bundled player document uses inline script for its video.js glue. */
const PLAYER_CSP =
  "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; media-src 'self' blob:; connect-src 'self'; worker-src 'self' blob:; object-src 'none'; base-uri 'none'; form-action 'none'";
const ASSET_TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".gif": "image/gif",
  ".webp": "image/webp",
  ".ico": "image/x-icon",
  ".ttf": "font/ttf",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
};

const intercept = {
  init() {
    protocol.handle("https", intercept.handler);
  },

  fetchError() {
    return new Response(null, {
      status: 404,
      headers: {
        "Cache-Control": "no-store",
        "X-Content-Type-Options": "nosniff",
      },
    });
  },

  async viewAsset(req, rel) {
    const assetPath = common.viewRequest(rel);
    if (!assetPath) return intercept.fetchError();
    let body;
    try {
      body = await fs.promises.readFile(assetPath);
    } catch (error) {
      return intercept.fetchError();
    }
    const ext = path.extname(assetPath).toLowerCase();
    const headers = new Headers({
      "Content-Type": ASSET_TYPES[ext] || "application/octet-stream",
      "Content-Length": String(body.length),
      "X-Content-Type-Options": "nosniff",
      "Referrer-Policy": "no-referrer",
      "Cache-Control": "no-cache",
    });
    if (ext === ".html") {
      let relNorm = "";
      try {
        relNorm = decodeURIComponent(rel).replace(/^\/+/, "");
      } catch (error) {
        return intercept.fetchError();
      }
      if (relNorm === "main.html") {
        headers.set("Content-Security-Policy", MAIN_CSP);
      } else if (relNorm === "login/login.html") {
        headers.set("Content-Security-Policy", LOGIN_CSP);
      } else if (relNorm === "ui/player.html") {
        headers.set("Content-Security-Policy", PLAYER_CSP);
      } else {
        headers.set(
          "Content-Security-Policy",
          "default-src 'none'; frame-ancestors 'self'"
        );
      }
    }
    return new Response(req.method === "HEAD" ? null : body, {
      status: 200,
      headers,
    });
  },

  /* A /__proxy/ URL must never be loaded as a document or frame. */
  isNavigationRequest(req) {
    const mode = (req.headers.get("sec-fetch-mode") || "").toLowerCase();
    const dest = (req.headers.get("sec-fetch-dest") || "").toLowerCase();
    return (
      mode === "navigate" ||
      ["document", "iframe", "frame", "embed", "object"].indexOf(dest) !== -1
    );
  },

  async proxyMetadata(req, url) {
    if (
      req.method !== "GET" &&
      req.method !== "POST" &&
      req.method !== "HEAD"
    ) {
      return intercept.fetchError();
    }
    if (intercept.isNavigationRequest(req)) {
      return intercept.fetchError();
    }
    const target = url.pathname.substring(PROXY_PREFIX.length) + (url.search || "");
    if (!target || target.length > 8192) return intercept.fetchError();
    let parsed;
    try {
      parsed = new URL(target);
    } catch (error) {
      return intercept.fetchError();
    }
    if (parsed.protocol !== "https:") return intercept.fetchError();

    const headers = {};
    for (const name of PROXY_REQUEST_HEADERS) {
      const value = req.headers.get(name);
      if (value !== null) headers[name] = value;
    }

    /* Android cannot expose an intercepted request body, so m.js sends it
       encoded in Post-Body. Consume it here too and never forward it. */
    let body = "";
    const postBody = req.headers.get("post-body");
    if (postBody !== null) {
      if (req.method !== "POST") return intercept.fetchError();
      try {
        body = decodeURIComponent(postBody);
      } catch (error) {
        return intercept.fetchError();
      }
    } else if (req.method === "POST") {
      const length = Number(req.headers.get("content-length") || "0");
      if (!Number.isFinite(length) || length < 0 || length > MAX_PROXY_REQUEST) {
        return intercept.fetchError();
      }
      let bytes;
      try {
        bytes = new Uint8Array(await req.arrayBuffer());
      } catch (error) {
        return intercept.fetchError();
      }
      if (bytes.length > MAX_PROXY_REQUEST) return intercept.fetchError();
      body = new TextDecoder().decode(bytes);
    }
    if (body.length > MAX_PROXY_REQUEST) return intercept.fetchError();

    let result;
    try {
      if (!anesa.app) anesa.app = app;
      result = await anesa.rpc("proxy_fetch", {
        url: target,
        method: req.method,
        headers,
        body,
      });
    } catch (error) {
      return intercept.fetchError();
    }
    if (!result || typeof result !== "object") return intercept.fetchError();
    const status = Number(result.status);
    if (!Number.isInteger(status) || status < 200 || status > 599) {
      return intercept.fetchError();
    }
    const outHeaders = new Headers();
    const contentType = result.headers && result.headers["content-type"];
    if (typeof contentType === "string" && contentType) {
      outHeaders.set("Content-Type", contentType);
    }
    outHeaders.set("X-Content-Type-Options", "nosniff");
    outHeaders.set("Cache-Control", "no-store");
    let payload = Buffer.alloc(0);
    if (typeof result.bodyBase64 === "string" && result.bodyBase64) {
      try {
        payload = Buffer.from(result.bodyBase64, "base64");
      } catch (error) {
        return intercept.fetchError();
      }
    }
    const nullBody =
      req.method === "HEAD" || status === 204 || status === 205 || status === 304;
    return new Response(nullBody ? null : payload, {
      status,
      headers: outHeaders,
    });
  },

  isLoopbackTarget(target) {
    if (!target || target.protocol !== "http:") return false;
    if (target.username || target.password) return false;
    if (LOOPBACK_HOSTS.indexOf(target.hostname) === -1) return false;
    if (target.search || target.hash) return false;
    const port = Number(target.port);
    if (!Number.isInteger(port) || port <= 0 || port > 65535) return false;
    if (!STREAM_PATH_RE.test(target.pathname)) return false;
    if (!anesa.streamPort || port !== anesa.streamPort) return false;
    return true;
  },

  async proxyTorrentStream(req, url) {
    if (req.method !== "GET" && req.method !== "HEAD") {
      return intercept.fetchError();
    }
    let target;
    try {
      target = new URL(url.searchParams.get("url") || "");
    } catch (error) {
      return intercept.fetchError();
    }
    if (!intercept.isLoopbackTarget(target)) {
      return intercept.fetchError();
    }
    // Forward only the range headers the media element needs; never cookies,
    // authorization, origin or arbitrary renderer-supplied headers.
    const headers = new Headers();
    const range = req.headers.get("range");
    if (range) headers.set("Range", range);
    const ifRange = req.headers.get("if-range");
    if (ifRange) headers.set("If-Range", ifRange);
    let upstream;
    try {
      upstream = await net.fetch(target.toString(), {
        method: req.method,
        headers,
        redirect: "manual",
        bypassCustomProtocolHandlers: true,
      });
    } catch (error) {
      return intercept.fetchError();
    }
    if (upstream.status >= 300 && upstream.status < 400) {
      return intercept.fetchError();
    }
    const outHeaders = new Headers(upstream.headers);
    for (const name of [
      "set-cookie",
      "set-cookie2",
      "connection",
      "keep-alive",
      "proxy-authenticate",
      "proxy-authorization",
      "te",
      "trailer",
      "transfer-encoding",
      "upgrade",
    ]) {
      outHeaders.delete(name);
    }
    outHeaders.set("X-Content-Type-Options", "nosniff");
    outHeaders.set("Cache-Control", "no-store");
    return new Response(upstream.body, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: outHeaders,
    });
  },

  async handler(req) {
    try {
      let url;
      try {
        url = new URL(req.url);
      } catch (error) {
        return intercept.fetchError();
      }
      if (
        url.protocol !== "https:" ||
        url.hostname !== common.APP_HOST ||
        url.port !== "" ||
        url.username ||
        url.password
      ) {
        return intercept.fetchError();
      }

      if (url.pathname.startsWith(PROXY_PREFIX)) {
        return await intercept.proxyMetadata(req, url);
      }

      if (url.pathname.startsWith("/__view/")) {
        if (req.method !== "GET" && req.method !== "HEAD") {
          return intercept.fetchError();
        }
        const rel = url.pathname.substring("/__view/".length);
        return await intercept.viewAsset(req, rel);
      }

      if (url.pathname === "/__torrentstream/" || url.pathname === "/__torrentstream") {
        return await intercept.proxyTorrentStream(req, url);
      }

      return intercept.fetchError();
    } catch (error) {
      console.warn("[intercept] request failed:", error && error.message);
      return intercept.fetchError();
    }
  },
};

module.exports = intercept;
