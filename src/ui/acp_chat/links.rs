use super::*;
use crate::ui::file_tree::shell_file_items;
use percent_encoding::percent_decode_str;
use std::path::{Component, Path, Prefix};
use url::Url;

impl Workspace {
    pub(super) fn chat_link_handler(
        cx: &Context<Self>,
    ) -> impl Fn(&SharedString, &ClickEvent, &mut Window, &mut App) + Send + Sync + use<> {
        Self::chat_link_handler_for(None, cx)
    }

    pub(super) fn chat_link_handler_for(
        work_dir: Option<PathBuf>,
        cx: &Context<Self>,
    ) -> impl Fn(&SharedString, &ClickEvent, &mut Window, &mut App) + Send + Sync + use<> {
        let workspace = cx.weak_entity();
        move |target, event, window, cx| {
            let preferred_dir = work_dir.as_deref();
            let _ = workspace.update(cx, |workspace, cx| {
                let base_dir = preferred_dir.or(workspace.view.work_dir.as_deref());
                if let Some(link) = ChatLink::parse(target, base_dir)
                    && (workspace.connection.is_none() || matches!(link, ChatLink::Web(_)))
                {
                    workspace.show_chat_link_menu(link, event.position(), window, cx);
                }
            });
        }
    }

    fn show_chat_link_menu(
        &mut self,
        link: ChatLink,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.weak_entity();
        let sidebar_browser = self.connection.is_none();
        self.show_menu_at(position, window, cx, move |menu| match link {
            ChatLink::Web(url) => {
                let open_url = url.to_string();
                let external_url = open_url.clone();
                let copy_url = open_url.clone();
                let ws = workspace.clone();
                menu.when(sidebar_browser, |menu| {
                    menu.item(
                        PopupMenuItem::new(t("Open in Sidebar Browser", "在侧栏浏览器打开"))
                            .icon(gpui::assets::IconName::Globe)
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |workspace, cx| {
                                    workspace.open_browser_url(open_url.clone(), true, window, cx);
                                });
                            }),
                    )
                })
                .item(
                    PopupMenuItem::new(t("Open in External Browser", "在外部浏览器打开"))
                        .icon(gpui::assets::IconName::ExternalLink)
                        .on_click(move |_, _, cx| {
                            cx.open_url(&external_url);
                        }),
                )
                .item(
                    PopupMenuItem::new(t("Copy Link", "复制链接"))
                        .icon(IconName::Copy)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                            notices::push_global_notice(
                                notices::NoticeLevel::Info,
                                t("Link copied to clipboard", "已复制链接到剪贴板"),
                                cx,
                            );
                        }),
                )
            }
            ChatLink::File { path, line } => {
                let file = path.clone();
                let menu = menu.item(
                    PopupMenuItem::new(t("Open Directly", "直接打开"))
                        .icon(IconName::FileText)
                        .on_click(move |_, window, cx| {
                            let _ = workspace.update(cx, |workspace, cx| {
                                workspace.click(Click::SideTab(SideTab::Files), window, cx);
                                if let Some(tree) = &workspace.panels.files {
                                    tree.update(cx, |tree, cx| {
                                        tree.open_preview(file.clone(), line, cx);
                                    });
                                }
                            });
                        }),
                );
                let menu = if browser_pane::is_html_preview_file(&path) {
                    let preview_path = path.clone();
                    menu.item(
                        PopupMenuItem::new(t("Preview in Sidebar Browser", "在侧栏浏览器中预览"))
                            .icon(gpui::assets::IconName::Globe)
                            .on_click(move |_, window, cx| {
                                browser_pane::open_file_in_global_browser(
                                    &preview_path,
                                    window,
                                    cx,
                                );
                            }),
                    )
                } else {
                    menu
                };
                shell_file_items(menu, &path)
            }
        });
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ChatLink {
    Web(Url),
    File { path: Arc<Path>, line: Option<u32> },
}

impl ChatLink {
    fn parse(target: &str, directory: Option<&Path>) -> Option<Self> {
        let target = target.trim();
        if let Ok(url) = Url::parse(target)
            && matches!(url.scheme(), "http" | "https")
        {
            return Some(Self::Web(url));
        }

        let (target, fragment) = target.split_once('#').unwrap_or((target, ""));
        let fragment_line = fragment
            .strip_prefix('L')
            .and_then(|line| line.split('-').next()?.parse::<u32>().ok());
        let (target, line) = match numeric_suffix(target) {
            Some((path, number)) => numeric_suffix(path).unwrap_or((path, number)),
            None => (target, 0),
        };
        let path = if target
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
        {
            Url::parse(target).ok()?.to_file_path().ok()?
        } else {
            let decoded = percent_decode_str(target).decode_utf8().ok()?;
            // Codex also emits Windows drive paths with a leading slash.
            let path = decoded
                .strip_prefix('/')
                .filter(|path| {
                    matches!(path.as_bytes(), [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic())
                })
                .unwrap_or(&decoded);
            PathBuf::from(path)
        };
        let mut components = path.components();
        if let Some(Component::Prefix(prefix)) = components.clone().next() {
            if !path.is_absolute()
                || !matches!(
                    prefix.kind(),
                    Prefix::Disk(_)
                        | Prefix::VerbatimDisk(_)
                        | Prefix::UNC(..)
                        | Prefix::VerbatimUNC(..)
                )
            {
                return None;
            }
            components.next();
        }
        if path.as_os_str().is_empty()
            || components.any(|component| {
                matches!(component, Component::Normal(name) if name.to_string_lossy().contains([':', '\0']))
            })
        {
            return None;
        }
        let path = if path.is_absolute() {
            path
        } else {
            directory?.join(path)
        };
        Some(Self::File {
            path: path.into(),
            line: fragment_line.unwrap_or(line).checked_sub(1),
        })
    }
}

fn numeric_suffix(target: &str) -> Option<(&str, u32)> {
    let (path, suffix) = target.rsplit_once(':')?;
    (path.len() > 1).then_some((path, suffix.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::{ChatLink, Path, Url};

    #[test]
    fn resolves_markdown_file_links_against_the_worktree() {
        let root = Path::new(r"D:\项目 工作树");
        for (target, file, line) in [
            ("src/main.rs:12:5", r"src\main.rs", Some(11)),
            (
                "./src/说明%20文档.rs#L21-L24",
                r"src\说明 文档.rs",
                Some(20),
            ),
            ("/D:/项目%20工作树/src/main.rs:12", r"src\main.rs", Some(11)),
            (
                "file:///D:/项目%20工作树/src/issue%231.rs#L3",
                r"src\issue#1.rs",
                Some(2),
            ),
            (r"D:\项目 工作树\README.md", "README.md", None),
        ] {
            assert_eq!(
                ChatLink::parse(target, Some(root)),
                Some(ChatLink::File {
                    path: root.join(file).into(),
                    line
                }),
                "{target}",
            );
        }
        assert_eq!(ChatLink::parse("README.md", None), None);
    }

    #[test]
    fn only_supported_links_have_actions() {
        let web = "https://example.com/file?q=one#section";
        assert_eq!(
            ChatLink::parse(web, None),
            Some(ChatLink::Web(Url::parse(web).unwrap()))
        );
        for target in [
            "",
            "#L5",
            "javascript:alert(1)",
            "vscode://file/example",
            r"\\.\pipe\sample",
            "D:relative.txt",
        ] {
            assert_eq!(
                ChatLink::parse(target, Some(Path::new(r"D:\project"))),
                None,
                "{target}"
            );
        }
    }
}
