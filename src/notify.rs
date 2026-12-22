use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicIsize, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertKind {
    Completed,
    Failed,
    Mention,
    Approval,
    Question,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastActivation {
    pub session_slug: Option<String>,
}

const APP_USER_MODEL_ID: &str = "YiCode.Desktop";
const APP_DISPLAY_NAME: &str = "yi-code";
const TOAST_ICON_FILE_NAME: &str = "yi-code-toast-icon.png";
const TOAST_ICON_SVG: &[u8] = include_bytes!("../assets/yi-code-logo.svg");
const MAX_RETAINED_TOASTS: usize = 32;

static MAIN_WINDOW_HWND: AtomicIsize = AtomicIsize::new(0);
static ACTIVATION_TX: OnceLock<Mutex<Option<async_channel::Sender<ToastActivation>>>> =
    OnceLock::new();
static DATA_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBeep(utype: u32) -> i32;
}

pub fn play_sound(kind: AlertKind) {
    if cfg!(any(test, feature = "acp-smoke")) {
        return;
    }
    #[cfg(windows)]
    {
        const MB_OK: u32 = 0x0000_0000;
        const MB_ICONEXCLAMATION: u32 = 0x0000_0030;
        let tone = match kind {
            AlertKind::Completed | AlertKind::Mention => MB_OK,
            AlertKind::Approval | AlertKind::Question | AlertKind::Failed => MB_ICONEXCLAMATION,
        };
        // SAFETY: Win32 MessageBeep is thread-safe and takes a plain flag value.
        unsafe {
            let _ = MessageBeep(tone);
        }
    }
    #[cfg(not(windows))]
    let _ = kind;
}

pub fn init_desktop_notifications(data_dir: &Path) {
    let store = DATA_DIR.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = store.lock() {
        *guard = Some(data_dir.to_path_buf());
    }
    if cfg!(any(test, feature = "acp-smoke")) {
        return;
    }
    #[cfg(windows)]
    windows_toast::ensure_registered(Some(data_dir));
}

pub fn register_main_window(hwnd_raw: isize) {
    MAIN_WINDOW_HWND.store(hwnd_raw, Ordering::Relaxed);
}

pub fn set_activation_sender(tx: async_channel::Sender<ToastActivation>) {
    let slot = ACTIVATION_TX.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(tx);
    }
}

pub fn bring_main_window_to_front() {
    #[cfg(windows)]
    {
        let raw = MAIN_WINDOW_HWND.load(Ordering::Relaxed);
        if raw != 0 {
            windows_toast::bring_hwnd_to_front(raw);
        }
    }
}

fn emit_activation(activation: ToastActivation) {
    let Some(slot) = ACTIVATION_TX.get() else {
        return;
    };
    let sender = slot.lock().ok().and_then(|guard| guard.clone());
    if let Some(tx) = sender {
        let _ = tx.try_send(activation);
    }
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => {}
            other => out.push(other),
        }
    }
    out
}

fn toast_xml(title: &str, body: &str, session_slug: Option<&str>) -> String {
    let launch_attr = session_slug
        .map(|slug| format!(r#" launch="{}""#, escape_xml(&format!("session:{slug}"))))
        .unwrap_or_default();
    format!(
        r#"<toast{launch_attr}><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual><audio silent="true"/></toast>"#,
        escape_xml(title),
        escape_xml(body),
    )
}

fn session_toast_group(slug: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(slug.as_bytes());
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn render_toast_icon_png() -> Option<Vec<u8>> {
    let tree = resvg::usvg::Tree::from_data(TOAST_ICON_SVG, &resvg::usvg::Options::default()).ok()?;
    let size = tree.size().to_int_size();
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size.width(), size.height())?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().ok()
}

fn ensure_toast_icon(data_dir: &Path) -> Option<PathBuf> {
    let png = render_toast_icon_png()?;
    let path = data_dir.join(TOAST_ICON_FILE_NAME);
    let unchanged = std::fs::read(&path)
        .map(|existing| existing == png)
        .unwrap_or(false);
    if !unchanged {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&path, &png).ok()?;
    }
    Some(dunce::simplified(&path).to_path_buf())
}

pub fn send_windows_toast(title: &str, body: &str, session_slug: Option<&str>) {
    if cfg!(any(test, feature = "acp-smoke")) {
        return;
    }
    #[cfg(windows)]
    windows_toast::enqueue_show(
        title.to_owned(),
        body.to_owned(),
        session_slug.map(str::to_owned),
    );
    #[cfg(not(windows))]
    let _ = (title, body, session_slug);
}

pub fn clear_session_toasts(session_slug: &str) {
    if cfg!(any(test, feature = "acp-smoke")) {
        return;
    }
    #[cfg(windows)]
    windows_toast::enqueue_clear_session(session_slug.to_owned());
    #[cfg(not(windows))]
    let _ = session_slug;
}

#[cfg(windows)]
mod windows_toast {
    use super::{
        APP_DISPLAY_NAME, APP_USER_MODEL_ID, DATA_DIR, MAX_RETAINED_TOASTS, ToastActivation,
        bring_main_window_to_front, emit_activation, ensure_toast_icon, session_toast_group,
        toast_xml,
    };
    use std::{
        collections::VecDeque,
        path::Path,
        sync::{
            Once, OnceLock,
            mpsc::{self, Sender},
        },
    };
    use windows::{
        Data::Xml::Dom::XmlDocument,
        Foundation::TypedEventHandler,
        UI::Notifications::{ToastNotification, ToastNotificationManager},
        Win32::{
            Foundation::HWND,
            System::{
                Threading::{AttachThreadInput, GetCurrentThreadId},
                WinRT::{RO_INIT_MULTITHREADED, RoInitialize},
            },
            UI::{
                Shell::SetCurrentProcessExplicitAppUserModelID,
                WindowsAndMessaging::{
                    BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
                    HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, IsWindow, IsWindowVisible,
                    SW_RESTORE, SW_SHOW, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
                    SetForegroundWindow, SetWindowPos, ShowWindow,
                },
            },
        },
        core::{HSTRING, IInspectable},
    };
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    enum ToastCommand {
        Show {
            title: String,
            body: String,
            session_slug: Option<String>,
        },
        ClearSession {
            session_slug: String,
        },
    }

    struct RetainedToast {
        session_slug: Option<String>,
        _toast: ToastNotification,
    }

    static AUMID_SET: Once = Once::new();
    static WORKER_TX: OnceLock<Sender<ToastCommand>> = OnceLock::new();

    pub(super) fn ensure_registered(data_dir: Option<&Path>) {
        AUMID_SET.call_once(|| {
            let aumid = HSTRING::from(APP_USER_MODEL_ID);
            unsafe {
                let _ = SetCurrentProcessExplicitAppUserModelID(&aumid);
            }
        });

        let resolved_dir = data_dir.map(Path::to_path_buf).or_else(|| {
            DATA_DIR
                .get()
                .and_then(|cell| cell.lock().ok())
                .and_then(|guard| guard.clone())
        });
        let icon_path = resolved_dir.as_deref().and_then(ensure_toast_icon);

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key_path = format!(r"Software\Classes\AppUserModelId\{APP_USER_MODEL_ID}");
        if let Ok((key, _)) = hkcu.create_subkey(&key_path) {
            let _ = key.set_value("DisplayName", &APP_DISPLAY_NAME);
            let _ = key.set_value("IconBackgroundColor", &"0");
            if let Some(icon) = icon_path {
                let _ = key.set_value("IconUri", &icon.to_string_lossy().as_ref());
            }
        }
    }

    pub(super) fn bring_hwnd_to_front(hwnd_raw: isize) {
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool() {
                return;
            }
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }

            let _ = BringWindowToTop(hwnd);
            if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
                return;
            }

            let fg = GetForegroundWindow();
            let fg_tid = if fg.0.is_null() {
                0
            } else {
                GetWindowThreadProcessId(fg, None)
            };
            let target_tid = GetWindowThreadProcessId(hwnd, None);
            let cur_tid = GetCurrentThreadId();

            let attached_fg = fg_tid != 0 && fg_tid != cur_tid
                && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let attached_target = target_tid != 0
                && target_tid != cur_tid
                && target_tid != fg_tid
                && AttachThreadInput(cur_tid, target_tid, true).as_bool();

            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);

            if attached_target {
                let _ = AttachThreadInput(cur_tid, target_tid, false);
            }
            if attached_fg {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
        }
    }

    fn worker_sender() -> &'static Sender<ToastCommand> {
        WORKER_TX.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<ToastCommand>();
            let _ = std::thread::Builder::new()
                .name("yi-code-toast".into())
                .spawn(move || {
                    unsafe {
                        let _ = RoInitialize(RO_INIT_MULTITHREADED);
                    }
                    ensure_registered(None);
                    let mut retained: VecDeque<RetainedToast> =
                        VecDeque::with_capacity(MAX_RETAINED_TOASTS);

                    while let Ok(cmd) = rx.recv() {
                        match cmd {
                            ToastCommand::Show {
                                title,
                                body,
                                session_slug,
                            } => {
                                if let Some(toast) =
                                    show_native_toast(&title, &body, session_slug.as_deref())
                                {
                                    if retained.len() >= MAX_RETAINED_TOASTS {
                                        retained.pop_front();
                                    }
                                    retained.push_back(RetainedToast {
                                        session_slug,
                                        _toast: toast,
                                    });
                                }
                            }
                            ToastCommand::ClearSession { session_slug } => {
                                remove_session_history(&session_slug);
                                retained.retain(|entry| {
                                    entry.session_slug.as_deref() != Some(session_slug.as_str())
                                });
                            }
                        }
                    }
                });
            tx
        })
    }

    pub(super) fn enqueue_show(title: String, body: String, session_slug: Option<String>) {
        let _ = worker_sender().send(ToastCommand::Show {
            title,
            body,
            session_slug,
        });
    }

    pub(super) fn enqueue_clear_session(session_slug: String) {
        let _ = worker_sender().send(ToastCommand::ClearSession { session_slug });
    }

    fn show_native_toast(
        title: &str,
        body: &str,
        session_slug: Option<&str>,
    ) -> Option<ToastNotification> {
        let xml = toast_xml(title, body, session_slug);
        let doc = XmlDocument::new().ok()?;
        doc.LoadXml(&HSTRING::from(xml)).ok()?;
        let toast = ToastNotification::CreateToastNotification(&doc).ok()?;

        if let Some(slug) = session_slug {
            let group = HSTRING::from(session_toast_group(slug));
            let _ = toast.SetGroup(&group);
        }

        let slug_for_click = session_slug.map(str::to_owned);
        let handler =
            TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, _| {
                bring_main_window_to_front();
                emit_activation(ToastActivation {
                    session_slug: slug_for_click.clone(),
                });
                Ok(())
            });
        let _ = toast.Activated(&handler);

        let aumid = HSTRING::from(APP_USER_MODEL_ID);
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&aumid).ok()?;
        notifier.Show(&toast).ok()?;
        Some(toast)
    }

    fn remove_session_history(session_slug: &str) {
        let Ok(history) = ToastNotificationManager::History() else {
            return;
        };
        let group = HSTRING::from(session_toast_group(session_slug));
        let aumid = HSTRING::from(APP_USER_MODEL_ID);
        let _ = history.RemoveGroupWithId(&group, &aumid);
    }
}

#[cfg(test)]
mod tests {
    use super::{escape_xml, render_toast_icon_png, session_toast_group, toast_xml};

    #[test]
    fn escapes_xml_in_toast_payload() {
        assert_eq!(
            escape_xml(r#"A & <B> "C" 'D'"#),
            "A &amp; &lt;B&gt; &quot;C&quot; &apos;D&apos;"
        );
        assert_eq!(
            escape_xml("测试\u{b}审批\0\u{1f}\u{fffe}\u{ffff}\t\n\r🔔"),
            "测试审批\t\n\r🔔"
        );
        let xml = toast_xml("需要审批", "会话 <demo> 等待确认", Some("chat-123&456"));
        assert!(xml.contains(r#"launch="session:chat-123&amp;456""#));
        assert!(xml.contains("需要审批"));
        assert!(xml.contains("会话 &lt;demo&gt; 等待确认"));
        assert!(xml.contains(r#"<audio silent="true"/>"#));
    }

    #[test]
    fn toast_xml_omits_launch_without_session() {
        let xml = toast_xml("测试提醒", "这是一条测试通知", None);
        assert!(xml.starts_with("<toast><visual>"));
        assert!(!xml.contains("launch="));
    }

    #[test]
    fn session_toast_group_fits_windows_limit() {
        let group = session_toast_group("chat-38f807a95e784521bc8165e3d07d703e");
        assert_eq!(group.len(), 16);
        assert!(group.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(group, session_toast_group("chat-other"));
    }

    #[test]
    fn renders_embedded_logo_png_for_toast_icon() {
        let png = render_toast_icon_png().expect("render yi-code toast icon");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n']));
    }
}
