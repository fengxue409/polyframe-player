package com.polyframe.player

import android.Manifest
import android.app.UiModeManager
import android.content.Context
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.view.KeyEvent
import android.view.View
import android.view.WindowInsets
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    applySystemBarInsets()
    if (BuildConfig.DEBUG) {
      WebView.setWebContentsDebuggingEnabled(true)
    }
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
      checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
    ) {
      requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 9001)
    }
  }

  /** Android 15 强制 edge-to-edge：给根内容区补上系统栏/挖孔安全区，避免页面被状态栏与手势条压住 */
  private fun applySystemBarInsets() {
    val content: View = findViewById(android.R.id.content)
    content.setBackgroundColor(Color.parseColor("#111216"))
    content.setOnApplyWindowInsetsListener { view, insets ->
      val left: Int
      val top: Int
      val right: Int
      val bottom: Int
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
        left = bars.left
        top = bars.top
        right = bars.right
        bottom = bars.bottom
      } else {
        left = insets.systemWindowInsetLeft
        top = insets.systemWindowInsetTop
        right = insets.systemWindowInsetRight
        bottom = insets.systemWindowInsetBottom
      }
      view.setPadding(left, top, right, bottom)
      insets
    }
    content.requestApplyInsets()
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    // 播放页需要 WebView 透明，让下层原生 SurfaceView 透出
    webView.setBackgroundColor(Color.TRANSPARENT)
    PolyframePlugin.attachWebView(webView)
  }

  /** P76：电视 / 投影仪（无触摸屏或 TV UI 模式）才接管遥控器方向键 */
  private val tvMode: Boolean by lazy {
    val uiMode = (getSystemService(Context.UI_MODE_SERVICE) as UiModeManager).currentModeType
    uiMode == Configuration.UI_MODE_TYPE_TELEVISION ||
      !packageManager.hasSystemFeature(PackageManager.FEATURE_TOUCHSCREEN)
  }

  /**
   * P76：遥控器方向键/确认键统一转成 `pf-remote` 自定义事件交给 JS 空间导航。
   * 软键盘弹出时让给输入法（否则电视上的屏幕键盘无法用方向键操作）。
   */
  override fun dispatchKeyEvent(event: KeyEvent): Boolean {
    if (tvMode) {
      val key = remoteKey(event.keyCode)
      if (key != null && !isImeVisible()) {
        if (event.action == KeyEvent.ACTION_DOWN) {
          PolyframePlugin.instance?.dispatchRemoteKey(key, event.repeatCount)
        }
        return true
      }
    }
    return super.dispatchKeyEvent(event)
  }

  private fun remoteKey(code: Int): String? = when (code) {
    KeyEvent.KEYCODE_DPAD_UP -> "up"
    KeyEvent.KEYCODE_DPAD_DOWN -> "down"
    KeyEvent.KEYCODE_DPAD_LEFT, KeyEvent.KEYCODE_MEDIA_REWIND -> "left"
    KeyEvent.KEYCODE_DPAD_RIGHT, KeyEvent.KEYCODE_MEDIA_FAST_FORWARD -> "right"
    KeyEvent.KEYCODE_DPAD_CENTER,
    KeyEvent.KEYCODE_ENTER,
    KeyEvent.KEYCODE_NUMPAD_ENTER -> "ok"
    KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE, KeyEvent.KEYCODE_HEADSETHOOK -> "playpause"
    KeyEvent.KEYCODE_MEDIA_PLAY -> "play"
    KeyEvent.KEYCODE_MEDIA_PAUSE -> "pause"
    KeyEvent.KEYCODE_MEDIA_NEXT -> "next"
    KeyEvent.KEYCODE_MEDIA_PREVIOUS -> "prev"
    KeyEvent.KEYCODE_MENU -> "menu"
    else -> null
  }

  /** 输入法是否可见：API 30+ 用 WindowInsets，旧系统按底部 inset 粗判 */
  private fun isImeVisible(): Boolean {
    val insets = window.decorView.rootWindowInsets ?: return false
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
      insets.isVisible(WindowInsets.Type.ime())
    } else {
      val density = resources.displayMetrics.density
      insets.systemWindowInsetBottom > (density * 120).toInt()
    }
  }

  override fun onPictureInPictureModeChanged(
    isInPictureInPictureMode: Boolean,
    newConfig: Configuration
  ) {
    super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
    PolyframePlugin.instance?.onPipChanged(isInPictureInPictureMode)
  }
}
