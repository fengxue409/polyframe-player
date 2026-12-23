use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{
    webview::NewWindowResponse, AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize,
    Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

static NEXT_WINDOW: AtomicUsize = AtomicUsize::new(1);

fn media_page(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|_| "链接无效".to_string())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("只支持 HTTP 或 HTTPS 链接".into());
    }
    Ok(url)
}

pub fn open_parse(app: &AppHandle, raw: &str) -> Result<Value, String> {
    WebviewWindowBuilder::new(
        app,
        format!("parse-{}", NEXT_WINDOW.fetch_add(1, Ordering::Relaxed)),
        WebviewUrl::External(media_page(raw)?),
    )
    .title("播放页")
    .inner_size(1080.0, 720.0)
    .on_navigation(|url| matches!(url.scheme(), "http" | "https"))
    .build()
    .map_err(|err| err.to_string())?;
    Ok(json!({"ok": true}))
}

#[cfg(windows)]
pub async fn sniff(app: &AppHandle, raw: &str, timeout_ms: u64) -> Result<Value, String> {
    use webview2_com::{
        take_pwstr, Microsoft::Web::WebView2::Win32::ICoreWebView2_2,
        WebResourceResponseReceivedEventHandler,
    };
    use windows::core::{w, Interface, PWSTR};

    let url = media_page(raw)?;
    let begin = Instant::now();
    let win = WebviewWindowBuilder::new(app, format!("sniff-{}", NEXT_WINDOW.fetch_add(1, Ordering::Relaxed)),
            WebviewUrl::External(Url::parse("about:blank").unwrap()))
        .title("媒体嗅探")
        .visible(false)
        .skip_taskbar(true)
        .focused(false)
        .additional_browser_args("--autoplay-policy=no-user-gesture-required --disable-background-timer-throttling --disable-renderer-backgrounding")
        .on_navigation(|url| matches!(url.scheme(), "http" | "https" | "about"))
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .initialization_script("addEventListener('DOMContentLoaded', () => { const play = () => document.querySelectorAll('video').forEach(v => { v.muted = true; v.play().catch(() => {}); }); play(); setTimeout(play, 800); setTimeout(play, 2000); });")
        .build().map_err(|err| err.to_string())?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(100);
    let (ready, initialized) = tokio::sync::oneshot::channel();
    let setup = win.with_webview(move |webview| {
        let result = (|| -> windows::core::Result<()> {
            let webview: ICoreWebView2_2 = unsafe { webview.controller().CoreWebView2()?.cast()? };
            let handler =
                WebResourceResponseReceivedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    unsafe {
                        let request = args.Request()?;
                        let mut raw = PWSTR::null();
                        request.Uri(&mut raw)?;
                        let uri = take_pwstr(raw);
                        let response = args.Response()?;
                        let mut status = 0;
                        response.StatusCode(&mut status)?;
                        if !(200..300).contains(&status) {
                            return Ok(());
                        }
                        let headers = response.Headers()?;
                        let mut content_type = PWSTR::null();
                        let content_type = if headers
                            .GetHeader(w!("Content-Type"), &mut content_type)
                            .is_ok()
                        {
                            take_pwstr(content_type).to_ascii_lowercase()
                        } else {
                            String::new()
                        };
                        if media_score(&uri, &content_type).is_some() {
                            let _ = tx.try_send(uri);
                        }
                    }
                    Ok(())
                }));
            unsafe {
                webview.add_WebResourceResponseReceived(&handler, &mut 0)?;
            }
            Ok(())
        })();
        let _ = ready.send(result.map_err(|err| err.to_string()));
    });
    let result = async {
        setup.map_err(|err| err.to_string())?;
        tokio::time::timeout(Duration::from_secs(3), initialized).await.map_err(|_| "WebView 初始化超时")?
            .map_err(|_| "WebView 已关闭")??;
        win.navigate(url).map_err(|err| err.to_string())?;
        let mut candidates = Vec::new();
        let limit = tokio::time::Instant::now() + Duration::from_millis(timeout_ms.clamp(1000, 45000));
        let mut deadline = limit;
        while let Ok(Some(url)) = tokio::time::timeout_at(deadline, rx.recv()).await {
            if !candidates.contains(&url) {
                candidates.push(url);
                if candidates.len() == 1 { deadline = limit.min(tokio::time::Instant::now() + Duration::from_millis(1800)); }
            }
        }
        candidates.sort_by_key(|url| media_score(url, "").unwrap_or(4));
        let play_url = candidates.first();
        Ok(json!({"ok": play_url.is_some(), "playUrl": play_url, "candidates": candidates,
            "ms": begin.elapsed().as_millis(), "error": if play_url.is_none() { Some("未捕获到可播放的媒体请求") } else { None } }))
    }.await;
    let _ = win.destroy();
    result
}

#[cfg(not(windows))]
pub async fn sniff(_: &AppHandle, _: &str, _: u64) -> Result<Value, String> {
    Err("媒体嗅探需要 Windows WebView2".into())
}

#[cfg(windows)]
fn media_score(raw: &str, content_type: &str) -> Option<u8> {
    let url = media_page(raw).ok()?;
    let path = url.path().to_ascii_lowercase();
    if path.ends_with(".m3u8") || content_type.contains("mpegurl") {
        Some(0)
    } else if path.ends_with(".mp4") || content_type.starts_with("video/mp4") {
        Some(1)
    } else if path.ends_with(".mpd") || content_type.contains("dash+xml") {
        Some(2)
    } else if path.ends_with(".flv") || content_type.contains("video/x-flv") {
        Some(3)
    } else {
        None
    }
}

#[derive(Default)]
pub struct Overlay {
    creating: std::sync::atomic::AtomicBool,
    wanted: std::sync::atomic::AtomicBool,
}

impl Overlay {
    pub fn sync(&self, main: &WebviewWindow) {
        let Some(overlay) = main.app_handle().get_webview_window("danmaku") else {
            return;
        };
        if !self.wanted.load(Ordering::Relaxed)
            || main.is_minimized().unwrap_or(false)
            || !main.is_visible().unwrap_or(false)
        {
            let _ = overlay.hide();
        } else if let (Ok(position), Ok(size)) = (main.inner_position(), main.inner_size()) {
            if overlay.outer_position().ok() != Some(position) {
                let _ = overlay.set_position(position);
            }
            if overlay.inner_size().ok() != Some(size) {
                let _ = overlay.set_size(size);
            }
            if !overlay.is_visible().unwrap_or(false) {
                let _ = overlay.show();
            }
        }
    }

    pub fn command(&self, app: &AppHandle, payload: Value) -> Result<(), String> {
        let main = app.get_webview_window("main").ok_or("主窗口未就绪")?;
        match payload["type"].as_str() {
            Some("ready") => {
                let _ = app.emit_to("main", "pf-overlay-ready", ());
            }
            Some(command @ ("ensure" | "show")) => {
                if command == "show" {
                    self.wanted.store(true, Ordering::Relaxed);
                }
                if app.get_webview_window("danmaku").is_none()
                    && !self.creating.swap(true, Ordering::SeqCst)
                {
                    let create = || -> tauri::Result<()> {
                        let builder = WebviewWindowBuilder::new(
                            app,
                            "danmaku",
                            WebviewUrl::App("overlay.html".into()),
                        )
                        .title("PolyFrame 弹幕")
                        .visible(false)
                        .transparent(true)
                        .decorations(false)
                        .shadow(false)
                        .resizable(false)
                        .focusable(false)
                        .focused(false)
                        .skip_taskbar(true);
                        #[cfg(windows)]
                        let builder = builder.owner(&main)?;
                        let overlay = builder.build()?;
                        overlay.set_ignore_cursor_events(true)?;
                        Ok(())
                    };
                    let result = create();
                    self.creating.store(false, Ordering::SeqCst);
                    result.map_err(|err| err.to_string())?;
                }
                self.sync(&main);
            }
            Some("hide") => {
                self.wanted.store(false, Ordering::Relaxed);
                self.sync(&main);
            }
            _ => {
                let _ = app.emit_to("danmaku", "pf-overlay-apply", payload);
            }
        }
        Ok(())
    }
}

/// 小窗允许被关闭的闸门：正常情况下关闭请求先转给主窗口（先换挂 mpv 子窗口再关）。
static MINI_ALLOW_CLOSE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// ---------- 小窗落点记忆（只记「上次在哪块屏」） ----------

const MINI_PLACEMENT_FILE: &str = "mini-window.json";

/// 小窗落点：只存显示器名（Windows 形如 `\\.\DISPLAY2`）。
///
/// 不存具体坐标 —— 用户要的是「下次还落在那块屏的右下角」，屏内位置继续按默认规则算，
/// 这样换分辨率、任务栏改高度都还能落在对的地方。
#[derive(Default, Deserialize, Serialize)]
struct MiniPlacement {
    monitor: Option<String>,
}

fn mini_placement_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    crate::data_root(app)
        .ok()
        .map(|root| root.join(MINI_PLACEMENT_FILE))
}

fn saved_mini_monitor(app: &AppHandle) -> Option<String> {
    let bytes = std::fs::read(mini_placement_path(app)?).ok()?;
    serde_json::from_slice::<MiniPlacement>(&bytes)
        .ok()
        .and_then(|p| p.monitor)
}

fn save_mini_monitor(app: &AppHandle, name: &str) {
    let Some(path) = mini_placement_path(app) else {
        return;
    };
    if let Ok(data) = serde_json::to_vec(&MiniPlacement {
        monitor: Some(name.to_string()),
    }) {
        let _ = std::fs::write(path, data);
    }
}

/// 按显示器名找回那块屏；显示器被拔掉/改名时返回 None，调用方退回默认规则
fn monitor_by_name(win: &WebviewWindow, name: &str) -> Option<tauri::Monitor> {
    win.available_monitors()
        .ok()?
        .into_iter()
        .find(|m| m.name().map(String::as_str) == Some(name))
}

/// 读窗口当前所在屏并落盘（内容没变就不写，拖动过程不会反复刷盘）
fn remember_mini_monitor(app: &AppHandle, win: &WebviewWindow) {
    let Some(name) = win
        .current_monitor()
        .ok()
        .flatten()
        .and_then(|m| m.name().cloned())
    else {
        return;
    };
    if saved_mini_monitor(app).as_deref() == Some(name.as_str()) {
        return;
    }
    save_mini_monitor(app, &name);
}

/// 打开独立小窗（幂等：已存在则前置显示）。
pub fn open_mini(app: &AppHandle) -> Result<Value, String> {
    if let Some(existing) = app.get_webview_window("mini") {
        let _ = existing.unminimize();
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(json!({ "opened": true, "reused": true }));
    }
    let mut builder = WebviewWindowBuilder::new(app, "mini", WebviewUrl::App("mini.html".into()))
        .title("PolyFrame 小窗")
        // 800×450：640×360 时控制条被挤得只剩几十像素轨道，进度条几乎拖不准
        .inner_size(800.0, 450.0)
        .min_inner_size(560.0, 315.0)
        .decorations(false)
        .always_on_top(true)
        .resizable(true)
        .skip_taskbar(false)
        .focused(true)
        .background_color(tauri::window::Color(15, 16, 20, 255))
        .on_navigation(|url| {
            matches!(url.host_str(), Some("tauri.localhost" | "localhost"))
                && (url.scheme() == "tauri" || url.host_str() == Some("tauri.localhost"))
                || cfg!(debug_assertions)
                    && url.origin().ascii_serialization() == "http://127.0.0.1:1420"
        })
        .on_new_window(|_, _| NewWindowResponse::Deny);
    // WebView2 同一 user data 目录下所有窗口的 environment 选项必须完全一致，
    // 否则 CreateCoreWebView2Environment 会返回 ERROR_INVALID_STATE。
    // 所以小窗不能自己写一份浏览器参数，必须照抄主窗口配置。
    if let Some(args) = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .and_then(|w| w.additional_browser_args.clone())
    {
        builder = builder.additional_browser_args(&args);
    }
    let win = builder.build().map_err(|err| err.to_string())?;

    // 位置：上次所在显示器（没记录过则退回小窗自身屏 → 主窗口屏 → 主显示器）的右下角，
    // 完整避开任务栏。
    //
    // 这里必须用窗口**真实外框尺寸**：窗口是按 `inner_size` 建的，若照抄创建配置里的
    // 另一组数字（过去用的是 `min_inner_size` 的 480×300），算出来的右下角会短 160×60，
    // 小窗右/下沿就会顶出主屏、压到右侧或下方的副屏上。
    let saved_monitor = saved_mini_monitor(app);
    let monitor = saved_monitor
        .as_deref()
        .and_then(|name| monitor_by_name(&win, name))
        .or_else(|| win.current_monitor().ok().flatten())
        .or_else(|| {
            app.get_webview_window("main")
                .and_then(|w| w.current_monitor().ok().flatten())
        })
        .or_else(|| win.primary_monitor().ok().flatten());
    if let Some(monitor) = monitor {
        let pos = monitor.position();
        let size = monitor.size();
        let scale = monitor.scale_factor();
        let outer = win.outer_size().unwrap_or_else(|_| {
            PhysicalSize::new((800.0 * scale) as u32, (450.0 * scale) as u32)
        });
        let w = outer.width as i32;
        let h = outer.height as i32;
        let margin = (24.0 * scale) as i32;
        let taskbar = (56.0 * scale) as i32;
        // 右下角对齐后再整体夹进这块显示器，保证不跨到副屏
        let x_max = (pos.x + size.width as i32 - w).max(pos.x);
        let y_max = (pos.y + size.height as i32 - h).max(pos.y);
        let x = (pos.x + size.width as i32 - w - margin).clamp(pos.x, x_max);
        let y = (pos.y + size.height as i32 - h - margin - taskbar).clamp(pos.y, y_max);
        let _ = win.set_position(PhysicalPosition::new(x, y));
        // 首次打开也记一笔：用户没拖动过，下次照旧落在同一块屏
        if let Some(name) = monitor.name() {
            save_mini_monitor(app, name);
        }
    }

    // 关闭一律先回到主窗口：小窗被销毁会连带销毁挂在它下面的 mpv 子窗口，
    // 解码器就彻底失去渲染表面了。所以拦截关闭，交给主窗口先换挂再关。
    let handle = app.clone();
    let moved_win = win.clone();
    win.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            if !MINI_ALLOW_CLOSE.swap(false, Ordering::SeqCst) {
                api.prevent_close();
                let _ = handle.emit_to("main", "pf-mini-close-requested", ());
            }
        }
        WindowEvent::Destroyed => {
            MINI_ALLOW_CLOSE.store(false, Ordering::SeqCst);
            let _ = handle.emit_to("main", "pf-mini-closed", ());
        }
        // 拖到另一块屏后记住它：下次开小窗直接落在那块屏
        WindowEvent::Moved(_) => {
            let handle = handle.clone();
            let window = moved_win.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                remember_mini_monitor(&handle, &window);
            });
        }
        _ => {}
    });
    Ok(json!({ "opened": true }))
}

pub fn close_mini(app: &AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("mini") {
        MINI_ALLOW_CLOSE.store(true, Ordering::SeqCst);
        win.close().map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// 小窗 HWND（mpv 子窗口换挂目标）
pub fn mini_hwnd(app: &AppHandle) -> Result<Value, String> {
    let win = app.get_webview_window("mini").ok_or("小窗未打开")?;
    #[cfg(windows)]
    {
        Ok(json!(win.hwnd().map_err(|err| err.to_string())?.0 as usize))
    }
    #[cfg(not(windows))]
    {
        let _ = win;
        Ok(json!(0))
    }
}

pub fn emit_mini(app: &AppHandle, payload: Value) {
    let _ = app.emit_to("mini", "pf-mini-cmd", payload);
}

/// 应用退出前强制关闭小窗（CloseRequested 的拦截不能挡住进程退出）
pub fn force_close_mini(app: &AppHandle) {
    MINI_ALLOW_CLOSE.store(true, Ordering::SeqCst);
    if let Some(win) = app.get_webview_window("mini") {
        let _ = win.destroy();
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
struct Bounds {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
struct Placement {
    bounds: Bounds,
    maximized: bool,
}

async fn wait_for_window_transition(pending: impl Fn() -> tauri::Result<bool>) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(1);
    while pending().map_err(|err| err.to_string())? {
        if Instant::now() >= deadline {
            return Err("窗口状态切换超时".to_string());
        }
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    Ok(())
}

/// 播放全屏前被临时挪动的窗口位置（见 `prepare_playback_fullscreen`）。
/// 单窗口应用，一份就够：`(还原位置, 目标显示器左上角, 目标显示器尺寸)`。
static FULLSCREEN_ANCHOR: Mutex<Option<(PhysicalPosition<i32>, PhysicalPosition<i32>, PhysicalSize<u32>)>> =
    Mutex::new(None);

pub async fn prepare_playback_fullscreen(window: &WebviewWindow) -> Result<bool, String> {
    if !cfg!(windows) || !window.is_maximized().map_err(|err| err.to_string())? {
        return Ok(false);
    }
    // 先记下当前所在的显示器：unmaximize 会把窗口退回它自己的「还原矩形」，
    // 那个矩形不一定还在这块屏上（跨屏 / 落在主屏）。全屏时 tao 按窗口所在显示器
    // 取边界，窗口在还原矩形上被判到主屏，画面就整个跑到主屏去了。
    let monitor = window.current_monitor().map_err(|err| err.to_string())?;
    // If WS_MAXIMIZE survives the fullscreen transition, Windows limits the client area to the work area.
    window.unmaximize().map_err(|err| err.to_string())?;
    if let Err(err) = wait_for_window_transition(|| window.is_maximized()).await {
        let _ = window.maximize();
        return Err(err);
    }
    if let Some(monitor) = monitor {
        let anchor = *monitor.position();
        let size = *monitor.size();
        // 把窗口挪回原显示器的左上角（只动位置，不动尺寸），让随后的全屏切换落在这块屏上。
        // 还原位置留到退出全屏时写回，用户看到的窗口位置不会因此漂移。
        let restore = window.outer_position().ok();
        *FULLSCREEN_ANCHOR.lock().unwrap() = Some((
            restore.unwrap_or(PhysicalPosition::new(anchor.x, anchor.y)),
            anchor,
            size,
        ));
        let _ = window.set_position(PhysicalPosition::new(anchor.x, anchor.y));
        // 位置是排队到窗口线程执行的：等它真的落地再返回，否则随后的全屏切换
        // 可能先于移动生效，又按旧位置判断显示器。
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            if window
                .outer_position()
                .map(|p| (p.x - anchor.x).abs() <= 2 && (p.y - anchor.y).abs() <= 2)
                .unwrap_or(false)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(16)).await;
        }
    }
    Ok(true)
}

pub async fn restore_after_playback_fullscreen(window: &WebviewWindow) -> Result<(), String> {
    // WebView2 leaves DOM fullscreen before Tauri finishes restoring the native window.
    wait_for_window_transition(|| window.is_fullscreen()).await?;
    let saved = FULLSCREEN_ANCHOR.lock().unwrap().take();
    if let Some((restore, anchor, size)) = saved {
        // 还原矩形若已被挤到别的屏（历史数据/跨屏拖动），先拉回目标显示器再最大化，
        // 否则 maximize 会跟着窗口跑到另一块屏上。
        let inside = restore.x >= anchor.x
            && restore.y >= anchor.y
            && restore.x < anchor.x + size.width as i32
            && restore.y < anchor.y + size.height as i32;
        let target = if inside {
            restore
        } else {
            PhysicalPosition::new(anchor.x + 8, anchor.y + 8)
        };
        let _ = window.set_position(target);
        // 先把窗口挪回原显示器再最大化：maximize 按窗口当前所在屏生效
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            if window
                .outer_position()
                .map(|p| (p.x - target.x).abs() <= 2 && (p.y - target.y).abs() <= 2)
                .unwrap_or(false)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(16)).await;
        }
    }
    window.maximize().map_err(|err| err.to_string())
}

pub fn track_main(win: &WebviewWindow, root: &Path) {
    let path = root.join("tauri-window-state.json");
    let saved = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Placement>(&bytes).ok());
    if let Some(placement) = saved {
        let b = placement.bounds;
        let visible = win
            .available_monitors()
            .unwrap_or_default()
            .iter()
            .any(|m| {
                let p = m.position();
                let s = m.size();
                let (x, y, w, h) = (
                    i64::from(b.x),
                    i64::from(b.y),
                    i64::from(b.width),
                    i64::from(b.height),
                );
                let (mx, my) = (i64::from(p.x), i64::from(p.y));
                (x + w).min(mx + i64::from(s.width)) - x.max(mx) >= 80
                    && (y + h).min(my + i64::from(s.height)) - y.max(my) >= 80
            });
        if visible && (720..=20000).contains(&b.width) && (560..=20000).contains(&b.height) {
            let _ = win.set_size(PhysicalSize::new(b.width, b.height));
            let _ = win.set_position(PhysicalPosition::new(b.x, b.y));
        }
        if placement.maximized {
            let _ = win.maximize();
        }
    }
    let read_bounds = |win: &WebviewWindow| {
        let p = win.outer_position().ok()?;
        let s = win.inner_size().ok()?;
        Some(Bounds {
            x: p.x,
            y: p.y,
            width: s.width,
            height: s.height,
        })
    };
    let start = saved
        .filter(|saved| saved.maximized)
        .map(|saved| saved.bounds)
        .or_else(|| read_bounds(win))
        .unwrap_or_default();
    let geometry = Arc::new(Mutex::new(start));
    let main = win.clone();
    // 几何事件会连发（拖动/最大化过渡）。晚 260ms 再读一次再落库：最大化那一下
    // `Resized` 常常先于 WS_MAXIMIZE 生效，当场读会把「整块屏的矩形」当成还原矩形存下来，
    // 下次启动窗口就跨屏，此时点播放全屏会被判到主屏去。
    let pending = Arc::new(AtomicU64::new(0));
    win.on_window_event(move |event| {
        use tauri::WindowEvent::*;
        if matches!(event, Moved(_) | Resized(_) | ScaleFactorChanged { .. }) {
            let tick = pending.fetch_add(1, Ordering::SeqCst) + 1;
            let window = main.clone();
            let pending = pending.clone();
            let geometry = geometry.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(260)).await;
                // 之后还有事件：交给最后一次
                if pending.load(Ordering::SeqCst) != tick {
                    return;
                }
                if window.is_maximized().unwrap_or(true)
                    || window.is_minimized().unwrap_or(true)
                    || window.is_fullscreen().unwrap_or(true)
                {
                    return;
                }
                if let Some(bounds) = read_bounds(&window) {
                    *geometry.lock().unwrap() = bounds;
                }
            });
            main.state::<Overlay>().sync(&main);
        }
        if matches!(event, CloseRequested { .. }) {
            let placement = Placement {
                bounds: *geometry.lock().unwrap(),
                maximized: main.is_maximized().unwrap_or(false),
            };
            if let Ok(data) = serde_json::to_vec(&placement) {
                let _ = std::fs::write(&path, data);
            }
        }
    });
}
