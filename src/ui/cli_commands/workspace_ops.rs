use super::*;
use crate::file_preview;
use yi_session::i18n::t;

impl Workspace {
    fn cli_directory(&self, id: &str) -> Result<PathBuf> {
        let (project, workspace) = self.cli_workspace(id)?;
        Ok(workspace.directory(project).to_owned())
    }

    pub(super) fn handle_cli_file(
        &mut self,
        action: cli::File,
        sender: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Outcome> {
        use cli::File as F;
        let (workspace, path) = match &action {
            F::List { workspace, path }
            | F::Read { workspace, path }
            | F::Preview {
                workspace, path, ..
            }
            | F::Open { workspace, path }
            | F::Reveal { workspace, path }
            | F::CopyPath { workspace, path }
            | F::CopyContent { workspace, path } => (workspace, path),
        };
        let dir = self.cli_directory(workspace)?;
        if let F::Preview { line, .. } = &action {
            self.cli_available()?;
            ensure!(
                self.view
                    .library
                    .workspace()
                    .is_some_and(|current| current.id == *workspace),
                t(
                    "Select the workspace for the file you want to preview first",
                    "请先选中要预览文件的工作区",
                )
            );
            let path = file_in_workspace(&dir, path)?;
            ensure!(
                path.is_file(),
                t("This path is not a regular file", "此路径不是普通文件")
            );
            self.click(Click::SideTab(SideTab::Files), window, cx);
            let tree = self
                .panels
                .files
                .as_ref()
                .context(t("Files panel is not open", "文件面板未打开"))?;
            tree.update(cx, |tree, cx| {
                tree.open_preview(path.into(), line.and_then(|line| line.checked_sub(1)), cx)
            });
            return Ok(Outcome::Now(json!({"accepted": true})));
        }
        if matches!(action, F::Open { .. } | F::Reveal { .. }) {
            require_terminal_user(sender, t("Opening system apps", "打开系统应用"))?;
        }
        if matches!(action, F::CopyPath { .. } | F::CopyContent { .. }) {
            let path = file_in_workspace(&dir, path)?;
            if matches!(action, F::CopyContent { .. }) {
                let payload = file_preview::clipboard_contents(&path)?;
                file_preview::write_clipboard_payload(payload, cx)?;
            } else {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    dunce::simplified(&path).display().to_string(),
                ));
            }
            return Ok(Outcome::Now(json!({"copied": true})));
        }
        let path = path.clone();
        Ok(Outcome::Background(cx.background_executor().spawn(async move {
            let path = file_in_workspace(&dir, &path)?;
            match action {
                F::List { .. } => {
                    let mut entries = std::fs::read_dir(&path)?
                        .collect::<std::io::Result<Vec<_>>>()?
                        .into_iter()
                        .map(|entry| {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            let sort_key = super::file_tree::file_name_sort_key(&name);
                            (sort_key, name, entry)
                        })
                        .collect::<Vec<_>>();
                    entries.sort_unstable_by(|(a_key, a_name, _), (b_key, b_name, _)| {
                        a_key.cmp(b_key).then_with(|| a_name.cmp(b_name))
                    });
                    let truncated = entries.len() > 2_000;
                    let values = entries
                        .into_iter()
                        .take(2_000)
                        .map(|(_, name, entry)| {
                            Ok(json!({"name": name, "directory": entry.file_type()?.is_dir()}))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Ok(json!({"entries": values, "truncated": truncated}))
                }
                F::Read { .. } => Ok(match file_preview::read(&path)? {
                    file_preview::Content::Text { text, truncated, .. } => json!({"kind": "text", "text": text, "truncated": truncated}),
                    file_preview::Content::Image(_) => json!({"kind": "image", "path": dunce::simplified(&path)}),
                    file_preview::Content::Pdf(pdf) => json!({"kind": "pdf", "path": dunce::simplified(&path), "pages": pdf.count}),
                    file_preview::Content::Office(office) => match office {
                        file_preview::OfficePreview::Word(word) => json!({"kind": "office", "format": "docx", "path": dunce::simplified(&path), "pages": word.pdf.count}),
                        file_preview::OfficePreview::Presentation(deck) => json!({"kind": "office", "format": "pptx", "path": dunce::simplified(&path), "slides": deck.count}),
                        file_preview::OfficePreview::Spreadsheet(sheet) => {
                            let sheets: Vec<&str> = sheet.sheets.iter().map(|s| s.name.as_str()).collect();
                            json!({"kind": "office", "format": "xlsx", "path": dunce::simplified(&path), "sheets": sheets})
                        }
                    },
                    #[cfg(windows)]
                    file_preview::Content::Video(video) => {
                        let snap = video.snapshot();
                        json!({
                            "kind": "video",
                            "path": dunce::simplified(&path),
                            "width": snap.width,
                            "height": snap.height,
                            "duration_ms": snap.duration.as_millis(),
                        })
                    }
                    file_preview::Content::Info { size, extension } => json!({"kind": "binary", "size": size, "extension": extension}),
                }),
                F::Open { .. } => { file_preview::open_default(&path)?; Ok(json!({"opened": true})) }
                F::Reveal { .. } => { file_preview::reveal(&path)?; Ok(json!({"opened": true})) }
                _ => unreachable!("已处理的文件命令"),
            }
        })))
    }

    pub(super) fn handle_cli_git(
        &self,
        action: cli::Git,
        sender: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<Outcome> {
        let refresh = matches!(
            action,
            cli::Git::Stage { .. } | cli::Git::Unstage { .. } | cli::Git::Commit { .. }
        );
        let work = crate::workspace::git_operation(&self.view.library, action, sender)?;
        let task = cx.background_executor().spawn(async move { work() });
        if refresh {
            Ok(Outcome::Background(cx.spawn(async move |this, cx| {
                let result = task.await;
                if result.is_ok() {
                    let _ = this.update(cx, |s, cx| s.refresh_git_async(cx));
                }
                result
            })))
        } else {
            Ok(Outcome::Background(task))
        }
    }

    pub(super) fn cli_panel(
        &mut self,
        action: cli::Panel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        let (panel, open) = match action {
            cli::Panel::Open { panel } => (panel, true),
            cli::Panel::Close { panel } => (panel, false),
            cli::Panel::Sidebar { side, visibility } => {
                let show = matches!(visibility, cli::Visibility::Show);
                match side {
                    cli::SidebarName::Left if self.left_sidebar_open != show => {
                        self.click(Click::ToggleLeftSidebar, window, cx)
                    }
                    cli::SidebarName::Right => self.set_right_open(show, window, cx),
                    _ => {}
                }
                cx.notify();
                return Ok(json!({"visible": show}));
            }
        };
        let tab = match panel {
            cli::PanelName::Files => SideTab::Files,
            cli::PanelName::Review => SideTab::Review,
            cli::PanelName::Terminal => SideTab::Terminal,
            cli::PanelName::SideChat => SideTab::SideChat,
            cli::PanelName::Browser => SideTab::Browser,
        };
        ensure!(
            tab.can_open(&self.view),
            t(
                "This panel is not available in the current workspace",
                "当前工作区没有此面板",
            )
        );
        self.click(
            if open {
                Click::SideTab(tab)
            } else {
                Click::ClosePanel(tab)
            },
            window,
            cx,
        );
        Ok(json!({"applied": true}))
    }

    pub(super) fn handle_cli_editor(
        &self,
        action: cli::Editor,
        sender: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<Outcome> {
        use crate::editors;
        let directory = match &action {
            cli::Editor::List => None,
            cli::Editor::Open { workspace, .. } => {
                require_terminal_user(sender, t("Opening an external editor", "打开外部编辑器"))?;
                Some(self.cli_directory(workspace)?)
            }
        };
        Ok(Outcome::Background(cx.background_executor().spawn(
            async move {
                match action {
                    cli::Editor::List => Ok(json!(
                        editors::EDITORS
                            .iter()
                            .filter(|editor| editor.locate().is_some())
                            .map(|editor| editor.name)
                            .collect::<Vec<_>>()
                    )),
                    cli::Editor::Open { name, .. } => {
                        let exe = editors::EDITORS
                            .iter()
                            .find(|editor| editor.name.eq_ignore_ascii_case(&name))
                            .and_then(|editor| editor.locate())
                            .context(t("Specified editor not detected", "未检测到指定编辑器"))?;
                        editors::open(
                            &exe,
                            directory
                                .as_deref()
                                .context(t("Working directory not found", "找不到工作目录"))?,
                        )?;
                        Ok(json!({"opened": true}))
                    }
                }
            },
        )))
    }
}

fn file_in_workspace(dir: &Path, path: &Path) -> Result<PathBuf> {
    let dir = dir.canonicalize()?;
    let path = dir.join(path).canonicalize()?;
    ensure!(
        path.starts_with(&dir),
        t(
            "File is outside the specified workspace",
            "文件不在指定工作区内"
        )
    );
    Ok(path)
}
