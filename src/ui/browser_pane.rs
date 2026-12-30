use super::*;
use gpui::{assets::IconName as Asset, component::scroll::ScrollableMask};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use state_store::{SavedBrowserBookmark, SavedBrowserGroup, SavedBrowserState, SavedBrowserTab};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    rc::Rc,
};
use url::Url;
#[cfg(windows)]
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment;

mod capture;
#[cfg_attr(target_os = "macos", path = "browser_pane/macos.rs")]
mod native;
pub(in crate::ui) use capture::merge_composer_text;
#[cfg(windows)]
use native::NativeCreateParams;
use native::NativeWebView;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BrowserShortcut {
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    FocusAddress,
    Reload,
    DevTools,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ToggleLeftSidebar,
    ToggleRightSidebarExpand,
    FocusSearch,
    OpenNextPending,
    OpenSettings,
    SwitchSideTab(u8),
    CaptureRegion,
}

#[derive(Clone, Debug)]
pub(super) enum NativeBrowserEvent {
    NavigationStarting {
        tab_id: Uuid,
        url: String,
    },
    SourceChanged {
        tab_id: Uuid,
        url: String,
    },
    HistoryChanged {
        tab_id: Uuid,
        can_go_back: bool,
        can_go_forward: bool,
    },
    NavigationCompleted {
        tab_id: Uuid,
        url: String,
        success: bool,
        status: i32,
        can_go_back: bool,
        can_go_forward: bool,
    },
    TitleChanged {
        tab_id: Uuid,
        title: String,
    },
    NavigationBlocked {
        tab_id: Uuid,
        url: String,
        reason: String,
    },
    NewWindowRequested {
        source_url: String,
        url: String,
        is_user_initiated: bool,
    },
    CloseRequested {
        tab_id: Uuid,
    },
    ZoomChanged {
        tab_id: Uuid,
        zoom: f64,
    },
    Shortcut(BrowserShortcut),
    WebMessage {
        tab_id: Uuid,
        message: String,
    },
    ProcessFailed {
        tab_id: Uuid,
        reason: String,
    },
}
#[cfg(windows)]
pub(super) use native::{clear_tooltip_cutout, owner_hwnd_raw, update_tooltip_cutout};

const MAX_BROWSER_HISTORY: usize = 16;
const MAX_BROWSER_BOOKMARKS: usize = 64;
const ZOOM_STEPS: &[f64] = &[
    0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0,
];
const WEBVIEW2_DOWNLOAD_URL: &str =
    "https://developer.microsoft.com/microsoft-edge/webview2/#download-section";
const WEB_ERROR_OPERATION_CANCELED: i32 = 14;

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkspaceLocalService {
    label: String,
    url: String,
    port: u16,
    terminal_title: String,
}

fn format_workspace_service_label(
    is_script: bool,
    terminal_title: &str,
    process_name: &str,
    port: u16,
) -> String {
    let title = terminal_title.trim();
    if is_script && !title.is_empty() {
        return format!("{title} · {port}");
    }
    let process = process_name.trim();
    if !process.is_empty() {
        return format!("{process} · {port}");
    }
    format!("localhost · {port}")
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum BrowserScopeKey {
    Global,
    Workspace(PathBuf),
}

pub(super) fn browser_scope_for(work_dir: Option<&Path>) -> BrowserScopeKey {
    match work_dir {
        Some(dir) => BrowserScopeKey::Workspace(dir.to_path_buf()),
        None => BrowserScopeKey::Global,
    }
}

pub(super) fn is_html_preview_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("html")
                || ext.eq_ignore_ascii_case("htm")
                || ext.eq_ignore_ascii_case("xhtml")
        })
}

pub(super) fn file_path_to_url(path: &Path) -> Option<String> {
    let simplified = dunce::simplified(path);
    Url::from_file_path(simplified).ok().map(String::from)
}

pub(super) fn open_url_in_global_browser(url: String, window: &mut Window, cx: &mut App) {
    let weak = cx
        .try_global::<notices::ActiveNoticeWorkspace>()
        .and_then(|holder| holder.0.clone());
    if let Some(weak) = weak {
        let _ = weak.update(cx, |workspace, cx| {
            workspace.open_browser_url(url, true, window, cx);
        });
    }
}

pub(super) fn open_file_in_global_browser(path: &Path, window: &mut Window, cx: &mut App) {
    if !is_html_preview_file(path) {
        notices::push_global_notice(
            notices::NoticeLevel::Warning,
            t(
                "Built-in browser only allows previewing local HTML files (.html/.htm/.xhtml)",
                "内置浏览器仅允许预览本地 HTML 文件（.html/.htm/.xhtml）",
            ),
            cx,
        );
        return;
    }
    let Some(url) = file_path_to_url(path) else {
        notices::push_global_notice(
            notices::NoticeLevel::Error,
            tf!(
                "Failed to convert local file path: {}",
                "无法转换本地文件路径：{}",
                dunce::simplified(path).display()
            ),
            cx,
        );
        return;
    };
    open_url_in_global_browser(url, window, cx);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UrlZone {
    Blank,
    PublicWeb,
    Loopback,
    PrivateNetwork,
    LocalFile,
    Disallowed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NavigationOrigin {
    UserExplicit,
    PageNavigation {
        is_redirected: bool,
        is_user_initiated: bool,
    },
    NewWindow {
        is_user_initiated: bool,
    },
}

pub(super) fn canonical_url_key(raw: &str) -> String {
    let trimmed = raw.trim();
    Url::parse(trimmed)
        .map(String::from)
        .unwrap_or_else(|_| trimmed.to_owned())
}

pub(super) fn classify_url(raw: &str) -> UrlZone {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return UrlZone::Blank;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return UrlZone::Disallowed;
    };
    match parsed.scheme() {
        "http" | "https" => match parsed.host() {
            Some(url::Host::Ipv4(ip)) => classify_ipv4(ip),
            Some(url::Host::Ipv6(ip)) => classify_ipv6(ip),
            Some(url::Host::Domain(domain)) => classify_domain(domain),
            None => UrlZone::Disallowed,
        },
        "file" => {
            if parsed
                .host_str()
                .is_some_and(|host| !host.is_empty() && !host.eq_ignore_ascii_case("localhost"))
            {
                return UrlZone::Disallowed;
            }
            if parsed.to_file_path().is_ok() {
                UrlZone::LocalFile
            } else {
                UrlZone::Disallowed
            }
        }
        _ => UrlZone::Disallowed,
    }
}

fn classify_ipv4(ip: std::net::Ipv4Addr) -> UrlZone {
    if ip.is_loopback() || ip.is_unspecified() {
        return UrlZone::Loopback;
    }
    let [a, b, _, _] = ip.octets();
    let is_cgnat = a == 100 && (b & 0b1100_0000) == 64;
    if ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || is_cgnat
        || a == 0
    {
        UrlZone::PrivateNetwork
    } else {
        UrlZone::PublicWeb
    }
}

fn classify_ipv6(ip: std::net::Ipv6Addr) -> UrlZone {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return classify_ipv4(v4);
    }
    if ip.is_loopback() || ip.is_unspecified() {
        return UrlZone::Loopback;
    }
    let segments = ip.segments();
    let seg0 = segments[0];
    let is_ula = (seg0 & 0xfe00) == 0xfc00;
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    let is_multicast = (seg0 & 0xff00) == 0xff00;
    let is_documentation = seg0 == 0x2001 && segments[1] == 0x0db8;
    if is_ula || is_link_local || is_multicast || is_documentation {
        UrlZone::PrivateNetwork
    } else {
        UrlZone::PublicWeb
    }
}

fn classify_domain(domain: &str) -> UrlZone {
    let lower = domain.trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty() {
        return UrlZone::Disallowed;
    }
    if lower == "localhost" || lower.ends_with(".localhost") {
        return UrlZone::Loopback;
    }
    if !lower.contains('.')
        || [
            ".local",
            ".lan",
            ".internal",
            ".intranet",
            ".home",
            ".home.arpa",
            ".corp",
            ".localdomain",
            ".arpa",
        ]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        UrlZone::PrivateNetwork
    } else {
        UrlZone::PublicWeb
    }
}

pub(super) fn validate_navigation(
    source_url: Option<&str>,
    target_url: &str,
    origin: NavigationOrigin,
) -> std::result::Result<(), String> {
    let target_zone = classify_url(target_url);
    if target_zone == UrlZone::Disallowed {
        let lower = target_url.trim().to_ascii_lowercase();
        if lower.starts_with("file:") {
            return Err(t(
                "Blocked unsafe local or network share file path (only local HTML files are allowed)",
                "已拦截不安全的本地或网络共享文件路径（仅允许本机 HTML 文件）",
            )
            .into());
        }
        return Err(t(
            "Blocked unsupported or unsafe URL protocol (only http/https and local HTML preview are allowed)",
            "已拦截不支持或不安全的网址协议（仅允许 http/https 及本机 HTML 预览）",
        )
        .into());
    }
    if target_zone == UrlZone::LocalFile {
        let valid_html = Url::parse(target_url.trim())
            .ok()
            .and_then(|url| url.to_file_path().ok())
            .is_some_and(|path| is_html_preview_file(&path));
        if !valid_html {
            return Err(t(
                "Built-in browser only allows previewing local HTML files (.html/.htm/.xhtml)",
                "内置浏览器仅允许预览本地 HTML 文件（.html/.htm/.xhtml）",
            )
            .into());
        }
    }

    match origin {
        NavigationOrigin::UserExplicit => Ok(()),
        NavigationOrigin::PageNavigation {
            is_redirected,
            is_user_initiated,
        } => {
            let source_zone = source_url.map(classify_url).unwrap_or(UrlZone::Blank);
            match target_zone {
                UrlZone::Blank | UrlZone::PublicWeb => Ok(()),
                UrlZone::LocalFile => {
                    if source_zone == UrlZone::LocalFile && !is_redirected && is_user_initiated {
                        Ok(())
                    } else {
                        Err(t(
                            "Blocked automatic or cross-zone page access to a local file (file://); open it manually to preview",
                            "已拦截网页自动或跨区域访问本地文件（file://），如需预览请手动打开",
                        )
                        .into())
                    }
                }
                UrlZone::Loopback => {
                    if source_zone == UrlZone::Loopback {
                        Ok(())
                    } else {
                        Err(t(
                            "Blocked cross-zone navigation to a local service (localhost/loopback); open it manually in the address bar",
                            "已拦截跨区域导航至本机服务（localhost/回环地址），如需访问请在地址栏手动打开",
                        )
                        .into())
                    }
                }
                UrlZone::PrivateNetwork => {
                    if source_zone == UrlZone::PrivateNetwork {
                        Ok(())
                    } else {
                        Err(t(
                            "Blocked cross-zone navigation to a private or intranet address; open it manually in the address bar",
                            "已拦截跨区域导航至私网或内网地址，如需访问请在地址栏手动打开",
                        )
                        .into())
                    }
                }
                UrlZone::Disallowed => unreachable!(),
            }
        }
        NavigationOrigin::NewWindow { is_user_initiated } => {
            if !is_user_initiated {
                return Err(t(
                    "Blocked automatic pop-up window request from page",
                    "已拦截网页自动弹出的新窗口请求",
                )
                .into());
            }
            let source_zone = source_url.map(classify_url).unwrap_or(UrlZone::Blank);
            match target_zone {
                UrlZone::Blank => {
                    Err(t("Blocked blank new window request", "已拦截空白新窗口请求").into())
                }
                UrlZone::PublicWeb => Ok(()),
                UrlZone::LocalFile => {
                    if source_zone == UrlZone::LocalFile {
                        Ok(())
                    } else {
                        Err(t(
                            "Blocked cross-zone new window opening a local file (file://)",
                            "已拦截跨区域新窗口打开本地文件（file://）",
                        )
                        .into())
                    }
                }
                UrlZone::Loopback => {
                    if source_zone == UrlZone::Loopback {
                        Ok(())
                    } else {
                        Err(t(
                            "Blocked cross-zone new window accessing a local service (localhost/loopback)",
                            "已拦截跨区域新窗口访问本机服务（localhost/回环地址）",
                        )
                        .into())
                    }
                }
                UrlZone::PrivateNetwork => {
                    if source_zone == UrlZone::PrivateNetwork {
                        Ok(())
                    } else {
                        Err(t(
                            "Blocked cross-zone new window accessing a private or intranet address",
                            "已拦截跨区域新窗口访问私网或内网地址",
                        )
                        .into())
                    }
                }
                UrlZone::Disallowed => unreachable!(),
            }
        }
    }
}

pub(super) fn normalize_address_input(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return None;
    }

    if let Ok(parsed) = Url::parse(trimmed)
        && matches!(
            parsed.scheme(),
            "http"
                | "https"
                | "file"
                | "about"
                | "javascript"
                | "data"
                | "blob"
                | "vbscript"
                | "edge"
                | "chrome"
                | "view-source"
                | "ftp"
                | "ms-msdt"
        )
    {
        return Some(parsed.to_string());
    }

    // Local absolute path, including quoted paths from the file manager.
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    let path_candidate = Path::new(unquoted);
    if (looks_like_windows_path(unquoted) || cfg!(unix) && path_candidate.is_absolute())
        && let Ok(url) = Url::from_file_path(dunce::simplified(path_candidate))
    {
        return Some(url.to_string());
    }

    // Shorthand local port like ":5173" or ":3000/docs"
    if let Some(rest) = trimmed.strip_prefix(':') {
        let port_end = rest
            .find(|ch: char| !ch.is_ascii_digit())
            .unwrap_or(rest.len());
        if port_end > 0
            && rest[..port_end].parse::<u16>().is_ok()
            && let Ok(url) = Url::parse(&format!("http://localhost{trimmed}"))
        {
            return Some(url.to_string());
        }
    }

    if !trimmed.chars().any(char::is_whitespace) {
        let lower = trimmed.to_ascii_lowercase();
        let is_local = lower == "localhost"
            || lower.starts_with("localhost:")
            || lower.starts_with("localhost/")
            || lower.starts_with("127.0.0.1")
            || lower.starts_with("0.0.0.0")
            || lower.starts_with("[::1]")
            || is_private_ipv4_prefix(&lower);
        if is_local && let Ok(url) = Url::parse(&format!("http://{trimmed}")) {
            return Some(url.to_string());
        }

        if looks_like_host_or_domain(trimmed)
            && let Ok(url) = Url::parse(&format!("https://{trimmed}"))
        {
            return Some(url.to_string());
        }
    }

    let query = utf8_percent_encode(trimmed, NON_ALPHANUMERIC).to_string();
    Some(format!("https://www.bing.com/search?q={query}"))
}

fn looks_like_windows_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || text.starts_with(r"\\")
}

fn is_private_ipv4_prefix(lower: &str) -> bool {
    let host = lower
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(lower)
        .split(':')
        .next()
        .unwrap_or(lower);
    let Ok(ip) = host.parse::<std::net::Ipv4Addr>() else {
        return false;
    };
    ip.is_private() || ip.is_loopback() || ip.is_link_local()
}

fn looks_like_host_or_domain(text: &str) -> bool {
    let authority = text.split(['/', '?', '#']).next().unwrap_or(text);
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
        _ => (authority, None),
    };
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    if port.is_some()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
    {
        return true;
    }
    let Some((_, tld)) = host.rsplit_once('.') else {
        return false;
    };
    (tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()))
        || host.parse::<std::net::Ipv4Addr>().is_ok()
}

pub(super) fn tab_display_title(title: &str, url: &str) -> String {
    let title = title.trim();
    if !title.is_empty() && title != "about:blank" {
        return title.to_owned();
    }
    let url = url.trim();
    if url.is_empty() || url.eq_ignore_ascii_case("about:blank") {
        return t("New Tab", "新标签页").to_owned();
    }
    if let Ok(parsed) = Url::parse(url) {
        if parsed.scheme() == "file" {
            if let Ok(path) = parsed.to_file_path()
                && let Some(name) = path.file_name().and_then(|n| n.to_str())
                && !name.is_empty()
            {
                return name.to_owned();
            }
        } else if let Some(host) = parsed.host_str() {
            return match parsed.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            };
        }
    }
    url.to_owned()
}

fn is_secure_url(url: &str) -> bool {
    url.starts_with("https://")
}

fn is_file_url(url: &str) -> bool {
    url.starts_with("file://")
}

fn is_local_url(url: &str) -> bool {
    matches!(
        classify_url(url),
        UrlZone::Loopback | UrlZone::PrivateNetwork
    )
}

pub(super) fn step_zoom(current: f64, delta: isize) -> f64 {
    if delta == 0 {
        return 1.0;
    }
    if delta > 0 {
        ZOOM_STEPS
            .iter()
            .copied()
            .find(|&step| step > current + 0.01)
            .unwrap_or(*ZOOM_STEPS.last().unwrap())
    } else {
        ZOOM_STEPS
            .iter()
            .rev()
            .copied()
            .find(|&step| step < current - 0.01)
            .unwrap_or(ZOOM_STEPS[0])
    }
}

fn format_zoom_percent(zoom: f64) -> String {
    format!("{}%", (zoom * 100.0).round() as i32)
}

fn browser_theme_rgba(cx: &App) -> (bool, (u8, u8, u8, u8)) {
    let dark = cx.theme().is_dark();
    let rgba = cx.theme().background.to_rgb();
    (
        dark,
        (
            (rgba.r * 255.0).round().clamp(0.0, 255.0) as u8,
            (rgba.g * 255.0).round().clamp(0.0, 255.0) as u8,
            (rgba.b * 255.0).round().clamp(0.0, 255.0) as u8,
            255,
        ),
    )
}

#[cfg(windows)]
enum EnvState {
    Uninitialized,
    Initializing,
    Ready(ICoreWebView2Environment),
    Failed(String),
}

enum NativeTabSlot {
    Idle,
    Creating,
    Ready(Rc<NativeWebView>),
    Failed(String),
}

pub(super) struct BrowserTab {
    pub(super) id: Uuid,
    pub(super) url: String,
    pub(super) title: String,
    pub(super) loading: bool,
    pub(super) can_go_back: bool,
    pub(super) can_go_forward: bool,
    pub(super) zoom: f64,
    pub(super) error: Option<String>,
    native: NativeTabSlot,
}

impl BrowserTab {
    fn new(url: String) -> Self {
        Self {
            id: Uuid::new_v4(),
            url,
            title: String::new(),
            loading: false,
            can_go_back: false,
            can_go_forward: false,
            zoom: 1.0,
            error: None,
            native: NativeTabSlot::Idle,
        }
    }

    fn from_saved(saved: SavedBrowserTab) -> Self {
        Self {
            id: Uuid::new_v4(),
            url: saved.url,
            title: saved.title,
            loading: false,
            can_go_back: false,
            can_go_forward: false,
            zoom: if saved.zoom.is_finite() {
                saved.zoom.clamp(0.25, 3.0)
            } else {
                1.0
            },
            error: None,
            native: NativeTabSlot::Idle,
        }
    }

    fn to_saved(&self) -> SavedBrowserTab {
        SavedBrowserTab {
            url: self.url.clone(),
            title: self.title.clone(),
            zoom: self.zoom,
        }
    }

    fn display_title(&self) -> String {
        tab_display_title(&self.title, &self.url)
    }

    fn ready_native(&self) -> Option<&Rc<NativeWebView>> {
        match &self.native {
            NativeTabSlot::Ready(wv) => Some(wv),
            _ => None,
        }
    }

    fn close_native(&mut self) {
        if let NativeTabSlot::Ready(wv) = std::mem::replace(&mut self.native, NativeTabSlot::Idle) {
            wv.close();
        }
    }
}

#[derive(Default)]
pub(super) struct BrowserGroup {
    pub(super) tabs: Vec<BrowserTab>,
    pub(super) active: usize,
}

impl BrowserGroup {
    fn from_saved(saved: SavedBrowserGroup) -> Self {
        let tabs: Vec<BrowserTab> = saved.tabs.into_iter().map(BrowserTab::from_saved).collect();
        let active = saved.active.min(tabs.len().saturating_sub(1));
        Self { tabs, active }
    }

    fn to_saved(&self) -> SavedBrowserGroup {
        let tabs: Vec<SavedBrowserTab> = self.tabs.iter().map(BrowserTab::to_saved).collect();
        if tabs.is_empty() || (tabs.len() == 1 && tabs[0].url.is_empty()) {
            return SavedBrowserGroup::default();
        }
        SavedBrowserGroup {
            active: self.active.min(tabs.len().saturating_sub(1)),
            tabs,
        }
    }

    fn ensure_tab(&mut self) -> &mut BrowserTab {
        if self.tabs.is_empty() {
            self.tabs.push(BrowserTab::new(String::new()));
            self.active = 0;
        }
        let idx = self.active.min(self.tabs.len() - 1);
        self.active = idx;
        &mut self.tabs[idx]
    }

    pub(super) fn active_tab(&self) -> Option<&BrowserTab> {
        self.tabs.get(self.active).or_else(|| self.tabs.first())
    }

    fn active_tab_mut(&mut self) -> Option<&mut BrowserTab> {
        if self.tabs.is_empty() {
            return None;
        }
        let idx = self.active.min(self.tabs.len() - 1);
        self.active = idx;
        self.tabs.get_mut(idx)
    }

    fn add_tab(&mut self, url: String) -> Uuid {
        let tab = BrowserTab::new(url);
        let id = tab.id;
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        id
    }

    fn select(&mut self, id: Uuid) -> bool {
        if let Some(idx) = self.tabs.iter().position(|tab| tab.id == id) {
            self.active = idx;
            true
        } else {
            false
        }
    }

    fn select_step(&mut self, delta: isize) -> bool {
        if self.tabs.len() <= 1 {
            return false;
        }
        let len = self.tabs.len() as isize;
        self.active = (self.active as isize + delta).rem_euclid(len) as usize;
        true
    }

    fn close_tabs(&mut self, ids: &[Uuid], keep_active: Option<Uuid>) -> Vec<Uuid> {
        if ids.is_empty() {
            return Vec::new();
        }
        let prev_active = self.active_tab().map(|tab| tab.id);
        let mut removed = Vec::new();
        let mut remaining = Vec::with_capacity(self.tabs.len());
        for mut tab in self.tabs.drain(..) {
            if ids.contains(&tab.id) {
                tab.close_native();
                removed.push(tab.id);
            } else {
                remaining.push(tab);
            }
        }
        self.tabs = remaining;
        if removed.is_empty() {
            return removed;
        }
        if let Some(target) = keep_active.or(prev_active)
            && let Some(idx) = self.tabs.iter().position(|tab| tab.id == target)
        {
            self.active = idx;
        } else {
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
        removed
    }

    fn reorder_slot(&mut self, from: usize, to: usize) -> bool {
        if !crate::store::move_vec_item(&mut self.tabs, from, to) {
            return false;
        }
        self.active = crate::store::remap_reordered_index(Some(self.active), from, to).unwrap_or(0);
        true
    }

    fn close_all_native(&mut self) {
        for tab in &mut self.tabs {
            tab.close_native();
        }
    }
}

#[derive(Default, PartialEq, Eq)]
struct BrowserTabReveal {
    scope: Option<BrowserScopeKey>,
    active_id: Option<Uuid>,
    active_index: usize,
    tab_count: usize,
    viewport_px: i32,
    epoch: u64,
}

pub(super) struct BrowserPane {
    pub(super) focus: FocusHandle,
    pub(super) address_input: Entity<InputState>,
    synced_address: (Option<Uuid>, String),
    groups: HashMap<BrowserScopeKey, BrowserGroup>,
    bookmarks: Vec<SavedBrowserBookmark>,
    history: Vec<SavedBrowserBookmark>,
    show_bookmarks_bar: bool,
    tab_scroll: ScrollHandle,
    bookmarks_scroll: ScrollHandle,
    tab_reveal: BrowserTabReveal,
    tab_reveal_epoch: u64,
    profile_dir: PathBuf,
    #[cfg(windows)]
    env_state: EnvState,
    event_tx: async_channel::Sender<NativeBrowserEvent>,
    event_rx: Option<async_channel::Receiver<NativeBrowserEvent>>,
    _event_watcher: Option<Task<()>>,
    _env_task: Option<Task<()>>,
    service_watcher: Option<Task<()>>,
    last_detected_services: Vec<WorkspaceLocalService>,
    creating_tasks: HashMap<Uuid, Task<()>>,
    pub(super) editor_menu_open: bool,
    pub(super) open_overlays: HashSet<&'static str>,
    pub(super) annotating_tab: Option<Uuid>,
    pub(super) annotation_capture_task: Option<Task<()>>,
}

impl BrowserPane {
    pub(super) fn new(
        profile_dir: PathBuf,
        saved: &SavedBrowserState,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let focus = cx.focus_handle();
        let address_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "Enter URL, localhost:port, or search…",
                "输入网址、localhost:端口 或搜索内容…",
            ))
        });
        cx.subscribe_in(
            &address_input,
            window,
            |s, input, event: &InputEvent, w, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let raw = input.read(cx).value().to_string();
                    s.navigate_active_browser_tab(&raw, w, cx);
                }
            },
        )
        .detach();

        let mut groups = HashMap::new();
        if !saved.global.tabs.is_empty() {
            groups.insert(
                BrowserScopeKey::Global,
                BrowserGroup::from_saved(saved.global.clone()),
            );
        }
        for (dir, group) in &saved.workspaces {
            if !group.tabs.is_empty() {
                groups.insert(
                    BrowserScopeKey::Workspace(dir.clone()),
                    BrowserGroup::from_saved(group.clone()),
                );
            }
        }

        let (event_tx, event_rx) = async_channel::unbounded();

        Self {
            focus,
            address_input,
            synced_address: (None, String::new()),
            groups,
            bookmarks: saved.bookmarks.clone(),
            history: saved.history.clone(),
            show_bookmarks_bar: saved.show_bookmarks_bar,
            tab_scroll: ScrollHandle::new(),
            bookmarks_scroll: ScrollHandle::new(),
            tab_reveal: BrowserTabReveal::default(),
            tab_reveal_epoch: 0,
            profile_dir,
            #[cfg(windows)]
            env_state: EnvState::Uninitialized,
            event_tx,
            event_rx: Some(event_rx),
            _event_watcher: None,
            _env_task: None,
            service_watcher: None,
            last_detected_services: Vec::new(),
            creating_tasks: HashMap::new(),
            editor_menu_open: false,
            open_overlays: HashSet::new(),
            annotating_tab: None,
            annotation_capture_task: None,
        }
    }

    pub(super) fn bump_tab_reveal(&mut self) {
        self.tab_reveal_epoch = self.tab_reveal_epoch.wrapping_add(1);
    }

    pub(super) fn export_state(&self) -> SavedBrowserState {
        let global = self
            .groups
            .get(&BrowserScopeKey::Global)
            .map(BrowserGroup::to_saved)
            .unwrap_or_default();
        let mut workspaces = BTreeMap::new();
        for (key, group) in &self.groups {
            if let BrowserScopeKey::Workspace(dir) = key {
                let saved = group.to_saved();
                if !saved.is_empty() {
                    workspaces.insert(dir.clone(), saved);
                }
            }
        }
        SavedBrowserState {
            global,
            workspaces,
            bookmarks: self.bookmarks.clone(),
            history: self.history.clone(),
            show_bookmarks_bar: self.show_bookmarks_bar,
        }
    }

    pub(super) fn is_bookmarked(&self, url: &str) -> bool {
        !url.is_empty() && self.bookmarks.iter().any(|item| item.url == url)
    }

    fn toggle_bookmark(&mut self, title: String, url: String) -> bool {
        if url.trim().is_empty() {
            return false;
        }
        if let Some(pos) = self.bookmarks.iter().position(|item| item.url == url) {
            self.bookmarks.remove(pos);
            false
        } else {
            let label = tab_display_title(&title, &url);
            self.bookmarks
                .insert(0, SavedBrowserBookmark { title: label, url });
            if self.bookmarks.len() > MAX_BROWSER_BOOKMARKS {
                self.bookmarks.truncate(MAX_BROWSER_BOOKMARKS);
            }
            true
        }
    }

    fn remove_bookmark(&mut self, url: &str) -> bool {
        let before = self.bookmarks.len();
        self.bookmarks.retain(|item| item.url != url);
        self.bookmarks.len() != before
    }

    fn record_history(&mut self, title: &str, url: &str) {
        let url = url.trim();
        if url.is_empty() || url.eq_ignore_ascii_case("about:blank") {
            return;
        }
        let label = tab_display_title(title, url);
        self.history.retain(|item| item.url != url);
        self.history.insert(
            0,
            SavedBrowserBookmark {
                title: label,
                url: url.to_owned(),
            },
        );
        if self.history.len() > MAX_BROWSER_HISTORY {
            self.history.truncate(MAX_BROWSER_HISTORY);
        }
    }

    fn find_tab_mut(&mut self, tab_id: Uuid) -> Option<(&BrowserScopeKey, &mut BrowserTab)> {
        for (scope, group) in &mut self.groups {
            if let Some(tab) = group.tabs.iter_mut().find(|tab| tab.id == tab_id) {
                return Some((scope, tab));
            }
        }
        None
    }

    pub(super) fn hide_all_native(&self) {
        for group in self.groups.values() {
            for tab in &group.tabs {
                if let Some(wv) = tab.ready_native() {
                    wv.set_visible(false);
                }
            }
        }
    }

    #[cfg(windows)]
    pub(super) fn notify_parent_window_position_changed(&self) {
        for group in self.groups.values() {
            for tab in &group.tabs {
                if let Some(wv) = tab.ready_native() {
                    wv.notify_parent_position_changed();
                }
            }
        }
    }

    pub(super) fn sync_theme(&self, cx: &App) {
        let (dark, bg) = browser_theme_rgba(cx);
        for group in self.groups.values() {
            for tab in &group.tabs {
                if let Some(wv) = tab.ready_native() {
                    wv.set_theme(dark, bg);
                }
            }
        }
        if let Some(tab_id) = self.annotating_tab
            && let Some(wv) = self
                .groups
                .values()
                .flat_map(|g| g.tabs.iter())
                .find(|t| t.id == tab_id)
                .and_then(|t| t.ready_native())
        {
            capture::push_annotation_theme(wv, cx);
        }
    }

    pub(super) fn remove_workspaces(&mut self, dirs: &[PathBuf]) {
        for dir in dirs {
            if let Some(mut group) = self.groups.remove(&BrowserScopeKey::Workspace(dir.clone())) {
                for tab in &group.tabs {
                    self.creating_tasks.remove(&tab.id);
                }
                group.close_all_native();
            }
        }
    }

    pub(super) fn shutdown(&mut self) {
        self._env_task = None;
        self._event_watcher = None;
        self.annotating_tab = None;
        self.annotation_capture_task = None;
        self.creating_tasks.clear();
        for group in self.groups.values_mut() {
            group.close_all_native();
        }
    }
}

struct BrowserSurfaceElement {
    webview: Rc<NativeWebView>,
}

impl BrowserSurfaceElement {
    fn new(webview: Rc<NativeWebView>) -> Self {
        Self { webview }
    }
}

impl Element for BrowserSurfaceElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style {
            size: gpui::Size::full(),
            flex_shrink: 1.,
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        #[cfg(windows)]
        self.webview.begin_frame();
        let clip = window.content_mask().bounds;
        if self
            .webview
            .set_geometry(bounds, clip, window.scale_factor())
            .is_err()
        {
            self.webview.set_visible(false);
            return None;
        }
        let visible = bounds.intersect(&clip);
        if visible.is_empty() {
            return None;
        }
        Some(window.insert_hitbox(visible, HitboxBehavior::BlockMouse))
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        _: &mut App,
    ) {
        #[cfg(windows)]
        self.webview.end_frame();
        let active_bounds = hitbox.as_ref().map(|h| h.bounds).unwrap_or(bounds);
        let webview = self.webview.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, _, _, _| {
            if !active_bounds.contains(&event.position) {
                webview.focus_parent();
            }
        });
    }
}

impl Workspace {
    pub(super) fn browser_scope(&self) -> BrowserScopeKey {
        let is_scratch = self
            .view
            .library
            .project()
            .is_none_or(|project| project.scratch);
        if is_scratch || self.view.library.selected_group().is_some() {
            BrowserScopeKey::Global
        } else {
            browser_scope_for(self.view.work_dir.as_deref())
        }
    }

    fn workspace_terminal_services(&self) -> Vec<WorkspaceLocalService> {
        let BrowserScopeKey::Workspace(dir) = self.browser_scope() else {
            return Vec::new();
        };
        let canonical = dir.canonicalize().ok();
        let group = self
            .terminals
            .get(&dir)
            .or_else(|| canonical.as_ref().and_then(|c| self.terminals.get(c)))
            .or_else(|| {
                let target = canonical.as_deref().unwrap_or(dir.as_path());
                self.terminals.iter().find_map(|(key, group)| {
                    if key == target || key.canonicalize().ok().as_deref() == Some(target) {
                        Some(group)
                    } else {
                        None
                    }
                })
            });
        let Some(group) = group else {
            return Vec::new();
        };

        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for tab in &group.tabs {
            let update = tab.session.updates.borrow();
            if matches!(update.status, TerminalStatus::Exited(_)) {
                continue;
            }
            for service in &update.services {
                if !seen.insert((service.port, service.url.clone())) {
                    continue;
                }
                let label = format_workspace_service_label(
                    tab.script_id.is_some(),
                    &tab.title,
                    &service.process_name,
                    service.port,
                );
                items.push(WorkspaceLocalService {
                    label,
                    url: service.url.clone(),
                    port: service.port,
                    terminal_title: tab.title.clone(),
                });
            }
        }
        items.sort_by(|a, b| a.port.cmp(&b.port).then_with(|| a.url.cmp(&b.url)));
        items
    }

    fn sync_browser_service_watcher(&mut self, cx: &mut Context<Self>) {
        let browser_open = self.panels.open && self.active_side_tab() == Some(SideTab::Browser);
        if !browser_open {
            self.browser.service_watcher = None;
            return;
        }
        self.browser.last_detected_services = self.workspace_terminal_services();
        if self.browser.service_watcher.is_some() {
            return;
        }
        self.browser.service_watcher = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let keep = this.update(cx, |s, cx| {
                    if !s.panels.open || s.active_side_tab() != Some(SideTab::Browser) {
                        s.browser.service_watcher = None;
                        return false;
                    }
                    let next = s.workspace_terminal_services();
                    if next != s.browser.last_detected_services {
                        s.browser.last_detected_services = next;
                        cx.notify();
                    }
                    true
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        }));
    }

    pub(super) fn init_browser_watcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rx) = self.browser.event_rx.take() else {
            return;
        };
        self.browser._event_watcher = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this
                    .update_in(cx, |s, w, cx| {
                        s.handle_native_browser_event(event, w, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    pub(super) fn sync_browser_ui_state(&mut self, cx: &mut Context<Self>) {
        let exported = self.browser.export_state();
        if self.ui_state.browser != exported {
            self.ui_state.browser = exported;
            self.schedule_ui_state_save(cx);
        }
    }

    pub(super) fn ensure_browser_active_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = self.browser_scope();
        let tab = self.browser.groups.entry(scope).or_default().ensure_tab();
        let tab_id = tab.id;
        let url = tab.url.clone();
        self.sync_browser_address_bar(Some(tab_id), &url, false, window, cx);
        self.browser.bump_tab_reveal();
    }

    fn sync_browser_address_bar(
        &mut self,
        tab_id: Option<Uuid>,
        url: &str,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = self
            .browser
            .address_input
            .focus_handle(cx)
            .is_focused(window);
        let tab_changed = self.browser.synced_address.0 != tab_id;
        if !force && focused && !tab_changed {
            return;
        }
        if !force && !tab_changed && self.browser.synced_address.1 == url {
            return;
        }
        self.browser.synced_address = (tab_id, url.to_owned());
        let value = url.to_owned();
        self.browser
            .address_input
            .update(cx, |input, cx| input.set_value(value, window, cx));
    }

    pub(super) fn set_browser_overlay_open(
        &mut self,
        key: &'static str,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = if open {
            self.browser.open_overlays.insert(key)
        } else {
            self.browser.open_overlays.remove(key)
        };
        if changed {
            if open {
                self.reconcile_browser_visibility(false, window, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn browser_surface_allowed(&self, right_progress: f32) -> bool {
        !self.settings.open
            && self.panels.open
            && right_progress > 0.02
            && self.active_side_tab() == Some(SideTab::Browser)
            && !self.form.as_ref().is_some_and(Form::is_modal)
            && !self.diff_modal_open
            && self.image_preview.is_none()
            && self.context_menu.is_none()
            && self.sidebar_resize.is_none()
            && !self.browser.editor_menu_open
            && self.browser.open_overlays.is_empty()
    }

    pub(super) fn reconcile_browser_visibility(
        &mut self,
        allow_visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = self.browser_scope();
        let (active_id, active_url, needs_hydrate) = self
            .browser
            .groups
            .get(&scope)
            .and_then(BrowserGroup::active_tab)
            .map(|tab| {
                let needs = allow_visible
                    && !tab.url.is_empty()
                    && matches!(tab.native, NativeTabSlot::Idle);
                (Some(tab.id), tab.url.clone(), needs)
            })
            .unwrap_or((None, String::new(), false));

        let visible_target = if allow_visible && !active_url.is_empty() {
            active_id
        } else {
            None
        };

        for group in self.browser.groups.values() {
            for tab in &group.tabs {
                if Some(tab.id) != visible_target
                    && let Some(wv) = tab.ready_native()
                {
                    wv.set_visible(false);
                }
            }
        }

        if self.panels.open && self.active_side_tab() == Some(SideTab::Browser) {
            self.sync_browser_address_bar(active_id, &active_url, false, window, cx);
        }
        self.sync_browser_service_watcher(cx);

        if needs_hydrate {
            self.hydrate_active_browser_tab(window, cx);
        }
    }

    #[cfg(windows)]
    fn ensure_browser_environment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.browser.env_state, EnvState::Uninitialized) {
            return;
        }
        if let Err(err) = native::parent_hwnd_from_window(window) {
            self.browser.env_state = EnvState::Failed(format!("{err:#}"));
            return;
        }
        match native::create_environment_async(&self.browser.profile_dir) {
            Ok(rx) => {
                self.browser.env_state = EnvState::Initializing;
                self.browser._env_task = Some(cx.spawn_in(window, async move |this, cx| {
                    let result = rx.recv().await;
                    let _ = this.update_in(cx, |s, w, cx| {
                        s.browser._env_task = None;
                        match result {
                            Ok(Ok(env)) => {
                                s.browser.env_state = EnvState::Ready(env.into_inner());
                                s.hydrate_active_browser_tab(w, cx);
                            }
                            Ok(Err(err)) => {
                                s.browser.env_state = EnvState::Failed(err);
                            }
                            Err(_) => {
                                s.browser.env_state = EnvState::Failed(
                                    t(
                                        "WebView2 environment initialization was interrupted unexpectedly",
                                        "WebView2 环境初始化意外中断",
                                    )
                                    .into(),
                                );
                            }
                        }
                        cx.notify();
                    });
                }));
            }
            Err(err) => {
                self.browser.env_state = EnvState::Failed(format!("{err:#}"));
            }
        }
    }

    fn hydrate_active_browser_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = self.browser_scope();
        let Some((tab_id, url, zoom)) = self
            .browser
            .groups
            .get(&scope)
            .and_then(BrowserGroup::active_tab)
            .and_then(|tab| {
                (!tab.url.is_empty() && matches!(tab.native, NativeTabSlot::Idle))
                    .then(|| (tab.id, tab.url.clone(), tab.zoom))
            })
        else {
            return;
        };

        #[cfg(target_os = "macos")]
        {
            let (dark, bg) = browser_theme_rgba(cx);
            let result = NativeWebView::new(
                window,
                tab_id,
                self.browser.event_tx.clone(),
                &self.browser.profile_dir,
            )
            .and_then(|wv| {
                wv.set_theme(dark, bg);
                wv.set_zoom(zoom)?;
                wv.navigate(&url)?;
                Ok(wv)
            });
            if let Some((_, tab)) = self.browser.find_tab_mut(tab_id) {
                tab.native = match result {
                    Ok(wv) => NativeTabSlot::Ready(Rc::new(wv)),
                    Err(err) => NativeTabSlot::Failed(format!("{err:#}")),
                };
            }
            cx.notify();
        }
        #[cfg(windows)]
        match &self.browser.env_state {
            EnvState::Uninitialized => {
                self.ensure_browser_environment(window, cx);
            }
            EnvState::Initializing => {}
            EnvState::Failed(err) => {
                let err = err.clone();
                if let Some((_, tab)) = self.browser.find_tab_mut(tab_id) {
                    tab.native = NativeTabSlot::Failed(err);
                }
            }
            EnvState::Ready(env) => {
                let env = env.clone();
                let parent_hwnd = match native::parent_hwnd_from_window(window) {
                    Ok(hwnd) => hwnd,
                    Err(err) => {
                        if let Some((_, tab)) = self.browser.find_tab_mut(tab_id) {
                            tab.native = NativeTabSlot::Failed(format!("{err:#}"));
                        }
                        return;
                    }
                };
                let (dark, bg_rgba) = browser_theme_rgba(cx);
                let params = NativeCreateParams {
                    tab_id,
                    parent_hwnd,
                    dark,
                    bg_rgba,
                    initial_zoom: zoom,
                };
                let event_tx = self.browser.event_tx.clone();
                match native::create_webview_async(&env, params, event_tx) {
                    Ok(rx) => {
                        if let Some((_, tab)) = self.browser.find_tab_mut(tab_id) {
                            tab.native = NativeTabSlot::Creating;
                            tab.loading = true;
                            tab.error = None;
                        }
                        let task = cx.spawn_in(window, async move |this, cx| {
                            let result = rx.recv().await;
                            let _ = this.update_in(cx, |s, _w, cx| {
                                s.browser.creating_tasks.remove(&tab_id);
                                match result {
                                    Ok(Ok(wv)) => {
                                        let wv = Rc::new(wv.into_inner());
                                        if let Some((_, tab)) = s.browser.find_tab_mut(tab_id) {
                                            let nav_url = if tab.url.is_empty() {
                                                url
                                            } else {
                                                tab.url.clone()
                                            };
                                            tab.native = NativeTabSlot::Ready(wv.clone());
                                            if !nav_url.is_empty()
                                                && let Err(err) = wv.navigate(&nav_url)
                                            {
                                                tab.loading = false;
                                                tab.error = Some(format!("{err:#}"));
                                            }
                                        } else {
                                            wv.close();
                                        }
                                    }
                                    Ok(Err(err)) => {
                                        if let Some((_, tab)) = s.browser.find_tab_mut(tab_id) {
                                            tab.loading = false;
                                            tab.native = NativeTabSlot::Failed(err);
                                        }
                                    }
                                    Err(_) => {
                                        if let Some((_, tab)) = s.browser.find_tab_mut(tab_id) {
                                            tab.loading = false;
                                            tab.native = NativeTabSlot::Failed(
                                                t(
                                                    "Browser view creation was interrupted unexpectedly",
                                                    "创建浏览器视图意外中断",
                                                )
                                                .into(),
                                            );
                                        }
                                    }
                                }
                                cx.notify();
                            });
                        });
                        self.browser.creating_tasks.insert(tab_id, task);
                    }
                    Err(err) => {
                        if let Some((_, tab)) = self.browser.find_tab_mut(tab_id) {
                            tab.loading = false;
                            tab.native = NativeTabSlot::Failed(format!("{err:#}"));
                        }
                    }
                }
            }
        }
    }

    fn handle_native_browser_event(
        &mut self,
        event: NativeBrowserEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_scope = self.browser_scope();
        let active_tab_id = self
            .browser
            .groups
            .get(&active_scope)
            .and_then(BrowserGroup::active_tab)
            .map(|tab| tab.id);

        match event {
            NativeBrowserEvent::NavigationStarting { tab_id, url } => {
                if self.browser.annotating_tab == Some(tab_id) {
                    self.browser.annotating_tab = None;
                    self.browser.annotation_capture_task = None;
                }
                if let Some((_, tab)) = self.browser.find_tab_mut(tab_id) {
                    tab.loading = true;
                    tab.error = None;
                    if !url.is_empty() && url != "about:blank" {
                        tab.url = url.clone();
                    }
                }
                if active_tab_id == Some(tab_id) && !url.is_empty() && url != "about:blank" {
                    self.sync_browser_address_bar(Some(tab_id), &url, false, window, cx);
                }
            }
            NativeBrowserEvent::SourceChanged { tab_id, url } => {
                if let Some((_, tab)) = self.browser.find_tab_mut(tab_id)
                    && !url.is_empty()
                    && url != "about:blank"
                {
                    tab.url = url.clone();
                }
                if active_tab_id == Some(tab_id) && !url.is_empty() && url != "about:blank" {
                    self.sync_browser_address_bar(Some(tab_id), &url, false, window, cx);
                }
                self.sync_browser_ui_state(cx);
            }
            NativeBrowserEvent::HistoryChanged {
                tab_id,
                can_go_back,
                can_go_forward,
            } => {
                if let Some((_, tab)) = self.browser.find_tab_mut(tab_id) {
                    tab.can_go_back = can_go_back;
                    tab.can_go_forward = can_go_forward;
                }
            }
            NativeBrowserEvent::NavigationCompleted {
                tab_id,
                url,
                success,
                status,
                can_go_back,
                can_go_forward,
            } => {
                let mut history_entry = None;
                if let Some((_, tab)) = self.browser.find_tab_mut(tab_id) {
                    tab.loading = false;
                    tab.can_go_back = can_go_back;
                    tab.can_go_forward = can_go_forward;
                    if !url.is_empty() && url != "about:blank" {
                        tab.url = url.clone();
                    }
                    if success || status == WEB_ERROR_OPERATION_CANCELED {
                        tab.error = None;
                        if success {
                            history_entry = Some((tab.title.clone(), tab.url.clone()));
                        }
                    }
                }
                if let Some((title, url)) = history_entry {
                    self.browser.record_history(&title, &url);
                }
                if active_tab_id == Some(tab_id) && !url.is_empty() && url != "about:blank" {
                    self.sync_browser_address_bar(Some(tab_id), &url, false, window, cx);
                }
                self.sync_browser_ui_state(cx);
            }
            NativeBrowserEvent::TitleChanged { tab_id, title } => {
                let mut history_entry = None;
                if let Some((_, tab)) = self.browser.find_tab_mut(tab_id) {
                    tab.title = title;
                    if !tab.url.is_empty() {
                        history_entry = Some((tab.title.clone(), tab.url.clone()));
                    }
                }
                if let Some((title, url)) = history_entry {
                    self.browser.record_history(&title, &url);
                }
                self.sync_browser_ui_state(cx);
            }
            NativeBrowserEvent::NavigationBlocked {
                tab_id,
                url,
                reason,
            } => {
                if let Some((_, tab)) = self.browser.find_tab_mut(tab_id) {
                    tab.loading = false;
                }
                let detail = if url.trim().is_empty() {
                    reason
                } else {
                    tf!("{reason}: {url}", "{reason}：{url}")
                };
                self.push_notice(notices::NoticeLevel::Warning, detail, cx);
            }
            NativeBrowserEvent::NewWindowRequested {
                source_url,
                url,
                is_user_initiated,
            } => {
                let source = (!source_url.trim().is_empty()).then_some(source_url.as_str());
                if let Err(reason) = validate_navigation(
                    source,
                    &url,
                    NavigationOrigin::NewWindow { is_user_initiated },
                ) {
                    self.push_notice(
                        notices::NoticeLevel::Warning,
                        tf!("{reason}: {url}", "{reason}：{url}"),
                        cx,
                    );
                    cx.notify();
                    return;
                }
                self.open_browser_url(url, true, window, cx);
                return;
            }
            NativeBrowserEvent::CloseRequested { tab_id } => {
                self.close_browser_tab(tab_id, window, cx);
                return;
            }
            NativeBrowserEvent::ZoomChanged { tab_id, zoom } => {
                if let Some((_, tab)) = self.browser.find_tab_mut(tab_id)
                    && zoom.is_finite()
                {
                    tab.zoom = zoom.clamp(0.25, 3.0);
                }
                self.sync_browser_ui_state(cx);
            }
            NativeBrowserEvent::ProcessFailed { tab_id, reason } => {
                if let Some((_, tab)) = self.browser.find_tab_mut(tab_id) {
                    tab.loading = false;
                    tab.close_native();
                    tab.native = NativeTabSlot::Failed(tf!(
                        "Web renderer process exited unexpectedly ({reason})",
                        "网页渲染进程异常退出（{reason}）"
                    ));
                }
            }
            NativeBrowserEvent::Shortcut(shortcut) => {
                self.handle_browser_shortcut(shortcut, window, cx);
                return;
            }
            NativeBrowserEvent::WebMessage { tab_id, message } => {
                self.handle_browser_web_message(tab_id, message, window, cx);
                return;
            }
        }
        cx.notify();
    }

    fn handle_browser_shortcut(
        &mut self,
        shortcut: BrowserShortcut,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match shortcut {
            BrowserShortcut::NewTab => self.new_browser_tab(None, window, cx),
            BrowserShortcut::CloseTab => self.close_active_browser_tab(window, cx),
            BrowserShortcut::NextTab => self.step_browser_tab(1, window, cx),
            BrowserShortcut::PrevTab => self.step_browser_tab(-1, window, cx),
            BrowserShortcut::FocusAddress => self.focus_browser_address(window, cx),
            BrowserShortcut::Reload => self.reload_or_stop_browser(window, cx),
            BrowserShortcut::DevTools => self.open_browser_devtools(cx),
            BrowserShortcut::ZoomIn => self.adjust_browser_zoom(1, cx),
            BrowserShortcut::ZoomOut => self.adjust_browser_zoom(-1, cx),
            BrowserShortcut::ZoomReset => self.adjust_browser_zoom(0, cx),
            BrowserShortcut::ToggleLeftSidebar => self.click(Click::ToggleLeftSidebar, window, cx),
            BrowserShortcut::ToggleRightSidebarExpand => {
                if !self.settings.open
                    && !self.form.as_ref().is_some_and(Form::is_modal)
                    && !self.is_processing()
                {
                    self.click(Click::ToggleRightSidebarExpand, window, cx);
                }
            }
            BrowserShortcut::FocusSearch => {
                self.panels.expanded = false;
                self.left_sidebar_open = true;
                self.sidebar_search.focus_handle(cx).focus(window, cx);
                cx.notify();
            }
            BrowserShortcut::OpenNextPending => self.open_next_pending(window, cx),
            BrowserShortcut::OpenSettings => {
                if self.tx.is_some() {
                    self.open_settings_dialog(window, cx);
                }
            }
            BrowserShortcut::SwitchSideTab(index) => {
                let target = match index {
                    1 => Some(SideTab::Files),
                    2 => Some(SideTab::Review),
                    3 => Some(SideTab::Terminal),
                    4 => Some(SideTab::SideChat),
                    5 => Some(SideTab::Browser),
                    6 => Some(SideTab::SystemFlow),
                    _ => None,
                };
                if let Some(tab) = target
                    && tab.can_open(&self.view)
                {
                    if self.panels.open && self.active_side_tab() == Some(tab) {
                        self.click(Click::ToggleSidebar, window, cx);
                    } else {
                        self.click(Click::SideTab(tab), window, cx);
                    }
                }
            }
            BrowserShortcut::CaptureRegion => self.toggle_browser_annotation(window, cx),
        }
    }

    pub(super) fn open_browser_url(
        &mut self,
        url: String,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(normalized) = normalize_address_input(&url) else {
            self.click(Click::SideTab(SideTab::Browser), window, cx);
            return;
        };
        if let Err(reason) = validate_navigation(None, &normalized, NavigationOrigin::UserExplicit)
        {
            self.push_notice(
                notices::NoticeLevel::Warning,
                tf!("{reason}: {normalized}", "{reason}：{normalized}"),
                cx,
            );
            cx.notify();
            return;
        }
        let scope = self.browser_scope();
        let group = self.browser.groups.entry(scope).or_default();

        // Reuse the active blank tab even when `new_tab` is requested.
        let tab_id = if !new_tab || group.active_tab().is_some_and(|tab| tab.url.is_empty()) {
            let tab = group.ensure_tab();
            tab.url = normalized.clone();
            tab.title.clear();
            tab.error = None;
            if let Some(wv) = tab.ready_native().cloned() {
                tab.loading = true;
                if let Err(err) = wv.navigate(&normalized) {
                    tab.loading = false;
                    tab.error = Some(format!("{err:#}"));
                }
            }
            tab.id
        } else {
            group.add_tab(normalized.clone())
        };

        self.panels.select(SideTab::Browser);
        self.set_right_open(true, window, cx);
        self.browser.bump_tab_reveal();
        self.sync_browser_address_bar(Some(tab_id), &normalized, true, window, cx);
        self.hydrate_active_browser_tab(window, cx);
        self.sync_browser_ui_state(cx);
        cx.notify();
    }

    pub(super) fn navigate_active_browser_tab(
        &mut self,
        raw: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = self.browser_scope();
        self.cancel_browser_annotation(window, cx);
        let Some(normalized) = normalize_address_input(raw) else {
            let group = self.browser.groups.entry(scope).or_default();
            let tab = group.ensure_tab();
            let tab_id = tab.id;
            tab.url.clear();
            tab.title.clear();
            tab.loading = false;
            tab.error = None;
            tab.can_go_back = false;
            tab.can_go_forward = false;
            tab.close_native();
            self.browser.creating_tasks.remove(&tab_id);
            self.sync_browser_address_bar(Some(tab_id), "", true, window, cx);
            self.sync_browser_ui_state(cx);
            cx.notify();
            return;
        };
        if let Err(reason) = validate_navigation(None, &normalized, NavigationOrigin::UserExplicit)
        {
            self.push_notice(
                notices::NoticeLevel::Warning,
                tf!("{reason}: {normalized}", "{reason}：{normalized}"),
                cx,
            );
            cx.notify();
            return;
        }

        let group = self.browser.groups.entry(scope).or_default();
        let tab = group.ensure_tab();
        let tab_id = tab.id;
        tab.url = normalized.clone();
        tab.error = None;
        if let NativeTabSlot::Failed(_) = tab.native {
            tab.native = NativeTabSlot::Idle;
        }
        if let Some(wv) = tab.ready_native().cloned() {
            tab.loading = true;
            if let Err(err) = wv.navigate(&normalized) {
                tab.loading = false;
                tab.error = Some(format!("{err:#}"));
            }
        }
        self.sync_browser_address_bar(Some(tab_id), &normalized, true, window, cx);
        self.browser.focus.focus(window, cx);
        self.hydrate_active_browser_tab(window, cx);
        self.sync_browser_ui_state(cx);
        cx.notify();
    }

    pub(super) fn new_browser_tab(
        &mut self,
        url: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial = url
            .as_deref()
            .and_then(normalize_address_input)
            .unwrap_or_default();
        if !initial.is_empty()
            && let Err(reason) = validate_navigation(None, &initial, NavigationOrigin::UserExplicit)
        {
            self.push_notice(
                notices::NoticeLevel::Warning,
                tf!("{reason}: {initial}", "{reason}：{initial}"),
                cx,
            );
            cx.notify();
            return;
        }
        self.cancel_browser_annotation(window, cx);
        let scope = self.browser_scope();
        let tab_id = self
            .browser
            .groups
            .entry(scope)
            .or_default()
            .add_tab(initial.clone());
        self.browser.bump_tab_reveal();
        self.sync_browser_address_bar(Some(tab_id), &initial, true, window, cx);
        if initial.is_empty() {
            self.browser
                .address_input
                .focus_handle(cx)
                .focus(window, cx);
        } else {
            self.hydrate_active_browser_tab(window, cx);
        }
        self.sync_browser_ui_state(cx);
        cx.notify();
    }

    fn select_browser_tab(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_browser_annotation(window, cx);
        let scope = self.browser_scope();
        let Some(group) = self.browser.groups.get_mut(&scope) else {
            return;
        };
        if !group.select(id) {
            return;
        }
        let (tab_id, url) = group
            .active_tab()
            .map(|tab| (Some(tab.id), tab.url.clone()))
            .unwrap_or((None, String::new()));
        self.browser.bump_tab_reveal();
        self.sync_browser_address_bar(tab_id, &url, true, window, cx);
        self.hydrate_active_browser_tab(window, cx);
        self.sync_browser_ui_state(cx);
        cx.notify();
    }

    fn step_browser_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_browser_annotation(window, cx);
        let scope = self.browser_scope();
        let Some(group) = self.browser.groups.get_mut(&scope) else {
            return;
        };
        if !group.select_step(delta) {
            return;
        }
        let (tab_id, url) = group
            .active_tab()
            .map(|tab| (Some(tab.id), tab.url.clone()))
            .unwrap_or((None, String::new()));
        self.browser.bump_tab_reveal();
        self.sync_browser_address_bar(tab_id, &url, true, window, cx);
        self.hydrate_active_browser_tab(window, cx);
        self.sync_browser_ui_state(cx);
        cx.notify();
    }

    pub(super) fn close_active_browser_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = self.browser_scope();
        let active_id = self
            .browser
            .groups
            .get(&scope)
            .and_then(BrowserGroup::active_tab)
            .map(|tab| tab.id);
        if let Some(id) = active_id {
            self.close_browser_tab(id, window, cx);
        }
    }

    fn close_browser_tab(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.close_browser_tabs(vec![id], None, window, cx);
    }

    fn close_browser_tabs(
        &mut self,
        ids: Vec<Uuid>,
        keep_active: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = self.browser_scope();
        let removed = if let Some(group) = self.browser.groups.get_mut(&scope) {
            group.close_tabs(&ids, keep_active)
        } else {
            return;
        };
        if removed.is_empty() {
            return;
        }
        for id in removed {
            self.browser.creating_tasks.remove(&id);
            if self.browser.annotating_tab == Some(id) {
                self.browser.annotating_tab = None;
                self.browser.annotation_capture_task = None;
            }
        }
        let (tab_id, url) = {
            let group = self.browser.groups.entry(scope).or_default();
            let tab = group.ensure_tab();
            (Some(tab.id), tab.url.clone())
        };
        self.browser.bump_tab_reveal();
        self.sync_browser_address_bar(tab_id, &url, true, window, cx);
        self.hydrate_active_browser_tab(window, cx);
        self.sync_browser_ui_state(cx);
        cx.notify();
    }

    fn duplicate_browser_tab(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let scope = self.browser_scope();
        let url = self
            .browser
            .groups
            .get(&scope)
            .and_then(|group| group.tabs.iter().find(|tab| tab.id == id))
            .map(|tab| tab.url.clone());
        if let Some(url) = url {
            self.new_browser_tab((!url.is_empty()).then_some(url), window, cx);
        }
    }

    fn reorder_browser_tab(
        &mut self,
        scope: BrowserScopeKey,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(group) = self.browser.groups.get_mut(&scope)
            && group.reorder_slot(from, to)
        {
            self.browser.bump_tab_reveal();
            self.sync_browser_ui_state(cx);
            cx.notify();
        }
    }

    pub(super) fn focus_browser_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self
            .browser
            .groups
            .get(&self.browser_scope())
            .and_then(BrowserGroup::active_tab)
            && let Some(wv) = tab.ready_native()
        {
            wv.focus_parent();
        }
        self.browser
            .address_input
            .focus_handle(cx)
            .focus(window, cx);
        cx.notify();
    }

    pub(super) fn browser_go_back(&mut self, cx: &mut Context<Self>) {
        let scope = self.browser_scope();
        if let Some(tab) = self
            .browser
            .groups
            .get(&scope)
            .and_then(BrowserGroup::active_tab)
            && let Some(wv) = tab.ready_native()
            && let Err(err) = wv.go_back()
        {
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!("Failed to go back: {err:#}", "后退失败：{err:#}"),
                cx,
            );
        }
    }

    pub(super) fn browser_go_forward(&mut self, cx: &mut Context<Self>) {
        let scope = self.browser_scope();
        if let Some(tab) = self
            .browser
            .groups
            .get(&scope)
            .and_then(BrowserGroup::active_tab)
            && let Some(wv) = tab.ready_native()
            && let Err(err) = wv.go_forward()
        {
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!("Failed to go forward: {err:#}", "前进失败：{err:#}"),
                cx,
            );
        }
    }

    pub(super) fn reload_or_stop_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = self.browser_scope();
        let Some(tab) = self
            .browser
            .groups
            .get_mut(&scope)
            .and_then(BrowserGroup::active_tab_mut)
        else {
            return;
        };
        if tab.url.is_empty() {
            return;
        }
        match &tab.native {
            NativeTabSlot::Ready(wv) => {
                if tab.loading {
                    let _ = wv.stop();
                    tab.loading = false;
                } else {
                    tab.loading = true;
                    tab.error = None;
                    if let Err(err) = wv.reload() {
                        tab.loading = false;
                        tab.error = Some(format!("{err:#}"));
                    }
                }
            }
            NativeTabSlot::Failed(_) | NativeTabSlot::Idle => {
                tab.native = NativeTabSlot::Idle;
                #[cfg(windows)]
                if matches!(self.browser.env_state, EnvState::Failed(_)) {
                    self.browser.env_state = EnvState::Uninitialized;
                }
                self.hydrate_active_browser_tab(window, cx);
            }
            NativeTabSlot::Creating => {}
        }
        cx.notify();
    }

    pub(super) fn open_browser_devtools(&mut self, cx: &mut Context<Self>) {
        if !native::devtools_enabled() {
            self.push_notice(
                notices::NoticeLevel::Info,
                t(
                    "Built-in browser DevTools are disabled in release builds",
                    "发布版已关闭内置浏览器开发者工具",
                ),
                cx,
            );
            return;
        }
        #[cfg(windows)]
        if let Some(tab) = self
            .browser
            .groups
            .get(&self.browser_scope())
            .and_then(BrowserGroup::active_tab)
            && let Some(wv) = tab.ready_native()
        {
            wv.open_devtools();
        } else {
            self.push_notice(
                notices::NoticeLevel::Info,
                t(
                    "Open a webpage in a tab before launching DevTools",
                    "请先在标签页中打开网页后再启动开发者工具",
                ),
                cx,
            );
        }
    }

    pub(super) fn adjust_browser_zoom(&mut self, delta: isize, cx: &mut Context<Self>) {
        let scope = self.browser_scope();
        let Some(tab) = self
            .browser
            .groups
            .get_mut(&scope)
            .and_then(BrowserGroup::active_tab_mut)
        else {
            return;
        };
        let next = step_zoom(tab.zoom, delta);
        tab.zoom = next;
        if let Some(wv) = tab.ready_native() {
            let _ = wv.set_zoom(next);
        }
        self.sync_browser_ui_state(cx);
        cx.notify();
    }

    fn toggle_active_bookmark(&mut self, cx: &mut Context<Self>) {
        let scope = self.browser_scope();
        let Some((title, url)) = self
            .browser
            .groups
            .get(&scope)
            .and_then(BrowserGroup::active_tab)
            .filter(|tab| !tab.url.is_empty())
            .map(|tab| (tab.title.clone(), tab.url.clone()))
        else {
            return;
        };
        let added = self.browser.toggle_bookmark(title, url);
        self.sync_browser_ui_state(cx);
        self.push_notice(
            notices::NoticeLevel::Info,
            if added {
                t("Added to browser bookmarks", "已加入浏览器书签")
            } else {
                t("Removed from browser bookmarks", "已从浏览器书签移除")
            },
            cx,
        );
        cx.notify();
    }

    fn clear_browser_browsing_data(&mut self, cx: &mut Context<Self>) {
        let any_ready = self
            .browser
            .groups
            .values()
            .flat_map(|group| group.tabs.iter())
            .find_map(|tab| tab.ready_native().cloned());
        if let Some(wv) = any_ready {
            match wv.clear_browsing_data() {
                Ok(()) => self.push_notice(
                    notices::NoticeLevel::Success,
                    t(
                        "Requested clearing sidebar browser cache and cookies",
                        "已请求清空侧栏浏览器缓存与 Cookie",
                    ),
                    cx,
                ),
                Err(err) => self.push_notice(
                    notices::NoticeLevel::Error,
                    tf!(
                        "Failed to clear browsing data: {err:#}",
                        "清空浏览数据失败：{err:#}"
                    ),
                    cx,
                ),
            }
        } else {
            self.push_notice(
                notices::NoticeLevel::Info,
                t(
                    "Open any webpage first to clear browser cache and cookies",
                    "打开任意网页后即可清空浏览器缓存与 Cookie",
                ),
                cx,
            );
        }
    }

    fn open_url_externally(&self, url: &str, cx: &mut Context<Self>) {
        if !matches!(
            classify_url(url),
            UrlZone::PublicWeb | UrlZone::Loopback | UrlZone::PrivateNetwork
        ) {
            return;
        }
        cx.open_url(url);
    }

    fn show_browser_tab_menu(
        &mut self,
        tab_id: Uuid,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = self.browser_scope();
        let Some(group) = self.browser.groups.get(&scope) else {
            return;
        };
        let Some(target) = group.tabs.iter().find(|tab| tab.id == tab_id) else {
            return;
        };
        let url = target.url.clone();
        let has_url = !url.is_empty();
        let tab_count = group.tabs.len();
        let other_ids: Vec<Uuid> = group
            .tabs
            .iter()
            .filter(|tab| tab.id != tab_id)
            .map(|tab| tab.id)
            .collect();
        let all_ids: Vec<Uuid> = group.tabs.iter().map(|tab| tab.id).collect();
        let workspace = cx.weak_entity();
        self.show_menu_at(event.position, window, cx, move |menu| {
            let ws_reload = workspace.clone();
            let ws_dup = workspace.clone();
            let ws_close = workspace.clone();
            let ws_others = workspace.clone();
            let ws_all = workspace.clone();
            let copy_url = url.clone();
            let ext_url = url.clone();
            menu.item(
                PopupMenuItem::new(t("Reload Tab", "刷新标签页"))
                    .icon(Asset::RotateCw)
                    .disabled(!has_url)
                    .on_click(move |_, w, cx| {
                        let _ = ws_reload.update(cx, |s, cx| {
                            s.select_browser_tab(tab_id, w, cx);
                            s.reload_or_stop_browser(w, cx);
                        });
                    }),
            )
            .item(
                PopupMenuItem::new(t("Duplicate Tab", "复制标签页"))
                    .icon(Asset::Copy)
                    .on_click(move |_, w, cx| {
                        let _ = ws_dup.update(cx, |s, cx| s.duplicate_browser_tab(tab_id, w, cx));
                    }),
            )
            .item(
                PopupMenuItem::new(t("Copy Link", "复制链接"))
                    .icon(Asset::Link)
                    .disabled(!has_url)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                        notices::push_global_notice(
                            notices::NoticeLevel::Info,
                            t("Link copied to clipboard", "已复制链接到剪贴板"),
                            cx,
                        );
                    }),
            )
            .item(
                PopupMenuItem::new(t("Open in External Browser", "在外部浏览器打开"))
                    .icon(Asset::ExternalLink)
                    .disabled(!has_url)
                    .on_click(move |_, _, cx| {
                        cx.open_url(&ext_url);
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new(t("Close Tab", "关闭标签"))
                    .icon(Asset::X)
                    .on_click(move |_, w, cx| {
                        let _ = ws_close.update(cx, |s, cx| s.close_browser_tab(tab_id, w, cx));
                    }),
            )
            .item(
                PopupMenuItem::new(t("Close Other Tabs", "关闭其他标签"))
                    .icon(Asset::CopyX)
                    .disabled(tab_count <= 1)
                    .on_click(move |_, w, cx| {
                        let _ = ws_others.update(cx, |s, cx| {
                            s.close_browser_tabs(other_ids.clone(), Some(tab_id), w, cx);
                        });
                    }),
            )
            .item(
                PopupMenuItem::new(t("Close All Tabs", "关闭全部标签"))
                    .icon(Asset::SquareX)
                    .on_click(move |_, w, cx| {
                        let _ = ws_all.update(cx, |s, cx| {
                            s.close_browser_tabs(all_ids.clone(), None, w, cx);
                        });
                    }),
            )
        });
    }

    fn show_browser_more_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = self.browser_scope();
        let active = self
            .browser
            .groups
            .get(&scope)
            .and_then(BrowserGroup::active_tab);
        let url = active.map(|tab| tab.url.clone()).unwrap_or_default();
        let has_url = !url.is_empty();
        let has_ready = active.and_then(BrowserTab::ready_native).is_some();
        let show_bar = self.browser.show_bookmarks_bar;
        let workspace = cx.weak_entity();

        self.show_menu_at(position, window, cx, move |menu| {
            let ws_new = workspace.clone();
            let ws_bar = workspace.clone();
            let ws_dev = workspace.clone();
            let ws_zoom_in = workspace.clone();
            let ws_zoom_out = workspace.clone();
            let ws_zoom_reset = workspace.clone();
            let ws_clear = workspace.clone();
            let copy_url = url.clone();
            let ext_url = url.clone();

            menu.item(
                PopupMenuItem::new(t("New Tab (Ctrl+T)", "新建标签页（Ctrl+T）"))
                    .icon(Asset::Plus)
                    .on_click(move |_, w, cx| {
                        let _ = ws_new.update(cx, |s, cx| s.new_browser_tab(None, w, cx));
                    }),
            )
            .item(
                PopupMenuItem::new(if show_bar {
                    t("Hide Bookmarks & Services Bar", "隐藏书签与服务栏")
                } else {
                    t("Show Bookmarks & Services Bar", "显示书签与服务栏")
                })
                .icon(Asset::Bookmark)
                .on_click(move |_, _, cx| {
                    let _ = ws_bar.update(cx, |s, cx| {
                        s.browser.show_bookmarks_bar = !s.browser.show_bookmarks_bar;
                        s.sync_browser_ui_state(cx);
                        cx.notify();
                    });
                }),
            )
            .separator()
            .item(
                PopupMenuItem::new(t("Zoom In (Ctrl++)", "放大（Ctrl++）"))
                    .icon(Asset::ZoomIn)
                    .disabled(!has_url)
                    .on_click(move |_, _, cx| {
                        let _ = ws_zoom_in.update(cx, |s, cx| s.adjust_browser_zoom(1, cx));
                    }),
            )
            .item(
                PopupMenuItem::new(t("Zoom Out (Ctrl+-)", "缩小（Ctrl+-）"))
                    .icon(Asset::ZoomOut)
                    .disabled(!has_url)
                    .on_click(move |_, _, cx| {
                        let _ = ws_zoom_out.update(cx, |s, cx| s.adjust_browser_zoom(-1, cx));
                    }),
            )
            .item(
                PopupMenuItem::new(t("Reset Zoom (Ctrl+0)", "重置缩放（Ctrl+0）"))
                    .icon(Asset::RotateCcw)
                    .disabled(!has_url)
                    .on_click(move |_, _, cx| {
                        let _ = ws_zoom_reset.update(cx, |s, cx| s.adjust_browser_zoom(0, cx));
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new(t(
                    "Annotate Page & Send to Session (Ctrl+Shift+X)",
                    "标注网页元素/区域并带入会话（Ctrl+Shift+X）",
                ))
                .icon(Asset::Crop)
                .disabled(!has_ready)
                .on_click(move |_, w, cx| {
                    let _ = ws_dev.update(cx, |s, cx| s.toggle_browser_annotation(w, cx));
                }),
            )
            .when(native::devtools_enabled(), |menu| {
                menu.item(
                    PopupMenuItem::new(t("Developer Tools (F12)", "开发者工具（F12）"))
                        .icon(Asset::CodeXml)
                        .disabled(!has_ready)
                        .on_click({
                            let ws = workspace.clone();
                            move |_, _, cx| {
                                let _ = ws.update(cx, |s, cx| s.open_browser_devtools(cx));
                            }
                        }),
                )
            })
            .item(
                PopupMenuItem::new(t("Copy Current URL", "复制当前网址"))
                    .icon(Asset::Copy)
                    .disabled(!has_url)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                        notices::push_global_notice(
                            notices::NoticeLevel::Info,
                            t("URL copied to clipboard", "已复制网址到剪贴板"),
                            cx,
                        );
                    }),
            )
            .item(
                PopupMenuItem::new(t("Open in External Browser", "在外部浏览器打开"))
                    .icon(Asset::ExternalLink)
                    .disabled(!has_url)
                    .on_click(move |_, _, cx| {
                        cx.open_url(&ext_url);
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new(t("Clear Cache & Cookies", "清空缓存与 Cookie"))
                    .icon(Asset::Trash)
                    .on_click(move |_, _, cx| {
                        let _ = ws_clear.update(cx, |s, cx| s.clear_browser_browsing_data(cx));
                    }),
            )
        });
    }

    pub(super) fn side_browser(
        &self,
        surface_allowed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let scope = self.browser_scope();
        let group = self.browser.groups.get(&scope);
        let active_tab = group.and_then(BrowserGroup::active_tab);
        let active_id = active_tab.map(|tab| tab.id);
        let active_url = active_tab.map(|tab| tab.url.as_str()).unwrap_or("");
        let has_url = !active_url.is_empty();
        let has_ready = active_tab.and_then(BrowserTab::ready_native).is_some();
        let loading = active_tab.is_some_and(|tab| tab.loading);
        let can_go_back = active_tab.is_some_and(|tab| tab.can_go_back);
        let can_go_forward = active_tab.is_some_and(|tab| tab.can_go_forward);
        let zoom = active_tab.map_or(1.0, |tab| tab.zoom);
        let bookmarked = self.browser.is_bookmarked(active_url);
        let detected_services = self.workspace_terminal_services();
        let has_bar_items = !self.browser.bookmarks.is_empty() || !detected_services.is_empty();

        let tab_bar = self.browser_tab_bar(&scope, group, active_id, &surfaces, window, cx);
        let toolbar = self.browser_toolbar(
            active_url,
            has_url,
            has_ready,
            loading,
            can_go_back,
            can_go_forward,
            bookmarked,
            has_bar_items,
            &surfaces,
            cx,
        );
        let bookmarks_bar = (self.browser.show_bookmarks_bar && has_bar_items)
            .then(|| self.browser_bookmarks_strip(&detected_services, &surfaces, cx));
        let viewport = self.browser_viewport(
            active_tab,
            &detected_services,
            surface_allowed,
            &surfaces,
            cx,
        );
        let status_bar = self.browser_status_bar(active_tab, has_url, zoom, &surfaces, cx);

        col()
            .key_context("YiBrowser")
            .track_focus(&self.browser.focus)
            .on_action(cx.listener(|s, _: &BrowserNewTab, w, cx| {
                s.new_browser_tab(None, w, cx);
            }))
            .on_action(cx.listener(|s, _: &BrowserCloseTab, w, cx| {
                s.close_active_browser_tab(w, cx);
            }))
            .on_action(cx.listener(|s, _: &BrowserFocusAddress, w, cx| {
                s.focus_browser_address(w, cx);
            }))
            .on_action(cx.listener(|s, _: &BrowserReload, w, cx| {
                s.reload_or_stop_browser(w, cx);
            }))
            .on_action(cx.listener(|s, _: &BrowserDevTools, _, cx| {
                s.open_browser_devtools(cx);
            }))
            .on_action(cx.listener(|s, _: &BrowserCaptureRegion, w, cx| {
                s.toggle_browser_annotation(w, cx);
            }))
            .on_action(cx.listener(|s, _: &BrowserZoomIn, _, cx| {
                s.adjust_browser_zoom(1, cx);
            }))
            .on_action(cx.listener(|s, _: &BrowserZoomOut, _, cx| {
                s.adjust_browser_zoom(-1, cx);
            }))
            .on_action(cx.listener(|s, _: &BrowserZoomReset, _, cx| {
                s.adjust_browser_zoom(0, cx);
            }))
            .on_action(cx.listener(|s, _: &BrowserBack, _, cx| {
                s.browser_go_back(cx);
            }))
            .on_action(cx.listener(|s, _: &BrowserForward, _, cx| {
                s.browser_go_forward(cx);
            }))
            .flex_1()
            .min_h_0()
            .min_w_0()
            .rounded(PANE_RADIUS - px(1.))
            .overflow_hidden()
            .bg(cx.theme().background)
            .child(tab_bar)
            .child(toolbar)
            .children(bookmarks_bar)
            .child(viewport)
            .child(status_bar)
    }

    fn browser_tab_bar(
        &self,
        scope: &BrowserScopeKey,
        group: Option<&BrowserGroup>,
        active_id: Option<Uuid>,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let tabs = group.map(|g| g.tabs.as_slice()).unwrap_or(&[]);
        let tab_count = tabs.len();
        let active_index = active_id
            .and_then(|id| tabs.iter().position(|tab| tab.id == id))
            .unwrap_or(0);
        let list_id = drag_sort::SortListId::BrowserTabs(scope.clone());
        let hover_bg = surfaces.over;
        let soft_fg = surfaces.soft;
        let frosted = self.settings.appearance.frosted_glass;
        let reveal_scope = scope.clone();
        let reveal_epoch = self.browser.tab_reveal_epoch;

        let mut tab_els = Vec::with_capacity(tab_count);
        for (tab_index, tab) in tabs.iter().enumerate() {
            let id = tab.id;
            let selected = Some(id) == active_id;
            let title = tab.display_title();
            let tip = if tab.url.is_empty() {
                t("New Tab", "新标签页").to_owned()
            } else if tab.title.is_empty() {
                tab.url.clone()
            } else {
                format!("{}\n{}", tab.title, tab.url)
            };
            let icon = if is_file_url(&tab.url) {
                Asset::FileCode
            } else if is_local_url(&tab.url) {
                Asset::Server
            } else {
                Asset::Globe
            };
            let icon_color = if tab.loading || selected {
                cx.theme().ring
            } else {
                surfaces.sub
            };
            let motion = drag_sort::slot_motion(&list_id, tab_index, window, cx);
            let drag_scope = scope.clone();
            let drag_list = list_id.clone();
            let ghost = drag_sort::GhostSpec {
                label: SharedString::from(title.clone()),
                subtitle: None,
                icon: drag_sort::GhostIcon::Asset(icon),
                icon_color: Some(cx.theme().ring),
                size: None,
                max_height: Some(px(32.)),
                radius: px(10.),
                compact: true,
                frosted,
            };

            let tab_el = row()
                .id(SharedString::from(format!("browser-tab-{id}")))
                .h(px(32.))
                .max_w(px(176.))
                .px_2p5()
                .gap_1p5()
                .flex_shrink_0()
                .rounded(px(10.))
                .border_1()
                .text_size(rems(0.8125))
                .cursor_pointer()
                .when(selected, |d| {
                    d.bg(surfaces.tint)
                        .border_color(surfaces.accent_edge)
                        .text_color(cx.theme().foreground)
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!selected, |d| {
                    d.border_color(transparent_black())
                        .text_color(surfaces.sub)
                        .hover(move |s| s.bg(hover_bg).text_color(soft_fg))
                })
                .when(tab_count > 1, |d| {
                    d.on_drag(
                        drag_sort::DragBrowserTab {
                            scope: drag_scope,
                            slot: tab_index,
                            spec: ghost,
                        },
                        move |drag, _, _, cx| {
                            let mut spec = drag.spec.clone();
                            spec.size = drag_sort::begin_drag(
                                drag_list.clone(),
                                drag_sort::SortAxis::Horizontal,
                                drag.slot,
                                cx,
                            );
                            drag_sort::DragGhost::spawn(spec, cx)
                        },
                    )
                })
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |s, event, w, cx| {
                        s.show_browser_tab_menu(id, event, w, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |s, _, w, cx| {
                        cx.stop_propagation();
                        s.close_browser_tab(id, w, cx);
                    }),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.select_browser_tab(id, w, cx);
                }))
                .child(if tab.loading {
                    div()
                        .size(px(7.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(cx.theme().ring)
                        .into_any_element()
                } else {
                    Icon::new(icon)
                        .with_size(px(14.))
                        .flex_shrink_0()
                        .text_color(icon_color)
                        .into_any_element()
                })
                .child(div().min_w_0().truncate().child(title))
                .child(
                    Button::new(SharedString::from(format!("close-browser-tab-{id}")))
                        .ghost()
                        .xsmall()
                        .size(px(18.))
                        .flex_shrink_0()
                        .rounded(px(4.))
                        .icon(
                            Icon::new(IconName::Close)
                                .with_size(px(11.))
                                .text_color(surfaces.mut_fg),
                        )
                        .tooltip(t("Close Tab (Ctrl+W)", "关闭标签（Ctrl+W）"))
                        .accessibility_label(t("Close Tab", "关闭标签"))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.close_browser_tab(id, w, cx);
                        })),
                );
            tab_els.push(drag_sort::wrap_animated_tab(
                tab_el,
                motion,
                px(10.),
                false,
                cx,
            ));
        }

        let prepaint_list = list_id.clone();
        let move_list = list_id.clone();
        let drop_list = list_id;
        let move_scope = scope.clone();
        let check_scope = scope.clone();
        let drop_scope = scope.clone();
        let tab_scroll = self.browser.tab_scroll.clone();

        row()
            .h(STRIP_HEIGHT)
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .gap_1p5()
            .px(px(8.))
            .border_b_1()
            .border_color(surfaces.line)
            .on_children_prepainted(cx.processor(move |s, _, window, cx| {
                let viewport_px =
                    f32::from(s.browser.tab_scroll.bounds().size.width).round() as i32;
                let current = BrowserTabReveal {
                    scope: Some(reveal_scope.clone()),
                    active_id,
                    active_index,
                    tab_count,
                    viewport_px,
                    epoch: reveal_epoch,
                };
                if s.browser.tab_reveal != current {
                    let mut redraw = false;
                    let settled = if tab_count > 0 {
                        match scroll_edges::reveal_horizontal_tab(
                            &s.browser.tab_scroll,
                            active_index,
                        ) {
                            Some(changed) => {
                                redraw = changed;
                                true
                            }
                            None => false,
                        }
                    } else {
                        viewport_px > 0 || tab_count == 0
                    };
                    if settled {
                        s.browser.tab_reveal = current;
                    }
                    if redraw {
                        let view = cx.entity_id();
                        window.on_next_frame(move |_, cx| cx.notify(view));
                    }
                }
            }))
            .child(
                row()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        row()
                            .on_children_prepainted(move |_, _, cx| {
                                drag_sort::record_scroll_layout(
                                    prepaint_list.clone(),
                                    drag_sort::SortAxis::Horizontal,
                                    &tab_scroll,
                                    tab_count,
                                    cx,
                                );
                            })
                            .id("browser-tab-strip")
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .overflow_x_scroll()
                            .track_scroll(&self.browser.tab_scroll)
                            .when(tab_count > 1, |r| {
                                r.on_drag_move(cx.listener(
                                    move |_,
                                          event: &DragMoveEvent<drag_sort::DragBrowserTab>,
                                          _,
                                          cx| {
                                        if event.drag(cx).scope == move_scope
                                            && drag_sort::update_pointer(
                                                &move_list,
                                                event.event.position,
                                                None,
                                                cx,
                                            )
                                        {
                                            cx.notify();
                                        }
                                    },
                                ))
                                .can_drop(move |drag, _, _| {
                                    drag.downcast_ref::<drag_sort::DragBrowserTab>()
                                        .is_some_and(|d| d.scope == check_scope)
                                })
                                .on_drop(cx.listener(
                                    move |s, _: &drag_sort::DragBrowserTab, _, cx| {
                                        if let Some((from, to)) =
                                            drag_sort::take_drop(&drop_list, cx)
                                            && from != to
                                        {
                                            s.reorder_browser_tab(drop_scope.clone(), from, to, cx);
                                        }
                                    },
                                ))
                            })
                            .children(tab_els),
                    )
                    .child(ScrollableMask::vertical_wheel(&self.browser.tab_scroll)),
            )
            .child(
                Button::new("new-browser-tab")
                    .ghost()
                    .small()
                    .size(px(30.))
                    .flex_shrink_0()
                    .rounded(px(8.))
                    .icon(Asset::Plus)
                    .tooltip(t("New Tab (Ctrl+T)", "新建标签页（Ctrl+T）"))
                    .accessibility_label(t("New Tab", "新建标签页"))
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.new_browser_tab(None, w, cx);
                    })),
            )
            .child(self.panel_expand_button("browser-panel-expand", 30., 8., surfaces, cx))
    }

    #[allow(clippy::too_many_arguments)]
    fn browser_toolbar(
        &self,
        active_url: &str,
        has_url: bool,
        has_ready: bool,
        loading: bool,
        can_go_back: bool,
        can_go_forward: bool,
        bookmarked: bool,
        has_bar_items: bool,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let prefix_icon = if is_secure_url(active_url) {
            Icon::new(Asset::Lock)
                .with_size(px(12.))
                .text_color(surfaces.positive_badge_fg)
        } else if is_file_url(active_url) {
            Icon::new(Asset::FileCode)
                .with_size(px(12.))
                .text_color(cx.theme().ring)
        } else if is_local_url(active_url) {
            Icon::new(Asset::Server)
                .with_size(px(12.))
                .text_color(cx.theme().ring)
        } else {
            Icon::new(Asset::Globe)
                .with_size(px(12.))
                .text_color(surfaces.sub)
        };

        let show_bookmarks = self.browser.show_bookmarks_bar;
        let capture_active = self.browser.annotating_tab.is_some();

        row()
            .h(px(38.))
            .flex_shrink_0()
            .px_3()
            .gap_1()
            .bg(cx.theme().secondary.opacity(0.65))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("browser-back")
                    .ghost()
                    .xsmall()
                    .size(px(26.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .disabled(!can_go_back)
                    .icon(Icon::new(Asset::ArrowLeft).with_size(px(14.)))
                    .tooltip(t("Back (Alt+←)", "后退（Alt+←）"))
                    .accessibility_label(t("Back", "后退"))
                    .on_click(cx.listener(|s, _, _, cx| s.browser_go_back(cx))),
            )
            .child(
                Button::new("browser-forward")
                    .ghost()
                    .xsmall()
                    .size(px(26.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .disabled(!can_go_forward)
                    .icon(Icon::new(Asset::ArrowRight).with_size(px(14.)))
                    .tooltip(t("Forward (Alt+→)", "前进（Alt+→）"))
                    .accessibility_label(t("Forward", "前进"))
                    .on_click(cx.listener(|s, _, _, cx| s.browser_go_forward(cx))),
            )
            .child(
                Button::new("browser-reload")
                    .ghost()
                    .xsmall()
                    .size(px(26.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .disabled(!has_url)
                    .icon(
                        Icon::new(if loading {
                            Asset::Close
                        } else {
                            Asset::RotateCw
                        })
                        .with_size(px(13.)),
                    )
                    .tooltip(if loading {
                        t("Stop Loading", "停止加载")
                    } else {
                        t("Reload (F5)", "刷新（F5）")
                    })
                    .accessibility_label(if loading {
                        t("Stop Loading", "停止加载")
                    } else {
                        t("Reload", "刷新")
                    })
                    .on_click(cx.listener(|s, _, w, cx| s.reload_or_stop_browser(w, cx))),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.browser.address_input)
                        .small()
                        .cleanable(true)
                        .prefix(prefix_icon)
                        .aria_label(t("Browser Address Bar", "浏览器地址栏")),
                ),
            )
            .child(
                Button::new("browser-capture-region")
                    .ghost()
                    .xsmall()
                    .size(px(26.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .disabled(!has_ready)
                    .border_1()
                    .border_color(if capture_active {
                        surfaces.accent_edge
                    } else {
                        transparent_black()
                    })
                    .when(capture_active, |b| b.bg(surfaces.tint))
                    .icon(
                        Icon::new(Asset::Crop)
                            .with_size(px(13.))
                            .text_color(if capture_active {
                                cx.theme().ring
                            } else {
                                surfaces.sub
                            }),
                    )
                    .tooltip(if capture_active {
                        t("Exit Annotation Mode (Esc)", "退出标注模式（Esc）")
                    } else {
                        t(
                            "Annotate Element, Region, or Draw (Ctrl+Shift+X)",
                            "标注元素、区域或涂鸦（Ctrl+Shift+X）",
                        )
                    })
                    .accessibility_label(t("Annotate Page & Send to Session", "标注网页并带入会话"))
                    .on_click(cx.listener(|s, _, w, cx| s.toggle_browser_annotation(w, cx))),
            )
            .child(
                Button::new("browser-bookmark-toggle")
                    .ghost()
                    .xsmall()
                    .size(px(26.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .disabled(!has_url)
                    .icon(
                        Icon::new(if bookmarked {
                            Asset::StarFill
                        } else {
                            Asset::Star
                        })
                        .with_size(px(13.))
                        .text_color(if bookmarked {
                            surfaces.warning
                        } else {
                            surfaces.sub
                        }),
                    )
                    .tooltip(if bookmarked {
                        t("Remove Bookmark", "取消收藏")
                    } else {
                        t("Bookmark Current Page", "收藏当前网页")
                    })
                    .accessibility_label(t("Bookmark Current Page", "收藏当前网页"))
                    .on_click(cx.listener(|s, _, _, cx| s.toggle_active_bookmark(cx))),
            )
            .child(
                Button::new("browser-bookmarks-bar-toggle")
                    .ghost()
                    .xsmall()
                    .size(px(26.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if show_bookmarks {
                        surfaces.accent_edge
                    } else {
                        transparent_black()
                    })
                    .when(show_bookmarks, |b| b.bg(surfaces.tint))
                    .icon(Icon::new(Asset::Bookmark).with_size(px(13.)).text_color(
                        if show_bookmarks {
                            cx.theme().ring
                        } else {
                            surfaces.sub
                        },
                    ))
                    .tooltip(if show_bookmarks && !has_bar_items {
                        t(
                            "Bookmarks & Terminal Services Bar (no bookmarks or running services)",
                            "书签与终端服务栏（当前暂无书签或运行中的服务）",
                        )
                    } else {
                        t("Bookmarks & Terminal Services Bar", "书签与终端服务栏")
                    })
                    .accessibility_label(t("Bookmarks & Terminal Services Bar", "书签与终端服务栏"))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.browser.show_bookmarks_bar = !s.browser.show_bookmarks_bar;
                        s.sync_browser_ui_state(cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("browser-more-menu")
                    .ghost()
                    .xsmall()
                    .size(px(26.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .icon(Icon::new(Asset::Ellipsis).with_size(px(14.)))
                    .tooltip(t("More Actions", "更多操作"))
                    .accessibility_label(t("More Actions", "更多操作"))
                    .on_click(cx.listener(|s, event: &ClickEvent, w, cx| {
                        s.show_browser_more_menu(event.position(), w, cx);
                    })),
            )
    }

    fn browser_bookmarks_strip(
        &self,
        detected_services: &[WorkspaceLocalService],
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let hover_bg = surfaces.over;
        let soft_fg = surfaces.soft;

        let mut chips: Vec<AnyElement> = Vec::new();
        for (idx, svc) in detected_services.iter().enumerate() {
            let nav_url = svc.url.clone();
            let mid_url = svc.url.clone();
            let tip = tf!(
                "{} · Terminal \"{}\"",
                "{} · 终端「{}」",
                svc.url,
                svc.terminal_title
            );
            let label = svc.label.clone();
            chips.push(
                row()
                    .id(("browser-local-chip", idx))
                    .h(px(22.))
                    .px_2()
                    .gap_1()
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .text_xs()
                    .text_color(surfaces.sub)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).text_color(soft_fg))
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.open_browser_url(nav_url.clone(), false, w, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.open_browser_url(mid_url.clone(), true, w, cx);
                        }),
                    )
                    .child(
                        div()
                            .size(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(surfaces.positive),
                    )
                    .child(
                        Icon::new(Asset::Server)
                            .with_size(px(10.))
                            .flex_shrink_0()
                            .text_color(cx.theme().ring),
                    )
                    .child(div().whitespace_nowrap().child(label))
                    .into_any_element(),
            );
        }

        if !detected_services.is_empty() && !self.browser.bookmarks.is_empty() {
            chips.push(
                div()
                    .w(px(1.))
                    .h(px(12.))
                    .mx_0p5()
                    .flex_shrink_0()
                    .bg(surfaces.line)
                    .into_any_element(),
            );
        }

        for (idx, bm) in self.browser.bookmarks.iter().enumerate() {
            let url = bm.url.clone();
            let mid_url = bm.url.clone();
            let title = tab_display_title(&bm.title, &bm.url);
            let tip = bm.url.clone();
            chips.push(
                row()
                    .id(("browser-bm-chip", idx))
                    .h(px(22.))
                    .max_w(px(150.))
                    .px_2()
                    .gap_1()
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .text_xs()
                    .text_color(surfaces.sub)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).text_color(soft_fg))
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.open_browser_url(url.clone(), false, w, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.open_browser_url(mid_url.clone(), true, w, cx);
                        }),
                    )
                    .child(
                        Icon::new(Asset::StarFill)
                            .with_size(px(10.))
                            .flex_shrink_0()
                            .text_color(surfaces.warning),
                    )
                    .child(div().min_w_0().truncate().child(title))
                    .into_any_element(),
            );
        }

        row()
            .relative()
            .h(px(30.))
            .flex_shrink_0()
            .bg(cx.theme().secondary.opacity(0.45))
            .border_b_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .child(
                row()
                    .id("browser-bookmarks-strip")
                    .size_full()
                    .px_3()
                    .gap_1()
                    .overflow_x_scroll()
                    .track_scroll(&self.browser.bookmarks_scroll)
                    .children(chips),
            )
            .child(ScrollableMask::vertical_wheel(
                &self.browser.bookmarks_scroll,
            ))
    }

    fn browser_viewport(
        &self,
        active_tab: Option<&BrowserTab>,
        detected_services: &[WorkspaceLocalService],
        surface_allowed: bool,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let container = col()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .bg(cx.theme().background);

        let Some(tab) = active_tab else {
            return container.child(self.browser_start_page(detected_services, surfaces, cx));
        };

        if tab.url.is_empty() {
            return container.child(self.browser_start_page(detected_services, surfaces, cx));
        }

        #[cfg(windows)]
        if let EnvState::Failed(err) = &self.browser.env_state {
            return container.child(self.browser_error_view(err, &tab.url, surfaces, cx));
        }

        match &tab.native {
            NativeTabSlot::Failed(err) => {
                container.child(self.browser_error_view(err, &tab.url, surfaces, cx))
            }
            NativeTabSlot::Idle | NativeTabSlot::Creating => container.child(
                col()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_6()
                    .child(
                        Icon::new(Asset::Globe)
                            .with_size(px(28.))
                            .text_color(cx.theme().ring),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(t("Initializing browser…", "正在初始化浏览器…")),
                    )
                    .child(hint(tab.url.clone(), cx).truncate()),
            ),
            NativeTabSlot::Ready(wv) => {
                if !surface_allowed {
                    container.child(
                        col()
                            .flex_1()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .p_6()
                            .child(
                                Icon::new(Asset::Globe)
                                    .with_size(px(24.))
                                    .text_color(surfaces.sub),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(surfaces.soft)
                                    .child(tab.display_title()),
                            )
                            .child(hint(tab.url.clone(), cx).truncate()),
                    )
                } else {
                    container.child(BrowserSurfaceElement::new(wv.clone()))
                }
            }
        }
    }

    fn browser_start_page(
        &self,
        detected_services: &[WorkspaceLocalService],
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let hover_bg = surfaces.over;
        let card_bg = cx.theme().secondary.opacity(0.6);
        let border = cx.theme().border;
        let scope_label = match self.browser_scope() {
            BrowserScopeKey::Global => t("Global browser tab group", "全局浏览器标签组"),
            BrowserScopeKey::Workspace(_) => {
                t("Current workspace tab group", "当前工作区独立标签组")
            }
        };

        let service_chips: Vec<_> = detected_services
            .iter()
            .enumerate()
            .map(|(idx, svc)| {
                let nav_url = svc.url.clone();
                let mid_url = svc.url.clone();
                let tip = tf!(
                    "{} · Terminal \"{}\"",
                    "{} · 终端「{}」",
                    svc.url,
                    svc.terminal_title
                );
                let label = svc.label.clone();
                row()
                    .id(("start-local-service", idx))
                    .px_2p5()
                    .py_1p5()
                    .gap_1p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .cursor_pointer()
                    .text_xs()
                    .hover(move |s| s.bg(hover_bg))
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.open_browser_url(nav_url.clone(), false, w, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.open_browser_url(mid_url.clone(), true, w, cx);
                        }),
                    )
                    .child(
                        div()
                            .size(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(surfaces.positive),
                    )
                    .child(
                        Icon::new(Asset::Server)
                            .with_size(px(12.))
                            .text_color(cx.theme().ring),
                    )
                    .child(div().font_weight(FontWeight::MEDIUM).child(label))
            })
            .collect();

        let bookmarks = self.browser.bookmarks.clone();
        let history = self.browser.history.clone();

        col()
            .id("browser-start-page")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_5()
            .gap_5()
            .child(
                col()
                    .gap_1()
                    .child(
                        row()
                            .gap_2()
                            .child(
                                Icon::new(Asset::Globe)
                                    .with_size(px(20.))
                                    .text_color(cx.theme().ring),
                            )
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t("Sidebar Browser", "侧栏浏览器")),
                            ),
                    )
                    .child(hint(
                        tf!(
                            "{scope_label} · Enter URL, :port, local HTML path, or search query",
                            "{scope_label} · 输入网址、:端口、本地 HTML 路径或关键词"
                        ),
                        cx,
                    )),
            )
            .when(!service_chips.is_empty(), |d| {
                d.child(
                    col()
                        .gap_2()
                        .child(
                            row()
                                .gap_1p5()
                                .child(
                                    div()
                                        .size(px(6.))
                                        .rounded_full()
                                        .bg(surfaces.positive),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(surfaces.sub)
                                        .child(t(
                                            "Running Services in Current Workspace",
                                            "当前工作区运行中的服务",
                                        )),
                                ),
                        )
                        .child(div().flex().flex_wrap().gap_2().children(service_chips)),
                )
            })
            .when(!bookmarks.is_empty(), |d| {
                d.child(
                    col()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(surfaces.sub)
                                .child(t("Bookmarks", "收藏书签")),
                        )
                        .child(col().gap_1().children(bookmarks.into_iter().enumerate().map(
                            |(idx, bm)| {
                                let open_url = bm.url.clone();
                                let del_url = bm.url.clone();
                                let title = tab_display_title(&bm.title, &bm.url);
                                row()
                                    .id(("start-bookmark", idx))
                                    .w_full()
                                    .px_2p5()
                                    .py_1p5()
                                    .gap_2()
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(border)
                                    .bg(card_bg)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.open_browser_url(open_url.clone(), false, w, cx);
                                    }))
                                    .child(
                                        Icon::new(Asset::StarFill)
                                            .with_size(px(12.))
                                            .flex_shrink_0()
                                            .text_color(surfaces.warning),
                                    )
                                    .child(
                                        col()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .truncate()
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(surfaces.sub)
                                                    .truncate()
                                                    .child(bm.url),
                                            ),
                                    )
                                    .child(
                                        Button::new(("remove-start-bm", idx))
                                            .ghost()
                                            .xsmall()
                                            .size(px(20.))
                                            .rounded(px(5.))
                                            .icon(
                                                Icon::new(IconName::Close)
                                                    .with_size(px(10.))
                                                    .text_color(surfaces.mut_fg),
                                            )
                                            .tooltip(t("Remove Bookmark", "移除书签"))
                                            .on_click(cx.listener(move |s, _, _, cx| {
                                                cx.stop_propagation();
                                                if s.browser.remove_bookmark(&del_url) {
                                                    s.sync_browser_ui_state(cx);
                                                    cx.notify();
                                                }
                                            })),
                                    )
                            },
                        ))),
                )
            })
            .when(!history.is_empty(), |d| {
                d.child(
                    col()
                        .gap_2()
                        .child(
                            row()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(surfaces.sub)
                                        .child(t("Recently Visited", "最近访问")),
                                )
                                .child(
                                    Button::new("clear-browser-history")
                                        .ghost()
                                        .xsmall()
                                        .label(t("Clear History", "清空记录"))
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.browser.history.clear();
                                            s.sync_browser_ui_state(cx);
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(col().gap_1().children(history.into_iter().take(8).enumerate().map(
                            |(idx, item)| {
                                let open_url = item.url.clone();
                                let title = tab_display_title(&item.title, &item.url);
                                row()
                                    .id(("start-history", idx))
                                    .w_full()
                                    .px_2p5()
                                    .py_1p5()
                                    .gap_2()
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.open_browser_url(open_url.clone(), false, w, cx);
                                    }))
                                    .child(
                                        Icon::new(Asset::Globe)
                                            .with_size(px(12.))
                                            .flex_shrink_0()
                                            .text_color(surfaces.sub),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .truncate()
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .max_w(px(140.))
                                            .text_xs()
                                            .text_color(surfaces.sub)
                                            .truncate()
                                            .child(item.url),
                                    )
                            },
                        ))),
                )
            })
            .child(
                div()
                    .pt_2()
                    .border_t_1()
                    .border_color(border)
                    .child(hint(
                        if native::devtools_enabled() {
                            t(
                                "Shortcuts: Ctrl+5 Toggle Panel · Ctrl+Shift+X Annotate · Ctrl+T New Tab · Ctrl+W Close Tab · Ctrl+L Address Bar · F5 Reload · F12 DevTools",
                                "快捷键：Ctrl+5 切面板 · Ctrl+Shift+X 框选带入 · Ctrl+T 新标签 · Ctrl+W 关标签 · Ctrl+L 地址栏 · F5 刷新 · F12 开发者工具",
                            )
                        } else {
                            t(
                                "Shortcuts: Ctrl+5 Toggle Panel · Ctrl+Shift+X Annotate · Ctrl+T New Tab · Ctrl+W Close Tab · Ctrl+L Address Bar · F5 Reload",
                                "快捷键：Ctrl+5 切面板 · Ctrl+Shift+X 框选带入 · Ctrl+T 新标签 · Ctrl+W 关标签 · Ctrl+L 地址栏 · F5 刷新",
                            )
                        },
                        cx,
                    )),
            )
    }

    fn browser_error_view(
        &self,
        error: &str,
        url: &str,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        #[cfg(windows)]
        let missing_runtime = native::webview2_runtime_version().is_none();
        #[cfg(target_os = "macos")]
        let missing_runtime = false;
        let ext_url = url.to_owned();
        col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .child(
                Icon::new(Asset::GlobeX)
                    .with_size(px(28.))
                    .text_color(surfaces.warning),
            )
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t(
                "Unable to launch embedded browser",
                "无法启动嵌入式浏览器",
            )))
            .child(
                div()
                    .max_w(px(340.))
                    .text_xs()
                    .text_color(surfaces.sub)
                    .child(error.to_owned()),
            )
            .child(
                row()
                    .gap_2()
                    .child(
                        Button::new("retry-browser-init")
                            .small()
                            .primary()
                            .icon(Asset::RotateCw)
                            .label(t("Retry", "重试"))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.reload_or_stop_browser(w, cx);
                            })),
                    )
                    .when(!ext_url.is_empty(), |r| {
                        let open = ext_url.clone();
                        r.child(
                            Button::new("open-browser-fallback-ext")
                                .small()
                                .ghost()
                                .icon(Asset::ExternalLink)
                                .label(t("Open Externally", "外部打开"))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.open_url_externally(&open, cx);
                                })),
                        )
                    })
                    .when(missing_runtime, |r| {
                        r.child(
                            Button::new("download-webview2")
                                .small()
                                .ghost()
                                .icon(Asset::ExternalLink)
                                .label(t("Download WebView2", "下载 WebView2"))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.open_url_externally(WEBVIEW2_DOWNLOAD_URL, cx);
                                })),
                        )
                    }),
            )
    }

    fn browser_status_bar(
        &self,
        active_tab: Option<&BrowserTab>,
        has_url: bool,
        zoom: f64,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let url = active_tab.map(|tab| tab.url.clone()).unwrap_or_default();
        let loading = active_tab.is_some_and(|tab| tab.loading);
        let has_ready = active_tab.and_then(BrowserTab::ready_native).is_some();
        let status_text = if !has_url {
            match self.browser_scope() {
                BrowserScopeKey::Global => t("Global Browser", "全局浏览器").to_owned(),
                BrowserScopeKey::Workspace(_) => t("Workspace Browser", "工作区浏览器").to_owned(),
            }
        } else if loading {
            tf!("Loading {url}", "正在加载 {url}")
        } else {
            url.clone()
        };
        let copy_url = url.clone();
        let ext_url = url;

        row()
            .h(px(26.))
            .flex_shrink_0()
            .px_3()
            .gap_1()
            .rounded_b(PANE_RADIUS - px(1.))
            .bg(cx.theme().secondary)
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .id("browser-status-url")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(surfaces.sub)
                    .when(has_url, |d| {
                        d.cursor_pointer()
                            .tooltip(|w, cx| {
                                Tooltip::new(t("Click to copy current URL", "点击复制当前网址"))
                                    .build(w, cx)
                            })
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                                s.push_notice(
                                    notices::NoticeLevel::Info,
                                    t("URL copied to clipboard", "已复制网址到剪贴板"),
                                    cx,
                                );
                            }))
                    })
                    .child(status_text),
            )
            .child(
                Button::new("browser-zoom-out")
                    .ghost()
                    .xsmall()
                    .size(px(20.))
                    .rounded(px(5.))
                    .disabled(!has_url)
                    .icon(Icon::new(Asset::Minus).with_size(px(11.)))
                    .tooltip(t("Zoom Out (Ctrl+-)", "缩小（Ctrl+-）"))
                    .accessibility_label(t("Zoom Out", "缩小"))
                    .on_click(cx.listener(|s, _, _, cx| s.adjust_browser_zoom(-1, cx))),
            )
            .child(
                Button::new("browser-zoom-reset")
                    .ghost()
                    .xsmall()
                    .h(px(20.))
                    .px_1()
                    .rounded(px(5.))
                    .disabled(!has_url)
                    .label(format_zoom_percent(zoom))
                    .tooltip(t(
                        "Reset Zoom to 100% (Ctrl+0)",
                        "重置缩放为 100%（Ctrl+0）",
                    ))
                    .accessibility_label(t("Reset Zoom", "重置缩放"))
                    .on_click(cx.listener(|s, _, _, cx| s.adjust_browser_zoom(0, cx))),
            )
            .child(
                Button::new("browser-zoom-in")
                    .ghost()
                    .xsmall()
                    .size(px(20.))
                    .rounded(px(5.))
                    .disabled(!has_url)
                    .icon(Icon::new(Asset::Plus).with_size(px(11.)))
                    .tooltip(t("Zoom In (Ctrl++)", "放大（Ctrl++）"))
                    .accessibility_label(t("Zoom In", "放大"))
                    .on_click(cx.listener(|s, _, _, cx| s.adjust_browser_zoom(1, cx))),
            )
            .child(
                Button::new("browser-status-capture-btn")
                    .ghost()
                    .xsmall()
                    .size(px(20.))
                    .rounded(px(5.))
                    .disabled(!has_ready)
                    .icon(Icon::new(Asset::Crop).with_size(px(12.)).text_color(
                        if active_tab.is_some_and(|t| self.browser.annotating_tab == Some(t.id)) {
                            cx.theme().ring
                        } else {
                            surfaces.sub
                        },
                    ))
                    .tooltip(
                        if active_tab.is_some_and(|t| self.browser.annotating_tab == Some(t.id)) {
                            t("Exit Annotation Mode (Esc)", "退出标注模式（Esc）")
                        } else {
                            t(
                                "Annotate Element, Region, or Draw (Ctrl+Shift+X)",
                                "标注元素、区域或涂鸦（Ctrl+Shift+X）",
                            )
                        },
                    )
                    .accessibility_label(t("Annotate Page & Send to Session", "标注网页并带入会话"))
                    .on_click(cx.listener(|s, _, w, cx| s.toggle_browser_annotation(w, cx))),
            )
            .when(native::devtools_enabled(), |r| {
                r.child(
                    Button::new("browser-devtools-btn")
                        .ghost()
                        .xsmall()
                        .size(px(20.))
                        .rounded(px(5.))
                        .disabled(!has_ready)
                        .icon(Icon::new(Asset::CodeXml).with_size(px(12.)))
                        .tooltip(t("Developer Tools (F12)", "开发者工具（F12）"))
                        .accessibility_label(t("Developer Tools", "开发者工具"))
                        .on_click(cx.listener(|s, _, _, cx| s.open_browser_devtools(cx))),
                )
            })
            .child(
                Button::new("browser-external-btn")
                    .ghost()
                    .xsmall()
                    .size(px(20.))
                    .rounded(px(5.))
                    .disabled(!has_url)
                    .icon(Icon::new(Asset::ExternalLink).with_size(px(12.)))
                    .tooltip(t("Open in External Browser", "在外部浏览器打开"))
                    .accessibility_label(t("Open in External Browser", "在外部浏览器打开"))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.open_url_externally(&ext_url, cx);
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn normalizes_urls_ports_paths_and_search_queries() {
        assert_eq!(normalize_address_input(""), None);
        assert_eq!(normalize_address_input("   "), None);
        assert_eq!(normalize_address_input("about:blank"), None);
        assert_eq!(
            normalize_address_input("https://example.com/a?b=1"),
            Some("https://example.com/a?b=1".into())
        );
        assert_eq!(
            normalize_address_input(":5173"),
            Some("http://localhost:5173/".into())
        );
        assert_eq!(
            normalize_address_input(":3000/dashboard"),
            Some("http://localhost:3000/dashboard".into())
        );
        assert_eq!(
            normalize_address_input("localhost:8080/api"),
            Some("http://localhost:8080/api".into())
        );
        assert_eq!(
            normalize_address_input("127.0.0.1:4173"),
            Some("http://127.0.0.1:4173/".into())
        );
        assert_eq!(
            normalize_address_input("192.168.1.20:9000"),
            Some("http://192.168.1.20:9000/".into())
        );
        assert_eq!(
            normalize_address_input("docs.rs/gpui"),
            Some("https://docs.rs/gpui".into())
        );
        assert_eq!(
            normalize_address_input(r"D:\code\yi-code\design\yi-code-glass.html"),
            Some("file:///D:/code/yi-code/design/yi-code-glass.html".into())
        );
        assert_eq!(
            normalize_address_input(r#""D:\code\yi-code\design\yi-code-glass.html""#),
            Some("file:///D:/code/yi-code/design/yi-code-glass.html".into())
        );
        assert_eq!(
            normalize_address_input("rust gpui webview"),
            Some("https://www.bing.com/search?q=rust%20gpui%20webview".into())
        );
    }

    #[::core::prelude::v1::test]
    fn browser_group_manages_tabs_selection_closing_and_reordering() {
        let mut group = BrowserGroup::default();
        let a = group.add_tab("http://localhost:5173".into());
        let b = group.add_tab("https://example.com".into());
        let c = group.add_tab("https://docs.rs".into());
        assert_eq!(group.active_tab().map(|t| t.id), Some(c));

        assert!(group.select_step(1));
        assert_eq!(group.active_tab().map(|t| t.id), Some(a));

        assert!(group.select_step(-1));
        assert_eq!(group.active_tab().map(|t| t.id), Some(c));

        assert!(group.reorder_slot(0, 2));
        assert_eq!(
            group.tabs.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![b, c, a]
        );
        assert_eq!(group.active_tab().map(|t| t.id), Some(c));

        let removed = group.close_tabs(&[b, a], Some(c));
        assert_eq!(removed.len(), 2);
        assert_eq!(group.tabs.len(), 1);
        assert_eq!(group.active_tab().map(|t| t.id), Some(c));
    }

    #[::core::prelude::v1::test]
    fn display_title_and_html_extension_detection_behave_cleanly() {
        assert_eq!(tab_display_title("", ""), "New Tab");
        assert_eq!(
            tab_display_title("My Page", "https://example.com"),
            "My Page"
        );
        assert_eq!(
            tab_display_title("", "http://localhost:5173/app"),
            "localhost:5173"
        );
        assert_eq!(
            tab_display_title("", "file:///D:/code/yi-code/design/yi-code-glass.html"),
            "yi-code-glass.html"
        );
        assert!(is_html_preview_file(Path::new("index.html")));
        assert!(is_html_preview_file(Path::new("PAGE.HTM")));
        assert!(!is_html_preview_file(Path::new("main.rs")));
    }

    #[::core::prelude::v1::test]
    fn formats_workspace_service_labels_for_scripts_and_terminals() {
        assert_eq!(
            format_workspace_service_label(true, "前端预览", "node", 5173),
            "前端预览 · 5173"
        );
        assert_eq!(
            format_workspace_service_label(false, "PowerShell 7", "node", 5173),
            "node · 5173"
        );
        assert_eq!(
            format_workspace_service_label(false, "PowerShell 7", "", 8080),
            "localhost · 8080"
        );
    }

    #[::core::prelude::v1::test]
    fn zoom_steps_clamps_and_resets() {
        assert_eq!(step_zoom(1.0, 1), 1.1);
        assert_eq!(step_zoom(1.0, -1), 0.9);
        assert_eq!(step_zoom(1.75, 0), 1.0);
        assert_eq!(step_zoom(3.0, 1), 3.0);
        assert_eq!(step_zoom(0.5, -1), 0.5);
    }

    #[::core::prelude::v1::test]
    fn classifies_public_loopback_private_file_and_disallowed_urls() {
        assert_eq!(classify_url(""), UrlZone::Blank);
        assert_eq!(classify_url("about:blank"), UrlZone::Blank);
        assert_eq!(classify_url("https://example.com/docs"), UrlZone::PublicWeb);
        assert_eq!(classify_url("https://1.1.1.1/"), UrlZone::PublicWeb);

        assert_eq!(classify_url("http://localhost:5173/"), UrlZone::Loopback);
        assert_eq!(
            classify_url("http://app.localhost:3000/"),
            UrlZone::Loopback
        );
        assert_eq!(classify_url("http://127.0.0.1:8080/"), UrlZone::Loopback);
        assert_eq!(classify_url("http://[::1]:3000/"), UrlZone::Loopback);
        assert_eq!(
            classify_url("http://[::ffff:127.0.0.1]:8000/"),
            UrlZone::Loopback
        );
        assert_eq!(classify_url("http://0.0.0.0:3000/"), UrlZone::Loopback);

        assert_eq!(
            classify_url("http://192.168.1.20:9000/"),
            UrlZone::PrivateNetwork
        );
        assert_eq!(classify_url("http://10.0.0.5/"), UrlZone::PrivateNetwork);
        assert_eq!(classify_url("http://172.16.0.1/"), UrlZone::PrivateNetwork);
        assert_eq!(
            classify_url("http://169.254.169.254/latest/meta-data/"),
            UrlZone::PrivateNetwork
        );
        assert_eq!(
            classify_url("http://100.64.0.1/status"),
            UrlZone::PrivateNetwork
        );
        assert_eq!(
            classify_url("http://[::ffff:192.168.1.1]/"),
            UrlZone::PrivateNetwork
        );
        assert_eq!(classify_url("http://[fc00::1]/"), UrlZone::PrivateNetwork);
        assert_eq!(classify_url("http://[fe80::1]/"), UrlZone::PrivateNetwork);
        assert_eq!(
            classify_url("http://intranet:8080/"),
            UrlZone::PrivateNetwork
        );
        assert_eq!(classify_url("http://nas.local/"), UrlZone::PrivateNetwork);
        assert_eq!(
            classify_url("http://api.internal/"),
            UrlZone::PrivateNetwork
        );

        assert_eq!(
            classify_url("file:///D:/code/yi-code/design/yi-code-glass.html"),
            UrlZone::LocalFile
        );
        assert_eq!(
            classify_url("file://evil-server/share/index.html"),
            UrlZone::Disallowed
        );
        assert_eq!(classify_url("javascript:alert(1)"), UrlZone::Disallowed);
        assert_eq!(
            classify_url("data:text/html,<h1>hi</h1>"),
            UrlZone::Disallowed
        );
        assert_eq!(classify_url("edge://settings"), UrlZone::Disallowed);
        assert_eq!(classify_url("about:srcdoc"), UrlZone::Disallowed);
    }

    #[::core::prelude::v1::test]
    fn enforces_navigation_and_new_window_security_boundaries() {
        let public = "https://example.com/page";
        let loopback = "http://localhost:5173/app";
        let private = "http://192.168.1.20:9000/";
        let local_html = "file:///D:/code/yi-code/design/yi-code-glass.html?tab=1#top";
        let local_txt = "file:///C:/Windows/win.ini";
        let unc_html = "file://attacker/share/index.html";

        // Explicit user navigation allows web, localhost, private LAN, and local HTML only
        assert!(validate_navigation(None, public, NavigationOrigin::UserExplicit).is_ok());
        assert!(validate_navigation(None, loopback, NavigationOrigin::UserExplicit).is_ok());
        assert!(validate_navigation(None, private, NavigationOrigin::UserExplicit).is_ok());
        assert!(validate_navigation(None, local_html, NavigationOrigin::UserExplicit).is_ok());
        assert!(validate_navigation(None, local_txt, NavigationOrigin::UserExplicit).is_err());
        assert!(validate_navigation(None, unc_html, NavigationOrigin::UserExplicit).is_err());
        assert!(
            validate_navigation(None, "javascript:alert(1)", NavigationOrigin::UserExplicit)
                .is_err()
        );
        assert!(
            validate_navigation(None, "edge://settings", NavigationOrigin::UserExplicit).is_err()
        );
        // Dangerous schemes stay recognized as schemes rather than being sent to Bing search
        assert_eq!(
            normalize_address_input("javascript:alert(1)"),
            Some("javascript:alert(1)".into())
        );

        // Cross-zone page navigations & redirects from public web are blocked
        let page_link = NavigationOrigin::PageNavigation {
            is_redirected: false,
            is_user_initiated: true,
        };
        let page_redirect = NavigationOrigin::PageNavigation {
            is_redirected: true,
            is_user_initiated: false,
        };
        assert!(validate_navigation(Some(public), loopback, page_link).is_err());
        assert!(validate_navigation(Some(public), loopback, page_redirect).is_err());
        assert!(validate_navigation(Some(public), private, page_redirect).is_err());
        assert!(validate_navigation(Some(public), local_html, page_link).is_err());
        assert!(validate_navigation(Some(local_html), loopback, page_link).is_err());
        assert!(validate_navigation(Some(local_html), private, page_link).is_err());
        assert!(validate_navigation(Some(private), loopback, page_link).is_err());
        assert!(validate_navigation(Some(loopback), private, page_link).is_err());

        // Same-zone navigations remain usable
        assert!(
            validate_navigation(Some(loopback), "http://127.0.0.1:5173/next", page_link).is_ok()
        );
        assert!(
            validate_navigation(Some(private), "http://192.168.1.20:9000/next", page_link).is_ok()
        );
        assert!(
            validate_navigation(
                Some(local_html),
                "file:///D:/code/yi-code/other.htm",
                page_link
            )
            .is_ok()
        );
        assert!(
            validate_navigation(
                Some(local_html),
                "file:///D:/code/yi-code/other.htm",
                page_redirect
            )
            .is_err()
        );
        assert!(validate_navigation(Some(loopback), public, page_link).is_ok());

        // New window requests require user gesture and respect zone boundaries
        let popup_auto = NavigationOrigin::NewWindow {
            is_user_initiated: false,
        };
        let popup_user = NavigationOrigin::NewWindow {
            is_user_initiated: true,
        };
        assert!(validate_navigation(Some(public), "https://docs.rs", popup_auto).is_err());
        assert!(validate_navigation(Some(public), "https://docs.rs", popup_user).is_ok());
        assert!(validate_navigation(Some(public), loopback, popup_user).is_err());
        assert!(validate_navigation(Some(public), private, popup_user).is_err());
        assert!(validate_navigation(Some(public), local_html, popup_user).is_err());
        assert!(validate_navigation(Some(public), "about:blank", popup_user).is_err());
        assert!(
            validate_navigation(Some(loopback), "http://localhost:3000/sub", popup_user).is_ok()
        );
        assert!(
            validate_navigation(
                Some(local_html),
                "file:///D:/code/yi-code/sub.html",
                popup_user
            )
            .is_ok()
        );
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::{SideTab, Workspace};

    #[gpui::test]
    fn browser_surface_hides_while_right_activity_popovers_are_open(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let unavailable_dir = temp.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.error = None;
            ws.panels.open = true;
            ws.panels.select(SideTab::Browser);
            ws
        });

        workspace.update_in(cx, |ws, w, cx| {
            assert!(ws.browser_surface_allowed(1.0));

            ws.set_browser_overlay_open("sidebar-quota", true, w, cx);
            assert!(!ws.browser_surface_allowed(1.0));

            ws.set_browser_overlay_open("operation-notices", true, w, cx);
            assert!(!ws.browser_surface_allowed(1.0));

            ws.set_browser_overlay_open("sidebar-quota", false, w, cx);
            assert!(!ws.browser_surface_allowed(1.0));

            ws.set_browser_overlay_open("operation-notices", false, w, cx);
            assert!(ws.browser_surface_allowed(1.0));
        });
    }
}
