package dev.accord;

import android.app.job.JobInfo;
import android.app.job.JobParameters;
import android.app.job.JobScheduler;
import android.app.job.JobService;
import android.content.ComponentName;
import android.content.Context;

/**
 * Runs once the device is online again after going offline: starts Accord's backend if it
 * isn't running and gives the send queues time to deliver messages written while offline.
 * (JobScheduler is the framework equivalent of WorkManager's network-constrained work.)
 */
public class SendQueueJob extends JobService {
    private static final int JOB_ID = 0x5e9d;

    /** Resume every account's send queue and wait (≤ ~25 s) for it to drain. */
    static native boolean nativeFlush();

    public static void schedule(Context ctx) {
        JobScheduler js = ctx.getSystemService(JobScheduler.class);
        if (js == null) return;
        JobInfo job = new JobInfo.Builder(JOB_ID, new ComponentName(ctx, SendQueueJob.class))
                .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                .build();
        js.schedule(job);
    }

    @Override
    public boolean onStartJob(final JobParameters params) {
        if (!Headless.ensureStarted(this)) return false;
        new Thread(() -> {
            try {
                nativeFlush();
            } catch (UnsatisfiedLinkError ignored) {
            } finally {
                jobFinished(params, false);
            }
        }, "accord-send-queue").start();
        return true;
    }

    @Override
    public boolean onStopJob(JobParameters params) {
        return false;
    }
}
