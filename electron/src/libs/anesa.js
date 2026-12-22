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
  streamPort: 0,
  token: "",
  ready: false,
  stopping: false,
  startPromise: null,
  sseAbort: null,
  eventCallback: null,
  lastError: "Torrent engine is not running",
  lastStartAttempt: 0,
  lastStartMissingBinary: false,
  candidateError: "",
  nextId: 1,

  binaryName() {
    return process.platform === "win32" ? "anesa-sidecar.exe" : "anesa-sidecar";
  },

  /* Validate a sidecar binary path strictly: canonical file, executable,
   * owned by this user or root, not group/world-writable, and its ancestor
   * directories likewise owned by this user/root without non-sticky shared
   * writability. */
  validateSidecarBinary(raw, label) {
    const name = label || "Sidecar binary";
    if (typeof raw !== "string" || raw.indexOf("\0") !== -1) {
      throw new Error(name + " is invalid");
    }
    if (!path.isAbsolute(raw)) {
      throw new Error(name + " must be an absolute path");
    }
    let real;
    let stat;
    try {
      real = fs.realpathSync(raw);
      stat = fs.statSync(real);
    } catch (error) {
      throw new Error(name + " does not exist");
    }
    if (!stat.isFile()) {
      throw new Error(name + " must point to a regular file");
    }
    if (real.split(path.sep).some((segment) => /\.asar$/i.test(segment))) {
      throw new Error(name + " cannot be inside an asar archive");
    }
    if (process.platform !== "win32") {
      const uid = typeof process.getuid === "function" ? process.getuid() : null;
      if (uid !== null && stat.uid !== 0 && stat.uid !== uid) {
        throw new Error(name + " must be owned by the current user or root");
      }
      if ((stat.mode & 0o022) !== 0) {
        throw new Error(name + " must not be group/world-writable");
      }
      try {
        fs.accessSync(real, fs.constants.X_OK);
      } catch (error) {
        throw new Error(name + " is not executable");
      }
      let dir = path.dirname(real);
      for (let depth = 0; depth < 128; depth++) {
        let dst;
        try {
          dst = fs.statSync(dir);
        } catch (error) {
          throw new Error(name + " parent directory is not accessible");
        }
        if (!dst.isDirectory()) {
          throw new Error(name + " parent is not a directory");
        }
        if (uid !== null && dst.uid !== 0 && dst.uid !== uid) {
          throw new Error(
            name + " parent directory must be owned by the current user or root"
          );
        }
        const writableByOthers = (dst.mode & 0o022) !== 0;
        const sticky = (dst.mode & 0o1000) !== 0;
        if (writableByOthers && !sticky) {
          throw new Error(name + " resides in a shared writable directory");
        }
        const parent = path.dirname(dir);
        if (parent === dir) break;
        dir = parent;
      }
    }
    return real;
  },

  /* Validate an explicit ANESA_SIDECAR_PATH override strictly. */
  envSidecarPath() {
    const raw = process.env.ANESA_SIDECAR_PATH;
    if (raw === undefined || raw === "") return null;
    return this.validateSidecarBinary(raw, "ANESA_SIDECAR_PATH");
  },

  candidates(app) {
    this.candidateError = "";
    const envBinary = (() => {
      try {
        return this.envSidecarPath();
      } catch (error) {
        this.candidateError =
          "Torrent engine unavailable: " + error.message;
        return "";
      }
    })();
    if (this.candidateError) return [];
    const exe = this.binaryName();
    const appPath = app.getAppPath();
    const unpacked = appPath.replace(/app\.asar([\\/]|$)/, "app.asar.unpacked$1");
    const exeDir = path.dirname(app.getPath("exe"));
    const list = envBinary
      ? [envBinary]
      : [
          process.resourcesPath ? path.join(process.resourcesPath, exe) : null,
          path.join(exeDir, exe),
          path.join(unpacked, "electron", "bin", exe),
          path.join(appPath, "electron", "bin", exe),
          path.join(appPath, "anesa-core", "target", "release", exe),
          path.join(appPath, "anesa-core", "target", "debug", exe),
          path.join(__dirname, "..", "..", "bin", exe),
          path.join(__dirname, "..", "..", "..", "anesa-core", "target", "release", exe),
          path.join(__dirname, "..", "..", "..", "anesa-core", "target", "debug", exe),
        ];
    const found = [];
    for (const candidate of list) {
      if (!candidate) continue;
      try {
        const real = this.validateSidecarBinary(candidate, "Sidecar binary");
        if (found.indexOf(real) === -1) found.push(real);
      } catch (error) {}
    }
    return found;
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
        this.candidateError ||
        "Torrent engine unavailable: anesa-sidecar binary not found. " +
          "Build it with `npm run build-sidecar` or set ANESA_SIDECAR_PATH.";
      console.warn("[anesa] " + this.lastError);
      return false;
    }
    this.lastStartMissingBinary = false;
    let binary;
    try {
      // Re-validate immediately before spawning to narrow races.
      binary = this.validateSidecarBinary(candidates[0], "Sidecar binary");
    } catch (error) {
      this.lastError = "Torrent engine unavailable: " + error.message;
      console.error("[anesa] " + this.lastError);
      return false;
    }
    const userData = app.getPath("userData");
    const configDir = path.join(userData, "anesa", "config");
    const dataDir = path.join(userData, "anesa", "data");
    const downloadDir = path.join(app.getPath("downloads"), "AnimeTV");
    try {
      const ensureDir = (dir, mode) => {
        fs.mkdirSync(dir, { recursive: true, mode });
        if (process.platform !== "win32") {
          const stat = fs.lstatSync(dir);
          if (!stat.isDirectory()) {
            throw new Error("data path is not a regular directory");
          }
          fs.chmodSync(dir, mode);
        }
      };
      ensureDir(configDir, 0o700);
      ensureDir(dataDir, 0o700);
      fs.mkdirSync(downloadDir, { recursive: true });
    } catch (error) {
      this.lastError = "Torrent engine unavailable: cannot create data directories: " + error.message;
      console.error("[anesa] " + this.lastError);
      return false;
    }

    const token = crypto.randomBytes(32).toString("hex");
    this.token = token;
    this.port = 0;
    this.streamPort = 0;
    this.ready = false;

    const args = [
      "--config-dir", configDir,
      "--data-dir", dataDir,
      "--download-dir", downloadDir,
      "--port", "0",
      "--watch-stdin",
    ];
    console.log("[anesa] starting sidecar:", binary);
    let proc;
    try {
      proc = spawn(binary, args, {
        env: { ...process.env, ANESA_SIDECAR_TOKEN: token },
        stdio: ["pipe", "pipe", "pipe"],
        windowsHide: true,
      });
    } catch (error) {
      this.lastError = "Torrent engine unavailable: cannot start sidecar: " + error.message;
      console.error("[anesa] " + this.lastError);
      return false;
    }
    this.proc = proc;
    if (proc.stdin) {
      // Kept open for the sidecar's parent-lifetime watch; never written to.
      proc.stdin.on("error", () => {});
    }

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
        this.streamPort = 0;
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
        if (buffer.length > 1024 * 1024) {
          this.lastError = "Torrent engine unavailable: sidecar startup output too large";
          console.error("[anesa] " + this.lastError);
          try { proc.kill(); } catch (e) {}
          finish(false);
          return;
        }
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
            if (this.stopping || this.proc !== proc) {
              finish(false);
              return;
            }
            const ready = JSON.parse(line.substring("ANESA_READY ".length));
            const port = Number(ready.port);
            if (!Number.isInteger(port) || port <= 0 || port > 65535) {
              throw new Error("invalid port");
            }
            if (typeof ready.token !== "string" || ready.token !== token) {
              throw new Error("token mismatch");
            }
            this.port = port;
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
          if (buffer.length > 1024 * 1024) {
            throw new Error("event stream payload too large");
          }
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
    const requestId = this.nextId++;
    try {
      const response = await fetch(`http://127.0.0.1:${this.port}/rpc`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "Authorization": `Bearer ${this.token}`,
        },
        body: JSON.stringify({
          id: requestId,
          method,
          params: params && typeof params === "object" ? params : {},
        }),
        signal: controller.signal,
      });
      if (!response.ok) {
        throw new Error(`Torrent engine HTTP ${response.status}`);
      }
      const data = await response.json();
      if (!data || data.id !== requestId) {
        throw new Error("Torrent engine response mismatch");
      }
      if (data.ok !== true) {
        throw new Error(data.error || "Torrent engine request failed");
      }
      if (data.value && typeof data.value === "object") {
        if (Object.prototype.hasOwnProperty.call(data.value, "streamPort")) {
          const streamPort = Number(data.value.streamPort);
          this.streamPort =
            Number.isInteger(streamPort) && streamPort > 0 && streamPort <= 65535
              ? streamPort
              : 0;
        }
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
    this.port = 0;
    this.streamPort = 0;
    this.token = "";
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
