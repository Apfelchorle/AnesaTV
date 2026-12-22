package com.amarullz.androidtv.animetvjmto;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.content.Context;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.graphics.Color;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Looper;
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
import android.widget.FrameLayout;
import android.widget.ImageView;

import androidx.media3.common.MediaItem;
import androidx.media3.common.PlaybackException;
import androidx.media3.common.Player;
import androidx.media3.common.VideoSize;
import androidx.media3.common.util.UnstableApi;
import androidx.media3.exoplayer.ExoPlayer;
import androidx.media3.exoplayer.source.MediaSource;
import androidx.media3.exoplayer.source.ProgressiveMediaSource;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.HashMap;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.Callable;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.regex.Pattern;

/**
 * Torrent-first Android shell.
 *
 * Hosts the bundled `/__view/` UI inside a locked-down WebView. Every request
 * is answered locally from the APK (or rejected); the only remote surface is
 * the Rust torrent backend exposed through {@link AnesaBridge}, with loopback
 * stream playback handled natively by ExoPlayer.
 */
@UnstableApi
public class AnimeView extends WebViewClient {
  private static final String TAG = "ATVLOG-VIEW";
  private static final String ASSET_PREFIX = "/__view/";
  private static final String ASSET_ROOT = "view/";
  private static final long UI_QUERY_TIMEOUT_MS = 2000;

  private static final String MAIN_CSP =
      "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; "
          + "font-src 'self'; media-src 'self' blob:; connect-src 'self'; frame-src 'self'; "
          + "worker-src 'self' blob:; object-src 'none'; base-uri 'none'; form-action 'none'";
  private static final String PLAYER_CSP =
      "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; "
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
  private ExoPlayer videoPlayer;
  public boolean webViewReady = false;

  private String currentVideoUrl = "";
  private long savedPositionMs = 0;
  private boolean savedWasPlaying = false;
  private volatile boolean imeVisible = false;

  @SuppressLint("SetJavaScriptEnabled")
  public AnimeView(Activity mainActivity) {
    activity = mainActivity;

    splash = activity.findViewById(R.id.splash);
    videoLayout = activity.findViewById(R.id.video_layout);
    webView = activity.findViewById(R.id.webview);

    configureWebView(webView);
    webView.addJavascriptInterface(new JSViewApi(), "_JSAPI");
    AnesaBridge.init(activity, webView);
    webView.setWebViewClient(this);

    videoView = new SurfaceView(activity);
    videoView.setLayoutParams(new FrameLayout.LayoutParams(
        FrameLayout.LayoutParams.MATCH_PARENT,
        FrameLayout.LayoutParams.MATCH_PARENT));
    videoLayout.addView(videoView);

    videoPlayer = new ExoPlayer.Builder(activity).build();
    videoPlayer.setVideoSurfaceView(videoView);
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
      public void onVideoSizeChanged(VideoSize videoSize) {
        // SurfaceView is match-parent; ExoPlayer preserves the video aspect ratio.
      }

      @Override
      public void onPlayerError(PlaybackException error) {
        Log.w(TAG, "Playback error: "
            + (error != null ? String.valueOf(error.getErrorCodeName()) : "unknown"));
        notifyMediaState();
      }
    });

    setFullscreen(0);
    webView.loadUrl("https://" + Conf.getDomain() + "/__view/main.html");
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
              "(function(){try{return !!(window.AnesaUI&&window.AnesaUI.onBackPressed"
                  + "&&window.AnesaUI.onBackPressed());}catch(e){return false;}})()",
              value -> {
                if (!"true".equals(value)) {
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

  /** Only the bundled shell document may be navigated to. */
  private static boolean isAllowedNavigation(Uri uri) {
    if (!isAppOrigin(uri)) return false;
    if (uri.getQuery() != null || uri.getFragment() != null) return false;
    String path = uri.getPath();
    return "/__view/main.html".equals(path);
  }

  private static WebResourceResponse notFound() {
    Map<String, String> headers = new HashMap<>();
    headers.put("Cache-Control", "no-store");
    headers.put("X-Content-Type-Options", "nosniff");
    return new WebResourceResponse(
        "text/plain", "utf-8", 404, "Not Found", headers,
        new ByteArrayInputStream(new byte[0]));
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
      String path = uri != null ? uri.getPath() : null;
      String method = request.getMethod();
      if (uri == null || !isAppOrigin(uri) || path == null || !path.startsWith(ASSET_PREFIX)) {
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

  // ------------------------------ JS bridge ------------------------------

  @UnstableApi
  public class JSViewApi {
    @JavascriptInterface
    public void anesaCall(String callId, String method, String paramsJson) {
      AnesaBridge.call(callId, method, paramsJson);
    }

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
