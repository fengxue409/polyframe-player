//! Win32 子窗口托管：在主窗口 HWND 下创建 WS_CHILD 渲染表面（mpv --wid 目标）
//!
//! 设计要点：
//!  - 子窗口在独立线程创建并跑消息泵（GetMessageW），关闭用 WM_CLOSE；
//!  - CreateWindowExW 直接传 hWndParent + WS_CHILD（无需再 SetParent）；
//!  - 坐标全部是父窗口客户区物理像素（DPI 换算由调用方完成）；
//!  - 跨线程 SetWindowPos / ShowWindow 合法（窗口仅作渲染表面，无 UI 逻辑）。

#![cfg(windows)]

use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, GetWindowRgnBox, SetWindowRgn};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetParent, PostMessageW,
    RegisterClassW, SetParent, SetWindowPos, ShowWindow, TranslateMessage, HTCAPTION, MSG,
    SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW, WM_CLOSE, WM_NCHITTEST,
    WM_NCLBUTTONDBLCLK, WNDCLASSW, WS_CHILD, WS_VISIBLE,
};

/// 小窗模式：整个视频表面可当标题栏拖动（返回 HTCAPTION，系统拖动顶层父窗口）。
static DRAGGABLE: AtomicBool = AtomicBool::new(false);

pub fn set_draggable(draggable: bool) {
    DRAGGABLE.store(draggable, Ordering::SeqCst);
}

unsafe extern "system" fn child_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // 只有小窗打开时才把画面区当标题栏，避免主窗口里拖画面误移动窗口
        WM_NCHITTEST if DRAGGABLE.load(Ordering::SeqCst) => HTCAPTION as LRESULT,
        // 画面区双击不要最大化小窗（返回大屏由小窗 UI 的按钮/快捷键负责）
        WM_NCLBUTTONDBLCLK => 0,
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

const CLASS_NAME: &[u16] = &[
    b'P' as u16, b'F' as u16, b'_' as u16, b'M' as u16, b'P' as u16, b'V' as u16,
    b'C' as u16, b'h' as u16, b'i' as u16, b'l' as u16, b'd' as u16, 0,
];

/// 启动窗口线程：创建子窗口（parent 客户区内 0×0 起步），返回子 HWND 与窗口线程句柄。
pub fn spawn_child_window(
    parent: isize,
) -> Result<(isize, std::thread::JoinHandle<()>), String> {
    let (tx, rx) = mpsc::channel::<isize>();
    let handle = std::thread::Builder::new()
        .name("pf-mpv-window".into())
        .spawn(move || unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(child_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: CLASS_NAME.as_ptr(),
            };
            if RegisterClassW(&wc) == 0 {
                // 已注册（重复 attach）也算成功
            }
            let hwnd = CreateWindowExW(
                0,
                CLASS_NAME.as_ptr(),
                std::ptr::null(),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                0,
                0,
                parent as HWND,
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                let _ = tx.send(0);
                return;
            }
            let _ = tx.send(hwnd as isize);
            // 消息泵：收到 WM_CLOSE 由 DefWindowProcW 销毁窗口后 GetMessage 返回 0
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .map_err(|e| format!("启动窗口线程失败: {e}"))?;

    let hwnd = rx
        .recv_timeout(Duration::from_secs(3))
        .map_err(|e| format!("等待子窗口创建超时: {e}"))?;
    if hwnd == 0 {
        return Err("CreateWindowExW 失败".into());
    }
    Ok((hwnd, handle))
}

/// 关闭窗口线程（发 WM_CLOSE 并等待退出）
pub fn close_child_window(hwnd: isize, handle: std::thread::JoinHandle<()>) {
    unsafe {
        PostMessageW(hwnd as HWND, WM_CLOSE, WPARAM::default(), LPARAM::default());
    }
    let _ = handle.join();
}
pub fn move_window(hwnd: isize, x: i32, y: i32, w: i32, h: i32, clip_bottom: i32) {
    let hwnd = hwnd as HWND;
    let (width, height) = (w.max(1), h.max(1));
    let visible_height = (height - clip_bottom.clamp(0, height - 1)).max(1);
    unsafe {
        let mut current = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let clipped = GetWindowRgnBox(hwnd, &mut current) != 0;
        // Keep mpv's render surface at full size while exposing the web controls below it.
        if visible_height < height && (!clipped || current.right != width || current.bottom != visible_height) {
            let region = CreateRectRgn(0, 0, width, visible_height);
            if !region.is_null() && SetWindowRgn(hwnd, region, 1) == 0 {
                DeleteObject(region);
            }
        }
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if clipped && visible_height == height {
            SetWindowRgn(hwnd, std::ptr::null_mut(), 1);
        }
    }
}

pub fn show_window(hwnd: isize, show: bool) {
    unsafe {
        ShowWindow(hwnd as HWND, if show { SW_SHOW } else { SW_HIDE });
    }
}

/// 把子窗口换挂到另一个父窗口（独立小窗 ↔ 主窗口）。
///
/// `SetParent` 返回旧父窗口（可能为 NULL）；失败时返回 NULL 且 `GetParent`
/// 仍指向旧父窗口 —— 用这一点区分「原本就是顶层窗口」与「真的失败了」。
pub fn reparent_window(hwnd: isize, parent: isize) -> Result<(), String> {
    if parent == 0 {
        return Err("父窗口句柄无效".into());
    }
    unsafe {
        let previous = SetParent(hwnd as HWND, parent as HWND);
        if previous.is_null() && GetParent(hwnd as HWND) != parent as HWND {
            return Err(format!("SetParent 失败（hwnd={hwnd}, parent={parent}）"));
        }
    }
    Ok(())
}

/// 预留：非 Windows 平台仅支持 headless（vo=null）
#[cfg(not(windows))]
pub mod stub {
    pub fn spawn_child_window(_parent: isize) -> Result<(isize, std::thread::JoinHandle<()>), String> {
        Err("非 Windows 平台不支持子窗口嵌入（headless 模式仍可用）".into())
    }
    pub fn close_child_window(_hwnd: isize, _h: std::thread::JoinHandle<()>) {}
    pub fn move_window(_hwnd: isize, _x: i32, _y: i32, _w: i32, _h: i32) {}
    pub fn show_window(_hwnd: isize, _show: bool) {}
    pub fn set_draggable(_draggable: bool) {}
    pub fn reparent_window(_hwnd: isize, _parent: isize) -> Result<(), String> {
        Err("非 Windows 平台不支持子窗口重新挂接".into())
    }
}
