package dev.danny.dailybrief

import android.app.Application

class DailyBriefApp : Application() {

    override fun onCreate() {
        super.onCreate()
        Notifications.createChannel(this)
    }
}
