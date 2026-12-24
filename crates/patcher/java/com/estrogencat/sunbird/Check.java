package com.estrogencat.sunbird;

import android.app.job.JobInfo;
import android.app.job.JobParameters;
import android.app.job.JobScheduler;
import android.app.job.JobService;
import android.content.ComponentName;
import android.content.Context;
import android.util.Log;

/** Has Sunbird look for new messages now and then. */
public final class Check extends JobService {
   private static final int ID = 0x5342;
   private static final long OFTEN = 15 * 60 * 1000;
   /** How long Sunbird may take to come up, in steps of 200 ms. */
   private static final int TRIES = 300;

   /**
    * Set by Sunbird once {@link #look} is in place. Calling it earlier has
    * Android search the library that is just loading, and both then wait for
    * each other for good.
    */
   static volatile boolean ready;

   /** Sunbird calls this. */
   static void schedule(Context context, boolean on) {
      JobScheduler jobs = context.getSystemService(JobScheduler.class);
      if (!on) {
         jobs.cancel(ID);
      } else if (jobs.getPendingJob(ID) == null) {
         jobs.schedule(
            new JobInfo.Builder(ID, new ComponentName(context, Check.class))
               .setPeriodic(OFTEN)
               .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
               .setPersisted(true)
               .build());
      }
   }

   /** Looks through every account and returns once it did. */
   private static native void look();

   @Override
   public boolean onStartJob(final JobParameters job) {
      if (!Boot.phoenix(this)) {
         return false;
      }
      new Thread("sunbird-check") {
         @Override
         public void run() {
            try {
               for (int tries = 0; !ready && tries < TRIES; tries++) {
                  Thread.sleep(200);
               }
               if (ready) {
                  look();
               }
            } catch (InterruptedException | RuntimeException error) {
               Log.w(Boot.TAG, "looking for messages failed", error);
            }
            jobFinished(job, false);
         }
      }.start();
      return true;
   }

   @Override
   public boolean onStopJob(JobParameters job) {
      return true;
   }
}
