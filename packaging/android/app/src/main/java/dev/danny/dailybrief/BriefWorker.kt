package dev.danny.dailybrief

import android.content.Context
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import kotlin.coroutines.cancellation.CancellationException

class BriefWorker(
    context: Context,
    params: WorkerParameters,
) : CoroutineWorker(context, params) {

    override suspend fun doWork(): Result {
        val result = try {
            Brief.run(applicationContext)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            // Thrown past this point it would fail the chain and book no next run.
            RunResult(ok = false, error = e.message)
        }
        // Busy (the Refresh button is inside cmd_run right now) and failure both
        // come back on the backoff, and nothing is announced until it is final.
        if (!result.ok && runAttemptCount < RETRIES) return Result.retry()
        Notifications.postResult(applicationContext, result)
        Scheduler.scheduleNext(applicationContext)
        // success even after a failed brief: tomorrow's run is appended to this
        // one, and WorkManager cancels whatever follows a failure.
        return Result.success()
    }

    private companion object {
        const val RETRIES = 3
    }
}
