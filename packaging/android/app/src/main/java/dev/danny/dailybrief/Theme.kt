package dev.danny.dailybrief

import android.os.Build
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext

private val Dark = darkColorScheme(
    primary = Color(0xFFD9B8F0),
    onPrimary = Color(0xFF3D1C56),
    secondary = Color(0xFFCFC0E8),
    background = Color(0xFF1D1B1E),
    surface = Color(0xFF1D1B1E),
)

/** Always dark, like the brief itself, whatever the phone is set to. */
@Composable
fun DailyBriefTheme(content: @Composable () -> Unit) {
    val colors = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
        dynamicDarkColorScheme(LocalContext.current)
    } else {
        Dark
    }
    MaterialTheme(colorScheme = colors, content = content)
}
