package com.polyframe.player

import android.app.Activity
import android.app.PictureInPictureParams
import android.app.UiModeManager
import android.content.ClipData
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.provider.Settings
import android.util.Rational
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.InputMethodManager
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.FrameLayout
import androidx.core.content.FileProvider
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.Tracks
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.hls.HlsMediaSource
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.ui.AspectRatioFrameLayout
import androidx.media3.ui.PlayerView
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import org.json.JSONArray
import org.json.JSONTokener
import java.io.File
import java.util.concurrent.Executors

@InvokeArg
class RectArgs {
    var x: Double = 0.0
    var y: Double = 0.0
    var w: Double = 0.0
    var h: Double = 0.0
    var dpr: Double = 0.0
}

@InvokeArg
class LoadArgs {
    var url: String = ""
    var startAt: Double? = null
    var title: String? = null
    var prefer: String? = null
}

@InvokeArg
class SeekArgs {
    var seconds: Double = 0.0
}

@InvokeArg
class SpeedArgs {
    var rate: Double = 1.0
}

@InvokeArg
class VolumeArgs {
    var volume: Double = 1.0
    var muted: Boolean = false
}

@InvokeArg
class TrackArgs {
    var kind: String = ""
    var id: String = ""
}

@InvokeArg
class OrientationArgs {
    var mode: String = "auto"
}

@InvokeArg
class KeepAliveArgs {
    var active: Boolean = false
    var title: String? = null
    var text: String? = null
}

@InvokeArg
class ExportArgs {
    var path: String = ""
    var name: String = ""
}

@InvokeArg
class InstallArgs {
    var path: String = ""
    var openSettings: Boolean = true
}

@InvokeArg
class SniffArgs {
    var url: String = ""
    var timeoutMs: Long = 15000
}

@InvokeArg
class ParseOpenArgs {
    var url: String = ""
}

@TauriPlugin
class PolyframePlugin(private val activity: Activity) : Plugin(activity) {
    companion object {
        @Volatile
        var instance: PolyframePlugin? = null

        @Volatile
        private var pendingWebView: WebView? = null

        fun attachWebView(webView: WebView) {
            pendingWebView = webView
            instance?.webView = webView
            webView.setBackgroundColor(Color.TRANSPARENT)
        }

        private fun mediaScore(raw: String): Int? {
            val path = Uri.parse(raw).path?.lowercase() ?: return null
            return when {
                path.endsWith(".m3u8") -> 0
                path.endsWith(".mp4") -> 1
                path.endsWith(".mpd") -> 2
                path.endsWith(".flv") -> 3
                else -> null
            }
        }
    }

    private val handler = Handler(Looper.getMainLooper())
    private var player: ExoPlayer? = null
    private var playerView: PlayerView? = null
    private var webView: WebView? = pendingWebView
    private var currentRect: RectArgs? = null
    private var inPip = false
    private var attached = false
    private var loadId = 0
    private var seekId = 0
    private var seeking = false
    private var errorText = ""
    private var currentTitle = ""
    private var lastServiceNotice = ""
    private var pumpRunning = false
    private var mediaSession: MediaSession? = null
    private val selectedTracks = mutableMapOf<String, String>()
    private val io = Executors.newSingleThreadExecutor()

    // 嗅探/解析页状态
    private var sniffView: WebView? = null
    private var overlayRoot: FrameLayout? = null

    private val statePump = object : Runnable {
        override fun run() {
            if (!pumpRunning) return
            triggerState()
            handler.postDelayed(this, 250)
        }
    }

    override fun load(webView: WebView) {
        this.webView = webView
        webView.setBackgroundColor(Color.TRANSPARENT)
        instance = this
    }

    override fun onDestroy(activity: androidx.appcompat.app.AppCompatActivity) {
        shutdownPlayer()
        instance = null
        super.onDestroy(activity)
    }

    private fun ui(block: () -> Unit) {
        if (Looper.myLooper() == Looper.getMainLooper()) block() else handler.post(block)
    }

    private fun contentRoot(): ViewGroup {
        return activity.findViewById<ViewGroup>(android.R.id.content)
    }

    // ---- Player 生命周期 ----

    private fun ensurePlayer(): ExoPlayer {
        player?.let { return it }
        val exo = ExoPlayer.Builder(activity).build()
        exo.setAudioAttributes(
            AudioAttributes.Builder()
                .setUsage(C.USAGE_MEDIA)
                .setContentType(C.AUDIO_CONTENT_TYPE_MOVIE)
                .build(),
            true
        )
        exo.addListener(object : Player.Listener {
            override fun onPlaybackStateChanged(state: Int) {
                if (state == Player.STATE_READY || state == Player.STATE_ENDED || state == Player.STATE_IDLE) {
                    seeking = false
                }
                if (state == Player.STATE_READY) errorText = ""
                updateMediaSession()
                updatePlaybackService()
                triggerState()
            }

            override fun onIsPlayingChanged(isPlaying: Boolean) {
                updateMediaSession()
                updatePlaybackService()
                triggerState()
            }

            override fun onTracksChanged(tracks: Tracks) {
                triggerState()
            }

            override fun onPlayerError(error: PlaybackException) {
                val detail = error.cause?.message ?: error.message ?: "播放器错误"
                errorText = "${error.errorCodeName}：$detail"
                seeking = false
                updateMediaSession()
                updatePlaybackService()
                triggerState()
            }

            override fun onPositionDiscontinuity(
                oldPosition: Player.PositionInfo,
                newPosition: Player.PositionInfo,
                reason: Int
            ) {
                if (reason == Player.DISCONTINUITY_REASON_SEEK) seeking = false
                triggerState()
            }
        })
        player = exo
        return exo
    }

    private fun ensurePlayerView() {
        if (playerView != null) return
        val exo = ensurePlayer()
        val view = PlayerView(activity)
        view.player = exo
        view.useController = false
        view.resizeMode = AspectRatioFrameLayout.RESIZE_MODE_FIT
        view.setShutterBackgroundColor(Color.TRANSPARENT)
        view.setKeepContentOnPlayerReset(true)
        view.setBackgroundColor(Color.BLACK)
        contentRoot().setBackgroundColor(Color.BLACK)
        val lp = FrameLayout.LayoutParams(1, 1).apply {
            gravity = Gravity.TOP or Gravity.START
        }
        contentRoot().addView(view, 0, lp)
        view.visibility = View.GONE
        playerView = view
    }

    private fun applyRect(rect: RectArgs) {
        val view = playerView ?: return
        if (inPip) return
        val density = if (rect.dpr > 0.05) rect.dpr.toFloat() else activity.resources.displayMetrics.density
        // 内容根容器可能带系统栏内边距；WebView 与 PlayerView 同为它的子视图，位置要按内边距内的坐标对齐
        val host = contentRoot()
        val baseX = (webView?.left ?: 0) - host.paddingLeft
        val baseY = (webView?.top ?: 0) - host.paddingTop
        val x = (rect.x * density).toInt() + baseX
        val y = (rect.y * density).toInt() + baseY
        val w = (rect.w * density).toInt().coerceAtLeast(1)
        val h = (rect.h * density).toInt().coerceAtLeast(1)
        view.layoutParams = FrameLayout.LayoutParams(w, h).apply {
            gravity = Gravity.TOP or Gravity.START
            setMargins(x, y, 0, 0)
        }
        if (attached) view.visibility = View.VISIBLE
    }

    fun onPipChanged(pip: Boolean) {
        inPip = pip
        val wv = webView
        val view = playerView
        if (pip) {
            wv?.visibility = View.INVISIBLE
            view?.layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT
            )
            view?.visibility = View.VISIBLE
        } else {
            wv?.visibility = View.VISIBLE
            currentRect?.let { applyRect(it) }
        }
        triggerObject("pip") { JSObject().put("inPip", pip) }
    }

    private fun startPump() {
        pumpRunning = true
        handler.removeCallbacks(statePump)
        handler.post(statePump)
    }

    private fun stopPump() {
        pumpRunning = false
        handler.removeCallbacks(statePump)
    }

    private fun shutdownPlayer() {
        stopPump()
        try {
            playbackServiceStop()
            mediaSession?.isActive = false
            mediaSession?.release()
            mediaSession = null
            player?.release()
            player = null
            playerView?.let { (it.parent as? ViewGroup)?.removeView(it) }
            playerView = null
        } catch (_: Exception) {
        }
    }

    private fun triggerState() {
        trigger("state", buildState())
    }

    private fun triggerObject(event: String, payload: JSObject) {
        trigger(event, payload)
    }

    private fun buildState(): JSObject {
        val p = player
        val obj = JSObject()
        if (p == null) {
            obj.put("playing", false)
            obj.put("paused", true)
            obj.put("buffering", false)
            obj.put("timePos", 0.0)
            obj.put("duration", 0.0)
            obj.put("bufferedPos", 0.0)
            obj.put("eof", false)
            obj.put("seeking", false)
            obj.put("loadId", loadId)
            obj.put("seekId", seekId)
            obj.put("speed", 1.0)
            obj.put("tracks", JSONArray())
            return obj
        }
        val state = p.playbackState
        val ready = state == Player.STATE_READY
        val ended = state == Player.STATE_ENDED
        obj.put("playing", ready && p.playWhenReady)
        obj.put("paused", !p.playWhenReady)
        obj.put("buffering", state == Player.STATE_BUFFERING)
        obj.put("timePos", p.currentPosition.coerceAtLeast(0L) / 1000.0)
        val dur = p.duration
        obj.put("duration", if (dur == C.TIME_UNSET || dur < 0) 0.0 else dur / 1000.0)
        obj.put("bufferedPos", p.bufferedPosition.coerceAtLeast(0L) / 1000.0)
        obj.put("eof", ended)
        obj.put("seeking", seeking)
        obj.put("loadId", loadId)
        obj.put("seekId", seekId)
        obj.put("speed", p.playbackParameters.speed.toDouble())
        obj.put("tracks", buildTracks(p))
        if (errorText.isNotEmpty()) obj.put("error", errorText)
        return obj
    }

    private fun buildTracks(p: ExoPlayer): JSONArray {
        val arr = JSONArray()
        val groups = p.currentTracks.groups
        for (gi in 0 until groups.size) {
            val group = groups[gi]
            val kind = when (group.type) {
                C.TRACK_TYPE_VIDEO -> "video"
                C.TRACK_TYPE_AUDIO -> "audio"
                C.TRACK_TYPE_TEXT -> "text"
                else -> continue
            }
            val count = group.length
            for (ti in 0 until count) {
                val fmt = group.getTrackFormat(ti)
                val id = "$gi:$ti"
                val label = when (kind) {
                    "video" -> {
                        val height = fmt.height
                        if (height > 0) {
                            val base = "${height}p"
                            if (fmt.bitrate > 0) "$base · ${fmt.bitrate / 1000}kbps" else base
                        } else {
                            fmt.label ?: "视频 ${ti + 1}"
                        }
                    }
                    "audio" -> {
                        fmt.label ?: listOfNotNull(
                            fmt.language,
                            if (fmt.channelCount > 0) "${fmt.channelCount}声道" else null
                        ).joinToString(" ").ifEmpty { "音轨 ${ti + 1}" }
                    }
                    else -> fmt.label ?: fmt.language ?: "字幕 ${ti + 1}"
                }
                val override = selectedTracks[kind]
                val selected = if (override != null) override == id else (group.isSelected && count == 1)
                arr.put(
                    JSObject()
                        .put("id", id)
                        .put("kind", kind)
                        .put("label", label)
                        .put("selected", selected)
                )
            }
        }
        return arr
    }

    // ---- 媒体会话 / 通知栏 ----

    private fun ensureMediaSession() {
        if (mediaSession != null) return
        val session = MediaSession(activity, "PolyframePlayback")
        session.setCallback(object : MediaSession.Callback() {
            override fun onPlay() {
                player?.play()
            }

            override fun onPause() {
                player?.pause()
            }

            override fun onSeekTo(pos: Long) {
                seekId++
                seeking = true
                player?.seekTo(pos)
                triggerState()
            }

            override fun onSkipToNext() {
                dispatchRemote("next")
            }

            override fun onSkipToPrevious() {
                dispatchRemote("prev")
            }

            override fun onStop() {
                dispatchRemote("stop")
            }
        }, handler)
        session.isActive = true
        mediaSession = session
    }

    fun sessionToken(): MediaSession.Token? = mediaSession?.sessionToken

    private fun updateMediaSession() {
        val p = player ?: return
        ensureMediaSession()
        val session = mediaSession ?: return
        val dur = if (p.duration == C.TIME_UNSET || p.duration < 0) 0L else p.duration
        val meta = MediaMetadata.Builder()
            .putString(MediaMetadata.METADATA_KEY_TITLE, currentTitle.ifEmpty { "聚影播放器" })
            .putString(MediaMetadata.METADATA_KEY_ARTIST, "聚影播放器")
            .putLong(MediaMetadata.METADATA_KEY_DURATION, dur)
            .build()
        session.setMetadata(meta)
        val state = when {
            p.playbackState == Player.STATE_ENDED || p.playbackState == Player.STATE_IDLE -> PlaybackState.STATE_STOPPED
            p.playWhenReady && p.playbackState == Player.STATE_READY -> PlaybackState.STATE_PLAYING
            p.playWhenReady -> PlaybackState.STATE_BUFFERING
            else -> PlaybackState.STATE_PAUSED
        }
        val speed = if (state == PlaybackState.STATE_PLAYING) p.playbackParameters.speed else 0f
        val actions = PlaybackState.ACTION_PLAY or
            PlaybackState.ACTION_PAUSE or
            PlaybackState.ACTION_PLAY_PAUSE or
            PlaybackState.ACTION_SEEK_TO or
            PlaybackState.ACTION_SKIP_TO_NEXT or
            PlaybackState.ACTION_SKIP_TO_PREVIOUS or
            PlaybackState.ACTION_STOP
        session.setPlaybackState(
            PlaybackState.Builder()
                .setActions(actions)
                .setState(state, p.currentPosition.coerceAtLeast(0L), speed)
                .build()
        )
    }

    private fun updatePlaybackService() {
        val p = player ?: return
        val playing = p.playWhenReady && p.playbackState != Player.STATE_ENDED
        val key = "${currentTitle}|$playing"
        if (key == lastServiceNotice) return
        lastServiceNotice = key
        try {
            PlaybackService.update(activity, currentTitle.ifEmpty { "聚影播放器" }, "聚影播放器", playing)
        } catch (_: Exception) {
        }
    }

    private fun playbackServiceStop() {
        lastServiceNotice = ""
        try {
            PlaybackService.stop(activity)
        } catch (_: Exception) {
        }
    }

    fun currentTitle(): String = currentTitle

    fun isPlayingNow(): Boolean {
        val p = player ?: return false
        return p.playWhenReady && p.playbackState == Player.STATE_READY
    }

    fun toggleFromNotification() {
        ui {
            val p = player ?: return@ui
            if (p.playWhenReady) p.pause() else p.play()
            updateMediaSession()
            updatePlaybackService()
            triggerState()
        }
    }

    fun stopFromNotification() {
        ui { dispatchRemote("stop") }
    }

    fun dispatchRemote(action: String) {
        trigger("remote", JSObject().put("action", action))
    }

    /** P76：电视/投影遥控器按键转发给 JS 空间导航（MainActivity.dispatchKeyEvent 调用） */
    fun dispatchRemoteKey(key: String, repeat: Int) {
        val wv = webView ?: return
        val script =
            "window.dispatchEvent(new CustomEvent('pf-remote',{detail:{key:'$key',repeat:$repeat}}))"
        ui { wv.evaluateJavascript(script, null) }
    }

    // ---- 暴露给 JS 的命令 ----

    @Command
    fun tvInfo(invoke: Invoke) {
        val pm = activity.packageManager
        val uiMode = (activity.getSystemService(Context.UI_MODE_SERVICE) as UiModeManager).currentModeType
        val hasTouch = pm.hasSystemFeature(PackageManager.FEATURE_TOUCHSCREEN)
        val tv = uiMode == Configuration.UI_MODE_TYPE_TELEVISION || !hasTouch
        val wvPkg = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) WebView.getCurrentWebViewPackage() else null
        val info = JSObject()
        info.put("tv", tv)
        info.put("hasTouch", hasTouch)
        info.put("sdkInt", Build.VERSION.SDK_INT)
        info.put("model", Build.MODEL ?: "")
        info.put("abi", Build.SUPPORTED_ABIS.joinToString(","))
        info.put("webview", wvPkg?.versionName ?: "")
        invoke.resolve(info)
    }

    @Command
    fun showKeyboard(invoke: Invoke) {
        ui {
            val wv = webView
            if (wv != null) {
                wv.requestFocus()
                val imm = activity.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
                imm.showSoftInput(wv, InputMethodManager.SHOW_IMPLICIT)
            }
            invoke.resolve()
        }
    }

    @Command
    fun playerAttach(invoke: Invoke) {
        val rect = invoke.parseArgs(RectArgs::class.java)
        ui {
            currentRect = rect
            ensurePlayerView()
            attached = true
            applyRect(rect)
            playerView?.visibility = View.VISIBLE
            invoke.resolve()
        }
    }

    @Command
    fun playerDetach(invoke: Invoke) {
        ui {
            attached = false
            stopPump()
            playerView?.visibility = View.GONE
            invoke.resolve()
        }
    }

    @Command
    fun playerLoad(invoke: Invoke) {
        val args = invoke.parseArgs(LoadArgs::class.java)
        ui {
            if (args.url.isBlank()) {
                invoke.reject("播放地址为空", null, null as Exception?)
                return@ui
            }
            try {
                val exo = ensurePlayer()
                ensurePlayerView()
                if (currentRect == null) {
                    currentRect = RectArgs().apply {
                        x = 0.0
                        y = 0.0
                        w = activity.resources.displayMetrics.widthPixels.toDouble() / activity.resources.displayMetrics.density
                        h = activity.resources.displayMetrics.heightPixels.toDouble() / activity.resources.displayMetrics.density
                        dpr = activity.resources.displayMetrics.density.toDouble()
                    }
                }
                attached = true
                playerView?.visibility = View.VISIBLE
                currentRect?.let { applyRect(it) }

                errorText = ""
                seeking = false
                selectedTracks.clear()
                loadId++
                val uri = Uri.parse(args.url.trim())
                val item = MediaItem.Builder()
                    .setUri(uri)
                    .setMediaId("pf-$loadId")
                    .build()
                val lower = args.url.lowercase()
                val forceHls = args.prefer == "hls"
                val isHls = forceHls || lower.contains(".m3u8") || lower.contains("/m3u8/")
                val source: MediaSource = if (isHls) {
                    // P61-D：局域网加速/源站抖动时单分片回源可能超过默认 8s 读取超时，
                    // 适当放宽连接/读取超时，避免被 ExoPlayer 直接判失败回退 hls.js。
                    HlsMediaSource.Factory(
                        DefaultHttpDataSource.Factory()
                            .setAllowCrossProtocolRedirects(true)
                            .setUserAgent("PolyFrame-Player")
                            .setConnectTimeoutMs(15_000)
                            .setReadTimeoutMs(30_000)
                    ).setAllowChunklessPreparation(true).createMediaSource(item)
                } else {
                    DefaultMediaSourceFactory(activity).createMediaSource(item)
                }
                val startMs = ((args.startAt ?: 0.0) * 1000.0).toLong().coerceAtLeast(0L)
                exo.setMediaSource(source, startMs)
                exo.prepare()
                exo.playWhenReady = true
                currentTitle = args.title ?: ""
                ensureMediaSession()
                updateMediaSession()
                updatePlaybackService()
                startPump()
                triggerState()
                invoke.resolve()
            } catch (e: Exception) {
                invoke.reject(e.message ?: "加载播放地址失败", null, e)
            }
        }
    }

    @Command
    fun playerPlay(invoke: Invoke) {
        ui {
            player?.play()
            updateMediaSession()
            updatePlaybackService()
            triggerState()
            invoke.resolve()
        }
    }

    @Command
    fun playerPause(invoke: Invoke) {
        ui {
            player?.pause()
            updateMediaSession()
            updatePlaybackService()
            triggerState()
            invoke.resolve()
        }
    }

    @Command
    fun playerSeek(invoke: Invoke) {
        val args = invoke.parseArgs(SeekArgs::class.java)
        ui {
            val p = player
            if (p != null) {
                seekId++
                seeking = true
                p.seekTo((args.seconds * 1000.0).toLong().coerceAtLeast(0L))
                triggerState()
            }
            invoke.resolve()
        }
    }

    @Command
    fun playerSetSpeed(invoke: Invoke) {
        val args = invoke.parseArgs(SpeedArgs::class.java)
        ui {
            player?.setPlaybackSpeed(args.rate.toFloat())
            updateMediaSession()
            triggerState()
            invoke.resolve()
        }
    }

    @Command
    fun playerSetVolume(invoke: Invoke) {
        val args = invoke.parseArgs(VolumeArgs::class.java)
        ui {
            player?.volume = if (args.muted) 0f else args.volume.toFloat().coerceIn(0f, 1f)
            invoke.resolve()
        }
    }

    @Command
    fun playerSelectTrack(invoke: Invoke) {
        val args = invoke.parseArgs(TrackArgs::class.java)
        ui {
            val p = player
            if (p != null) {
                val trackType = when (args.kind) {
                    "video" -> C.TRACK_TYPE_VIDEO
                    "audio" -> C.TRACK_TYPE_AUDIO
                    else -> C.TRACK_TYPE_TEXT
                }
                val builder = p.trackSelectionParameters.buildUpon().clearOverridesOfType(trackType)
                if (args.id == "auto" || args.id.isEmpty()) {
                    selectedTracks.remove(args.kind)
                } else {
                    val parts = args.id.split(":")
                    val gi = parts.getOrNull(0)?.toIntOrNull()
                    val ti = parts.getOrNull(1)?.toIntOrNull()
                    val groups = p.currentTracks.groups
                    if (gi != null && ti != null && gi in 0 until groups.size) {
                        val group = groups[gi]
                        if (ti in 0 until group.length) {
                            builder.setOverrideForType(
                                TrackSelectionOverride(group.mediaTrackGroup, ti)
                            )
                            selectedTracks[args.kind] = args.id
                        }
                    }
                }
                p.trackSelectionParameters = builder.build()
                triggerState()
            }
            invoke.resolve()
        }
    }

    @Command
    fun playerStop(invoke: Invoke) {
        ui {
            stopPump()
            try {
                player?.let {
                    it.stop()
                    it.clearMediaItems()
                }
            } catch (_: Exception) {
            }
            currentTitle = ""
            errorText = ""
            seeking = false
            playbackServiceStop()
            mediaSession?.isActive = false
            triggerState()
            invoke.resolve()
        }
    }

    @Command
    fun enterPip(invoke: Invoke) {
        ui {
            val ok = try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                    activity.packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)
                ) {
                    val params = PictureInPictureParams.Builder()
                        .setAspectRatio(Rational(16, 9))
                        .build()
                    activity.enterPictureInPictureMode(params)
                } else {
                    false
                }
            } catch (_: Exception) {
                false
            }
            invoke.resolveObject(ok)
        }
    }

    @Command
    fun setOrientation(invoke: Invoke) {
        val args = invoke.parseArgs(OrientationArgs::class.java)
        ui {
            activity.requestedOrientation = when (args.mode) {
                "landscape" -> ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                "portrait" -> ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
                else -> ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            }
            invoke.resolve()
        }
    }

    @Command
    fun moveToBack(invoke: Invoke) {
        ui {
            activity.moveTaskToBack(true)
            invoke.resolve()
        }
    }

    @Command
    fun keepAlive(invoke: Invoke) {
        val args = invoke.parseArgs(KeepAliveArgs::class.java)
        ui {
            try {
                if (args.active) {
                    KeepAliveService.start(activity, args.title ?: "聚影播放器", args.text ?: "后台缓存中")
                } else {
                    KeepAliveService.stop(activity)
                }
            } catch (_: Exception) {
            }
            invoke.resolve()
        }
    }

    // ---- 导出到系统媒体库 ----

    @Command
    fun exportMediaStore(invoke: Invoke) {
        val args = invoke.parseArgs(ExportArgs::class.java)
        io.execute {
            try {
                val src = File(args.path)
                if (!src.isFile) throw IllegalStateException("导出临时文件不存在")
                val name = args.name.ifBlank { src.name }
                val lower = name.lowercase()
                val isVideo = lower.endsWith(".mp4") || lower.endsWith(".mkv") || lower.endsWith(".ts") ||
                    lower.endsWith(".webm") || lower.endsWith(".m4v") || lower.endsWith(".mov")
                val mime = when {
                    lower.endsWith(".mp4") || lower.endsWith(".m4v") -> "video/mp4"
                    lower.endsWith(".mkv") -> "video/x-matroska"
                    lower.endsWith(".ts") -> "video/mp2t"
                    lower.endsWith(".webm") -> "video/webm"
                    lower.endsWith(".mov") -> "video/quicktime"
                    else -> "application/octet-stream"
                }
                val resolver = activity.contentResolver
                val values = ContentValues().apply {
                    put(MediaStore.MediaColumns.DISPLAY_NAME, name)
                    put(MediaStore.MediaColumns.MIME_TYPE, mime)
                    put(MediaStore.MediaColumns.IS_PENDING, 1)
                }
                val collection: Uri
                val relative: String
                if (isVideo) {
                    collection = MediaStore.Video.Media.EXTERNAL_CONTENT_URI
                    relative = Environment.DIRECTORY_MOVIES + "/PolyFrame"
                    values.put(MediaStore.MediaColumns.RELATIVE_PATH, relative)
                } else {
                    collection = MediaStore.Downloads.EXTERNAL_CONTENT_URI
                    relative = Environment.DIRECTORY_DOWNLOADS + "/PolyFrame"
                    values.put(MediaStore.MediaColumns.RELATIVE_PATH, relative)
                }
                val uri = resolver.insert(collection, values) ?: throw IllegalStateException("写入系统媒体库失败")
                resolver.openOutputStream(uri)?.use { out ->
                    src.inputStream().use { input -> input.copyTo(out) }
                } ?: throw IllegalStateException("无法打开媒体库输出流")
                val done = ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }
                resolver.update(uri, done, null, null)
                src.delete()
                val result = JSObject()
                    .put("uri", uri.toString())
                    .put("display", "$relative/$name")
                handler.post { invoke.resolve(result) }
            } catch (e: Exception) {
                handler.post { invoke.reject(e.message ?: "导出失败", null, e) }
            }
        }
    }

    // ---- 系统安装器 ----

    private fun openUnknownSourcesSettings() {
        try {
            val settings = Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:${activity.packageName}")
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            activity.startActivity(settings)
        } catch (_: Exception) {
            openAppDetailsSettings()
        }
    }

    private fun openAppDetailsSettings() {
        try {
            val details = Intent(
                Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.parse("package:${activity.packageName}")
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            activity.startActivity(details)
        } catch (_: Exception) {
        }
    }

    @Command
    fun installApk(invoke: Invoke) {
        val args = invoke.parseArgs(InstallArgs::class.java)
        ui {
            try {
                val file = File(args.path)
                if (!file.isFile) throw IllegalStateException("安装包文件不存在，请重新下载")
                if (!file.canRead()) throw IllegalStateException("无法读取安装包文件，请检查存储权限或重新下载")
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                    !activity.packageManager.canRequestPackageInstalls()
                ) {
                    if (args.openSettings) openUnknownSourcesSettings()
                    invoke.reject(
                        "需要「安装未知应用」权限：请在系统设置中允许本应用安装应用，返回后点击「重新安装」",
                        null,
                        null as Exception?
                    )
                    return@ui
                }
                val uri = try {
                    FileProvider.getUriForFile(activity, "${activity.packageName}.fileprovider", file)
                } catch (e: Exception) {
                    throw IllegalStateException("安装包文件共享失败（${e.message ?: "FileProvider 未配置该路径"}）")
                }
                val intent = Intent(Intent.ACTION_VIEW).apply {
                    setDataAndType(uri, "application/vnd.android.package-archive")
                    // Android 11+ 部分 ROM 只认 ClipData 上的 URI 授权，否则系统安装器读不到安装包
                    clipData = ClipData.newRawUri("apk", uri)
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                // 显式授权给常见系统安装器，兜底部分厂商 ROM 不解析临时 URI 授权的问题
                for (pkg in listOf(
                    "com.android.packageinstaller",
                    "com.google.android.packageinstaller",
                    "com.samsung.android.packageinstaller",
                    "com.miui.packageinstaller",
                    "com.huawei.packageinstaller",
                    "com.coloros.packageinstaller",
                    "com.oplus.packageinstaller",
                    "com.vivo.packageinstaller"
                )) {
                    try {
                        activity.grantUriPermission(pkg, uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    } catch (_: Exception) {
                    }
                }
                activity.startActivity(intent)
                invoke.resolve()
            } catch (e: Exception) {
                invoke.reject(e.message ?: "调起安装器失败", null, e)
            }
        }
    }

    /** 打开与升级相关的系统权限页：未允许「安装未知应用」时优先去开该权限，否则进入应用详情页 */
    @Command
    fun openUpdatePermission(invoke: Invoke) {
        ui {
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                    !activity.packageManager.canRequestPackageInstalls()
                ) {
                    openUnknownSourcesSettings()
                } else {
                    openAppDetailsSettings()
                }
                invoke.resolve()
            } catch (e: Exception) {
                invoke.reject(e.message ?: "打开权限设置失败", null, e)
            }
        }
    }

    // ---- 媒体嗅探（隐藏 WebView，替代桌面 WebView2 嗅探窗口） ----

    private fun extractionScript(): String = """
        (function(){
          try {
            var out = [];
            document.querySelectorAll('video,source,audio').forEach(function(v){
              if (v.currentSrc) out.push(v.currentSrc);
              if (v.src) out.push(v.src);
            });
            performance.getEntriesByType('resource').forEach(function(r){ if (r.name) out.push(r.name); });
            return JSON.stringify(out);
          } catch (e) { return '[]'; }
        })()
    """.trimIndent()

    private fun autoplayScript(): String = """
        (function(){
          try {
            document.querySelectorAll('video').forEach(function(v){
              v.muted = true;
              if (v.play) { v.play().catch(function(){}); }
            });
            if (!window.__pfClicked) {
              var b = document.querySelector('.play-button,.play,[class*=play],[aria-label*=播放],button');
              if (b) { window.__pfClicked = true; try { b.click(); } catch (e) {} }
            }
          } catch (e) {}
        })()
    """.trimIndent()

    private fun addCandidate(list: MutableList<String>, raw: String?) {
        if (raw.isNullOrBlank()) return
        val url = raw.trim().replace("\\u0026", "&")
        if (!url.startsWith("http")) return
        if (mediaScore(url) == null) return
        synchronized(list) {
            if (!list.contains(url)) list.add(url)
        }
    }

    private fun evalExtract(view: WebView, onUrls: (List<String>) -> Unit) {
        view.evaluateJavascript(extractionScript()) { value ->
            if (value.isNullOrBlank() || value == "null") {
                onUrls(emptyList())
                return@evaluateJavascript
            }
            try {
                val inner = JSONTokener(value).nextValue()
                val text = inner as? String ?: value
                val arr = JSONArray(text)
                val urls = ArrayList<String>()
                for (i in 0 until arr.length()) {
                    val u = arr.optString(i, "")
                    if (u.isNotEmpty()) urls.add(u)
                }
                onUrls(urls)
            } catch (_: Exception) {
                onUrls(emptyList())
            }
        }
    }

    @Command
    fun sniffPage(invoke: Invoke) {
        val args = invoke.parseArgs(SniffArgs::class.java)
        ui {
            if (args.url.isBlank()) {
                invoke.reject("请输入页面地址", null, null as Exception?)
                return@ui
            }
            if (sniffView != null) {
                try {
                    contentRoot().removeView(sniffView)
                    sniffView?.destroy()
                } catch (_: Exception) {
                }
                sniffView = null
            }
            val begin = System.currentTimeMillis()
            val limit = begin + args.timeoutMs.coerceIn(1000L, 45000L)
            var deadline = limit
            var firstAt = 0L
            var finished = false
            var lastTick = 0L
            val candidates = mutableListOf<String>()

            val view = WebView(activity)
            sniffView = view
            view.setBackgroundColor(Color.TRANSPARENT)
            view.settings.javaScriptEnabled = true
            view.settings.domStorageEnabled = true
            view.settings.mediaPlaybackRequiresUserGesture = false
            view.settings.mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
            view.settings.loadsImagesAutomatically = false
            val lp = FrameLayout.LayoutParams(2, 2).apply { gravity = Gravity.BOTTOM or Gravity.END }
            view.alpha = 0f
            contentRoot().addView(view, lp)

            lateinit var tick: Runnable
            val finish = {
                if (!finished) {
                    finished = true
                    handler.removeCallbacks(tick)
                    try {
                        (view.parent as? ViewGroup)?.removeView(view)
                        view.stopLoading()
                        view.destroy()
                    } catch (_: Exception) {
                    }
                    if (sniffView === view) sniffView = null
                    val sorted = synchronized(candidates) {
                        candidates.sortedBy { mediaScore(it) ?: 9 }.toList()
                    }
                    val result = JSObject()
                    result.put("ok", sorted.isNotEmpty())
                    if (sorted.isNotEmpty()) result.put("playUrl", sorted.first())
                    val arr = JSONArray()
                    sorted.forEach { arr.put(it) }
                    result.put("candidates", arr)
                    result.put("ms", System.currentTimeMillis() - begin)
                    if (sorted.isEmpty()) result.put("error", "未捕获到可播放的媒体请求")
                    invoke.resolve(result)
                }
            }

            view.webViewClient = object : WebViewClient() {
                override fun shouldInterceptRequest(
                    webView: WebView,
                    request: WebResourceRequest
                ): android.webkit.WebResourceResponse? {
                    val u = request.url?.toString()
                    if (!u.isNullOrEmpty() && mediaScore(u) != null) {
                        val before = synchronized(candidates) { candidates.size }
                        synchronized(candidates) {
                            if (!candidates.contains(u)) candidates.add(u)
                        }
                        if (firstAt == 0L) firstAt = System.currentTimeMillis()
                        if (synchronized(candidates) { candidates.size } > before) {
                            // 继续等待后续候选，但最多再等 1.8s
                        }
                    }
                    return super.shouldInterceptRequest(webView, request)
                }

                override fun onPageFinished(view: WebView, url: String) {
                    view.evaluateJavascript(autoplayScript(), null)
                }
            }

            tick = object : Runnable {
                override fun run() {
                    if (finished) return
                    val now = System.currentTimeMillis()
                    if (now - lastTick >= 450) {
                        lastTick = now
                        try {
                            view.evaluateJavascript(autoplayScript(), null)
                            evalExtract(view) { urls ->
                                for (u in urls) {
                                    if (mediaScore(u) != null) {
                                        val sizeBefore = synchronized(candidates) { candidates.size }
                                        synchronized(candidates) {
                                            if (!candidates.contains(u)) candidates.add(u)
                                        }
                                        if (firstAt == 0L && synchronized(candidates) { candidates.size } > sizeBefore) {
                                            firstAt = System.currentTimeMillis()
                                        }
                                    }
                                }
                            }
                        } catch (_: Exception) {
                        }
                    }
                    val effectiveDeadline = if (firstAt > 0) minOf(limit, firstAt + 1800L) else limit
                    if (now >= effectiveDeadline) {
                        finish()
                        return
                    }
                    handler.postDelayed(this, 200)
                }
            }
            handler.postDelayed(tick, 200)
            view.loadUrl(args.url)
        }
    }

    // ---- 应用内解析页（覆盖式 WebView，捕获到媒体地址后自动交回 JS 播放） ----

    private fun closeOverlay() {
        val root = overlayRoot ?: return
        overlayRoot = null
        try {
            (root.parent as? ViewGroup)?.removeView(root)
        } catch (_: Exception) {
        }
    }

    @Command
    fun parseOpen(invoke: Invoke) {
        val args = invoke.parseArgs(ParseOpenArgs::class.java)
        ui {
            val url = args.url.trim()
            if (url.isBlank() || !(url.startsWith("http://") || url.startsWith("https://"))) {
                invoke.reject("仅支持打开 http(s) 链接", null, null as Exception?)
                return@ui
            }
            closeOverlay()
            val root = FrameLayout(activity)
            root.setBackgroundColor(Color.BLACK)
            val web = WebView(activity)
            web.settings.javaScriptEnabled = true
            web.settings.domStorageEnabled = true
            web.settings.mediaPlaybackRequiresUserGesture = false
            web.settings.mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
            val density = activity.resources.displayMetrics.density
            val topPx = (56 * density).toInt()
            root.addView(
                web,
                FrameLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.MATCH_PARENT
                ).apply { topMargin = 0 }
            )
            val close = Button(activity)
            close.text = "关闭"
            close.textSize = 14f
            close.setOnClickListener {
                closeOverlay()
            }
            root.addView(
                close,
                FrameLayout.LayoutParams(
                    (72 * density).toInt(),
                    (38 * density).toInt()
                ).apply {
                    gravity = Gravity.TOP or Gravity.START
                    setMargins((12 * density).toInt(), topPx, 0, 0)
                }
            )
            val content = contentRoot()
            content.addView(
                root,
                FrameLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.MATCH_PARENT
                )
            )
            overlayRoot = root
            var sent = false
            fun report(urlFound: String) {
                if (sent) return
                sent = true
                handler.post {
                    closeOverlay()
                    trigger("parseUrl", JSObject().put("url", urlFound))
                }
            }
            web.webViewClient = object : WebViewClient() {
                override fun shouldInterceptRequest(
                    webView: WebView,
                    request: WebResourceRequest
                ): android.webkit.WebResourceResponse? {
                    val u = request.url?.toString()
                    if (!u.isNullOrEmpty() && mediaScore(u) != null) report(u)
                    return super.shouldInterceptRequest(webView, request)
                }

                override fun onPageFinished(view: WebView, pageUrl: String) {
                    view.evaluateJavascript(autoplayScript(), null)
                    evalExtract(view) { urls ->
                        urls.firstOrNull { mediaScore(it) != null }?.let { report(it) }
                    }
                }
            }
            web.loadUrl(url)
            invoke.resolve(JSObject().put("ok", true))
        }
    }
}
