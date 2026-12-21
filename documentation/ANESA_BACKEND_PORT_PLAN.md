# Porting the Anesa Backend into AnimeTV

Status: Approved plan (scope locked) — implementation in progress
License: BUSL-1.1 (combined `anesa-core` + AnimeTV distribution)

## 1. Goal

Give AnimeTV the torrent streaming backend from [Anesa](https://github.com/Apfelchorle/anesa)
(Rust + Tauri) on **both Android and desktop (Electron)** from a single shared Rust
crate, without changing AnimeTV's existing streaming-source workflow.

In scope:

- In-process `librqbit` torrent engine: magnet / `.torrent` add, metadata, file listing,
  statistics, peers, trackers, protocol status, library persistence, cached torrents,
  rescan/delete/background removal, available space, incoming-connection probe.
- Local HTTP Range streaming server (loopback only, per-session bearer token).
- Media pipeline: EBML/Matroska/VTT parsing, attachments, tracks, chapters, embedded
  subtitle extraction events.
- Networking: DoH resolver, system resolver with public-address filtering, CORS
  allowlist, NAT-PMP / UPnP port mapping.
- HTTP webseeds (`create_http_webseed`) in front of the torrent reader.
- Settings persistence (`settings.json`) and runtime updates.
- Discovery: Nyaa RSS and AnimeTosho search, feeding torrent results into the UI.
- Lightweight torrent browser / library UI in AnimeTV (Android WebView assets and
  Electron renderer), playback through a dedicated torrent player overlay (ExoPlayer
  on Android, video.js iframe on Electron).

Out of scope (desktop-only / unrelated Anesa features):

- Tray icon, window management, deep links, single-instance handling.
- Discord Rich Presence, casting / DLNA, remote-access host server, auto-updater,
  NSFW/extension proxy plumbing, NZB client (methods remain stubbed and return a clear
  error, as in Anesa).

## 2. Architecture

```
                    ┌──────────────────────────────────────────┐
                    │            anesa-core (Rust)             │
                    │  torrent::* | net::* | security | settings│
                    │  Core facade + JSON dispatch + events     │
                    └───────────────┬───────────┬───────────────┘
                                    │           │
                 feature = "jni"    │           │   bin anesa-sidecar
                                    │           │
                     ┌──────────────▼──┐   ┌────▼─────────────────┐
                     │ libanesa_core.so│   │ loopback HTTP+SSE    │
                     │ Android JNI     │   │ (127.0.0.1 + token)  │
                     └───────┬─────────┘   └────┬─────────────────┘
                             │                  │
                ┌────────────▼────────┐  ┌──────▼──────────────┐
                │ AnesaCore.java      │  │ Electron main       │
                │ AnesaTorrentService │  │ sidecar manager     │
                │ AnesaBridge (JS)    │  │ IPC + preload       │
                └────────────┬────────┘  └──────┬──────────────┘
                             │                  │
                ┌────────────▼──────────────────▼──────────────┐
                │   AnimeTV WebView UI (assets/view/torrent.js)│
                │   Torrent search / files / library / player  │
                └──────────────────────────────────────────────┘
```

### 2.1 `anesa-core` crate

`AnimeTV-master/anesa-core/` is a Tauri-free library extracted from Anesa's
`src-tauri/src`:

- `torrent/` — engine, stream server, library, media/subtitles, scrape, sources.
- `net/` — DoH, system resolver, public-IP guard, NAT/UPnP, incoming probe.
- `security.rs`, `settings.rs`, `events.rs` — validation and persistence.
- `core.rs` (new) — `Core` facade owning settings, network state, torrent state and an
  event broadcast channel. Exposes an async JSON dispatch method with explicit argument
  validation, matching the Anesa Tauri command surface.
- `discover.rs` (new) — Nyaa RSS and AnimeTosho search parsers using the core HTTP client.
- `jni_bridge.rs` (new, `feature = "jni"`) — JNI entry points for Android.
- `bin/anesa_sidecar.rs` (new, `feature = "sidecar"`) — loopback JSON-RPC + SSE server
  for the Electron shell.

Tauri-only calls (`tauri::async_runtime::spawn`, event emission to a window) are
replaced by `tokio::spawn` and a `tokio::sync::broadcast` event channel. The three
spawn sites in Anesa were the only Tauri dependencies inside the extracted modules.

### 2.2 Android integration

- `AnesaCore.java` loads `libanesa_core.so` and exposes native init/call/shutdown.
- `AnesaTorrentService` is a foreground service (with notification channel and
  `dataSync`/`specialUse` notification) that owns the core while the app is in use;
  it is started when the torrent UI or a torrent stream is first used.
- `AnesaBridge` is registered as `_JSAPI` methods on the existing `AnimeView` WebView:
  - `anesaCall(callId, method, paramsJson)` → async result via
    `window.__ANESA_CALLBACK(callId, resultJson)`.
  - events via `window.__ANESA_EVENT(eventJson)`.
- `AnimeView` special-cases loopback stream URLs (`127.0.0.1` / `localhost`) so no
  origin/referer headers are attached for local torrent streams, and routes `.mkv`
  through progressive media source.
- `AndroidManifest.xml` adds network, foreground service, notification and wake-lock
  permissions as required for background streaming.

### 2.3 Desktop (Electron) integration

- `electron/src/libs/anesa.js` owns the sidecar lifecycle:
  - Spawns `anesa-sidecar` with `--config-dir`, `--data-dir`, `--download-dir` and
    `--port 0`; the bearer token is passed through `ANESA_SIDECAR_TOKEN`.
  - The sidecar binds `127.0.0.1:0` and prints
    `ANESA_READY {"port":...,"token":"..."}` on stdout.
  - RPC envelope is `{id, ok:true, value}` or `{id, ok:false, error}`, with a 120 s
    request timeout.
  - Subscribes to `/events` (SSE), reconnects with exponential backoff, and forwards
    `{event, payload}` to the renderer.
  - Emits `core://unavailable` when the sidecar exits unexpectedly; the process is
    stopped on `before-quit`.
  - Missing-binary error: `Torrent engine unavailable: anesa-sidecar binary not found.
    Build it with \`npm run build-sidecar\` or set ANESA_SIDECAR_PATH.`
- `preload.js` exposes:
  - `_JSAPI.anesaCall(method, params)` → Promise via
    `ipcRenderer.invoke('anesa-call', {method, params})`.
  - `_JSAPI.anesaOnEvent(cb)` → registers an `anesa-event` IPC listener and returns an
    unsubscribe function.
  - `_JSAPI.isElectron()` → `true` (`m.js` derives `_ISELECTRON` from it).
- `animetv.js` starts the sidecar on `app.whenReady`, forwards events to the window with
  `webContents.send('anesa-event', event)`, restarts it when an RPC arrives while it is
  not ready (using the stored event-forwarding callback), and stops it on quit.
- Packaging: a `build-sidecar` npm script builds the release binary in `anesa-core`;
  platform packaging copies it into resources (`asarUnpack`/extra resource). If the
  binary is absent the torrent UI degrades cleanly without affecting normal playback.

### 2.4 UI and playback

- New assets `assets/view/torrent.js` and `assets/view/torrent.css`, plus a Torrents
  header entry (`#home_torrents`) after `#home_settings`.
- `torrent.js` is an IIFE exposing `window.AnesaUI` with `init()`, `open()` and
  `onKey(c)`. It is loaded before `m.js`; top-level code only defines the IIFE and the
  `window.__ANESA_CALLBACK` / `window.__ANESA_EVENT` hooks - every `m.js` global (`$`,
  `_API`, `listOrder`, `special`, key constants) is used only from functions invoked
  after `m.js` has loaded. `home.init` calls `AnesaUI.init()`.
- Overlay DOM: `#anesa_ui` and a sibling `#anesa_player` inside `#animetv`, built
  programmatically in `init()` (content-safe helpers, `textContent`, or escaping).
  `#anesa_ui` sits around z-index 21000 and `#anesa_player` around 22000 so
  `#listorder` (49999), popups (29999) and the toast stay above.
- Header integration in `m.js`:
  - `home.header_items` becomes `[home_search, home_homepage, home_mylist,
    home_schedule, home_settings, home_torrents, home_logo]`.
  - `init_sidebar_mode` uses index 6 for sidebar/logo; the voice item becomes 7.
  - `header_item_click`: hsel 5 opens the torrent UI, hsel 6 is the sidebar.
  - `header_keycb` Enter: sel 4 settings, sel 5 torrent UI, sel 6 sidebar, sel 7 voice;
    `directsidebar` checks use 6.
  - `home.keycb` delegates to `AnesaUI.onKey(c)` after the `listOrder` / `_MAL` popups
    and before `home.onsearch` / `home.onsettings`; a `true` return stops handling.
- Input works with remote/TV keys, mouse and touch: Up/Down rows, Left/Right tabs at the
  root, Enter primary, Menu (or per-row buttons) secondary, Back unwinds the view stack.
  The active row is tracked and scrolled into view; row click triggers the primary
  action; action buttons stop propagation. While the overlay or player is open all keys
  are consumed (`KBACK` 27, `KENTER` 13, `KENTER_UP` 1013 ignored, `KMENU` 93,
  `KPLAY` 402, arrows 37-40).

#### 2.4.1 Overlay layout and navigation

- Structure: header (brand, engine status, tabs, close), pane, footer hints.
- Root tabs: Search, Active, Library, Settings. The root tab view is the bottom of a
  view stack; Files and Details views are pushed on top and popped by Back. Back on the
  root closes the overlay.
- No RPC runs during `init()`. Status is fetched lazily on first open. When the engine
  is unavailable or degraded the overlay shows a friendly message with a Retry action
  instead of auto-retrying in a loop.

#### 2.4.2 Search tab

- Root rows: query prompt, source menu (`all` / `nyaa` / `animetosho`), limit prompt
  (1..50), Run Search, and Add Magnet/URL/hash.
- Calls `discover_search {query, source, limit}`. Results show title plus metadata
  (source, size, seeders, leechers, downloads, published, category).
- Primary action streams: `add_torrent {id, media_id:0, episode:0, background:false}`
  → opens Files. Secondary actions: Background Download (`background:true`, toast and
  stay) and Details.
- Torrent source preference: `magnet || torrentUrl || infoHash`.

#### 2.4.3 Active tab

- Loads `torrent_active` and `torrent_library`. Polls every ~1.5-2 s only while the
  overlay is open, the root Active tab is visible and the document is visible; requests
  never overlap; unchanged data signatures skip re-rendering; the selected row is
  preserved by key.
- Rows show name, progress, speed, peers, size and ETA.
- Primary opens Files with
  `add_torrent {id: hash, media_id: lib.mediaId||0, episode: lib.episode||0,
  background:false}` (stream URLs only exist in `TorrentFile` results).
- Secondary: Rescan (`torrent_rescan`), Remove Background
  (`torrent_remove_background`), Delete (`torrent_delete`, with confirmation),
  Details (`torrent_info {hash}` + `torrent_protocol_status {hash}`).

#### 2.4.4 Library tab

- Loads `torrent_library` and `torrent_cached` (array of hashes); renders library rows
  and cached-only rows.
- Primary opens Files (library rows keep `mediaId`/`episode`; cached-only rows add the
  cached hash). Secondary: Rescan, Delete, Details, Remove Background (when
  `entry.background`), Add (cached-only).

#### 2.4.5 Files and Details

- Files view lists `TorrentFile[]` with name/type/size. Video detection uses MIME
  `video/` or a known extension. Primary plays a video; for non-video files primary
  opens Details with a "not playable" note. Secondary opens Details
  (`torrent_file_info {hash}`). Back returns to the parent tab.
- Details display `torrent_info`, `torrent_file_info` (path/name/size/progress/
  selections), and `torrent_protocol_status` (dht, lsd, pex, nat, forwarding,
  persisting, streaming). `FileInfo` has no path, so the path comes from the matching
  `TorrentFile` by `id`. Back pops the stack.

#### 2.4.6 Settings tab

- Loads `get_settings` and `status`. Rows: Download Folder (`set_download_dir {path}`),
  Available Space (`torrent_check_available_space` → number), Incoming Port Check
  (`torrent_check_incoming_connections {port}`, ~30 s with a warning), Disable DHT,
  Disable PeX, Streamed Download, Persist Torrents, Download Limit presets/custom,
  Connection Budget, Max Connections, Torrent Port, DHT Port, DoH URL (`set_doh
  {dns}`), and an NZB unsupported note.
- Values are validated in JS (ranges, ports, URLs). Each change auto-saves the full
  `ClientSettings` through `update_settings {settings: fullClientSettings}`; failures
  reload the settings and show the error. All other `get_settings` keys are preserved.
- Semantics: `torrentDht == true` disables DHT; `torrentPex == true` disables PeX;
  `torrentSpeed` is MB/s (<= 0 unlimited). Defaults: `torrentSpeed=40`,
  `torrentStreamedDownload=true`, `connectionBudget=500`, `maxConns=50`,
  `torrentPort=0`, `dhtPort=0`, `torrentPersist=false`, `nzbPort=119`,
  `nzbPoolSize=5`, `remoteAccess="off"`.

### 2.5 Playback

#### Android (native ExoPlayer)

- The player overlay is dedicated (`#anesa_player`), not the existing `pb` internals,
  and never depends on `pb.data`.
- Opens the loopback URL directly with `_JSAPI.videoSetUrl(url)`; ExoPlayer
  auto-plays. Loopback streams use `ProgressiveMediaSource` for non-HLS/DASH media or
  video extensions and HLS otherwise.
- Adds `body.playback_on_video` and `anesa_playing`, calls `_JSAPI.setLandscape(true)`,
  and hides `#anesa_ui`, `#animebg` and `#home` while keeping `#anesa_player`
  transparent with controls and the subtitle layer visible above the native
  SurfaceView.
- Progress polls `videoGetPosition()` (ms, ceil), `videoGetDuration()` (ms, floor),
  `videoIsPlaying()` and `videoBufferPercent()` (int percent, -1 when no URL). Controls
  call `videoPlay(bool)` and `videoSetPosition(ms)`.
- Closing calls `_JSAPI.videoSetUrl("")` (stops and clears the source), removes the
  classes, and calls `_JSAPI.setLandscape(false)`.

#### Electron (video.js iframe)

- Creates `/__view/ui/player.html?<raw loopback URL>` inside the player overlay.
  `nodeIntegrationInSubFrames: true` makes the preload `_JSAPI` available in the frame;
  `player.html` falls back to `video/mp4` for non-m3u8 loopback URLs.
- The parent listens for `message`, filters `e.source === iframe.contentWindow` while
  the player is active, and exchanges JSON strings `{vcmd, val}`.
- Commands: `play`, `pause`, `seek`, `seconds`, `speed`, `scale`, `quality`,
  `audiolang`.
- Events: `initializing(1)`, `ready`/`timing`, `time`/`timing`, `play(1)`, `pause(0)`,
  `seek`/`timing`, `complete(0)`, `resolution`, `langavail`. Timing is seconds
  `{position, duration, buffer}`; buffer is `bufferedEnd` seconds and is converted to a
  percentage via duration.
- Commands are queued until `ready`/`initializing`; `quality` and `audiolang` are
  re-sent on those events. The stub preload video methods are ignored. The iframe is
  `pointer-events:none` in the overlay CSS.

#### Player controls and subtitles

- Overlay controls: title, progress/seek bar, play/pause, ±10 s, ±15 s, subtitle track
  menu / Off, Back. Ended state offers replay. Keys: Back closes, Enter/`KPLAY`
  toggles, Left/Right ±10 s, Up/Down ±15 s, Menu opens subtitles; Enter-up 1013 is
  consumed and ignored.
- Subtitle events: `{event:"torrent://subtitle", payload:{hash, id, subtitle:{text,
  time, duration}, trackNumber}}` (milliseconds). `torrent_tracks {hash, id}` returns
  `SubtitleTrack[]`; `torrent_subtitles {hash, id}` returns null and starts streaming
  cached plus live cues. Cues are buffered per `(hash, id)` and filtered by the active
  hash/id/track. The default track prefers `default:true`, else the first; Off is
  allowed.
- ASS/SSA sanitizing: detect `\an1..9` alignment (top/middle/bottom), strip `{...}`
  override blocks, convert `\N`/`\n` to line breaks and `\h` to spaces, escape HTML,
  handle `\r`. A cue is shown when
  `pos >= time && pos < time + (duration > 0 ? duration : fallback)` where fallback is
  the next cue delta or 3000 ms.

### 2.6 Bridge and RPC design

- Electron is detected via `_ISELECTRON` / `_JSAPI.isElectron`
  (`m.js` sets `_ISELECTRON = ('isElectron' in _JSAPI)`).
- Android: `_JSAPI.anesaCall(callId, method, paramsJson)` returns void and invokes
  `window.__ANESA_CALLBACK(callId, envelopeJson)` (both JS string values).
  `AnesaBridge.call` runs the core/service on a background executor and posts callbacks
  on the main thread; it auto-starts `AnesaTorrentService` and `AnesaCore`. The JS
  client generates call IDs, keeps a pending map, times out after 130 s, parses the
  envelope, and rejects with the envelope error. Events arrive through
  `window.__ANESA_EVENT(eventJson)`.
- Electron: `_JSAPI.anesaCall(method, params)` returns a Promise; `anesaOnEvent(cb)`
  registers events and returns an unsubscribe function.
- Error messages are normalized by stripping
  `Error invoking remote method 'anesa-call': ` and a leading `Error: `.

### 2.7 Core data contract

- `status` → `{version, engine, streamPort, downloadDir}`; `engine:false` means the
  degraded `StubTorrentBackend` (empty lists; `add_torrent` and NZB return "Torrent
  engine unavailable...").
- `get_settings` → full `AppSettings` (`playerPath`, `torrentPath`, `hideToTray`,
  `angle`, `doh`, `zoom`, `torrentSettings`); `update_settings` sets `torrentSettings`;
  `set_doh {dns}`, `set_download_dir {path}` update the rest.
- `add_torrent {id, media_id?, episode?, background?}` → `TorrentFile[]`; `id` accepts
  a magnet, `.torrent` URL, bare 40/64-hex hash, or byte array. Loopback/private
  HTTP URLs and malformed magnets are rejected. Library entries are upserted with
  `mediaId`/`episode`/`background`.
- Single-hash: `torrent_info`, `torrent_file_info`, `torrent_peer_info`,
  `torrent_trackers`, `torrent_protocol_status` (all `{hash}`).
- Hash lists: `torrent_rescan`, `torrent_delete`, `torrent_remove_background`,
  `torrent_update_peer_counts` (all `{hashes:[...]}`).
- Lists: `torrent_active` → `TorrentInfo[]`; `torrent_library` → `LibraryEntry[]`
  (date desc); `torrent_cached` → hash array.
- Per-file: `torrent_tracks`, `torrent_chapters`, `torrent_attachments`,
  `torrent_subtitles` (`{hash, id}`).
- Utilities: `torrent_check_available_space {path?}` → number;
  `torrent_check_incoming_connections {port}` → bool;
  `torrent_download_progress {percent}` emits an event;
  `torrent_create_http_webseed {hash, url, authorization?, file_index?, rate_limit?}`;
  `torrent_create_nzb {hash, url}` always errors with "NZB support is not implemented
  in the anesa-core backend yet".
- `discover_search {query, source, limit}` → `DiscoveryResult[]` with camelCase
  `source, title, link, magnet?, torrentUrl?, infoHash?, size, sizeBytes?, seeders?,
  leechers?, downloads?, category?, published?`. `source` is `all` | `nyaa` |
  `animetosho`, `limit` clamps to 1..50, the query is trimmed (max 200, empty errors),
  and `all` sorts by seeders.
- Main shapes:
  - `TorrentFile {name, hash, type, size, path, url, lan, id}` (`type` is a MIME type).
  - `TorrentInfo {name, progress, size:{total,downloaded,uploaded},
    speed:{down,up}, time:{remaining,elapsed}, peers:{seeders,leechers,wires},
    pieces:{total,size}, hash}` (`remaining` in ms, progress 0..1).
  - `LibraryEntry {mediaId, episode, files, hash, progress, date, size, name,
    background?}` (camelCase, date in epoch ms; background omitted when false).
  - `FileInfo {name, size, progress, selections}`.
  - `SubtitleTrack {number, language, type, _compressed, default, forced, name?,
    header?}`.
  - `ProtocolStatus {dht, lsd, pex, nat, forwarding, persisting, streaming}`.
- Stream URLs are
  `http://127.0.0.1:{port}/stream/{token}/{hash}/{id}/{encodedFileName}` (or the LAN
  IP in `lan`).

## 3. Implementation phases

1. **Plan + crate skeleton** _(done)_ — this document; `anesa-core` Cargo manifest,
   copied modules with Tauri spawns removed; `cargo check`/`cargo test` on host.
2. **Core facade** _(done)_ — settings/net/torrent lifecycle, JSON dispatch with
   validation and error normalization, event broadcast, subtitle streaming, discovery
   search.
3. **Desktop sidecar** _(done)_ — loopback token-protected JSON-RPC + SSE, CLI args,
   graceful shutdown, host tests.
4. **Android native** _(done, NDK build unverified)_ — JNI init/call/shutdown/event
   bridge, Gradle `cargo ndk` task, `jniLibs` wiring, 16 KB page alignment flags, ABIs
   (`arm64-v8a`, `armeabi-v7a`, `x86_64`).
5. **Android Java** _(done, APK build unverified)_ — `AnesaCore`,
   `AnesaTorrentService` foreground service, `AnesaBridge` registered in `AnimeView`,
   manifest permissions, loopback stream header exemption, playback wiring.
6. **Electron** _(done, runtime unverified)_ — sidecar manager, preload/IPC API,
   packaging config updates.
7. **UI** _(done, runtime unverified)_ — `assets/view/torrent.js` and
   `assets/view/torrent.css` (overlay, Search/Active/Library/Settings/Files/Details,
   remote/TV+mouse+touch navigation, dedicated Android/Electron player overlay,
   ASS/SSA subtitle rendering), `main.html` / `m.js` header and key wiring.
8. **Hardening, tests, CI** _(done, CI/device run pending)_ — Rust unit tests for
   security/settings/parsers, sidecar integration tests, JNI compile check,
   Android/Electron concurrency and restart fixes, `electron/build-sidecar.js`,
   `package.json` ignore/`asar.unpackDir`, `.github/workflows/nightly-build.yml`
   updates, root `NOTICE` file.

## 4. Acceptance criteria

- `cargo test` passes in `anesa-core` on the host and `cargo check --features sidecar`
  builds the sidecar.
- `anesa-core --features jni` compiles for Android ABIs (verified with NDK or CI).
- Android debug APK builds with `libanesa_core.so` packaged and an `AnesaTorrentService`
  registered; running a search → add torrent → select video opens a loopback
  `http://127.0.0.1:<port>/stream/...` URL in ExoPlayer with seeking (HTTP Range),
  embedded subtitles render over the native surface, and the dedicated player overlay
  handles play/pause/seek.
- Desktop Electron starts the sidecar, performs the same flow, and plays the stream in
  the dedicated torrent player overlay (video.js iframe); sidecar exits when Electron
  quits.
- The torrent UI is fully navigable with remote/TV keys, mouse and touch, with menu
  actions for secondary operations and Back unwinding Files/Details/player before
  closing.
- DoH, settings persistence, download directory, speed limits, webseed registration,
  library persistence and subtitle event delivery behave as in Anesa.
- No regression to non-torrent AnimeTV sources; sidecar/core failures degrade cleanly.
- Combined distribution carries BUSL-1.1 licensing for `anesa-core` plus the existing
  Apache-2.0 AnimeTV notices.

## 5. Risks and mitigations

| Risk | Mitigation |
| --- | --- |
| Android cross-compile of `librqbit`/rustls/ring/tokio | `cargo ndk` with NDK r27+, explicit Android target deps; CI job compiles small Rust for all ABIs early. |
| 16 KB page size requirement (Android 15+) | Link with `-Wl,-z,max-page-size=16384`; verify with `llvm-readelf`/APK analyzer in CI. |
| APK size increase from Rust engine | Release profile LTO/codegen-units=1/strip; limit to `arm64-v8a` release default with optional universal build. |
| Background execution limits (Android 8+) | Foreground service with persistent notification while streaming/downloading; service stops when idle. |
| Localhost cleartext / ExoPlayer headers | Manifest already allows cleartext; `AnimeView` skips Origin/Referer for loopback hosts; CORS `*` on stream server. |
| WebView JS bridge blocking | All core calls are async via callback ids; no blocking calls on the WebView thread. |
| Sidecar port/token exposure | Bind `127.0.0.1:0`, random 32-byte token required on every RPC/SSE request, strict CORS/no browser exposure. |
| Toolchain not available locally | Rust host verification locally; Android/Electron build and packaging via updated CI workflows. |
| License compatibility | BUSL-1.1 is accepted for combined distribution; `anesa-core/Cargo.toml` and `LICENSE` state BUSL-1.1; root NOTICE documents mixed licensing. |

## 6. License

`anesa-core` is a derivative of Anesa and is licensed under BUSL-1.1. AnimeTV remains
Apache-2.0 for its original code. The combined binary/distribution is shipped under
BUSL-1.1 with the original Apache-2.0 notices preserved. This was explicitly accepted
for the project; redistribution terms of BUSL-1.1 apply to the combined work.

## 7. Implementation status

Done:

- `anesa-core`: Tauri-free crate, `Core` facade with JSON dispatch (including
  effective `downloadDir` in `status`), event broadcast, subtitle streaming,
  discovery search (with manual validated redirect following), sidecar binary and
  JNI bridge (`tokio::sync::Mutex` for event polling).
- Android shell: `AnesaCore` (safe native library load error handling, lock-free
  `nativeCall`), `AnesaTorrentService`, `AnesaBridge` (bounded daemon thread pool
  to avoid head-of-line blocking), `AnimeView` integration, manifest/ProGuard/Gradle
  wiring.
- Electron shell: sidecar manager (`anesa.js` cooldown-aware auto-restart on RPC,
  SSE buffer reset on reconnect), `anesa-call` IPC, preload `anesaCall` /
  `anesaOnEvent`, event forwarding and shutdown, `electron/build-sidecar.js`,
  `package.json` (`build-sidecar`, `--ignore=^/anesa-core`,
  `--asar.unpackDir=electron/bin`), `.gitignore`.
- UI: `app/src/main/assets/view/torrent.js` and `torrent.css`, `#home_torrents`
  header item and key/init hooks in `main.html` and `m.js`.
- Licensing & CI: root `NOTICE` documenting BUSL-1.1 + Apache-2.0 combined
  distribution; `.github/workflows/nightly-build.yml` updated for `main`/`master`,
  Rust verification job, desktop sidecar build, and Android `cargo-ndk` setup.

Remaining / follow-up:

- Split desktop CI packaging by architecture so `arm64` builds compile a matching
  `anesa-sidecar` binary instead of bundling the host-arch binary.
- Run full Android APK build/device smoke test and Electron GUI runtime smoke test
  (Play/Seek/Subtitles/Back/Menu/Retry/degraded mode).

Verification:

- Earlier host baseline (prior commit): `cargo test --lib` (55 passed, 3 ignored),
  `cargo test --features sidecar`, `cargo check --features jni --lib`.
- Current container audit: `rustc`, `cargo`, `node`, `npm`, `java`, `python3`, and
  Android SDK/NDK are not installed locally, so the new edits could not be
  re-compiled or runtime-tested here. Static review of all changed Rust, Java,
  JS, HTML, CSS, JSON, and workflow files completed; re-run `verify_anesa_core`
  and build jobs in CI.
