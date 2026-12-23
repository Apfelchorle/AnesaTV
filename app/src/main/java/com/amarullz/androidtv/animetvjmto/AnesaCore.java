package com.amarullz.androidtv.animetvjmto;

import android.content.Context;
import android.os.Build;
import android.os.Environment;
import android.util.Log;

import java.io.File;

/**
 * Java facade over the Rust `anesa-core` torrent backend (JNI).
 *
 * The native core owns a Tokio runtime, the librqbit engine, the loopback HTTP
 * Range stream server and the shared networking/settings state. Calls are
 * synchronous on the calling (background) thread and return a JSON envelope:
 * `{"ok":true,"value":...}` or `{"ok":false,"error":"..."}`.
 */
public final class AnesaCore {
  private static final String TAG = "AnesaCore";

  private static final String loadError;

  static {
    String err = null;
    try {
      System.loadLibrary("anesa_core");
    } catch (Throwable t) {
      err = t.getMessage() != null ? t.getMessage() : t.toString();
      Log.e(TAG, "Failed to load libanesa_core.so: " + err, t);
    }
    loadError = err;
  }

  public interface EventListener {
    void onEvent(String eventJson);
  }

  private static volatile long handle = 0;
  private static volatile boolean running = false;
  private static Thread eventThread = null;
  private static volatile EventListener eventListener = null;

  private static native void nativeInitTls(Context context);
  private static native long nativeInit(
      String configDir, String dataDir, String downloadDir, String doh);
  private static native String nativeCall(long handle, String method, String paramsJson);
  private static native String nativePollEvent(long handle, int timeoutMs);
  private static native void nativeShutdown(long handle);

  private AnesaCore() {}

  public static synchronized boolean isStarted() {
    return handle != 0 && running;
  }

  public static synchronized void setEventListener(EventListener listener) {
    eventListener = listener;
    if (listener != null && running && handle != 0) {
      ensureEventThread(handle);
    }
  }

  public static synchronized void start(Context context) {
    if (loadError != null) {
      throw new IllegalStateException("Torrent native library unavailable: " + loadError);
    }
    if (running && handle != 0) {
      ensureEventThread(handle);
      return;
    }

    Context app = context.getApplicationContext();
    File filesDir = app.getFilesDir();
    File configDir = new File(filesDir, "anesa/config");
    File dataDir = new File(filesDir, "anesa/data");
    File externalDownloads = null;
    try {
      externalDownloads = app.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS);
    } catch (Exception ignored) {}
    File baseDownloads = externalDownloads != null
        ? externalDownloads
        : new File(filesDir, "downloads");
    File downloadDir = new File(baseDownloads, "AnimeTV");

    if (!configDir.exists() && !configDir.mkdirs()) {
      throw new IllegalStateException("Cannot create config directory: " + configDir);
    }
    if (!dataDir.exists() && !dataDir.mkdirs()) {
      throw new IllegalStateException("Cannot create data directory: " + dataDir);
    }
    if (!downloadDir.exists() && !downloadDir.mkdirs()) {
      throw new IllegalStateException("Cannot create download directory: " + downloadDir);
    }

    try {
      // rustls' Android platform verifier needs the JVM and a Context before
      // the first HTTPS request (including librqbit's tracker client).
      nativeInitTls(app);
    } catch (Throwable t) {
      Log.w(TAG, "TLS verifier initialization failed", t);
    }

    long newHandle = nativeInit(
        configDir.getAbsolutePath(),
        dataDir.getAbsolutePath(),
        downloadDir.getAbsolutePath(),
        "");
    if (newHandle == 0) {
      throw new IllegalStateException("Torrent core failed to initialize");
    }
    handle = newHandle;
    running = true;
    ensureEventThread(newHandle);
  }

  private static void ensureEventThread(long coreHandle) {
    if (eventThread != null && eventThread.isAlive()) {
      return;
    }
    eventThread = new Thread(() -> {
      Log.d(TAG, "Event bridge started");
      while (running) {
        long current = handle;
        if (current == 0) {
          break;
        }
        String event = null;
        try {
          event = nativePollEvent(current, 500);
        } catch (Throwable t) {
          Log.e(TAG, "nativePollEvent failed", t);
          break;
        }
        if (event != null) {
          EventListener listener = eventListener;
          if (listener != null) {
            try {
              listener.onEvent(event);
            } catch (Throwable t) {
              Log.e(TAG, "Event listener failed", t);
            }
          }
        }
      }
      Log.d(TAG, "Event bridge stopped");
    }, "anesa-events");
    eventThread.setDaemon(true);
    eventThread.start();
  }

  /**
   * Run a core method. Returns the JSON envelope.
   *
   * Intentionally does not hold the class monitor across `nativeCall` so slow
   * operations (e.g. incoming-port probe, magnet metadata fetch) cannot block
   * concurrent UI calls or shutdown.
   */
  public static String call(String method, String paramsJson) {
    if (loadError != null) {
      return errorEnvelope("Torrent native library unavailable: " + loadError);
    }
    final long currentHandle;
    synchronized (AnesaCore.class) {
      if (handle == 0 || !running) {
        return "{\"ok\":false,\"error\":\"Torrent core is not running\"}";
      }
      currentHandle = handle;
    }
    try {
      return nativeCall(currentHandle, method, paramsJson == null ? "{}" : paramsJson);
    } catch (Throwable t) {
      Log.e(TAG, "nativeCall failed for " + method, t);
      return errorEnvelope(t.getMessage() != null ? t.getMessage() : t.toString());
    }
  }

  public static synchronized void shutdown() {
    if (handle == 0 && !running) {
      return;
    }
    running = false;
    long oldHandle = handle;
    handle = 0;
    if (oldHandle != 0) {
      try {
        nativeShutdown(oldHandle);
      } catch (Throwable t) {
        Log.e(TAG, "nativeShutdown failed", t);
      }
    }
    Thread thread = eventThread;
    eventThread = null;
    if (thread != null) {
      thread.interrupt();
    }
  }

  public static String errorEnvelope(String message) {
    return "{\"ok\":false,\"error\":" + org.json.JSONObject.quote(
        message == null ? "Unknown error" : message) + "}";
  }
}
