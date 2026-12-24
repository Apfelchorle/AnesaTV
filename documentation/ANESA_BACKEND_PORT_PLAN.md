# Anesa Backend in AnimeTV — Architecture & Hardening

Status: Restored TV-style UI with the integrated torrent backend and Android
NextLib FFmpeg software decoding; Rust/JS verified locally, Android/Electron
runtime builds pending
License: Android APK includes GPL-3.0 NextLib/FFmpeg and is distributed under
GPL-3.0; desktop builds are BUSL-1.1 (`anesa-core`); Apache-2.0 AnimeTV notices
are preserved (see NOTICE)

## 1. Scope

AnimeTV runs the shared Rust `anesa-core` torrent backend (derived from
[Anesa](https://github.com/Apfelchorle/anesa)) on Android and desktop Electron from a
single crate, with the restored TV-style bundled UI:

- In-process `librqbit` torrent engine: magnet / `.torrent` / bare hash add, metadata,
  file listing, statistics, peers, trackers, protocol status, library persistence,
  cached torrents, rescan/delete/background removal, available space, speed limits,
  HTTP webseed source registration, metadata parse caps, and an explicit temporary
  incoming-connection probe.
- Local HTTP Range streaming server (loopback only, per-session bearer token).
- Media pipeline: EBML/Matroska/VTT parsing, attachment serving, tracks, chapters and
  extracted subtitle cues.
- Discovery search: Nyaa RSS and AnimeTosho public search pages.
- Networking: optional DoH resolver (or system DNS) with public-address filtering,
  loopback SOCKS5 egress filter, and temporary NAT-PMP/UPnP mapping only for the
  incoming-connection probe.
- Android native shell: locked-down WebView for bundled UI, JNI bridge, foreground
  service, native media3 ExoPlayer.
- Electron shell: sandboxed BrowserWindow, local HTTPS interceptor, minimal preload,
  loopback sidecar manager, video.js player iframe.

Out of scope / removed:

- Provider scraping and injected provider pages, provider catalog code, remote
  script loaders (`kai`), and provider/updater release metadata artifacts. The
  TV-style UI (`m.js`, `m.css`, `p.css`, login and player assets) is restored in
  `app/src/main/assets/view/`, but every provider host stays stubbed and no provider
  page or stream is loaded. Metadata (AniList, MyAnimeList, AniSkip, ani.zip) is
  fetched through the core's same-origin `/__proxy/` route.
- Tray icon, deep links, single-instance handling, Discord Rich Presence, casting /
  DLNA, remote-access HTTP host server, auto-updater, NSFW/extension proxy plumbing.
- NZB/Usenet downloads: `torrent_create_nzb` and NZB client paths return a clear
  "not implemented" error.
- Account/auth relay infrastructure is not in this tree: the AniList QR relay lives in
  `Apfelchorle/cqn` and the MAL relay endpoint is `animetv.amarullz.com`. The restored
  UI reaches AniList/MAL metadata with existing tokens or public queries; interactive
  MAL login and provider authentication remain stubbed.

## 2. Architecture

```
                    ┌──────────────────────────────────────────────┐
                    │              anesa-core (Rust)               │
                    │ torrent · stream server · media/subtitles    │
                    │ discovery · net (DoH/egress/NAT/probe)       │
                    │ security · settings · Core JSON dispatch     │
                    └────────────┬──────────────────┬──────────────┘
                                 │                  │
                   feature=jni   │                  │   bin anesa-sidecar
                                 │                  │   (127.0.0.1 + token)
                       ┌─────────▼────────┐  ┌──────▼─────────────────┐
                       │ libanesa_core.so │  │ loopback JSON-RPC + SSE│
                       │ Android JNI      │  └──────┬─────────────────┘
                       └─────────┬────────┘         │
                                 │           ┌──────▼──────────────┐
                    ┌────────────▼────────┐  │ Electron main       │
                    │ AnesaCore.java      │  │ sidecar manager     │
                    │ AnesaBridge.java    │  │ HTTPS interceptor   │
                    │ AnesaTorrentService │  │ IPC + preload       │
                    │ AnimeView (WebView) │  └──────┬──────────────┘
                    │ ExoPlayer           │         │
                    └────────────┬────────┘         │
                                 │                  │
                    ┌────────────▼──────────────────▼──────────────┐
                    │  Bundled local UI (/__view/main.html)        │
                    │  m.js TV UI + torrent.js overlay + player    │
                    │  /__proxy/ metadata + /__torrentstream/      │
                    └──────────────────────────────────────────────┘
```

### 2.1 `anesa-core`

Crate root: `anesa-core/`. Feature-gated builds:

- default library build (`cargo test --lib`, `cargo check --all-targets`);
- `--features jni` builds the Android cdylib entry points (`src/jni_bridge.rs`);
- `--features sidecar` builds `src/bin/anesa_sidecar.rs`.

Modules:

- `core.rs` — `Core` facade owning settings, network state, torrent backend and an
  event broadcast channel. `dispatch(&str, Value)` validates parameters, rejects
  non-object params, normalizes errors and emits events. `status` reports
  `{version, engine, streamPort, downloadDir}` (effective configured download dir or
  default). `proxy_fetch` serves the UI's same-origin `/__proxy/` route with an
  exact-host https allowlist, bounded request/response bodies and revalidated
  redirects.
- `security.rs` — conservative `is_public_ip` predicate covering IPv4 special-use,
  private, CGNAT, loopback, link-local, multicast/reserved ranges and IPv6 forms that
  embed IPv4 or fall outside global unicast (`2000::/3` minus Teredo/ORCHID/6to4/
  documentation). Also validates external URLs, loopback-only player URLs, absolute
  download directories, infohashes/torrent identifiers, and remote fetch URLs
  (http/https, credentials rejected, public IP literal required). Exposes the local
  librqbit P2P blocklist ranges.
- `settings.rs` — `settings.json` load/atomic write (temp file + fsync + rename,
  `0600` file, `0700` parent on Unix) with mutex-serialized updates and best-effort
  legacy Electron settings import.
- `net/doh.rs` — JSON DoH (`application/dns-json`) resolver. HTTPS only, default port
  only, no redirects, 5 s query timeout, TTL cache, fixed bootstrap IPs for known
  providers (Cloudflare/Google/Quad9/OpenDNS). Falls back to system resolution on
  transport errors, not on valid NXDOMAIN/NODATA.
- `net/mod.rs` — request clients with `redirect(Policy::none())`, connect/request
  timeouts, and a `PublicResolver` wrapper that drops non-public resolved addresses.
  The proxy client is used for Rust-side fetches; redirect hops are revalidated
  manually by discovery and `.torrent` fetch code. Dynamic CORS host allowlist
  validation is capped at 32, exact HTTPS hostnames only (not used by the stream
  server).
- `net/egress.rs` — loopback SOCKS5 CONNECT proxy bound to `127.0.0.1:0`.
  `librqbit` tracker and peer traffic is pointed at it via `socks5h://`. It accepts
  only loopback clients, handles CONNECT only (no BIND/UDP ASSOCIATE), resolves
  domain names through the core's public resolver, pins the vetted IP literal before
  connecting (DNS rebinding defense), rejects non-public destinations, caps
  concurrent connections (128), bounds handshake/connect time, and half-closes and
  drains unread request bytes after error replies so TCP RSTs (notably on Windows)
  do not drop the SOCKS error response.
- `net/nat.rs` / `net/probe.rs` — explicit incoming-connection probe only: binds a
  temporary DHT node on a public-filtered socket, requests short-lived NAT-PMP/UPnP
  mappings, announces a test infohash and waits up to 30 s for a public peer request.
  No background NAT keepalive is started for the torrent session and librqbit's own
  UPnP forwarding is disabled.
- `torrent/sanitize.rs` — untrusted magnet/torrent rewriting before librqbit:
  - magnets: validate btih, drop unknown params (including `xs`/`ws`), drop UDP and
    other non-HTTP(S) trackers, reject non-public/credentialed/control-char tracker
    URLs; fall back to fixed public HTTP(S) trackers only if none remain;
  - `.torrent`: bencode rewriter preserves top-level values and the `info`
    dictionary (infohash preserved) while replacing `announce`/`announce-list` with
    sanitized HTTP(S) trackers; bounded length/depth/byte caps.
- `torrent/rqbit.rs` — librqbit session with:
  - DHT disabled (`dht: None`), local service discovery disabled, UPnP disabled;
  - loopback SOCKS5 egress proxy configured in session `connect` options;
  - peer listener binds `127.0.0.1:0` by default (`torrent_port == 0`) to avoid
    exposing the peer protocol to the LAN; an explicitly configured port binds
    `0.0.0.0:<port>` (IPv4) for router-forwarded inbound peers;
  - locally generated `file://` P2P blocklist derived from `P2P_BLOCKLIST_RANGES`;
  - per-torrent peer limit / rate limits from validated settings;
  - streaming download selection, file list cap (`10_000` files), metadata parse
    timeout/caching, attachment/media parsing limits;
  - local streaming server bound to `127.0.0.1:0` with a random per-session token;
  - `protocol_status` reports DHT/LSD truthfully and PeX availability
    (`!is_private`; librqbit enables PEX for non-private torrents unconditionally);
  - remote `.torrent` URLs are fetched by `core::fetch_torrent_bytes` through the
    public-filtered client (32 MiB cap, every redirect revalidated), never by
    librqbit's own HTTP client.
- `torrent/stream_server.rs` — axum loopback server. Route takes
  `/stream/{token}/{hash}/{file_id}/{filename}` and
  `/attachment/{token}/{hash}/{file_id}/{att_id}/{filename}`; validates token in
  constant time, only serves known torrent files/attachments, supports single HTTP
  Range requests, caps concurrent stream responses at 16, sanitizes MIME/filename
  headers, no-store/no-sniff, and no wildcard CORS layer. Out-of-range/malformed
  requests are rejected.
- `torrent/scrape.rs` / `torrent/media.rs` / `torrent/subtitles.rs` /
  `torrent/library.rs` / `torrent/source.rs` — tracker scraping through filtered
  clients, media parsing with bounds, subtitle cue extraction, atomic library/cache
  persistence, HTTP webseed sources.
- `discover.rs` — Nyaa RSS and AnimeTosho HTML parsing through the filtered proxy
  client; query trimmed, max 200 chars, limit clamped 1..50, redirects revalidated
  manually, result ordering deterministic when combining sources.
- `matching.rs` — release-title parsing (group, season, episode/range/batch,
  resolution, source, audio) and ranking for a media/episode query: bounded title
  queries, dedupe by infohash, exact-episode over batch, year/quality/seeders/size
  scoring, and a capped ranked result list.
- `jni_bridge.rs` — JNI entry points with a bounded core-handle registry (max 8),
  handle validation, lock-free RPC calls, and clamped event-poll timeout.
- `bin/anesa_sidecar.rs` — loopback HTTP sidecar:
  - binds `127.0.0.1:0` (or `--port`), prints a single
    `ANESA_READY {"port":...,"token":"..."}` line on stdout;
  - bearer token from `--token` / `ANESA_SIDECAR_TOKEN` / random 24-byte value,
    minimum 16 chars; constant-time comparison on every `/rpc` and `/events`
    request;
  - `POST /rpc` JSON envelope `{id, method, params}` → `{id, ok, value|error}`,
    `GET /events` SSE `CoreEvent` stream, `GET /health`;
  - 1 MiB body limit; no CORS headers; graceful shutdown on SIGINT/SIGTERM;
  - closes all inherited non-stdio file descriptors on Unix before starting the
    async runtime (no Electron cache files, app.asar handles, or debugging sockets
    leak into the sidecar);
  - `--watch-stdin` exits gracefully when the parent Electron pipe closes, so an
    abruptly killed app does not leave an orphaned sidecar listening.

## 3. Android integration

Files: `app/src/main/java/com/amarullz/androidtv/animetvjmto/`

- `Conf.java` — locked virtual origin `1.1.1.1` and static user agent.
- `AnesaCore.java` — loads `libanesa_core.so` with error capture, creates
  `files/anesa/config`, `files/anesa/data`, and download dir (external Downloads
  subdir when available), keeps native core handle, exposes synchronous JSON
  envelope calls, and polls events on a daemon thread (`nativePollEvent` 500 ms).
  `nativeCall` is not executed while holding the class monitor.
- `AnesaBridge.java` — registers as `_JSAPI`:
  - `anesaCall(callId, method, paramsJson)` validates call id length, method
    allowlist, 1 MiB params cap and JSON object shape; executes on a bounded thread
    pool (max 6, bounded queue/active call limit) and posts
    `window.__ANESA_CALLBACK(callId, envelopeJson)` to the UI;
  - auto-starts `AnesaTorrentService` and `AnesaCore`; resets stale `streamPort` to
    0 when `status` fails / engine stops; generation guards prevent callbacks/events
    from leaking across detach/shutdown; `shutdown` waits for active calls and stops
    the service/core.
  - events are delivered as `window.__ANESA_EVENT(eventJson)`.
- `AnesaTorrentService.java` — non-exported foreground service (`dataSync`) with a
  low-importance notification channel and immutable content intent; stops the core
  on destroy.
- `AnimeView.java` — WebView and native player owner:
  - starts at `https://1.1.1.1/__view/login/login.html#appstart`; navigation allows
    only `/__view/main.html` (no query/fragment) and `/__view/login/login.html`
    (no query; `#appstart` or `#pp=<n>` only);
  - `shouldInterceptRequest` serves `GET`/`HEAD` under `/__view/`, plus the
    same-origin `/__proxy/` metadata route (`GET`/`POST`/`HEAD`, never main-frame;
    the POST body is consumed from the `Post-Body` header because WebView
    intercepts do not expose XHR bodies). Asset paths reject backslashes, NUL,
    control chars, empty/`.`/`..` segments and overlength paths, read from APK
    assets `view/`, and set MIME type, `no-store`, `nosniff`,
    `Referrer-Policy: no-referrer`, and CSP per HTML file (`main.html`,
    `login/login.html`, `ui/player.html`, otherwise strict `default-src 'none'`);
    everything else is a 404 response with no-store/nosniff;
  - `JSViewApi` exposes bounded storage/profile/network/UI helpers, prompt dialogs
    and native ExoPlayer controls; APK install, updater, provider, cast and voice
    paths are stubs (no microphone permission is requested);
  - WebSettings: JavaScript enabled only for bundled UI; windows disabled, file and
    content access disabled, universal/file URL access disabled, save form data off,
    DOM storage/database off, geolocation off, mixed content never, cache
    `LOAD_NO_CACHE`, zoom off;
  - Rust HTTPS on Android uses an explicit rustls config built from the system CA
    store (`/apex/com.android.conscrypt/cacerts`, `/system/etc/security/cacerts`),
    because `rustls-platform-verifier` needs a Kotlin/JNI component and `Context`
    initialization that this app does not bundle; desktop keeps the platform
    verifier;
  - native `ExoPlayer` with `LoopbackHttpDataSource`; `isAllowedVideoUrl` accepts
    only `http://127.0.0.1:<active streamPort>/stream/...` or `/attachment/...`
    with no userinfo/query/fragment, matching the active `AnesaBridge` stream port
    and exact stream path regex;
  - lifecycle handles media session state, rotation/orientation, IME visibility,
    back-key delegation to `AnesaUI.onBackPressed()`, and activity finish.
- `LoopbackHttpDataSource.java` — media3 HTTP data source that revalidates URL before
  every open, never follows redirects (even same-protocol), rejects non-GET, sends
  only allowlisted headers (no host/cookie/authorization/proxy-auth/connection/
  content-length/range/accept-encoding overrides), enforces Range semantics
  (200 only for position 0, 200 with nonzero position rejected, 206 expected for
  ranged requests), bounds connect/read timeouts, exposes response headers only
  from the live connection, and cleans up streams/connections.
- `MainActivity.java` — maps TV/remote/media keys to the UI numeric key events,
  debounces play/pause, owns media session, saves/restores view state, and calls
  `AnesaBridge.shutdown` when finishing.
- Manifest/resources: `allowBackup="false"`, non-exported foreground service,
  permissions limited to `INTERNET`, `FOREGROUND_SERVICE`,
  `FOREGROUND_SERVICE_DATA_SYNC` and `POST_NOTIFICATIONS`; `network_security_config`
  permits cleartext only for `127.0.0.1` and `localhost` (base cleartext false) on
  API 24+; manifest `usesCleartextTraffic="true"` remains for API 23 fallback
  where the network security config is not applied. App traffic is HTTPS to the
  locked origin or loopback stream validated above.

Gradle (`app/build.gradle`): compileSdk 36, targetSdk 34, minSdk 23, AGP 8.13.2
and Gradle 8.13, NDK 27.2.12479018, Java 8 source/target, `cargo ndk` tasks build
`libanesa_core.so` (debug `arm64-v8a,armeabi-v7a,x86_64`; release `arm64-v8a`
overridable with `-PanesaAbis=...`) with 16 KB page-size linker flag; release
signing only when `RELEASE_STORE_FILE` is provided; media3
ExoPlayer/datasource/common 1.11.1 plus `nextlib-media3ext:1.11.1-0.19.0`
(GPL-3.0). `NextRenderersFactory` with `DecoderManager` exposes MediaCodec and
NextLib FFmpeg renderers (AUTO: hardware, software MediaCodec, then FFmpeg);
`AnimeView` retries runtime decoder failures once with FFmpeg mode, selects the
requested audio language via `DefaultTrackSelector` overrides, reports fatal
errors to the UI, and keeps the original `pb` player interface.

## 4. Electron integration

Files: `electron/src/`

- `animetv.js` (main process):
  - Squirrel Windows install/update shortcut handling only;
  - BrowserWindow security options: `webSecurity`, `contextIsolation: true`,
    `sandbox: true`, `nodeIntegration: false`, `nodeIntegrationInSubFrames: false`,
    `webviewTag: false`, `spellcheck: false`, devtools only when unpackaged;
  - denies all session permission requests/checks/device permissions, cancels all
    downloads, denies window-open requests and webview attachment globally;
  - main-frame navigation/redirect allows only exact
    `https://1.1.1.1/__view/main.html` (no query/hash) and
    `https://1.1.1.1/__view/login/login.html` (no query; `#appstart` or
    `#pp=<n>` only), with no credentials;
  - `ipcMain.handle("anesa-call")` requires sender = main window webContents, frame
    = mainFrame, frame URL = one of the bundled shell URLs, and method in the fixed
    21-method allowlist; then forwards to sidecar RPC;
  - bounded JSON config/vars persistence for the UI (2 MiB cap, `0600` atomic
    writes), `main` window commands, an https-only `intent-start` allowlist and an
    app-origin-only `set-url` handler;
  - BrowserWindow icon uses the bundled `electron/animetv.png` asset (not the
    excluded `tools/` tree).
  - starts sidecar on `whenReady`, stops on `before-quit`, forwards `anesa-event`
    to the window.
- `libs/anesa.js` — sidecar manager:
  - validates sidecar binary path strictly: absolute, canonical realpath, regular
    file, executable, owned by current user or root, not group/world-writable;
    rejects virtual paths inside `.asar` archives; ancestor directories likewise
    owned by user/root, non-sticky shared-writable directories rejected; supports
    `ANESA_SIDECAR_PATH` override with the same validation; searches packaged
    (`app.asar.unpacked/electron/bin`), unpacked and dev locations;
  - creates config/data dirs with `0700` and chmods on Unix;
  - spawns `anesa-sidecar --config-dir ... --data-dir ... --download-dir ... --port 0 --watch-stdin`
    with random 32-byte token in `ANESA_SIDECAR_TOKEN` and a private stdin pipe
    kept open for parent-lifetime detection; requires
    `ANESA_READY` line token/port match within 30 s and caps startup stdout buffer at
    1 MiB;
  - RPC request timeout 120 s, response id must match, `streamPort` is read only
    from successful object responses inside 1..65535;
  - SSE reconnect with exponential backoff capped at 5 s, 1 MiB buffer cap, JSON
    event parsing errors ignored; emits `core://unavailable` on unexpected exit.
- `libs/intercept.js` — custom `https` protocol handler:
  - URL must be `https://1.1.1.1/...` with no credentials/port;
  - `/__view/*` serves only `GET`/`HEAD` from resolved and realpath-contained files
    under `app/src/main/assets/view/`, with MIME/type map, `nosniff`,
    `Referrer-Policy: no-referrer`, `Cache-Control: no-cache`, per-HTML CSP
    (`main.html`, `login/login.html`, `ui/player.html`, strict default otherwise);
  - `/__proxy/<https target>` forwards `GET`/`POST`/`HEAD` (never navigations) to
    the sidecar's `proxy_fetch`, passing only safe headers and a bounded body,
    returning the status/content-type/binary body with `no-store`/`nosniff`;
  - `/__torrentstream/?url=...` accepts only `GET`/`HEAD` with target
    `http://127.0.0.1|localhost|[::1]|::1:<active streamPort>/stream/...` or
    `/attachment/...` with no query/hash/credentials, exact route regex, active
    port match; forwards only Range/If-Range headers, uses `redirect: "manual"`,
    rejects 3xx responses, strips cookies/connection/proxy/transfer headers, sets
    `nosniff`/`no-store`;
  - every other request returns 404 with `no-store`/`nosniff`;
  - `viewRequest` resolves paths inside view root, rejects NUL/backslash/absolute/
    traversal, checks `realpath` containment and regular file.
- `preload.js` — exposes `_JSAPI` only when `process.isMainFrame`; API covers
  bounded storage/vars, profiles, dns/SD settings, fullscreen/window commands,
  display stubs, prompt/cast/voice/update stubs, `anesaCall(method, params)` via
  `ipcRenderer.invoke`, and `anesaOnEvent(cb)` returning unsubscribe. No raw
  `ipcRenderer`, Node or shell exposure.
- `libs/common.js` — app origin `1.1.1.1`, user agent, path helpers and safe
  `/__view/` resolution.
- `win/squirrel.js`, `win/args.js` — Windows installer shortcuts only.
- `build-sidecar.js` — builds `anesa-sidecar` with Cargo (`--release` or `--debug`,
  optional `--target`) and copies into `electron/bin/` (chmod 0755 on Unix),
  removing stale opposite-platform binary names.

## 5. UI and playback

Assets: `app/src/main/assets/view/`

- `main.html` — TV UI document loading `/__view/m.css`, `/__view/p.css`,
  `/__view/torrent.css`, `/__view/qrcode.min.js`, `/__view/torrent.js` and
  `/__view/m.js`, with preloaded local fonts (`firac.ttf`, `icon.woff2`) and a
  same-origin CSP (`default-src 'self'; script-src 'self'; style-src 'self'
  'unsafe-inline'; img-src 'self' data: blob:; ... object-src 'none'; base-uri
  'none'; form-action 'none'`).
- `m.js` / `m.css` / `p.css` — restored TV-style Home/Search/MyList/detail/player
  UI. Remote AniList/MAL/AniSkip/ani.zip requests and remote images go through
  `/__proxy/`; localStorage uses a `_JSAPI`-backed shim (Android DOM storage stays
  off); provider/remote font/YouTube/update fetches are neutralized or stubbed.
- `login/login.html` + `login/login.js` + styles — profile selector (optionally
  `#pp=<n>` / `#appstart`) backed by `_JSAPI` storage and profile settings.
- `torrent.js` — self-contained IIFE exposing `window.AnesaUI`,
  `window.__ANESA_CALLBACK`, `window.__ANESA_EVENT`, `window._KEYEV`; builds all DOM
  programmatically without injecting untrusted HTML; handles:
  - Root tabs: Search, Active, Library, Settings, plus Files/Details view stack.
  - Search: Nyaa / AnimeTosho / all, query prompt, limit 1..50, add magnet / URL /
    infohash, background download, details.
  - Active: `torrent_active` + `torrent_library` polling every ~1.8 s only while
    visible/open/root tab active, non-overlapping requests, unchanged-signature
    render skip, actions for files, rescan, remove background, delete (confirm),
    details/protocol status.
  - Library: `torrent_library` + `torrent_cached`; rescan/delete/details/add;
  - Settings: download folder (`set_download_dir`), available space, incoming port
    check (`torrent_check_incoming_connections`), DHT toggle (compatibility label;
    backend DHT always off), PeX compatibility flag, streamed download, persist,
    speed limit, connection budget, max connections, torrent port, DoH URL
    (`set_doh`), NZB unsupported notice; settings auto-save full `ClientSettings`
    through `update_settings` and reload on failure.
  - Files / Details: file list with video detection, primary play for video files,
    details with media/protocol info, back pops the stack.
  - Subtitle events (`torrent://subtitle`): cues cached per `(hash, id)`, track menu
    from `torrent_tracks` with Off support, ASS/SSA sanitizing (alignment
    detection, stripping `{...}` override tags, `\N`/`\n`/`\h`, HTML escaping),
    active cue rendering with duration/fallback timing.
- `ui/player.html`, `ui/video.min.js` — Electron player iframe for video.js.
  Player CSP allows `'self'` plus inline scripts/styles (the bundled player glue),
  no remote sources; player accepts
  only same-origin `/__torrentstream/` proxy URLs or direct loopback HTTP URLs,
  maps container types (mp4/webm/m3u8), and exchanges JSON `{vcmd, val}` messages
  with the parent while the parent filters `e.source === iframe.contentWindow`.
  Android uses native ExoPlayer instead of this iframe.
- `torrent.css` — local overlay/player styling.

## 6. RPC and data contract

Transport:

- Electron: `_JSAPI.anesaCall(method, params)` → `anesa-call` IPC → sidecar
  `POST /rpc` with bearer token; 120 s timeout; `_JSAPI.anesaOnEvent(cb)` receives
  sidecar SSE events forwarded by main IPC.
- Android: `_JSAPI.anesaCall(callId, method, paramsJson)` → `AnesaBridge.call` →
  native core call; callback envelope via `window.__ANESA_CALLBACK`; 130 s JS
  timeout; events via `window.__ANESA_EVENT`.

Commands (`Core::dispatch`):

- `version` → core version string.
- `status` → `{version, engine, streamPort, downloadDir}`; `engine: false` means
  degraded `StubTorrentBackend`.
- `get_settings` → full `AppSettings` (`playerPath`, `torrentPath`, `hideToTray`,
  `angle`, `doh`, `zoom`, `torrentSettings`); `update_settings {settings}` persists
  `ClientSettings`; `set_doh {dns}` (empty clears; otherwise https public URL
  validated and applied to clients); `set_download_dir {path}` validates an existing
  absolute non-root directory without traversal.
- `add_torrent {id, media_id?, episode?, background?}` → `TorrentFile[]`; `id` is a
  magnet (sanitized), `.torrent` URL (fetched through public-filtered client with
  redirect validation), bare 40/64-hex infohash or byte array.
- Single-hash: `torrent_info`, `torrent_file_info`, `torrent_peer_info`,
  `torrent_trackers`, `torrent_protocol_status`.
- Hash lists: `torrent_rescan`, `torrent_delete`, `torrent_remove_background`,
  `torrent_update_peer_counts`.
- Lists: `torrent_active`, `torrent_library`, `torrent_cached`.
- Per-file: `torrent_tracks`, `torrent_chapters`, `torrent_attachments`,
  `torrent_subtitles`.
- Utilities: `torrent_check_available_space {path?}`;
  `torrent_check_incoming_connections {port}` (30 s max probe, temporary mapping);
  `torrent_download_progress {percent}` emits event; `torrent_create_http_webseed
  {hash, url, authorization?, file_index?, rate_limit?}`; `torrent_create_nzb`
  returns unsupported error.
- `discover_search {query, source, limit}` → `DiscoveryResult[]` with camelCase
  fields (`source, title, link, magnet?, torrentUrl?, infoHash?, size, sizeBytes?,
  seeders?, leechers?, downloads?, category?, published?`), source `all|nyaa|
  animetosho`, limit 1..50 clamped.
- `discover_match {titles, episode?, episode_count?, year?, format?, quality?,
  limit?}` → ranked release candidates with parsed fields, score and reasons.
- `proxy_fetch {url, method?, headers?, body?}` → `{status, headers, bodyBase64}`;
  https only, exact-host allowlist, `GET`/`POST`/`HEAD`, safe headers only, bounded
  request/response bodies and every redirect hop revalidated.
- `enable_cors {urls}` exists in core dispatch for allowlist validation but is not
  exposed in the Android or Electron UI allowlists.

Main shapes:

- `TorrentFile {name, hash, type, size, path, url, lan, id}` (`type` is MIME).
- `TorrentInfo {name, progress, size:{total,downloaded,uploaded},
  speed:{down,up}, time:{remaining,elapsed}, peers:{seeders,leechers,wires},
  pieces:{total,size}, hash}`.
- `LibraryEntry {mediaId, episode, files, hash, progress, date, size, name,
  background?}`.
- `FileInfo {name, size, progress, selections}`.
- `SubtitleTrack {number, language, type, _compressed, default, forced, name?,
  header?}`.
- `ProtocolStatus {dht, lsd, pex, nat, forwarding, persisting, streaming}`.
- Stream URLs: `http://127.0.0.1:{streamPort}/stream/{token}/{hash}/{id}/{file}` or
  `/attachment/{token}/{hash}/{id}/{att}/{file}`.

Client settings semantics: `torrentDht == true` means "disable DHT" in legacy UI
semantics, but DHT is unconditionally disabled in the session now; `torrentPex`
compatibility flag is stored/reported but librqbit PEX is not disabled through a
public session option; `torrentSpeed` is MiB/s (`<= 0` unlimited); defaults:
`torrentStreamedDownload=true`, `torrentSpeed=40`, `connectionBudget=500`,
`maxConns=50`, `torrentPort=0`, `dhtPort=0`, `torrentPersist=false`, `nzbPort=119`,
`nzbPoolSize=5`, `remoteAccess="off"`.

## 7. Packaging and CI

- Electron runtime upgraded to `>=45.8.2` (currently `^45.8.2`); `npm audit` and
  `npm audit --omit=dev` both report 0 vulnerabilities with local overrides:
  - `vendor/plist-compat` (aliased over `plist-core: npm:plist@6.0.1`) exposes plist
    6 named exports plus a default export used by Electron packaging tools;
  - `vendor/image-size-compat` (aliased over `image-size-core: npm:image-size@2.4.0`)
    exposes the legacy callback API used by `appdmg`.
- `package.json` `pack-*` scripts add `--ignore=^/vendor`, run electron-packager
  with `--no-prune` plus a `/node_modules/` allowlist regex for the runtime closure
  of `fs-plus` and `yargs` (32 packages; Windows Squirrel scripts), unpack
  `electron/bin` for the sidecar, and exclude build-only optional installer
  packages/dev tools plus `anesa-core`, `tools`, Android sources and docs.
  `package-lock.json` pins the resolved override graph.
- Workflows:
  - `nightly-build.yml`: push path filters cover `anesa-core/**`,
    `app/build.gradle`, Android manifest/java/res, view assets, `electron/**`,
    `package.json`, `package-lock.json`, `vendor/**`, and the workflow file. Jobs:
    Rust unit + sidecar tests + JNI compile check; Android debug APK build
    (arm64, SDK/NDK setup, no signing); desktop matrix builds sidecar and
    installers; Android release build with Rust targets + cargo-ndk + signing
    secrets; a `publish_release` job that collects the APK, Windows installer,
    Linux deb and portable zips into the rolling draft `latest` release on
    `Release:`/dispatch (update payloads are not published).
  - `windows-build.yml`: push/PR filters cover the same paths; x64/arm64 jobs run
    Rust tests, build sidecar for the target triple, package with electron-packager,
    verify the unpacked sidecar path, create portable zip and upload artifacts.

## 8. Verification status

Completed locally:

- Restored UI integration: `cargo test --lib` (79 passed, 3 ignored),
  `node --check` on `m.js`, `torrent.js`, login and Electron sources, and a
  `javac` parse of the Android sources (only missing-SDK symbols, no syntax
  errors; no Android SDK/Electron binary is installed here).
- Rust: `cargo test --lib` (79 passed, 3 ignored), sidecar integration tests
  (2 passed, including watched-stdin parent-death exit), `cargo check --all-targets`,
  `cargo check --features jni --lib`, and release sidecar build (`npm run build-sidecar`).
- Rust dependency hardening: `librqbit` uses
  `default-features = false, features = ["http-api-client", "rust-tls"]` (dropping
  `crypto-hash`); `quick-xml` upgraded to `0.41`; `[patch.crates-io]` patches in
  `anesa-core/vendor/` raise `librqbit-utp`'s `ringbuf` floor to `0.5.2`
  (RUSTSEC-2026-0293), replace `librqbit-dht`'s `chrono` peer-store timestamp with
  `std::time::SystemTime` (RUSTSEC-2026-0543), and alias `netlink-packet-utils`'s
  `paste` dependency to `pastey` (RUSTSEC-2024-0436). `cargo tree` confirms
  `crypto-hash`, `paste`, `ringbuf 0.4.x`, and `chrono` are absent from the
  compiled dependency graph (`chrono` remains in `Cargo.lock` only as an unenabled
  optional dependency of `serde_with`).
- Electron 45.8.2 smoke under Xvfb: UI boots at `https://1.1.1.1/__view/main.html`,
  sidecar starts/streams port, local fonts load, `_JSAPI` allowlist rejects unknown
  methods, permission permission checks are denied, `window.open` returns null,
  `/__torrentstream/` rejects bad routes/targets/queries with 404, player iframe
  loads and reports messages with origin `https://1.1.1.1`, config/data dirs `0700`.
- Node packaging audit: `npm ci` succeeds, `npm audit` / `npm audit --omit=dev`
  report 0 vulnerabilities; plist/image-size compatibility and `electron-packager`
  verified; Linux `pack-linux` output was launched under Xvfb: the bundled release
  sidecar resolved from `resources/app.asar.unpacked/electron/bin/anesa-sidecar`,
  sidecar/stream listeners bound to ephemeral loopback ports, UI/fonts/player
  booted, `/__torrentstream/` probes rejected bad routes, config/data dirs were
  `0700`, the sidecar had only its own runtime descriptors (no inherited
  app.asar/cache/CDP descriptors), and after `SIGKILL` of the Electron main process
  the sidecar exited (no remaining listeners). `app.asar` contained 828 entries and
  only the 32-package runtime closure of `fs-plus`/`yargs`, excluding `vendor/`,
  `tools/`, `server.json`, `anesa-core/`, build-only installer/dev modules and
  plist/image-size shims.
- Android: Java classes compile with `javac -source 8 -target 8` against stub
  Android/media3 classes; resource/Manifest XMLs parse successfully. No full Android
  SDK/APK/device run is available in this environment.

Remaining verification:

- CI run of `nightly-build.yml` and `windows-build.yml` (Rust cross-targets, Android
  Gradle/APK build, Windows/macOS packaging matrix).
- Android APK install/playback smoke on device/emulator (ExoPlayer loopback
  streaming, seeking, subtitles, background service).
- Release signing requires repository secrets (`RELEASE_KEYSTORE`,
  `RELEASE_PASSWORD`, `RELEASE_STORE_PASSWORD`, `RELEASE_KEY_ALIAS`,
  `RELEASE_KEY_PASSWORD`); no release has been signed here.
- macOS DMG packaging requires the `appdmg` optional dependency on macOS; local
  Linux environment cannot build/notarize DMG.

## 9. Risks and mitigations

| Risk | Mitigation |
| --- | --- |
| Torrent peers/trackers reaching private/loopback networks | Loopback SOCKS5 egress filter + DoH-aware public resolver + P2P blocklist; UDP/non-HTTP trackers stripped; DHT/LSD off. |
| Remote `.torrent` / discovery redirects to private hosts | Manual redirect loop with `validate_remote_fetch_url` on every hop, rustls client with redirects disabled, size caps. |
| Renderer XSS / provider content hijack | Provider pages stay stubbed; only bundled assets served; strict same-origin CSP; local fonts; no remote frames/scripts/styles; navigation locked to main/login URLs; metadata proxy is exact-host allowlisted with bounded responses. |
| Electron IPC abuse from compromised renderer | Main-frame + sender + exact URL validation, method allowlist, sandboxed renderer, preload main-frame only, permissions/downloads/popups/webviews denied. |
| Sidecar hijack / binary replacement | Loopback bind + random bearer token + constant-time auth + strict binary ownership/executable checks + 0700 config/data dirs + 1 MiB limits. |
| Orphaned sidecar / inherited Electron descriptors | Unix startup closes inherited non-stdio fds before runtime setup; `--watch-stdin` graceful exit on parent pipe EOF; verified no listeners remain after `SIGKILL` of the parent. |
| Torrent peer ingress port | When `torrent_port == 0` (default), the BitTorrent peer listener binds `127.0.0.1:0` (loopback only); an explicitly configured port binds `0.0.0.0:<port>` (IPv4). Stream/API servers stay loopback-only, automatic UPnP is off, and only a user-triggered incoming probe temporarily maps ports/announces a test infohash. |
| Local web pages probing loopback stream server | Per-session token in path + no wildcard CORS + loopback-only bind; Electron proxy only exposes active validated stream route; Android ExoPlayer only accepts pinned stream port/path. |
| Android WebView file/asset traversal | Interceptor serves `GET/HEAD /__view/*` with normalized segments and APK asset root, plus non-navigation `/__proxy/` calls; everything else 404s. |
| Sideloaded partial UI / legacy assets | UI restored from a pinned commit; provider hosts and updater artifacts stay removed; package scripts ignore dev/build directories; asar verified in packaging test. |
| Toolchain/dependency supply chain | Electron upgraded to 45.8.2; lockfile-pinned `npm ci`; `npm audit` clean; local compatibility shims locked to exact npm packages; vendor excluded from packaged asar and pack scripts allowlist only the runtime dependency closure. |
| Android API 22–23 cleartext fallback | Only loopback stream validation exists in native player; WebView origin is local served HTTPS and cannot navigate externally; network_security_config restricts API 24+ to loopback. |

## 10. License

`anesa-core` is a derivative of Anesa and is licensed under BUSL-1.1
(`anesa-core/LICENSE`). AnimeTV code remains Apache-2.0 (`LICENSE`). Combined
distributions bundling `anesa-core` with AnimeTV are distributed under BUSL-1.1 with
the original Apache-2.0 copyright and license notices preserved; see root `NOTICE`.
