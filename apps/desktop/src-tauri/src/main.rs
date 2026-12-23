#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod core;
#[cfg(windows)]
mod portable_shortcut;
mod update;
mod windows;

use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::Duration,
};
use tauri::{AppHandle, Manager, WebviewWindow, WebviewWindowBuilder, WindowEvent};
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

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(core::Core::default())
        .manage(windows::Overlay::default())
        .manage(AtomicBool::new(false))
        .invoke_handler(tauri::generate_handler![desktop])
        .setup(|app| {
            let root = data_root(app.handle())?;
            let _ = fs::create_dir_all(root.join("logs"));
            app.manage(Diagnostics::new(&root));
            app.manage(update::Updater::new(app.handle(), &root));
            app.state::<Diagnostics>()
                .write("desktop", &format!("启动 v{}", app.package_info().version));

            #[cfg(windows)]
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
            let win = WebviewWindowBuilder::from_config(app, config)?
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
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    if handle.state::<AtomicBool>().swap(true, Ordering::SeqCst) {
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
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                if !main.is_visible().unwrap_or(false) && !main.is_minimized().unwrap_or(false) {
                    let _ = main.show();
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("无法启动 PolyFrame Player");
}
