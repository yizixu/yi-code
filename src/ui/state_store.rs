use crate::{editors::EditorKind, shells::TerminalShell};
use anyhow::{Context, Result};
use gpui::{Bounds, Pixels, Point, WindowBounds, px, size};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
};
use yi_session::i18n::t;

const FILE_NAME: &str = "ui_state.json";
const MIN_WINDOW_WIDTH: f32 = 880.;
const MIN_WINDOW_HEIGHT: f32 = 560.;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedWindowBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

impl SavedWindowBounds {
    pub(crate) fn from_gpui(bounds: WindowBounds, previous: Option<Self>) -> Option<Self> {
        let (rect, maximized) = match bounds {
            WindowBounds::Windowed(rect) => (rect, false),
            WindowBounds::Maximized(rect) | WindowBounds::Fullscreen(rect) => (rect, true),
        };
        let x = f32::from(rect.origin.x);
        let y = f32::from(rect.origin.y);
        let width = f32::from(rect.size.width);
        let height = f32::from(rect.size.height);
        if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
            return previous;
        }
        if width < 200. || height < 200. {
            // Minimized or degenerate window geometry on Windows reports tiny/negative bounds.
            return previous;
        }
        if maximized && let Some(prev) = previous.filter(|p| !p.maximized) {
            return Some(Self {
                maximized: true,
                ..prev
            });
        }
        Some(Self {
            x,
            y,
            width: width.max(MIN_WINDOW_WIDTH),
            height: height.max(MIN_WINDOW_HEIGHT),
            maximized,
        })
    }

    pub(crate) fn resolve(
        saved: Option<Self>,
        displays: &[Bounds<Pixels>],
        fallback: Bounds<Pixels>,
    ) -> WindowBounds {
        let Some(saved) = saved else {
            return WindowBounds::Windowed(fallback);
        };
        let width = saved.width.clamp(MIN_WINDOW_WIDTH, 3840.);
        let height = saved.height.clamp(MIN_WINDOW_HEIGHT, 2160.);
        let rect = Bounds::new(
            Point::new(px(saved.x), px(saved.y)),
            size(px(width), px(height)),
        );
        let visible = displays.is_empty() || displays.iter().any(|d| titlebar_visible(rect, *d));
        let bounds = if visible {
            rect
        } else {
            Bounds::new(
                Point::new(
                    fallback.origin.x + (fallback.size.width - px(width)) * 0.5,
                    fallback.origin.y + (fallback.size.height - px(height)) * 0.5,
                ),
                size(px(width), px(height)),
            )
        };
        if saved.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }
    }
}

fn titlebar_visible(window: Bounds<Pixels>, display: Bounds<Pixels>) -> bool {
    let title_bottom = window.origin.y + px(56.);
    let min_x = window.origin.x + px(80.);
    let max_x = window.origin.x + window.size.width - px(80.);
    let d_right = display.origin.x + display.size.width;
    let d_bottom = display.origin.y + display.size.height;
    max_x > display.origin.x
        && min_x < d_right
        && title_bottom > display.origin.y
        && window.origin.y < d_bottom - px(40.)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CachedModelChoice {
    pub value: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_fast: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedTerminalTab {
    pub worker_id: uuid::Uuid,
    pub title: String,
    #[serde(default)]
    pub shell: TerminalShell,
    #[serde(default)]
    pub shell_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_id: Option<uuid::Uuid>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedTerminalGroup {
    pub tabs: Vec<SavedTerminalTab>,
    #[serde(default)]
    pub active: usize,
    #[serde(default)]
    pub next_index: usize,
}

fn default_browser_zoom() -> f64 {
    1.0
}

fn is_default_browser_zoom(zoom: &f64) -> bool {
    (*zoom - 1.0).abs() < 1e-4
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedBrowserTab {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(
        default = "default_browser_zoom",
        skip_serializing_if = "is_default_browser_zoom"
    )]
    pub zoom: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedBrowserGroup {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tabs: Vec<SavedBrowserTab>,
    #[serde(default)]
    pub active: usize,
}

impl SavedBrowserGroup {
    pub(crate) fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedBrowserBookmark {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedBrowserState {
    #[serde(default, skip_serializing_if = "SavedBrowserGroup::is_empty")]
    pub global: SavedBrowserGroup,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workspaces: BTreeMap<PathBuf, SavedBrowserGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bookmarks: Vec<SavedBrowserBookmark>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<SavedBrowserBookmark>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub show_bookmarks_bar: bool,
}

impl SavedBrowserState {
    pub(crate) fn is_empty(&self) -> bool {
        self.global.is_empty()
            && self.workspaces.is_empty()
            && self.bookmarks.is_empty()
            && self.history.is_empty()
            && !self.show_bookmarks_bar
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NavSection {
    #[default]
    Projects,
    Conversations,
    BotsAndGroups,
    Schedules,
}

impl NavSection {
    pub(crate) fn is_spaces(self) -> bool {
        !matches!(self, Self::Schedules)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct CachedProviderQuota {
    pub status: crate::providers::Status,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct UiState {
    #[serde(default)]
    pub active_nav: NavSection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_bounds: Option<SavedWindowBounds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_editor: Option<EditorKind>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub expanded_projects: BTreeSet<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub drafts: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub group_drafts: BTreeMap<uuid::Uuid, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unread_group_mentions: BTreeSet<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub closed_group_tabs: BTreeSet<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pinned_sessions: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pinned_groups: BTreeSet<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bots_collapsed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scratch_collapsed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub projects_collapsed: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub background_sessions: BTreeMap<String, uuid::Uuid>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub background_terminals: BTreeMap<PathBuf, SavedTerminalGroup>,
    #[serde(default, skip_serializing_if = "SavedBrowserState::is_empty")]
    pub browser: SavedBrowserState,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub known_models: BTreeMap<String, Vec<CachedModelChoice>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_quotas: BTreeMap<String, CachedProviderQuota>,
}

impl UiState {
    pub(crate) fn path(dir: &Path) -> PathBuf {
        dir.join(FILE_NAME)
    }

    pub(crate) fn load(dir: &Path) -> Self {
        let path = Self::path(dir);
        if !path.try_exists().unwrap_or(false) {
            return Self::default();
        }
        crate::command::read_json(&path).unwrap_or_default()
    }

    pub(crate) fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let path = Self::path(dir);
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(file.as_file_mut(), self)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(&path)
            .context(t("Failed to write UI state", "无法写入界面状态"))?;
        Ok(())
    }

    pub(crate) fn set_draft(&mut self, slug: &str, text: &str) -> bool {
        if text.trim().is_empty() {
            self.drafts.remove(slug).is_some()
        } else if self.drafts.get(slug).map(String::as_str) == Some(text) {
            false
        } else {
            self.drafts.insert(slug.to_owned(), text.to_owned());
            true
        }
    }

    pub(crate) fn set_known_models(
        &mut self,
        provider_key: &str,
        choices: Vec<CachedModelChoice>,
    ) -> bool {
        if choices.is_empty() {
            return false;
        }
        if self.known_models.get(provider_key) == Some(&choices) {
            return false;
        }
        self.known_models.insert(provider_key.to_owned(), choices);
        true
    }

    pub(crate) fn set_provider_quota(
        &mut self,
        agent_name: &str,
        snapshot: Option<CachedProviderQuota>,
    ) -> bool {
        match snapshot {
            Some(entry) => {
                if self.provider_quotas.get(agent_name) == Some(&entry) {
                    return false;
                }
                self.provider_quotas.insert(agent_name.to_owned(), entry);
                true
            }
            None => self.provider_quotas.remove(agent_name).is_some(),
        }
    }
}

pub(crate) fn initial_window_bounds(
    dir: &Path,
    displays: &[Bounds<Pixels>],
    fallback: Bounds<Pixels>,
) -> WindowBounds {
    let state = UiState::load(dir);
    SavedWindowBounds::resolve(state.window_bounds, displays, fallback)
}

#[cfg(test)]
mod tests {
    use super::{
        EditorKind, SavedTerminalGroup, SavedTerminalTab, SavedWindowBounds, TerminalShell, UiState,
    };
    use gpui::{Bounds, Point, WindowBounds, px, size};
    use std::path::PathBuf;

    #[test]
    fn roundtrips_ui_state_and_prunes_empty_drafts() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = UiState {
            active_nav: super::NavSection::BotsAndGroups,
            window_bounds: Some(SavedWindowBounds {
                x: 120.,
                y: 80.,
                width: 1320.,
                height: 840.,
                maximized: false,
            }),
            last_editor: Some(EditorKind::Cursor),
            ..UiState::default()
        };
        state
            .expanded_projects
            .insert(PathBuf::from(r"D:\code\yi-code"));
        assert!(state.set_draft("chat-1", "写一半的草稿"));
        assert!(!state.set_draft("chat-1", "写一半的草稿"));
        assert!(!state.set_draft("chat-2", "   "));
        assert!(state.set_draft("chat-2", "临时草稿"));
        assert!(state.set_draft("chat-2", "   "));
        assert!(!state.drafts.contains_key("chat-2"));

        state.save(temp.path()).unwrap();
        let loaded = UiState::load(temp.path());
        assert_eq!(loaded, state);

        let mut cleared = loaded;
        assert!(cleared.set_draft("chat-1", ""));
        assert!(cleared.drafts.is_empty());
    }

    #[test]
    fn resolves_saved_window_bounds_and_recovers_offscreen_windows() {
        let display = Bounds::new(Point::new(px(0.), px(0.)), size(px(1920.), px(1080.)));
        let fallback = Bounds::new(Point::new(px(370.), px(160.)), size(px(1180.), px(760.)));

        let on_screen = SavedWindowBounds {
            x: 100.,
            y: 60.,
            width: 1280.,
            height: 800.,
            maximized: false,
        };
        assert_eq!(
            SavedWindowBounds::resolve(Some(on_screen), &[display], fallback),
            WindowBounds::Windowed(Bounds::new(
                Point::new(px(100.), px(60.)),
                size(px(1280.), px(800.)),
            ))
        );

        let maximized = SavedWindowBounds {
            maximized: true,
            ..on_screen
        };
        assert!(matches!(
            SavedWindowBounds::resolve(Some(maximized), &[display], fallback),
            WindowBounds::Maximized(_)
        ));

        // Disconnected second monitor -> falls back onto primary display while keeping size.
        let off_screen = SavedWindowBounds {
            x: 3200.,
            y: 200.,
            width: 1200.,
            height: 780.,
            maximized: false,
        };
        let resolved = SavedWindowBounds::resolve(Some(off_screen), &[display], fallback);
        let WindowBounds::Windowed(rect) = resolved else {
            panic!("expected windowed bounds");
        };
        assert!(rect.origin.x >= px(0.) && rect.origin.x < px(1920.));
        assert_eq!(rect.size, size(px(1200.), px(780.)));
    }

    #[test]
    fn preserves_windowed_geometry_when_maximized_or_minimized() {
        let prev = SavedWindowBounds {
            x: 140.,
            y: 90.,
            width: 1260.,
            height: 820.,
            maximized: false,
        };
        let max_bounds = WindowBounds::Maximized(Bounds::new(
            Point::new(px(0.), px(0.)),
            size(px(1920.), px(1040.)),
        ));
        let saved = SavedWindowBounds::from_gpui(max_bounds, Some(prev)).unwrap();
        assert!(saved.maximized);
        assert_eq!(
            (saved.x, saved.y, saved.width, saved.height),
            (140., 90., 1260., 820.)
        );

        // Minimized Windows bounds (~160x28) must not overwrite valid saved geometry.
        let tiny = WindowBounds::Windowed(Bounds::new(
            Point::new(px(-32000.), px(-32000.)),
            size(px(160.), px(28.)),
        ));
        assert_eq!(SavedWindowBounds::from_gpui(tiny, Some(prev)), Some(prev));
    }

    #[test]
    fn background_terminals_persist_and_restore() {
        let dir = tempfile::tempdir().unwrap();
        let work_dir = PathBuf::from(r"D:\code\sample");
        let worker_id = uuid::Uuid::new_v4();
        let mut state = UiState::default();
        state.background_terminals.insert(
            work_dir.clone(),
            SavedTerminalGroup {
                tabs: vec![SavedTerminalTab {
                    worker_id,
                    title: "PowerShell 7".into(),
                    shell: TerminalShell::Pwsh,
                    shell_name: "PowerShell 7".into(),
                    script_id: Some(uuid::Uuid::new_v4()),
                }],
                active: 0,
                next_index: 2,
            },
        );
        state.save(dir.path()).unwrap();

        let restored = UiState::load(dir.path());
        assert_eq!(restored.background_terminals, state.background_terminals);
    }

    #[test]
    fn provider_quota_snapshots_persist_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::DateTime::from_timestamp(1_765_000_000, 0).unwrap();
        let snapshot = super::CachedProviderQuota {
            status: crate::providers::Status {
                installation: crate::providers::Installation::Managed,
                version: Some("0.179.0".into()),
                signed_in: Some(true),
                identity: Some(crate::providers::Identity::Email("dev@example.com".into())),
                plan: Some("ChatGPT Plus".into()),
                groups: vec![crate::providers::QuotaGroup {
                    name: "通用额度".into(),
                    windows: vec![crate::providers::Quota {
                        label: "5 小时".into(),
                        remaining: 72.5,
                        resets_at: Some(now + chrono::Duration::hours(2)),
                    }],
                }],
                quota_note: None,
                credits: None,
                reset_credits: 1,
                resets: Vec::new(),
            },
            updated_at: now,
        };

        let mut state = UiState::default();
        assert!(state.set_provider_quota("Codex", Some(snapshot.clone())));
        assert!(!state.set_provider_quota("Codex", Some(snapshot.clone())));
        state.save(dir.path()).unwrap();

        let mut restored = UiState::load(dir.path());
        assert_eq!(restored.provider_quotas.get("Codex"), Some(&snapshot));
        assert!(restored.set_provider_quota("Codex", None));
        assert!(!restored.set_provider_quota("Codex", None));
    }

    #[test]
    fn browser_tabs_bookmarks_and_history_persist_and_restore() {
        let dir = tempfile::tempdir().unwrap();
        let work_dir = PathBuf::from(r"D:\code\yi-code");
        let mut state = UiState::default();
        state.browser.show_bookmarks_bar = true;
        state.browser.global = super::SavedBrowserGroup {
            tabs: vec![super::SavedBrowserTab {
                url: "https://example.com".into(),
                title: "Example".into(),
                zoom: 1.25,
            }],
            active: 0,
        };
        state.browser.workspaces.insert(
            work_dir,
            super::SavedBrowserGroup {
                tabs: vec![
                    super::SavedBrowserTab {
                        url: "http://localhost:5173".into(),
                        title: "Vite App".into(),
                        zoom: 1.0,
                    },
                    super::SavedBrowserTab {
                        url: String::new(),
                        title: String::new(),
                        zoom: 1.0,
                    },
                ],
                active: 1,
            },
        );
        state.browser.bookmarks.push(super::SavedBrowserBookmark {
            title: "Docs".into(),
            url: "https://docs.rs".into(),
        });
        state.browser.history.push(super::SavedBrowserBookmark {
            title: "Local".into(),
            url: "http://localhost:3000".into(),
        });
        state.save(dir.path()).unwrap();

        let restored = UiState::load(dir.path());
        assert_eq!(restored.browser, state.browser);
    }

    #[test]
    fn nav_section_is_spaces_and_unified_ui_state_roundtrips() {
        use super::NavSection;
        assert!(NavSection::Projects.is_spaces());
        assert!(NavSection::Conversations.is_spaces());
        assert!(NavSection::BotsAndGroups.is_spaces());
        assert!(!NavSection::Schedules.is_spaces());

        let dir = tempfile::tempdir().unwrap();
        let default_state = UiState::default();
        let default_json = serde_json::to_value(&default_state).unwrap();
        assert!(default_json.get("closed_group_tabs").is_none());
        assert!(default_json.get("bots_collapsed").is_none());
        assert!(default_json.get("scratch_collapsed").is_none());
        assert!(default_json.get("projects_collapsed").is_none());

        let group_id = uuid::Uuid::new_v4();
        let mut state = UiState::default();
        state.closed_group_tabs.insert(group_id);
        state.bots_collapsed = true;
        state.scratch_collapsed = true;
        state.projects_collapsed = true;
        state.save(dir.path()).unwrap();

        let restored = UiState::load(dir.path());
        assert!(restored.closed_group_tabs.contains(&group_id));
        assert!(restored.bots_collapsed);
        assert!(restored.scratch_collapsed);
        assert!(restored.projects_collapsed);
    }
}
