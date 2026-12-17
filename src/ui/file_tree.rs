use super::{
    file_preview::{FilePreview, OpenPreview},
    *,
};
use crate::file_preview;
use gpui::component::{
    menu::{ContextMenuExt, PopupMenu},
    scroll::{ScrollableElement, ScrollableMask},
};
use std::{collections::HashMap, fs, ops::Range, os::windows::fs::MetadataExt, path::Path};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

#[derive(Clone)]
struct Entry {
    path: Arc<Path>,
    name: SharedString,
    directory: bool,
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

pub(super) struct FileTree {
    root: Arc<Path>,
    directories: HashMap<Arc<Path>, Directory>,
    expanded: HashSet<Arc<Path>>,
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
            tab.preview.update(cx, |preview, cx| preview.refresh(cx));
        }
    }

    pub(super) fn request_tab_reveal(&mut self) {
        self.tab_reveal_epoch = self.tab_reveal_epoch.wrapping_add(1);
    }

    pub(super) fn pause_all_media(&self, cx: &mut Context<Self>) {
        for tab in &self.previews {
            tab.preview.update(cx, |preview, cx| preview.pause_media(cx));
        }
    }

    fn pause_inactive_media(&self, cx: &mut Context<Self>) {
        for tab in &self.previews {
            if self.active_preview != Some(tab.id) {
                tab.preview.update(cx, |preview, cx| preview.pause_media(cx));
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
            self.active_preview = Some(existing.id);
            self.pause_inactive_media(cx);
            if let Some(line) = line {
                existing
                    .preview
                    .update(cx, |preview, cx| preview.reveal_line(line, cx));
            }
            self.request_tab_reveal();
            cx.notify();
            return;
        }
        let id = self.next_preview_id;
        self.next_preview_id = self.next_preview_id.wrapping_add(1).max(1);
        let preview = cx.new(|cx| FilePreview::new(path.clone(), line, cx));
        cx.subscribe(&preview, |tree, _, OpenPreview(path), cx| {
            tree.open_preview(path.as_path().into(), None, cx);
        })
        .detach();
        self.previews.push(PreviewTab { id, path, preview });
        self.active_preview = Some(id);
        self.pause_inactive_media(cx);
        self.request_tab_reveal();
        cx.notify();
    }

    fn select_preview_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.previews.iter().find(|tab| tab.id == id) {
            self.active_preview = Some(id);
            self.last_selected = Some(tab.path.clone());
            self.pause_inactive_media(cx);
            self.request_tab_reveal();
            cx.notify();
        }
    }

    fn show_file_tree(&mut self, cx: &mut Context<Self>) {
        if self.active_preview.is_some() {
            self.active_preview = None;
            self.pause_all_media(cx);
            cx.notify();
        }
    }

    fn close_preview_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(index) = self.previews.iter().position(|tab| tab.id == id) else {
            return;
        };
        self.previews.remove(index);
        if self.active_preview == Some(id) {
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
        cx.notify();
    }

    fn close_other_preview_tabs(&mut self, keep_id: u64, cx: &mut Context<Self>) {
        if self.previews.len() <= 1 {
            return;
        }
        self.previews.retain(|tab| tab.id == keep_id);
        if let Some(tab) = self.previews.first() {
            self.active_preview = Some(tab.id);
            self.last_selected = Some(tab.path.clone());
            self.request_tab_reveal();
        } else {
            self.active_preview = None;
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
            async move { read_entries(&path).map_err(|err| format!("无法读取目录（{err}）")) }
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
            Some(Ok(_)) => "空目录".into(),
            Some(Err(error)) => SharedString::from(error.clone()),
            None => "正在读取目录…".into(),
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
        let active_index = active_id
            .and_then(|id| self.previews.iter().position(|tab| tab.id == id));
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
            let motion = drag_sort::slot_motion(
                &drag_sort::SortListId::FilePreviews,
                tab_index,
                window,
                cx,
            );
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
                max_height: Some(px(26.)),
                radius: px(7.),
                compact: true,
                frosted: false,
            };
            let tab_el = row()
                .id(SharedString::from(format!("file-preview-tab-{id}")))
                .h(px(26.))
                .px_2()
                .gap_1p5()
                .flex_shrink_0()
                .rounded(px(7.))
                .border_1()
                .text_xs()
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
                            PopupMenuItem::new("关闭标签")
                                .icon(IconName::Close)
                                .on_click(move |_, _, cx| {
                                    let _ = close_tree.update(cx, |tree, cx| {
                                        tree.close_preview_tab(id, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("关闭其他标签")
                                .disabled(tab_count <= 1)
                                .on_click(move |_, _, cx| {
                                    let _ = others_tree.update(cx, |tree, cx| {
                                        tree.close_other_preview_tabs(id, cx);
                                    });
                                }),
                        )
                        .item(PopupMenuItem::new("关闭全部标签").on_click(
                            move |_, _, cx| {
                                let _ = all_tree.update(cx, |tree, cx| {
                                    tree.close_all_preview_tabs(cx);
                                });
                            },
                        ))
                        .separator();
                    file_menu(menu, &menu_path)
                })
                .child(
                    Icon::new(IconName::FileText)
                        .with_size(px(12.))
                        .flex_shrink_0()
                        .text_color(if selected {
                            cx.theme().ring
                        } else {
                            surfaces.sub
                        }),
                )
                .child(div().whitespace_nowrap().child(title))
                .child(
                    Button::new(SharedString::from(format!(
                        "close-file-preview-tab-{id}"
                    )))
                    .ghost()
                    .xsmall()
                    .size(px(16.))
                    .rounded(px(4.))
                    .icon(
                        Icon::new(IconName::Close)
                            .with_size(px(10.))
                            .text_color(surfaces.mut_fg),
                    )
                    .tooltip("关闭此预览标签")
                    .accessibility_label("关闭此预览标签")
                    .on_click(cx.listener(move |tree, _, _, cx| {
                        cx.stop_propagation();
                        tree.close_preview_tab(id, cx);
                    })),
                );
            tab_els.push(drag_sort::wrap_animated_tab(tab_el, motion, px(7.), false, cx));
        }

        row()
            .h(px(36.))
            .flex_shrink_0()
            .gap_1()
            .px_2()
            .bg(cx.theme().secondary)
            .border_b_1()
            .border_color(cx.theme().border)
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
                    .xsmall()
                    .size(px(26.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if viewing_tree {
                        surfaces.accent_edge
                    } else {
                        transparent_black()
                    })
                    .when(viewing_tree, |b| b.bg(surfaces.tint))
                    .icon(
                        Icon::new(gpui::assets::IconName::FolderTree)
                            .with_size(px(14.))
                            .text_color(if viewing_tree {
                                cx.theme().ring
                            } else {
                                surfaces.sub
                            }),
                    )
                    .tooltip(if viewing_tree {
                        "文件列表"
                    } else {
                        "返回文件列表"
                    })
                    .accessibility_label("文件列表")
                    .on_click(cx.listener(|tree, _, _, cx| tree.show_file_tree(cx))),
            )
            .child(
                row()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        {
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
                                        |_,
                                         event: &DragMoveEvent<drag_sort::DragPreviewTab>,
                                         _,
                                         cx| {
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
                        },
                    )
                    .child(ScrollableMask::vertical_wheel(&self.tab_scroll)),
            )
            .when_some(active_tab, |r, tab| {
                let path = tab.path.clone();
                r.children(FilePreview::markdown_mode_button(&tab.preview, cx))
                    .child(
                        Button::new("preview-file-menu")
                            .ghost()
                            .xsmall()
                            .size(px(24.))
                            .flex_shrink_0()
                            .rounded(px(6.))
                            .icon(gpui::assets::IconName::Ellipsis)
                            .tooltip("文件操作")
                            .accessibility_label("文件操作")
                            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                file_menu(menu, &path)
                            }),
                    )
            })
    }

    fn render_preview(
        &self,
        tab: &PreviewTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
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
                    ),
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
        if directory {
            return container.child(button);
        }
        container.child(
            div()
                .id(ElementId::from(path.clone()))
                .size_full()
                .child(button)
                .context_menu(move |menu, _, _| file_menu(menu, &path)),
        )
    }
}

fn file_menu(menu: PopupMenu, path: &Arc<Path>) -> PopupMenu {
    let content_path = path.clone();
    let copy_path = dunce::simplified(path).display().to_string();
    let menu = menu
        .item(
            PopupMenuItem::new("复制内容")
                .icon(IconName::Copy)
                .on_click(move |_, window, cx| {
                    let path = content_path.clone();
                    let read = cx
                        .background_executor()
                        .spawn(async move { file_preview::clipboard_contents(&path) });
                    let copy = window.spawn(cx, async move |cx| {
                        let result = read.await;
                        let _ = cx.update(|_, cx| match result {
                            Ok(item) => cx.write_to_clipboard(item),
                            Err(err) => notices::push_global_notice(
                                notices::NoticeLevel::Error,
                                format!("无法复制内容（{err:#}）"),
                                cx,
                            ),
                        });
                    });
                    cx.default_global::<PendingFileCopy>().0 = Some(copy);
                }),
        )
        .item(
            PopupMenuItem::new("复制路径")
                .icon(gpui::assets::IconName::Link)
                .on_click(move |_, _, cx| {
                    cx.default_global::<PendingFileCopy>().0 = None;
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                }),
        )
        .separator();
    shell_file_items(menu, path)
}

pub(super) fn shell_file_items(mut menu: PopupMenu, path: &Arc<Path>) -> PopupMenu {
    for (label, icon, action) in [
        (
            "用默认应用打开",
            gpui::assets::IconName::ExternalLink,
            file_preview::open_default as fn(&Path) -> anyhow::Result<()>,
        ),
        (
            "在资源管理器中显示",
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
                                        format!("{label}失败（{err:#}）"),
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

fn read_entries(path: &Path) -> std::io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        // 目录链接仍然显示，展开时只遍历真实目录。
        let directory =
            metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0;
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push((
            name.to_lowercase(),
            Entry {
                path: entry.path().into(),
                name: name.into(),
                directory,
            },
        ));
    }
    entries.sort_unstable_by(|(a_name, a), (b_name, b)| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a_name.cmp(b_name))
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
    use super::{preview_tab_titles, same_file_path};
    use std::path::Path;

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
        assert!(!same_file_path(plain, Path::new(r"D:\code\yi-code\src\main.rs")));
    }
}
