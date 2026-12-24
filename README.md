# AnimeTV 

AnimeTV is an anime streaming app for Android TV, Google TV, Fire TV, Android
phones and desktops (Windows, Linux, macOS). The renderer is the bundled TV-style
UI (`m.js`) with an integrated torrent overlay, and the torrent engine is the
shared Rust `anesa-core` backend (derived from
[Anesa](https://github.com/Apfelchorle/anesa)), running in-process through JNI on
Android and as a loopback sidecar on Electron.

The legacy provider-scraping stack — provider catalog UI, injected provider pages,
remote script loaders and provider/updater metadata — has been removed. The UI is
served from bundled assets, talks to the local torrent backend, and reaches a small
exact-host allowlist of metadata/image APIs (AniList, AniSkip, ani.zip,
MyAnimeList) through the core's same-origin `/__proxy/` route. Provider hosts
remain stubbed; there is no provider website scraping in the app.

## Features

- TV-style Home / Search / MyList / detail / player UI with AniList and
  MyAnimeList metadata, AniSkip intro/outro ranges and ani.zip artwork resolved
  through the core proxy.
- Episode playback resolves a matching release, selects the episode file and
  streams it while downloading; a release picker overrides the automatic choice.
- Profile pictures, wallpapers and an optional AniList account avatar, fetched
  from the project repository through the metadata proxy.
- Search public torrent indexes from the UI: Nyaa RSS and AnimeTosho.
- Add magnet links, `.torrent` URLs or bare infohashes; browse files and stream
  videos directly over a local HTTP Range endpoint while downloading.
- Active downloads, local library, cached torrent list, rescan, background removal
  and delete operations.
- Media metadata extraction (tracks, chapters, attachments) and embedded subtitle
  extraction with sanitized ASS/SSA rendering.
- Dedicated player overlay: native ExoPlayer on Android with NextLib's bundled
  FFmpeg software decoders (HEVC/10-bit, VP8/VP9, AV1 via dav1d; AC3/EAC3/DTS/TrueHD
  and other audio) and automatic runtime fallback from MediaCodec to FFmpeg when a
  device decoder fails; bundled video.js iframe on Electron.
- Settings for download directory, speed limit, connection limits, ports, persisted
  torrents, streamed downloads, PeX compatibility flag, DoH resolver URL and an
  explicit incoming-connection reachability probe.
- Remote/TV-key, keyboard, mouse and touch navigation.
- No ads, analytics, telemetry or account collection.

## Architecture

```
                  ┌────────────────────────────────────────────┐
                  │              anesa-core (Rust)             │
                  │ torrent engine · stream server · discovery │
                  │ DoH/net · egress filter · settings/events │
                  └───────────┬────────────────────┬───────────┘
                              │                    │
                  JNI (cdylib)│                    │ sidecar (JSON-RPC + SSE)
                              │                    │
                  ┌───────────▼─────────┐  ┌───────▼────────────────┐
                  │ Android native shell│  │ Electron main shell    │
                  │ WebView + ExoPlayer │  │ BrowserWindow + preload│
                  └───────────┬─────────┘  └───────┬────────────────┘
                              │                    │
                  ┌───────────▼────────────────────▼────────────────┐
                  │      Bundled local UI (/__view/main.html)       │
                  │  TV home / search / mylist / detail / player    │
                  │  + integrated torrent search/active/library     │
                  └─────────────────────────────────────────────────┘
```

- `anesa-core/` — Rust library and `anesa-sidecar` binary. Built with `librqbit`,
  `tokio`, `axum`, `reqwest` (rustls) and DoH-aware DNS resolution.
- `app/` — Android shell (minSdk 23, compileSdk 36, targetSdk 34): locked-down
  WebView for the bundled UI, JNI bridge to `libanesa_core.so`, foreground service,
  native ExoPlayer with NextLib FFmpeg software decoders (GPL-3.0).
- `electron/` — Electron main process, protocol interceptor, minimal preload, sidecar
  manager and packaging configuration.
- `vendor/` — dev-only compatibility shims used by the packaging toolchain for
  `plist` and `image-size`; excluded from packaged builds.
- `documentation/` — architecture and backend implementation notes.
- `tools/` — design and historical image assets only.

## Security posture

This is the current defense-in-depth implementation; as with any client, it should
not be treated as an absolute guarantee.

- **Local-only UI:** Android and Electron serve bundled assets at a locked virtual
  origin (`https://1.1.1.1/__view/`), reject all other requests, restrict navigation
  to the bundled main and login documents (`/__view/main.html`, and
  `/__view/login/login.html` with only `#appstart` or `#pp=<n>`), and enforce strict
  same-origin CSPs with local fonts. Remote scripts, remote styles, remote frames
  and provider pages are not loaded.
- **Metadata proxy:** `/__proxy/` is same-origin and backed by the core's
  `proxy_fetch` RPC. It accepts https only, exact allowlisted hosts (AniList,
  AniSkip, ani.zip, MyAnimeList, their cover-image CDNs and the project's
  `raw.githubusercontent.com` asset host, never the app or a provider host),
  forwards only Accept/Content-Type/Authorization/MAL client headers, caps
  request and response bodies, and revalidates every redirect hop against both
  the host allowlist and the public-IP resolver.
- **Android lockdown:** WebView file/content access, DOM storage, database,
  geolocation, popup windows and mixed content are disabled; form data is not saved.
  UI state is kept through the constrained `_JSAPI` bridge instead of DOM storage.
  Assets are read from the APK only. ExoPlayer receives only `http://127.0.0.1` video
  URLs matching the active backend stream port and stream path shape, through a
  data source that refuses redirects and filters headers. Loopback cleartext is
  permitted in `network_security_config.xml` on API 24+ (manifest fallback for API
  23, the current minimum).
- **Electron lockdown:** sandboxed renderer with context isolation, no Node
  integration in the page, main-frame-only preload exposing a constrained `_JSAPI`
  surface (bounded storage, profiles, display settings, playback stubs and the
  torrent RPC bridge), IPC sender/frame/exact-URL validation and an RPC method
  allowlist. Permission and device-permission requests are denied, downloads
  blocked, popups and webview attachment denied, and spellcheck disabled. The HTTPS
  interception handler serves `/__view/*`, the metadata `/__proxy/` route and a
  same-origin `/__torrentstream/` proxy for validated loopback stream URLs,
  stripping cookies and other sensitive response headers and never following
  upstream redirects.
- **Sidecar hardening:** the desktop sidecar binds `127.0.0.1:0`, requires a random
  32-byte bearer token on every RPC/SSE request (constant-time comparison), limits
  bodies and SSE buffers to 1 MiB, validates binary path/ownership/executable
  permissions before spawn, closes inherited non-stdio descriptors at startup on
  Unix, exits when its parent Electron pipe closes, and keeps config/data
  directories at `0700`.
- **Torrent egress:** the librqbit session uses a loopback SOCKS5 CONNECT proxy that
  resolves through the core's DoH-aware public resolver, then connects only to
  globally routable IPs. DHT and local service discovery are disabled, UDP and other
  non-HTTP(S) trackers are stripped from magnets and `.torrent` files, a local P2P
  blocklist rejects non-public peer ranges, and remote `.torrent`/discovery fetches
  revalidate every redirect hop. The default torrent listen port (`0`) binds
  loopback only (`127.0.0.1:0`); setting an explicit port (`1–65535`) binds IPv4
  all-interfaces (`0.0.0.0:<port>`) for router-forwarded inbound peers, with
  automatic UPnP forwarding off. Explicit incoming-connection probes use temporary
  NAT mappings and a DHT probe node by user action only.
- **Stream server:** bound to `127.0.0.1` on an ephemeral port, guarded by a random
  per-session token, serves only known torrent files/chunks by infohash and file id,
  supports HTTP Range, caps concurrent streams and sanitizes MIME/filename headers.
  It has no wildcard CORS layer.

## Building

### Desktop (Electron)

Requirements: Node.js 22+, npm and a Rust stable toolchain.

```bash
npm ci
npm run build-sidecar      # builds anesa-core release sidecar into electron/bin/
npm start                  # run the app from source
```

Platform packages (Linux example; see `package.json` for Windows/macOS):

```bash
npm run pack-linux         # unpacked Linux x64 app
npm run build-linux        # deb installers
```

The `pack-*` scripts do not build the sidecar themselves; run
`npm run build-sidecar` first. They exclude Rust/build tooling directories plus
`vendor/` from the packaged app.

### Android

Requirements: JDK 17, Android SDK 36 (platform `android-36`, build-tools 35+),
Android NDK `27.2.12479018`, Rust stable with `cargo-ndk` and Android targets.
NextLib `1.11.1-0.19.0` requires compileSdk 36 and minSdk 23 (the APK therefore
supports Android 6.0 / API 23 and newer). Gradle invokes `cargo ndk` to build
`libanesa_core.so` for the configured ABIs (debug: `arm64-v8a,armeabi-v7a,x86_64`;
release default: `arm64-v8a`, override with `-PanesaAbis=...`).

```bash
./gradlew assembleDebug
```

Release builds require a real keystore through `RELEASE_STORE_FILE`,
`RELEASE_STORE_PASSWORD`, `RELEASE_KEY_ALIAS` and `RELEASE_KEY_PASSWORD`. Release
builds never fall back to the debug key.

### Verification

```bash
cd anesa-core
cargo test --lib
cargo test --features sidecar
cargo check --features jni --lib
```

CI workflows run the Rust checks, desktop packaging and Android release build; see
`.github/workflows/`.

## Repository layout

- `anesa-core/` — shared Rust torrent backend, sidecar and JNI bridge.
- `app/` — Android application module and bundled UI assets (`app/src/main/assets/view/`).
- `electron/` — Electron shell, interceptor, preload and installer configs.
- `documentation/` — backend architecture/hardening notes.
- `tools/` — design/image assets only (no runtime scripts).
- `vendor/` — local dev-only dependency compatibility shims.

## License

- Original AnimeTV code is licensed under **Apache-2.0** — see [LICENSE](LICENSE).
- `anesa-core`, derived from Anesa, is licensed under **BUSL-1.1** — see
  [anesa-core/LICENSE](anesa-core/LICENSE).
- The Android APK bundles NextLib (`io.github.anilbeesetti:nextlib-media3ext`
  `1.11.1-0.19.0`, <https://github.com/anilbeesetti/nextlib>) and its FFmpeg-based
  software decoder libraries under **GPL-3.0** — see [licenses/GPL-3.0.txt](licenses/GPL-3.0.txt).
  As a combined work, the Android APK is distributed under GPL-3.0, with the
  original Apache-2.0 and BUSL-1.1 notices preserved; the GPL text and third-party
  license assets are also bundled inside the APK.
- Desktop builds bundling `anesa-core` are distributed under BUSL-1.1 with the
  original Apache-2.0 notices preserved — see [NOTICE](NOTICE).

## Credits

AnimeTV was created by Ahmad Amarullah ([amarullz.com](https://amarullz.com/)).
The shared torrent backend is derived from Anesa by
[Apfelchorle](https://github.com/Apfelchorle/anesa). Android software decoding uses
[NextLib](https://github.com/anilbeesetti/nextlib) by Anil Beesetti together with
[FFmpeg](https://ffmpeg.org/), dav1d and libass.

## Disclaimer

AnimeTV does not host, upload or distribute any media files. It is a torrent client
with a local streaming UI: search results come from public torrent indexes (Nyaa,
AnimeTosho), metadata comes from AniList/MyAnimeList/AniSkip/ani.zip, and media data
comes directly from peers in the BitTorrent network.
AnimeTV is not affiliated with any index or rights holder. Users are responsible for
ensuring their use complies with applicable laws and copyright requirements.
