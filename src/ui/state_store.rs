use crate::editors::EditorKind;
use anyhow::{Context, Result};
use gpui::{Bounds, Pixels, Point, WindowBounds, px, size};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
};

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
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct UiState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_bounds: Option<SavedWindowBounds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_editor: Option<EditorKind>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub expanded_projects: BTreeSet<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub drafts: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub known_models: BTreeMap<String, Vec<CachedModelChoice>>,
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
        file.persist(&path).context("无法写入界面状态")?;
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
    use super::{EditorKind, SavedWindowBounds, UiState};
    use gpui::{Bounds, Point, WindowBounds, px, size};
    use std::path::PathBuf;

    #[test]
    fn roundtrips_ui_state_and_prunes_empty_drafts() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = UiState {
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
}
