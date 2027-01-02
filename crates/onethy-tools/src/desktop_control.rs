//! Native Windows Desktop Control & Computer Use engine for OnethyCode.
//!
//! 100% native Rust + Win32 FFI (`user32`, `gdi32`, `kernel32`, `shell32`) +
//! Windows UI Automation (UIA). Zero MCP servers, zero Node/npm dependencies,
//! and zero flashing console windows.

use crate::{resolve_workspace_path, ToolError, ToolExecutionResult};
use base64::Engine as _;
use onethy_protocol::ToolDefinition;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiElementRef {
    #[serde(rename = "ref")]
    pub ref_id: String,
    pub name: String,
    #[serde(rename = "controlType")]
    pub control_type: String,
    #[serde(rename = "automationId", default)]
    pub automation_id: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub focused: bool,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    #[serde(rename = "centerX")]
    pub center_x: i32,
    #[serde(rename = "centerY")]
    pub center_y: i32,
}

static SNAPSHOT_CACHE: OnceLock<RwLock<HashMap<String, UiElementRef>>> = OnceLock::new();

fn snapshot_cache() -> &'static RwLock<HashMap<String, UiElementRef>> {
    SNAPSHOT_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn store_snapshot_refs(items: &[UiElementRef]) {
    if let Ok(mut guard) = snapshot_cache().write() {
        guard.clear();
        for item in items {
            guard.insert(item.ref_id.clone(), item.clone());
        }
    }
}

fn lookup_snapshot_ref(ref_id: &str) -> Option<UiElementRef> {
    let key = if ref_id.starts_with('@') {
        ref_id.to_string()
    } else {
        format!("@{ref_id}")
    };
    snapshot_cache().read().ok()?.get(&key).cloned()
}

pub fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "desktop_control".to_string(),
        description: concat!(
            "Native 100% built-in Windows Desktop Control & Computer Use super-tool (direct Win32 + UI Automation, no MCP needed). ",
            "Controls the ENTIRE Windows desktop: screen capture (full/monitor/window/region with automatic vision image attachment), ",
            "mouse (mouse_move, click, double_click, right_click, middle_click, mouse_down, mouse_up, drag, scroll), ",
            "keyboard (type_text with full Unicode/accents, hotkey/press_key/send_keys like 'ctrl+c'/'alt+tab'/'win+r', key_down, key_up), ",
            "windows & apps (list_windows, focus_window, window_action minimize/maximize/restore/close/topmost, move_resize_window, launch_app, kill_app, list_processes), ",
            "UI Automation tree (snapshot assigning clickable @e1..@eN refs, find_element), clipboard (clipboard_get, clipboard_set), cursor/pixel_color, wait, and multi-step batch. ",
            "Recommended workflow: status/list_windows -> snapshot or screenshot -> click/type_text/hotkey/drag -> verify with screenshot/snapshot."
        )
        .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": [
                        "status",
                        "screenshot",
                        "cursor",
                        "pixel_color",
                        "mouse_move",
                        "click",
                        "double_click",
                        "right_click",
                        "middle_click",
                        "mouse_down",
                        "mouse_up",
                        "drag",
                        "scroll",
                        "type_text",
                        "hotkey",
                        "press_key",
                        "send_keys",
                        "key_down",
                        "key_up",
                        "list_windows",
                        "focus_window",
                        "focus",
                        "window_action",
                        "move_resize_window",
                        "launch_app",
                        "kill_app",
                        "list_processes",
                        "snapshot",
                        "find_element",
                        "clipboard_get",
                        "clipboard_set",
                        "wait",
                        "batch"
                    ],
                    "description": "Action to perform on Windows desktop."
                },
                "x": { "type": "integer", "description": "Screen X coordinate in pixels (or scaled screenshot X if scaleX is passed)." },
                "y": { "type": "integer", "description": "Screen Y coordinate in pixels (or scaled screenshot Y if scaleY is passed)." },
                "fromX": { "type": "integer", "description": "Start X coordinate for drag." },
                "fromY": { "type": "integer", "description": "Start Y coordinate for drag." },
                "toX": { "type": "integer", "description": "Destination X coordinate for drag." },
                "toY": { "type": "integer", "description": "Destination Y coordinate for drag." },
                "width": { "type": "integer", "description": "Width in pixels (screenshot crop or move_resize_window)." },
                "height": { "type": "integer", "description": "Height in pixels (screenshot crop or move_resize_window)." },
                "ref": { "type": "string", "description": "Element reference from last snapshot (e.g. '@e5') for click/type_text/drag." },
                "fromRef": { "type": "string", "description": "Start element ref for drag." },
                "toRef": { "type": "string", "description": "Target element ref for drag." },
                "query": { "type": "string", "description": "Text/name/automationId search query for find_element or click-by-query." },
                "controlType": { "type": "string", "description": "Optional UIA ControlType filter (Button, Edit, MenuItem, TabItem, etc.)." },
                "button": { "type": "string", "enum": ["left", "right", "middle"], "description": "Mouse button." },
                "clicks": { "type": "integer", "description": "Number of clicks (1, 2, 3)." },
                "modifiers": { "type": "array", "items": { "type": "string" }, "description": "Optional modifier keys held during click (ctrl, shift, alt, win)." },
                "smooth": { "type": "boolean", "description": "Smooth cursor interpolation for mouse_move." },
                "steps": { "description": "Interpolation step count for drag/move (integer) OR array of action objects for action='batch'." },
                "durationMs": { "type": "integer", "description": "Duration in ms for drag/move." },
                "direction": { "type": "string", "enum": ["up", "down", "left", "right"], "description": "Scroll direction." },
                "amount": { "type": "integer", "description": "Scroll notches (default 3)." },
                "deltaX": { "type": "integer", "description": "Raw horizontal scroll delta." },
                "deltaY": { "type": "integer", "description": "Raw vertical scroll delta." },
                "text": { "type": "string", "description": "Unicode text for type_text or clipboard_set." },
                "clearFirst": { "type": "boolean", "description": "Select-all + Backspace before typing." },
                "pressEnter": { "type": "boolean", "description": "Press Enter after typing text." },
                "viaClipboard": { "type": "boolean", "description": "Paste text via clipboard + Ctrl+V (fast for long text)." },
                "delayMs": { "type": "integer", "description": "Per-character delay in ms for type_text." },
                "keys": { "description": "Key or shortcut combo string (e.g. 'ctrl+c', 'alt+tab', 'win+r', 'enter') or array of key names." },
                "key": { "type": "string", "description": "Single key name for key_down/key_up/press_key." },
                "repeat": { "type": "integer", "description": "How many times to repeat hotkey/press_key." },
                "hwnd": { "description": "Target window handle (integer or hex string like '0x1A0F2')." },
                "title": { "type": "string", "description": "Substring of target window title." },
                "process": { "type": "string", "description": "Target process name (e.g. 'notepad', 'chrome', 'Code')." },
                "pid": { "type": "integer", "description": "Target process ID." },
                "op": { "type": "string", "enum": ["minimize", "maximize", "restore", "close", "topmost", "untopmost", "hide", "show"], "description": "Window operation for window_action." },
                "target": { "type": "string", "description": "Executable name, full path, folder, or URL for launch_app." },
                "args": { "type": "array", "items": { "type": "string" }, "description": "Command-line arguments for launch_app." },
                "cwd": { "type": "string", "description": "Working directory for launch_app." },
                "force": { "type": "boolean", "description": "Force terminate in kill_app." },
                "filter": { "type": "string", "description": "Filter string for list_windows or list_processes." },
                "includeMinimized": { "type": "boolean", "description": "Include minimized windows in list_windows (default true)." },
                "monitor": { "type": "integer", "description": "Monitor index (0-based) for screenshot." },
                "maxWidth": { "type": "integer", "description": "Optional max screenshot width in pixels (default 1440, 0 = native full res)." },
                "showCursor": { "type": "boolean", "description": "Draw cursor crosshair on screenshot (default true)." },
                "includeDataUrl": { "type": "boolean", "description": "Include base64 data:image/png URL in JSON response." },
                "path": { "type": "string", "description": "Optional output path for screenshot PNG." },
                "maxDepth": { "type": "integer", "description": "Max UIA tree depth for snapshot (default 6)." },
                "maxElements": { "type": "integer", "description": "Max UIA elements to return in snapshot (default 140)." },
                "interactiveOnly": { "type": "boolean", "description": "Return only interactive/labeled UIA elements (default true)." },
                "ms": { "type": "integer", "description": "Milliseconds to wait." },
                "forWindow": { "type": "string", "description": "Wait until a window whose title contains this text appears." },
                "timeoutMs": { "type": "integer", "description": "Timeout in ms for wait/forWindow (default 10000)." },
                "continueOnError": { "type": "boolean", "description": "Continue remaining batch steps even if one fails." }
            },
            "required": ["action"]
        }),
        requires_approval: true,
    }
}

pub async fn execute_tool(args: Value, workspace_dir: &Path) -> Result<ToolExecutionResult, ToolError> {
    let val = execute_action(&args, workspace_dir).await?;
    let serialized = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
    Ok(ToolExecutionResult {
        output: truncate_str(serialized, 24_000),
        is_error: false,
    })
}

fn truncate_str(s: String, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s;
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}\n...[truncated]")
}

pub async fn execute_action(args: &Value, workspace_dir: &Path) -> Result<Value, ToolError> {
    #[cfg(not(windows))]
    {
        let _ = (args, workspace_dir);
        return Err(ToolError::Execution(
            "desktop_control currently targets Windows".to_string(),
        ));
    }

    #[cfg(windows)]
    {
        execute_windows_action(args, workspace_dir).await
    }
}

#[cfg(windows)]
mod win32 {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    pub type HWND = isize;
    pub type HDC = isize;
    pub type HBITMAP = isize;
    pub type HGDIOBJ = isize;
    pub type HMONITOR = isize;
    pub type HANDLE = isize;
    pub type HGLOBAL = isize;
    pub type BOOL = i32;
    pub type DWORD = u32;
    pub type WORD = u16;
    pub type UINT = u32;
    pub type LPARAM = isize;
    pub type WPARAM = usize;

    pub const SM_XVIRTUALSCREEN: i32 = 76;
    pub const SM_YVIRTUALSCREEN: i32 = 77;
    pub const SM_CXVIRTUALSCREEN: i32 = 78;
    pub const SM_CYVIRTUALSCREEN: i32 = 79;

    pub const SRCCOPY: DWORD = 0x00CC_0020;
    pub const CAPTUREBLT: DWORD = 0x4000_0000;
    pub const BI_RGB: DWORD = 0;
    pub const DIB_RGB_COLORS: UINT = 0;

    pub const INPUT_MOUSE: DWORD = 0;
    pub const INPUT_KEYBOARD: DWORD = 1;

    pub const MOUSEEVENTF_MOVE: DWORD = 0x0001;
    pub const MOUSEEVENTF_LEFTDOWN: DWORD = 0x0002;
    pub const MOUSEEVENTF_LEFTUP: DWORD = 0x0004;
    pub const MOUSEEVENTF_RIGHTDOWN: DWORD = 0x0008;
    pub const MOUSEEVENTF_RIGHTUP: DWORD = 0x0010;
    pub const MOUSEEVENTF_MIDDLEDOWN: DWORD = 0x0020;
    pub const MOUSEEVENTF_MIDDLEUP: DWORD = 0x0040;
    pub const MOUSEEVENTF_WHEEL: DWORD = 0x0800;
    pub const MOUSEEVENTF_HWHEEL: DWORD = 0x1000;
    pub const MOUSEEVENTF_VIRTUALDESK: DWORD = 0x4000;
    pub const MOUSEEVENTF_ABSOLUTE: DWORD = 0x8000;

    pub const KEYEVENTF_EXTENDEDKEY: DWORD = 0x0001;
    pub const KEYEVENTF_KEYUP: DWORD = 0x0002;
    pub const KEYEVENTF_UNICODE: DWORD = 0x0004;

    pub const SW_HIDE: i32 = 0;
    pub const SW_SHOWNORMAL: i32 = 1;
    pub const SW_SHOWMAXIMIZED: i32 = 3;
    pub const SW_SHOW: i32 = 5;
    pub const SW_MINIMIZE: i32 = 6;
    pub const SW_RESTORE: i32 = 9;

    pub const WM_CLOSE: UINT = 0x0010;

    pub const HWND_TOPMOST: HWND = -1;
    pub const HWND_NOTOPMOST: HWND = -2;
    pub const SWP_NOSIZE: UINT = 0x0001;
    pub const SWP_NOMOVE: UINT = 0x0002;
    pub const SWP_NOZORDER: UINT = 0x0004;
    pub const SWP_SHOWWINDOW: UINT = 0x0040;

    pub const PROCESS_QUERY_LIMITED_INFORMATION: DWORD = 0x1000;
    pub const PROCESS_TERMINATE: DWORD = 0x0001;

    pub const CF_UNICODETEXT: UINT = 13;
    pub const GMEM_MOVEABLE: UINT = 0x0002;

    pub const MONITORINFOF_PRIMARY: DWORD = 0x0000_0001;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct POINT {
        pub x: i32,
        pub y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct RECT {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct MONITORINFO {
        pub cb_size: DWORD,
        pub rc_monitor: RECT,
        pub rc_work: RECT,
        pub dw_flags: DWORD,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct BITMAPINFOHEADER {
        pub bi_size: DWORD,
        pub bi_width: i32,
        pub bi_height: i32,
        pub bi_planes: WORD,
        pub bi_bit_count: WORD,
        pub bi_compression: DWORD,
        pub bi_size_image: DWORD,
        pub bi_x_pels_per_meter: i32,
        pub bi_y_pels_per_meter: i32,
        pub bi_clr_used: DWORD,
        pub bi_clr_important: DWORD,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct RGBQUAD {
        pub rgb_blue: u8,
        pub rgb_green: u8,
        pub rgb_red: u8,
        pub rgb_reserved: u8,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct BITMAPINFO {
        pub bmi_header: BITMAPINFOHEADER,
        pub bmi_colors: [RGBQUAD; 1],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct MOUSEINPUT {
        pub dx: i32,
        pub dy: i32,
        pub mouse_data: DWORD,
        pub dw_flags: DWORD,
        pub time: DWORD,
        pub dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct KEYBDINPUT {
        pub w_vk: WORD,
        pub w_scan: WORD,
        pub dw_flags: DWORD,
        pub time: DWORD,
        pub dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct HARDWAREINPUT {
        pub u_msg: DWORD,
        pub w_param_l: WORD,
        pub w_param_h: WORD,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub union INPUT_UNION {
        pub mi: MOUSEINPUT,
        pub ki: KEYBDINPUT,
        pub hi: HARDWAREINPUT,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct INPUT {
        pub r#type: DWORD,
        pub u: INPUT_UNION,
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn GetSystemMetrics(n_index: i32) -> i32;
        pub fn GetCursorPos(lp_point: *mut POINT) -> BOOL;
        pub fn SetCursorPos(x: i32, y: i32) -> BOOL;
        pub fn SendInput(c_inputs: UINT, p_inputs: *const INPUT, cb_size: i32) -> UINT;
        pub fn GetDC(hwnd: HWND) -> HDC;
        pub fn ReleaseDC(hwnd: HWND, hdc: HDC) -> i32;
        pub fn EnumWindows(
            lp_enum_func: unsafe extern "system" fn(HWND, LPARAM) -> BOOL,
            l_param: LPARAM,
        ) -> BOOL;
        pub fn EnumDisplayMonitors(
            hdc: HDC,
            lprc_clip: *const RECT,
            lpfn_enum: unsafe extern "system" fn(HMONITOR, HDC, *mut RECT, LPARAM) -> BOOL,
            dw_data: LPARAM,
        ) -> BOOL;
        pub fn GetMonitorInfoW(h_monitor: HMONITOR, lpmi: *mut MONITORINFO) -> BOOL;
        pub fn IsWindow(hwnd: HWND) -> BOOL;
        pub fn IsWindowVisible(hwnd: HWND) -> BOOL;
        pub fn IsIconic(hwnd: HWND) -> BOOL;
        pub fn IsZoomed(hwnd: HWND) -> BOOL;
        pub fn GetWindowTextLengthW(hwnd: HWND) -> i32;
        pub fn GetWindowTextW(hwnd: HWND, lp_string: *mut u16, n_max_count: i32) -> i32;
        pub fn GetClassNameW(hwnd: HWND, lp_class_name: *mut u16, n_max_count: i32) -> i32;
        pub fn GetWindowRect(hwnd: HWND, lp_rect: *mut RECT) -> BOOL;
        pub fn GetWindowThreadProcessId(hwnd: HWND, lpdw_process_id: *mut DWORD) -> DWORD;
        pub fn GetForegroundWindow() -> HWND;
        pub fn SetForegroundWindow(hwnd: HWND) -> BOOL;
        pub fn BringWindowToTop(hwnd: HWND) -> BOOL;
        pub fn ShowWindow(hwnd: HWND, n_cmd_show: i32) -> BOOL;
        pub fn SetWindowPos(
            hwnd: HWND,
            hwnd_insert_after: HWND,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: UINT,
        ) -> BOOL;
        pub fn PostMessageW(hwnd: HWND, msg: UINT, w_param: WPARAM, l_param: LPARAM) -> BOOL;
        pub fn AttachThreadInput(id_attach: DWORD, id_attach_to: DWORD, f_attach: BOOL) -> BOOL;
        pub fn OpenClipboard(hwnd_new_owner: HWND) -> BOOL;
        pub fn CloseClipboard() -> BOOL;
        pub fn EmptyClipboard() -> BOOL;
        pub fn GetClipboardData(u_format: UINT) -> HANDLE;
        pub fn SetClipboardData(u_format: UINT, h_mem: HANDLE) -> HANDLE;
    }

    #[link(name = "gdi32")]
    extern "system" {
        pub fn CreateCompatibleDC(hdc: HDC) -> HDC;
        pub fn DeleteDC(hdc: HDC) -> BOOL;
        pub fn CreateCompatibleBitmap(hdc: HDC, cx: i32, cy: i32) -> HBITMAP;
        pub fn SelectObject(hdc: HDC, h: HGDIOBJ) -> HGDIOBJ;
        pub fn DeleteObject(ho: HGDIOBJ) -> BOOL;
        pub fn BitBlt(
            hdc: HDC,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            hdc_src: HDC,
            x1: i32,
            y1: i32,
            rop: DWORD,
        ) -> BOOL;
        pub fn GetDIBits(
            hdc: HDC,
            hbm: HBITMAP,
            start: UINT,
            c_lines: UINT,
            lpv_bits: *mut u8,
            lpbmi: *mut BITMAPINFO,
            usage: UINT,
        ) -> i32;
        pub fn GetPixel(hdc: HDC, x: i32, y: i32) -> DWORD;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentThreadId() -> DWORD;
        pub fn OpenProcess(
            dw_desired_access: DWORD,
            b_inherit_handle: BOOL,
            dw_process_id: DWORD,
        ) -> HANDLE;
        pub fn CloseHandle(h_object: HANDLE) -> BOOL;
        pub fn TerminateProcess(h_process: HANDLE, u_exit_code: UINT) -> BOOL;
        pub fn QueryFullProcessImageNameW(
            h_process: HANDLE,
            dw_flags: DWORD,
            lp_exe_name: *mut u16,
            lpdw_size: *mut DWORD,
        ) -> BOOL;
        pub fn GlobalAlloc(u_flags: UINT, dw_bytes: usize) -> HGLOBAL;
        pub fn GlobalLock(h_mem: HGLOBAL) -> *mut u8;
        pub fn GlobalUnlock(h_mem: HGLOBAL) -> BOOL;
    }

    #[link(name = "shell32")]
    extern "system" {
        pub fn IsUserAnAdmin() -> BOOL;
        pub fn ShellExecuteW(
            hwnd: HWND,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }

    pub fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn virtual_screen() -> (i32, i32, i32, i32) {
        unsafe {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            (x, y, w, h)
        }
    }

    pub fn cursor_pos() -> (i32, i32) {
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            (pt.x, pt.y)
        }
    }

    pub fn pixel_color(x: i32, y: i32) -> (u8, u8, u8) {
        unsafe {
            let hdc = GetDC(0);
            if hdc == 0 {
                return (0, 0, 0);
            }
            let c = GetPixel(hdc, x, y);
            ReleaseDC(0, hdc);
            let r = (c & 0xFF) as u8;
            let g = ((c >> 8) & 0xFF) as u8;
            let b = ((c >> 16) & 0xFF) as u8;
            (r, g, b)
        }
    }

    pub fn is_admin() -> bool {
        unsafe { IsUserAnAdmin() != 0 }
    }

    #[derive(Debug, Clone, Serialize)]
    pub struct MonitorDetail {
        pub index: usize,
        pub primary: bool,
        pub x: i32,
        pub y: i32,
        pub width: i32,
        pub height: i32,
        #[serde(rename = "workArea")]
        pub work_area: Value,
    }

    pub fn list_monitors() -> Vec<MonitorDetail> {
        unsafe extern "system" fn cb(
            hmon: HMONITOR,
            _hdc: HDC,
            _lprc: *mut RECT,
            data: LPARAM,
        ) -> BOOL {
            let list = &mut *(data as *mut Vec<MonitorDetail>);
            let mut mi = MONITORINFO {
                cb_size: std::mem::size_of::<MONITORINFO>() as DWORD,
                rc_monitor: RECT::default(),
                rc_work: RECT::default(),
                dw_flags: 0,
            };
            if GetMonitorInfoW(hmon, &mut mi) != 0 {
                let r = mi.rc_monitor;
                let w = mi.rc_work;
                list.push(MonitorDetail {
                    index: list.len(),
                    primary: (mi.dw_flags & MONITORINFOF_PRIMARY) != 0,
                    x: r.left,
                    y: r.top,
                    width: (r.right - r.left).max(1),
                    height: (r.bottom - r.top).max(1),
                    work_area: json!({
                        "x": w.left,
                        "y": w.top,
                        "width": (w.right - w.left).max(0),
                        "height": (w.bottom - w.top).max(0),
                    }),
                });
            }
            1
        }
        let mut out = Vec::new();
        unsafe {
            EnumDisplayMonitors(0, null(), cb, (&mut out as *mut Vec<MonitorDetail>) as LPARAM);
        }
        out
    }

    #[derive(Debug, Clone, Serialize)]
    pub struct WindowDetail {
        pub hwnd: String,
        #[serde(rename = "hwndInt")]
        pub hwnd_int: isize,
        pub pid: u32,
        pub process: String,
        pub title: String,
        #[serde(rename = "className")]
        pub class_name: String,
        pub rect: Value,
        pub minimized: bool,
        pub maximized: bool,
        pub focused: bool,
    }

    pub fn process_name_for_pid(pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h == 0 {
                return String::new();
            }
            let mut buf = [0u16; 520];
            let mut len = buf.len() as DWORD;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(h);
            if ok == 0 || len == 0 {
                return String::new();
            }
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            Path::new(&full)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&full)
                .to_string()
        }
    }

    pub fn describe_window(hwnd: HWND, fg: HWND) -> Option<WindowDetail> {
        unsafe {
            if hwnd == 0 || IsWindow(hwnd) == 0 {
                return None;
            }
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return None;
            }
            let mut tbuf = vec![0u16; (len + 2) as usize];
            let copied = GetWindowTextW(hwnd, tbuf.as_mut_ptr(), tbuf.len() as i32);
            let title = String::from_utf16_lossy(&tbuf[..copied.max(0) as usize])
                .trim()
                .to_string();
            if title.is_empty() {
                return None;
            }
            let mut cbuf = [0u16; 256];
            let clen = GetClassNameW(hwnd, cbuf.as_mut_ptr(), cbuf.len() as i32);
            let class_name = String::from_utf16_lossy(&cbuf[..clen.max(0) as usize]);
            let mut rect = RECT::default();
            let _ = GetWindowRect(hwnd, &mut rect);
            let mut pid: DWORD = 0;
            let _ = GetWindowThreadProcessId(hwnd, &mut pid);
            let process = process_name_for_pid(pid);
            let minimized = IsIconic(hwnd) != 0;
            let maximized = IsZoomed(hwnd) != 0;
            Some(WindowDetail {
                hwnd: format!("0x{:X}", hwnd as usize),
                hwnd_int: hwnd,
                pid,
                process,
                title,
                class_name,
                rect: json!({
                    "x": rect.left,
                    "y": rect.top,
                    "width": (rect.right - rect.left).max(0),
                    "height": (rect.bottom - rect.top).max(0),
                }),
                minimized,
                maximized,
                focused: hwnd == fg,
            })
        }
    }

    pub fn list_windows(include_minimized: bool, filter: Option<&str>) -> Vec<WindowDetail> {
        struct Ctx {
            include_minimized: bool,
            fg: HWND,
            items: Vec<WindowDetail>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam as *mut Ctx);
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let minimized = IsIconic(hwnd) != 0;
            if minimized && !ctx.include_minimized {
                return 1;
            }
            if let Some(w) = describe_window(hwnd, ctx.fg) {
                if w.title != "Program Manager" {
                    ctx.items.push(w);
                }
            }
            1
        }
        let fg = unsafe { GetForegroundWindow() };
        let mut ctx = Ctx {
            include_minimized,
            fg,
            items: Vec::new(),
        };
        unsafe {
            EnumWindows(cb, (&mut ctx as *mut Ctx) as LPARAM);
        }
        if let Some(q) = filter.map(str::trim).filter(|s| !s.is_empty()) {
            let ql = q.to_ascii_lowercase();
            ctx.items.retain(|w| {
                w.title.to_ascii_lowercase().contains(&ql)
                    || w.process.to_ascii_lowercase().contains(&ql)
                    || w.class_name.to_ascii_lowercase().contains(&ql)
            });
        }
        ctx.items
    }

    pub fn foreground_window() -> Option<WindowDetail> {
        let fg = unsafe { GetForegroundWindow() };
        describe_window(fg, fg)
    }

    pub fn resolve_window(args: &Value) -> Option<WindowDetail> {
        if let Some(hv) = args.get("hwnd") {
            let parsed = hv
                .as_i64()
                .map(|n| n as isize)
                .or_else(|| {
                    hv.as_str().and_then(|s| {
                        let t = s.trim();
                        if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                            usize::from_str_radix(hex, 16).ok().map(|v| v as isize)
                        } else {
                            t.parse::<isize>().ok()
                        }
                    })
                });
            if let Some(hwnd) = parsed {
                let fg = unsafe { GetForegroundWindow() };
                if let Some(w) = describe_window(hwnd, fg) {
                    return Some(w);
                }
            }
        }
        let pid_opt = args.get("pid").and_then(Value::as_u64).map(|v| v as u32);
        let title_opt = args.get("title").and_then(Value::as_str).map(|s| s.to_ascii_lowercase());
        let proc_opt = args.get("process").and_then(Value::as_str).map(|s| s.to_ascii_lowercase());
        if pid_opt.is_none() && title_opt.is_none() && proc_opt.is_none() {
            return None;
        }
        let wins = list_windows(true, None);
        wins.into_iter().find(|w| {
            let pid_ok = pid_opt.map(|p| w.pid == p).unwrap_or(true);
            let title_ok = title_opt
                .as_ref()
                .map(|t| w.title.to_ascii_lowercase().contains(t))
                .unwrap_or(true);
            let proc_ok = proc_opt
                .as_ref()
                .map(|p| w.process.to_ascii_lowercase().contains(p))
                .unwrap_or(true);
            pid_ok && title_ok && proc_ok
        })
    }

    pub fn focus_hwnd(hwnd: HWND) -> bool {
        unsafe {
            if hwnd == 0 || IsWindow(hwnd) == 0 {
                return false;
            }
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            let fg = GetForegroundWindow();
            let cur_tid = GetCurrentThreadId();
            let fg_tid = if fg != 0 {
                GetWindowThreadProcessId(fg, null_mut())
            } else {
                0
            };
            let target_tid = GetWindowThreadProcessId(hwnd, null_mut());
            if fg_tid != 0 && fg_tid != cur_tid {
                AttachThreadInput(cur_tid, fg_tid, 1);
            }
            if target_tid != 0 && target_tid != cur_tid {
                AttachThreadInput(cur_tid, target_tid, 1);
            }
            BringWindowToTop(hwnd);
            let ok = SetForegroundWindow(hwnd) != 0;
            if target_tid != 0 && target_tid != cur_tid {
                AttachThreadInput(cur_tid, target_tid, 0);
            }
            if fg_tid != 0 && fg_tid != cur_tid {
                AttachThreadInput(cur_tid, fg_tid, 0);
            }
            ok || GetForegroundWindow() == hwnd
        }
    }

    pub fn window_operation(hwnd: HWND, op: &str) -> Result<(), ToolError> {
        unsafe {
            if hwnd == 0 || IsWindow(hwnd) == 0 {
                return Err(ToolError::Execution("invalid window handle".to_string()));
            }
            match op {
                "minimize" => {
                    ShowWindow(hwnd, SW_MINIMIZE);
                }
                "maximize" => {
                    ShowWindow(hwnd, SW_SHOWMAXIMIZED);
                }
                "restore" => {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                "show" => {
                    ShowWindow(hwnd, SW_SHOW);
                }
                "hide" => {
                    ShowWindow(hwnd, SW_HIDE);
                }
                "close" => {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
                "topmost" => {
                    SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                }
                "untopmost" => {
                    SetWindowPos(
                        hwnd,
                        HWND_NOTOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                }
                other => {
                    return Err(ToolError::InvalidArgs(format!(
                        "unknown window_action op `{other}`"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn move_resize_hwnd(
        hwnd: HWND,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Result<(), ToolError> {
        unsafe {
            if hwnd == 0 || IsWindow(hwnd) == 0 {
                return Err(ToolError::Execution("invalid window handle".to_string()));
            }
            if IsIconic(hwnd) != 0 || IsZoomed(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            let ok = SetWindowPos(
                hwnd,
                0,
                x,
                y,
                width.max(80),
                height.max(60),
                SWP_NOZORDER | SWP_SHOWWINDOW,
            );
            if ok == 0 {
                return Err(ToolError::Execution("SetWindowPos failed".to_string()));
            }
        }
        Ok(())
    }

    pub fn terminate_pid(pid: u32) -> bool {
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if h == 0 {
                return false;
            }
            let ok = TerminateProcess(h, 1) != 0;
            CloseHandle(h);
            ok
        }
    }

    pub fn send_inputs(inputs: &[INPUT]) {
        if inputs.is_empty() {
            return;
        }
        unsafe {
            SendInput(
                inputs.len() as UINT,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }

    fn normalize_abs(x: i32, y: i32) -> (i32, i32) {
        let (vx, vy, vw, vh) = virtual_screen();
        let nx = (((x - vx) as i64 * 65535 + (vw as i64 / 2)) / (vw - 1).max(1) as i64)
            .clamp(0, 65535) as i32;
        let ny = (((y - vy) as i64 * 65535 + (vh as i64 / 2)) / (vh - 1).max(1) as i64)
            .clamp(0, 65535) as i32;
        (nx, ny)
    }

    pub fn move_cursor_instant(x: i32, y: i32) {
        let (nx, ny) = normalize_abs(x, y);
        let inp = INPUT {
            r#type: INPUT_MOUSE,
            u: INPUT_UNION {
                mi: MOUSEINPUT {
                    dx: nx,
                    dy: ny,
                    mouse_data: 0,
                    dw_flags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dw_extra_info: 0,
                },
            },
        };
        send_inputs(&[inp]);
        unsafe {
            let _ = SetCursorPos(x, y);
        }
    }

    pub fn mouse_button_event(button: &str, down: bool) -> Result<INPUT, ToolError> {
        let flag = match (button.to_ascii_lowercase().as_str(), down) {
            ("left" | "primary", true) => MOUSEEVENTF_LEFTDOWN,
            ("left" | "primary", false) => MOUSEEVENTF_LEFTUP,
            ("right" | "secondary", true) => MOUSEEVENTF_RIGHTDOWN,
            ("right" | "secondary", false) => MOUSEEVENTF_RIGHTUP,
            ("middle", true) => MOUSEEVENTF_MIDDLEDOWN,
            ("middle", false) => MOUSEEVENTF_MIDDLEUP,
            (other, _) => {
                return Err(ToolError::InvalidArgs(format!(
                    "unknown mouse button `{other}`"
                )))
            }
        };
        Ok(INPUT {
            r#type: INPUT_MOUSE,
            u: INPUT_UNION {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouse_data: 0,
                    dw_flags: flag,
                    time: 0,
                    dw_extra_info: 0,
                },
            },
        })
    }

    pub fn mouse_scroll(delta_x: i32, delta_y: i32) {
        let mut batch = Vec::new();
        if delta_y != 0 {
            batch.push(INPUT {
                r#type: INPUT_MOUSE,
                u: INPUT_UNION {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouse_data: delta_y as DWORD,
                        dw_flags: MOUSEEVENTF_WHEEL,
                        time: 0,
                        dw_extra_info: 0,
                    },
                },
            });
        }
        if delta_x != 0 {
            batch.push(INPUT {
                r#type: INPUT_MOUSE,
                u: INPUT_UNION {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouse_data: delta_x as DWORD,
                        dw_flags: MOUSEEVENTF_HWHEEL,
                        time: 0,
                        dw_extra_info: 0,
                    },
                },
            });
        }
        send_inputs(&batch);
    }

    pub fn map_vk(name: &str) -> Option<(WORD, bool)> {
        let n = name.trim().to_ascii_lowercase();
        let (vk, ext) = match n.as_str() {
            "ctrl" | "control" | "lctrl" | "lcontrol" => (0x11, false),
            "rctrl" | "rcontrol" => (0xA3, true),
            "alt" | "menu" | "lalt" => (0x12, false),
            "ralt" | "altgr" => (0xA5, true),
            "shift" | "lshift" => (0x10, false),
            "rshift" => (0xA1, false),
            "win" | "windows" | "meta" | "super" | "cmd" | "lwin" => (0x5B, true),
            "rwin" => (0x5C, true),
            "enter" | "return" => (0x0D, false),
            "esc" | "escape" => (0x1B, false),
            "tab" => (0x09, false),
            "space" | "spacebar" | " " => (0x20, false),
            "backspace" | "bs" | "back" => (0x08, false),
            "delete" | "del" => (0x2E, true),
            "insert" | "ins" => (0x2D, true),
            "home" => (0x24, true),
            "end" => (0x23, true),
            "pageup" | "pgup" | "prior" => (0x21, true),
            "pagedown" | "pgdn" | "next" => (0x22, true),
            "left" | "arrowleft" => (0x25, true),
            "up" | "arrowup" => (0x26, true),
            "right" | "arrowright" => (0x27, true),
            "down" | "arrowdown" => (0x28, true),
            "capslock" | "caps" => (0x14, false),
            "numlock" => (0x90, true),
            "scrolllock" => (0x91, false),
            "printscreen" | "prtsc" | "snapshot" => (0x2C, true),
            "pause" => (0x13, false),
            "apps" | "contextmenu" => (0x5D, true),
            "volume_mute" | "mute" => (0xAD, true),
            "volume_down" => (0xAE, true),
            "volume_up" => (0xAF, true),
            "media_next" => (0xB0, true),
            "media_prev" => (0xB1, true),
            "media_stop" => (0xB2, true),
            "media_play_pause" | "play_pause" => (0xB3, true),
            "-" | "minus" => (0xBD, false),
            "=" | "equal" | "equals" | "plus" => (0xBB, false),
            "[" | "bracketleft" => (0xDB, false),
            "]" | "bracketright" => (0xDD, false),
            "\\" | "backslash" => (0xDC, false),
            ";" | "semicolon" => (0xBA, false),
            "'" | "quote" => (0xDE, false),
            "," | "comma" => (0xBC, false),
            "." | "period" => (0xBE, false),
            "/" | "slash" => (0xBF, false),
            "`" | "backquote" | "grave" => (0xC0, false),
            _ => {
                if let Some(fnum) = n.strip_prefix('f').and_then(|s| s.parse::<u16>().ok()) {
                    if (1..=24).contains(&fnum) {
                        return Some((0x6F + fnum, false));
                    }
                }
                if n.len() == 1 {
                    let b = n.as_bytes()[0];
                    if b.is_ascii_lowercase() {
                        return Some(((b - b'a' + b'A') as WORD, false));
                    }
                    if b.is_ascii_digit() {
                        return Some((b as WORD, false));
                    }
                }
                return None;
            }
        };
        Some((vk, ext))
    }

    pub fn vk_input(vk: WORD, extended: bool, up: bool) -> INPUT {
        let mut flags = 0;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            u: INPUT_UNION {
                ki: KEYBDINPUT {
                    w_vk: vk,
                    w_scan: 0,
                    dw_flags: flags,
                    time: 0,
                    dw_extra_info: 0,
                },
            },
        }
    }

    pub fn send_hotkey_combo(keys: &[String]) -> Result<(), ToolError> {
        let mut resolved = Vec::with_capacity(keys.len());
        for k in keys {
            let trimmed = k.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some(vk) = map_vk(trimmed) else {
                return Err(ToolError::InvalidArgs(format!(
                    "unknown key name `{trimmed}`"
                )));
            };
            resolved.push(vk);
        }
        if resolved.is_empty() {
            return Err(ToolError::InvalidArgs("empty hotkey sequence".to_string()));
        }
        let mut seq = Vec::with_capacity(resolved.len() * 2);
        for &(vk, ext) in &resolved {
            seq.push(vk_input(vk, ext, false));
        }
        for &(vk, ext) in resolved.iter().rev() {
            seq.push(vk_input(vk, ext, true));
        }
        send_inputs(&seq);
        Ok(())
    }

    pub fn type_unicode_text(text: &str, delay_ms: u64) {
        let units: Vec<u16> = text.encode_utf16().collect();
        if delay_ms == 0 {
            let mut batch = Vec::with_capacity(units.len() * 2);
            for u in units {
                if u == b'\r' as u16 {
                    continue;
                }
                if u == b'\n' as u16 {
                    batch.push(vk_input(0x0D, false, false));
                    batch.push(vk_input(0x0D, false, true));
                    continue;
                }
                batch.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    u: INPUT_UNION {
                        ki: KEYBDINPUT {
                            w_vk: 0,
                            w_scan: u,
                            dw_flags: KEYEVENTF_UNICODE,
                            time: 0,
                            dw_extra_info: 0,
                        },
                    },
                });
                batch.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    u: INPUT_UNION {
                        ki: KEYBDINPUT {
                            w_vk: 0,
                            w_scan: u,
                            dw_flags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                            time: 0,
                            dw_extra_info: 0,
                        },
                    },
                });
            }
            for chunk in batch.chunks(128) {
                send_inputs(chunk);
                std::thread::sleep(Duration::from_millis(4));
            }
        } else {
            for u in units {
                if u == b'\r' as u16 {
                    continue;
                }
                if u == b'\n' as u16 {
                    send_inputs(&[vk_input(0x0D, false, false), vk_input(0x0D, false, true)]);
                } else {
                    send_inputs(&[
                        INPUT {
                            r#type: INPUT_KEYBOARD,
                            u: INPUT_UNION {
                                ki: KEYBDINPUT {
                                    w_vk: 0,
                                    w_scan: u,
                                    dw_flags: KEYEVENTF_UNICODE,
                                    time: 0,
                                    dw_extra_info: 0,
                                },
                            },
                        },
                        INPUT {
                            r#type: INPUT_KEYBOARD,
                            u: INPUT_UNION {
                                ki: KEYBDINPUT {
                                    w_vk: 0,
                                    w_scan: u,
                                    dw_flags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                                    time: 0,
                                    dw_extra_info: 0,
                                },
                            },
                        },
                    ]);
                }
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
        }
    }

    pub fn clipboard_get_text() -> Result<String, ToolError> {
        unsafe {
            if OpenClipboard(0) == 0 {
                return Err(ToolError::Execution("OpenClipboard failed".to_string()));
            }
            let h = GetClipboardData(CF_UNICODETEXT);
            if h == 0 {
                CloseClipboard();
                return Ok(String::new());
            }
            let ptr = GlobalLock(h) as *const u16;
            if ptr.is_null() {
                CloseClipboard();
                return Ok(String::new());
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < 1_048_576 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            GlobalUnlock(h);
            CloseClipboard();
            Ok(text)
        }
    }

    pub fn clipboard_set_text(text: &str) -> Result<(), ToolError> {
        let wide = to_wide(text);
        let bytes = wide.len() * std::mem::size_of::<u16>();
        unsafe {
            if OpenClipboard(0) == 0 {
                return Err(ToolError::Execution("OpenClipboard failed".to_string()));
            }
            EmptyClipboard();
            let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if hmem == 0 {
                CloseClipboard();
                return Err(ToolError::Execution("GlobalAlloc failed".to_string()));
            }
            let dst = GlobalLock(hmem) as *mut u16;
            if dst.is_null() {
                CloseClipboard();
                return Err(ToolError::Execution("GlobalLock failed".to_string()));
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
            GlobalUnlock(hmem);
            if SetClipboardData(CF_UNICODETEXT, hmem) == 0 {
                CloseClipboard();
                return Err(ToolError::Execution("SetClipboardData failed".to_string()));
            }
            CloseClipboard();
        }
        Ok(())
    }

    pub fn launch_shell_execute(target: &str, params: Option<&str>, cwd: Option<&str>) -> bool {
        let op_w = to_wide("open");
        let file_w = to_wide(target);
        let params_w = params.map(to_wide);
        let cwd_w = cwd.map(to_wide);
        unsafe {
            let r = ShellExecuteW(
                0,
                op_w.as_ptr(),
                file_w.as_ptr(),
                params_w.as_ref().map(|v| v.as_ptr()).unwrap_or(null()),
                cwd_w.as_ref().map(|v| v.as_ptr()).unwrap_or(null()),
                SW_SHOWNORMAL,
            );
            r > 32
        }
    }

    /// Captures a screen rectangle directly via Win32 GDI32 BitBlt + GetDIBits
    /// and encodes it as PNG with optional downscaling and cursor crosshair.
    pub fn capture_region_png(
        src_x: i32,
        src_y: i32,
        src_w: i32,
        src_h: i32,
        max_width: u32,
        show_cursor: bool,
    ) -> Result<(Vec<u8>, u32, u32, f64, f64), ToolError> {
        let w = src_w.max(1);
        let h = src_h.max(1);
        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];

        unsafe {
            let hdc_screen = GetDC(0);
            if hdc_screen == 0 {
                return Err(ToolError::Execution("GetDC(0) failed".to_string()));
            }
            let hdc_mem = CreateCompatibleDC(hdc_screen);
            let hbm = CreateCompatibleBitmap(hdc_screen, w, h);
            if hdc_mem == 0 || hbm == 0 {
                if hbm != 0 {
                    DeleteObject(hbm);
                }
                if hdc_mem != 0 {
                    DeleteDC(hdc_mem);
                }
                ReleaseDC(0, hdc_screen);
                return Err(ToolError::Execution("CreateCompatibleBitmap failed".to_string()));
            }
            let old = SelectObject(hdc_mem, hbm);
            let ok = BitBlt(hdc_mem, 0, 0, w, h, hdc_screen, src_x, src_y, SRCCOPY | CAPTUREBLT);
            if ok != 0 {
                let mut bmi = BITMAPINFO {
                    bmi_header: BITMAPINFOHEADER {
                        bi_size: std::mem::size_of::<BITMAPINFOHEADER>() as DWORD,
                        bi_width: w,
                        bi_height: -h, // top-down DIB
                        bi_planes: 1,
                        bi_bit_count: 32,
                        bi_compression: BI_RGB,
                        bi_size_image: 0,
                        bi_x_pels_per_meter: 0,
                        bi_y_pels_per_meter: 0,
                        bi_clr_used: 0,
                        bi_clr_important: 0,
                    },
                    bmi_colors: [RGBQUAD {
                        rgb_blue: 0,
                        rgb_green: 0,
                        rgb_red: 0,
                        rgb_reserved: 0,
                    }],
                };
                GetDIBits(
                    hdc_mem,
                    hbm,
                    0,
                    h as UINT,
                    bgra.as_mut_ptr(),
                    &mut bmi,
                    DIB_RGB_COLORS,
                );
            }
            SelectObject(hdc_mem, old);
            DeleteObject(hbm);
            DeleteDC(hdc_mem);
            ReleaseDC(0, hdc_screen);
            if ok == 0 {
                return Err(ToolError::Execution("BitBlt screen capture failed".to_string()));
            }
        }

        // Convert BGRA -> RGBA
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        for (src_px, dst_px) in bgra.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
            dst_px[0] = src_px[2];
            dst_px[1] = src_px[1];
            dst_px[2] = src_px[0];
            dst_px[3] = 255;
        }

        // Draw crisp cursor crosshair if cursor lies inside captured rect
        if show_cursor {
            let (cx, cy) = cursor_pos();
            let rx = cx - src_x;
            let ry = cy - src_y;
            if rx >= 0 && ry >= 0 && rx < w && ry < h {
                let mut plot = |px: i32, py: i32, col: [u8; 4]| {
                    if px >= 0 && py >= 0 && px < w && py < h {
                        let idx = ((py as usize) * (w as usize) + (px as usize)) * 4;
                        rgba[idx..idx + 4].copy_from_slice(&col);
                    }
                };
                for d in -10..=10 {
                    plot(rx + d, ry - 1, [0, 0, 0, 255]);
                    plot(rx + d, ry + 1, [0, 0, 0, 255]);
                    plot(rx - 1, ry + d, [0, 0, 0, 255]);
                    plot(rx + 1, ry + d, [0, 0, 0, 255]);
                }
                for d in -9..=9 {
                    plot(rx + d, ry, [239, 68, 68, 255]);
                    plot(rx, ry + d, [239, 68, 68, 255]);
                }
            }
        }

        // Optional clean nearest/box downscale when wider than max_width
        let (out_w, out_h, out_buf, scale_x, scale_y) =
            if max_width > 0 && (w as u32) > max_width {
                let tw = max_width;
                let th = (((h as u64) * (tw as u64)) / (w as u64)).max(1) as u32;
                let sx = (w as f64) / (tw as f64);
                let sy = (h as f64) / (th as f64);
                let mut scaled = vec![0u8; (tw as usize) * (th as usize) * 4];
                for dy in 0..th {
                    let sy0 = ((dy as f64) * sy).floor() as usize;
                    let sy1 = (((dy + 1) as f64) * sy).ceil().min(h as f64) as usize;
                    let sy1 = sy1.max(sy0 + 1).min(h as usize);
                    for dx in 0..tw {
                        let sx0 = ((dx as f64) * sx).floor() as usize;
                        let sx1 = (((dx + 1) as f64) * sx).ceil().min(w as f64) as usize;
                        let sx1 = sx1.max(sx0 + 1).min(w as usize);
                        let mut r_acc = 0u32;
                        let mut g_acc = 0u32;
                        let mut b_acc = 0u32;
                        let mut cnt = 0u32;
                        for py in sy0..sy1 {
                            for px in sx0..sx1 {
                                let i = (py * (w as usize) + px) * 4;
                                r_acc += rgba[i] as u32;
                                g_acc += rgba[i + 1] as u32;
                                b_acc += rgba[i + 2] as u32;
                                cnt += 1;
                            }
                        }
                        let di = ((dy as usize) * (tw as usize) + (dx as usize)) * 4;
                        let c = cnt.max(1);
                        scaled[di] = (r_acc / c) as u8;
                        scaled[di + 1] = (g_acc / c) as u8;
                        scaled[di + 2] = (b_acc / c) as u8;
                        scaled[di + 3] = 255;
                    }
                }
                (tw, th, scaled, sx, sy)
            } else {
                (w as u32, h as u32, rgba, 1.0, 1.0)
            };

        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, out_w, out_h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            let mut writer = enc
                .write_header()
                .map_err(|e| ToolError::Execution(format!("PNG header error: {e}")))?;
            writer
                .write_image_data(&out_buf)
                .map_err(|e| ToolError::Execution(format!("PNG encode error: {e}")))?;
        }
        Ok((png_bytes, out_w, out_h, scale_x, scale_y))
    }
}

#[cfg(windows)]
async fn run_ps_hidden(script: &str) -> Result<String, ToolError> {
    let wrapped = format!(
        "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); $OutputEncoding = [Console]::OutputEncoding;\n{script}"
    );
    let mut cmd = Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &wrapped,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .creation_flags(0x0800_0000);
    let out = tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| ToolError::Execution("UI Automation timed out after 20s".to_string()))?
        .map_err(|e| ToolError::Execution(e.to_string()))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() {
        return Err(ToolError::Execution(if stderr.is_empty() {
            stdout
        } else {
            stderr
        }));
    }
    Ok(stdout)
}

#[cfg(windows)]
async fn uia_snapshot(
    hwnd: Option<isize>,
    _max_depth: usize,
    max_elements: usize,
    interactive_only: bool,
    query: Option<&str>,
    control_type: Option<&str>,
) -> Result<Vec<UiElementRef>, ToolError> {
    let hwnd_expr = match hwnd {
        Some(h) if h != 0 => format!(
            "[System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]::new({h}))"
        ),
        _ => "[System.Windows.Automation.AutomationElement]::FocusedElement".to_string(),
    };
    let q_esc = query.unwrap_or("").replace('\'', "''").to_ascii_lowercase();
    let ct_esc = control_type
        .unwrap_or("")
        .replace('\'', "''")
        .to_ascii_lowercase();
    let inter_flag = if interactive_only { "$true" } else { "$false" };

    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, WindowsBase
$root = $null
try {{ $root = {hwnd_expr} }} catch {{}}
if (-not $root) {{
  try {{ $root = [System.Windows.Automation.AutomationElement]::FocusedElement }} catch {{}}
}}
if (-not $root) {{
  $root = [System.Windows.Automation.AutomationElement]::RootElement
}}
$isDesktopRoot = ($root -eq [System.Windows.Automation.AutomationElement]::RootElement)
if (-not $isDesktopRoot) {{
  $walker = [System.Windows.Automation.TreeWalker]::ControlViewWalker
  $cur = $root
  for ($k = 0; $k -lt 24; $k++) {{
    $p = $null
    try {{ $p = $walker.GetParent($cur) }} catch {{ break }}
    if (-not $p -or $p -eq [System.Windows.Automation.AutomationElement]::RootElement) {{ break }}
    $cur = $p
  }}
  $root = $cur
}}
$interactiveTypes = @('Button','Edit','Document','MenuItem','TabItem','ListItem','TreeItem','CheckBox','RadioButton','ComboBox','Hyperlink','Slider','SplitButton','DataItem','ToolBar','Spinner','Text')
$strictInteractive = @('Button','Edit','Document','MenuItem','TabItem','ListItem','TreeItem','CheckBox','RadioButton','ComboBox','Hyperlink','Slider','SplitButton','DataItem','ToolBar','Spinner')
$query = '{q_esc}'
$ctFilter = '{ct_esc}'
$interactiveOnly = {inter_flag}
$maxEl = {max_elements}
$results = New-Object System.Collections.Generic.List[object]
$scope = if ($isDesktopRoot) {{ [System.Windows.Automation.TreeScope]::Children }} else {{ [System.Windows.Automation.TreeScope]::Descendants }}
$nodes = $root.FindAll($scope, [System.Windows.Automation.Condition]::TrueCondition)
$idx = 0
$seen = 0
foreach ($el in $nodes) {{
  $seen++
  if ($results.Count -ge $maxEl -or $seen -gt 2500) {{ break }}
  try {{
    $c = $el.Current
    if ($c.IsOffscreen) {{ continue }}
    $ct = ($c.ControlType.ProgrammaticName -replace '^ControlType\.', '')
    $name = [string]$c.Name
    $aid = [string]$c.AutomationId
    $rect = $c.BoundingRectangle
    $validRect = (-not $rect.IsEmpty) -and ($rect.Width -gt 1) -and ($rect.Height -gt 1) -and (-not [double]::IsInfinity($rect.X)) -and (-not [double]::IsInfinity($rect.Y))
    if (-not $validRect) {{ continue }}
    $isStrict = $strictInteractive -contains $ct
    $hasLabel = (-not [string]::IsNullOrWhiteSpace($name)) -or (-not [string]::IsNullOrWhiteSpace($aid))
    $include = if ($interactiveOnly) {{ $isStrict -and ($hasLabel -or $ct -eq 'Edit' -or $ct -eq 'Document') }} else {{ ($interactiveTypes -contains $ct) -and $hasLabel }}
    if ($include -and $ctFilter -ne '') {{
      if ($ct.ToLowerInvariant() -ne $ctFilter) {{ $include = $false }}
    }}
    if ($include -and $query -ne '') {{
      if (($name.ToLowerInvariant() -notlike "*$query*") -and ($aid.ToLowerInvariant() -notlike "*$query*") -and ($ct.ToLowerInvariant() -notlike "*$query*")) {{
        $include = $false
      }}
    }}
    if ($include) {{
      $val = ''
      try {{
        $vp = $null
        if ($el.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$vp)) {{
          $val = [string]$vp.Current.Value
          if ($val.Length -gt 160) {{ $val = $val.Substring(0, 160) }}
        }}
      }} catch {{}}
      $idx++
      $rx = [int][Math]::Round($rect.X)
      $ry = [int][Math]::Round($rect.Y)
      $rw = [int][Math]::Round($rect.Width)
      $rh = [int][Math]::Round($rect.Height)
      $results.Add([ordered]@{{
        ref = "@e$idx"
        name = if ($name.Length -gt 140) {{ $name.Substring(0, 140) }} else {{ $name }}
        controlType = $ct
        automationId = $aid
        value = $val
        enabled = [bool]$c.IsEnabled
        focused = [bool]$c.HasKeyboardFocus
        x = $rx
        y = $ry
        width = $rw
        height = $rh
        centerX = [int]($rx + $rw / 2)
        centerY = [int]($ry + $rh / 2)
      }})
    }}
  }} catch {{}}
}}
if ($results.Count -eq 0) {{ '[]' }} else {{ ConvertTo-Json -InputObject $results.ToArray() -Depth 4 -Compress }}
"#
    );

    let out = run_ps_hidden(&script).await?;
    let trimmed = out.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Ok(Vec::new());
    }
    let parsed: Vec<UiElementRef> = serde_json::from_str(trimmed).map_err(|e| {
        ToolError::Execution(format!("Failed to parse UIA snapshot JSON: {e}"))
    })?;
    Ok(parsed)
}

#[cfg(windows)]
fn parse_coords_or_ref(args: &Value) -> Result<Option<(i32, i32)>, ToolError> {
    if let Some(r) = args.get("ref").and_then(Value::as_str) {
        let el = lookup_snapshot_ref(r).ok_or_else(|| {
            ToolError::InvalidArgs(format!(
                "element ref `{r}` not found in snapshot cache; run action='snapshot' first"
            ))
        })?;
        return Ok(Some((el.center_x, el.center_y)));
    }
    let x = args.get("x").and_then(Value::as_i64);
    let y = args.get("y").and_then(Value::as_i64);
    match (x, y) {
        (Some(xv), Some(yv)) => Ok(Some((xv as i32, yv as i32))),
        (None, None) => Ok(None),
        _ => Err(ToolError::InvalidArgs(
            "both `x` and `y` coordinates must be provided together".to_string(),
        )),
    }
}

#[cfg(windows)]
fn parse_hotkey_tokens(args: &Value) -> Result<Vec<String>, ToolError> {
    if let Some(arr) = args.get("keys").and_then(Value::as_array) {
        let list: Vec<String> = arr
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
        if !list.is_empty() {
            return Ok(list);
        }
    }
    let raw = args
        .get("keys")
        .or_else(|| args.get("key"))
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidArgs("missing `keys` or `key` argument".to_string()))?
        .trim();
    if raw.is_empty() {
        return Err(ToolError::InvalidArgs("empty `keys` argument".to_string()));
    }
    // Support legacy SendKeys shorthand like ^c, %{TAB}, {ENTER} as well as modern ctrl+c
    if raw.starts_with('^') && raw.len() == 2 {
        return Ok(vec!["ctrl".to_string(), raw[1..].to_string()]);
    }
    if raw.starts_with('%') && raw.len() == 2 {
        return Ok(vec!["alt".to_string(), raw[1..].to_string()]);
    }
    let cleaned = raw
        .trim_start_matches('{')
        .trim_end_matches('}');
    if cleaned.contains('+') && cleaned.len() > 1 {
        Ok(cleaned
            .split('+')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect())
    } else {
        Ok(vec![cleaned.to_string()])
    }
}

#[cfg(windows)]
fn perform_click(
    x: Option<i32>,
    y: Option<i32>,
    button: &str,
    clicks: u32,
    modifiers: &[String],
) -> Result<(i32, i32), ToolError> {
    if let (Some(tx), Some(ty)) = (x, y) {
        win32::move_cursor_instant(tx, ty);
        std::thread::sleep(Duration::from_millis(12));
    }
    let (fx, fy) = win32::cursor_pos();

    let mut mod_vks = Vec::new();
    for m in modifiers {
        if let Some(vk) = win32::map_vk(m) {
            mod_vks.push(vk);
        }
    }
    for &(vk, ext) in &mod_vks {
        win32::send_inputs(&[win32::vk_input(vk, ext, false)]);
    }

    let down = win32::mouse_button_event(button, true)?;
    let up = win32::mouse_button_event(button, false)?;
    for i in 0..clicks.clamp(1, 3) {
        win32::send_inputs(&[down, up]);
        if i + 1 < clicks {
            std::thread::sleep(Duration::from_millis(45));
        }
    }

    for &(vk, ext) in mod_vks.iter().rev() {
        win32::send_inputs(&[win32::vk_input(vk, ext, true)]);
    }
    Ok((fx, fy))
}

#[cfg(windows)]
async fn execute_windows_action(args: &Value, workspace_dir: &Path) -> Result<Value, ToolError> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidArgs("missing `action` argument".to_string()))?
        .trim();

    match action {
        "status" => {
            let (vx, vy, vw, vh) = win32::virtual_screen();
            let (cx, cy) = win32::cursor_pos();
            let monitors = win32::list_monitors();
            let windows = win32::list_windows(true, None);
            let active = win32::foreground_window();
            let elevated = win32::is_admin();
            Ok(json!({
                "ok": true,
                "ready": true,
                "platform": "windows",
                "backend": "onethy-native-win32",
                "mcpRequired": false,
                "elevated": elevated,
                "virtualScreen": { "x": vx, "y": vy, "width": vw, "height": vh },
                "monitors": monitors,
                "cursor": { "x": cx, "y": cy },
                "activeWindow": active,
                "windowCount": windows.len(),
                "capabilities": [
                    "screenshot", "mouse_move", "click", "double_click", "right_click",
                    "drag", "scroll", "type_text", "hotkey", "list_windows", "focus_window",
                    "window_action", "move_resize_window", "launch_app", "kill_app",
                    "snapshot", "find_element", "clipboard", "wait", "batch"
                ]
            }))
        }

        "cursor" | "pixel_color" => {
            let (cx, cy) = match (
                args.get("x").and_then(Value::as_i64),
                args.get("y").and_then(Value::as_i64),
            ) {
                (Some(x), Some(y)) => (x as i32, y as i32),
                _ => win32::cursor_pos(),
            };
            let (r, g, b) = win32::pixel_color(cx, cy);
            Ok(json!({
                "ok": true,
                "x": cx,
                "y": cy,
                "rgb": [r, g, b],
                "hex": format!("#{r:02X}{g:02X}{b:02X}")
            }))
        }

        "screenshot" => {
            let (vx, vy, vw, vh) = win32::virtual_screen();
            let (src_x, src_y, src_w, src_h) = if let (Some(x), Some(y), Some(w), Some(h)) = (
                args.get("x").and_then(Value::as_i64),
                args.get("y").and_then(Value::as_i64),
                args.get("width").and_then(Value::as_i64),
                args.get("height").and_then(Value::as_i64),
            ) {
                (x as i32, y as i32, w as i32, h as i32)
            } else if let Some(win) = win32::resolve_window(args) {
                let rx = win.rect["x"].as_i64().unwrap_or(vx as i64) as i32;
                let ry = win.rect["y"].as_i64().unwrap_or(vy as i64) as i32;
                let rw = win.rect["width"].as_i64().unwrap_or(vw as i64) as i32;
                let rh = win.rect["height"].as_i64().unwrap_or(vh as i64) as i32;
                (rx, ry, rw, rh)
            } else if let Some(mon_idx) = args.get("monitor").and_then(Value::as_u64) {
                let mons = win32::list_monitors();
                let m = mons.get(mon_idx as usize).ok_or_else(|| {
                    ToolError::InvalidArgs(format!(
                        "monitor index {mon_idx} out of range ({} monitors)",
                        mons.len()
                    ))
                })?;
                (m.x, m.y, m.width, m.height)
            } else {
                (vx, vy, vw, vh)
            };

            let max_width = args
                .get("maxWidth")
                .or_else(|| args.get("max_width"))
                .and_then(Value::as_u64)
                .unwrap_or(1440) as u32;
            let show_cursor = args
                .get("showCursor")
                .or_else(|| args.get("show_cursor"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let include_data_url = args
                .get("includeDataUrl")
                .or_else(|| args.get("include_data_url"))
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let out_path: PathBuf = match args.get("path").and_then(Value::as_str) {
                Some(p) if !p.trim().is_empty() => resolve_workspace_path(workspace_dir, p)?,
                _ => std::env::temp_dir()
                    .join(format!("onethy-desktop-{}.png", uuid::Uuid::new_v4())),
            };

            let (png_bytes, out_w, out_h, scale_x, scale_y) = tokio::task::spawn_blocking(move || {
                win32::capture_region_png(src_x, src_y, src_w, src_h, max_width, show_cursor)
            })
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))??;

            if let Some(parent) = out_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&out_path, &png_bytes)
                .map_err(|e| ToolError::Execution(format!("failed to save screenshot: {e}")))?;

            let mut resp = json!({
                "ok": true,
                "path": out_path.display().to_string(),
                "width": out_w,
                "height": out_h,
                "screenWidth": src_w,
                "screenHeight": src_h,
                "originX": src_x,
                "originY": src_y,
                "scaleX": scale_x,
                "scaleY": scale_y,
                "bytes": png_bytes.len(),
                "mime": "image/png"
            });
            if include_data_url {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
                resp["dataUrl"] = json!(format!("data:image/png;base64,{b64}"));
            }
            Ok(resp)
        }

        "mouse_move" => {
            let Some((tx, ty)) = parse_coords_or_ref(args)? else {
                return Err(ToolError::InvalidArgs(
                    "mouse_move requires `x` and `y` or `ref`".to_string(),
                ));
            };
            let smooth = args.get("smooth").and_then(Value::as_bool).unwrap_or(false);
            let steps = args
                .get("steps")
                .and_then(Value::as_u64)
                .unwrap_or(12)
                .clamp(2, 60) as i32;
            let duration_ms = args
                .get("durationMs")
                .and_then(Value::as_u64)
                .unwrap_or(180)
                .min(2000);
            tokio::task::spawn_blocking(move || {
                if smooth {
                    let (sx, sy) = win32::cursor_pos();
                    let sleep_step = Duration::from_millis((duration_ms / steps as u64).max(4));
                    for i in 1..=steps {
                        let cx = sx + ((tx - sx) * i) / steps;
                        let cy = sy + ((ty - sy) * i) / steps;
                        win32::move_cursor_instant(cx, cy);
                        std::thread::sleep(sleep_step);
                    }
                } else {
                    win32::move_cursor_instant(tx, ty);
                }
            })
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
            Ok(json!({ "ok": true, "x": tx, "y": ty }))
        }

        "click" | "double_click" | "right_click" | "middle_click" => {
            let mut coords = parse_coords_or_ref(args)?;
            let mut matched_ref: Option<UiElementRef> = None;
            if coords.is_none() {
                if let Some(q) = args.get("query").and_then(Value::as_str) {
                    let hwnd = win32::resolve_window(args).map(|w| w.hwnd_int);
                    let ct = args.get("controlType").and_then(Value::as_str);
                    let found = uia_snapshot(hwnd, 6, 40, false, Some(q), ct).await?;
                    if let Some(first) = found.first() {
                        coords = Some((first.center_x, first.center_y));
                        matched_ref = Some(first.clone());
                    } else {
                        return Err(ToolError::Execution(format!(
                            "no UI element matching `{q}` found"
                        )));
                    }
                }
            }
            let button = match action {
                "right_click" => "right".to_string(),
                "middle_click" => "middle".to_string(),
                _ => args
                    .get("button")
                    .and_then(Value::as_str)
                    .unwrap_or("left")
                    .to_string(),
            };
            let clicks = match action {
                "double_click" => 2,
                _ => args.get("clicks").and_then(Value::as_u64).unwrap_or(1) as u32,
            };
            let modifiers: Vec<String> = args
                .get("modifiers")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let (tx, ty) = coords.map(|(x, y)| (Some(x), Some(y))).unwrap_or((None, None));
            let btn_clone = button.clone();
            let (fx, fy) = tokio::task::spawn_blocking(move || {
                perform_click(tx, ty, &btn_clone, clicks, &modifiers)
            })
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))??;
            Ok(json!({
                "ok": true,
                "action": action,
                "x": fx,
                "y": fy,
                "button": button,
                "clicks": clicks,
                "element": matched_ref
            }))
        }

        "mouse_down" | "mouse_up" => {
            let coords = parse_coords_or_ref(args)?;
            let button = args
                .get("button")
                .and_then(Value::as_str)
                .unwrap_or("left")
                .to_string();
            let down = action == "mouse_down";
            let (fx, fy) = tokio::task::spawn_blocking(move || -> Result<(i32, i32), ToolError> {
                if let (Some((x, y)), true) = (coords, true) {
                    win32::move_cursor_instant(x, y);
                    std::thread::sleep(Duration::from_millis(10));
                }
                let ev = win32::mouse_button_event(&button, down)?;
                win32::send_inputs(&[ev]);
                Ok(win32::cursor_pos())
            })
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))??;
            Ok(json!({ "ok": true, "action": action, "x": fx, "y": fy }))
        }

        "drag" => {
            let (sx, sy) = if let Some(fr) = args.get("fromRef").and_then(Value::as_str) {
                let el = lookup_snapshot_ref(fr).ok_or_else(|| {
                    ToolError::InvalidArgs(format!("fromRef `{fr}` not found in snapshot"))
                })?;
                (el.center_x, el.center_y)
            } else {
                let x = args
                    .get("fromX")
                    .or_else(|| args.get("from_x"))
                    .and_then(Value::as_i64)
                    .ok_or_else(|| ToolError::InvalidArgs("drag requires fromX/fromY or fromRef".into()))?;
                let y = args
                    .get("fromY")
                    .or_else(|| args.get("from_y"))
                    .and_then(Value::as_i64)
                    .ok_or_else(|| ToolError::InvalidArgs("drag requires fromX/fromY or fromRef".into()))?;
                (x as i32, y as i32)
            };
            let (tx, ty) = if let Some(tr) = args.get("toRef").and_then(Value::as_str) {
                let el = lookup_snapshot_ref(tr).ok_or_else(|| {
                    ToolError::InvalidArgs(format!("toRef `{tr}` not found in snapshot"))
                })?;
                (el.center_x, el.center_y)
            } else {
                let x = args
                    .get("toX")
                    .or_else(|| args.get("to_x"))
                    .and_then(Value::as_i64)
                    .ok_or_else(|| ToolError::InvalidArgs("drag requires toX/toY or toRef".into()))?;
                let y = args
                    .get("toY")
                    .or_else(|| args.get("to_y"))
                    .and_then(Value::as_i64)
                    .ok_or_else(|| ToolError::InvalidArgs("drag requires toX/toY or toRef".into()))?;
                (x as i32, y as i32)
            };
            let button = args
                .get("button")
                .and_then(Value::as_str)
                .unwrap_or("left")
                .to_string();
            let steps = args
                .get("steps")
                .and_then(Value::as_u64)
                .unwrap_or(18)
                .clamp(4, 80) as i32;
            let duration_ms = args
                .get("durationMs")
                .and_then(Value::as_u64)
                .unwrap_or(280)
                .min(3000);
            tokio::task::spawn_blocking(move || -> Result<(), ToolError> {
                win32::move_cursor_instant(sx, sy);
                std::thread::sleep(Duration::from_millis(20));
                let down = win32::mouse_button_event(&button, true)?;
                let up = win32::mouse_button_event(&button, false)?;
                win32::send_inputs(&[down]);
                let sleep_step = Duration::from_millis((duration_ms / steps as u64).max(6));
                for i in 1..=steps {
                    let cx = sx + ((tx - sx) * i) / steps;
                    let cy = sy + ((ty - sy) * i) / steps;
                    win32::move_cursor_instant(cx, cy);
                    std::thread::sleep(sleep_step);
                }
                std::thread::sleep(Duration::from_millis(20));
                win32::send_inputs(&[up]);
                Ok(())
            })
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))??;
            Ok(json!({ "ok": true, "from": [sx, sy], "to": [tx, ty] }))
        }

        "scroll" => {
            let coords = parse_coords_or_ref(args)?;
            let amount = args.get("amount").and_then(Value::as_i64).unwrap_or(3) as i32;
            let (dx, dy) = match args.get("direction").and_then(Value::as_str) {
                Some("up") => (0, amount * 120),
                Some("down") => (0, -amount * 120),
                Some("right") => (amount * 120, 0),
                Some("left") => (-amount * 120, 0),
                _ => (
                    args.get("deltaX").and_then(Value::as_i64).unwrap_or(0) as i32,
                    args.get("deltaY").and_then(Value::as_i64).unwrap_or(-360) as i32,
                ),
            };
            tokio::task::spawn_blocking(move || {
                if let Some((x, y)) = coords {
                    win32::move_cursor_instant(x, y);
                    std::thread::sleep(Duration::from_millis(12));
                }
                win32::mouse_scroll(dx, dy);
            })
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
            Ok(json!({ "ok": true, "deltaX": dx, "deltaY": dy }))
        }

        "type_text" => {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("type_text requires `text`".to_string()))?
                .to_string();
            let coords = parse_coords_or_ref(args)?;
            let clear_first = args
                .get("clearFirst")
                .or_else(|| args.get("clear_first"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let press_enter = args
                .get("pressEnter")
                .or_else(|| args.get("press_enter"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let via_clipboard = args
                .get("viaClipboard")
                .or_else(|| args.get("via_clipboard"))
                .and_then(Value::as_bool)
                .unwrap_or(text.chars().count() > 240);
            let delay_ms = args
                .get("delayMs")
                .or_else(|| args.get("delay_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(200);
            let char_count = text.chars().count();
            tokio::task::spawn_blocking(move || -> Result<(), ToolError> {
                if let Some((x, y)) = coords {
                    perform_click(Some(x), Some(y), "left", 1, &[])?;
                    std::thread::sleep(Duration::from_millis(40));
                }
                if clear_first {
                    win32::send_hotkey_combo(&["ctrl".to_string(), "a".to_string()])?;
                    std::thread::sleep(Duration::from_millis(20));
                    win32::send_hotkey_combo(&["backspace".to_string()])?;
                    std::thread::sleep(Duration::from_millis(20));
                }
                if via_clipboard {
                    win32::clipboard_set_text(&text)?;
                    std::thread::sleep(Duration::from_millis(20));
                    win32::send_hotkey_combo(&["ctrl".to_string(), "v".to_string()])?;
                } else {
                    win32::type_unicode_text(&text, delay_ms);
                }
                if press_enter {
                    std::thread::sleep(Duration::from_millis(20));
                    win32::send_hotkey_combo(&["enter".to_string()])?;
                }
                Ok(())
            })
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))??;
            Ok(json!({
                "ok": true,
                "chars": char_count,
                "viaClipboard": via_clipboard,
                "pressEnter": press_enter
            }))
        }

        "hotkey" | "press_key" | "send_keys" => {
            let tokens = parse_hotkey_tokens(args)?;
            let repeat = args
                .get("repeat")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 50) as usize;
            let tokens_clone = tokens.clone();
            tokio::task::spawn_blocking(move || -> Result<(), ToolError> {
                for i in 0..repeat {
                    win32::send_hotkey_combo(&tokens_clone)?;
                    if i + 1 < repeat {
                        std::thread::sleep(Duration::from_millis(35));
                    }
                }
                Ok(())
            })
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))??;
            Ok(json!({ "ok": true, "keys": tokens, "repeat": repeat }))
        }

        "key_down" | "key_up" => {
            let key = args
                .get("key")
                .or_else(|| args.get("keys"))
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs(format!("{action} requires `key`")))?;
            let Some((vk, ext)) = win32::map_vk(key) else {
                return Err(ToolError::InvalidArgs(format!("unknown key `{key}`")));
            };
            let up = action == "key_up";
            win32::send_inputs(&[win32::vk_input(vk, ext, up)]);
            Ok(json!({ "ok": true, "action": action, "key": key }))
        }

        "list_windows" | "list-windows" => {
            let include_minimized = args
                .get("includeMinimized")
                .or_else(|| args.get("include_minimized"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let filter = args.get("filter").and_then(Value::as_str);
            let windows = win32::list_windows(include_minimized, filter);
            Ok(json!({
                "ok": true,
                "count": windows.len(),
                "windows": windows
            }))
        }

        "focus_window" | "focus" => {
            let win = win32::resolve_window(args).ok_or_else(|| {
                ToolError::Execution(
                    "target window not found (pass `hwnd`, `title`, `process`, or `pid`)"
                        .to_string(),
                )
            })?;
            let ok = win32::focus_hwnd(win.hwnd_int);
            Ok(json!({ "ok": ok, "window": win }))
        }

        "window_action" => {
            let op = args
                .get("op")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("window_action requires `op`".to_string()))?;
            let win = win32::resolve_window(args)
                .or_else(win32::foreground_window)
                .ok_or_else(|| ToolError::Execution("target window not found".to_string()))?;
            win32::window_operation(win.hwnd_int, op)?;
            Ok(json!({ "ok": true, "op": op, "window": win }))
        }

        "move_resize_window" => {
            let win = win32::resolve_window(args)
                .or_else(win32::foreground_window)
                .ok_or_else(|| ToolError::Execution("target window not found".to_string()))?;
            let x = args
                .get("x")
                .and_then(Value::as_i64)
                .unwrap_or_else(|| win.rect["x"].as_i64().unwrap_or(0)) as i32;
            let y = args
                .get("y")
                .and_then(Value::as_i64)
                .unwrap_or_else(|| win.rect["y"].as_i64().unwrap_or(0)) as i32;
            let w = args
                .get("width")
                .and_then(Value::as_i64)
                .unwrap_or_else(|| win.rect["width"].as_i64().unwrap_or(900)) as i32;
            let h = args
                .get("height")
                .and_then(Value::as_i64)
                .unwrap_or_else(|| win.rect["height"].as_i64().unwrap_or(650)) as i32;
            win32::move_resize_hwnd(win.hwnd_int, x, y, w, h)?;
            Ok(json!({
                "ok": true,
                "hwnd": win.hwnd,
                "rect": { "x": x, "y": y, "width": w, "height": h }
            }))
        }

        "launch_app" => {
            let target = args
                .get("target")
                .or_else(|| args.get("path"))
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("launch_app requires `target`".to_string()))?
                .trim()
                .to_string();
            let cli_args: Vec<String> = args
                .get("args")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let cwd = args.get("cwd").and_then(Value::as_str).map(ToString::to_string);
            let wait_ms = args
                .get("waitMs")
                .or_else(|| args.get("wait_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(600)
                .min(10_000);

            let lower = target.to_ascii_lowercase();
            let launched = if lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("ms-settings:")
                || lower.starts_with("mailto:")
                || cli_args.is_empty()
            {
                let params_str = if cli_args.is_empty() {
                    None
                } else {
                    Some(cli_args.join(" "))
                };
                if win32::launch_shell_execute(&target, params_str.as_deref(), cwd.as_deref()) {
                    json!({ "ok": true, "target": target, "method": "ShellExecuteW" })
                } else {
                    let mut cmd = std::process::Command::new(&target);
                    if !cli_args.is_empty() {
                        cmd.args(&cli_args);
                    }
                    if let Some(ref d) = cwd {
                        cmd.current_dir(d);
                    }
                    let child = cmd
                        .spawn()
                        .map_err(|e| ToolError::Execution(format!("failed to launch `{target}`: {e}")))?;
                    json!({ "ok": true, "target": target, "pid": child.id(), "method": "CreateProcess" })
                }
            } else {
                let mut cmd = std::process::Command::new(&target);
                cmd.args(&cli_args);
                if let Some(ref d) = cwd {
                    cmd.current_dir(d);
                }
                let child = cmd
                    .spawn()
                    .map_err(|e| ToolError::Execution(format!("failed to launch `{target}`: {e}")))?;
                json!({ "ok": true, "target": target, "pid": child.id(), "method": "CreateProcess" })
            };
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            Ok(launched)
        }

        "kill_app" => {
            let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
            if let Some(pid) = args.get("pid").and_then(Value::as_u64) {
                let ok = win32::terminate_pid(pid as u32);
                return Ok(json!({ "ok": ok, "pid": pid }));
            }
            if let Some(win) = win32::resolve_window(args) {
                if force {
                    let ok = win32::terminate_pid(win.pid);
                    return Ok(json!({ "ok": ok, "pid": win.pid, "window": win.title, "forced": true }));
                }
                win32::window_operation(win.hwnd_int, "close")?;
                return Ok(json!({ "ok": true, "pid": win.pid, "window": win.title, "forced": false }));
            }
            Err(ToolError::Execution(
                "target process/window not found (pass `pid`, `hwnd`, `title`, or `process`)"
                    .to_string(),
            ))
        }

        "list_processes" => {
            let filter = args.get("filter").and_then(Value::as_str).unwrap_or("").replace('\'', "''");
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(40).clamp(1, 200);
            let script = format!(
                "$f = '{filter}'; $p = Get-Process | Where-Object {{ if ($f -ne '') {{ $_.ProcessName -like \"*$f*\" -or $_.MainWindowTitle -like \"*$f*\" }} else {{ $true }} }} | Sort-Object WorkingSet64 -Descending | Select-Object -First {limit} Id, ProcessName, MainWindowTitle, @{{n='MemoryMB';e={{[Math]::Round($_.WorkingSet64/1MB,1)}}}}; if ($p) {{ ConvertTo-Json -InputObject @($p) -Compress }} else {{ '[]' }}"
            );
            let out = run_ps_hidden(&script).await?;
            let list: Value = serde_json::from_str(&out).unwrap_or_else(|_| json!([]));
            Ok(json!({ "ok": true, "processes": list }))
        }

        "snapshot" | "find_element" => {
            let target_win = win32::resolve_window(args).or_else(win32::foreground_window);
            let hwnd = target_win.as_ref().map(|w| w.hwnd_int);
            let max_depth = args
                .get("maxDepth")
                .or_else(|| args.get("max_depth"))
                .and_then(Value::as_u64)
                .unwrap_or(6)
                .clamp(1, 14) as usize;
            let max_elements = args
                .get("maxElements")
                .or_else(|| args.get("max_elements"))
                .and_then(Value::as_u64)
                .unwrap_or(140)
                .clamp(1, 300) as usize;
            let interactive_only = args
                .get("interactiveOnly")
                .or_else(|| args.get("interactive_only"))
                .and_then(Value::as_bool)
                .unwrap_or(action == "snapshot");
            let query = args.get("query").and_then(Value::as_str);
            let control_type = args
                .get("controlType")
                .or_else(|| args.get("control_type"))
                .and_then(Value::as_str);
            let elements =
                uia_snapshot(hwnd, max_depth, max_elements, interactive_only, query, control_type)
                    .await?;
            if action == "snapshot" || !elements.is_empty() {
                store_snapshot_refs(&elements);
            }
            Ok(json!({
                "ok": true,
                "window": target_win,
                "count": elements.len(),
                "elements": elements
            }))
        }

        "clipboard_get" => {
            let text = win32::clipboard_get_text()?;
            Ok(json!({ "ok": true, "text": text, "chars": text.chars().count() }))
        }

        "clipboard_set" => {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("clipboard_set requires `text`".to_string()))?;
            win32::clipboard_set_text(text)?;
            Ok(json!({ "ok": true, "chars": text.chars().count() }))
        }

        "wait" => {
            if let Some(title) = args
                .get("forWindow")
                .or_else(|| args.get("for_window"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let timeout = Duration::from_millis(
                    args.get("timeoutMs")
                        .or_else(|| args.get("timeout_ms"))
                        .and_then(Value::as_u64)
                        .unwrap_or(10_000)
                        .min(60_000),
                );
                let start = Instant::now();
                loop {
                    let matches = win32::list_windows(true, Some(title));
                    if let Some(w) = matches.into_iter().next() {
                        return Ok(json!({
                            "ok": true,
                            "found": true,
                            "elapsedMs": start.elapsed().as_millis(),
                            "window": w
                        }));
                    }
                    if start.elapsed() >= timeout {
                        return Err(ToolError::Execution(format!(
                            "timed out waiting for window `{title}`"
                        )));
                    }
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
            }
            let ms = args
                .get("ms")
                .and_then(Value::as_u64)
                .unwrap_or(500)
                .min(30_000);
            tokio::time::sleep(Duration::from_millis(ms)).await;
            Ok(json!({ "ok": true, "waitedMs": ms }))
        }

        "batch" => {
            let steps = args
                .get("steps")
                .and_then(Value::as_array)
                .ok_or_else(|| ToolError::InvalidArgs("batch requires `steps` array".to_string()))?;
            let continue_on_error = args
                .get("continueOnError")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut results = Vec::with_capacity(steps.len());
            let mut last_screenshot_path: Option<String> = None;
            for (idx, step) in steps.iter().enumerate() {
                if step.get("action").and_then(Value::as_str) == Some("batch") {
                    return Err(ToolError::InvalidArgs(
                        "nested batch actions are not allowed".to_string(),
                    ));
                }
                match Box::pin(execute_windows_action(step, workspace_dir)).await {
                    Ok(val) => {
                        if let Some(p) = val.get("path").and_then(Value::as_str) {
                            if p.ends_with(".png") {
                                last_screenshot_path = Some(p.to_string());
                            }
                        }
                        results.push(json!({ "step": idx, "ok": true, "result": val }));
                    }
                    Err(err) => {
                        if !continue_on_error {
                            return Err(ToolError::Execution(format!(
                                "batch step {idx} failed: {err}"
                            )));
                        }
                        results.push(json!({ "step": idx, "ok": false, "error": err.to_string() }));
                    }
                }
            }
            let mut out = json!({
                "ok": true,
                "completed": results.len(),
                "results": results
            });
            if let Some(p) = last_screenshot_path {
                out["path"] = json!(p);
            }
            Ok(out)
        }

        other => Err(ToolError::InvalidArgs(format!(
            "unknown desktop_control action `{other}`"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definition_exposes_all_core_computer_use_actions() {
        let def = tool_definition();
        assert_eq!(def.name, "desktop_control");
        let actions = def.input_schema["properties"]["action"]["enum"]
            .as_array()
            .expect("actions enum");
        for required in [
            "status",
            "screenshot",
            "click",
            "double_click",
            "right_click",
            "drag",
            "scroll",
            "type_text",
            "hotkey",
            "list_windows",
            "focus_window",
            "window_action",
            "move_resize_window",
            "launch_app",
            "snapshot",
            "find_element",
            "clipboard_get",
            "clipboard_set",
            "batch",
        ] {
            assert!(
                actions.iter().any(|v| v.as_str() == Some(required)),
                "missing action {required}"
            );
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn native_status_windows_and_screenshot_work() {
        let cwd = std::env::temp_dir();
        let st = execute_action(&json!({ "action": "status" }), &cwd)
            .await
            .expect("status");
        assert_eq!(st["ok"], true);
        assert_eq!(st["backend"], "onethy-native-win32");
        assert_eq!(st["mcpRequired"], false);
        assert!(st["virtualScreen"]["width"].as_i64().unwrap_or(0) > 0);

        let wins = execute_action(&json!({ "action": "list_windows" }), &cwd)
            .await
            .expect("list_windows");
        assert_eq!(wins["ok"], true);

        let shot = execute_action(
            &json!({ "action": "screenshot", "maxWidth": 640 }),
            &cwd,
        )
        .await
        .expect("screenshot");
        assert_eq!(shot["ok"], true);
        let p = PathBuf::from(shot["path"].as_str().expect("path"));
        assert!(p.is_file());
        let _ = std::fs::remove_file(p);

        let snap = execute_action(
            &json!({ "action": "snapshot", "maxElements": 25 }),
            &cwd,
        )
        .await
        .expect("snapshot");
        assert_eq!(snap["ok"], true);
        let count = snap["count"].as_u64().unwrap_or(0);
        println!(
            "UIA snapshot ok: window={:?} count={} sample={:?}",
            snap["window"]["title"].as_str(),
            count,
            snap["elements"]
                .as_array()
                .map(|arr| arr.iter().take(5).map(|e| format!("{}:{}({})", e["ref"].as_str().unwrap_or(""), e["controlType"].as_str().unwrap_or(""), e["name"].as_str().unwrap_or(""))).collect::<Vec<_>>())
        );
        assert!(count > 0, "expected UIA snapshot to discover live elements");
    }
}
