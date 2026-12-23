package com.estrogencat.sunbird;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;
import android.util.Log;

/** Keeps the app running while Sunbird stays connected to Spacebar servers. */
public final class Connection extends Service {
   /** Phoenix deletes channels it doesn't know, but none named like this. */
   private static final String CHANNEL = "fcm_sunbird_connection";
   private static final int ID = 0x5342;

   private PowerManager.WakeLock awake;

   @Override
   public void onCreate() {
      super.onCreate();
      if (!show()) {
         return;
      }
      // Servers want a sign of life every half minute.
      awake = getSystemService(PowerManager.class)
         .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "sunbird:connection");
      awake.acquire();
      Boot.phoenix(this);
   }

   @Override
   public int onStartCommand(Intent intent, int flags, int id) {
      // Android wants this again after every start.
      return show() ? START_STICKY : START_NOT_STICKY;
   }

   @Override
   public void onDestroy() {
      if (awake != null) {
         awake.release();
      }
      super.onDestroy();
   }

   @Override
   public IBinder onBind(Intent intent) {
      return null;
   }

   private boolean show() {
      try {
         startForeground(ID, notification());
         return true;
      } catch (RuntimeException refused) {
         Log.w(Boot.TAG, "Android won't let the app stay connected right now", refused);
         stopSelf();
         return false;
      }
   }

   private Notification notification() {
      Notification.Builder builder;
      if (Build.VERSION.SDK_INT >= 26) {
         NotificationChannel channel =
            new NotificationChannel(CHANNEL, "Sunbird connection", NotificationManager.IMPORTANCE_MIN);
         channel.setShowBadge(false);
         getSystemService(NotificationManager.class).createNotificationChannel(channel);
         builder = new Notification.Builder(this, CHANNEL);
      } else {
         builder = new Notification.Builder(this).setPriority(Notification.PRIORITY_MIN);
      }
      int icon = getResources().getIdentifier("ic_notification_24dp", "drawable", getPackageName());
      builder
         .setSmallIcon(icon != 0 ? icon : android.R.drawable.stat_notify_chat)
         .setContentTitle("Sunbird is connected")
         .setContentText("You'll hear about new messages right away.")
         .setOngoing(true)
         .setShowWhen(false);
      Intent open = getPackageManager().getLaunchIntentForPackage(getPackageName());
      if (open != null) {
         builder.setContentIntent(
            PendingIntent.getActivity(this, ID, open, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT));
      }
      return builder.build();
   }
}
