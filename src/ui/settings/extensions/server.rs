use super::*;
use anyhow::ensure;
use yi_engine::extensions::Transport;

pub(super) struct ServerEditor {
    editing: bool,
    name: Entity<InputState>,
    http: bool,
    command: Entity<InputState>,
    args: Vec<Argument>,
    env: Vec<NamedValue>,
    url: Entity<InputState>,
    headers: Vec<NamedValue>,
    probe: Option<Probe>,
    pub(super) scroll: ScrollHandle,
    reveal: Option<ServerField>,
}

struct Argument {
    input: Entity<TextareaState>,
    // Empty arguments in imported commands are significant, unlike unused form rows.
    explicit_empty: bool,
}

struct NamedValue {
    name: Entity<TextareaState>,
    value: Entity<TextareaState>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ServerField {
    Argument,
    Environment,
    Header,
}

struct Probe {
    transport: Transport,
    result: Option<Result<Vec<(String, String)>, String>>,
}

fn server_input_changed<T: 'static>(
    s: &mut Workspace,
    _: Entity<T>,
    event: &InputEvent,
    cx: &mut Context<Workspace>,
) {
    if !matches!(event, InputEvent::Change) {
        return;
    }
    let state = &mut s.settings.extensions;
    if let Some(Editor::Server(editor)) = &state.editor
        && (state.error.is_some() || editor.probe.is_some())
    {
        state.error = None;
        cx.notify();
    }
}

fn server_value(
    value: &str,
    placeholder: &'static str,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<TextareaState> {
    let field = cx.new(|cx| {
        let mut field = TextareaState::new(w, cx)
            .auto_grow(1, 4)
            .placeholder(placeholder);
        field.set_value(value.to_owned(), w, cx);
        field
    });
    cx.subscribe(&field, server_input_changed).detach();
    field
}

impl Argument {
    fn new(value: Option<&str>, index: usize, w: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let placeholder = match (value, index) {
            (Some(""), _) => t("Empty argument", "空字符串参数"),
            (_, 0) => "-y",
            (_, 1) => "@playwright/mcp@latest",
            _ => t("Argument", "参数值"),
        };
        Self {
            input: server_value(value.unwrap_or_default(), placeholder, w, cx),
            explicit_empty: value == Some(""),
        }
    }
}

impl NamedValue {
    fn new(
        name: &str,
        value: &str,
        http: bool,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let (key_hint, value_hint) = if http {
            ("Authorization", "Bearer …")
        } else {
            (t("Variable name", "变量名"), t("Value", "变量值"))
        };
        Self {
            name: server_value(name, key_hint, w, cx),
            value: server_value(value, value_hint, w, cx),
        }
    }
}

impl ServerEditor {
    fn add_field(&mut self, kind: ServerField, w: &mut Window, cx: &mut Context<Workspace>) {
        let focus = match kind {
            ServerField::Argument => {
                let arg = Argument::new(None, self.args.len(), w, cx);
                let input = arg.input.clone();
                self.args.push(arg);
                input
            }
            ServerField::Environment | ServerField::Header => {
                let http = matches!(kind, ServerField::Header);
                let pair = NamedValue::new("", "", http, w, cx);
                let input = pair.name.clone();
                let rows = if http {
                    &mut self.headers
                } else {
                    &mut self.env
                };
                rows.push(pair);
                input
            }
        };
        self.reveal = Some(kind);
        focus.update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }

    fn fields(&self, kind: ServerField, cx: &Context<Workspace>) -> Div {
        let (label, add, remove) = match kind {
            ServerField::Argument => (
                t("Arguments", "参数"),
                t("Add argument", "添加参数"),
                t("Remove argument", "删除参数"),
            ),
            ServerField::Environment => (
                t("Environment", "环境变量"),
                t("Add variable", "添加环境变量"),
                t("Remove variable", "删除环境变量"),
            ),
            ServerField::Header => (
                t("Headers", "请求头"),
                t("Add header", "添加请求头"),
                t("Remove header", "删除请求头"),
            ),
        };
        let mut group = col().gap_2().child(hint(label, cx));
        let remove_button = |field: &Entity<TextareaState>, n: usize| {
            let id = field.entity_id();
            Button::new(("mcp-remove", id))
                .small()
                .ghost()
                .icon(IconName::Trash)
                .tooltip(remove)
                .accessibility_label(format!("{remove} {n}"))
                .on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(Editor::Server(editor)) = &mut s.settings.extensions.editor {
                        match kind {
                            ServerField::Argument => {
                                editor.args.retain(|arg| arg.input.entity_id() != id)
                            }
                            ServerField::Environment => {
                                editor.env.retain(|pair| pair.name.entity_id() != id)
                            }
                            ServerField::Header => {
                                editor.headers.retain(|pair| pair.name.entity_id() != id)
                            }
                        }
                        s.settings.extensions.error = None;
                        cx.notify();
                    }
                }))
        };
        if matches!(kind, ServerField::Argument) {
            for (index, arg) in self.args.iter().enumerate() {
                let n = index + 1;
                group = group.child(
                    row()
                        .gap_2()
                        .child(
                            Textarea::new(&arg.input)
                                .flex_1()
                                .min_w_0()
                                .aria_label(tf!("Argument {n}", "参数 {n}")),
                        )
                        .child(remove_button(&arg.input, n)),
                );
            }
        } else {
            let (rows, name_label, value_label) = if matches!(kind, ServerField::Header) {
                (
                    &self.headers,
                    t("Header name", "请求头名称"),
                    t("Header value", "请求头值"),
                )
            } else {
                (
                    &self.env,
                    t("Variable name", "变量名"),
                    t("Variable value", "变量值"),
                )
            };
            for (index, pair) in rows.iter().enumerate() {
                let n = index + 1;
                group = group.child(
                    row()
                        .gap_2()
                        .child(
                            Textarea::new(&pair.name)
                                .w_1_3()
                                .min_w_0()
                                .aria_label(format!("{name_label} {n}")),
                        )
                        .child(
                            Textarea::new(&pair.value)
                                .flex_1()
                                .min_w_0()
                                .aria_label(format!("{value_label} {n}")),
                        )
                        .child(remove_button(&pair.name, n)),
                );
            }
        }
        // Keep the new row and the add button in view for consecutive entries.
        if self.reveal == Some(kind) {
            group = group.on_children_prepainted(cx.processor(
                move |s, bounds: Vec<Bounds<Pixels>>, w, cx| {
                    if let Some(Editor::Server(editor)) = &mut s.settings.extensions.editor
                        && editor.reveal.take() == Some(kind)
                        && let Some(button) = bounds.last()
                    {
                        let delta = button.bottom() - editor.scroll.bounds().bottom();
                        if delta > px(0.) {
                            let offset = editor.scroll.offset();
                            editor.scroll.set_offset(point(offset.x, offset.y - delta));
                            cx.defer_in(w, |_, _, cx| cx.notify());
                        }
                    }
                },
            ));
        }
        group.child(
            row().child(
                Button::new(("mcp-add", kind as usize))
                    .small()
                    .ghost()
                    .icon(IconName::Plus)
                    .label(add)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if let Some(Editor::Server(editor)) = &mut s.settings.extensions.editor {
                            editor.add_field(kind, w, cx);
                        }
                    })),
            ),
        )
    }

    fn named_values(&self, cx: &App) -> Result<BTreeMap<String, String>> {
        let (rows, label) = if self.http {
            (&self.headers, t("Header", "请求头"))
        } else {
            (&self.env, t("Environment variable", "环境变量"))
        };
        let mut values = BTreeMap::new();
        for (index, row) in rows.iter().enumerate() {
            let name = row.name.read(cx).value();
            let value = row.value.read(cx).value();
            if name.trim().is_empty() && value.is_empty() {
                continue;
            }
            let n = index + 1;
            ensure!(
                !name.trim().is_empty(),
                tf!("{label} {n} needs a name", "请填写第 {n} 行{label}名称")
            );
            ensure!(
                values.insert(name.to_string(), value.to_string()).is_none(),
                tf!(
                    "Duplicate {label} name in row {n}",
                    "第 {n} 行{label}名称重复"
                )
            );
        }
        Ok(values)
    }

    fn transport(&self, cx: &App) -> Result<Transport> {
        if self.http {
            return Ok(Transport::Http {
                url: self.url.read(cx).value().trim().to_owned(),
                headers: self.named_values(cx)?,
            });
        }
        let args = self
            .args
            .iter()
            .filter_map(|arg| {
                let value = arg.input.read(cx).value();
                (arg.explicit_empty || !value.is_empty()).then(|| value.to_string())
            })
            .collect();
        Ok(Transport::Stdio {
            command: self.command.read(cx).value().trim().to_owned(),
            args,
            env: self.named_values(cx)?,
        })
    }

    pub(super) fn save(&self, config: &mut Extensions, cx: &App) -> Result<()> {
        let name = self.name.read(cx).value().trim().to_owned();
        let transport = self.transport(cx)?;
        if !self.editing {
            return config.create_server(name, transport);
        }
        config
            .mcp_servers
            .get_mut(&name)
            .context(t("Server missing", "服务已移除"))?
            .transport = transport;
        Ok(())
    }

    pub(super) fn form(&self, mut form: Div, cx: &Context<Workspace>) -> (Div, Option<AnyElement>) {
        let name_label = t("Server name", "服务名称");
        form = form
            .child(hint(name_label, cx))
            .child(
                Input::new(&self.name)
                    .aria_label(name_label)
                    .disabled(self.editing),
            )
            .child(
                row().gap_2().children(
                    [(false, "stdio"), (true, "Streamable HTTP")]
                        .into_iter()
                        .map(|(http, label)| {
                            Button::new(label)
                                .label(label)
                                .small()
                                .when(http == self.http, |b| b.primary())
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if let Some(Editor::Server(editor)) =
                                        &mut s.settings.extensions.editor
                                    {
                                        editor.http = http;
                                        s.settings.extensions.error = None;
                                        cx.notify();
                                    }
                                }))
                        }),
                ),
            );
        if self.http {
            form = form
                .child(hint("URL", cx))
                .child(Input::new(&self.url).aria_label("URL"))
                .child(self.fields(ServerField::Header, cx));
        } else {
            let command_label = t("Command", "启动命令");
            form = form
                .child(hint(command_label, cx))
                .child(Input::new(&self.command).aria_label(command_label))
                .child(self.fields(ServerField::Argument, cx))
                .child(self.fields(ServerField::Environment, cx));
        }

        let mut status = None;
        if let Some(probe) = &self.probe
            && let Some(result) = &probe.result
            && self.transport(cx).as_ref().ok() == Some(&probe.transport)
        {
            match result {
                Err(error) => {
                    status = Some(error_message("mcp-test-error", error, cx).into_any_element());
                }
                Ok(tools) => {
                    let count = tools.len();
                    status = Some(
                        heading(tf!(
                            "Connected · {count} tools",
                            "连接成功 · {count} 个工具"
                        ))
                        .text_sm()
                        .into_any_element(),
                    );
                    for (index, (name, description)) in tools.iter().enumerate() {
                        form = form.child(
                            col()
                                .id(("mcp-tool", index))
                                .gap_1()
                                .child(heading(name.clone()).text_sm())
                                .when(!description.is_empty(), |item| {
                                    item.child(hint(description.clone(), cx))
                                }),
                        );
                    }
                }
            }
        }
        (form, status)
    }

    pub(super) fn test_button(&self, cx: &Context<Workspace>) -> Button {
        let busy = self.probe.as_ref().is_some_and(|p| p.result.is_none());
        Button::new("mcp-test")
            .disabled(busy)
            .label(if busy {
                t("Connecting…", "连接中…")
            } else {
                t("Test connection", "测试连接")
            })
            .on_click(cx.listener(|s, _, _, cx| s.test_server(cx)))
    }
}

impl Workspace {
    pub(super) fn open_server(
        &mut self,
        key: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let server = key.and_then(|key| self.settings.extensions.config.mcp_servers.get(key));
        let mut input = |placeholder: &'static str, value: &str| {
            let field = cx.new(|cx| {
                let mut input = InputState::new(w, cx).placeholder(placeholder);
                input.set_value(value.to_owned(), w, cx);
                input
            });
            cx.subscribe(&field, server_input_changed).detach();
            field
        };
        let mut editor = ServerEditor {
            editing: key.is_some(),
            name: input("playwright", key.unwrap_or_default()),
            http: false,
            command: input("npx", ""),
            url: input("https://example.org/mcp", ""),
            args: Vec::new(),
            env: Vec::new(),
            headers: Vec::new(),
            probe: None,
            scroll: ScrollHandle::new(),
            reveal: None,
        };
        if let Some(server) = server {
            match &server.transport {
                Transport::Stdio { command, args, env } => {
                    editor
                        .command
                        .update(cx, |field, cx| field.set_value(command.clone(), w, cx));
                    editor.args = args
                        .iter()
                        .enumerate()
                        .map(|(i, arg)| Argument::new(Some(arg), i, w, cx))
                        .collect();
                    editor.env = env
                        .iter()
                        .map(|(name, value)| NamedValue::new(name, value, false, w, cx))
                        .collect();
                }
                Transport::Http { url, headers } => {
                    editor.http = true;
                    editor
                        .url
                        .update(cx, |field, cx| field.set_value(url.clone(), w, cx));
                    editor.headers = headers
                        .iter()
                        .map(|(name, value)| NamedValue::new(name, value, true, w, cx))
                        .collect();
                }
            }
        }
        if editor.args.is_empty() {
            editor.args = (0..2).map(|i| Argument::new(None, i, w, cx)).collect();
        }
        if editor.env.is_empty() {
            editor.env.push(NamedValue::new("", "", false, w, cx));
        }
        if editor.headers.is_empty() {
            editor.headers.push(NamedValue::new("", "", true, w, cx));
        }
        self.settings.extensions.editor = Some(Editor::Server(editor));
        self.settings.extensions.error = None;
        cx.notify();
    }

    fn test_server(&mut self, cx: &mut Context<Self>) {
        let Some(Editor::Server(editor)) = &mut self.settings.extensions.editor else {
            return;
        };
        let transport = match editor.transport(cx) {
            Ok(transport) => transport,
            Err(error) => return self.extension_result(Err(error), cx),
        };
        self.settings.extensions.error = None;
        let id = editor.name.entity_id();
        editor.probe = Some(Probe {
            transport: transport.clone(),
            result: None,
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    transport
                        .test_connection()
                        .map(|tools| {
                            tools
                                .into_iter()
                                .map(|tool| {
                                    (
                                        tool.name.into_owned(),
                                        tool.description.unwrap_or_default().into_owned(),
                                    )
                                })
                                .collect()
                        })
                        .map_err(|err| format!("{err:#}"))
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if let Some(Editor::Server(editor)) = &mut s.settings.extensions.editor
                    && editor.name.entity_id() == id
                    && let Some(probe) = &mut editor.probe
                {
                    probe.result = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
