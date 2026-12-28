package dev.danny.dailybrief

import android.content.Context
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File

data class BriefStatus(
    val configured: Boolean = false,
    val city: String = "",
    val hasBrief: Boolean = false,
    val latest: String = "",
    val generatedAt: Long = 0L,
)

data class ReadingPreview(
    val title: String = "",
    val summary: String = "",
    val url: String = "",
    val source: String = "",
    val published: String = "",
    val note: String = "",
)

data class ReadingPreviews(
    val date: String = "",
    val paper: ReadingPreview = ReadingPreview(),
    val climate: ReadingPreview = ReadingPreview(),
) {
    companion object {
        fun fromJson(value: JSONObject?): ReadingPreviews {
            fun card(key: String): ReadingPreview {
                val o = value?.optJSONObject(key) ?: return ReadingPreview()
                return ReadingPreview(o.optString("title"), o.optString("summary"),
                    o.optString("url"), o.optString("source"), o.optString("published"), o.optString("note"))
            }
            return ReadingPreviews(value?.optString("date").orEmpty(), card("paper"), card("climate"))
        }
    }
}

/**
 * [busy] is a third state, not a failure: another run already holds the native
 * side's lock, so nothing was generated and nothing went wrong. It arrives with
 * ok=false, so every consumer must test it before deciding "could not generate".
 */
data class RunResult(
    val ok: Boolean,
    val busy: Boolean = false,
    val sections: String = "",
    val latest: String = "",
    val error: String? = null,
    val previews: ReadingPreviews = ReadingPreviews(),
)

/** The Rust library, by the names it exports. See packaging/android/jni. */
private object Native {
    init {
        System.loadLibrary("dailybrief_android")
    }

    @JvmStatic external fun status(home: String): String
    @JvmStatic external fun seedConfig(home: String): Boolean
    @JvmStatic external fun setCity(home: String, city: String): String
    @JvmStatic external fun runBrief(home: String): String
}

/**
 * The bridge to the collectors.
 *
 * Everything behind [Native] is the same Rust the Windows and Linux builds run.
 * Nothing about the brief is reimplemented here -- this object only says where
 * to write and turns the JSON that comes back into Kotlin.
 */
object Brief {

    /** App-private storage: config.json, briefs/ and logs/ live here. */
    fun home(context: Context): String =
        File(context.filesDir, "data").apply { mkdirs() }.absolutePath

    suspend fun status(context: Context): BriefStatus = withContext(Dispatchers.IO) {
        val o = JSONObject(Native.status(home(context)))
        BriefStatus(
            configured = o.optBoolean("configured"),
            city = o.optString("city"),
            hasBrief = o.optBoolean("has_brief"),
            latest = o.optString("latest"),
            generatedAt = (o.optDouble("generated_at", 0.0) * 1000).toLong(),
        )
    }

    /**
     * Creates a config on first launch. It is deliberately empty: the library
     * supplies the feeds, sections and units, so there is only ever one set of
     * defaults across all three platforms.
     */
    suspend fun seedConfig(context: Context): Boolean = withContext(Dispatchers.IO) {
        Native.seedConfig(home(context))
    }

    suspend fun setCity(context: Context, city: String): Unit = withContext(Dispatchers.IO) {
        Native.setCity(home(context), city)
        Unit
    }

    suspend fun run(context: Context): RunResult = withContext(Dispatchers.IO) {
        val o = JSONObject(Native.runBrief(home(context)))
        RunResult(
            ok = o.optBoolean("ok"),
            busy = o.optBoolean("busy"),
            sections = o.optString("sections"),
            latest = o.optString("latest"),
            error = if (o.has("error")) o.optString("error") else null,
            previews = ReadingPreviews.fromJson(o.optJSONObject("previews")),
        )
    }
}
