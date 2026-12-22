package dev.danny.dailybrief

import android.content.Context
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager
import java.util.Calendar
import java.util.concurrent.TimeUnit

object Scheduler {

    private const val DAILY = "dailybrief-next"

    // Up to 1.6.0 this was periodic work, which runs 24 h after the previous run
    // finished, so one late run moved every later one.
    private const val OLD_PERIODIC = "dailybrief-daily"

    private val network = Constraints.Builder()
        .setRequiredNetworkType(NetworkType.CONNECTED)
        .build()

    /**
     * Runs once a day at about [hour]:00. Each run is a one-off that books the
     * next, so the time is worked out from the clock every day.
     *
     * WorkManager is not an alarm clock -- it batches work and can be minutes
     * late. A brief at 08:04 is fine, and an exact alarm would cost battery.
     */
    fun scheduleDaily(context: Context, hour: Int = 8) =
        // KEEP: this runs on every launch and must not move a pending run.
        enqueue(context, ExistingWorkPolicy.KEEP, hour)

    /** Books the next day's run. Called by the worker as it finishes. */
    fun scheduleNext(context: Context, hour: Int = 8) =
        enqueue(context, ExistingWorkPolicy.APPEND_OR_REPLACE, hour)

    private fun enqueue(context: Context, policy: ExistingWorkPolicy, hour: Int) {
        val request = OneTimeWorkRequestBuilder<BriefWorker>()
            .setConstraints(network)
            .setInitialDelay(millisUntil(hour), TimeUnit.MILLISECONDS)
            .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 15, TimeUnit.MINUTES)
            .build()
        val work = WorkManager.getInstance(context.applicationContext)
        work.cancelUniqueWork(OLD_PERIODIC)
        work.enqueueUniqueWork(DAILY, policy, request)
    }

    private fun millisUntil(hour: Int): Long {
        val now = Calendar.getInstance()
        val target = Calendar.getInstance().apply {
            set(Calendar.HOUR_OF_DAY, hour)
            set(Calendar.MINUTE, 0)
            set(Calendar.SECOND, 0)
            set(Calendar.MILLISECOND, 0)
            if (!after(now)) add(Calendar.DAY_OF_MONTH, 1)
        }
        return target.timeInMillis - now.timeInMillis
    }
}
