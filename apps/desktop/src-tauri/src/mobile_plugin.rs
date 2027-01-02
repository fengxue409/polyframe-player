//! P60 Android 原生扩展桥（Rust 侧）：
//! JS `invoke('plugin:polyframe|pf_call', { method, params })`
//!   → 本插件命令 → `PluginHandle::run_mobile_plugin`
//!   → Kotlin `com.polyframe.player.PolyframePlugin`（ExoPlayer / PiP / 前台服务 / MediaStore / 安装器 / 嗅探）
//! Kotlin 侧通过 `trigger(event, payload)` 推送状态，JS 用 `addPluginListener('polyframe', event, cb)` 订阅。
use serde_json::Value;
#[cfg(target_os = "android")]
use tauri::Manager;

#[cfg(target_os = "android")]
pub struct AndroidBridge {
    pub handle: tauri::plugin::PluginHandle<tauri::Wry>,
}

pub fn init() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("polyframe")
        .invoke_handler(tauri::generate_handler![pf_call, register_listener, remove_listener])
        .setup(|_app, _api| {
            #[cfg(target_os = "android")]
            {
                let handle = _api.register_android_plugin("com.polyframe.player", "PolyframePlugin")?;
                _app.manage(AndroidBridge { handle });
            }
            Ok(())
        })
        .build()
}


/// 把 JS 的 Channel 注册到 Kotlin 插件（PolyframePlugin.trigger 推送到该 Channel）
#[tauri::command]
async fn register_listener(
    app: tauri::AppHandle,
    event: String,
    handler: tauri::ipc::Channel<Value>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || dispatch(&app, "__register_listener", serde_json::json!({
        "event": event,
        "handler": handler
    })))
    .await
    .map_err(|e| e.to_string())?
    .map(|_| ())
}

#[tauri::command]
async fn remove_listener(
    app: tauri::AppHandle,
    event: String,
    channel_id: u32,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || dispatch(&app, "__remove_listener", serde_json::json!({
        "event": event,
        "channelId": channel_id
    })))
    .await
    .map_err(|e| e.to_string())?
    .map(|_| ())
}

/// 通用原生调用入口；阻塞等待 Kotlin 结果放到 blocking 线程池，避免占住主线程/IPC 线程。
#[tauri::command]
async fn pf_call(
    app: tauri::AppHandle,
    method: String,
    params: Option<Value>,
) -> Result<Value, String> {
    let payload = params.unwrap_or(Value::Null);
    tauri::async_runtime::spawn_blocking(move || dispatch(&app, &method, payload))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(target_os = "android")]
fn dispatch(app: &tauri::AppHandle, method: &str, payload: Value) -> Result<Value, String> {
    let bridge = app
        .try_state::<AndroidBridge>()
        .ok_or_else(|| "Android 原生插件尚未就绪".to_string())?;
    let handle = &bridge.handle;
    let result: Result<Value, tauri::plugin::mobile::PluginInvokeError> = match method {
        "__register_listener" => handle.run_mobile_plugin("registerListener", payload),
        "__remove_listener" => handle.run_mobile_plugin("removeListener", payload),
        "playerAttach" => handle.run_mobile_plugin("playerAttach", payload),
        "playerDetach" => handle.run_mobile_plugin("playerDetach", payload),
        "playerLoad" => handle.run_mobile_plugin("playerLoad", payload),
        "playerPlay" => handle.run_mobile_plugin("playerPlay", payload),
        "playerPause" => handle.run_mobile_plugin("playerPause", payload),
        "playerSeek" => handle.run_mobile_plugin("playerSeek", payload),
        "playerSetSpeed" => handle.run_mobile_plugin("playerSetSpeed", payload),
        "playerSetVolume" => handle.run_mobile_plugin("playerSetVolume", payload),
        "playerSelectTrack" => handle.run_mobile_plugin("playerSelectTrack", payload),
        "playerStop" => handle.run_mobile_plugin("playerStop", payload),
        "enterPip" => handle.run_mobile_plugin("enterPip", payload),
        "setOrientation" => handle.run_mobile_plugin("setOrientation", payload),
        "moveToBack" => handle.run_mobile_plugin("moveToBack", payload),
        "keepAlive" => handle.run_mobile_plugin("keepAlive", payload),
        "exportMediaStore" => handle.run_mobile_plugin("exportMediaStore", payload),
        "installApk" => handle.run_mobile_plugin("installApk", payload),
        "openUpdatePermission" => handle.run_mobile_plugin("openUpdatePermission", payload),
        "sniffPage" => handle.run_mobile_plugin("sniffPage", payload),
        "parseOpen" => handle.run_mobile_plugin("parseOpen", payload),
        "tvInfo" => handle.run_mobile_plugin("tvInfo", payload),
        "showKeyboard" => handle.run_mobile_plugin("showKeyboard", payload),
        other => return Err(format!("未知 Android 原生方法：{other}")),
    };
    result.map_err(|err| err.to_string())
}

#[cfg(not(target_os = "android"))]
fn dispatch(_app: &tauri::AppHandle, method: &str, _payload: Value) -> Result<Value, String> {
    Err(format!("Android 原生能力不可用（method={method}）"))
}

/// 供 desktop 命令（非 Windows 分支）转发到 Kotlin 的异步便捷封装。
#[cfg(target_os = "android")]
pub async fn call_async(
    app: tauri::AppHandle,
    method: String,
    payload: Value,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || dispatch(&app, &method, payload))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(not(target_os = "android"))]
pub async fn call_async(
    _app: tauri::AppHandle,
    method: String,
    _payload: Value,
) -> Result<Value, String> {
    Err(format!("Android 原生能力不可用（method={method}）"))
}
