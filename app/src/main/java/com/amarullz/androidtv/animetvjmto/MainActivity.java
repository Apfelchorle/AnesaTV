package com.amarullz.androidtv.animetvjmto;

import android.app.Activity;
import android.content.Intent;
import android.content.res.Configuration;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Build;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;
import android.view.Display;
import android.view.KeyEvent;
import android.view.Window;
import android.view.WindowManager;

import androidx.annotation.NonNull;

/**
 * Main Activity hosting the TV-style UI and forwarding TV remote keys to the
 * WebView.
 */
public class MainActivity extends Activity {
  private static final String TAG = "ATVLOG";

  public AnimeView aView;
  private MediaSession mSession = null;
  private long lastPlayPause = 0;
  private boolean mediaPlaying = false;
  private long mediaPosition = 0;

  @Override
  public void onConfigurationChanged(@NonNull Configuration newConfig) {
    super.onConfigurationChanged(newConfig);
    if (aView != null) {
      aView.setFullscreen(newConfig.orientation);
    }
  }

  private void initRefreshRate() {
    try {
      if (!getPackageManager().hasSystemFeature(
          android.content.pm.PackageManager.FEATURE_TOUCHSCREEN)) {
        return;
      }
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        Window w = getWindow();
        WindowManager.LayoutParams p = w.getAttributes();
        Display display = getDisplay();
        if (display == null) return;
        Display.Mode[] modes = display.getSupportedModes();
        Display.Mode cmode = display.getMode();
        int maxMode = -1;
        for (Display.Mode m : modes) {
          if (cmode.getPhysicalHeight() == m.getPhysicalHeight()
              && cmode.getPhysicalWidth() == m.getPhysicalWidth()
              && cmode.getRefreshRate() <= m.getRefreshRate()) {
            maxMode = m.getModeId();
          }
        }
        if (maxMode > -1) {
          p.preferredDisplayModeId = maxMode;
          w.setAttributes(p);
        }
      }
    } catch (Throwable ignored) {}
  }

  @Override
  protected void onCreate(Bundle savedInstanceState) {
    super.onCreate(savedInstanceState);
    requestWindowFeature(Window.FEATURE_NO_TITLE);
    getWindow().setFlags(
        WindowManager.LayoutParams.FLAG_FULLSCREEN,
        WindowManager.LayoutParams.FLAG_FULLSCREEN);
    setContentView(R.layout.activity_main);
    initRefreshRate();
    aView = new AnimeView(this);
    initMediaSession();
  }

  @Override
  public void onBackPressed() {
    if (aView != null) {
      aView.handleBack();
    } else {
      super.onBackPressed();
    }
  }

  @Override
  protected void onActivityResult(int requestCode, int resultCode, Intent data) {
    super.onActivityResult(requestCode, resultCode, data);
    if (aView != null) {
      aView.onActivityResult(requestCode, resultCode, data);
    }
  }

  /**
   * Translate Android key codes to the WebView UI's numeric key events.
   * Returns true when the event was consumed by the UI.
   */
  private boolean sendKeyEvent(int code, int evtype) {
    if (aView == null || !aView.webViewReady || aView.isImeVisible()) {
      return false;
    }
    boolean down = (evtype == KeyEvent.ACTION_DOWN);
    boolean send = down;
    int c = 0;
    switch (code) {
      case KeyEvent.KEYCODE_ESCAPE:
        c = 27;
        break;
      case KeyEvent.KEYCODE_DPAD_UP:
        c = 38;
        break;
      case KeyEvent.KEYCODE_DPAD_DOWN:
        c = 40;
        break;
      case KeyEvent.KEYCODE_DPAD_LEFT:
        c = 37;
        break;
      case KeyEvent.KEYCODE_DPAD_RIGHT:
        c = 39;
        break;
      case KeyEvent.KEYCODE_ENTER:
      case KeyEvent.KEYCODE_DPAD_CENTER:
        c = down ? 13 : 1013;
        send = true;
        break;
      case KeyEvent.KEYCODE_CHANNEL_UP:
      case KeyEvent.KEYCODE_PAGE_UP:
        c = 33;
        break;
      case KeyEvent.KEYCODE_CHANNEL_DOWN:
      case KeyEvent.KEYCODE_PAGE_DOWN:
        c = 34;
        break;
      case KeyEvent.KEYCODE_PROG_BLUE:
      case KeyEvent.KEYCODE_F5:
        if (down) {
          aView.reloadView();
        }
        return true;
      case KeyEvent.KEYCODE_MEDIA_PAUSE:
      case KeyEvent.KEYCODE_MEDIA_PLAY:
      case KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE:
        c = 402;
        break;
      case KeyEvent.KEYCODE_MEDIA_STEP_FORWARD:
      case KeyEvent.KEYCODE_MEDIA_SKIP_FORWARD:
      case KeyEvent.KEYCODE_MEDIA_NEXT:
        c = 403;
        break;
      case KeyEvent.KEYCODE_MEDIA_STEP_BACKWARD:
      case KeyEvent.KEYCODE_MEDIA_SKIP_BACKWARD:
      case KeyEvent.KEYCODE_MEDIA_PREVIOUS:
        c = 401;
        break;
      case KeyEvent.KEYCODE_FORWARD_DEL:
        c = 8;
        break;
      case KeyEvent.KEYCODE_INFO:
      case KeyEvent.KEYCODE_F1:
      case KeyEvent.KEYCODE_PROG_RED:
      case KeyEvent.KEYCODE_F10:
      case KeyEvent.KEYCODE_MENU:
        c = 93;
        break;
      default:
        if (code >= KeyEvent.KEYCODE_0 && code <= KeyEvent.KEYCODE_9) {
          c = 48 + (code - KeyEvent.KEYCODE_0);
        }
        break;
    }

    if (c == 402 && send) {
      // Some remotes emit play + play_pause together; debounce the toggle.
      if (lastPlayPause < System.currentTimeMillis()) {
        lastPlayPause = System.currentTimeMillis() + 1100;
      } else {
        send = false;
      }
    }
    if (c > 0) {
      if (send) {
        aView.webView.evaluateJavascript(
            "try{window._KEYEV(" + c + ");}catch(e){}", null);
      }
      return true;
    }
    return false;
  }

  @Override
  public boolean dispatchKeyEvent(KeyEvent event) {
    if (event == null) {
      return super.dispatchKeyEvent(event);
    }
    int code = event.getKeyCode();
    int action = event.getAction();
    if (code == KeyEvent.KEYCODE_BACK) {
      if (action == KeyEvent.ACTION_DOWN) {
        return true;
      }
      if (action == KeyEvent.ACTION_UP) {
        if (aView != null && aView.isImeVisible()) {
          aView.hideIme();
        } else {
          onBackPressed();
        }
        return true;
      }
      return false;
    }
    if ((action == KeyEvent.ACTION_DOWN || action == KeyEvent.ACTION_UP)
        && sendKeyEvent(code, action)) {
      return true;
    }
    return super.dispatchKeyEvent(event);
  }

  @Override
  protected void onStart() {
    super.onStart();
    if (aView != null) {
      aView.onStartPause(true);
    }
  }

  @Override
  protected void onPause() {
    if (aView != null) {
      aView.onStartPause(false);
      // The system hides the soft keyboard when the activity pauses; clear
      // our routing flag and blur the input so keys do not get stuck in IME
      // mode after resume.
      aView.hideIme();
    }
    super.onPause();
  }

  @Override
  protected void onSaveInstanceState(@NonNull Bundle outState) {
    if (aView != null) {
      aView.onSaveRestore(true, outState);
    }
    super.onSaveInstanceState(outState);
  }

  @Override
  protected void onRestoreInstanceState(@NonNull Bundle savedInstanceState) {
    super.onRestoreInstanceState(savedInstanceState);
    if (aView != null) {
      aView.onSaveRestore(false, savedInstanceState);
    }
  }

  @Override
  protected void onDestroy() {
    if (aView != null) {
      aView.release();
    }
    if (mSession != null) {
      try {
        mSession.setActive(false);
        mSession.release();
      } catch (Throwable ignored) {}
      mSession = null;
    }
    if (isFinishing()) {
      AnesaBridge.shutdown(this);
    }
    super.onDestroy();
  }

  /* Media button forwarding and playback state for remotes. */
  private void initMediaSession() {
    try {
      mSession = new MediaSession(this, getPackageName());
      mSession.setFlags(
          MediaSession.FLAG_HANDLES_MEDIA_BUTTONS
              | MediaSession.FLAG_HANDLES_TRANSPORT_CONTROLS);
      mSession.setCallback(new MediaSession.Callback() {
        @Override
        public boolean onMediaButtonEvent(Intent mediaButtonEvent) {
          try {
            if (mediaButtonEvent != null && mediaButtonEvent.getExtras() != null) {
              KeyEvent keyEvent = (KeyEvent) mediaButtonEvent.getExtras().get(
                  Intent.EXTRA_KEY_EVENT);
              if (keyEvent != null
                  && sendKeyEvent(keyEvent.getKeyCode(), keyEvent.getAction())) {
                return true;
              }
            }
          } catch (Throwable ignored) {}
          return super.onMediaButtonEvent(mediaButtonEvent);
        }

        @Override
        public void onPlay() {
          if (aView != null) aView.mediaPlay();
        }

        @Override
        public void onPause() {
          if (aView != null) aView.mediaPause();
        }

        @Override
        public void onStop() {
          if (aView != null) aView.mediaStop();
        }

        @Override
        public void onSeekTo(long pos) {
          if (aView != null) aView.mediaSeekTo(pos);
        }
      });
      mSession.setActive(true);
    } catch (Throwable t) {
      Log.w(TAG, "Media session unavailable");
      mSession = null;
    }
  }

  /** Lightweight playback state for media buttons / TV system UI. */
  public void mediaSetState(boolean playing, long positionMs, long durationMs) {
    mediaPlaying = playing;
    mediaPosition = Math.max(0, positionMs);
    if (mSession == null) {
      return;
    }
    try {
      PlaybackState state = new PlaybackState.Builder()
          .setActions(
              PlaybackState.ACTION_PLAY
                  | PlaybackState.ACTION_PAUSE
                  | PlaybackState.ACTION_PLAY_PAUSE
                  | PlaybackState.ACTION_SEEK_TO
                  | PlaybackState.ACTION_STOP)
          .setState(
              mediaPlaying ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED,
              mediaPosition,
              1f,
              SystemClock.elapsedRealtime())
          .build();
      mSession.setPlaybackState(state);
    } catch (Throwable ignored) {}
  }
}
