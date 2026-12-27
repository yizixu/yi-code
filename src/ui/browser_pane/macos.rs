use super::{NativeBrowserEvent as Event, NavigationOrigin, validate_navigation};
use anyhow::{Result, bail, ensure};
use gpui::{Bounds, Pixels, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    ffi::{CStr, CString, c_char, c_void},
    path::Path,
    ptr,
};
use uuid::Uuid;
use yi_session::{i18n::t, tf};

type Handle = *mut c_void;
type Snapshot = std::result::Result<Vec<u8>, String>;

unsafe extern "C" {
    fn yi_web_create(parent: Handle, context: *const c_void, profile: *const u8) -> Handle;
    fn yi_web_release(view: Handle);
    fn yi_web_navigate(view: Handle, url: *const c_char) -> bool;
    fn yi_web_layout(
        view: Handle,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        dx: f64,
        dy: f64,
        dw: f64,
        dh: f64,
    );
    fn yi_web_visible(view: Handle, visible: bool);
    fn yi_web_zoom(view: Handle, zoom: f64);
    fn yi_web_theme(view: Handle, dark: bool, r: u8, g: u8, b: u8);
    fn yi_web_focus(view: Handle, focus: bool);
    fn yi_web_reload(view: Handle);
    fn yi_web_stop(view: Handle);
    fn yi_web_back(view: Handle);
    fn yi_web_forward(view: Handle);
    fn yi_web_clear(view: Handle);
    fn yi_web_script(view: Handle, script: *const c_char);
    fn yi_web_snapshot(view: Handle, ctx: Handle);
}

pub(super) fn devtools_enabled() -> bool {
    false
}

struct Events {
    tab_id: Uuid,
    tx: async_channel::Sender<Event>,
}

// The delegate is detached on the AppKit main thread before its context is freed.
#[unsafe(no_mangle)]
unsafe extern "C" fn yi_web_event(
    context: *const Events,
    kind: *const c_char,
    url: *const c_char,
    value: *const c_char,
    back: bool,
    forward: bool,
    status: i32,
) -> bool {
    let events = unsafe { &*context };
    let tab_id = events.tab_id;
    let to_string = |s| unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned();
    let url = to_string(url);
    let value = to_string(value);
    let send = |event| {
        let _ = events.tx.try_send(event);
    };
    match unsafe { CStr::from_ptr(kind) }.to_bytes() {
        b"request" => {
            let origin = if back {
                NavigationOrigin::UserExplicit
            } else {
                NavigationOrigin::PageNavigation {
                    is_redirected: !forward,
                    is_user_initiated: forward,
                }
            };
            if let Err(reason) = validate_navigation(Some(&url), &value, origin) {
                send(Event::NavigationBlocked {
                    tab_id,
                    url: value,
                    reason,
                });
                return false;
            }
            send(Event::NavigationStarting { tab_id, url: value });
        }
        b"commit" => send(Event::SourceChanged { tab_id, url }),
        b"finish" => {
            send(Event::NavigationCompleted {
                tab_id,
                url,
                success: status == 0,
                status,
                can_go_back: back,
                can_go_forward: forward,
            });
            if !value.is_empty() {
                send(Event::TitleChanged {
                    tab_id,
                    title: value,
                });
            }
        }
        b"popup" => send(Event::NewWindowRequested {
            source_url: url,
            url: value,
            is_user_initiated: status != 0,
        }),
        b"message" => send(Event::WebMessage {
            tab_id,
            message: value,
        }),
        b"close" => send(Event::CloseRequested { tab_id }),
        b"terminate" => send(Event::ProcessFailed {
            tab_id,
            reason: t("WebKit terminated", "WebKit 已终止").into(),
        }),
        _ => return false,
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn yi_web_snapshot_done(ctx: Handle, data: *const u8, len: usize) {
    let tx = unsafe { Box::from_raw(ctx.cast::<async_channel::Sender<Snapshot>>()) };
    let result = if data.is_null() || len == 0 {
        Err(t("WebKit screenshot failed", "WebKit 截图失败").into())
    } else {
        Ok(unsafe { std::slice::from_raw_parts(data, len) }.to_vec())
    };
    let _ = tx.try_send(result);
}

pub(super) struct NativeWebView {
    handle: Cell<Handle>,
    _events: Box<Events>,
}
impl NativeWebView {
    pub(super) fn new(
        window: &Window,
        tab_id: Uuid,
        tx: async_channel::Sender<Event>,
        profile: &Path,
    ) -> Result<Self> {
        let RawWindowHandle::AppKit(parent) = HasWindowHandle::window_handle(window)
            .map_err(|e| anyhow::anyhow!("{}", tf!("Failed to get view: {e}", "无法获取视图 {e}")))?
            .as_raw()
        else {
            bail!(
                "{}",
                t("Failed to locate AppKit view", "无法定位 AppKit 视图")
            )
        };
        let events = Box::new(Events { tab_id, tx });
        let id = Sha256::digest(profile.as_os_str().as_encoded_bytes());
        let handle = unsafe {
            yi_web_create(
                parent.ns_view.as_ptr(),
                ptr::from_ref(&*events).cast(),
                id.as_ptr(),
            )
        };
        ensure!(
            !handle.is_null(),
            "{}",
            t("Failed to create WebKit view", "无法创建 WebKit 视图")
        );
        Ok(Self {
            handle: Cell::new(handle),
            _events: events,
        })
    }
    fn view(&self) -> Result<Handle> {
        let view = self.handle.get();
        ensure!(
            !view.is_null(),
            "{}",
            t("Browser view is closed", "浏览器视图已关闭")
        );
        Ok(view)
    }
    pub(super) fn close(&self) {
        let handle = self.handle.replace(ptr::null_mut());
        if !handle.is_null() {
            unsafe { yi_web_release(handle) }
        }
    }
    pub(super) fn navigate(&self, url: &str) -> Result<()> {
        validate_navigation(None, url, NavigationOrigin::UserExplicit)
            .map_err(anyhow::Error::msg)?;
        let url = CString::new(url)?;
        ensure!(
            unsafe { yi_web_navigate(self.view()?, url.as_ptr()) },
            "{}",
            t("Failed to open webpage", "无法打开网页")
        );
        Ok(())
    }
    pub(super) fn set_geometry(
        &self,
        document: Bounds<Pixels>,
        clip: Bounds<Pixels>,
        _: f32,
    ) -> Result<()> {
        let visible = document.intersect(&clip);
        if visible.is_empty() {
            self.set_visible(false);
            return Ok(());
        }
        let pt = |p: Pixels| f64::from(f32::from(p));
        unsafe {
            yi_web_layout(
                self.view()?,
                pt(visible.origin.x),
                pt(visible.origin.y),
                pt(visible.size.width),
                pt(visible.size.height),
                pt(document.origin.x),
                pt(document.origin.y),
                pt(document.size.width),
                pt(document.size.height),
            )
        };
        Ok(())
    }
    pub(super) fn set_visible(&self, visible: bool) {
        unsafe { yi_web_visible(self.handle.get(), visible) }
    }
    pub(super) fn set_theme(&self, dark: bool, (r, g, b, _): (u8, u8, u8, u8)) {
        unsafe { yi_web_theme(self.handle.get(), dark, r, g, b) }
    }
    pub(super) fn set_zoom(&self, zoom: f64) -> Result<()> {
        unsafe { yi_web_zoom(self.view()?, zoom) };
        Ok(())
    }
    pub(super) fn focus(&self) {
        unsafe { yi_web_focus(self.handle.get(), true) }
    }
    pub(super) fn focus_parent(&self) {
        unsafe { yi_web_focus(self.handle.get(), false) }
    }
    pub(super) fn reload(&self) -> Result<()> {
        unsafe { yi_web_reload(self.view()?) };
        Ok(())
    }
    pub(super) fn stop(&self) -> Result<()> {
        unsafe { yi_web_stop(self.view()?) };
        Ok(())
    }
    pub(super) fn go_back(&self) -> Result<()> {
        unsafe { yi_web_back(self.view()?) };
        Ok(())
    }
    pub(super) fn go_forward(&self) -> Result<()> {
        unsafe { yi_web_forward(self.view()?) };
        Ok(())
    }
    pub(super) fn clear_browsing_data(&self) -> Result<()> {
        unsafe { yi_web_clear(self.view()?) };
        Ok(())
    }
    pub(super) fn execute_script_async(&self, script: &str) -> Result<()> {
        let code = CString::new(script)?;
        unsafe { yi_web_script(self.view()?, code.as_ptr()) };
        Ok(())
    }
    pub(super) fn capture_preview_png_async(&self) -> Result<async_channel::Receiver<Snapshot>> {
        let (tx, rx) = async_channel::bounded(1);
        unsafe { yi_web_snapshot(self.view()?, Box::into_raw(Box::new(tx)).cast()) };
        Ok(rx)
    }
}
impl Drop for NativeWebView {
    fn drop(&mut self) {
        self.close()
    }
}
