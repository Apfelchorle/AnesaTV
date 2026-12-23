package com.amarullz.androidtv.animetvjmto;

import android.content.Context;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.webkit.WebView;

import org.json.JSONObject;

import java.util.Arrays;
import java.util.Collections;
import java.util.HashSet;
import java.util.Set;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Bridges AnimeTV's WebView `_JSAPI` to the Rust core on Android.
 *
 * JS calls `_JSAPI.anesaCall(callId, method, paramsJson)` and receives the JSON
 * envelope through `window.__ANESA_CALLBACK(callId, envelopeJson)`. Core events
 * are delivered through `window.__ANESA_EVENT(eventJson)`.
 */
public final class AnesaBridge {
  private static final String TAG = "AnesaBridge";
  private static final int MAX_PARAMS_BYTES = 1024 * 1024;
  private static final int MAX_PENDING_CALLS = 64;
  private static final int MAX_CALL_ID_LENGTH = 128;

  /** Same torrent-core surface exposed to the Electron renderer. */
  private static final Set<String> ALLOWED_METHODS =
      Collections.unmodifiableSet(new HashSet<>(Arrays.asList(
          "status",
          "get_settings",
          "update_settings",
          "set_doh",
          "set_download_dir",
          "add_torrent",
          "discover_search",
          "discover_match",
          "torrent_active",
          "torrent_library",
          "torrent_cached",
          "torrent_info",
          "torrent_file_info",
          "torrent_protocol_status",
          "torrent_rescan",
          "torrent_remove_background",
          "torrent_delete",
          "torrent_check_available_space",
          "torrent_check_incoming_connections",
          "torrent_tracks",
          "torrent_subtitles",
          "proxy_fetch"
      )));

  private static final AtomicInteger threadSeq = new AtomicInteger(1);
  private static final ExecutorService executor = buildExecutor();
  private static final Handler mainHandler = new Handler(Looper.getMainLooper());
  private static final AtomicBoolean listenerAttached = new AtomicBoolean(false);

  private static ExecutorService buildExecutor() {
    ThreadPoolExecutor pool = new ThreadPoolExecutor(
        2,
        6,
        30L,
        TimeUnit.SECONDS,
        new ArrayBlockingQueue<>(MAX_PENDING_CALLS),
        r -> {
          Thread t = new Thread(r, "anesa-call-" + threadSeq.getAndIncrement());
          t.setDaemon(true);
          return t;
        });
    pool.allowCoreThreadTimeOut(true);
    return pool;
  }

  /* Guards the WebView attachment, stream port and call lifecycle. */
  private static final Object stateLock = new Object();
  private static Context appContext;
  private static WebView webView;
  private static int streamPort = 0;
  private static boolean shuttingDown = false;
  private static int lifecycleGeneration = 0;
  private static int activeCalls = 0;

  private AnesaBridge() {}

  /** Loopback port advertised by the currently running torrent backend. */
  public static int getStreamPort() {
    return streamPort;
  }

  private static void noteEnvelope(String method, String envelope) {
    if (!"status".equals(method)) return;
    int port = 0;
    if (envelope != null) {
      try {
        JSONObject obj = new JSONObject(envelope);
        if (obj.optBoolean("ok", false)) {
          JSONObject value = obj.optJSONObject("value");
          if (value != null) {
            port = value.optInt("streamPort", 0);
          }
        }
      } catch (Throwable ignored) {}
    }
    streamPort = (port > 0 && port <= 65535) ? port : 0;
  }

  public static void init(Context context, WebView view) {
    if (context == null || view == null) return;
    synchronized (stateLock) {
      appContext = context.getApplicationContext();
      webView = view;
      shuttingDown = false;
      lifecycleGeneration++;
      stateLock.notifyAll();
    }
    if (listenerAttached.compareAndSet(false, true)) {
      AnesaCore.setEventListener(AnesaBridge::dispatchEvent);
    }
  }

  public static void detach(WebView view) {
    synchronized (stateLock) {
      if (webView == view) {
        webView = null;
      }
    }
  }

  public static void call(String callId, String method, String paramsJson) {
    final String safeCallId = callId == null ? "" : callId;
    final String safeMethod = method == null ? "" : method;
    if (safeCallId.length() > MAX_CALL_ID_LENGTH) {
      return;
    }
    if (!ALLOWED_METHODS.contains(safeMethod)) {
      sendCallback(safeCallId, AnesaCore.errorEnvelope(
          "Torrent method not allowed: " + safeMethod));
      return;
    }

    final String safeParams;
    if (paramsJson == null || paramsJson.trim().isEmpty()) {
      safeParams = "{}";
    } else if (paramsJson.length() > MAX_PARAMS_BYTES) {
      sendCallback(safeCallId, AnesaCore.errorEnvelope("Torrent params too large"));
      return;
    } else {
      try {
        safeParams = new JSONObject(paramsJson).toString();
      } catch (Throwable t) {
        sendCallback(safeCallId, AnesaCore.errorEnvelope("Invalid torrent params"));
        return;
      }
    }

    final Context context;
    final int generation;
    synchronized (stateLock) {
      if (shuttingDown || webView == null || appContext == null) {
        sendCallback(safeCallId, AnesaCore.errorEnvelope(
            "Torrent core is not attached"));
        return;
      }
      context = appContext;
      generation = lifecycleGeneration;
      activeCalls++;
    }

    try {
      executor.execute(() -> {
        String envelope = null;
        try {
          boolean ready = false;
          synchronized (stateLock) {
            if (!shuttingDown && generation == lifecycleGeneration) {
              try {
                AnesaTorrentService.start(context);
                AnesaCore.start(context);
                ready = true;
              } catch (Throwable t) {
                Log.e(TAG, "Torrent start failed: " + safeMethod, t);
                envelope = AnesaCore.errorEnvelope(
                    t.getMessage() != null ? t.getMessage() : t.toString());
                try {
                  AnesaTorrentService.stop(context);
                } catch (Throwable ignored) {}
              }
            } else {
              envelope = AnesaCore.errorEnvelope("Torrent core is not running");
            }
          }
          if (envelope == null && ready) {
            try {
              envelope = AnesaCore.call(safeMethod, safeParams);
            } catch (Throwable t) {
              Log.e(TAG, "Torrent call failed: " + safeMethod, t);
              envelope = AnesaCore.errorEnvelope(
                  t.getMessage() != null ? t.getMessage() : t.toString());
              try {
                AnesaTorrentService.stop(context);
              } catch (Throwable ignored) {}
            }
          }
        } finally {
          finishCall();
        }
        if (envelope == null) {
          envelope = AnesaCore.errorEnvelope("Torrent core is not running");
        }
        if ("status".equals(safeMethod)) {
          synchronized (stateLock) {
            if (!shuttingDown && generation == lifecycleGeneration) {
              noteEnvelope(safeMethod, envelope);
            }
          }
        }
        sendCallbackForGeneration(safeCallId, envelope, generation);
      });
    } catch (RejectedExecutionException e) {
      finishCall();
      sendCallbackForGeneration(safeCallId,
          AnesaCore.errorEnvelope("Torrent core is busy"), generation);
    }
  }

  /**
   * Synchronous core call for the WebView request interceptor.
   *
   * Runs on the WebView's background interceptor thread and returns the raw
   * JSON envelope. Only allowlisted methods are reachable, and the same
   * core lifecycle/shutdown coordination as {@link #call} applies.
   */
  public static String rpcBlocking(String method, String paramsJson) {
    final String safeMethod = method == null ? "" : method;
    if (!ALLOWED_METHODS.contains(safeMethod)) {
      return AnesaCore.errorEnvelope("Torrent method not allowed: " + safeMethod);
    }

    final String safeParams;
    if (paramsJson == null || paramsJson.trim().isEmpty()) {
      safeParams = "{}";
    } else if (paramsJson.length() > MAX_PARAMS_BYTES) {
      return AnesaCore.errorEnvelope("Torrent params too large");
    } else {
      try {
        safeParams = new JSONObject(paramsJson).toString();
      } catch (Throwable t) {
        return AnesaCore.errorEnvelope("Invalid torrent params");
      }
    }

    final Context context;
    final int generation;
    synchronized (stateLock) {
      if (shuttingDown || appContext == null) {
        return AnesaCore.errorEnvelope("Torrent core is not attached");
      }
      context = appContext;
      generation = lifecycleGeneration;
      activeCalls++;
    }

    try {
      synchronized (stateLock) {
        if (shuttingDown || generation != lifecycleGeneration) {
          return AnesaCore.errorEnvelope("Torrent core is not running");
        }
        try {
          AnesaTorrentService.start(context);
          AnesaCore.start(context);
        } catch (Throwable t) {
          Log.e(TAG, "Torrent start failed: " + safeMethod, t);
          try {
            AnesaTorrentService.stop(context);
          } catch (Throwable ignored) {}
          return AnesaCore.errorEnvelope(
              t.getMessage() != null ? t.getMessage() : t.toString());
        }
      }
      return AnesaCore.call(safeMethod, safeParams);
    } finally {
      finishCall();
    }
  }

  private static void finishCall() {
    synchronized (stateLock) {
      if (activeCalls > 0) activeCalls--;
      stateLock.notifyAll();
    }
  }

  public static void shutdown(Context context) {
    if (context == null) return;
    final Context app = context.getApplicationContext();
    final int shutdownGeneration;
    synchronized (stateLock) {
      webView = null;
      streamPort = 0;
      shuttingDown = true;
      shutdownGeneration = ++lifecycleGeneration;
      stateLock.notifyAll();
    }
    final Runnable task = () -> {
      synchronized (stateLock) {
        while (shutdownGeneration == lifecycleGeneration && activeCalls > 0) {
          try {
            stateLock.wait(100);
          } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            break;
          }
        }
        if (shutdownGeneration != lifecycleGeneration) {
          return;
        }
        streamPort = 0;
        try {
          AnesaCore.shutdown();
        } catch (Throwable ignored) {}
        try {
          AnesaTorrentService.stop(app);
        } catch (Throwable ignored) {}
      }
    };
    try {
      executor.execute(task);
    } catch (RejectedExecutionException e) {
      Thread t = new Thread(task, "anesa-shutdown");
      t.setDaemon(true);
      t.start();
    }
  }

  private static void postCallback(WebView view, int generation, String callId, String envelope) {
    final String js = "try{if(window.__ANESA_CALLBACK){window.__ANESA_CALLBACK("
        + JSONObject.quote(callId) + "," + JSONObject.quote(envelope) + ");}}catch(e){}";
    mainHandler.post(() -> {
      synchronized (stateLock) {
        if (webView != view || shuttingDown || generation != lifecycleGeneration) {
          return;
        }
      }
      try {
        view.evaluateJavascript(js, null);
      } catch (Throwable ignored) {}
    });
  }

  private static void sendCallback(String callId, String envelope) {
    final WebView view;
    final int generation;
    synchronized (stateLock) {
      if (shuttingDown || webView == null) return;
      view = webView;
      generation = lifecycleGeneration;
    }
    postCallback(view, generation, callId, envelope);
  }

  private static void sendCallbackForGeneration(String callId, String envelope, int generation) {
    final WebView view;
    synchronized (stateLock) {
      if (shuttingDown || webView == null || generation != lifecycleGeneration) {
        return;
      }
      view = webView;
    }
    postCallback(view, generation, callId, envelope);
  }

  private static void dispatchEvent(String eventJson) {
    final WebView view;
    final int generation;
    synchronized (stateLock) {
      if (shuttingDown || webView == null) return;
      view = webView;
      generation = lifecycleGeneration;
    }
    final String js = "try{if(window.__ANESA_EVENT){window.__ANESA_EVENT("
        + JSONObject.quote(eventJson) + ");}}catch(e){}";
    mainHandler.post(() -> {
      synchronized (stateLock) {
        if (webView != view || shuttingDown || generation != lifecycleGeneration) {
          return;
        }
      }
      try {
        view.evaluateJavascript(js, null);
      } catch (Throwable ignored) {}
    });
  }
}
