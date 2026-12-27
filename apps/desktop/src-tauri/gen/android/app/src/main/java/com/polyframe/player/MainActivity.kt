package com.polyframe.player

import android.Manifest
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.os.Build
import android.os.Bundle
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

  override fun onPictureInPictureModeChanged(
    isInPictureInPictureMode: Boolean,
    newConfig: Configuration
  ) {
    super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
    PolyframePlugin.instance?.onPipChanged(isInPictureInPictureMode)
  }
}
