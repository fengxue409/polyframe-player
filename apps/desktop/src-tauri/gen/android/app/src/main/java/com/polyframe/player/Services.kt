package com.polyframe.player

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper

/** 播放前台服务 + MediaStyle 通知（控制按钮回到 PolyframePlugin / JS）。 */
class PlaybackService : Service() {
    companion object {
        const val CHANNEL_ID = "pf_playback"
        const val NOTIF_ID = 4101
        private const val ACTION_TOGGLE = "com.polyframe.player.action.PLAYBACK_TOGGLE"
        private const val ACTION_PREV = "com.polyframe.player.action.PLAYBACK_PREV"
        private const val ACTION_NEXT = "com.polyframe.player.action.PLAYBACK_NEXT"
        private const val ACTION_STOP = "com.polyframe.player.action.PLAYBACK_STOP"
        private val mainHandler = Handler(Looper.getMainLooper())
        private var pendingStop: Runnable? = null

        fun update(context: Context, title: String, text: String, playing: Boolean) {
            pendingStop?.let { mainHandler.removeCallbacks(it) }
            pendingStop = null
            val app = context.applicationContext
            val intent = Intent(app, PlaybackService::class.java).apply {
                putExtra("title", title)
                putExtra("text", text)
                putExtra("playing", playing)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                app.startForegroundService(intent)
            } else {
                app.startService(intent)
            }
        }

        /** 延迟停止：避免与刚发起的 startForegroundService 竞态触发系统判罚 */
        fun stop(context: Context) {
            val app = context.applicationContext
            pendingStop?.let { mainHandler.removeCallbacks(it) }
            val action = Runnable {
                pendingStop = null
                try {
                    app.stopService(Intent(app, PlaybackService::class.java))
                } catch (_: Exception) {
                }
            }
            pendingStop = action
            mainHandler.postDelayed(action, 600)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        val nm = getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && nm.getNotificationChannel(CHANNEL_ID) == null) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                "播放控制",
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                setShowBadge(false)
                lockscreenVisibility = Notification.VISIBILITY_PUBLIC
            }
            nm.createNotificationChannel(channel)
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_TOGGLE -> PolyframePlugin.instance?.toggleFromNotification()
            ACTION_PREV -> PolyframePlugin.instance?.dispatchRemote("prev")
            ACTION_NEXT -> PolyframePlugin.instance?.dispatchRemote("next")
            ACTION_STOP -> PolyframePlugin.instance?.dispatchRemote("stop")
        }
        val plugin = PolyframePlugin.instance
        val title = intent?.getStringExtra("title")
            ?: plugin?.currentTitle()?.ifEmpty { null }
            ?: "聚影播放器"
        val text = intent?.getStringExtra("text") ?: "聚影播放器"
        val playing = intent?.getBooleanExtra("playing", plugin?.isPlayingNow() ?: false) ?: false
        val notification = build(title, text, playing)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIF_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
        } else {
            startForeground(NOTIF_ID, notification)
        }
        return START_NOT_STICKY
    }

    private fun actionPending(action: String): PendingIntent {
        val intent = Intent(this, PlaybackService::class.java).setAction(action)
        return PendingIntent.getService(
            this,
            action.hashCode(),
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
    }

    private fun build(title: String, text: String, playing: Boolean): Notification {
        val launch = packageManager.getLaunchIntentForPackage(packageName)
        val contentIntent = launch?.let {
            PendingIntent.getActivity(
                this,
                0,
                it,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
        }
        val builder = Notification.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.ic_media_play)
            .setContentTitle(title)
            .setContentText(text)
            .setContentIntent(contentIntent)
            .setOngoing(playing)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .setCategory(Notification.CATEGORY_TRANSPORT)
            .addAction(
                Notification.Action.Builder(
                    android.R.drawable.ic_media_previous,
                    "上一集",
                    actionPending(ACTION_PREV)
                ).build()
            )
            .addAction(
                Notification.Action.Builder(
                    if (playing) android.R.drawable.ic_media_pause else android.R.drawable.ic_media_play,
                    if (playing) "暂停" else "播放",
                    actionPending(ACTION_TOGGLE)
                ).build()
            )
            .addAction(
                Notification.Action.Builder(
                    android.R.drawable.ic_media_next,
                    "下一集",
                    actionPending(ACTION_NEXT)
                ).build()
            )
            .addAction(
                Notification.Action.Builder(
                    android.R.drawable.ic_menu_close_clear_cancel,
                    "停止",
                    actionPending(ACTION_STOP)
                ).build()
            )
        val token = PolyframePlugin.instance?.sessionToken()
        if (token != null) {
            builder.style = Notification.MediaStyle()
                .setMediaSession(token)
                .setShowActionsInCompactView(0, 1, 2)
        }
        return builder.build()
    }
}

/** 后台缓存保活前台服务（dataSync，避免退后台后任务被冻结/杀掉）。 */
class KeepAliveService : Service() {
    companion object {
        private const val CHANNEL_ID = "pf_cache"
        private const val NOTIF_ID = 4102
        private val mainHandler = Handler(Looper.getMainLooper())
        private var pendingStop: Runnable? = null

        fun start(context: Context, title: String, text: String) {
            pendingStop?.let { mainHandler.removeCallbacks(it) }
            pendingStop = null
            val app = context.applicationContext
            val intent = Intent(app, KeepAliveService::class.java).apply {
                putExtra("title", title)
                putExtra("text", text)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                app.startForegroundService(intent)
            } else {
                app.startService(intent)
            }
        }

        fun stop(context: Context) {
            val app = context.applicationContext
            pendingStop?.let { mainHandler.removeCallbacks(it) }
            val action = Runnable {
                pendingStop = null
                try {
                    app.stopService(Intent(app, KeepAliveService::class.java))
                } catch (_: Exception) {
                }
            }
            pendingStop = action
            mainHandler.postDelayed(action, 1500)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        val nm = getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && nm.getNotificationChannel(CHANNEL_ID) == null) {
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL_ID, "后台缓存", NotificationManager.IMPORTANCE_LOW).apply {
                    setShowBadge(false)
                }
            )
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val title = intent?.getStringExtra("title") ?: "聚影播放器"
        val text = intent?.getStringExtra("text") ?: "正在缓存…"
        val launch = packageManager.getLaunchIntentForPackage(packageName)
        val contentIntent = launch?.let {
            PendingIntent.getActivity(
                this,
                1,
                it,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
        }
        val notification = Notification.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_sys_download)
            .setContentTitle(title)
            .setContentText(text)
            .setContentIntent(contentIntent)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .build()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIF_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        } else {
            startForeground(NOTIF_ID, notification)
        }
        return START_NOT_STICKY
    }
}
