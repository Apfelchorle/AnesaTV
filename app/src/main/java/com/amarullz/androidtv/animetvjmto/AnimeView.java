package com.amarullz.androidtv.animetvjmto;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.graphics.Color;
import android.media.AudioManager;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.Looper;
import android.provider.DocumentsContract;
import android.provider.Settings;
import android.text.InputFilter;
import android.util.Base64;
import android.util.Log;
import android.view.SurfaceView;
import android.view.View;
import android.view.Window;
import android.view.WindowManager;
import android.view.inputmethod.InputMethodManager;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.Toast;

import androidx.media3.common.C;
import androidx.media3.common.Format;
import androidx.media3.common.MediaItem;
import androidx.media3.common.MimeTypes;
import androidx.media3.common.PlaybackException;
import androidx.media3.common.Player;
import androidx.media3.common.TrackSelectionOverride;
import androidx.media3.common.Tracks;
import androidx.media3.common.VideoSize;
import androidx.media3.common.util.UnstableApi;
import androidx.media3.exoplayer.ExoPlaybackException;
import androidx.media3.exoplayer.ExoPlayer;
import androidx.media3.exoplayer.mediacodec.MediaCodecRenderer;
import androidx.media3.exoplayer.source.MediaSource;
import androidx.media3.exoplayer.source.ProgressiveMediaSource;
import androidx.media3.exoplayer.trackselection.DefaultTrackSelector;

import io.github.anilbeesetti.nextlib.media3ext.ffdecoder.DecoderManager;
import io.github.anilbeesetti.nextlib.media3ext.ffdecoder.DecoderMode;
import io.github.anilbeesetti.nextlib.media3ext.ffdecoder.NextRenderersFactory;

import org.json.JSONObject;

import java.io.ByteArrayInputStream;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.net.URL;
import java.security.MessageDigest;
import java.util.HashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.Callable;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.regex.Pattern;

/**
 * Android shell for the TV-style UI.
 *
 * Hosts the bundled `/__view/` UI inside a locked-down WebView. Requests are
 * answered locally from the APK, through the metadata proxy backed by the Rust
 * core, or rejected; the Rust torrent backend is exposed through
 * {@link AnesaBridge}, with loopback stream playback handled natively by
 * ExoPlayer.
 */
@UnstableApi
public class AnimeView extends WebViewClient {
  private static final String TAG = "ATVLOG-VIEW";
  private static final String ASSET_PREFIX = "/__view/";
  private static final String ASSET_ROOT = "view/";
  private static final String PROXY_PREFIX = "/__proxy/";
  private static final int MAX_PROXY_TARGET = 8192;
  private static final int MAX_PROXY_REQUEST_BODY = 1024 * 1024;
  private static final long UI_QUERY_TIMEOUT_MS = 2000;
  private static final int REQUEST_PICK_DOWNLOAD_DIR = 41205;
  private static final String EXTRA_INITIAL_URI = "android.provider.extra.INITIAL_URI";

  private static final String MAIN_CSP =
      "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; "
          + "img-src 'self' data: blob:; font-src 'self'; media-src 'self' blob:; "
          + "connect-src 'self'; frame-src 'self'; worker-src 'self' blob:; "
          + "object-src 'none'; base-uri 'none'; form-action 'none'";
  private static final String LOGIN_CSP =
      "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; "
          + "img-src 'self' data:; font-src 'self'; media-src 'self'; connect-src 'self'; "
          + "object-src 'none'; base-uri 'none'; form-action 'none'";
  /* The bundled player document uses inline script for its video.js glue. */
  private static final String PLAYER_CSP =
      "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; "
          + "img-src 'self' data: blob:; font-src 'self'; media-src 'self' blob:; "
          + "connect-src 'self'; worker-src 'self' blob:; object-src 'none'; base-uri 'none'; "
          + "form-action 'none'";
  private static final String STRICT_HTML_CSP =
      "default-src 'none'; frame-ancestors 'self'";

  private static final Pattern STREAM_PATH = Pattern.compile(
      "^/(?:stream/[A-Za-z0-9_-]+/[A-Za-z0-9]+/[0-9]+/[^/]+"
          + "|attachment/[A-Za-z0-9_-]+/[A-Za-z0-9]+/[0-9]+/[0-9]+/[^/]+)$");

  private static final Map<String, String> MIME_TYPES = new HashMap<>();
  static {
    MIME_TYPES.put(".html", "text/html");
    MIME_TYPES.put(".js", "text/javascript");
    MIME_TYPES.put(".css", "text/css");
    MIME_TYPES.put(".json", "application/json");
    MIME_TYPES.put(".svg", "image/svg+xml");
    MIME_TYPES.put(".png", "image/png");
    MIME_TYPES.put(".jpg", "image/jpeg");
    MIME_TYPES.put(".jpeg", "image/jpeg");
    MIME_TYPES.put(".gif", "image/gif");
    MIME_TYPES.put(".webp", "image/webp");
    MIME_TYPES.put(".ico", "image/x-icon");
    MIME_TYPES.put(".ttf", "font/ttf");
    MIME_TYPES.put(".woff", "font/woff");
    MIME_TYPES.put(".woff2", "font/woff2");
  }

  private final Activity activity;
  public final WebView webView;
  private final ImageView splash;
  private final FrameLayout videoLayout;
  private final SurfaceView videoView;
  private final DecoderManager decoderManager;
  private final DefaultTrackSelector videoTrackSelector;
  private ExoPlayer videoPlayer;
  public boolean webViewReady = false;

  private String currentVideoUrl = "";
  private long savedPositionMs = 0;
  private boolean savedWasPlaying = false;
  private volatile String preferredAudioLang = "";
  private boolean videoFfmpegFallback = false;
  private boolean audioFfmpegFallback = false;
  private boolean playbackErrorReported = false;
  private String lastAvailableAudioLangs = "";
  private volatile boolean imeVisible = false;
  private int pendingFolderCallback = 0;

  private final SharedPreferences viewPrefs;
  private volatile int profileSel = -1;
  private volatile String profilePrefix = "";
  private volatile int sysBrightness = 127;

  @SuppressLint("SetJavaScriptEnabled")
  public AnimeView(Activity mainActivity) {
    activity = mainActivity;

    splash = activity.findViewById(R.id.splash);
    videoLayout = activity.findViewById(R.id.video_layout);
    webView = activity.findViewById(R.id.webview);

    viewPrefs = activity.getSharedPreferences("animetv_view", Context.MODE_PRIVATE);
    profileSel = viewPrefs.getInt("profile_sel", -1);
    String savedPrefix = viewPrefs.getString("profile_prefix", "");
    profilePrefix = savedPrefix == null ? "" : savedPrefix;
    try {
      sysBrightness = Settings.System.getInt(
          activity.getContentResolver(), Settings.System.SCREEN_BRIGHTNESS);
    } catch (Throwable ignored) {
      sysBrightness = 127;
    }

    configureWebView(webView);
    webView.addJavascriptInterface(new JSViewApi(), "_JSAPI");
    AnesaBridge.init(activity, webView);
    webView.setWebViewClient(this);

    videoView = new SurfaceView(activity);
    videoView.setLayoutParams(new FrameLayout.LayoutParams(
        FrameLayout.LayoutParams.MATCH_PARENT,
        FrameLayout.LayoutParams.MATCH_PARENT));
    videoLayout.addView(videoView);

    decoderManager = new DecoderManager();
    videoTrackSelector = new DefaultTrackSelector(activity);
    NextRenderersFactory renderersFactory = new NextRenderersFactory(activity);
    renderersFactory.setDecoderManager(decoderManager);
    videoPlayer = new ExoPlayer.Builder(activity)
        .setTrackSelector(videoTrackSelector)
        .setRenderersFactory(renderersFactory)
        .build();
    videoPlayer.setVideoSurfaceView(videoView);
    try {
      decoderManager.attach(videoPlayer);
    } catch (Throwable t) {
      Log.w(TAG, "Unable to attach software decoder manager");
    }
    videoPlayer.addListener(new Player.Listener() {
      @Override
      public void onIsPlayingChanged(boolean isPlaying) {
        if (videoView != null) {
          videoView.setKeepScreenOn(isPlaying);
        }
        notifyMediaState();
      }

      @Override
      public void onPlaybackStateChanged(int playbackState) {
        notifyMediaState();
      }

      @Override
      public void onTracksChanged(Tracks tracks) {
        updateAvailableAudioLanguages(tracks);
        applyAudioSelectionOnUi(tracks);
      }

      @Override
      public void onVideoSizeChanged(VideoSize videoSize) {
        // SurfaceView is match-parent; ExoPlayer preserves the video aspect ratio.
      }

      @Override
      public void onPlayerError(PlaybackException error) {
        Log.w(TAG, "Playback error: "
            + (error != null ? String.valueOf(error.getErrorCodeName()) : "unknown"));
        if (error != null && !currentVideoUrl.isEmpty()) {
          if (handleDecoderFallbackOnUi(error)) {
            notifyMediaState();
            return;
          }
          reportPlaybackErrorOnUi(error);
        }
        notifyMediaState();
      }
    });

    setFullscreen(0);
    webView.loadUrl("https://" + Conf.getDomain() + "/__view/login/login.html#appstart");
  }

  @SuppressLint("SetJavaScriptEnabled")
  private void configureWebView(WebView wv) {
    WebSettings webSettings = wv.getSettings();
    webSettings.setJavaScriptEnabled(true);
    webSettings.setJavaScriptCanOpenWindowsAutomatically(false);
    webSettings.setSupportMultipleWindows(false);
    webSettings.setAllowFileAccess(false);
    webSettings.setAllowContentAccess(false);
    webSettings.setAllowFileAccessFromFileURLs(false);
    webSettings.setAllowUniversalAccessFromFileURLs(false);
    webSettings.setSaveFormData(false);
    webSettings.setDomStorageEnabled(false);
    webSettings.setDatabaseEnabled(false);
    webSettings.setGeolocationEnabled(false);
    webSettings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
    webSettings.setCacheMode(WebSettings.LOAD_NO_CACHE);
    webSettings.setSupportZoom(false);
    webSettings.setBuiltInZoomControls(false);
    webSettings.setDisplayZoomControls(false);
    webSettings.setUserAgentString(Conf.USER_AGENT);
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
      webSettings.setAlgorithmicDarkeningAllowed(false);
    }

    wv.setBackgroundColor(Color.TRANSPARENT);
    wv.setVerticalScrollBarEnabled(false);
    wv.setHorizontalScrollBarEnabled(false);
    wv.setLayerType(View.LAYER_TYPE_HARDWARE, null);
    wv.requestFocus();
  }

  public void setFullscreen(int orientation) {
    if (orientation == 0) {
      orientation = activity.getResources().getConfiguration().orientation;
    }
    Window window = activity.getWindow();
    if (orientation == Configuration.ORIENTATION_PORTRAIT) {
      window.clearFlags(WindowManager.LayoutParams.FLAG_FULLSCREEN);
      window.clearFlags(WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS);
      window.addFlags(WindowManager.LayoutParams.FLAG_FORCE_NOT_FULLSCREEN);
      window.getDecorView().setSystemUiVisibility(
          View.SYSTEM_UI_FLAG_LOW_PROFILE | View.SYSTEM_UI_FLAG_LAYOUT_STABLE);
    } else {
      window.clearFlags(WindowManager.LayoutParams.FLAG_FORCE_NOT_FULLSCREEN);
      window.addFlags(WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS);
      window.addFlags(WindowManager.LayoutParams.FLAG_FULLSCREEN);
      window.getDecorView().setSystemUiVisibility(
          View.SYSTEM_UI_FLAG_IMMERSIVE
              | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
              | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
              | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
              | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
              | View.SYSTEM_UI_FLAG_FULLSCREEN);
    }
  }

  public void reloadView() {
    webViewReady = false;
    webView.loadUrl("https://" + Conf.getDomain() + "/__view/main.html");
  }

  /** Let the UI handle Back (modal / player / view stack); finish when at root. */
  public void handleBack() {
    activity.runOnUiThread(() -> {
      try {
        if (webViewReady) {
          webView.evaluateJavascript(
              "(function(){try{"
                  + "if(window._KEYEV){return window._KEYEV(4,1)?\"1\":\"0\";}"
                  + "if(window.AnesaUI&&window.AnesaUI.onBackPressed&&window.AnesaUI.onBackPressed()){return \"1\";}"
                  + "return \"0\";"
                  + "}catch(e){return \"0\";}})()",
              value -> {
                if (!"\"1\"".equals(value) && !"true".equals(value)) {
                  try {
                    activity.finish();
                  } catch (Throwable ignored) {}
                }
              });
        } else {
          activity.finish();
        }
      } catch (Throwable t) {
        try {
          activity.finish();
        } catch (Throwable ignored) {}
      }
    });
  }

  /** Receive the SAF folder picker result and hand the mapped path to JS. */
  public void onActivityResult(int requestCode, int resultCode, Intent data) {
    if (requestCode != REQUEST_PICK_DOWNLOAD_DIR) return;
    int cbnum = pendingFolderCallback;
    pendingFolderCallback = 0;
    if (cbnum == 0) return;
    String path = null;
    if (resultCode == Activity.RESULT_OK && data != null && data.getData() != null) {
      Uri tree = data.getData();
      try {
        int flags = data.getFlags()
            & (Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        if (flags != 0) {
          activity.getContentResolver().takePersistableUriPermission(tree, flags);
        }
      } catch (Throwable ignored) {}
      path = resolveTreeUriToPath(tree);
      if (path == null) {
        Toast.makeText(activity, "Choose a folder on local storage", Toast.LENGTH_SHORT).show();
      } else {
        File dir = new File(path);
        if (!dir.isDirectory()) {
          path = null;
          Toast.makeText(activity, "Selected folder no longer exists", Toast.LENGTH_SHORT).show();
        } else if (!dir.canWrite()) {
          path = null;
          Toast.makeText(activity,
              "That folder is not writable by AnimeTV; choose a writable folder",
              Toast.LENGTH_LONG).show();
        }
      }
    }
    deliverFolderResult(cbnum, path);
  }

  private void deliverFolderResult(int cbnum, String path) {
    if (cbnum == 0) return;
    final String valueJson = path == null ? "null" : JSONObject.quote(path);
    activity.runOnUiThread(() -> {
      try {
        if (webView != null) {
          webView.evaluateJavascript(
              "try{_API.asyncPrompCb(" + cbnum + "," + valueJson + ");}catch(e){}", null);
        }
      } catch (Throwable ignored) {}
    });
  }

  /** Map a local-storage SAF tree URI back to an absolute filesystem path. */
  private static String resolveTreeUriToPath(Uri tree) {
    try {
      if (tree == null || !"content".equalsIgnoreCase(tree.getScheme())) return null;
      String authority = tree.getAuthority();
      String docId = DocumentsContract.getTreeDocumentId(tree);
      if (docId == null || docId.isEmpty() || docId.indexOf('\0') >= 0) return null;
      if ("com.android.providers.downloads.documents".equals(authority)) {
        if (!docId.startsWith("raw:")) return null;
        String raw = docId.substring(4);
        if (!raw.startsWith("/")) return null;
        File rawDir = new File(raw);
        if (!rawDir.isDirectory()) return null;
        String canon = rawDir.getCanonicalPath();
        String storageRoot = new File("/storage").getCanonicalPath();
        if (!canon.startsWith(storageRoot + File.separator)) return null;
        return canon;
      }
      if (!"com.android.externalstorage.documents".equals(authority)) return null;
      int sep = docId.indexOf(':');
      if (sep <= 0) return null;
      String volume = docId.substring(0, sep);
      String rel = sep + 1 < docId.length() ? docId.substring(sep + 1) : "";
      File base;
      if ("primary".equalsIgnoreCase(volume)) {
        base = Environment.getExternalStorageDirectory();
      } else if ("home".equalsIgnoreCase(volume)) {
        base = new File(Environment.getExternalStorageDirectory(), Environment.DIRECTORY_DOCUMENTS);
      } else if (volume.matches("[A-Za-z0-9._-]+")) {
        base = new File("/storage", volume);
      } else {
        return null;
      }
      if (!rel.isEmpty()) {
        if (rel.startsWith("/")) return null;
        for (String part : rel.split("/")) {
          if ("..".equals(part)) return null;
        }
      }
      File dir = rel.isEmpty() ? base : new File(base, rel);
      if (!dir.isDirectory()) return null;
      String baseCanon = base.getCanonicalPath();
      String dirCanon = dir.getCanonicalPath();
      if (!dirCanon.equals(baseCanon) && !dirCanon.startsWith(baseCanon + File.separator)) {
        return null;
      }
      return dirCanon;
    } catch (Throwable t) {
      return null;
    }
  }

  /** Initial SAF location for the current download directory, if local. */
  private static Uri treeUriForPath(String rawPath) {
    if (rawPath == null || rawPath.isEmpty()) return null;
    try {
      File dir = new File(rawPath).getCanonicalFile();
      if (!dir.isDirectory()) return null;
      String extRoot = Environment.getExternalStorageDirectory().getCanonicalPath();
      String path = dir.getPath();
      String rel = "";
      if (path.equals(extRoot)) {
        rel = "";
      } else if (path.startsWith(extRoot + File.separator)) {
        rel = path.substring(extRoot.length() + 1).replace(File.separatorChar, '/');
      } else {
        return null;
      }
      return DocumentsContract.buildDocumentUri(
          "com.android.externalstorage.documents", "primary:" + rel);
    } catch (Throwable t) {
      return null;
    }
  }

  @Override
  public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
    return !isAllowedNavigation(request != null ? request.getUrl() : null);
  }

  @Override
  public boolean shouldOverrideUrlLoading(WebView view, String url) {
    Uri uri;
    try {
      uri = Uri.parse(url);
    } catch (Throwable t) {
      return true;
    }
    return !isAllowedNavigation(uri);
  }

  private static boolean isAppOrigin(Uri uri) {
    return uri != null
        && uri.getUserInfo() == null
        && "https".equalsIgnoreCase(uri.getScheme())
        && Conf.DOMAIN.equalsIgnoreCase(uri.getHost())
        && (uri.getPort() == -1 || uri.getPort() == 443);
  }

  /** Only the bundled shell / login documents may be navigated to. */
  private static boolean isAllowedNavigation(Uri uri) {
    if (!isAppOrigin(uri)) return false;
    if (uri.getQuery() != null) return false;
    String path = uri.getPath();
    String fragment = uri.getFragment();
    if ("/__view/main.html".equals(path)) {
      return fragment == null;
    }
    if ("/__view/login/login.html".equals(path)) {
      return fragment == null
          || "appstart".equals(fragment)
          || fragment.matches("pp=\\d+");
    }
    return false;
  }

  private static WebResourceResponse notFound() {
    Map<String, String> headers = new HashMap<>();
    headers.put("Cache-Control", "no-store");
    headers.put("X-Content-Type-Options", "nosniff");
    return new WebResourceResponse(
        "text/plain", "utf-8", 404, "Not Found", headers,
        new ByteArrayInputStream(new byte[0]));
  }

  /** Same-origin metadata/image proxy backed by the Rust core. */
  private WebResourceResponse proxyMetadata(WebResourceRequest request) {
    try {
      if (request.isForMainFrame()) return notFound();
      String method = request.getMethod();
      if (!"GET".equalsIgnoreCase(method)
          && !"POST".equalsIgnoreCase(method)
          && !"HEAD".equalsIgnoreCase(method)) {
        return notFound();
      }
      Uri uri = request.getUrl();
      String encodedPath = uri != null ? uri.getEncodedPath() : null;
      if (encodedPath == null || !encodedPath.startsWith(PROXY_PREFIX)) return notFound();
      String target = encodedPath.substring(PROXY_PREFIX.length());
      String query = uri.getEncodedQuery();
      if (query != null) target += "?" + query;
      if (target.isEmpty() || target.length() > MAX_PROXY_TARGET) return notFound();
      URL parsed = new URL(target);
      if (!"https".equalsIgnoreCase(parsed.getProtocol())) return notFound();

      Map<String, String> inbound = request.getRequestHeaders();
      JSONObject headers = new JSONObject();
      String postBody = null;
      if (inbound != null) {
        for (Map.Entry<String, String> entry : inbound.entrySet()) {
          String name = entry.getKey() == null
              ? "" : entry.getKey().toLowerCase(Locale.ROOT);
          String value = entry.getValue();
          if (value == null) continue;
          if ("post-body".equals(name)) {
            // WebView intercepts cannot expose the XHR body, so m.js sends it
            // encoded in this header. Consume it and never forward it.
            if ("POST".equalsIgnoreCase(method) && postBody == null) {
              postBody = Uri.decode(value);
            }
            continue;
          }
          if ("accept".equals(name) || "content-type".equals(name)
              || "authorization".equals(name) || "x-mal-client-id".equals(name)) {
            headers.put(name, value);
          }
        }
      }
      if (postBody != null && postBody.length() > MAX_PROXY_REQUEST_BODY) {
        return notFound();
      }

      JSONObject params = new JSONObject();
      params.put("url", target);
      params.put("method", method.toUpperCase(Locale.ROOT));
      params.put("headers", headers);
      if (postBody != null) params.put("body", postBody);

      String envelope = AnesaBridge.rpcBlocking("proxy_fetch", params.toString());
      JSONObject result = new JSONObject(envelope);
      if (!result.optBoolean("ok", false)) return errorResponse(502);
      JSONObject value = result.optJSONObject("value");
      if (value == null) return errorResponse(502);

      int status = value.optInt("status", 502);
      JSONObject resHeaders = value.optJSONObject("headers");
      String contentType = resHeaders != null
          ? resHeaders.optString("content-type", "") : "";
      String mime = "application/octet-stream";
      String encoding = null;
      if (!contentType.isEmpty()) {
        String[] parts = contentType.split(";");
        mime = parts[0].trim();
        for (int i = 1; i < parts.length; i++) {
          String part = parts[i].trim();
          if (part.toLowerCase(Locale.ROOT).startsWith("charset=")) {
            encoding = part.substring("charset=".length()).trim().replace("\"", "");
          }
        }
      }
      if (encoding == null && (mime.startsWith("text/") || mime.contains("json")
          || mime.contains("xml") || mime.contains("javascript"))) {
        encoding = "utf-8";
      }
      byte[] body;
      try {
        String encoded = value.optString("bodyBase64", "");
        body = encoded.isEmpty() ? new byte[0] : Base64.decode(encoded, Base64.DEFAULT);
      } catch (Throwable t) {
        return errorResponse(502);
      }
      if ("HEAD".equalsIgnoreCase(method)) body = new byte[0];

      Map<String, String> outHeaders = new HashMap<>();
      outHeaders.put("X-Content-Type-Options", "nosniff");
      outHeaders.put("Cache-Control", "no-store");
      return new WebResourceResponse(
          mime, encoding, status, reasonPhrase(status), outHeaders,
          new ByteArrayInputStream(body));
    } catch (Throwable t) {
      return errorResponse(502);
    }
  }

  private static WebResourceResponse errorResponse(int status) {
    Map<String, String> headers = new HashMap<>();
    headers.put("Cache-Control", "no-store");
    headers.put("X-Content-Type-Options", "nosniff");
    return new WebResourceResponse(
        "text/plain", "utf-8", status, reasonPhrase(status), headers,
        new ByteArrayInputStream(new byte[0]));
  }

  private static String reasonPhrase(int status) {
    switch (status) {
      case 200: return "OK";
      case 204: return "No Content";
      case 206: return "Partial Content";
      case 301: return "Moved Permanently";
      case 302: return "Found";
      case 304: return "Not Modified";
      case 307: return "Temporary Redirect";
      case 308: return "Permanent Redirect";
      case 400: return "Bad Request";
      case 401: return "Unauthorized";
      case 403: return "Forbidden";
      case 404: return "Not Found";
      case 429: return "Too Many Requests";
      case 500: return "Internal Server Error";
      case 502: return "Bad Gateway";
      default: return "";
    }
  }

  private static String normalizeAssetPath(String rel) {
    if (rel == null || rel.isEmpty() || rel.length() > 256) return null;
    if (rel.indexOf('\\') >= 0 || rel.indexOf('\0') >= 0) return null;
    String[] parts = rel.split("/", -1);
    StringBuilder out = new StringBuilder(rel.length());
    for (String part : parts) {
      if (part.isEmpty() || ".".equals(part) || "..".equals(part)) return null;
      for (int i = 0; i < part.length(); i++) {
        char ch = part.charAt(i);
        if (ch < 0x20 || ch == 0x7f) return null;
      }
      if (out.length() > 0) out.append('/');
      out.append(part);
    }
    return out.toString();
  }

  private static WebResourceResponse assetResponse(String rel, InputStream stream) {
    String lower = rel.toLowerCase(Locale.ROOT);
    int dot = lower.lastIndexOf('.');
    String ext = dot >= 0 ? lower.substring(dot) : "";
    String mime = MIME_TYPES.get(ext);
    if (mime == null) mime = "application/octet-stream";
    boolean textual = mime.startsWith("text/")
        || "application/json".equals(mime)
        || "image/svg+xml".equals(mime);
    Map<String, String> headers = new HashMap<>();
    headers.put("X-Content-Type-Options", "nosniff");
    headers.put("Referrer-Policy", "no-referrer");
    headers.put("Cache-Control", "no-cache");
    if ("text/html".equals(mime)) {
      if ("main.html".equals(rel)) {
        headers.put("Content-Security-Policy", MAIN_CSP);
      } else if ("login/login.html".equals(rel)) {
        headers.put("Content-Security-Policy", LOGIN_CSP);
      } else if ("ui/player.html".equals(rel)) {
        headers.put("Content-Security-Policy", PLAYER_CSP);
      } else {
        headers.put("Content-Security-Policy", STRICT_HTML_CSP);
      }
    }
    return new WebResourceResponse(
        mime, textual ? "utf-8" : null, 200, "OK", headers, stream);
  }

  @Override
  public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
    try {
      if (request == null) return notFound();
      Uri uri = request.getUrl();
      if (uri == null || !isAppOrigin(uri)) return notFound();
      String encodedPath = uri.getEncodedPath();
      if (encodedPath != null && encodedPath.startsWith(PROXY_PREFIX)) {
        return proxyMetadata(request);
      }
      String path = uri.getPath();
      String method = request.getMethod();
      if (path == null || !path.startsWith(ASSET_PREFIX)) {
        return notFound();
      }
      if (!"GET".equalsIgnoreCase(method) && !"HEAD".equalsIgnoreCase(method)) {
        return notFound();
      }
      String rel = normalizeAssetPath(path.substring(ASSET_PREFIX.length()));
      if (rel == null) {
        return notFound();
      }
      InputStream stream;
      try {
        stream = activity.getAssets().open(ASSET_ROOT + rel);
      } catch (IOException e) {
        return notFound();
      }
      if ("HEAD".equalsIgnoreCase(method)) {
        try {
          stream.close();
        } catch (IOException ignored) {}
        stream = new ByteArrayInputStream(new byte[0]);
      }
      return assetResponse(rel, stream);
    } catch (Throwable t) {
      return notFound();
    }
  }

  @Override
  public void onPageFinished(WebView view, String url) {
    if (view != webView) return;
    Log.d(TAG, "Page finished");
    splash.setVisibility(View.GONE);
    videoLayout.setVisibility(View.VISIBLE);
    webView.setVisibility(View.VISIBLE);
    webView.requestFocus();
    webViewReady = true;
  }

  // ------------------------------ Native player ------------------------------

  /** Route validation shared by the ExoPlayer data source and restore/JS entrypoints. */
  static boolean isAllowedVideoUrl(String url) {
    if (url == null || url.length() > 8192) return false;
    Uri uri;
    try {
      uri = Uri.parse(url);
    } catch (Throwable t) {
      return false;
    }
    if (!"http".equalsIgnoreCase(uri.getScheme())) return false;
    if (uri.getUserInfo() != null || uri.getQuery() != null || uri.getFragment() != null) {
      return false;
    }
    String host = uri.getHost();
    if (!"127.0.0.1".equals(host)) return false;
    int port = uri.getPort();
    int activeStreamPort = AnesaBridge.getStreamPort();
    if (activeStreamPort <= 0 || port != activeStreamPort) return false;
    String path = uri.getEncodedPath();
    if (path == null || !STREAM_PATH.matcher(path).matches()) return false;
    // Streaming is loopback-only and pinned to the current backend stream port.
    return true;
  }

  private <T> T onUiThread(Callable<T> task, T fallback) {
    if (task == null) return fallback;
    if (Looper.myLooper() == Looper.getMainLooper()) {
      try {
        T value = task.call();
        return value == null ? fallback : value;
      } catch (Throwable t) {
        return fallback;
      }
    }
    final CountDownLatch latch = new CountDownLatch(1);
    final Object[] result = new Object[1];
    activity.runOnUiThread(() -> {
      try {
        result[0] = task.call();
      } catch (Throwable ignored) {
      } finally {
        latch.countDown();
      }
    });
    try {
      if (!latch.await(UI_QUERY_TIMEOUT_MS, TimeUnit.MILLISECONDS)) {
        return fallback;
      }
    } catch (InterruptedException e) {
      Thread.currentThread().interrupt();
      return fallback;
    }
    @SuppressWarnings("unchecked")
    T value = (T) result[0];
    return value == null ? fallback : value;
  }

  private void startPlaybackOnUi(final String url, final long startPosMs, final boolean play) {
    currentVideoUrl = url;
    savedPositionMs = Math.max(0, startPosMs);
    savedWasPlaying = play;
    if (videoPlayer == null) return;
    videoFfmpegFallback = false;
    audioFfmpegFallback = false;
    playbackErrorReported = false;
    lastAvailableAudioLangs = "";
    try {
      decoderManager.selectVideoDecoder(DecoderMode.AUTO);
      decoderManager.selectAudioDecoder(DecoderMode.AUTO);
    } catch (Throwable ignored) {}
    try {
      LoopbackHttpDataSource.Factory httpFactory = new LoopbackHttpDataSource.Factory(
          Conf.USER_AGENT, 15000, 30000);
      MediaSource source = new ProgressiveMediaSource.Factory(httpFactory)
          .createMediaSource(MediaItem.fromUri(url));
      videoPlayer.setMediaSource(source);
      videoPlayer.prepare();
      if (startPosMs > 0) {
        videoPlayer.seekTo(startPosMs);
      }
      if (play) {
        videoPlayer.play();
      } else {
        videoPlayer.pause();
      }
      videoLayout.setVisibility(View.VISIBLE);
      videoView.setKeepScreenOn(play);
    } catch (Throwable t) {
      Log.w(TAG, "Unable to start playback");
    }
  }

  private void stopPlaybackOnUi() {
    currentVideoUrl = "";
    savedPositionMs = 0;
    savedWasPlaying = false;
    videoFfmpegFallback = false;
    audioFfmpegFallback = false;
    playbackErrorReported = false;
    lastAvailableAudioLangs = "";
    if (videoPlayer != null) {
      try {
        videoPlayer.stop();
        videoPlayer.clearMediaItems();
      } catch (Throwable ignored) {}
    }
    videoView.setKeepScreenOn(false);
    notifyMediaState();
  }

  /** True while the soft keyboard is open; keys must reach the IME. */
  public boolean isImeVisible() {
    return imeVisible;
  }

  private void hideImeOnUi() {
    try {
      InputMethodManager imm = (InputMethodManager) activity.getSystemService(
          Context.INPUT_METHOD_SERVICE);
      if (imm != null) {
        imm.hideSoftInputFromWindow(webView.getWindowToken(), 0);
      }
    } catch (Throwable ignored) {}
    // Native Back hides the keyboard first; drop the focused input too so the
    // WebView does not keep a stale text-editing target behind the modal.
    try {
      webView.evaluateJavascript(
          "try{var e=document.activeElement;if(e&&e.blur)e.blur();}catch(e){}", null);
    } catch (Throwable ignored) {}
  }

  public void hideIme() {
    imeVisible = false;
    activity.runOnUiThread(this::hideImeOnUi);
  }

  /** System media controls (headset / TV remote transport callbacks). */
  public void mediaPlay() {
    activity.runOnUiThread(() -> {
      if (videoPlayer == null || currentVideoUrl.isEmpty()) return;
      try {
        videoPlayer.play();
        notifyMediaState();
      } catch (Throwable ignored) {}
    });
  }

  public void mediaPause() {
    activity.runOnUiThread(() -> {
      if (videoPlayer == null || currentVideoUrl.isEmpty()) return;
      try {
        videoPlayer.pause();
        notifyMediaState();
      } catch (Throwable ignored) {}
    });
  }

  public void mediaSeekTo(long positionMs) {
    activity.runOnUiThread(() -> {
      if (videoPlayer == null || currentVideoUrl.isEmpty()) return;
      try {
        long target = Math.max(0, positionMs);
        videoPlayer.seekTo(target);
        savedPositionMs = target;
        notifyMediaState();
      } catch (Throwable ignored) {}
    });
  }

  public void mediaStop() {
    activity.runOnUiThread(() -> {
      stopPlaybackOnUi();
      try {
        if (webViewReady) {
          webView.evaluateJavascript(
              "try{if(window.AnesaUI&&window.AnesaUI.closePlayer)"
                  + "window.AnesaUI.closePlayer();}catch(e){}", null);
        }
      } catch (Throwable ignored) {}
    });
  }

  public void onStartPause(boolean isStart) {
    if (videoPlayer == null) return;
    if (isStart) {
      if (!currentVideoUrl.isEmpty()) {
        try {
          if (videoPlayer.getMediaItemCount() == 0) {
            startPlaybackOnUi(currentVideoUrl, savedPositionMs, savedWasPlaying);
          } else {
            if (savedPositionMs > 0) {
              videoPlayer.seekTo(savedPositionMs);
            }
            if (savedWasPlaying) {
              videoPlayer.play();
            } else {
              videoPlayer.pause();
            }
          }
        } catch (Throwable ignored) {}
      }
    } else {
      try {
        long pos = videoPlayer.getCurrentPosition();
        if (pos > 0) savedPositionMs = pos;
        savedWasPlaying = videoPlayer.getPlayWhenReady();
        videoPlayer.pause();
        videoView.setKeepScreenOn(false);
      } catch (Throwable ignored) {}
    }
  }

  public void onSaveRestore(boolean isSave, Bundle bundle) {
    if (bundle == null) return;
    if (isSave) {
      try {
        webView.saveState(bundle);
      } catch (Throwable ignored) {}
      if (!currentVideoUrl.isEmpty() && videoPlayer != null) {
        try {
          long pos = videoPlayer.getCurrentPosition();
          bundle.putString("VIDEO_CURR_URL", currentVideoUrl);
          bundle.putLong("VIDEO_CURRPOS", pos > 0 ? pos : savedPositionMs);
          bundle.putBoolean("VIDEO_WAS_PLAYING",
              videoPlayer.getPlayWhenReady() && videoPlayer.isPlaying());
        } catch (Throwable ignored) {}
      }
    } else {
      try {
        webView.restoreState(bundle);
      } catch (Throwable ignored) {}
      String url = bundle.getString("VIDEO_CURR_URL", "");
      if (isAllowedVideoUrl(url)) {
        long pos = bundle.getLong("VIDEO_CURRPOS", 0);
        boolean playing = bundle.getBoolean("VIDEO_WAS_PLAYING", true);
        String safeUrl = url;
        activity.runOnUiThread(() -> startPlaybackOnUi(safeUrl, pos, playing));
      }
    }
  }

  public void release() {
    activity.runOnUiThread(() -> {
      currentVideoUrl = "";
      if (videoPlayer != null) {
        try {
          decoderManager.detach();
        } catch (Throwable ignored) {}
        try {
          videoPlayer.release();
        } catch (Throwable ignored) {}
        videoPlayer = null;
      }
      try {
        if (webView != null) {
          AnesaBridge.detach(webView);
          webView.removeJavascriptInterface("_JSAPI");
          webView.setWebViewClient(null);
          webView.destroy();
        }
      } catch (Throwable ignored) {}
    });
  }

  private void notifyMediaState() {
    try {
      if (!(activity instanceof MainActivity)) return;
      ExoPlayer p = videoPlayer;
      if (p == null) return;
      long pos = Math.max(0, p.getCurrentPosition());
      long dur = p.getDuration();
      if (dur < 0) dur = 0;
      ((MainActivity) activity).mediaSetState(p.isPlaying(), pos, dur);
    } catch (Throwable ignored) {}
  }

  // --------------------- Decoder fallback and audio tracks ---------------------

  private static boolean isDecoderError(int errorCode) {
    switch (errorCode) {
      case PlaybackException.ERROR_CODE_DECODER_INIT_FAILED:
      case PlaybackException.ERROR_CODE_DECODER_QUERY_FAILED:
      case PlaybackException.ERROR_CODE_DECODING_FAILED:
      case PlaybackException.ERROR_CODE_DECODING_FORMAT_EXCEEDS_CAPABILITIES:
      case PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED:
        return true;
      default:
        return false;
    }
  }

  /**
   * Retries a decoder failure once with NextLib's FFmpeg software renderer(s).
   * Hardware/MediaCodec remains preferred for normal playback; FFmpeg is the
   * fallback when the platform decoder cannot initialize or decode the stream.
   */
  private boolean handleDecoderFallbackOnUi(PlaybackException error) {
    if (videoPlayer == null || error == null || !isDecoderError(error.errorCode)) {
      return false;
    }
    int trackType = resolveErrorTrackType(error);
    long retryPos = savedPositionMs;
    try {
      long pos = videoPlayer.getCurrentPosition();
      if (pos > 0) retryPos = pos;
    } catch (Throwable ignored) {}
    boolean shouldPlay = savedWasPlaying;
    try {
      shouldPlay = videoPlayer.getPlayWhenReady();
    } catch (Throwable ignored) {}

    boolean switchVideo =
        trackType == C.TRACK_TYPE_UNKNOWN || trackType == C.TRACK_TYPE_VIDEO;
    boolean switchAudio =
        trackType == C.TRACK_TYPE_UNKNOWN || trackType == C.TRACK_TYPE_AUDIO;
    boolean switched = false;
    if (switchVideo && !videoFfmpegFallback) {
      try {
        decoderManager.selectVideoDecoder(DecoderMode.FFMPEG);
        videoFfmpegFallback = true;
        switched = true;
      } catch (Throwable t) {
        Log.w(TAG, "Unable to switch video decoder to FFmpeg");
      }
    }
    if (switchAudio && !audioFfmpegFallback) {
      try {
        decoderManager.selectAudioDecoder(DecoderMode.FFMPEG);
        audioFfmpegFallback = true;
        switched = true;
      } catch (Throwable t) {
        Log.w(TAG, "Unable to switch audio decoder to FFmpeg");
      }
    }
    if (!switched) return false;

    try {
      videoPlayer.prepare();
      if (retryPos > 0) videoPlayer.seekTo(retryPos);
      if (shouldPlay) {
        videoPlayer.play();
      } else {
        videoPlayer.pause();
      }
      savedPositionMs = Math.max(0, retryPos);
      savedWasPlaying = shouldPlay;
      Log.i(TAG, "Retrying playback with FFmpeg software decoder");
      return true;
    } catch (Throwable t) {
      Log.w(TAG, "Unable to restart playback with FFmpeg");
      return false;
    }
  }

  private int resolveErrorTrackType(PlaybackException error) {
    if (error instanceof ExoPlaybackException) {
      ExoPlaybackException exo = (ExoPlaybackException) error;
      ExoPlayer p = videoPlayer;
      if (p != null && exo.rendererIndex >= 0) {
        try {
          int type = p.getRendererType(exo.rendererIndex);
          if (type == C.TRACK_TYPE_VIDEO || type == C.TRACK_TYPE_AUDIO) {
            return type;
          }
        } catch (Throwable ignored) {}
      }
      if (exo.rendererFormat != null) {
        String mime = exo.rendererFormat.sampleMimeType;
        if (mime != null) {
          if (MimeTypes.isVideo(mime)) return C.TRACK_TYPE_VIDEO;
          if (MimeTypes.isAudio(mime)) return C.TRACK_TYPE_AUDIO;
        }
      }
    }
    Throwable cause = error.getCause();
    int depth = 0;
    while (cause != null && depth++ < 8) {
      if (cause instanceof MediaCodecRenderer.DecoderInitializationException) {
        String mime = ((MediaCodecRenderer.DecoderInitializationException) cause).mimeType;
        if (mime != null) {
          if (MimeTypes.isVideo(mime)) return C.TRACK_TYPE_VIDEO;
          if (MimeTypes.isAudio(mime)) return C.TRACK_TYPE_AUDIO;
        }
      }
      cause = cause.getCause();
    }
    return C.TRACK_TYPE_UNKNOWN;
  }

  private void reportPlaybackErrorOnUi(PlaybackException error) {
    if (playbackErrorReported || currentVideoUrl.isEmpty() || !webViewReady) return;
    playbackErrorReported = true;
    String codeName = error != null ? error.getErrorCodeName() : null;
    if (codeName == null) codeName = "ERROR_CODE_UNSPECIFIED";
    String message = friendlyPlaybackErrorMessage(error);
    try {
      String js = "try{if(window.AnesaUI&&window.AnesaUI.onNativePlaybackError){"
          + "window.AnesaUI.onNativePlaybackError(" + JSONObject.quote(codeName) + ","
          + JSONObject.quote(message) + ");}}catch(e){}";
      webView.evaluateJavascript(js, null);
    } catch (Throwable ignored) {}
  }

  private static String friendlyPlaybackErrorMessage(PlaybackException error) {
    int code = error != null ? error.errorCode : PlaybackException.ERROR_CODE_UNSPECIFIED;
    String codeName = error != null ? error.getErrorCodeName() : null;
    if (codeName == null) codeName = "ERROR_CODE_UNSPECIFIED";
    if (isDecoderError(code)) {
      return "This device could not decode this video's codec, even with software decoding.\n"
          + "Try choosing another release. (" + codeName + ")";
    }
    switch (code) {
      case PlaybackException.ERROR_CODE_PARSING_CONTAINER_MALFORMED:
      case PlaybackException.ERROR_CODE_PARSING_CONTAINER_UNSUPPORTED:
      case PlaybackException.ERROR_CODE_PARSING_MANIFEST_MALFORMED:
      case PlaybackException.ERROR_CODE_PARSING_MANIFEST_UNSUPPORTED:
        return "This video container is not supported on this device.\n"
            + "Try choosing another release. (" + codeName + ")";
      case PlaybackException.ERROR_CODE_IO_UNSPECIFIED:
      case PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED:
      case PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT:
      case PlaybackException.ERROR_CODE_IO_INVALID_HTTP_CONTENT_TYPE:
      case PlaybackException.ERROR_CODE_IO_BAD_HTTP_STATUS:
      case PlaybackException.ERROR_CODE_IO_FILE_NOT_FOUND:
      case PlaybackException.ERROR_CODE_IO_NO_PERMISSION:
      case PlaybackException.ERROR_CODE_IO_CLEARTEXT_NOT_PERMITTED:
      case PlaybackException.ERROR_CODE_IO_READ_POSITION_OUT_OF_RANGE:
        return "Could not read the video stream.\n"
            + "Try choosing another release or download it first. (" + codeName + ")";
      default:
        return "Playback failed.\nTry choosing another release. (" + codeName + ")";
    }
  }

  private void updateAvailableAudioLanguages(Tracks tracks) {
    String codes = collectAudioLanguageCodes(tracks);
    if (codes.equals(lastAvailableAudioLangs)) return;
    lastAvailableAudioLangs = codes;
    if (!webViewReady) return;
    try {
      webView.evaluateJavascript(
          "try{if(window.__VIDLANGAVAIL)window.__VIDLANGAVAIL("
              + JSONObject.quote(codes) + ");}catch(e){}",
          null);
    } catch (Throwable ignored) {}
  }

  private static String collectAudioLanguageCodes(Tracks tracks) {
    if (tracks == null) return "";
    LinkedHashSet<String> seen = new LinkedHashSet<>();
    for (Tracks.Group group : tracks.getGroups()) {
      if (group.getType() != C.TRACK_TYPE_AUDIO) continue;
      for (int i = 0; i < group.length; i++) {
        try {
          if (!group.isTrackSupported(i)) continue;
          Format format = group.getTrackFormat(i);
          if (format == null) continue;
          String canonical = normalizeAudioLanguage(format.language);
          if (canonical.isEmpty()) continue;
          String code = toUiAudioCode(canonical);
          if (!code.isEmpty()) seen.add(code);
        } catch (Throwable ignored) {}
      }
    }
    StringBuilder out = new StringBuilder();
    for (String code : seen) {
      if (out.length() > 0) out.append(',');
      out.append(code);
    }
    return out.toString();
  }

  private void applyAudioSelectionOnUi(Tracks tracks) {
    ExoPlayer player = videoPlayer;
    DefaultTrackSelector selector = videoTrackSelector;
    if (player == null || selector == null) return;
    Tracks currentTracks = tracks != null ? tracks : player.getCurrentTracks();
    DefaultTrackSelector.Parameters current = selector.getParameters();
    TrackSelectionOverride existingAudioOverride = null;
    for (TrackSelectionOverride override : current.overrides.values()) {
      if (override.getType() == C.TRACK_TYPE_AUDIO) {
        existingAudioOverride = override;
        break;
      }
    }
    boolean hasAudioOverride = existingAudioOverride != null;

    String wanted = normalizeAudioLanguage(preferredAudioLang);
    if (wanted.isEmpty()) {
      if (!hasAudioOverride && current.preferredAudioLanguages.isEmpty()) return;
      DefaultTrackSelector.Parameters.Builder builder = selector.buildUponParameters();
      builder.clearOverridesOfType(C.TRACK_TYPE_AUDIO);
      builder.setPreferredAudioLanguages(new String[0]);
      selector.setParameters(builder.build());
      return;
    }

    String[] preferred = preferredAudioLanguageVariants(wanted);
    Tracks.Group bestGroup = null;
    int bestIndex = -1;
    int bestScore = Integer.MIN_VALUE;
    if (currentTracks != null) {
      for (Tracks.Group group : currentTracks.getGroups()) {
        if (group.getType() != C.TRACK_TYPE_AUDIO) continue;
        for (int i = 0; i < group.length; i++) {
          try {
            if (!group.isTrackSupported(i)) continue;
            Format format = group.getTrackFormat(i);
            if (format == null || !formatMatchesAudioLanguage(format, wanted)) continue;
            int score = 0;
            if (wanted.equals(normalizeAudioLanguage(format.language))) score += 4;
            if ((format.selectionFlags & C.SELECTION_FLAG_DEFAULT) != 0) score += 2;
            if ((format.roleFlags & C.ROLE_FLAG_MAIN) != 0) score += 1;
            if (score > bestScore) {
              bestScore = score;
              bestGroup = group;
              bestIndex = i;
            }
          } catch (Throwable ignored) {}
        }
      }
    }

    if (bestGroup != null && bestIndex >= 0) {
      TrackSelectionOverride desired = new TrackSelectionOverride(
          bestGroup.getMediaTrackGroup(), bestIndex);
      if (sameLanguages(current.preferredAudioLanguages, preferred)
          && desired.equals(existingAudioOverride)
          && bestGroup.isTrackSelected(bestIndex)) {
        return;
      }
      DefaultTrackSelector.Parameters.Builder builder = selector.buildUponParameters();
      builder.clearOverridesOfType(C.TRACK_TYPE_AUDIO);
      builder.setPreferredAudioLanguages(preferred);
      builder.setOverrideForType(desired);
      selector.setParameters(builder.build());
      return;
    }

    // No matching track yet (or none in the file): keep the language preference
    // so selection applies as soon as tracks are mapped, and drop stale overrides.
    if (hasAudioOverride || !sameLanguages(current.preferredAudioLanguages, preferred)) {
      DefaultTrackSelector.Parameters.Builder builder = selector.buildUponParameters();
      builder.clearOverridesOfType(C.TRACK_TYPE_AUDIO);
      builder.setPreferredAudioLanguages(preferred);
      selector.setParameters(builder.build());
    }
  }

  private static boolean sameLanguages(List<String> current, String[] desired) {
    if (current == null || desired == null || current.size() != desired.length) {
      return false;
    }
    for (int i = 0; i < desired.length; i++) {
      if (!desired[i].equals(current.get(i))) return false;
    }
    return true;
  }

  /** Maps ISO 639-1/2/B/T language tags to a canonical ISO 639-1-style key. */
  private static String normalizeAudioLanguage(String raw) {
    if (raw == null) return "";
    String tag = raw.trim().toLowerCase(Locale.ROOT);
    if (tag.isEmpty()) return "";
    int cut = tag.indexOf('-');
    if (cut < 0) cut = tag.indexOf('_');
    if (cut > 0) tag = tag.substring(0, cut);
    if ("und".equals(tag) || "unknown".equals(tag) || "mul".equals(tag)) return "";
    switch (tag) {
      case "en": case "eng": return "en";
      case "ja": case "jpn": return "ja";
      case "fr": case "fre": case "fra": return "fr";
      case "de": case "ger": case "deu": return "de";
      case "hi": case "hin": return "hi";
      case "id": case "ind": case "in": return "id";
      case "it": case "ita": return "it";
      case "pt": case "por": return "pt";
      case "es": case "spa": return "es";
      case "ta": case "tam": return "ta";
      case "te": case "tel": return "te";
      case "ar": case "ara": return "ar";
      case "bn": case "ben": return "bn";
      case "cs": case "ces": case "cze": return "cs";
      case "da": case "dan": return "da";
      case "el": case "ell": case "gre": return "el";
      case "fa": case "fas": case "per": return "fa";
      case "fi": case "fin": return "fi";
      case "he": case "heb": return "he";
      case "hr": case "hrv": return "hr";
      case "hu": case "hun": return "hu";
      case "ko": case "kor": return "ko";
      case "ms": case "msa": case "may": return "ms";
      case "nl": case "nld": case "dut": return "nl";
      case "no": case "nor": return "no";
      case "pl": case "pol": return "pl";
      case "ro": case "ron": case "rum": return "ro";
      case "ru": case "rus": return "ru";
      case "sv": case "swe": return "sv";
      case "th": case "tha": return "th";
      case "tr": case "tur": return "tr";
      case "uk": case "ukr": return "uk";
      case "vi": case "vie": return "vi";
      case "zh": case "zho": case "chi": return "zh";
      case "tl": case "fil": return "tl";
      default: return tag;
    }
  }

  /** Maps canonical keys to the 3-letter codes used by the TV UI audio menu. */
  private static String toUiAudioCode(String canonical) {
    switch (canonical) {
      case "en": return "eng";
      case "ja": return "jpn";
      case "fr": return "fre";
      case "de": return "ger";
      case "hi": return "hin";
      case "id": return "ind";
      case "it": return "ita";
      case "pt": return "por";
      case "es": return "spa";
      case "ta": return "tam";
      case "te": return "tel";
      case "ko": return "kor";
      case "zh": return "chi";
      case "ru": return "rus";
      case "ar": return "ara";
      case "nl": return "dut";
      case "pl": return "pol";
      case "tr": return "tur";
      default: return canonical;
    }
  }

  private static String[] preferredAudioLanguageVariants(String canonical) {
    String uiCode = toUiAudioCode(canonical);
    if (uiCode.isEmpty() || uiCode.equals(canonical)) {
      return new String[] {canonical};
    }
    return new String[] {uiCode, canonical};
  }

  private static boolean formatMatchesAudioLanguage(Format format, String wanted) {
    if (format == null || wanted == null || wanted.isEmpty()) return false;
    String lang = normalizeAudioLanguage(format.language);
    if (!lang.isEmpty()) return lang.equals(wanted);
    String label = format.label;
    if (label == null) return false;
    String normalizedLabel = label.trim().toLowerCase(Locale.ROOT);
    if (normalizedLabel.isEmpty()) return false;
    String displayName = Locale.forLanguageTag(wanted).getDisplayLanguage(Locale.ENGLISH)
        .toLowerCase(Locale.ROOT);
    if (normalizedLabel.equals(wanted) || normalizedLabel.equals(displayName)) return true;
    if (normalizedLabel.startsWith(wanted + "-") || normalizedLabel.startsWith(wanted + "_")) {
      return true;
    }
    if (normalizedLabel.startsWith(displayName + " ")
        || normalizedLabel.startsWith(displayName + "(")) {
      return true;
    }
    String uiCode = toUiAudioCode(wanted);
    return !uiCode.isEmpty() && normalizedLabel.startsWith(uiCode);
  }

  // ------------------------------ JS bridge ------------------------------

  @UnstableApi
  public class JSViewApi {
    @JavascriptInterface
    public void anesaCall(String callId, String method, String paramsJson) {
      AnesaBridge.call(callId, method, paramsJson);
    }

    // ---------------------- UI storage and profiles ----------------------

    @JavascriptInterface
    public String storeGet(String key, String def) {
      try {
        return viewPrefs.getString("viewstorage_" + key, def);
      } catch (Throwable t) {
        return def;
      }
    }

    @JavascriptInterface
    public void storeSet(String key, String value) {
      try {
        viewPrefs.edit().putString("viewstorage_" + key, value).apply();
      } catch (Throwable ignored) {}
    }

    @JavascriptInterface
    public void storeDel(String key) {
      try {
        viewPrefs.edit().remove("viewstorage_" + key).apply();
      } catch (Throwable ignored) {}
    }

    @JavascriptInterface
    public String varGet(String key, String def) {
      try {
        return viewPrefs.getString("var_" + key, def);
      } catch (Throwable t) {
        return def;
      }
    }

    @JavascriptInterface
    public void varSet(String key, String value) {
      try {
        viewPrefs.edit().putString("var_" + key, value).apply();
      } catch (Throwable ignored) {}
    }

    @JavascriptInterface
    public int profileGetSel() {
      return profileSel;
    }

    @JavascriptInterface
    public String profileGetPrefix() {
      return profilePrefix;
    }

    @JavascriptInterface
    public void profileSetSel(int value) {
      profileSel = value;
      viewPrefs.edit().putInt("profile_sel", value).apply();
    }

    @JavascriptInterface
    public void profileSetPrefix(String value) {
      profilePrefix = value == null ? "" : value;
      viewPrefs.edit().putString("profile_prefix", profilePrefix).apply();
    }

    // ---------------------- Network / version ----------------------

    @JavascriptInterface
    public String dns() {
      return Conf.getDomain();
    }

    @JavascriptInterface
    public String flix_dns() {
      return Conf.getDomain();
    }

    @JavascriptInterface
    public int getSd() {
      return viewPrefs.getInt("sd", 1);
    }

    @JavascriptInterface
    public void setSd(int value) {
      int sd = (value >= 1 && value <= 8) ? value : 1;
      viewPrefs.edit().putInt("sd", sd).apply();
    }

    @JavascriptInterface
    public void setSdomain(String value) {
      viewPrefs.edit().putString("sd_domain", value == null ? "" : value).apply();
    }

    @JavascriptInterface
    public String getSdomain() {
      return viewPrefs.getString("sd_domain", "");
    }

    @JavascriptInterface
    public String dnsver() {
      return "Android";
    }

    @JavascriptInterface
    public String getVersion(int type) {
      if (type == 0) return BuildConfig.VERSION_NAME;
      if (type == 2) return String.valueOf(BuildConfig.VERSION_CODE);
      return BuildConfig.VERSION_NAME;
    }

    @JavascriptInterface
    public int getCacheSz() {
      return 100;
    }

    @JavascriptInterface
    public void setCacheSz(int size) {
      viewPrefs.edit().putInt("cache_size", Math.max(0, size)).apply();
    }

    @JavascriptInterface
    public void clearCache() {
      activity.runOnUiThread(() -> {
        try {
          webView.clearCache(true);
        } catch (Throwable ignored) {}
      });
    }

    @JavascriptInterface
    public void setProgCache(boolean value) {
      viewPrefs.edit().putBoolean("prog_cache", value).apply();
    }

    @JavascriptInterface
    public void setDOH(boolean value) {
      viewPrefs.edit().putBoolean("use_doh", value).apply();
    }

    @JavascriptInterface
    public void setHttpClient(int value) {
      if (value >= 0 && value <= 2) {
        viewPrefs.edit().putInt("httpclient", value).apply();
      }
    }

    // ---------------------- App / navigation ----------------------

    @JavascriptInterface
    public void appQuit() {
      activity.runOnUiThread(() -> {
        try {
          activity.finish();
        } catch (Throwable ignored) {}
      });
    }

    @JavascriptInterface
    public void reloadHome() {
      activity.runOnUiThread(() -> {
        try {
          webView.loadUrl("https://" + Conf.getDomain() + "/__view/main.html");
        } catch (Throwable ignored) {}
      });
    }

    @JavascriptInterface
    public String getArg(String name) {
      return "";
    }

    @JavascriptInterface
    public void clearArg() {}

    @JavascriptInterface
    public void goToUrl(String url) {
      try {
        Uri target = Uri.parse(url);
        if (!isAppOrigin(target) || target.getQuery() != null) return;
        String path = target.getPath();
        if (!"/__view/main.html".equals(path)
            && !"/__view/login/login.html".equals(path)) {
          return;
        }
        activity.runOnUiThread(() -> {
          try {
            webView.loadUrl(url);
          } catch (Throwable ignored) {}
        });
      } catch (Throwable ignored) {}
    }

    @JavascriptInterface
    public void openIntentUri(String value) {
      try {
        Uri target = Uri.parse(value);
        if (!"https".equalsIgnoreCase(target.getScheme()) || target.getUserInfo() != null) {
          return;
        }
        String host = target.getHost() == null
            ? "" : target.getHost().toLowerCase(Locale.ROOT);
        String[] allowed = {
            "github.com", "cqn.pages.dev", "anilist.co",
            "myanimelist.net", "animetv.amarullz.com"
        };
        boolean ok = false;
        for (String domain : allowed) {
          if (host.equals(domain) || host.endsWith("." + domain)) {
            ok = true;
            break;
          }
        }
        if (!ok) return;
        activity.runOnUiThread(() -> {
          try {
            activity.startActivity(new Intent(Intent.ACTION_VIEW, target));
          } catch (Throwable ignored) {}
        });
      } catch (Throwable ignored) {}
    }

    @JavascriptInterface
    public void showToast(String text) {
      if (text == null) return;
      final String message = text.length() > 300 ? text.substring(0, 300) : text;
      activity.runOnUiThread(() -> {
        try {
          Toast.makeText(activity, message, Toast.LENGTH_SHORT).show();
        } catch (Throwable ignored) {}
      });
    }

    @JavascriptInterface
    public void playClick() {}

    // ---------------------- System UI ----------------------

    @JavascriptInterface
    public int setBrightness(int delta) {
      int value = sysBrightness + delta;
      if (value < 0) value = 0;
      else if (value > 255) value = 255;
      sysBrightness = value;
      if (delta != 0) {
        final float level = value / 255f;
        activity.runOnUiThread(() -> {
          try {
            WindowManager.LayoutParams lp = activity.getWindow().getAttributes();
            lp.screenBrightness = level;
            activity.getWindow().setAttributes(lp);
          } catch (Throwable ignored) {}
        });
      }
      return value;
    }

    @JavascriptInterface
    public int setVolume(int delta) {
      try {
        AudioManager audio = (AudioManager) activity.getSystemService(Context.AUDIO_SERVICE);
        if (audio == null) return 50;
        int max = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
        int cur = audio.getStreamVolume(AudioManager.STREAM_MUSIC);
        float pct = max > 0 ? cur * 100f / max : 0f;
        if (delta != 0) {
          pct = Math.max(0f, Math.min(100f, pct + delta));
          audio.setStreamVolume(
              AudioManager.STREAM_MUSIC, Math.round(pct * max / 100f), 0);
        }
        return Math.round(pct);
      } catch (Throwable t) {
        return 50;
      }
    }

    @JavascriptInterface
    public int getSysHeight(boolean nav) {
      try {
        int id = activity.getResources().getIdentifier(
            nav ? "navigation_bar_height" : "status_bar_height", "dimen", "android");
        if (id > 0) {
          float density = activity.getResources().getDisplayMetrics().density;
          int px = activity.getResources().getDimensionPixelSize(id);
          return density > 0 ? Math.round(px / density) : px;
        }
      } catch (Throwable ignored) {}
      return 0;
    }

    @JavascriptInterface
    public boolean getHaveTouchscreen() {
      try {
        return activity.getPackageManager().hasSystemFeature(
            android.content.pm.PackageManager.FEATURE_TOUCHSCREEN);
      } catch (Throwable t) {
        return false;
      }
    }

    @JavascriptInterface
    public boolean getFullscreen() {
      try {
        int flags = activity.getWindow().getAttributes().flags;
        return (flags & WindowManager.LayoutParams.FLAG_FULLSCREEN) != 0;
      } catch (Throwable t) {
        return false;
      }
    }

    @JavascriptInterface
    public void toggleFullscreen() {
      activity.runOnUiThread(() -> {
        try {
          Window window = activity.getWindow();
          WindowManager.LayoutParams lp = window.getAttributes();
          if ((lp.flags & WindowManager.LayoutParams.FLAG_FULLSCREEN) != 0) {
            window.clearFlags(WindowManager.LayoutParams.FLAG_FULLSCREEN);
          } else {
            window.addFlags(WindowManager.LayoutParams.FLAG_FULLSCREEN);
          }
        } catch (Throwable ignored) {}
      });
    }

    // ---------------------- Voice / prompts ----------------------

    @JavascriptInterface
    public boolean haveMic(boolean checkSpeech) {
      return false;
    }

    @JavascriptInterface
    public void voiceSearch() {}

    @JavascriptInterface
    public void voiceClose() {}

    @JavascriptInterface
    public void asyncPrompt(String message, int cbnum) {
      activity.runOnUiThread(() -> {
        try {
          JSONObject data = new JSONObject(message == null ? "{}" : message);
          String title = data.optString("title", "AnimeTV");
          if ("list".equals(data.optString("type", "text"))) {
            org.json.JSONArray list = data.optJSONArray("list");
            if (list == null) {
              promptCallback(cbnum, "null");
              return;
            }
            final String[] items = new String[list.length()];
            for (int i = 0; i < list.length(); i++) {
              items[i] = list.optString(i, "");
            }
            final int[] selected = { data.optInt("sel", 0) };
            new AlertDialog.Builder(activity)
                .setTitle(title)
                .setSingleChoiceItems(items, selected[0],
                    (dialog, which) -> selected[0] = which)
                .setPositiveButton("OK",
                    (dialog, which) -> promptCallback(cbnum, String.valueOf(selected[0])))
                .setNegativeButton("Cancel", (dialog, which) -> promptCallback(cbnum, "null"))
                .show();
            return;
          }
          final EditText input = new EditText(activity);
          input.setSingleLine(true);
          input.setText(data.optString("deval", ""));
          int maxlen = data.optInt("maxlen", 0);
          if (maxlen > 0) {
            input.setFilters(new InputFilter[] { new InputFilter.LengthFilter(maxlen) });
          }
          new AlertDialog.Builder(activity)
              .setTitle(title)
              .setMessage(data.optString("message", ""))
              .setView(input)
              .setPositiveButton("OK", (dialog, which) ->
                  promptCallback(cbnum, JSONObject.quote(input.getText().toString())))
              .setNegativeButton("Cancel", (dialog, which) -> promptCallback(cbnum, "null"))
              .show();
        } catch (Throwable t) {
          promptCallback(cbnum, "null");
        }
      });
    }

    private void promptCallback(int cbnum, String valueJson) {
      try {
        webView.evaluateJavascript(
            "try{_API.asyncPrompCb(" + cbnum + "," + valueJson + ");}catch(e){}", null);
      } catch (Throwable ignored) {}
    }

    @JavascriptInterface
    public void pickFolder(int cbnum, String initialPath) {
      activity.runOnUiThread(() -> {
        if (pendingFolderCallback != 0) {
          int old = pendingFolderCallback;
          pendingFolderCallback = 0;
          deliverFolderResult(old, null);
        }
        pendingFolderCallback = cbnum;
        try {
          Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
          intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
              | Intent.FLAG_GRANT_WRITE_URI_PERMISSION
              | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
          intent.putExtra(Intent.EXTRA_LOCAL_ONLY, true);
          Uri initial = treeUriForPath(initialPath);
          if (initial != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            intent.putExtra(EXTRA_INITIAL_URI, initial);
          }
          activity.startActivityForResult(intent, REQUEST_PICK_DOWNLOAD_DIR);
        } catch (Throwable t) {
          pendingFolderCallback = 0;
          deliverFolderResult(cbnum, null);
          try {
            Toast.makeText(activity, "Folder picker unavailable", Toast.LENGTH_SHORT).show();
          } catch (Throwable ignored) {}
        }
      });
    }

    // ---------------------- Crypto helpers ----------------------

    @JavascriptInterface
    public String sha1sum(String value) {
      try {
        MessageDigest md = MessageDigest.getInstance("SHA-1");
        byte[] digest = md.digest((value == null ? "" : value).getBytes("UTF-8"));
        StringBuilder sb = new StringBuilder();
        for (byte b : digest) {
          sb.append(String.format(Locale.ROOT, "%02x", b));
        }
        return sb.toString();
      } catch (Throwable t) {
        return "";
      }
    }

    @JavascriptInterface
    public String aesDec(String cipherText, String key, String ivhex) {
      return "";
    }

    @JavascriptInterface
    public String vidEncode(String vid, String k1, String k2) {
      return "";
    }

    // ---------------------- Player extras ----------------------

    @JavascriptInterface
    public void setStreamType(int type, int clean) {
      viewPrefs.edit().putInt("stream_type", type).apply();
    }

    @JavascriptInterface
    public void setStreamServer(int mirror, int clean) {
      viewPrefs.edit().putInt("stream_server", mirror).apply();
    }

    @JavascriptInterface
    public int getStreamType() {
      return viewPrefs.getInt("stream_type", 0);
    }

    @JavascriptInterface
    public void videoTracks() {}

    @JavascriptInterface
    public void videoAudioTrack(String id, boolean updatenow) {
      preferredAudioLang = id == null ? "" : id;
      activity.runOnUiThread(() -> applyAudioSelectionOnUi(null));
    }

    @JavascriptInterface
    public void videoTrackQuality(int id, boolean updatenow) {}

    @JavascriptInterface
    public void videoSetSpeed(float speed) {
      activity.runOnUiThread(() -> {
        try {
          if (videoPlayer != null && videoSupportSpeed()) {
            videoPlayer.setPlaybackParameters(new androidx.media3.common.PlaybackParameters(speed));
          }
        } catch (Throwable ignored) {}
      });
    }

    @JavascriptInterface
    public boolean videoSupportSpeed() {
      return Build.VERSION.SDK_INT > Build.VERSION_CODES.O;
    }

    @JavascriptInterface
    public void videoSetScale(int type) {}

    @JavascriptInterface
    public void videoSetMeta(String title, String artist, String poster) {}

    @JavascriptInterface
    public void videoHaveNP(boolean next, boolean prev) {}

    @JavascriptInterface
    public void playNextMeta(String title, String desc, String poster, String uri,
        String tip, int sd) {}

    @JavascriptInterface
    public void playNextPos(int pos, int duration) {}

    @JavascriptInterface
    public void playNextClear() {}

    @JavascriptInterface
    public void playNextRegister() {}

    @JavascriptInterface
    public void castConnect() {}

    @JavascriptInterface
    public void castSubtitle(String url) {}

    @JavascriptInterface
    public void castSubtitleIndex(int index) {}

    // ---------------------- Disabled update / provider paths ----------------------

    @JavascriptInterface
    public boolean installApk(String url, boolean isNightly) {
      return false;
    }

    @JavascriptInterface
    public boolean isOnUpdate() {
      return false;
    }

    @JavascriptInterface
    public void checkUpdate() {}

    @JavascriptInterface
    public void malLogin() {}

    @JavascriptInterface
    public boolean getview(String url, int zid) {
      return false;
    }

    @JavascriptInterface
    public void getmp4vid(String url) {}

    @JavascriptInterface
    public void showIme(boolean show) {
      imeVisible = show;
      activity.runOnUiThread(() -> {
        if (!show) {
          hideImeOnUi();
          return;
        }
        try {
          InputMethodManager imm = (InputMethodManager) activity.getSystemService(
              Context.INPUT_METHOD_SERVICE);
          if (imm != null) {
            imm.showSoftInput(webView, 0);
          }
        } catch (Throwable ignored) {}
      });
    }

    @JavascriptInterface
    public void setLandscape(boolean stat) {
      activity.runOnUiThread(() -> {
        try {
          if (stat) {
            activity.setRequestedOrientation(
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE);
          } else {
            activity.setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_USER);
          }
        } catch (Throwable ignored) {}
      });
    }

    @JavascriptInterface
    public void videoSetUrl(String url) {
      if (url == null || url.isEmpty()) {
        activity.runOnUiThread(AnimeView.this::stopPlaybackOnUi);
        return;
      }
      if (!isAllowedVideoUrl(url)) {
        Log.w(TAG, "BLOCKED videoSetUrl");
        return;
      }
      final String safeUrl = url;
      activity.runOnUiThread(() -> startPlaybackOnUi(safeUrl, 0, true));
    }

    @JavascriptInterface
    public void videoPlay(boolean play) {
      activity.runOnUiThread(() -> {
        if (videoPlayer == null || currentVideoUrl.isEmpty()) return;
        try {
          if (play) {
            videoPlayer.play();
          } else {
            videoPlayer.pause();
          }
        } catch (Throwable ignored) {}
      });
    }

    @JavascriptInterface
    public void videoSetPosition(int pos) {
      final int target = Math.max(0, pos);
      activity.runOnUiThread(() -> {
        if (videoPlayer == null || currentVideoUrl.isEmpty()) return;
        try {
          videoPlayer.seekTo(target);
          savedPositionMs = target;
        } catch (Throwable ignored) {}
      });
    }

    @JavascriptInterface
    public boolean videoIsPlaying() {
      return onUiThread(() -> videoPlayer != null
          && !currentVideoUrl.isEmpty()
          && videoPlayer.isPlaying(), false);
    }

    @JavascriptInterface
    public int videoGetPosition() {
      return onUiThread(() -> {
        if (videoPlayer == null || currentVideoUrl.isEmpty()) return 0;
        long pos = videoPlayer.getCurrentPosition();
        if (pos <= 0) return 0;
        return (int) Math.min(Integer.MAX_VALUE, pos);
      }, 0);
    }

    @JavascriptInterface
    public int videoGetDuration() {
      return onUiThread(() -> {
        if (videoPlayer == null || currentVideoUrl.isEmpty()) return -1;
        long dur = videoPlayer.getDuration();
        if (dur <= 0) return -1;
        return (int) Math.min(Integer.MAX_VALUE, dur);
      }, -1);
    }

    @JavascriptInterface
    public int videoBufferPercent() {
      return onUiThread(() -> {
        if (videoPlayer == null || currentVideoUrl.isEmpty()) return 0;
        return Math.max(0, Math.min(100, videoPlayer.getBufferedPercentage()));
      }, 0);
    }
  }
}
