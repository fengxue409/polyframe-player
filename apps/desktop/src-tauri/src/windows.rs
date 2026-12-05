use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{
    webview::NewWindowResponse, AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Url,
    WebviewUrl, WebviewWindow, WebviewWindowBuilder,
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

pub async fn prepare_playback_fullscreen(window: &WebviewWindow) -> Result<bool, String> {
    if !cfg!(windows) || !window.is_maximized().map_err(|err| err.to_string())? {
        return Ok(false);
    }
    // If WS_MAXIMIZE survives the fullscreen transition, Windows limits the client area to the work area.
    window.unmaximize().map_err(|err| err.to_string())?;
    if let Err(err) = wait_for_window_transition(|| window.is_maximized()).await {
        let _ = window.maximize();
        return Err(err);
    }
    Ok(true)
}

pub async fn restore_after_playback_fullscreen(window: &WebviewWindow) -> Result<(), String> {
    // WebView2 leaves DOM fullscreen before Tauri finishes restoring the native window.
    wait_for_window_transition(|| window.is_fullscreen()).await?;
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
    win.on_window_event(move |event| {
        use tauri::WindowEvent::*;
        if matches!(event, Moved(_) | Resized(_) | ScaleFactorChanged { .. }) {
            if !main.is_maximized().unwrap_or(false)
                && !main.is_minimized().unwrap_or(false)
                && !main.is_fullscreen().unwrap_or(false)
            {
                if let Some(bounds) = read_bounds(&main) {
                    *geometry.lock().unwrap() = bounds;
                }
            }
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
