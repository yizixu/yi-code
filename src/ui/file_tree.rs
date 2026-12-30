use super::{
    file_preview::{AnnotateSelection, FilePreview, OpenImagePreview, OpenPreview},
    *,
};
use crate::{attachment::ContextAttachment, file_preview};
use gpui::component::{
    menu::{ContextMenuExt, PopupMenu},
    scroll::{ScrollableElement, ScrollableMask},
};
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::{collections::HashMap, fs, ops::Range, path::Path};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

#[derive(Clone)]
struct Entry {
    path: Arc<Path>,
    name: SharedString,
    directory: bool,
    is_dir: bool,
}

#[derive(Default)]
struct Directory {
    entries: Option<Result<Vec<Entry>, String>>,
    task: Option<Task<()>>,
}

enum FileRow {
    Entry(Entry),
    Status(SharedString),
}

struct PreviewTab {
    id: u64,
    path: Arc<Path>,
    preview: Entity<FilePreview>,
}

#[derive(Default, PartialEq, Eq)]
struct FilePreviewTabReveal {
    active_id: Option<u64>,
    active_index: Option<usize>,
    tab_count: usize,
    viewport_px: i32,
    epoch: u64,
}

pub(super) enum FileTreeEvent {
    ToggleExpand,
    OpenImagePreview(acp_chat::ImagePreview),
    AnnotateSelection {
        preview: WeakEntity<FilePreview>,
        context: ContextAttachment,
        comment: String,
        screenshot_png: Option<Vec<u8>>,
    },
}

impl EventEmitter<FileTreeEvent> for FileTree {}

impl Workspace {
    pub(super) fn ensure_files_tree(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<FileTree>> {
        let root = self.view.work_dir.clone()?;
        let expanded = self.is_right_sidebar_expanded();
        let files = self.panels.files.get_or_insert_with(|| {
            let tree = cx.new(|cx| {
                let mut tree = FileTree::new(root, cx);
                tree.panel_expanded = expanded;
                tree
            });
            cx.subscribe_in(&tree, window, |s, _, event, w, cx| match event {
                FileTreeEvent::ToggleExpand => {
                    s.click(Click::ToggleRightSidebarExpand, w, cx);
                }
                FileTreeEvent::OpenImagePreview(modal) => {
                    s.click(Click::OpenImagePreview(modal.clone()), w, cx);
                }
                FileTreeEvent::AnnotateSelection {
                    preview,
                    context,
                    comment,
                    screenshot_png,
                } => match s.insert_context_annotation_into_composer(
                    context.clone(),
                    comment.clone(),
                    screenshot_png.clone(),
                    w,
                    cx,
                ) {
                    Ok(message) => {
                        let _ = preview.update(cx, |p, cx| p.finish_annotation(w, cx));
                        s.push_notice(notices::NoticeLevel::Success, message, cx);
                    }
                    Err(reason) => {
                        s.push_notice(notices::NoticeLevel::Warning, reason, cx);
                    }
                },
            })
            .detach();
            tree
        });
        Some(files.clone())
    }
}

pub(super) struct FileTree {
    root: Arc<Path>,
    directories: HashMap<Arc<Path>, Directory>,
    expanded: HashSet<Arc<Path>>,
    pub(super) panel_expanded: bool,
    panel_visible: bool,
    rows: Vec<(usize, FileRow)>,
    scroll: UniformListScrollHandle,
    tab_scroll: ScrollHandle,
    tab_reveal: FilePreviewTabReveal,
    tab_reveal_epoch: u64,
    next_preview_id: u64,
    previews: Vec<PreviewTab>,
    active_preview: Option<u64>,
    last_selected: Option<Arc<Path>>,
}

#[derive(Default)]
struct PendingFileCopy(Option<Task<()>>);

impl Global for PendingFileCopy {}

impl FileTree {
    pub(super) fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut tree = Self {
            root: root.into(),
            directories: HashMap::new(),
            expanded: HashSet::new(),
            panel_expanded: false,
            panel_visible: true,
            rows: Vec::new(),
            scroll: UniformListScrollHandle::default(),
            tab_scroll: ScrollHandle::new(),
            tab_reveal: FilePreviewTabReveal::default(),
            tab_reveal_epoch: 0,
            next_preview_id: 1,
            previews: Vec::new(),
            active_preview: None,
            last_selected: None,
        };
        tree.load(tree.root.clone(), cx);
        tree.rebuild_rows();
        tree
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<_> = self.directories.keys().cloned().collect();
        for path in paths {
            self.load(path, cx);
        }
        for tab in &self.previews {
            tab.preview.update(cx, |preview, cx| {
                if !preview.is_dirty() {
                    preview.refresh(cx);
                }
            });
        }
    }

    fn refresh_directory(&mut self, path: Arc<Path>, cx: &mut Context<Self>) {
        if same_file_path(&path, &self.root) {
            self.refresh(cx);
            return;
        }
        let mut to_reload: Vec<Arc<Path>> = self
            .directories
            .keys()
            .filter(|dir| same_file_path(dir, &path) || dir.starts_with(&path))
            .cloned()
            .collect();
        if let Some(parent) = path.parent()
            && let Some(parent_key) = self
                .directories
                .keys()
                .find(|dir| same_file_path(dir, parent))
                .cloned()
            && !to_reload.iter().any(|p| same_file_path(p, &parent_key))
        {
            to_reload.push(parent_key);
        }
        if to_reload.is_empty() {
            self.load(self.root.clone(), cx);
            return;
        }
        for dir in to_reload {
            self.load(dir, cx);
        }
        for tab in &self.previews {
            if path_in_directory(&tab.path, &path) {
                tab.preview.update(cx, |preview, cx| {
                    if !preview.is_dirty() {
                        preview.refresh(cx);
                    }
                });
            }
        }
    }

    pub(super) fn request_tab_reveal(&mut self) {
        self.tab_reveal_epoch = self.tab_reveal_epoch.wrapping_add(1);
    }

    fn sync_preview_watchers(&self, cx: &mut Context<Self>) {
        let active_id = if self.panel_visible {
            self.active_preview
        } else {
            None
        };
        for tab in &self.previews {
            let active = active_id == Some(tab.id);
            tab.preview
                .update(cx, |preview, cx| preview.set_watch_active(active, cx));
        }
    }

    pub(super) fn check_active_preview(&self, cx: &mut Context<Self>) {
        if let Some(active_id) = self.active_preview
            && let Some(tab) = self.previews.iter().find(|tab| tab.id == active_id)
        {
            tab.preview
                .update(cx, |preview, cx| preview.check_for_changes(true, cx));
        }
    }

    pub(super) fn set_panel_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.panel_visible = visible;
        if !visible {
            self.pause_all_media(cx);
        }
        self.sync_preview_watchers(cx);
        if visible {
            self.check_active_preview(cx);
        }
    }

    pub(super) fn pause_all_media(&self, cx: &mut Context<Self>) {
        for tab in &self.previews {
            tab.preview
                .update(cx, |preview, cx| preview.pause_media(cx));
        }
    }

    fn pause_inactive_media(&self, cx: &mut Context<Self>) {
        for tab in &self.previews {
            if self.active_preview != Some(tab.id) {
                tab.preview
                    .update(cx, |preview, cx| preview.pause_media(cx));
            }
        }
    }

    pub(super) fn open_preview(
        &mut self,
        path: Arc<Path>,
        line: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        self.last_selected = Some(path.clone());
        if let Some(existing) = self
            .previews
            .iter()
            .find(|tab| same_file_path(&tab.path, &path))
        {
            let preview = existing.preview.clone();
            self.active_preview = Some(existing.id);
            self.pause_inactive_media(cx);
            self.sync_preview_watchers(cx);
            preview.update(cx, |preview, cx| {
                if let Some(line) = line {
                    preview.reveal_line(line, cx);
                }
                preview.check_for_changes(true, cx);
            });
            self.request_tab_reveal();
            cx.notify();
            return;
        }
        let id = self.next_preview_id;
        self.next_preview_id = self.next_preview_id.wrapping_add(1).max(1);
        let preview = cx.new(|cx| FilePreview::new(path.clone(), line, cx));
        cx.observe(&preview, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&preview, |tree, _, OpenPreview(path), cx| {
            tree.open_preview(path.as_path().into(), None, cx);
        })
        .detach();
        cx.subscribe(&preview, |_, _, OpenImagePreview(modal), cx| {
            cx.emit(FileTreeEvent::OpenImagePreview(modal.clone()));
        })
        .detach();
        cx.subscribe(&preview, |_, preview, event: &AnnotateSelection, cx| {
            cx.emit(FileTreeEvent::AnnotateSelection {
                preview: preview.downgrade(),
                context: event.context.clone(),
                comment: event.comment.clone(),
                screenshot_png: event.screenshot_png.clone(),
            });
        })
        .detach();
        self.previews.push(PreviewTab { id, path, preview });
        self.active_preview = Some(id);
        self.pause_inactive_media(cx);
        self.sync_preview_watchers(cx);
        self.request_tab_reveal();
        cx.notify();
    }

    fn select_preview_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.previews.iter().find(|tab| tab.id == id) {
            let path = tab.path.clone();
            let preview = tab.preview.clone();
            self.active_preview = Some(id);
            self.last_selected = Some(path);
            self.pause_inactive_media(cx);
            self.sync_preview_watchers(cx);
            preview.update(cx, |preview, cx| preview.check_for_changes(true, cx));
            self.request_tab_reveal();
            cx.notify();
        }
    }

    fn show_file_tree(&mut self, cx: &mut Context<Self>) {
        if self.active_preview.is_some() {
            self.active_preview = None;
            self.pause_all_media(cx);
            self.sync_preview_watchers(cx);
            cx.notify();
        }
    }

    fn close_preview_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(index) = self.previews.iter().position(|tab| tab.id == id) else {
            return;
        };
        let was_active = self.active_preview == Some(id);
        self.previews.remove(index);
        if was_active {
            self.active_preview = next_tab_after_close(&self.previews, index);
            if let Some(active_id) = self.active_preview
                && let Some(tab) = self.previews.iter().find(|tab| tab.id == active_id)
            {
                self.last_selected = Some(tab.path.clone());
            }
        }
        if self.previews.is_empty() {
            self.tab_scroll.set_offset(point(px(0.), px(0.)));
            self.tab_reveal = FilePreviewTabReveal::default();
        } else {
            self.request_tab_reveal();
        }
        self.sync_preview_watchers(cx);
        if was_active {
            self.check_active_preview(cx);
        }
        cx.notify();
    }

    fn close_other_preview_tabs(&mut self, keep_id: u64, cx: &mut Context<Self>) {
        if self.previews.len() <= 1 {
            return;
        }
        let prev_active = self.active_preview;
        self.previews.retain(|tab| tab.id == keep_id);
        if let Some(tab) = self.previews.first() {
            self.active_preview = Some(tab.id);
            self.last_selected = Some(tab.path.clone());
            self.request_tab_reveal();
        } else {
            self.active_preview = None;
        }
        self.sync_preview_watchers(cx);
        if prev_active != self.active_preview {
            self.check_active_preview(cx);
        }
        cx.notify();
    }

    fn close_all_preview_tabs(&mut self, cx: &mut Context<Self>) {
        if self.previews.is_empty() && self.active_preview.is_none() {
            return;
        }
        self.previews.clear();
        self.active_preview = None;
        self.tab_scroll.set_offset(point(px(0.), px(0.)));
        self.tab_reveal = FilePreviewTabReveal::default();
        cx.notify();
    }

    fn load(&mut self, path: Arc<Path>, cx: &mut Context<Self>) {
        let read = cx.background_executor().spawn({
            let path = path.clone();
            async move {
                read_entries(&path)
                    .map_err(|err| tf!("Unable to read directory ({err})", "无法读取目录（{err}）"))
            }
        });
        let directory = self.directories.entry(path.clone()).or_default();
        directory.task = Some(cx.spawn(async move |this, cx| {
            let entries = read.await;
            let _ = this.update(cx, |tree, cx| {
                if let Some(directory) = tree.directories.get_mut(&path) {
                    directory.entries = Some(entries);
                    tree.rebuild_rows();
                    cx.notify();
                }
            });
        }));
    }

    fn toggle(&mut self, path: Arc<Path>, cx: &mut Context<Self>) {
        if self.expanded.remove(&path) {
            self.directories.remove(&path);
        } else {
            self.expanded.insert(path.clone());
            self.load(path, cx);
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn rebuild_rows(&mut self) {
        let mut rows = std::mem::take(&mut self.rows);
        rows.clear();
        self.append_rows(&self.root, 0, &mut rows);
        self.rows = rows;
    }

    fn append_rows(&self, path: &Path, depth: usize, rows: &mut Vec<(usize, FileRow)>) {
        let status = match self
            .directories
            .get(path)
            .and_then(|dir| dir.entries.as_ref())
        {
            Some(Ok(entries)) if !entries.is_empty() => {
                for entry in entries {
                    rows.push((depth, FileRow::Entry(entry.clone())));
                    if entry.directory && self.expanded.contains(&entry.path) {
                        self.append_rows(&entry.path, depth + 1, rows);
                    }
                }
                return;
            }
            Some(Ok(_)) => t("Empty directory", "空目录").into(),
            Some(Err(error)) => SharedString::from(error.clone()),
            None => t("Loading directory...", "正在读取目录…").into(),
        };
        rows.push((depth, FileRow::Status(status)));
    }

    fn reorder_preview_slot(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if crate::store::move_vec_item(&mut self.previews, from, to) {
            self.request_tab_reveal();
            cx.notify();
        }
    }

    fn preview_tab_bar(
        &self,
        active_tab: Option<&PreviewTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::new(cx);
        let hover_bg = surfaces.over;
        let soft_fg = surfaces.soft;
        let active_id = active_tab.map(|tab| tab.id);
        let active_index =
            active_id.and_then(|id| self.previews.iter().position(|tab| tab.id == id));
        let viewing_tree = active_id.is_none();
        let tab_paths: Vec<&Path> = self.previews.iter().map(|t| t.path.as_ref()).collect();
        let tab_titles = preview_tab_titles(&tab_paths);
        let tab_count = self.previews.len();
        let tree_handle = cx.weak_entity();
        let reveal_epoch = self.tab_reveal_epoch;

        let mut tab_els = Vec::with_capacity(tab_count);
        for (tab_index, (tab, title)) in self.previews.iter().zip(tab_titles).enumerate() {
            let id = tab.id;
            let selected = active_id == Some(id);
            let tab_path = tab.path.clone();
            let menu_path = tab.path.clone();
            let menu_tree = tree_handle.clone();
            let motion =
                drag_sort::slot_motion(&drag_sort::SortListId::FilePreviews, tab_index, window, cx);
            let ghost = drag_sort::GhostSpec {
                label: SharedString::from(title.clone()),
                subtitle: None,
                icon: drag_sort::GhostIcon::Asset(IconName::FileText.into()),
                icon_color: Some(if selected {
                    cx.theme().ring
                } else {
                    surfaces.sub
                }),
                size: None,
                max_height: Some(px(32.)),
                radius: px(10.),
                compact: true,
                frosted: false,
            };
            let dirty = tab.preview.read(cx).is_dirty();
            let tab_el = row()
                .id(SharedString::from(format!("file-preview-tab-{id}")))
                .h(px(32.))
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
                        drag_sort::DragPreviewTab {
                            slot: tab_index,
                            spec: ghost,
                        },
                        |drag, _, _, cx| {
                            let mut spec = drag.spec.clone();
                            spec.size = drag_sort::begin_drag(
                                drag_sort::SortListId::FilePreviews,
                                drag_sort::SortAxis::Horizontal,
                                drag.slot,
                                cx,
                            );
                            drag_sort::DragGhost::spawn(spec, cx)
                        },
                    )
                })
                .tooltip(path_tooltip(&tab_path))
                .on_click(cx.listener(move |tree, _, _, cx| {
                    tree.select_preview_tab(id, cx);
                }))
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |tree, _, _, cx| {
                        cx.stop_propagation();
                        tree.close_preview_tab(id, cx);
                    }),
                )
                .context_menu(move |menu, _, _| {
                    let close_tree = menu_tree.clone();
                    let others_tree = menu_tree.clone();
                    let all_tree = menu_tree.clone();
                    let menu = menu
                        .item(
                            PopupMenuItem::new(t("Close Tab", "关闭标签"))
                                .icon(gpui::assets::IconName::X)
                                .on_click(move |_, _, cx| {
                                    let _ = close_tree.update(cx, |tree, cx| {
                                        tree.close_preview_tab(id, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(t("Close Other Tabs", "关闭其他标签"))
                                .icon(gpui::assets::IconName::CopyX)
                                .disabled(tab_count <= 1)
                                .on_click(move |_, _, cx| {
                                    let _ = others_tree.update(cx, |tree, cx| {
                                        tree.close_other_preview_tabs(id, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(t("Close All Tabs", "关闭全部标签"))
                                .icon(gpui::assets::IconName::SquareX)
                                .on_click(move |_, _, cx| {
                                    let _ = all_tree.update(cx, |tree, cx| {
                                        tree.close_all_preview_tabs(cx);
                                    });
                                }),
                        )
                        .separator();
                    file_menu(menu, &menu_path)
                })
                .child(
                    Icon::new(IconName::FileText)
                        .with_size(px(14.))
                        .flex_shrink_0()
                        .text_color(if selected {
                            cx.theme().ring
                        } else {
                            surfaces.sub
                        }),
                )
                .child(div().whitespace_nowrap().child(title))
                .when(dirty, |d| {
                    d.child(
                        div()
                            .size(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(cx.theme().ring),
                    )
                })
                .child(
                    Button::new(SharedString::from(format!("close-file-preview-tab-{id}")))
                        .ghost()
                        .xsmall()
                        .size(px(18.))
                        .rounded(px(4.))
                        .icon(
                            Icon::new(IconName::Close)
                                .with_size(px(11.))
                                .text_color(surfaces.mut_fg),
                        )
                        .tooltip(t("Close this preview tab", "关闭此预览标签"))
                        .accessibility_label(t("Close this preview tab", "关闭此预览标签"))
                        .on_click(cx.listener(move |tree, _, _, cx| {
                            cx.stop_propagation();
                            tree.close_preview_tab(id, cx);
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

        row()
            .h(STRIP_HEIGHT)
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .gap_1p5()
            .px(px(8.))
            .border_b_1()
            .border_color(surfaces.line)
            .on_children_prepainted(cx.processor(move |tree, _, window, cx| {
                let viewport_px = f32::from(tree.tab_scroll.bounds().size.width).round() as i32;
                let current = FilePreviewTabReveal {
                    active_id,
                    active_index,
                    tab_count,
                    viewport_px,
                    epoch: reveal_epoch,
                };
                if tree.tab_reveal != current {
                    let mut redraw = false;
                    let settled = if let Some(index) = active_index {
                        match scroll_edges::reveal_horizontal_tab(&tree.tab_scroll, index) {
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
                        tree.tab_reveal = current;
                    }
                    if redraw {
                        let view = cx.entity_id();
                        window.on_next_frame(move |_, cx| cx.notify(view));
                    }
                }
            }))
            .child(
                Button::new("back-to-file-tree")
                    .ghost()
                    .small()
                    .size(px(30.))
                    .flex_shrink_0()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if viewing_tree {
                        surfaces.accent_edge
                    } else {
                        transparent_black()
                    })
                    .when(viewing_tree, |b| b.bg(surfaces.tint))
                    .icon(
                        Icon::new(gpui::assets::IconName::FolderTree)
                            .with_size(px(15.))
                            .text_color(if viewing_tree {
                                cx.theme().ring
                            } else {
                                surfaces.sub
                            }),
                    )
                    .tooltip(if viewing_tree {
                        t("File List", "文件列表")
                    } else {
                        t("Back to File List", "返回文件列表")
                    })
                    .accessibility_label(t("File List", "文件列表"))
                    .on_click(cx.listener(|tree, _, _, cx| tree.show_file_tree(cx))),
            )
            .child(
                row()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child({
                        let preview_scroll = self.tab_scroll.clone();
                        row()
                            .on_children_prepainted(move |_, _, cx| {
                                drag_sort::record_scroll_layout(
                                    drag_sort::SortListId::FilePreviews,
                                    drag_sort::SortAxis::Horizontal,
                                    &preview_scroll,
                                    tab_count,
                                    cx,
                                );
                            })
                            .id("file-preview-tab-strip")
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .overflow_x_scroll()
                            .track_scroll(&self.tab_scroll)
                            .when(tab_count > 1, |r| {
                                r.on_drag_move(cx.listener(
                                    |_, event: &DragMoveEvent<drag_sort::DragPreviewTab>, _, cx| {
                                        if drag_sort::update_pointer(
                                            &drag_sort::SortListId::FilePreviews,
                                            event.event.position,
                                            None,
                                            cx,
                                        ) {
                                            cx.notify();
                                        }
                                    },
                                ))
                                .can_drop(|drag, _, _| {
                                    drag.downcast_ref::<drag_sort::DragPreviewTab>().is_some()
                                })
                                .on_drop(cx.listener(
                                    |tree, _: &drag_sort::DragPreviewTab, _, cx| {
                                        if let Some((from, to)) = drag_sort::take_drop(
                                            &drag_sort::SortListId::FilePreviews,
                                            cx,
                                        ) && from != to
                                        {
                                            tree.reorder_preview_slot(from, to, cx);
                                        }
                                    },
                                ))
                            })
                            .children(tab_els)
                    })
                    .child(ScrollableMask::vertical_wheel(&self.tab_scroll)),
            )
            .when_some(active_tab, |r, tab| {
                let path = tab.path.clone();
                let preview = tab.preview.downgrade();
                r.children(FilePreview::save_buttons(&tab.preview, cx))
                    .children(FilePreview::view_mode_button(&tab.preview, cx))
                    .child(
                        Button::new("preview-file-menu")
                            .ghost()
                            .small()
                            .size(px(30.))
                            .flex_shrink_0()
                            .rounded(px(8.))
                            .icon(gpui::assets::IconName::Ellipsis)
                            .tooltip(t("File Actions", "文件操作"))
                            .accessibility_label(t("File Actions", "文件操作"))
                            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                let preview = preview.clone();
                                let menu = menu
                                    .item(
                                        PopupMenuItem::new(t("Reload", "重新加载"))
                                            .icon(gpui::assets::IconName::RotateCcw)
                                            .on_click(move |_, _, cx| {
                                                let _ = preview.update(cx, |view, cx| {
                                                    view.revert(cx);
                                                });
                                            }),
                                    )
                                    .separator();
                                file_menu(menu, &path)
                            }),
                    )
            })
            .child(
                side_panels::render_panel_expand_button(
                    "file-preview-panel-expand",
                    self.panel_expanded,
                    30.,
                    8.,
                    &surfaces,
                    cx,
                )
                .on_click(cx.listener(|_, _, _, cx| {
                    cx.emit(FileTreeEvent::ToggleExpand);
                })),
            )
    }

    fn render_preview(&self, tab: &PreviewTab, window: &mut Window, cx: &mut Context<Self>) -> Div {
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(self.preview_tab_bar(Some(tab), window, cx))
            .child(tab.preview.clone())
    }
}

impl Render for FileTree {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(active_id) = self.active_preview
            && let Some(tab) = self.previews.iter().find(|tab| tab.id == active_id)
        {
            return self.render_preview(tab, window, cx);
        }
        let path = dunce::simplified(&self.root);
        let root_path = self.root.clone();
        let root_tree = cx.weak_entity();
        let title = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        let list = uniform_list(
            "file-tree-list",
            self.rows.len(),
            cx.processor(|tree, range: Range<usize>, _, cx| {
                range.map(|i| tree.render_row(i, cx)).collect()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full()
        .min_h_0()
        .min_w_0();

        let surfaces = Surfaces::new(cx);
        let show_root_expand = self.previews.is_empty();
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .pb_1()
            .when(!self.previews.is_empty(), |d| {
                d.child(self.preview_tab_bar(None, window, cx))
            })
            .child(
                row()
                    .id("file-tree-root")
                    .flex_shrink_0()
                    .px_3p5()
                    .pt_3()
                    .pb_2()
                    .gap_2()
                    .tooltip(path_tooltip(path))
                    .context_menu(move |menu, _, _| {
                        folder_menu(menu, &root_path, None, Some(root_tree.clone()))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.into_owned()),
                    )
                    .child(
                        Icon::new(gpui::assets::IconName::FolderTree)
                            .with_size(px(15.))
                            .text_color(cx.theme().ring),
                    )
                    .when(show_root_expand, |r| {
                        r.child(
                            side_panels::render_panel_expand_button(
                                "file-tree-panel-expand",
                                self.panel_expanded,
                                26.,
                                7.,
                                &surfaces,
                                cx,
                            )
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(FileTreeEvent::ToggleExpand);
                            })),
                        )
                    }),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

impl FileTree {
    fn render_row(&self, i: usize, cx: &Context<Self>) -> Div {
        let (depth, item) = &self.rows[i];
        let container = div().w_full().h(px(28.)).px_2();
        let indent = px(4. + 12. * (*depth).min(10) as f32);
        let entry = match item {
            FileRow::Entry(entry) => entry,
            FileRow::Status(message) => {
                let tip = message.clone();
                return container.child(
                    row()
                        .id(("file-tree-status", i))
                        .h_full()
                        .pl(indent + px(19.))
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .child(hint(message.clone(), cx).truncate()),
                );
            }
        };
        let surfaces = Surfaces::new(cx);
        let expanded = self.expanded.contains(&entry.path);
        let selected = !entry.directory && self.last_selected.as_ref() == Some(&entry.path);
        let icon = match (entry.directory, expanded) {
            (true, true) => IconName::FolderOpen,
            (true, false) => IconName::Folder,
            (false, _) => IconName::FileText,
        };
        let icon_color = if selected || (entry.directory && expanded) {
            cx.theme().ring
        } else {
            cx.theme().muted_foreground
        };
        let disclosure = if expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let content = row()
            .w_full()
            .min_w_0()
            .pl(indent)
            .pr_2()
            .gap_1()
            .child(
                div()
                    .size(px(14.))
                    .flex_shrink_0()
                    .when(entry.directory, |d| {
                        d.child(
                            Icon::new(disclosure)
                                .with_size(px(14.))
                                .text_color(cx.theme().muted_foreground),
                        )
                    }),
            )
            .child(
                Icon::new(icon)
                    .small()
                    .flex_shrink_0()
                    .text_color(icon_color),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .ml_1()
                    .text_sm()
                    .when(selected, |d| {
                        d.font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                    })
                    .child(entry.name.clone()),
            );

        let path = entry.path.clone();
        let directory = entry.directory;
        let is_dir = entry.is_dir;
        let tree_handle = cx.weak_entity();
        let menu_id = SharedString::from(format!("file-tree-entry:{}", path.display()));
        let button = Button::new(ElementId::from(path.clone()))
            .ghost()
            .w_full()
            .h_full()
            .px_0()
            .rounded(px(7.))
            .cursor_pointer()
            .border_1()
            .border_color(if selected {
                surfaces.accent_edge
            } else {
                transparent_black()
            })
            .when(selected, |b| b.bg(surfaces.tint))
            .accessibility_label(entry.name.clone())
            .tooltip(dunce::simplified(&path).display().to_string())
            .child(content)
            .on_click(cx.listener({
                let path = path.clone();
                move |tree, _, _, cx| {
                    if directory {
                        tree.toggle(path.clone(), cx);
                    } else {
                        tree.open_preview(path.clone(), None, cx);
                    }
                }
            }));
        container.child(div().id(menu_id).size_full().child(button).context_menu(
            move |menu, _, _| {
                if is_dir {
                    folder_menu(
                        menu,
                        &path,
                        directory.then_some(expanded),
                        Some(tree_handle.clone()),
                    )
                } else {
                    file_menu(menu, &path)
                }
            },
        ))
    }
}

pub(super) fn folder_menu(
    mut menu: PopupMenu,
    path: &Arc<Path>,
    expanded: Option<bool>,
    tree: Option<WeakEntity<FileTree>>,
) -> PopupMenu {
    if let Some(tree) = tree {
        if let Some(expanded) = expanded {
            let toggle_tree = tree.clone();
            let toggle_path = path.clone();
            menu = menu.item(
                PopupMenuItem::new(if expanded {
                    t("Collapse Folder", "折叠文件夹")
                } else {
                    t("Expand Folder", "展开文件夹")
                })
                .icon(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .on_click(move |_, _, cx| {
                    let _ = toggle_tree.update(cx, |tree, cx| {
                        tree.toggle(toggle_path.clone(), cx);
                    });
                }),
            );
        }
        let refresh_path = path.clone();
        menu = menu
            .item(
                PopupMenuItem::new(t("Refresh Directory", "刷新目录"))
                    .icon(gpui::assets::IconName::RotateCcw)
                    .on_click(move |_, _, cx| {
                        let _ = tree.update(cx, |tree, cx| {
                            tree.refresh_directory(refresh_path.clone(), cx);
                        });
                    }),
            )
            .separator();
    }
    let copy_folder_path = path.clone();
    let copy_path = dunce::simplified(path).display().to_string();
    let menu = menu
        .item(
            PopupMenuItem::new(t("Copy Folder", "复制文件夹"))
                .icon(IconName::Copy)
                .on_click(move |_, window, cx| {
                    let path = copy_folder_path.clone();
                    let read = cx
                        .background_executor()
                        .spawn(async move { file_preview::clipboard_file(&path) });
                    let copy = window.spawn(cx, async move |cx| {
                        let result = read.await;
                        let _ = cx.update(|_, cx| {
                            match result.and_then(|payload| {
                                file_preview::write_clipboard_payload(payload, cx)
                            }) {
                                Ok(()) => notices::push_global_notice(
                                    notices::NoticeLevel::Success,
                                    t("Folder copied to clipboard", "已复制文件夹到剪贴板"),
                                    cx,
                                ),
                                Err(err) => notices::push_global_notice(
                                    notices::NoticeLevel::Error,
                                    tf!(
                                        "Unable to copy folder ({err:#})",
                                        "无法复制文件夹（{err:#}）"
                                    ),
                                    cx,
                                ),
                            }
                        });
                    });
                    cx.default_global::<PendingFileCopy>().0 = Some(copy);
                }),
        )
        .item(
            PopupMenuItem::new(t("Copy Path", "复制路径"))
                .icon(gpui::assets::IconName::Link)
                .on_click(move |_, _, cx| {
                    cx.default_global::<PendingFileCopy>().0 = None;
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                    notices::push_global_notice(
                        notices::NoticeLevel::Success,
                        t("Path copied to clipboard", "已复制路径到剪贴板"),
                        cx,
                    );
                }),
        )
        .separator();
    shell_folder_items(menu, path)
}

pub(super) fn file_menu(menu: PopupMenu, path: &Arc<Path>) -> PopupMenu {
    let menu = if browser_pane::is_html_preview_file(path) {
        let preview_path = path.clone();
        menu.item(
            PopupMenuItem::new(t("Preview in Sidebar Browser", "在侧栏浏览器中预览"))
                .icon(gpui::assets::IconName::Globe)
                .on_click(move |_, window, cx| {
                    browser_pane::open_file_in_global_browser(&preview_path, window, cx);
                }),
        )
        .separator()
    } else {
        menu
    };
    let copies_file = file_preview::copies_as_file(path);
    let copy_label = if copies_file {
        t("Copy File", "复制文件")
    } else {
        t("Copy Content", "复制内容")
    };
    let content_path = path.clone();
    let copy_path = dunce::simplified(path).display().to_string();
    let menu = menu
        .item(
            PopupMenuItem::new(copy_label)
                .icon(IconName::Copy)
                .on_click(move |_, window, cx| {
                    let path = content_path.clone();
                    let read = cx
                        .background_executor()
                        .spawn(async move { file_preview::clipboard_contents(&path) });
                    let copy = window.spawn(cx, async move |cx| {
                        let result = read.await;
                        let copy_err = |err: anyhow::Error| {
                            if copies_file {
                                tf!("Unable to copy file ({err:#})", "无法复制文件（{err:#}）")
                            } else {
                                tf!(
                                    "Unable to copy content ({err:#})",
                                    "无法复制内容（{err:#}）"
                                )
                            }
                        };
                        let _ = cx.update(|_, cx| match result {
                            Ok(payload) => {
                                let copied_file =
                                    matches!(payload, file_preview::ClipboardPayload::File(_));
                                match file_preview::write_clipboard_payload(payload, cx) {
                                    Ok(()) => notices::push_global_notice(
                                        notices::NoticeLevel::Success,
                                        if copied_file {
                                            t("File copied to clipboard", "已复制文件到剪贴板")
                                        } else {
                                            t("Content copied to clipboard", "已复制内容到剪贴板")
                                        },
                                        cx,
                                    ),
                                    Err(err) => notices::push_global_notice(
                                        notices::NoticeLevel::Error,
                                        copy_err(err),
                                        cx,
                                    ),
                                }
                            }
                            Err(err) => notices::push_global_notice(
                                notices::NoticeLevel::Error,
                                copy_err(err),
                                cx,
                            ),
                        });
                    });
                    cx.default_global::<PendingFileCopy>().0 = Some(copy);
                }),
        )
        .item(
            PopupMenuItem::new(t("Copy Path", "复制路径"))
                .icon(gpui::assets::IconName::Link)
                .on_click(move |_, _, cx| {
                    cx.default_global::<PendingFileCopy>().0 = None;
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                    notices::push_global_notice(
                        notices::NoticeLevel::Success,
                        t("Path copied to clipboard", "已复制路径到剪贴板"),
                        cx,
                    );
                }),
        )
        .separator();
    shell_file_items(menu, path)
}

fn shell_folder_items(menu: PopupMenu, path: &Arc<Path>) -> PopupMenu {
    let reveal_label = if cfg!(target_os = "macos") {
        t("Reveal in Finder", "在资源管理器中显示")
    } else {
        t("Reveal in File Explorer", "在资源管理器中显示")
    };
    shell_items_with_labels(menu, path, t("Open Folder", "打开文件夹"), reveal_label)
}

pub(super) fn shell_file_items(menu: PopupMenu, path: &Arc<Path>) -> PopupMenu {
    let reveal_label = if cfg!(target_os = "macos") {
        t("Reveal in Finder", "在资源管理器中显示")
    } else {
        t("Reveal in File Explorer", "在资源管理器中显示")
    };
    shell_items_with_labels(
        menu,
        path,
        t("Open with Default App", "用默认应用打开"),
        reveal_label,
    )
}

fn shell_items_with_labels(
    mut menu: PopupMenu,
    path: &Arc<Path>,
    open_label: &'static str,
    reveal_label: &'static str,
) -> PopupMenu {
    for (label, icon, action) in [
        (
            open_label,
            gpui::assets::IconName::ExternalLink,
            file_preview::open_default as fn(&Path) -> anyhow::Result<()>,
        ),
        (
            reveal_label,
            gpui::assets::IconName::FolderOpen,
            file_preview::reveal,
        ),
    ] {
        let path = path.clone();
        menu = menu.item(
            PopupMenuItem::new(label)
                .icon(icon)
                .on_click(move |_, window, cx| {
                    let path = path.clone();
                    let task = cx.background_executor().spawn(async move { action(&path) });
                    window
                        .spawn(cx, async move |cx| {
                            if let Err(err) = task.await {
                                let _ = cx.update(|_, cx| {
                                    notices::push_global_notice(
                                        notices::NoticeLevel::Error,
                                        tf!("{label} failed ({err:#})", "{label}失败（{err:#}）"),
                                        cx,
                                    );
                                });
                            }
                        })
                        .detach();
                }),
        );
    }
    menu
}

fn path_tooltip(path: &Path) -> impl Fn(&mut Window, &mut App) -> AnyView + use<> {
    let path = dunce::simplified(path).display().to_string();
    move |window, cx| Tooltip::new(path.clone()).build(window, cx)
}

#[cfg(windows)]
pub(super) fn file_name_sort_key(name: &str) -> Vec<u8> {
    use windows::{
        Win32::{
            Foundation::LPARAM,
            Globalization::{LCMAP_SORTKEY, LCMapStringEx, NORM_IGNORECASE, SORT_DIGITSASNUMBERS},
        },
        core::PCWSTR,
    };

    if name.is_empty() {
        return Vec::new();
    }
    let wide: Vec<u16> = name.encode_utf16().collect();
    let flags = LCMAP_SORTKEY | NORM_IGNORECASE.0 | SORT_DIGITSASNUMBERS.0;
    // SAFETY: `wide` is a valid UTF-16 slice; passing `None` queries the sort-key size in bytes.
    let byte_len =
        unsafe { LCMapStringEx(PCWSTR::null(), flags, &wide, None, None, None, LPARAM(0)) };
    if byte_len <= 0 {
        return name.to_lowercase().into_bytes();
    }
    let byte_len = byte_len as usize;
    // `LCMapStringEx` in the `windows` crate passes `dest.len()` as `cchDest`,
    // which Win32 interprets as a byte count when `LCMAP_SORTKEY` is set.
    let mut dest = vec![0u16; byte_len];
    // SAFETY: `dest` has `byte_len * 2 >= byte_len` writable bytes and `dest.len() == byte_len`.
    let written = unsafe {
        LCMapStringEx(
            PCWSTR::null(),
            flags,
            &wide,
            Some(&mut dest),
            None,
            None,
            LPARAM(0),
        )
    };
    if written <= 0 || written as usize > byte_len {
        return name.to_lowercase().into_bytes();
    }
    // SAFETY: `LCMapStringEx` initialized the first `written` bytes of `dest`.
    unsafe { std::slice::from_raw_parts(dest.as_ptr().cast::<u8>(), written as usize) }.to_vec()
}

#[cfg(unix)]
pub(super) fn file_name_sort_key(name: &str) -> Vec<u8> {
    name.to_lowercase().into_bytes()
}

fn read_entries(path: &Path) -> std::io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        let is_dir = metadata.is_dir();
        // 目录链接仍然显示，展开时只遍历真实目录。
        #[cfg(unix)]
        let directory = is_dir && !metadata.is_symlink();
        #[cfg(windows)]
        let directory = is_dir && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0;
        let name = entry.file_name().to_string_lossy().into_owned();
        let sort_key = file_name_sort_key(&name);
        entries.push((
            sort_key,
            Entry {
                path: entry.path().into(),
                name: name.into(),
                directory,
                is_dir,
            },
        ));
    }
    entries.sort_unstable_by(|(a_key, a), (b_key, b)| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a_key.cmp(b_key))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(entries.into_iter().map(|(_, entry)| entry).collect())
}

fn same_file_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let a_norm = dunce::simplified(a).to_string_lossy();
    let b_norm = dunce::simplified(b).to_string_lossy();
    if cfg!(windows) {
        a_norm.eq_ignore_ascii_case(&b_norm)
    } else {
        a_norm == b_norm
    }
}

fn path_in_directory(path: &Path, dir: &Path) -> bool {
    path.ancestors()
        .any(|ancestor| same_file_path(ancestor, dir))
}

fn next_tab_after_close(remaining: &[PreviewTab], closed_index: usize) -> Option<u64> {
    if remaining.is_empty() {
        None
    } else {
        let next_index = closed_index.min(remaining.len() - 1);
        Some(remaining[next_index].id)
    }
}

fn preview_tab_titles(paths: &[&Path]) -> Vec<String> {
    let mut basename_counts: HashMap<String, usize> = HashMap::new();
    let basenames: Vec<String> = paths
        .iter()
        .map(|path| {
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned();
            *basename_counts.entry(name.to_lowercase()).or_default() += 1;
            name
        })
        .collect();
    paths
        .iter()
        .zip(basenames)
        .map(|(path, base)| {
            if basename_counts
                .get(&base.to_lowercase())
                .copied()
                .unwrap_or(0)
                > 1
                && let Some(parent) = path.parent().and_then(Path::file_name)
            {
                format!("{}/{}", parent.to_string_lossy(), base)
            } else {
                base
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        FileRow, FileTree, file_name_sort_key, preview_tab_titles, read_entries, same_file_path,
    };
    use crate::file_preview;
    use gpui::{ClipboardEntry, VisualTestContext};
    use std::{fs, path::Path};

    #[test]
    fn read_entries_matches_windows_explorer_natural_sort() {
        let root = tempfile::tempdir().unwrap();
        for dir in ["dir10", "dir2", "dir1"] {
            fs::create_dir(root.path().join(dir)).unwrap();
        }
        let files = [
            "球幕沉浸式空间技术研发项目-项目目标-20261222-V10.pptx",
            "球幕沉浸式空间技术研发项目-项目目标-20261222-V16.pptx",
            "球幕沉浸式空间技术研发项目-项目目标-20261222-V2.pptx",
            "球幕沉浸式空间技术研发项目-项目目标-20261222-V9.pptx",
            "球幕沉浸式空间技术研发项目-项目目标-20261222.pptx",
            "球幕沉浸式空间技术研发项目-立项报告-20261222-V3.pptx",
            "球幕沉浸式空间技术研发项目-立项报告-20261222-V2.pptx",
            "球幕沉浸式空间技术研发项目-立项报告-20261222.pptx",
            "球幕沉浸式空间技术研发项目-立项报告-20261221.pptx",
            "球幕沉浸式空间运维智能体项目-立项报告-20261217.pptx",
            "AI运维智能体.xlsx",
        ];
        for file in files {
            fs::write(root.path().join(file), b"").unwrap();
        }

        let names: Vec<String> = read_entries(root.path())
            .unwrap()
            .into_iter()
            .map(|entry| entry.name.to_string())
            .collect();
        assert_eq!(
            names,
            vec![
                "dir1",
                "dir2",
                "dir10",
                "AI运维智能体.xlsx",
                "球幕沉浸式空间技术研发项目-立项报告-20261221.pptx",
                "球幕沉浸式空间技术研发项目-立项报告-20261222.pptx",
                "球幕沉浸式空间技术研发项目-立项报告-20261222-V2.pptx",
                "球幕沉浸式空间技术研发项目-立项报告-20261222-V3.pptx",
                "球幕沉浸式空间技术研发项目-项目目标-20261222.pptx",
                "球幕沉浸式空间技术研发项目-项目目标-20261222-V2.pptx",
                "球幕沉浸式空间技术研发项目-项目目标-20261222-V9.pptx",
                "球幕沉浸式空间技术研发项目-项目目标-20261222-V10.pptx",
                "球幕沉浸式空间技术研发项目-项目目标-20261222-V16.pptx",
                "球幕沉浸式空间运维智能体项目-立项报告-20261217.pptx",
            ]
        );
    }

    #[test]
    fn file_name_sort_key_matches_str_cmp_logical_w() {
        use windows::{Win32::UI::Shell::StrCmpLogicalW, core::PCWSTR};

        let samples = [
            "",
            ".git",
            ".gitignore",
            "_init.rs",
            "00.txt",
            "0.txt",
            "01.txt",
            "1.txt",
            "2.txt",
            "10.txt",
            "a.txt",
            "a-2.txt",
            "a-10.txt",
            "a_1.txt",
            "foo.txt",
            "foo (1).txt",
            "foo (2).txt",
            "foo (10).txt",
            "立项报告-20261222.pptx",
            "立项报告-20261222-V2.pptx",
            "立项报告-20261222-V10.pptx",
            "项目目标-20261222.pptx",
            "啊.txt",
            "中.txt",
        ];
        for a in samples {
            let a_key = file_name_sort_key(a);
            let a_wide: Vec<u16> = a.encode_utf16().chain(std::iter::once(0)).collect();
            for b in samples {
                let b_key = file_name_sort_key(b);
                let b_wide: Vec<u16> = b.encode_utf16().chain(std::iter::once(0)).collect();
                let expected = unsafe {
                    StrCmpLogicalW(PCWSTR(a_wide.as_ptr()), PCWSTR(b_wide.as_ptr())).cmp(&0)
                };
                assert_eq!(
                    a_key.cmp(&b_key),
                    expected,
                    "mismatch comparing {a:?} vs {b:?}"
                );
            }
        }
    }

    #[test]
    fn preview_tab_titles_disambiguate_duplicate_filenames() {
        let a = Path::new(r"D:\code\yi-code\src\ui\settings.rs");
        let b = Path::new(r"D:\code\yi-code\src\core\settings.rs");
        let c = Path::new(r"D:\code\yi-code\src\ui.rs");
        assert_eq!(
            preview_tab_titles(&[a, b, c]),
            vec!["ui/settings.rs", "core/settings.rs", "ui.rs"]
        );
    }

    #[test]
    fn same_file_path_matches_windows_case_and_verbatim_prefix() {
        let plain = Path::new(r"D:\code\yi-code\src\ui.rs");
        let lower = Path::new(r"d:\code\yi-code\src\UI.rs");
        assert!(same_file_path(plain, lower));
        assert!(!same_file_path(
            plain,
            Path::new(r"D:\code\yi-code\src\main.rs")
        ));
    }

    #[gpui::test]
    fn folder_rows_support_context_menu_and_video_copy_writes_file_clipboard(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("artifacts");
        fs::create_dir(&artifacts).unwrap();
        let video = artifacts.join("seam-60.mp4");
        fs::write(&video, b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom").unwrap();

        let (tree, cx): (_, &mut VisualTestContext) =
            cx.add_window_view(|_, cx| FileTree::new(root.path().to_path_buf(), cx));
        cx.run_until_parked();

        tree.update(cx, |tree, cx| {
            let folder_path = tree
                .rows
                .iter()
                .find_map(|(_, row)| match row {
                    FileRow::Entry(entry) if entry.is_dir && entry.name.as_ref() == "artifacts" => {
                        Some(entry.path.clone())
                    }
                    _ => None,
                })
                .expect("artifacts folder row should be loaded");
            tree.toggle(folder_path.clone(), cx);
            tree.refresh_directory(folder_path, cx);
        });
        cx.run_until_parked();

        tree.read_with(cx, |tree, _| {
            assert!(tree.rows.iter().any(|(_, row)| matches!(
                row,
                FileRow::Entry(entry) if !entry.is_dir && entry.name.as_ref() == "seam-60.mp4"
            )));
        });

        cx.update(|_, cx| {
            let payload = file_preview::clipboard_contents(&video).unwrap();
            file_preview::write_clipboard_payload(payload, cx).unwrap();
            let item = cx
                .read_from_clipboard()
                .expect("clipboard should have video file");
            let paths = item.entries().iter().find_map(|entry| match entry {
                ClipboardEntry::ExternalPaths(paths) => Some(paths.paths()),
                _ => None,
            });
            let paths = paths.expect("expected ExternalPaths entry for video file");
            assert_eq!(paths.len(), 1);
            assert!(same_file_path(&paths[0], &video));
        });
    }

    #[gpui::test]
    fn reopening_switching_and_showing_preview_reloads_modified_files(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let file_a = root.path().join("a.txt");
        let file_b = root.path().join("b.txt");
        fs::write(&file_a, "v1").unwrap();
        fs::write(&file_b, "b1").unwrap();

        let (tree, cx): (_, &mut VisualTestContext) =
            cx.add_window_view(|_, cx| FileTree::new(root.path().to_path_buf(), cx));
        cx.run_until_parked();

        // Open a.txt and verify initial content.
        tree.update(cx, |tree, cx| {
            tree.open_preview(file_a.clone().into(), None, cx);
        });
        cx.run_until_parked();

        let (a_id, a_preview) = tree.read_with(cx, |tree, cx| {
            let tab = &tree.previews[0];
            assert_eq!(tab.preview.read(cx).loaded_text(), Some("v1"));
            (tab.id, tab.preview.clone())
        });

        // Modify a.txt in place (same byte length) and re-open it via open_preview.
        fs::write(&file_a, "v2").unwrap();
        tree.update(cx, |tree, cx| {
            tree.open_preview(file_a.clone().into(), None, cx);
        });
        cx.run_until_parked();
        a_preview.read_with(cx, |preview, _| {
            assert_eq!(preview.loaded_text(), Some("v2"));
        });

        // Open b.txt, modify a.txt while inactive, then switch back to a.txt tab.
        tree.update(cx, |tree, cx| {
            tree.open_preview(file_b.clone().into(), None, cx);
        });
        cx.run_until_parked();
        fs::write(&file_a, "v3-updated").unwrap();
        tree.update(cx, |tree, cx| {
            tree.select_preview_tab(a_id, cx);
        });
        cx.run_until_parked();
        a_preview.read_with(cx, |preview, _| {
            assert_eq!(preview.loaded_text(), Some("v3-updated"));
        });

        // Hide the Files panel, modify a.txt, then show the panel again.
        tree.update(cx, |tree, cx| tree.set_panel_visible(false, cx));
        fs::write(&file_a, "v4-after-panel").unwrap();
        tree.update(cx, |tree, cx| tree.set_panel_visible(true, cx));
        cx.run_until_parked();
        a_preview.read_with(cx, |preview, _| {
            assert_eq!(preview.loaded_text(), Some("v4-after-panel"));
        });

        // Dirty edits are preserved and flagged instead of silently overwritten.
        a_preview.update(cx, |preview, _| preview.set_dirty_for_test(true));
        fs::write(&file_a, "v5-external").unwrap();
        a_preview.update(cx, |preview, cx| preview.check_for_changes(true, cx));
        cx.run_until_parked();
        a_preview.read_with(cx, |preview, _| {
            assert!(preview.is_dirty());
            assert!(preview.is_externally_modified());
            assert_eq!(preview.loaded_text(), Some("v4-after-panel"));
        });

        // Explicit revert reloads the external file and clears the warning flag.
        a_preview.update(cx, |preview, cx| preview.revert(cx));
        cx.run_until_parked();
        a_preview.read_with(cx, |preview, _| {
            assert!(!preview.is_dirty());
            assert!(!preview.is_externally_modified());
            assert_eq!(preview.loaded_text(), Some("v5-external"));
        });
    }
}
