use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Quit,
}

pub fn tray_window_class(data_dir: &Path) -> String {
    use sha2::{Digest, Sha256};

    let canonical = dunce::canonicalize(data_dir)
        .or_else(|_| std::path::absolute(data_dir))
        .unwrap_or_else(|_| data_dir.to_path_buf());
    let normalized = canonical.to_string_lossy().to_lowercase();
    let digest = Sha256::digest(normalized.as_bytes());
    let mut hash = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hash, "{byte:02x}");
    }
    format!("YiCodeTrayWindow_{hash}")
}

pub fn try_activate_existing_instance(data_dir: &Path) -> bool {
    if cfg!(any(test, feature = "acp-smoke")) {
        return false;
    }
    #[cfg(windows)]
    {
        windows_tray::try_activate_existing_instance(data_dir)
    }
    #[cfg(not(windows))]
    {
        let _ = data_dir;
        false
    }
}

pub fn start(data_dir: &Path, tx: async_channel::Sender<TrayEvent>) -> bool {
    if cfg!(any(test, feature = "acp-smoke")) {
        return false;
    }
    #[cfg(windows)]
    {
        windows_tray::start(data_dir, tx)
    }
    #[cfg(not(windows))]
    {
        let _ = (data_dir, tx);
        false
    }
}

pub fn hide_window(hwnd_raw: isize) {
    if cfg!(any(test, feature = "acp-smoke")) {
        return;
    }
    #[cfg(windows)]
    {
        windows_tray::hide_window(hwnd_raw);
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_raw;
    }
}

pub fn shutdown() {
    #[cfg(windows)]
    {
        windows_tray::shutdown();
    }
}

#[cfg(windows)]
mod windows_tray {
    use super::{TrayEvent, tray_window_class};
    use yi_session::i18n::t;
    use std::{
        ffi::OsStr,
        mem::size_of,
        os::windows::ffi::OsStrExt,
        path::Path,
        sync::{Mutex, OnceLock, mpsc},
        time::{Duration, Instant},
    };
    use windows::{
        Win32::{
            Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                Shell::{
                    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
                    Shell_NotifyIconW,
                },
                WindowsAndMessaging::{
                    AllowSetForegroundWindow, AppendMenuW, CreateIconFromResourceEx,
                    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
                    DestroyWindow, DispatchMessageW, FindWindowW, GWLP_USERDATA, GetCursorPos,
                    GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowThreadProcessId,
                    HICON, IDI_APPLICATION, IMAGE_ICON, IsWindow, LR_DEFAULTCOLOR, LoadIconW,
                    LoadImageW, LookupIconIdFromDirectoryEx, MF_SEPARATOR, MF_STRING, MSG,
                    PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
                    SM_CXSMICON, SM_CYSMICON, SW_HIDE, SetForegroundWindow, SetMenuDefaultItem,
                    SetWindowLongPtrW, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
                    TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WINDOW_EX_STYLE, WM_APP,
                    WM_CONTEXTMENU, WM_DESTROY, WM_ENDSESSION, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
                    WM_NULL, WM_RBUTTONUP, WNDCLASSEXW, WS_OVERLAPPED,
                },
            },
        },
        core::{PCWSTR, w},
    };

    const APP_ICON_BYTES: &[u8] = include_bytes!("../assets/yi-code.ico");
    const TRAY_ICON_ID: u32 = 1;
    const WM_TRAY_ICON: u32 = WM_APP + 1;
    const WM_TRAY_ACTIVATE: u32 = WM_APP + 2;
    const WM_TRAY_SHUTDOWN: u32 = WM_APP + 3;
    const IDM_OPEN: usize = 1001;
    const IDM_QUIT: usize = 1002;

    struct TrayHandle {
        hwnd: isize,
        done_rx: mpsc::Receiver<()>,
    }

    struct TrayWindowState {
        tx: async_channel::Sender<TrayEvent>,
        hicon: HICON,
        owns_icon: bool,
        taskbar_created: u32,
        icon_added: bool,
        last_open_at: Option<Instant>,
    }

    static TRAY_HANDLE: OnceLock<Mutex<Option<TrayHandle>>> = OnceLock::new();

    fn tray_slot() -> &'static Mutex<Option<TrayHandle>> {
        TRAY_HANDLE.get_or_init(|| Mutex::new(None))
    }

    fn to_wide_null(text: &str) -> Vec<u16> {
        OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn make_nid(hwnd: HWND, hicon: HICON) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: hicon,
            ..Default::default()
        };
        let tip: Vec<u16> = t("yi-code · Local Dev Workbench", "yi-code · 本地开发工作台")
            .encode_utf16()
            .collect();
        let max_len = nid.szTip.len().saturating_sub(1);
        let copy_len = tip.len().min(max_len);
        nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
        nid.szTip[copy_len] = 0;
        nid
    }

    unsafe fn add_tray_icon(hwnd: HWND, hicon: HICON) -> bool {
        let nid = make_nid(hwnd, hicon);
        unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() }
    }

    unsafe fn remove_tray_icon(hwnd: HWND) {
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    unsafe fn load_tray_icon(hmodule: HINSTANCE) -> (HICON, bool) {
        unsafe {
            let cx = GetSystemMetrics(SM_CXSMICON).max(16);
            let cy = GetSystemMetrics(SM_CYSMICON).max(16);
            if let Ok(handle) = LoadImageW(
                Some(hmodule),
                PCWSTR(std::ptr::without_provenance(1)),
                IMAGE_ICON,
                cx,
                cy,
                LR_DEFAULTCOLOR,
            ) && !handle.0.is_null()
            {
                return (HICON(handle.0), true);
            }
            if let Some(icon) = load_embedded_ico(cx, cy) {
                return (icon, true);
            }
            (LoadIconW(None, IDI_APPLICATION).unwrap_or_default(), false)
        }
    }

    unsafe fn load_embedded_ico(cx: i32, cy: i32) -> Option<HICON> {
        unsafe {
            let offset =
                LookupIconIdFromDirectoryEx(APP_ICON_BYTES.as_ptr(), true, cx, cy, LR_DEFAULTCOLOR);
            if offset <= 0 {
                return None;
            }
            let offset = offset as usize;
            let slice = APP_ICON_BYTES.get(offset..)?;
            CreateIconFromResourceEx(slice, true, 0x0003_0000, cx, cy, LR_DEFAULTCOLOR).ok()
        }
    }

    pub(super) fn try_activate_existing_instance(data_dir: &Path) -> bool {
        let class_wide = to_wide_null(&tray_window_class(data_dir));
        unsafe {
            let Ok(hwnd) = FindWindowW(PCWSTR(class_wide.as_ptr()), PCWSTR::null()) else {
                return false;
            };
            if hwnd.0.is_null() {
                return false;
            }
            let mut pid = 0u32;
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != 0 {
                let _ = AllowSetForegroundWindow(pid);
            }
            PostMessageW(Some(hwnd), WM_TRAY_ACTIVATE, WPARAM(0), LPARAM(0)).is_ok()
        }
    }

    pub(super) fn hide_window(hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }

    pub(super) fn start(data_dir: &Path, tx: async_channel::Sender<TrayEvent>) -> bool {
        shutdown();
        let class_name = tray_window_class(data_dir);
        let (ready_tx, ready_rx) = mpsc::channel::<Option<isize>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();

        let spawned = std::thread::Builder::new()
            .name("yi-code-tray".into())
            .spawn(move || {
                run_tray_thread(&class_name, tx, ready_tx);
                let _ = done_tx.send(());
            });
        if spawned.is_err() {
            return false;
        }
        let Ok(Some(hwnd)) = ready_rx.recv_timeout(Duration::from_secs(2)) else {
            return false;
        };
        if let Ok(mut guard) = tray_slot().lock() {
            *guard = Some(TrayHandle { hwnd, done_rx });
        }
        true
    }

    pub(super) fn shutdown() {
        let handle = tray_slot().lock().ok().and_then(|mut guard| guard.take());
        let Some(handle) = handle else {
            return;
        };
        let hwnd = HWND(handle.hwnd as *mut core::ffi::c_void);
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = PostMessageW(Some(hwnd), WM_TRAY_SHUTDOWN, WPARAM(0), LPARAM(0));
            }
        }
        let _ = handle.done_rx.recv_timeout(Duration::from_secs(1));
    }

    fn run_tray_thread(
        class_name: &str,
        tx: async_channel::Sender<TrayEvent>,
        ready_tx: mpsc::Sender<Option<isize>>,
    ) {
        let class_wide = to_wide_null(class_name);
        unsafe {
            let Ok(hmodule) = GetModuleHandleW(None) else {
                let _ = ready_tx.send(None);
                return;
            };
            let hinstance = HINSTANCE(hmodule.0);
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(tray_wnd_proc),
                hInstance: hinstance,
                lpszClassName: PCWSTR(class_wide.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_wide.as_ptr()),
                w!("yi-code"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            ) else {
                let _ = ready_tx.send(None);
                return;
            };

            let (hicon, owns_icon) = load_tray_icon(hinstance);
            let icon_added = add_tray_icon(hwnd, hicon);
            if !icon_added {
                if owns_icon && !hicon.is_invalid() {
                    let _ = DestroyIcon(hicon);
                }
                let _ = DestroyWindow(hwnd);
                let _ = ready_tx.send(None);
                return;
            }

            let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
            let state = Box::new(TrayWindowState {
                tx,
                hicon,
                owns_icon,
                taskbar_created,
                icon_added,
                last_open_at: None,
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);

            let _ = ready_tx.send(Some(hwnd.0 as isize));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe fn show_context_menu(hwnd: HWND, state: &mut TrayWindowState) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let open_label = to_wide_null(t("Open yi-code", "打开 yi-code"));
            let quit_label = to_wide_null(t("Quit", "退出后台"));
            let _ = AppendMenuW(menu, MF_STRING, IDM_OPEN, PCWSTR(open_label.as_ptr()));
            let _ = SetMenuDefaultItem(menu, IDM_OPEN as u32, 0);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, IDM_QUIT, PCWSTR(quit_label.as_ptr()));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let flags = TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD;
            let selected = TrackPopupMenuEx(menu, flags.0, pt.x, pt.y, hwnd, None);
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);

            match selected.0 as usize {
                IDM_OPEN => emit_open(state),
                IDM_QUIT => {
                    let _ = state.tx.try_send(TrayEvent::Quit);
                }
                _ => {}
            }
        }
    }

    fn emit_open(state: &mut TrayWindowState) {
        let now = Instant::now();
        if state
            .last_open_at
            .is_some_and(|prev| now.duration_since(prev) < Duration::from_millis(200))
        {
            return;
        }
        state.last_open_at = Some(now);
        let _ = state.tx.try_send(TrayEvent::Open);
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayWindowState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                if state.taskbar_created != 0 && msg == state.taskbar_created {
                    state.icon_added = add_tray_icon(hwnd, state.hicon);
                    return LRESULT(0);
                }
                match msg {
                    WM_TRAY_ICON => {
                        match (lparam.0 & 0xFFFF) as u32 {
                            WM_LBUTTONUP | WM_LBUTTONDBLCLK => emit_open(state),
                            WM_RBUTTONUP | WM_CONTEXTMENU => show_context_menu(hwnd, state),
                            _ => {}
                        }
                        return LRESULT(0);
                    }
                    WM_TRAY_ACTIVATE => {
                        state.last_open_at = None;
                        let _ = state.tx.try_send(TrayEvent::Open);
                        return LRESULT(0);
                    }
                    WM_TRAY_SHUTDOWN => {
                        if state.icon_added {
                            remove_tray_icon(hwnd);
                            state.icon_added = false;
                        }
                        let _ = DestroyWindow(hwnd);
                        return LRESULT(0);
                    }
                    WM_ENDSESSION => {
                        if wparam.0 != 0 {
                            let _ = state.tx.try_send(TrayEvent::Quit);
                        }
                        return LRESULT(0);
                    }
                    WM_DESTROY => {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        let mut owned = Box::from_raw(ptr);
                        if owned.icon_added {
                            remove_tray_icon(hwnd);
                            owned.icon_added = false;
                        }
                        if owned.owns_icon && !owned.hicon.is_invalid() {
                            let _ = DestroyIcon(owned.hicon);
                        }
                        PostQuitMessage(0);
                        return LRESULT(0);
                    }
                    _ => {}
                }
            } else if msg == WM_DESTROY {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tray_window_class;
    use std::path::Path;

    #[test]
    fn tray_window_class_is_stable_and_scoped_by_data_dir() {
        let a = tray_window_class(Path::new(r"C:\Temp\yi-code-a"));
        let a_upper = tray_window_class(Path::new(r"c:\temp\YI-CODE-A"));
        let b = tray_window_class(Path::new(r"C:\Temp\yi-code-b"));
        assert!(a.starts_with("YiCodeTrayWindow_"));
        assert_eq!(a, a_upper);
        assert_ne!(a, b);
    }
}
