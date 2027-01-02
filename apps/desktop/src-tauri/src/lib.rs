mod core;
mod mobile_plugin;
#[cfg(not(windows))]
mod android_update;
#[cfg(windows)]
mod portable_shortcut;
#[cfg(windows)]
mod update;
#[cfg(windows)]
mod windows;

use serde_json::{json, Value};
use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{AppHandle, Manager, WebviewWindow};

use std::time::Duration;
#[cfg(windows)]
use tauri_plugin_dialog::DialogExt;

pub struct Diagnostics {
    path: PathBuf,
    lock: Mutex<()>,
}

impl Diagnostics {
    fn new(root: &Path) -> Self {
        Self {
            path: root
                .join("logs")
                .join(format!("app-{}.log", chrono::Local::now().format("%F"))),
            lock: Mutex::new(()),
        }
    }

    fn write(&self, tag: &str, message: &str) {
        let _lock = self.lock.lock().unwrap();
        if fs::metadata(&self.path).is_ok_and(|stat| stat.len() >= 8 * 1024 * 1024) {
            return;
        }
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let message: String = message.chars().take(4000).collect();
            let _ = writeln!(
                file,
                "{} [{}] {}",
                chrono::Local::now().format("%FT%T%.3f"),
                tag,
                message
            );
        }
    }
}

pub(crate) fn data_root(app: &AppHandle) -> tauri::Result<PathBuf> {
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return Ok(PathBuf::from(local).join("PolyFrame"));
    }
    app.path().app_local_data_dir()
}

fn field<'a>(payload: &'a Value, key: &str) -> &'a str {
    payload[key].as_str().unwrap_or_default()
}

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

/// 交给系统默认浏览器打开链接。
/// 应用是 windows 子系统、本身没有控制台，直接 spawn 的 `cmd` 会自己新建一块黑框，
/// 必须带 CREATE_NO_WINDOW 让它全程隐藏，且不继承父进程的 stdio。
#[cfg(windows)]
fn open_external(url: &str) -> Result<(), String> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    let mut cmd = Command::new("cmd");
    cmd.args(["/C", "start", "", url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x08000000); // CREATE_NO_WINDOW
    cmd.spawn().map(|_| ()).map_err(|err| format!("打开链接失败：{err}"))
}

#[cfg(not(windows))]
fn open_external(_url: &str) -> Result<(), String> {
    Err("当前平台不支持打开外部链接".into())
}

#[cfg(windows)]
async fn export_task(app: &AppHandle, window: WebviewWindow, task: &str) -> Result<Value, String> {
    let core = app.state::<core::Core>();
    let limit = Duration::from_secs(35);
    let info = core
        .request("task.exportInfo", Some(json!({"taskId": task})), limit)
        .await?;
    let ext = info["ext"]
        .as_str()
        .filter(|ext| !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("mp4");
    let list = core
        .request("task.list", None, limit)
        .await
        .unwrap_or_default();
    let title = list["tasks"]
        .as_array()
        .and_then(|tasks| tasks.iter().find(|item| item["id"].as_str() == Some(task)))
        .and_then(|item| item["title"].as_str())
        .unwrap_or("export");
    let title: String = title
        .chars()
        .take(140)
        .map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c })
        .collect();
    let (send, selection) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_parent(&window)
        .set_title("合并导出")
        .set_file_name(format!("{}.{ext}", title.trim()))
        .add_filter(ext.to_ascii_uppercase(), &[ext])
        .save_file(|path| {
            let _ = send.send(path);
        });
    let Some(path) = selection.await.map_err(error)? else {
        return Ok(json!({"canceled": true}));
    };
    let out_path = path.into_path().map_err(error)?;
    let result = core
        .request(
            "task.export",
            Some(json!({"taskId": task, "outPath": out_path})),
            Duration::from_secs(600),
        )
        .await?;
    Ok(
        json!({"canceled":false, "path":result["path"], "bytes":result["bytes"], "segments":result["segments"], "done":info["done"], "total":info["total"]}),
    )
}

#[cfg(windows)]
#[tauri::command]
async fn desktop(
    app: AppHandle,
    window: WebviewWindow,
    action: String,
    payload: Option<Value>,
) -> Result<Value, String> {
    let payload = payload.unwrap_or_default();
    if window.label() == "danmaku" && action == "overlay" && payload["type"] == "ready" {
        app.state::<windows::Overlay>().command(&app, payload)?;
        return Ok(Value::Null);
    }
    if window.label() != "main" {
        return Err("当前窗口无权调用该命令".into());
    }
    let core = app.state::<core::Core>();
    let diag = app.state::<Diagnostics>();
    let updater = app.state::<update::Updater>();
    match action.as_str() {
        "status" => Ok(core.snapshot()),
        "rpc" => {
            let method = field(&payload, "method");
            core.request(
                method,
                payload.get("params").cloned(),
                core::rpc_timeout(method),
            )
            .await
        }
        "native-hwnd" => {
            #[cfg(windows)]
            {
                Ok(json!(window.hwnd().map_err(error)?.0 as usize))
            }
            #[cfg(not(windows))]
            {
                Ok(json!(0))
            }
        }
        "prepare-playback-fullscreen" => Ok(json!(windows::prepare_playback_fullscreen(&window).await?)),
        "restore-after-playback-fullscreen" => {
            windows::restore_after_playback_fullscreen(&window).await?;
            Ok(Value::Null)
        }
        "export" => Ok(export_task(&app, window, field(&payload, "taskId"))
            .await
            .unwrap_or_else(|err| json!({"canceled": true, "error": err}))),
        "sniff" => {
            windows::sniff(
                &app,
                field(&payload, "url"),
                payload["timeoutMs"].as_u64().unwrap_or(15000),
            )
            .await
        }
        "parse-open" => windows::open_parse(&app, field(&payload, "url")),
        "appearance" => {
            use tauri::window::Color;
            let color = if payload["theme"] == "light" {
                Color(244, 243, 240, 255)
            } else {
                Color(17, 18, 22, 255)
            };
            window.set_background_color(Some(color)).map_err(error)?;
            Ok(Value::Null)
        }
        "diag" => {
            diag.write(field(&payload, "tag"), field(&payload, "msg"));
            Ok(Value::Null)
        }
        "diag-path" => Ok(json!(diag.path)),
        "open-log" => Ok(json!(
            diag.path.is_file()
                && std::process::Command::new("explorer.exe")
                    .arg(format!("/select,{}", diag.path.display()))
                    .spawn()
                    .is_ok()
        )),
        "open-url" => {
            let url = field(&payload, "url");
            // 只放行 http(s)，并拒掉空白/引号，避免 cmd 解析出额外参数
            if !(url.starts_with("https://") || url.starts_with("http://"))
                || url.contains(|c: char| c.is_whitespace() || c == '"' || c == '&' || c == '|')
            {
                return Err("仅支持打开 http(s) 链接".into());
            }
            open_external(url)?;
            Ok(json!(true))
        }
        "overlay" => {
            app.state::<windows::Overlay>().command(&app, payload)?;
            Ok(Value::Null)
        }
        // ---- 独立小窗（播放页视频） ----
        "mini-open" => windows::open_mini(&app),
        "mini-close" => {
            windows::close_mini(&app)?;
            Ok(Value::Null)
        }
        "mini-hwnd" => windows::mini_hwnd(&app),
        "mini-emit" => {
            windows::emit_mini(&app, payload.clone());
            Ok(Value::Null)
        }
        "update-state" => Ok(updater.snapshot()),
        "update-check" => Ok(updater.check(&app).await),
        "update-download" => Ok(updater.download(&app, None).await),
        "update-pause" => Ok(updater.pause(&app)),
        "update-install" => Ok(updater.install(&app, false).await),
        "update-config" => updater.configure(&app, payload),
        "update-history" => Ok(json!(updater.history(&app).await?)),
        "update-version" => Ok(updater.download(&app, Some(field(&payload, "tag"))).await),
        "update-test" => Ok(json!(updater.probe().await?)),
        "update-restore" => Ok(updater.install(&app, true).await),
        "update-dir" => Ok(json!(updater.open_dir())),
        _ => Err("未知桌面命令".into()),
    }
}

/// P60 Android（及非 Windows 宿主）：桌面专属能力在此降级为安全空实现，
/// 主链路只保留进程内内核的 status/rpc/诊断；播放器与系统能力由 Kotlin 插件在 P1 接入。
#[cfg(not(windows))]
#[tauri::command]
async fn desktop(
    app: AppHandle,
    window: WebviewWindow,
    action: String,
    payload: Option<Value>,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("当前窗口无权调用该命令".into());
    }
    let payload = payload.unwrap_or_default();
    let core = app.state::<core::Core>();
    let diag = app.state::<Diagnostics>();
    match action.as_str() {
        "status" => Ok(core.snapshot()),
        "rpc" => {
            let method = field(&payload, "method");
            core.request(
                method,
                payload.get("params").cloned(),
                core::rpc_timeout(method),
            )
            .await
        }
        "native-hwnd" | "mini-hwnd" => Ok(json!(0)),
        "prepare-playback-fullscreen" => Ok(json!(false)),
        "restore-after-playback-fullscreen"
        | "appearance"
        | "overlay"
        | "mini-close"
        | "mini-emit" => Ok(Value::Null),
        "mini-open" => Ok(json!({"opened": false})),
        "export" => Ok(export_android(&app, field(&payload, "taskId"))
            .await
            .unwrap_or_else(|err| json!({"canceled": true, "error": err}))),
        "parse-open" => {
            let url = field(&payload, "url").to_string();
            crate::mobile_plugin::call_async(
                app.clone(),
                "parseOpen".into(),
                json!({"url": url}),
            )
            .await
        }
        "sniff" => {
            let url = field(&payload, "url").to_string();
            let timeout = payload["timeoutMs"].as_u64().unwrap_or(15000);
            crate::mobile_plugin::call_async(
                app.clone(),
                "sniffPage".into(),
                json!({"url": url, "timeoutMs": timeout}),
            )
            .await
        }
        "diag" => {
            diag.write(field(&payload, "tag"), field(&payload, "msg"));
            Ok(Value::Null)
        }
        "diag-path" => Ok(json!(diag.path)),
        "open-log" => Ok(json!(false)),
        "open-url" => {
            let url = field(&payload, "url");
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                return Err("仅支持打开 http(s) 链接".into());
            }
            open_external(url)?;
            Ok(json!(true))
        }
        "update-state" => Ok(app.state::<android_update::AndroidUpdate>().snapshot()),
        "update-check" => Ok(app.state::<android_update::AndroidUpdate>().check(&app).await),
        "update-download" => Ok(app.state::<android_update::AndroidUpdate>().download(&app, None).await),
        "update-pause" => Ok(app.state::<android_update::AndroidUpdate>().pause(&app)),
        "update-install" => Ok(app.state::<android_update::AndroidUpdate>().install(&app).await),
        "update-permission" => Ok(app
            .state::<android_update::AndroidUpdate>()
            .open_permission(&app)
            .await),
        "update-config" => Ok(app
            .state::<android_update::AndroidUpdate>()
            .configure(&app, &payload)),
        "update-history" => app
            .state::<android_update::AndroidUpdate>()
            .history(&app)
            .await,
        "update-version" => {
            let tag = field(&payload, "tag").to_string();
            Ok(app.state::<android_update::AndroidUpdate>().download(&app, Some(tag)).await)
        }
        "update-test" => Ok(app.state::<android_update::AndroidUpdate>().probe().await),
        "update-restore" => Ok(app.state::<android_update::AndroidUpdate>().snapshot()),
        "update-dir" => Ok(json!(false)),
        _ => Err("未知桌面命令".into()),
    }
}

/// P60 Android：内核合并导出到应用缓存临时文件，再由渲染层交给 Kotlin 写入
/// 系统媒体库（Movies/PolyFrame），写入成功后 Kotlin 侧删除临时文件。
#[cfg(not(windows))]
async fn export_android(app: &AppHandle, task: &str) -> Result<Value, String> {
    if task.is_empty() {
        return Err("缺少任务 ID".into());
    }
    let core = app.state::<core::Core>();
    let limit = Duration::from_secs(35);
    let info = core
        .request("task.exportInfo", Some(json!({"taskId": task})), limit)
        .await?;
    let ext = info["ext"]
        .as_str()
        .filter(|ext| !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("mp4");
    let list = core
        .request("task.list", None, limit)
        .await
        .unwrap_or_default();
    let title = list["tasks"]
        .as_array()
        .and_then(|tasks| tasks.iter().find(|item| item["id"].as_str() == Some(task)))
        .and_then(|item| item["title"].as_str())
        .unwrap_or("export");
    let title: String = title
        .chars()
        .take(140)
        .map(|c| if r#"\/:*?"<>|"#.contains(c) || c.is_control() { '_' } else { c })
        .collect();
    let stem = title.trim().trim_matches('.');
    let stem = if stem.is_empty() { "export" } else { stem };
    let name = format!("{stem}.{ext}");
    let dir = app
        .path()
        .app_cache_dir()
        .map_err(error)?
        .join("export")
        .join(task);
    fs::create_dir_all(&dir).map_err(error)?;
    let out_path = dir.join(&name);
    let result = core
        .request(
            "task.export",
            Some(json!({"taskId": task, "outPath": out_path})),
            Duration::from_secs(600),
        )
        .await?;
    Ok(json!({
        "canceled": false,
        "path": out_path.to_string_lossy(),
        "name": name,
        "bytes": result["bytes"],
        "segments": result["segments"],
        "done": info["done"],
        "total": info["total"]
    }))
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let root = data_root(app.handle())?;
    let _ = fs::create_dir_all(root.join("logs"));
    app.manage(Diagnostics::new(&root));

    #[cfg(windows)]
    {
        app.manage(update::Updater::new(app.handle(), &root));
        app.state::<Diagnostics>()
            .write("desktop", &format!("启动 v{}", app.package_info().version));

        if let Some(target) = app.state::<update::Updater>().portable_target() {
            let handle = app.handle().clone();
            let version = app.package_info().version.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let result = handle
                    .path()
                    .desktop_dir()
                    .map_err(error)
                    .and_then(|desktop| portable_shortcut::ensure(&desktop, &target, &version));
                if let Err(err) = result {
                    handle.state::<Diagnostics>()
                        .write("desktop", &format!("绿色版桌面快捷方式创建失败：{err}"));
                }
            });
        }

        let config = &app.config().app.windows[0];
        let win = tauri::WebviewWindowBuilder::from_config(app, config)?
            .on_navigation(|url| {
                matches!(url.host_str(), Some("tauri.localhost" | "localhost"))
                    && (url.scheme() == "tauri" || url.host_str() == Some("tauri.localhost"))
                    || cfg!(debug_assertions)
                        && url.origin().ascii_serialization() == "http://127.0.0.1:1420"
            })
            .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
            .on_page_load(|window, event| {
                if matches!(event.event(), tauri::webview::PageLoadEvent::Finished) {
                    window.state::<Diagnostics>().write("web", "主窗口已加载");
                    let _ = window.show();
                }
            })
            .build()?;
        app.state::<Diagnostics>()
            .write("desktop", "WebView2 已创建");
        windows::track_main(&win, &root);
        let main = win.clone();
        let handle = app.handle().clone();
        win.on_window_event(move |event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                if handle
                    .state::<std::sync::atomic::AtomicBool>()
                    .swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    return;
                }
                let handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    // 小窗的关闭被拦截（先换挂 mpv）——退出时必须强制关掉
                    windows::force_close_mini(&handle);
                    handle.state::<core::Core>().shutdown().await;
                    handle.exit(0);
                });
            }
        });
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            handle.state::<core::Core>().run(&handle).await;
        });
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            handle.state::<update::Updater>().auto_check(&handle).await;
        });
        // 上次已下载就绪但用户选择稍后：本次打开自动应用更新（重启生效）
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(800)).await;
            if handle.state::<update::Updater>().should_auto_install() {
                handle.state::<update::Updater>().install(&handle, false).await;
            }
        });
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if !main.is_visible().unwrap_or(false) && !main.is_minimized().unwrap_or(false) {
                let _ = main.show();
            }
        });
    }

    #[cfg(not(windows))]
    {
        app.state::<Diagnostics>().write(
            "desktop",
            &format!("启动 v{}（Android 进程内内核）", app.package_info().version),
        );
        let cache_root = root.join("cache");
        app.manage(android_update::AndroidUpdate::new(
            app.handle(),
            &root,
            &cache_root,
        ));
        let update_handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            update_handle
                .state::<android_update::AndroidUpdate>()
                .auto_check(&update_handle)
                .await;
        });
        // 上次已下载就绪但用户选择稍后：本次打开自动调起系统安装
        let update_handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(800)).await;
            if update_handle
                .state::<android_update::AndroidUpdate>()
                .should_auto_install()
            {
                update_handle
                    .state::<android_update::AndroidUpdate>()
                    .install_silent(&update_handle)
                    .await;
            }
        });
        let handle = app.handle().clone();
        let data = root.clone();
        let cache = cache_root;
        tauri::async_runtime::spawn(async move {
            handle
                .state::<core::Core>()
                .run_embedded(&handle, data, cache)
                .await;
        });
    }

    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(windows)]
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(core::Core::default())
        .manage(windows::Overlay::default())
        .manage(std::sync::atomic::AtomicBool::new(false));
    #[cfg(not(windows))]
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(mobile_plugin::init())
        .manage(core::Core::default());
    builder
        .invoke_handler(tauri::generate_handler![desktop])
        .setup(setup)
        .run(tauri::generate_context!())
        .expect("无法启动 PolyFrame Player");
}
