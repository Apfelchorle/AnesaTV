package com.amarullz.androidtv.animetvjmto;

import android.content.Context;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.webkit.WebView;

import org.json.JSONObject;

import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Bridges AnimeTV's WebView `_JSAPI` to the Rust core on Android.
 *
 * JS calls `_JSAPI.anesaCall(callId, method, paramsJson)` and receives the JSON
 * envelope through `window.__ANESA_CALLBACK(callId, envelopeJson)`. Core events
 * are delivered through `window.__ANESA_EVENT(eventJson)`.
 */
public final class AnesaBridge {
  private static final String TAG = "AnesaBridge";
  private static final ExecutorService executor =
      Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "anesa-call");
        t.setDaemon(true);
        return t;
      });
  private static final Handler mainHandler = new Handler(Looper.getMainLooper());
  private static final AtomicBoolean listenerAttached = new AtomicBoolean(false);

  private static volatile Context appContext;
  private static volatile WebView webView;

  private AnesaBridge() {}

  public static void init(Context context, WebView view) {
    appContext = context.getApplicationContext();
    webView = view;
    if (listenerAttached.compareAndSet(false, true)) {
      AnesaCore.setEventListener(AnesaBridge::dispatchEvent);
    }
  }

  public static void call(String callId, String method, String paramsJson) {
    final Context context = appContext;
    final String safeCallId = callId == null ? "" : callId;
    final String safeMethod = method == null ? "" : method;
    final String safeParams = (paramsJson == null || paramsJson.trim().isEmpty())
        ? "{}" : paramsJson;
    if (context == null) {
      sendCallback(safeCallId, AnesaCore.errorEnvelope("Torrent core is not attached"));
      return;
    }

    executor.execute(() -> {
      String envelope;
      try {
        AnesaTorrentService.start(context);
        AnesaCore.start(context);
        envelope = AnesaCore.call(safeMethod, safeParams);
      } catch (Throwable t) {
        Log.e(TAG, "Torrent call failed: " + safeMethod, t);
        envelope = AnesaCore.errorEnvelope(
            t.getMessage() != null ? t.getMessage() : t.toString());
        try {
          AnesaTorrentService.stop(context);
        } catch (Throwable ignored) {}
      }
      sendCallback(safeCallId, envelope);
    });
  }

  public static void shutdown(Context context) {
    final Context app = context.getApplicationContext();
    executor.execute(() -> {
      try {
        AnesaCore.shutdown();
      } catch (Throwable ignored) {}
      AnesaTorrentService.stop(app);
    });
  }

  private static void sendCallback(String callId, String envelope) {
    final WebView view = webView;
    if (view == null) {
      return;
    }
    final String js = "try{if(window.__ANESA_CALLBACK){window.__ANESA_CALLBACK("
        + JSONObject.quote(callId) + "," + JSONObject.quote(envelope) + ");}}catch(e){}";
    mainHandler.post(() -> {
      try {
        view.evaluateJavascript(js, null);
      } catch (Throwable ignored) {}
    });
  }

  private static void dispatchEvent(String eventJson) {
    final WebView view = webView;
    if (view == null) {
      return;
    }
    final String js = "try{if(window.__ANESA_EVENT){window.__ANESA_EVENT("
        + JSONObject.quote(eventJson) + ");}}catch(e){}";
    mainHandler.post(() -> {
      try {
        view.evaluateJavascript(js, null);
      } catch (Throwable ignored) {}
    });
  }
}
