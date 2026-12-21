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
  Electron renderer), playback through the existing players (ExoPlayer on Android,
  HTML5/video.js on Electron).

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

- `electron/src/libs/anesa.js` spawns `anesa-sidecar` as a child process with a
  random bearer token, reads the ready line with the loopback port, and proxies IPC
  calls (`anesa-call`) and events to the renderer.
- `preload.js` exposes `_JSAPI.anesaCall(method, params)` (returns a Promise) and
  forwards sidecar events to `window.__ANESA_EVENT`. Playback uses the existing
  `player.html` video.js iframe with the loopback stream URL.
- Packaging scripts include the compiled sidecar binary per platform; if the binary is
  absent, the UI shows a clear "torrent engine unavailable" message without breaking
  existing playback.

### 2.4 UI and playback

- New asset `assets/view/torrent.js` and CSS, plus a Torrents entry in the settings
  menu / home navigation. UI features:
  - Search tab: query Nyaa / AnimeTosho, show title, size, seeders, leechers; add to
    engine.
  - Active tab: progress, speed, peers, files; choose a file to stream/play.
  - Library tab: persisted torrents, background-download toggle, delete/remove.
  - Settings: download directory, speed limit, DHT/PeX/port/DoH; applied through core.
- Playback URL is the same loopback range URL returned by `add_torrent` files. Android
  uses the existing `pb.open(url, tip, ...)` → `_JSAPI.videoSetUrl` path (ExoPlayer);
  Electron uses the existing iframe/video.js path. Subtitle events are forwarded into
  `pb` when present so embedded subtitles can be rendered by the player layer.

## 3. Implementation phases

1. **Plan + crate skeleton** — this document; `anesa-core` Cargo manifest, copied
   modules with Tauri spawns removed; `cargo check`/`cargo test` on host.
2. **Core facade** — settings/net/torrent lifecycle, JSON dispatch with validation and
   error normalization, event broadcast, subtitle streaming, discovery search.
3. **Desktop sidecar** — loopback token-protected JSON-RPC + SSE, CLI args, graceful
   shutdown, host tests.
4. **Android native** — JNI init/call/shutdown/event bridge, Gradle `cargo ndk` task,
   `jniLibs` wiring, 16 KB page alignment flags, ABIs (`arm64-v8a`, `armeabi-v7a`,
   `x86_64`).
5. **Android Java** — `AnesaCore`, `AnesaTorrentService` foreground service,
   `AnesaBridge` registered in `AnimeView`, manifest permissions, loopback stream
   header exemption, playback wiring.
6. **Electron** — sidecar manager, preload/IPC API, packaging config updates.
7. **UI** — torrent search/active/library/settings panel, styling, wiring to existing
   `pb.open` playback, error/loading states.
8. **Hardening, tests, CI** — Rust unit tests for security/settings/parsers, sidecar
   integration tests, mock/JNI compile check where possible, Android/Electron CI
   workflow updates, license/NOTICE updates.

## 4. Acceptance criteria

- `cargo test` passes in `anesa-core` on the host and `cargo check --features sidecar`
  builds the sidecar.
- `anesa-core --features jni` compiles for Android ABIs (verified with NDK or CI).
- Android debug APK builds with `libanesa_core.so` packaged and an `AnesaTorrentService`
  registered; running a search → add torrent → select video opens a loopback
  `http://127.0.0.1:<port>/stream/...` URL in ExoPlayer with seeking (HTTP Range).
- Desktop Electron starts the sidecar, performs the same flow, and plays the stream in
  the existing player; sidecar exits when Electron quits.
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
