/*
 * Sidecar manager for the shared Rust torrent backend (anesa-core).
 *
 * The sidecar is a loopback HTTP/SSE process authenticated with a random
 * bearer token. It is optional: when the binary is missing or exits, the rest
 * of AnimeTV keeps working and torrent UI calls reject with a clear error.
 */
const { spawn } = require("child_process");
const crypto = require("crypto");
const fs = require("fs");
const path = require("path");

const anesa = {
  app: null,
  proc: null,
  port: 0,
  token: "",
  ready: false,
  stopping: false,
  startPromise: null,
  sseAbort: null,
  eventCallback: null,
  lastError: "Torrent engine is not running",
  lastStartAttempt: 0,
  lastStartMissingBinary: false,
  nextId: 1,

  binaryName() {
    return process.platform === "win32" ? "anesa-sidecar.exe" : "anesa-sidecar";
  },

  candidates(app) {
    const exe = this.binaryName();
    const appPath = app.getAppPath();
    const unpacked = appPath.replace(/app\.asar([\\/]|$)/, "app.asar.unpacked$1");
    const exeDir = path.dirname(app.getPath("exe"));
    const list = [
      process.env.ANESA_SIDECAR_PATH,
      process.resourcesPath ? path.join(process.resourcesPath, exe) : null,
      path.join(exeDir, exe),
      path.join(appPath, "electron", "bin", exe),
      path.join(unpacked, "electron", "bin", exe),
      path.join(appPath, "anesa-core", "target", "release", exe),
      path.join(appPath, "anesa-core", "target", "debug", exe),
      path.join(__dirname, "..", "..", "bin", exe),
      path.join(__dirname, "..", "..", "..", "anesa-core", "target", "release", exe),
      path.join(__dirname, "..", "..", "..", "anesa-core", "target", "debug", exe),
    ];
    return list.filter((p) => {
      if (!p) return false;
      try {
        return fs.statSync(p).isFile();
      } catch (error) {
        return false;
      }
    });
  },

  async start(app, onEvent) {
    if (app) this.app = app;
    if (onEvent) this.eventCallback = onEvent;
    if (this.ready && this.proc) return true;
    if (this.startPromise) return this.startPromise;
    const targetApp = app || this.app;
    if (!targetApp) {
      this.lastError = "Torrent engine is not initialized";
      return false;
    }
    this.stopping = false;
    this.lastStartAttempt = Date.now();
    this.lastError = "Torrent engine is not running";

    this.startPromise = this._start(targetApp).finally(() => {
      this.startPromise = null;
    });
    return this.startPromise;
  },

  async _start(app) {
    const candidates = this.candidates(app);
    if (candidates.length === 0) {
      this.lastStartMissingBinary = true;
      this.lastError =
        "Torrent engine unavailable: anesa-sidecar binary not found. " +
        "Build it with `npm run build-sidecar` or set ANESA_SIDECAR_PATH.";
      console.warn("[anesa] " + this.lastError);
      return false;
    }
    this.lastStartMissingBinary = false;
    const binary = candidates[0];
    const userData = app.getPath("userData");
    const configDir = path.join(userData, "anesa", "config");
    const dataDir = path.join(userData, "anesa", "data");
    const downloadDir = path.join(app.getPath("downloads"), "AnimeTV");
    try {
      fs.mkdirSync(configDir, { recursive: true });
      fs.mkdirSync(dataDir, { recursive: true });
      fs.mkdirSync(downloadDir, { recursive: true });
    } catch (error) {
      this.lastError = "Torrent engine unavailable: cannot create data directories: " + error.message;
      console.error("[anesa] " + this.lastError);
      return false;
    }

    const token = crypto.randomBytes(32).toString("hex");
    this.token = token;
    this.port = 0;
    this.ready = false;

    const args = [
      "--config-dir", configDir,
      "--data-dir", dataDir,
      "--download-dir", downloadDir,
      "--port", "0",
    ];
    console.log("[anesa] starting sidecar:", binary);
    let proc;
    try {
      proc = spawn(binary, args, {
        env: { ...process.env, ANESA_SIDECAR_TOKEN: token },
        stdio: ["ignore", "pipe", "pipe"],
        windowsHide: true,
      });
    } catch (error) {
      this.lastError = "Torrent engine unavailable: cannot start sidecar: " + error.message;
      console.error("[anesa] " + this.lastError);
      return false;
    }
    this.proc = proc;

    proc.stderr.on("data", (chunk) => {
      const text = chunk.toString().trim();
      if (text) console.warn("[anesa-sidecar] " + text);
    });
    proc.on("error", (error) => {
      this.lastError = "Torrent engine unavailable: " + error.message;
      console.error("[anesa] sidecar error:", error);
    });
    proc.on("exit", (code, signal) => {
      if (this.proc === proc) {
        this.proc = null;
        this.ready = false;
        this.port = 0;
      }
      if (!this.stopping) {
        this.lastError = `Torrent engine stopped (code ${code}, signal ${signal || "none"})`;
        console.warn("[anesa] " + this.lastError);
        this._emit({ event: "core://unavailable", payload: { error: this.lastError } });
      }
    });

    return await new Promise((resolve) => {
      let settled = false;
      let buffer = "";
      const finish = (ok) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        resolve(ok);
      };
      const timer = setTimeout(() => {
        if (!settled) {
          this.lastError = "Torrent engine unavailable: sidecar startup timed out";
          console.error("[anesa] " + this.lastError);
          try { proc.kill(); } catch (e) {}
          finish(false);
        }
      }, 30000);

      proc.stdout.on("data", (chunk) => {
        buffer += chunk.toString();
        let index;
        while ((index = buffer.indexOf("\n")) >= 0) {
          const line = buffer.slice(0, index).trim();
          buffer = buffer.slice(index + 1);
          if (!line) continue;
          if (!line.startsWith("ANESA_READY ")) {
            console.log("[anesa-sidecar] " + line);
            continue;
          }
          try {
            const ready = JSON.parse(line.substring("ANESA_READY ".length));
            this.port = Number(ready.port) || 0;
            if (ready.token) this.token = String(ready.token);
            if (!this.port) throw new Error("missing port");
            this.ready = true;
            this.lastError = "";
            console.log("[anesa] sidecar ready on 127.0.0.1:" + this.port);
            this._startEvents();
            finish(true);
          } catch (error) {
            this.lastError = "Torrent engine unavailable: invalid sidecar ready line: " + error.message;
            console.error("[anesa] " + this.lastError);
            try { proc.kill(); } catch (e) {}
            finish(false);
          }
        }
      });

      proc.once("exit", () => finish(false));
      proc.once("error", () => finish(false));
    });
  },

  _emit(event) {
    if (typeof this.eventCallback === "function") {
      try { this.eventCallback(event); } catch (error) { console.error("[anesa] event callback error:", error); }
    }
  },

  async _startEvents() {
    if (this.sseAbort) {
      try { this.sseAbort.abort(); } catch (e) {}
    }
    const controller = new AbortController();
    this.sseAbort = controller;
    const port = this.port;
    const token = this.token;
    const decoder = new TextDecoder();
    let buffer = "";
    let backoff = 500;

    const consume = async () => {
      buffer = "";
      try {
        const response = await fetch(`http://127.0.0.1:${port}/events`, {
          headers: { Authorization: `Bearer ${token}` },
          signal: controller.signal,
        });
        if (!response.ok || !response.body) {
          throw new Error("HTTP " + response.status);
        }
        backoff = 500;
        for await (const chunk of response.body) {
          buffer += decoder.decode(chunk, { stream: true });
          let split;
          while ((split = buffer.indexOf("\n\n")) >= 0) {
            const block = buffer.slice(0, split);
            buffer = buffer.slice(split + 2);
            const data = block
              .split("\n")
              .filter((line) => line.startsWith("data:"))
              .map((line) => line.slice(5).trim())
              .join("\n");
            if (!data) continue;
            try {
              this._emit(JSON.parse(data));
            } catch (error) {
              console.warn("[anesa] invalid event payload:", error.message);
            }
          }
        }
      } catch (error) {
        if (this.stopping || controller.signal.aborted) return;
        console.warn("[anesa] event stream disconnected:", error.message);
      }
      if (this.stopping || controller.signal.aborted || !this.ready || this.port !== port) return;
      setTimeout(() => {
        if (!this.stopping && this.ready && this.port === port) {
          consume();
        }
      }, backoff);
      backoff = Math.min(backoff * 2, 5000);
    };
    consume();
  },

  async rpc(method, params) {
    if (!this.ready && this.startPromise) {
      try { await this.startPromise; } catch (e) {}
    } else if (!this.ready && !this.stopping && this.app) {
      const cooldown = this.lastStartMissingBinary ? 5000 : 1000;
      if (Date.now() - this.lastStartAttempt >= cooldown) {
        try { await this.start(this.app, this.eventCallback); } catch (e) {}
      }
    }
    if (!this.ready || !this.proc || !this.port) {
      throw new Error(this.lastError || "Torrent engine unavailable");
    }
    if (typeof method !== "string" || !method.trim()) {
      throw new Error("Missing method name");
    }
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 120000);
    try {
      const response = await fetch(`http://127.0.0.1:${this.port}/rpc`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "Authorization": `Bearer ${this.token}`,
        },
        body: JSON.stringify({
          id: this.nextId++,
          method,
          params: params && typeof params === "object" ? params : {},
        }),
        signal: controller.signal,
      });
      if (!response.ok) {
        throw new Error(`Torrent engine HTTP ${response.status}`);
      }
      const data = await response.json();
      if (!data || data.ok !== true) {
        throw new Error((data && data.error) || "Torrent engine request failed");
      }
      return data.value;
    } catch (error) {
      if (error && error.name === "AbortError") {
        throw new Error("Torrent engine request timed out");
      }
      throw error;
    } finally {
      clearTimeout(timer);
    }
  },

  stop() {
    this.stopping = true;
    this.ready = false;
    if (this.sseAbort) {
      try { this.sseAbort.abort(); } catch (e) {}
      this.sseAbort = null;
    }
    if (this.proc) {
      try { this.proc.kill(); } catch (e) {}
      this.proc = null;
    }
  },
};

module.exports = anesa;
