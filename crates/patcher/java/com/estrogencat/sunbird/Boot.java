package com.estrogencat.sunbird;

import android.app.Application;
import android.content.Context;
import android.util.Log;

/** Starts Phoenix without its screen, as Discord's own push service does. */
final class Boot {
   static final String TAG = "Sunbird";

   private Boot() {}

   /** Has to run on the main thread. Does nothing when Phoenix runs already. */
   static boolean phoenix(Context context) {
      try {
         Object runs = Class.forName("com.discord.phoenix_launch.PhoenixLaunch")
            .getMethod("runsPhoenixInBackground", Application.class)
            .invoke(null, context.getApplicationContext());
         return Boolean.TRUE.equals(runs);
      } catch (Throwable error) {
         Log.w(TAG, "Phoenix did not start in the background", error);
         return false;
      }
   }
}
