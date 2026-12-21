package com.amarullz.androidtv.animetvjmto;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;

/**
 * Foreground service keeping the Rust torrent engine alive while AnimeTV
 * streams/downloads in the background. The core itself lives in `AnesaCore`;
 * this service only owns the persistent notification so Android does not kill
 * the process during playback with the screen off.
 */
public class AnesaTorrentService extends Service {
  private static final String CHANNEL_ID = "anesa_torrent";
  private static final int NOTIFICATION_ID = 0x414E4553; // "ANES"

  public static void start(Context context) {
    try {
      Intent intent = new Intent(context, AnesaTorrentService.class);
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
        context.startForegroundService(intent);
      } else {
        context.startService(intent);
      }
    } catch (Throwable ignored) {
      // If the OS refuses a background FGS start the core still works while
      // the activity is in the foreground.
    }
  }

  public static void stop(Context context) {
    try {
      context.stopService(new Intent(context, AnesaTorrentService.class));
    } catch (Throwable ignored) {}
  }

  @Override
  public void onCreate() {
    super.onCreate();
    createChannel();
    Notification notification = buildNotification();
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
      startForeground(
          NOTIFICATION_ID,
          notification,
          ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
    } else {
      startForeground(NOTIFICATION_ID, notification);
    }
  }

  @Override
  public int onStartCommand(Intent intent, int flags, int startId) {
    if (intent != null && "stop".equals(intent.getAction())) {
      stopSelf();
      return START_NOT_STICKY;
    }
    return START_NOT_STICKY;
  }

  @Override
  public void onDestroy() {
    try {
      AnesaCore.shutdown();
    } catch (Throwable ignored) {}
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
      stopForeground(STOP_FOREGROUND_REMOVE);
    } else {
      //noinspection deprecation
      stopForeground(true);
    }
    super.onDestroy();
  }

  @Override
  public IBinder onBind(Intent intent) {
    return null;
  }

  private void createChannel() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
      return;
    }
    NotificationManager manager = getSystemService(NotificationManager.class);
    if (manager == null) {
      return;
    }
    NotificationChannel channel = new NotificationChannel(
        CHANNEL_ID,
        "Torrent streaming",
        NotificationManager.IMPORTANCE_LOW);
    channel.setDescription("Keeps torrent playback and downloads running in the background");
    channel.setShowBadge(false);
    manager.createNotificationChannel(channel);
  }

  private Notification buildNotification() {
    Intent launch = new Intent(this, MainActivity.class);
    launch.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
    int flags = PendingIntent.FLAG_UPDATE_CURRENT;
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
      flags |= PendingIntent.FLAG_IMMUTABLE;
    }
    PendingIntent pending = PendingIntent.getActivity(this, 0, launch, flags);

    Notification.Builder builder = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
        ? new Notification.Builder(this, CHANNEL_ID)
        : new Notification.Builder(this);
    builder
        .setContentTitle("AnimeTV Torrents")
        .setContentText("Streaming or downloading in the background")
        .setSmallIcon(R.mipmap.ic_launcher)
        .setContentIntent(pending)
        .setOngoing(true)
        .setShowWhen(false);
    return builder.build();
  }
}
