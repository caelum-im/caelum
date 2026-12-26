// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.app.job.JobInfo;
import android.app.job.JobParameters;
import android.app.job.JobScheduler;
import android.app.job.JobService;
import android.content.ComponentName;
import android.content.Context;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.PersistableBundle;
import android.util.Log;

import java.util.HashMap;
import java.util.Map;

/**
 * Has an account tell its server of its new push endpoint, or that it has
 * none, while the UI does not run. A distributor may change an endpoint at
 * any time, as when it expires, and pushes to the old one then stop
 * arriving. Unlike a push, a new endpoint does not let the app start its
 * foreground service; a job keeps the process running, with the network,
 * until the account is done. After the device started, a job looks for the
 * messages of the time it was off the same way.
 */
public class EndpointJob extends JobService {
    private static final String ACCOUNT = "account";
    private static final String ENDPOINT = "endpoint";
    private static final String P256DH = "p256dh";
    private static final String AUTH = "auth";
    private static final String CATCH_UP = "catch-up";
    /**
     * The longest a job runs. The accounts stop sooner on their own, and
     * end the jobs then, unless the UI took them over.
     */
    private static final long LONGEST = 2 * 60 * 1000;

    /** The jobs running, with the service each runs in. */
    private static final Map<JobParameters, JobService> running = new HashMap<>();

    /**
     * Schedules the job for the account, replacing one not run yet: only
     * the latest endpoint matters.
     */
    static void schedule(
            Context context, String account, String url, String p256dh, String auth) {
        PersistableBundle extras = new PersistableBundle();
        extras.putString(ACCOUNT, account);
        extras.putString(ENDPOINT, url);
        extras.putString(P256DH, p256dh);
        extras.putString(AUTH, auth);
        schedule(context, account.hashCode(), extras);
    }

    /**
     * Schedules the account to notify what came while the device was off:
     * its push server may have dropped the pushes for that since.
     */
    static void scheduleCatchUp(Context context, String account) {
        PersistableBundle extras = new PersistableBundle();
        extras.putString(ACCOUNT, account);
        extras.putInt(CATCH_UP, 1);
        schedule(context, (CATCH_UP + account).hashCode(), extras);
    }

    private static void schedule(Context context, int id, PersistableBundle extras) {
        JobScheduler scheduler = context.getSystemService(JobScheduler.class);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            // Runs at once, unless the app used up its quota for these.
            JobInfo expedited = job(context, id, extras).setExpedited(true).build();
            if (scheduler.schedule(expedited) == JobScheduler.RESULT_SUCCESS) return;
        }
        if (scheduler.schedule(job(context, id, extras).build())
                != JobScheduler.RESULT_SUCCESS) {
            Log.w(BuildConfig.FLAVOR, "cannot schedule running an account in the background");
        }
    }

    private static JobInfo.Builder job(
            Context context, int id, PersistableBundle extras) {
        return new JobInfo.Builder(id,
                new ComponentName(context, EndpointJob.class))
                .setExtras(extras)
                .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY);
    }

    @Override public boolean onStartJob(JobParameters params) {
        synchronized (running) {
            running.put(params, this);
        }
        PersistableBundle extras = params.getExtras();
        String account = extras.getString(ACCOUNT);
        if (extras.getInt(CATCH_UP) != 0) {
            // As a push without content: only to look what waits.
            ConnectionService.wakeNative(this, account, new byte[0]);
        } else {
            ConnectionService.endpointNative(this, account, extras.getString(ENDPOINT),
                    extras.getString(P256DH), extras.getString(AUTH));
        }
        new Handler(Looper.getMainLooper()).postDelayed(() -> finish(params), LONGEST);
        return true;
    }

    @Override public boolean onStopJob(JobParameters params) {
        synchronized (running) {
            running.remove(params);
        }
        // The account may be done; the next endpoint schedules it anew.
        return false;
    }

    @Override public void onNetworkChanged(JobParameters params) {
        // The account reconnects on its own. Android 14 and later call this
        // for jobs that need the network, and log a warning without it.
    }

    /** The accounts running in the background stopped. */
    static void finishAll() {
        synchronized (running) {
            for (Map.Entry<JobParameters, JobService> job : running.entrySet()) {
                job.getValue().jobFinished(job.getKey(), false);
            }
            running.clear();
        }
    }

    private static void finish(JobParameters params) {
        synchronized (running) {
            JobService service = running.remove(params);
            if (service != null) service.jobFinished(params, false);
        }
    }
}
