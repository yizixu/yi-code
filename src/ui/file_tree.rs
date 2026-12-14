use super::{
    file_preview::{FilePreview, OpenPreview},
    *,
};
use crate::file_preview;
use gpui::component::{
    menu::{ContextMenuExt, PopupMenu},
    notification::Notification,
    scroll::ScrollableElement,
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

pub(super) struct FileTree {
    root: Arc<Path>,
    directories: HashMap<Arc<Path>, Directory>,
    expanded: HashSet<Arc<Path>>,
    rows: Vec<(usize, FileRow)>,
    scroll: UniformListScrollHandle,
    preview: Option<Entity<FilePreview>>,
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
            preview: None,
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
        if let Some(preview) = &self.preview {
            preview.update(cx, |preview, cx| preview.refresh(cx));
        }
    }

    pub(super) fn open_preview(
        &mut self,
        path: Arc<Path>,
        line: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        self.last_selected = Some(path.clone());
        let preview = cx.new(|cx| FilePreview::new(path, line, cx));
        cx.subscribe(&preview, |tree, _, OpenPreview(path), cx| {
            tree.open_preview(path.as_path().into(), None, cx);
        })
        .detach();
        self.preview = Some(preview);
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

    fn render_preview(&self, preview: &Entity<FilePreview>, cx: &Context<Self>) -> Div {
        let path = preview.read(cx).path.clone();
        let title = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                row()
                    .px(px(SIDE_PANEL_INSET))
                    .py_1()
                    .gap_1()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("back-to-file-tree")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .tooltip("返回文件列表")
                            .accessibility_label("返回文件列表")
                            .on_click(cx.listener(|tree, _, _, cx| {
                                tree.preview = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        heading(title.into_owned())
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .truncate()
                            .tooltip(path_tooltip(&path)),
                    )
                    .children(FilePreview::markdown_mode_button(preview, cx))
                    .child(
                        Button::new("preview-file-menu")
                            .ghost()
                            .small()
                            .icon(gpui::assets::IconName::Ellipsis)
                            .tooltip("文件操作")
                            .accessibility_label("文件操作")
                            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                file_menu(menu, &path)
                            }),
                    ),
            )
            .child(preview.clone())
    }
}

impl Render for FileTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(preview) = &self.preview {
            return self.render_preview(preview, cx);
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
                        let _ = cx.update(|window, cx| match result {
                            Ok(item) => cx.write_to_clipboard(item),
                            Err(err) => window.push_notification(
                                Notification::error(format!("无法复制内容（{err:#}）")),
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
                                let _ = cx.update(|window, cx| {
                                    window.push_notification(
                                        Notification::error(format!("{label}失败（{err:#}）")),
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
