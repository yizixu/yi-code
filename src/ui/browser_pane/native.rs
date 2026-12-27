use anyhow::{Context as _, Result, anyhow, bail};
use gpui::{Bounds, Pixels, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::Path,
    rc::Rc,
    sync::OnceLock,
};
use uuid::Uuid;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, CapturePreviewCompletedHandler,
    ClearBrowsingDataCompletedHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DocumentTitleChangedEventHandler, ExecuteScriptCompletedHandler, HistoryChangedEventHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler, ProcessFailedEventHandler,
    SourceChangedEventHandler, WebMessageReceivedEventHandler, WindowCloseRequestedEventHandler,
    ZoomFactorChangedEventHandler, take_pwstr,
};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            ClientToScreen, CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, HBRUSH,
            RGN_DIFF, SetWindowRgn,
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, STREAM_SEEK_SET},
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{
                GetFocus, GetKeyState, SetFocus, VK_ADD, VK_CONTROL, VK_F5, VK_F12, VK_MENU,
                VK_NUMPAD0, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PLUS, VK_SHIFT, VK_SUBTRACT, VK_TAB,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SHCreateMemStream, SetWindowSubclass},
            WindowsAndMessaging::{
                CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GW_CHILD,
                GetWindow, HCURSOR, HICON, IsChild, IsIconic, IsWindowVisible, RegisterClassExW,
                SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow,
                SetWindowPos, ShowWindow, WM_MOVE, WM_MOVING, WM_NCDESTROY, WM_SETFOCUS,
                WM_SHOWWINDOW, WM_SIZE, WM_WINDOWPOSCHANGED, WNDCLASSEXW, WS_CLIPCHILDREN,
                WS_CLIPSIBLINGS, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w},
};
use yi_session::{
    i18n::{current_language, t},
    tf,
};

const HOST_CLASS_NAME: PCWSTR = w!("YI_CODE_BROWSER_HOST");
const OWNER_SUBCLASS_ID: usize = 0x5949_4252; // "YIBR"
const DEFAULT_BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI";

pub(super) fn devtools_enabled() -> bool {
    devtools_enabled_for_build(cfg!(debug_assertions))
}

fn devtools_enabled_for_build(debug_assertions: bool) -> bool {
    debug_assertions
}

#[derive(Default)]
struct NavigationGuard {
    pending_host_url: RefCell<Option<String>>,
    pending_host_history: Cell<bool>,
    last_allowed_url: RefCell<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LocalCutout {
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) right: i32,
    pub(super) bottom: i32,
    pub(super) ellipse: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionKey {
    width: i32,
    height: i32,
    base_clip: Option<ClipRect>,
    cutout: Option<LocalCutout>,
}

#[derive(Clone, Copy, Debug)]
struct TooltipCutout {
    id: u64,
    bounds: Bounds<Pixels>,
    radius: Pixels,
    fallback_scale: f32,
    seen_this_frame: bool,
}

struct OwnedHostEntry {
    host_hwnd: HWND,
    controller: ICoreWebView2Controller,
    client_rect: Cell<Option<PhysicalRect>>,
    last_screen_rect: Cell<Option<PhysicalRect>>,
    base_clip: Cell<Option<ClipRect>>,
    applied_region: Cell<Option<RegionKey>>,
    logical_visible: Cell<bool>,
    native_visible: Cell<bool>,
}

thread_local! {
    static OWNED_HOSTS: RefCell<HashMap<isize, Vec<Rc<OwnedHostEntry>>>> =
        RefCell::new(HashMap::new());
    static TOOLTIP_CUTOUTS: RefCell<HashMap<isize, TooltipCutout>> =
        RefCell::new(HashMap::new());
}

pub(in crate::ui) fn owner_hwnd_raw(window: &Window) -> Option<isize> {
    parent_hwnd_from_window(window)
        .ok()
        .map(|hwnd| hwnd.0 as isize)
}

pub(in crate::ui) fn update_tooltip_cutout(
    owner_raw: isize,
    id: u64,
    bounds: Bounds<Pixels>,
    radius: Pixels,
    fallback_scale: f32,
) {
    let cutout = TooltipCutout {
        id,
        bounds,
        radius,
        fallback_scale,
        seen_this_frame: true,
    };
    TOOLTIP_CUTOUTS.with(|map| {
        map.borrow_mut().insert(owner_raw, cutout);
    });
    sync_regions_for_owner(HWND(owner_raw as *mut core::ffi::c_void));
}

pub(in crate::ui) fn clear_tooltip_cutout(owner_raw: isize, id: u64) {
    let changed = TOOLTIP_CUTOUTS.with(|map| {
        let mut map = map.borrow_mut();
        if map.get(&owner_raw).is_some_and(|c| c.id == id) {
            map.remove(&owner_raw);
            true
        } else {
            false
        }
    });
    if changed {
        sync_regions_for_owner(HWND(owner_raw as *mut core::ffi::c_void));
    }
}

pub(super) fn begin_browser_frame(owner: HWND) {
    TOOLTIP_CUTOUTS.with(|map| {
        if let Some(cutout) = map.borrow_mut().get_mut(&(owner.0 as isize)) {
            cutout.seen_this_frame = false;
        }
    });
}

pub(super) fn end_browser_frame(owner: HWND) {
    let cleared = TOOLTIP_CUTOUTS.with(|map| {
        let mut map = map.borrow_mut();
        let key = owner.0 as isize;
        if map.get(&key).is_some_and(|c| !c.seen_this_frame) {
            map.remove(&key);
            true
        } else {
            false
        }
    });
    if cleared {
        sync_regions_for_owner(owner);
    }
}

fn current_cutout_for_owner(owner: HWND) -> Option<TooltipCutout> {
    TOOLTIP_CUTOUTS.with(|map| map.borrow().get(&(owner.0 as isize)).copied())
}

fn sync_regions_for_owner(owner: HWND) {
    let key = owner.0 as isize;
    let entries: Vec<Rc<OwnedHostEntry>> =
        OWNED_HOSTS.with(|map| map.borrow().get(&key).cloned().unwrap_or_default());
    if entries.is_empty() {
        return;
    }
    let cutout = current_cutout_for_owner(owner);
    for entry in entries {
        if entry.logical_visible.get() || entry.native_visible.get() {
            let _ = apply_host_region(owner, &entry, cutout);
        }
    }
}

pub(super) fn compute_local_cutout(
    host: PhysicalRect,
    cutout: Bounds<Pixels>,
    radius: Pixels,
    scale: f64,
) -> Option<LocalCutout> {
    if host.width <= 0 || host.height <= 0 {
        return None;
    }
    // Expand by 1 physical pixel around the tooltip border to avoid fractional-DPI shaving.
    let c_left = (f64::from(cutout.left()) * scale).floor() as i32 - 1;
    let c_top = (f64::from(cutout.top()) * scale).floor() as i32 - 1;
    let c_right = (f64::from(cutout.right()) * scale).ceil() as i32 + 1;
    let c_bottom = (f64::from(cutout.bottom()) * scale).ceil() as i32 + 1;

    // Check overlap with host rect [0, 0, host.width, host.height].
    let local_left = c_left - host.x;
    let local_top = c_top - host.y;
    let local_right = c_right - host.x;
    let local_bottom = c_bottom - host.y;
    if local_right <= 0
        || local_bottom <= 0
        || local_left >= host.width
        || local_top >= host.height
        || local_right <= local_left
        || local_bottom <= local_top
    {
        return None;
    }
    // Keep unclamped local coords so edges straddling the host boundary stay square instead of
    // getting artificial rounded corners at y=0 / x=0; CombineRgn(RGN_DIFF) clips cleanly.
    let radius_px = ((f64::from(radius) * scale).round() as i32).max(0);
    let ellipse = (radius_px * 2)
        .min(local_right - local_left)
        .min(local_bottom - local_top)
        .max(0);
    Some(LocalCutout {
        left: local_left,
        top: local_top,
        right: local_right,
        bottom: local_bottom,
        ellipse,
    })
}

fn apply_host_region(
    owner: HWND,
    entry: &OwnedHostEntry,
    cutout: Option<TooltipCutout>,
) -> Result<()> {
    let Some(host_rect) = entry.client_rect.get() else {
        return Ok(());
    };
    if host_rect.width <= 0 || host_rect.height <= 0 {
        return Ok(());
    }
    let base_clip = entry.base_clip.get();
    let local_cutout = cutout.and_then(|c| {
        let dpi = unsafe { GetDpiForWindow(owner) };
        let scale = if dpi > 0 {
            f64::from(dpi) / 96.0
        } else {
            f64::from(c.fallback_scale.max(1.0))
        };
        compute_local_cutout(host_rect, c.bounds, c.radius, scale)
    });
    let next_key = RegionKey {
        width: host_rect.width,
        height: host_rect.height,
        base_clip,
        cutout: local_cutout,
    };
    if entry.applied_region.get() == Some(next_key) {
        return Ok(());
    }

    unsafe {
        if base_clip.is_none() && local_cutout.is_none() {
            if SetWindowRgn(entry.host_hwnd, None, true) == 0 {
                bail!(
                    "{}",
                    t(
                        "Failed to reset WebView2 clip region",
                        "重置 WebView2 裁剪区域失败"
                    )
                );
            }
        } else {
            let [bl, bt, br, bb] = base_clip.unwrap_or([0, 0, host_rect.width, host_rect.height]);
            let base_rgn = CreateRectRgn(bl, bt, br, bb);
            if base_rgn.is_invalid() {
                bail!(
                    "{}",
                    t(
                        "Failed to create WebView2 clip region",
                        "创建 WebView2 裁剪区域失败"
                    )
                );
            }
            if let Some(hole) = local_cutout {
                let hole_rgn = if hole.ellipse > 2 {
                    CreateRoundRectRgn(
                        hole.left,
                        hole.top,
                        hole.right + 1,
                        hole.bottom + 1,
                        hole.ellipse,
                        hole.ellipse,
                    )
                } else {
                    CreateRectRgn(hole.left, hole.top, hole.right, hole.bottom)
                };
                if !hole_rgn.is_invalid() {
                    let _ = CombineRgn(Some(base_rgn), Some(base_rgn), Some(hole_rgn), RGN_DIFF);
                    let _ = DeleteObject(hole_rgn.into());
                }
            }
            if SetWindowRgn(entry.host_hwnd, Some(base_rgn), true) == 0 {
                let _ = DeleteObject(base_rgn.into());
                bail!(
                    "{}",
                    t(
                        "Failed to set WebView2 clip region",
                        "设置 WebView2 裁剪区域失败"
                    )
                );
            }
        }
    }
    entry.applied_region.set(Some(next_key));
    Ok(())
}

fn register_owned_host(owner: HWND, entry: Rc<OwnedHostEntry>) {
    let key = owner.0 as isize;
    let needs_subclass = OWNED_HOSTS.with(|map| {
        let mut map = map.borrow_mut();
        let list = map.entry(key).or_default();
        let first = list.is_empty();
        list.push(entry);
        first
    });
    if needs_subclass {
        unsafe {
            let _ = SetWindowSubclass(owner, Some(owner_subclass_proc), OWNER_SUBCLASS_ID, 0);
        }
    }
}

fn unregister_owned_host(owner: HWND, host_hwnd: HWND) {
    let key = owner.0 as isize;
    let should_remove = OWNED_HOSTS.with(|map| {
        let mut map = map.borrow_mut();
        if let Some(list) = map.get_mut(&key) {
            list.retain(|item| item.host_hwnd != host_hwnd);
            if list.is_empty() {
                map.remove(&key);
                return true;
            }
        }
        false
    });
    if should_remove {
        unsafe {
            let _ = RemoveWindowSubclass(owner, Some(owner_subclass_proc), OWNER_SUBCLASS_ID);
        }
    }
}

fn sync_owned_hosts_for_owner(owner: HWND) {
    let key = owner.0 as isize;
    let entries: Vec<Rc<OwnedHostEntry>> =
        OWNED_HOSTS.with(|map| map.borrow().get(&key).cloned().unwrap_or_default());
    if entries.is_empty() {
        return;
    }
    let owner_showing = unsafe { IsWindowVisible(owner).as_bool() && !IsIconic(owner).as_bool() };
    for entry in entries {
        apply_entry_placement(owner, &entry, owner_showing);
    }
}

fn apply_entry_placement(owner: HWND, entry: &OwnedHostEntry, owner_showing: bool) {
    let want_visible = owner_showing && entry.logical_visible.get();
    if !want_visible {
        if entry.native_visible.get() {
            unsafe {
                let _ = entry.controller.SetIsVisible(false);
                let _ = ShowWindow(entry.host_hwnd, SW_HIDE);
            }
            entry.native_visible.set(false);
        }
        return;
    }

    let Some(client) = entry.client_rect.get() else {
        return;
    };
    if client.width <= 0 || client.height <= 0 {
        if entry.native_visible.get() {
            unsafe {
                let _ = entry.controller.SetIsVisible(false);
                let _ = ShowWindow(entry.host_hwnd, SW_HIDE);
            }
            entry.native_visible.set(false);
        }
        return;
    }

    let mut pt = POINT {
        x: client.x,
        y: client.y,
    };
    let _ = unsafe { ClientToScreen(owner, &mut pt) };
    let screen = PhysicalRect {
        x: pt.x,
        y: pt.y,
        width: client.width,
        height: client.height,
    };

    if entry.last_screen_rect.get() != Some(screen) {
        unsafe {
            let _ = SetWindowPos(
                entry.host_hwnd,
                None,
                screen.x,
                screen.y,
                screen.width,
                screen.height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            let _ = entry.controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: screen.width,
                bottom: screen.height,
            });
            let _ = entry.controller.NotifyParentWindowPositionChanged();
        }
        entry.last_screen_rect.set(Some(screen));
    }

    if !entry.native_visible.get() {
        unsafe {
            let _ = ShowWindow(entry.host_hwnd, SW_SHOWNOACTIVATE);
            let _ = entry.controller.SetIsVisible(true);
        }
        entry.native_visible.set(true);
    }
}

unsafe extern "system" fn owner_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    _dw_ref_data: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        OWNED_HOSTS.with(|map| {
            map.borrow_mut().remove(&(hwnd.0 as isize));
        });
        TOOLTIP_CUTOUTS.with(|map| {
            map.borrow_mut().remove(&(hwnd.0 as isize));
        });
        unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(owner_subclass_proc), uid_subclass);
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
    }
    let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    if matches!(
        msg,
        WM_MOVE | WM_MOVING | WM_WINDOWPOSCHANGED | WM_SIZE | WM_SHOWWINDOW
    ) {
        sync_owned_hosts_for_owner(hwnd);
    }
    result
}

/// Wrapper for STA COM objects that are created and consumed strictly on the UI thread,
/// handed across an `async_channel` between a WebView2 COM callback and a GPUI foreground task.
pub(super) struct UiThreadCom<T>(T);

// SAFETY: WebView2 invokes all environment/controller completion handlers on the STA UI thread,
// and GPUI's `cx.spawn_in(window, ...)` resumes on that exact same UI thread.
unsafe impl<T> Send for UiThreadCom<T> {}

impl<T> UiThreadCom<T> {
    pub(super) fn new(value: T) -> Self {
        Self(value)
    }

    pub(super) fn into_inner(self) -> T {
        self.0
    }
}

use super::{BrowserShortcut, NativeBrowserEvent};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PhysicalRect {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: i32,
    pub(super) height: i32,
}

pub(super) type ClipRect = [i32; 4];

pub(super) fn parent_hwnd_from_window(window: &Window) -> Result<HWND> {
    let handle = HasWindowHandle::window_handle(window).map_err(|err| {
        anyhow!(
            "{}",
            tf!(
                "Failed to get window handle: {err}",
                "无法获取窗口句柄：{err}"
            )
        )
    })?;
    match handle.as_raw() {
        RawWindowHandle::Win32(raw) => Ok(HWND(raw.hwnd.get() as *mut core::ffi::c_void)),
        _ => bail!(
            "{}",
            t(
                "Current window is not a native Windows window",
                "当前窗口不是 Windows 原生窗口"
            )
        ),
    }
}

pub(super) fn webview2_runtime_version() -> Option<String> {
    let mut version = PWSTR::null();
    let hr = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version) };
    if hr.is_ok() && !version.is_null() {
        let value = take_pwstr(version);
        if !value.trim().is_empty() {
            return Some(value);
        }
    }
    None
}

pub(super) fn create_environment_async(
    user_data_dir: &Path,
) -> Result<
    async_channel::Receiver<std::result::Result<UiThreadCom<ICoreWebView2Environment>, String>>,
> {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    std::fs::create_dir_all(user_data_dir).with_context(|| {
        tf!(
            "Failed to create browser profile directory: {}",
            "无法创建浏览器配置目录：{}",
            dunce::simplified(user_data_dir).display()
        )
    })?;

    let (tx, rx) = async_channel::bounded(1);
    let data_dir = HSTRING::from(dunce::simplified(user_data_dir));
    let options = CoreWebView2EnvironmentOptions::default();

    unsafe {
        options.set_additional_browser_arguments(DEFAULT_BROWSER_ARGS.to_owned());
        options.set_language(current_language().webview_locale().to_owned());
        options.set_scroll_bar_style(COREWEBVIEW2_SCROLLBAR_STYLE_FLUENT_OVERLAY);

        let env_options: ICoreWebView2EnvironmentOptions = options.into();
        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |error_code, environment| {
                let result = (|| {
                    error_code.map_err(|err| {
                        tf!(
                            "WebView2 environment initialization failed: {err}",
                            "WebView2 环境初始化失败：{err}"
                        )
                    })?;
                    let env = environment.ok_or_else(|| {
                        tf!(
                            "WebView2 environment handle is null ({})",
                            "WebView2 环境句柄为空（{}）",
                            windows::core::Error::from(E_POINTER)
                        )
                    })?;
                    Ok(UiThreadCom::new(env))
                })();
                let _ = tx.try_send(result);
                Ok(())
            },
        ));

        CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &data_dir, &env_options, &handler)
            .map_err(|err| {
                if webview2_runtime_version().is_none() {
                    anyhow!(
                        "{}",
                        tf!(
                            "Microsoft Edge WebView2 Runtime not detected. Please install it and try again ({err})",
                            "未检测到 Microsoft Edge WebView2 运行时，请先安装后重试（{err}）"
                        )
                    )
                } else {
                    anyhow!(
                        "{}",
                        tf!(
                            "Failed to start WebView2 Runtime: {err}",
                            "启动 WebView2 运行时失败：{err}"
                        )
                    )
                }
            })?;
    }

    Ok(rx)
}

#[derive(Clone, Copy)]
pub(super) struct NativeCreateParams {
    pub(super) tab_id: Uuid,
    pub(super) parent_hwnd: HWND,
    pub(super) dark: bool,
    pub(super) bg_rgba: (u8, u8, u8, u8),
    pub(super) initial_zoom: f64,
}

// SAFETY: Only passed across main-thread async callbacks.
unsafe impl Send for NativeCreateParams {}

pub(super) fn create_webview_async(
    env: &ICoreWebView2Environment,
    params: NativeCreateParams,
    event_tx: async_channel::Sender<NativeBrowserEvent>,
) -> Result<async_channel::Receiver<std::result::Result<UiThreadCom<NativeWebView>, String>>> {
    let host_hwnd = create_host_hwnd(params.parent_hwnd)?;
    let (tx, rx) = async_channel::bounded(1);

    let host_hwnd_raw = host_hwnd.0 as isize;
    let parent_hwnd_raw = params.parent_hwnd.0 as isize;

    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
        move |error_code, controller| {
            let host = HWND(host_hwnd_raw as *mut core::ffi::c_void);
            let parent = HWND(parent_hwnd_raw as *mut core::ffi::c_void);
            let result = (|| {
                error_code.map_err(|err| {
                    tf!(
                        "Failed to create WebView2 controller: {err}",
                        "创建 WebView2 控制器失败：{err}"
                    )
                })?;
                let controller = controller.ok_or_else(|| {
                    t("WebView2 controller is null", "WebView2 控制器为空").to_owned()
                })?;
                NativeWebView::finish_init(
                    params.tab_id,
                    parent,
                    host,
                    controller,
                    params.dark,
                    params.bg_rgba,
                    params.initial_zoom,
                    event_tx,
                )
                .map(UiThreadCom::new)
                .map_err(|err| format!("{err:#}"))
            })();
            if result.is_err() {
                unsafe {
                    let _ = DestroyWindow(host);
                }
            }
            let _ = tx.try_send(result);
            Ok(())
        },
    ));

    let start_result = unsafe {
        match env.cast::<ICoreWebView2Environment10>() {
            Ok(env10) => {
                let opts = env10.CreateCoreWebView2ControllerOptions().context(t(
                    "Failed to create WebView2 controller options",
                    "创建 WebView2 控制器选项失败",
                ))?;
                if let Ok(opts3) = opts.cast::<ICoreWebView2ControllerOptions3>() {
                    let (r, g, b, _) = params.bg_rgba;
                    let _ = opts3.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                        R: r,
                        G: g,
                        B: b,
                        A: 255,
                    });
                }
                env10
                    .CreateCoreWebView2ControllerWithOptions(host_hwnd, &opts, &handler)
                    .context(t(
                        "Failed to initiate WebView2 controller creation",
                        "发起 WebView2 控制器创建失败",
                    ))
            }
            Err(_) => env
                .CreateCoreWebView2Controller(host_hwnd, &handler)
                .context(t(
                    "Failed to initiate WebView2 controller creation",
                    "发起 WebView2 控制器创建失败",
                )),
        }
    };

    if let Err(err) = start_result {
        unsafe {
            let _ = DestroyWindow(host_hwnd);
        }
        return Err(err);
    }

    Ok(rx)
}

pub(super) struct NativeWebView {
    owner_hwnd: HWND,
    host_hwnd: HWND,
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    entry: Rc<OwnedHostEntry>,
    nav_guard: Rc<NavigationGuard>,
    closed: Cell<bool>,
}

impl Drop for NativeWebView {
    fn drop(&mut self) {
        self.close();
    }
}

impl NativeWebView {
    #[allow(clippy::too_many_arguments)]
    fn finish_init(
        tab_id: Uuid,
        owner_hwnd: HWND,
        host_hwnd: HWND,
        controller: ICoreWebView2Controller,
        dark: bool,
        bg_rgba: (u8, u8, u8, u8),
        initial_zoom: f64,
        event_tx: async_channel::Sender<NativeBrowserEvent>,
    ) -> Result<Self> {
        let webview = unsafe { controller.CoreWebView2() }
            .context(t("Failed to get CoreWebView2", "获取 CoreWebView2 失败"))?;

        let nav_guard = Rc::new(NavigationGuard::default());

        unsafe {
            let _ = controller.SetIsVisible(false);
            if let Ok(settings) = webview.Settings() {
                let _ = settings.SetIsStatusBarEnabled(false);
                let _ = settings.SetAreDefaultContextMenusEnabled(true);
                let _ = settings.SetIsZoomControlEnabled(true);
                let _ = settings.SetAreDevToolsEnabled(devtools_enabled());
                // Retain JS & WebMessage for interactive web previews and page annotation;
                // disable host COM objects and password autosave.
                let _ = settings.SetIsScriptEnabled(true);
                let _ = settings.SetIsWebMessageEnabled(true);
                let _ = settings.SetAreHostObjectsAllowed(false);
                if let Ok(s3) = settings.cast::<ICoreWebView2Settings3>() {
                    let _ = s3.SetAreBrowserAcceleratorKeysEnabled(true);
                }
                if let Ok(s4) = settings.cast::<ICoreWebView2Settings4>() {
                    let _ = s4.SetIsGeneralAutofillEnabled(true);
                    let _ = s4.SetIsPasswordAutosaveEnabled(false);
                }
                if let Ok(s5) = settings.cast::<ICoreWebView2Settings5>() {
                    let _ = s5.SetIsPinchZoomEnabled(true);
                }
                if let Ok(s6) = settings.cast::<ICoreWebView2Settings6>() {
                    let _ = s6.SetIsSwipeNavigationEnabled(true);
                }
            }
            apply_theme(&webview, &controller, dark, bg_rgba);
            if (initial_zoom - 1.0).abs() > 1e-4 {
                let _ = controller.SetZoomFactor(initial_zoom.clamp(0.25, 3.0));
            }
            attach_events(
                tab_id,
                owner_hwnd,
                &webview,
                &controller,
                nav_guard.clone(),
                event_tx,
            )?;
        }

        let entry = Rc::new(OwnedHostEntry {
            host_hwnd,
            controller: controller.clone(),
            client_rect: Cell::new(None),
            last_screen_rect: Cell::new(None),
            base_clip: Cell::new(None),
            applied_region: Cell::new(None),
            logical_visible: Cell::new(false),
            native_visible: Cell::new(false),
        });
        register_owned_host(owner_hwnd, entry.clone());

        Ok(Self {
            owner_hwnd,
            host_hwnd,
            controller,
            webview,
            entry,
            nav_guard,
            closed: Cell::new(false),
        })
    }

    pub(super) fn navigate(&self, url: &str) -> Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        super::validate_navigation(None, url, super::NavigationOrigin::UserExplicit)
            .map_err(|reason| anyhow!("{reason}"))?;
        *self.nav_guard.pending_host_url.borrow_mut() = Some(super::canonical_url_key(url));
        let target = HSTRING::from(url);
        let result =
            unsafe { self.webview.Navigate(&target) }.context(t("Navigation failed", "导航失败"));
        if result.is_err() {
            *self.nav_guard.pending_host_url.borrow_mut() = None;
        }
        result
    }

    pub(super) fn reload(&self) -> Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        self.nav_guard.pending_host_history.set(true);
        let result =
            unsafe { self.webview.Reload() }.context(t("Failed to reload page", "刷新页面失败"));
        if result.is_err() {
            self.nav_guard.pending_host_history.set(false);
        }
        result
    }

    pub(super) fn stop(&self) -> Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        unsafe { self.webview.Stop() }.context(t("Failed to stop loading", "停止加载失败"))
    }

    pub(super) fn go_back(&self) -> Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        if !read_history_flags(&self.webview).0 {
            return Ok(());
        }
        self.nav_guard.pending_host_history.set(true);
        let result = unsafe { self.webview.GoBack() }.context(t("Failed to go back", "后退失败"));
        if result.is_err() {
            self.nav_guard.pending_host_history.set(false);
        }
        result
    }

    pub(super) fn go_forward(&self) -> Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        if !read_history_flags(&self.webview).1 {
            return Ok(());
        }
        self.nav_guard.pending_host_history.set(true);
        let result =
            unsafe { self.webview.GoForward() }.context(t("Failed to go forward", "前进失败"));
        if result.is_err() {
            self.nav_guard.pending_host_history.set(false);
        }
        result
    }

    pub(super) fn open_devtools(&self) {
        if !devtools_enabled() || self.closed.get() {
            return;
        }
        let _ = unsafe { self.webview.OpenDevToolsWindow() };
    }

    pub(super) fn focus(&self) {
        if self.closed.get() || !self.entry.native_visible.get() {
            return;
        }
        unsafe {
            let _ = self
                .controller
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        }
    }

    pub(super) fn capture_preview_png_async(
        &self,
    ) -> Result<async_channel::Receiver<std::result::Result<Vec<u8>, String>>> {
        if self.closed.get() {
            bail!("{}", t("Browser view is closed", "浏览器视图已关闭"));
        }
        let stream = unsafe { SHCreateMemStream(None) }.ok_or_else(|| {
            anyhow!(
                "{}",
                t(
                    "Failed to create screenshot memory stream",
                    "无法创建截图内存流"
                )
            )
        })?;
        let (tx, rx) = async_channel::bounded(1);
        let stream_for_cb = stream.clone();
        let handler = CapturePreviewCompletedHandler::create(Box::new(move |error_code| {
            let result = (|| {
                error_code.map_err(|err| {
                    tf!(
                        "Failed to capture webpage preview: {err}",
                        "截取网页预览失败：{err}"
                    )
                })?;
                unsafe {
                    stream_for_cb
                        .Seek(0, STREAM_SEEK_SET, None)
                        .map_err(|err| {
                            tf!(
                                "Failed to seek screenshot stream: {err}",
                                "定位截图流失败：{err}"
                            )
                        })?;
                    let mut out = Vec::new();
                    let mut buf = [0u8; 64 * 1024];
                    loop {
                        let mut read = 0u32;
                        let hr = stream_for_cb.Read(
                            buf.as_mut_ptr() as *mut core::ffi::c_void,
                            buf.len() as u32,
                            Some(&mut read),
                        );
                        if hr.is_err() {
                            return Err(tf!(
                                "Failed to read screenshot stream: {hr:?}",
                                "读取截图流失败：{hr:?}"
                            ));
                        }
                        if read == 0 {
                            break;
                        }
                        out.extend_from_slice(&buf[..read as usize]);
                    }
                    if out.is_empty() {
                        return Err(t("Webpage screenshot is empty", "网页截图内容为空").to_owned());
                    }
                    Ok(out)
                }
            })();
            let _ = tx.try_send(result);
            Ok(())
        }));
        unsafe {
            self.webview
                .CapturePreview(
                    COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                    &stream,
                    &handler,
                )
                .context(t("Failed to initiate webpage capture", "发起网页截图失败"))?;
        }
        Ok(rx)
    }

    pub(super) fn execute_script_async(
        &self,
        script: &str,
    ) -> Result<async_channel::Receiver<std::result::Result<String, String>>> {
        if self.closed.get() {
            bail!("{}", t("Browser view is closed", "浏览器视图已关闭"));
        }
        let (tx, rx) = async_channel::bounded(1);
        let code = HSTRING::from(script);
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |error_code, result| {
            let out = error_code.map(|()| result).map_err(|err| {
                tf!(
                    "Failed to execute page script: {err}",
                    "执行页面脚本失败：{err}"
                )
            });
            let _ = tx.try_send(out);
            Ok(())
        }));
        unsafe {
            self.webview
                .ExecuteScript(&code, &handler)
                .context(t("Failed to invoke page script", "调用页面脚本失败"))?;
        }
        Ok(rx)
    }

    pub(super) fn set_zoom(&self, zoom: f64) -> Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        unsafe { self.controller.SetZoomFactor(zoom.clamp(0.25, 3.0)) }
            .context(t("Failed to set zoom", "设置缩放失败"))
    }

    pub(super) fn set_theme(&self, dark: bool, bg_rgba: (u8, u8, u8, u8)) {
        if self.closed.get() {
            return;
        }
        unsafe {
            apply_theme(&self.webview, &self.controller, dark, bg_rgba);
        }
    }

    pub(super) fn clear_browsing_data(&self) -> Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        unsafe {
            let webview13 = self.webview.cast::<ICoreWebView2_13>().context(t(
                "Current WebView2 version does not support the Profile API",
                "当前 WebView2 版本不支持 Profile API",
            ))?;
            let profile2 = webview13
                .Profile()
                .context(t(
                    "Failed to get browser Profile",
                    "获取浏览器 Profile 失败",
                ))?
                .cast::<ICoreWebView2Profile2>()
                .context(t(
                    "Current WebView2 version does not support clearing browsing data",
                    "当前 WebView2 版本不支持清空浏览数据",
                ))?;
            profile2
                .ClearBrowsingDataAll(&ClearBrowsingDataCompletedHandler::create(Box::new(|_| {
                    Ok(())
                })))
                .context(t("Failed to clear browsing data", "清空浏览数据失败"))?;
        }
        Ok(())
    }

    pub(super) fn set_low_memory(&self, low: bool) {
        if self.closed.get() {
            return;
        }
        if let Ok(webview19) = self.webview.cast::<ICoreWebView2_19>() {
            let level = COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL(if low { 1 } else { 0 });
            let _ = unsafe { webview19.SetMemoryUsageTargetLevel(level) };
        }
    }

    pub(super) fn set_geometry(
        &self,
        document: Bounds<Pixels>,
        clip: Bounds<Pixels>,
        fallback_scale: f32,
    ) -> Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        let visible = document.intersect(&clip);
        if visible.is_empty()
            || f32::from(document.size.width) <= 1.0
            || f32::from(document.size.height) <= 1.0
        {
            self.set_visible(false);
            return Ok(());
        }
        let dpi = unsafe { GetDpiForWindow(self.owner_hwnd) };
        let scale = if dpi > 0 {
            f64::from(dpi) / 96.0
        } else {
            f64::from(fallback_scale.max(1.0))
        };
        let (rect, clip_rect) = compute_physical_geometry(document, visible, scale);
        if rect.width <= 0 || rect.height <= 0 {
            self.set_visible(false);
            return Ok(());
        }

        self.entry.client_rect.set(Some(rect));
        self.entry.base_clip.set(clip_rect);
        let cutout = current_cutout_for_owner(self.owner_hwnd);
        apply_host_region(self.owner_hwnd, &self.entry, cutout)?;

        self.entry.logical_visible.set(true);
        self.set_low_memory(false);
        let owner_showing = unsafe {
            IsWindowVisible(self.owner_hwnd).as_bool() && !IsIconic(self.owner_hwnd).as_bool()
        };
        apply_entry_placement(self.owner_hwnd, &self.entry, owner_showing);
        Ok(())
    }

    pub(super) fn set_visible(&self, visible: bool) {
        if self.closed.get() {
            return;
        }
        if !visible {
            if self.entry.logical_visible.replace(false) || self.entry.native_visible.get() {
                self.focus_parent_if_owned();
                apply_entry_placement(self.owner_hwnd, &self.entry, false);
                self.set_low_memory(true);
            }
        } else if !self.entry.logical_visible.replace(true) || !self.entry.native_visible.get() {
            self.set_low_memory(false);
            let owner_showing = unsafe {
                IsWindowVisible(self.owner_hwnd).as_bool() && !IsIconic(self.owner_hwnd).as_bool()
            };
            apply_entry_placement(self.owner_hwnd, &self.entry, owner_showing);
        }
    }

    pub(super) fn begin_frame(&self) {
        if !self.closed.get() {
            begin_browser_frame(self.owner_hwnd);
        }
    }

    pub(super) fn end_frame(&self) {
        if !self.closed.get() {
            end_browser_frame(self.owner_hwnd);
        }
    }

    pub(super) fn focus_parent(&self) {
        if self.closed.get() {
            return;
        }
        self.focus_parent_if_owned();
    }

    fn focus_parent_if_owned(&self) {
        unsafe {
            let focused = GetFocus();
            if !focused.0.is_null()
                && (focused == self.host_hwnd || IsChild(self.host_hwnd, focused).as_bool())
            {
                let _ = SetForegroundWindow(self.owner_hwnd);
                let _ = SetFocus(Some(self.owner_hwnd));
            }
        }
    }

    pub(super) fn notify_parent_position_changed(&self) {
        if self.closed.get() || !self.entry.logical_visible.get() {
            return;
        }
        let owner_showing = unsafe {
            IsWindowVisible(self.owner_hwnd).as_bool() && !IsIconic(self.owner_hwnd).as_bool()
        };
        apply_entry_placement(self.owner_hwnd, &self.entry, owner_showing);
    }

    pub(super) fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        self.focus_parent_if_owned();
        self.entry.logical_visible.set(false);
        self.entry.native_visible.set(false);
        unregister_owned_host(self.owner_hwnd, self.host_hwnd);
        unsafe {
            let _ = self.controller.SetIsVisible(false);
            let _ = ShowWindow(self.host_hwnd, SW_HIDE);
            let _ = self.controller.Close();
            let _ = DestroyWindow(self.host_hwnd);
        }
    }
}

pub(super) fn compute_physical_geometry(
    document: Bounds<Pixels>,
    visible: Bounds<Pixels>,
    scale: f64,
) -> (PhysicalRect, Option<ClipRect>) {
    let to_px = |value: Pixels| (f64::from(value) * scale).round() as i32;
    let origin_x = to_px(document.origin.x);
    let origin_y = to_px(document.origin.y);
    let width = to_px(document.size.width).max(0);
    let height = to_px(document.size.height).max(0);

    let start_x = to_px(visible.left());
    let start_y = to_px(visible.top());
    let end_x = to_px(visible.right());
    let end_y = to_px(visible.bottom());

    let clip = [
        (start_x - origin_x).clamp(0, width),
        (start_y - origin_y).clamp(0, height),
        if visible.right() >= document.right() {
            width
        } else {
            (end_x - origin_x).clamp(0, width)
        },
        if visible.bottom() >= document.bottom() {
            height
        } else {
            (end_y - origin_y).clamp(0, height)
        },
    ];

    (
        PhysicalRect {
            x: origin_x,
            y: origin_y,
            width,
            height,
        },
        (clip != [0, 0, width, height]).then_some(clip),
    )
}

unsafe fn apply_theme(
    webview: &ICoreWebView2,
    controller: &ICoreWebView2Controller,
    dark: bool,
    bg_rgba: (u8, u8, u8, u8),
) {
    if let Ok(c2) = controller.cast::<ICoreWebView2Controller2>() {
        let (r, g, b, _) = bg_rgba;
        let _ = unsafe {
            c2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                R: r,
                G: g,
                B: b,
                A: 255,
            })
        };
    }
    if let Ok(w13) = webview.cast::<ICoreWebView2_13>()
        && let Ok(profile) = unsafe { w13.Profile() }
    {
        let scheme = if dark {
            COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK
        } else {
            COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT
        };
        let _ = unsafe { profile.SetPreferredColorScheme(scheme) };
    }
}

fn read_source(webview: &ICoreWebView2) -> String {
    let mut uri = PWSTR::null();
    if unsafe { webview.Source(&mut uri) }.is_ok() && !uri.is_null() {
        take_pwstr(uri)
    } else {
        String::new()
    }
}

fn read_history_flags(webview: &ICoreWebView2) -> (bool, bool) {
    let mut back = BOOL(0);
    let mut forward = BOOL(0);
    let _ = unsafe { webview.CanGoBack(&mut back) };
    let _ = unsafe { webview.CanGoForward(&mut forward) };
    (back.as_bool(), forward.as_bool())
}

unsafe fn attach_events(
    tab_id: Uuid,
    owner_hwnd: HWND,
    webview: &ICoreWebView2,
    controller: &ICoreWebView2Controller,
    nav_guard: Rc<NavigationGuard>,
    event_tx: async_channel::Sender<NativeBrowserEvent>,
) -> Result<()> {
    let mut token = 0i64;

    {
        let tx = event_tx.clone();
        let guard = nav_guard.clone();
        unsafe {
            webview.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
                    if let Some(args) = args {
                        let mut uri = PWSTR::null();
                        if args.Uri(&mut uri).is_ok() && !uri.is_null() {
                            let url = take_pwstr(uri);
                            let mut redirected = BOOL(0);
                            let mut user_initiated = BOOL(0);
                            let _ = args.IsRedirected(&mut redirected);
                            let _ = args.IsUserInitiated(&mut user_initiated);
                            let is_redirected = redirected.as_bool();
                            let is_user_initiated = user_initiated.as_bool();

                            let is_host_nav = if !is_redirected {
                                let matches_url =
                                    guard.pending_host_url.borrow().as_deref().is_some_and(
                                        |pending| pending == super::canonical_url_key(&url),
                                    );
                                if matches_url {
                                    *guard.pending_host_url.borrow_mut() = None;
                                    guard.pending_host_history.set(false);
                                    true
                                } else if guard.pending_host_history.replace(false) {
                                    *guard.pending_host_url.borrow_mut() = None;
                                    true
                                } else {
                                    *guard.pending_host_url.borrow_mut() = None;
                                    false
                                }
                            } else {
                                false
                            };

                            let decision = if is_host_nav {
                                super::validate_navigation(
                                    None,
                                    &url,
                                    super::NavigationOrigin::UserExplicit,
                                )
                            } else {
                                let live_source = sender.as_ref().map(read_source).filter(|s| {
                                    !s.is_empty() && !s.eq_ignore_ascii_case("about:blank")
                                });
                                let last_allowed = {
                                    let s = guard.last_allowed_url.borrow();
                                    (!s.is_empty() && !s.eq_ignore_ascii_case("about:blank"))
                                        .then(|| s.clone())
                                };
                                let source = if is_redirected {
                                    last_allowed.or(live_source)
                                } else {
                                    live_source.or(last_allowed)
                                };
                                super::validate_navigation(
                                    source.as_deref(),
                                    &url,
                                    super::NavigationOrigin::PageNavigation {
                                        is_redirected,
                                        is_user_initiated,
                                    },
                                )
                            };

                            if let Err(reason) = decision {
                                let _ = args.SetCancel(true);
                                let _ = tx.try_send(NativeBrowserEvent::NavigationBlocked {
                                    tab_id,
                                    url,
                                    reason,
                                });
                            } else {
                                if !url.is_empty() && !url.eq_ignore_ascii_case("about:blank") {
                                    *guard.last_allowed_url.borrow_mut() = url.clone();
                                }
                                let _ = tx.try_send(NativeBrowserEvent::NavigationStarting {
                                    tab_id,
                                    url,
                                });
                            }
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
        }
        .context(t(
            "Failed to bind NavigationStarting event",
            "绑定 NavigationStarting 事件失败",
        ))?;
    }

    {
        let tx = event_tx.clone();
        let guard = nav_guard.clone();
        unsafe {
            webview.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |sender, _| {
                    if let Some(wv) = sender {
                        let url = read_source(&wv);
                        if !url.is_empty() && !url.eq_ignore_ascii_case("about:blank") {
                            *guard.last_allowed_url.borrow_mut() = url.clone();
                        }
                        let _ = tx.try_send(NativeBrowserEvent::SourceChanged { tab_id, url });
                    }
                    Ok(())
                })),
                &mut token,
            )
        }
        .context(t(
            "Failed to bind SourceChanged event",
            "绑定 SourceChanged 事件失败",
        ))?;
    }

    {
        let tx = event_tx.clone();
        unsafe {
            webview.add_HistoryChanged(
                &HistoryChangedEventHandler::create(Box::new(move |sender, _| {
                    if let Some(wv) = sender {
                        let (can_go_back, can_go_forward) = read_history_flags(&wv);
                        let _ = tx.try_send(NativeBrowserEvent::HistoryChanged {
                            tab_id,
                            can_go_back,
                            can_go_forward,
                        });
                    }
                    Ok(())
                })),
                &mut token,
            )
        }
        .context(t(
            "Failed to bind HistoryChanged event",
            "绑定 HistoryChanged 事件失败",
        ))?;
    }

    {
        let tx = event_tx.clone();
        unsafe {
            webview.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                    let (url, can_go_back, can_go_forward) = if let Some(wv) = sender {
                        let (b, f) = read_history_flags(&wv);
                        (read_source(&wv), b, f)
                    } else {
                        (String::new(), false, false)
                    };
                    let mut success = BOOL(1);
                    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
                    if let Some(args) = args {
                        let _ = args.IsSuccess(&mut success);
                        let _ = args.WebErrorStatus(&mut status);
                    }
                    let _ = tx.try_send(NativeBrowserEvent::NavigationCompleted {
                        tab_id,
                        url,
                        success: success.as_bool(),
                        status: status.0,
                        can_go_back,
                        can_go_forward,
                    });
                    Ok(())
                })),
                &mut token,
            )
        }
        .context(t(
            "Failed to bind NavigationCompleted event",
            "绑定 NavigationCompleted 事件失败",
        ))?;
    }

    {
        let tx = event_tx.clone();
        unsafe {
            webview.add_DocumentTitleChanged(
                &DocumentTitleChangedEventHandler::create(Box::new(move |sender, _| {
                    if let Some(wv) = sender {
                        let mut title = PWSTR::null();
                        if wv.DocumentTitle(&mut title).is_ok() && !title.is_null() {
                            let _ = tx.try_send(NativeBrowserEvent::TitleChanged {
                                tab_id,
                                title: take_pwstr(title),
                            });
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
        }
        .context(t(
            "Failed to bind DocumentTitleChanged event",
            "绑定 DocumentTitleChanged 事件失败",
        ))?;
    }

    {
        let tx = event_tx.clone();
        let guard = nav_guard;
        unsafe {
            webview.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(move |sender, args| {
                    if let Some(args) = args {
                        let _ = args.SetHandled(true);
                        let mut uri = PWSTR::null();
                        if args.Uri(&mut uri).is_ok() && !uri.is_null() {
                            let url = take_pwstr(uri);
                            let mut user_initiated = BOOL(0);
                            let _ = args.IsUserInitiated(&mut user_initiated);
                            let is_user_initiated = user_initiated.as_bool();
                            let source_url = sender
                                .as_ref()
                                .map(read_source)
                                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("about:blank"))
                                .unwrap_or_else(|| guard.last_allowed_url.borrow().clone());
                            let source_opt = (!source_url.is_empty()
                                && !source_url.eq_ignore_ascii_case("about:blank"))
                            .then_some(source_url.as_str());
                            match super::validate_navigation(
                                source_opt,
                                &url,
                                super::NavigationOrigin::NewWindow { is_user_initiated },
                            ) {
                                Ok(()) => {
                                    let _ = tx.try_send(NativeBrowserEvent::NewWindowRequested {
                                        source_url,
                                        url,
                                        is_user_initiated,
                                    });
                                }
                                Err(reason) => {
                                    let _ = tx.try_send(NativeBrowserEvent::NavigationBlocked {
                                        tab_id,
                                        url,
                                        reason,
                                    });
                                }
                            }
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
        }
        .context(t(
            "Failed to bind NewWindowRequested event",
            "绑定 NewWindowRequested 事件失败",
        ))?;
    }

    {
        let tx = event_tx.clone();
        unsafe {
            webview.add_WindowCloseRequested(
                &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                    let _ = tx.try_send(NativeBrowserEvent::CloseRequested { tab_id });
                    Ok(())
                })),
                &mut token,
            )
        }
        .context(t(
            "Failed to bind WindowCloseRequested event",
            "绑定 WindowCloseRequested 事件失败",
        ))?;
    }

    {
        let tx = event_tx.clone();
        unsafe {
            webview.add_ProcessFailed(
                &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                    let kind = args
                        .and_then(|a| {
                            let mut k = COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
                            a.ProcessFailedKind(&mut k).ok().map(|()| k)
                        })
                        .map(|k| format!("{k:?}"))
                        .unwrap_or_else(|| "unknown".into());
                    let _ = tx.try_send(NativeBrowserEvent::ProcessFailed {
                        tab_id,
                        reason: kind,
                    });
                    Ok(())
                })),
                &mut token,
            )
        }
        .context(t(
            "Failed to bind ProcessFailed event",
            "绑定 ProcessFailed 事件失败",
        ))?;
    }

    {
        let tx = event_tx.clone();
        unsafe {
            controller.add_ZoomFactorChanged(
                &ZoomFactorChangedEventHandler::create(Box::new(move |sender, _| {
                    if let Some(ctrl) = sender {
                        let mut zoom = 1.0f64;
                        if ctrl.ZoomFactor(&mut zoom).is_ok() {
                            let _ = tx.try_send(NativeBrowserEvent::ZoomChanged { tab_id, zoom });
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
        }
        .context(t(
            "Failed to bind ZoomFactorChanged event",
            "绑定 ZoomFactorChanged 事件失败",
        ))?;
    }

    {
        let tx = event_tx.clone();
        unsafe {
            webview.add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        let mut raw = PWSTR::null();
                        if args.TryGetWebMessageAsString(&mut raw).is_ok() && !raw.is_null() {
                            let message = take_pwstr(raw);
                            let _ = tx.try_send(NativeBrowserEvent::WebMessage { tab_id, message });
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
        }
        .context(t(
            "Failed to bind WebMessageReceived event",
            "绑定 WebMessageReceived 事件失败",
        ))?;
    }

    {
        let tx = event_tx;
        let owner_raw = owner_hwnd.0 as isize;
        unsafe {
            controller.add_AcceleratorKeyPressed(
                &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN;
                    if args.KeyEventKind(&mut kind).is_err() {
                        return Ok(());
                    }
                    if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                        && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                    {
                        return Ok(());
                    }
                    let mut vk = 0u32;
                    if args.VirtualKey(&mut vk).is_err() {
                        return Ok(());
                    }
                    let ctrl = key_down(VK_CONTROL.0 as i32);
                    let shift = key_down(VK_SHIFT.0 as i32);
                    let alt = key_down(VK_MENU.0 as i32);
                    if let Some((shortcut, return_focus)) =
                        map_accelerator(vk as u16, ctrl, shift, alt)
                    {
                        let _ = args.SetHandled(true);
                        if return_focus {
                            let owner = HWND(owner_raw as *mut core::ffi::c_void);
                            let _ = SetForegroundWindow(owner);
                            let _ = SetFocus(Some(owner));
                        }
                        let _ = tx.try_send(NativeBrowserEvent::Shortcut(shortcut));
                    }
                    Ok(())
                })),
                &mut token,
            )
        }
        .context(t(
            "Failed to bind AcceleratorKeyPressed event",
            "绑定 AcceleratorKeyPressed 事件失败",
        ))?;
    }

    Ok(())
}

fn key_down(vk: i32) -> bool {
    (unsafe { GetKeyState(vk) } as u16 & 0x8000) != 0
}

pub(super) fn map_accelerator(
    vk: u16,
    ctrl: bool,
    shift: bool,
    alt: bool,
) -> Option<(BrowserShortcut, bool)> {
    map_accelerator_with_devtools(vk, ctrl, shift, alt, devtools_enabled())
}

fn map_accelerator_with_devtools(
    vk: u16,
    ctrl: bool,
    shift: bool,
    alt: bool,
    allow_devtools: bool,
) -> Option<(BrowserShortcut, bool)> {
    if !ctrl && !alt && !shift {
        return match vk {
            v if v == VK_F5.0 => Some((BrowserShortcut::Reload, false)),
            v if v == VK_F12.0 && allow_devtools => Some((BrowserShortcut::DevTools, false)),
            _ => None,
        };
    }
    if ctrl && !alt {
        if shift {
            return match vk {
                v if v == VK_TAB.0 => Some((BrowserShortcut::PrevTab, false)),
                0x4D /* M */ => Some((BrowserShortcut::ToggleRightSidebarExpand, false)),
                0x58 /* X */ => Some((BrowserShortcut::CaptureRegion, false)),
                _ => None,
            };
        }
        return match vk {
            0x54 /* T */ => Some((BrowserShortcut::NewTab, true)),
            0x57 /* W */ => Some((BrowserShortcut::CloseTab, false)),
            0x4C /* L */ => Some((BrowserShortcut::FocusAddress, true)),
            0x52 /* R */ => Some((BrowserShortcut::Reload, false)),
            0x42 /* B */ => Some((BrowserShortcut::ToggleLeftSidebar, false)),
            0x4A /* J */ => Some((BrowserShortcut::OpenNextPending, true)),
            0x4B /* K */ => Some((BrowserShortcut::FocusSearch, true)),
            v if v == VK_OEM_COMMA.0 => Some((BrowserShortcut::OpenSettings, true)),
            v if v == VK_TAB.0 => Some((BrowserShortcut::NextTab, false)),
            v if v == VK_OEM_PLUS.0 || v == VK_ADD.0 => Some((BrowserShortcut::ZoomIn, false)),
            v if v == VK_OEM_MINUS.0 || v == VK_SUBTRACT.0 => Some((BrowserShortcut::ZoomOut, false)),
            0x30 /* 0 */ => Some((BrowserShortcut::ZoomReset, false)),
            v if v == VK_NUMPAD0.0 => Some((BrowserShortcut::ZoomReset, false)),
            0x31..=0x36 /* 1..=6 */ => {
                Some((BrowserShortcut::SwitchSideTab((vk - 0x30) as u8), true))
            }
            _ => None,
        };
    }
    None
}

fn ensure_host_class_registered() -> Result<()> {
    static REGISTERED: OnceLock<std::result::Result<(), String>> = OnceLock::new();
    let res = REGISTERED.get_or_init(|| {
        unsafe extern "system" fn host_wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe {
                if msg == WM_SETFOCUS
                    && let Ok(child) = GetWindow(hwnd, GW_CHILD)
                    && !child.0.is_null()
                {
                    let _ = SetFocus(Some(child));
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }

        let hinstance = unsafe { GetModuleHandleW(None) }.map_err(|err| {
            tf!(
                "Failed to get module handle: {err}",
                "获取模块句柄失败：{err}"
            )
        })?;
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(host_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance.into(),
            hIcon: HICON::default(),
            hCursor: HCURSOR::default(),
            hbrBackground: HBRUSH::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: HOST_CLASS_NAME,
            hIconSm: HICON::default(),
        };
        let atom = unsafe { RegisterClassExW(&class) };
        if atom == 0 {
            let err = windows::core::Error::from_thread();
            // ERROR_CLASS_ALREADY_EXISTS (1410)
            if err.code().0 != 0x8007_0582u32 as i32 {
                return Err(tf!(
                    "Failed to register WebView2 host window class: {err}",
                    "注册 WebView2 容器窗口类失败：{err}"
                ));
            }
        }
        Ok(())
    });
    res.as_ref().map(|_| ()).map_err(|err| anyhow!("{err}"))
}

/// Creates a borderless owned popup window (`WS_POPUP` + `WS_EX_TOOLWINDOW`) whose owner is the
/// GPUI window. Because GPUI creates its DirectComposition target with `topmost = true`, a
/// `WS_CHILD` window would composite *behind* GPUI's swap chain (washed out in frosted glass mode
/// and completely hidden in opaque mode). An owned `WS_POPUP` always composites cleanly above the
/// owner's DirectComposition tree while staying paired in Z-order and hidden from the taskbar.
fn create_host_hwnd(owner: HWND) -> Result<HWND> {
    ensure_host_class_registered()?;
    let hinstance = unsafe { GetModuleHandleW(None) }
        .context(t("Failed to get module handle", "获取模块句柄失败"))?;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            HOST_CLASS_NAME,
            w!(""),
            WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            Some(owner),
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .context(t(
        "Failed to create WebView2 host window",
        "创建 WebView2 宿主窗口失败",
    ))?;
    Ok(hwnd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    #[test]
    fn physical_geometry_handles_fractional_dpi_and_clipping() {
        let origin = point(px(10.5), px(20.5));
        let document = Bounds::new(origin, size(px(300.0), px(400.0)));
        let visible = Bounds::new(point(px(30.5), px(20.5)), size(px(280.0), px(350.0)));
        let (rect, clip) = compute_physical_geometry(document, visible, 1.25);
        assert_eq!(
            rect,
            PhysicalRect {
                x: 13,
                y: 26,
                width: 375,
                height: 500,
            }
        );
        assert_eq!(clip, Some([25, 0, 375, 437]));

        let (full_rect, full_clip) = compute_physical_geometry(document, document, 1.25);
        assert_eq!(full_rect, rect);
        assert_eq!(full_clip, None);
    }

    #[test]
    fn accelerator_mapping_covers_core_browser_and_workbench_shortcuts() {
        assert_eq!(
            map_accelerator(0x54, true, false, false),
            Some((BrowserShortcut::NewTab, true))
        );
        assert_eq!(
            map_accelerator(0x57, true, false, false),
            Some((BrowserShortcut::CloseTab, false))
        );
        assert_eq!(
            map_accelerator(0x4C, true, false, false),
            Some((BrowserShortcut::FocusAddress, true))
        );
        assert_eq!(
            map_accelerator(VK_F5.0, false, false, false),
            Some((BrowserShortcut::Reload, false))
        );
        assert_eq!(
            map_accelerator(VK_F12.0, false, false, false),
            Some((BrowserShortcut::DevTools, false))
        );
        assert!(devtools_enabled_for_build(true));
        assert!(!devtools_enabled_for_build(false));
        assert_eq!(
            map_accelerator_with_devtools(VK_F12.0, false, false, false, false),
            None
        );
        assert_eq!(
            map_accelerator_with_devtools(VK_F5.0, false, false, false, false),
            Some((BrowserShortcut::Reload, false))
        );
        assert_eq!(
            map_accelerator(0x35, true, false, false),
            Some((BrowserShortcut::SwitchSideTab(5), true))
        );
        assert_eq!(
            map_accelerator(0x4A, true, false, false),
            Some((BrowserShortcut::OpenNextPending, true))
        );
        assert_eq!(
            map_accelerator(0x4D, true, true, false),
            Some((BrowserShortcut::ToggleRightSidebarExpand, false))
        );
        assert_eq!(
            map_accelerator(0x58, true, true, false),
            Some((BrowserShortcut::CaptureRegion, false))
        );
        // Copy / paste / find in page stay handled natively by WebView2.
        assert_eq!(map_accelerator(0x43, true, false, false), None);
        assert_eq!(map_accelerator(0x46, true, false, false), None);
    }

    #[test]
    fn tooltip_cutout_translates_into_host_local_coords_and_ignores_non_overlapping() {
        let host = PhysicalRect {
            x: 800,
            y: 120,
            width: 400,
            height: 600,
        };
        // Non-overlapping tooltip in left sidebar -> None
        let far = Bounds::new(point(px(20.0), px(40.0)), size(px(120.0), px(28.0)));
        assert_eq!(compute_local_cutout(host, far, px(6.0), 1.0), None);

        // Tooltip hanging across top edge of WebView2 at 1.5x DPI
        let overlapping = Bounds::new(point(px(600.0), px(70.0)), size(px(80.0), px(28.0)));
        // Physical tooltip: left=900-1=899, top=105-1=104, right=1020+1=1021, bottom=147+1=148
        // Local to host (800, 120): left=99, top=-16 (unclamped!), right=221, bottom=28
        let local = compute_local_cutout(host, overlapping, px(6.0), 1.5).expect("overlap");
        assert_eq!(
            local,
            LocalCutout {
                left: 99,
                top: -16,
                right: 221,
                bottom: 28,
                ellipse: 18,
            }
        );
    }
}
