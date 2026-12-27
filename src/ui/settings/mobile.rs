use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::assets::IconName;
use yi_session::{
    i18n::{is_zh, t},
    tf,
};

const LOCAL_GATEWAY: &str = "http://127.0.0.1:8788";

#[derive(Deserialize)]
struct Gateway {
    origin: String,
    workspace: String,
    online: bool,
    active: usize,
    expires: i64,
    image: Option<String>,
    token: Option<String>,
}

impl Gateway {
    fn seconds_left(&self) -> i64 {
        let remaining = self
            .expires
            .saturating_sub(chrono::Utc::now().timestamp_millis());
        (remaining.max(0) + 999) / 1000
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Status,
    Generate,
    Token,
    Revoke,
}

fn request(action: Action) -> Result<(Gateway, Option<Arc<RenderImage>>)> {
    let path = match action {
        Action::Status => "status",
        Action::Generate => "generate",
        Action::Token => "token",
        Action::Revoke => "revoke",
    };
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .new_agent();
    let mut response = agent
        .post(format!("{LOCAL_GATEWAY}/{path}"))
        .header("Origin", LOCAL_GATEWAY)
        .header("X-Yi-Local", "1")
        .send_empty()?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(128 * 1024)
        .read_to_vec()?;
    let mut gateway: Gateway = serde_json::from_slice(&bytes)?;
    let qr = if action == Action::Generate {
        let png = gateway
            .image
            .take()
            .context(t("Missing QR code", "缺少二维码"))?;
        let data = png
            .strip_prefix("data:image/png;base64,")
            .context(t("Invalid QR code format", "二维码格式无效"))?;
        Some(crate::file_preview::render_png_bytes(
            &STANDARD.decode(data)?,
        )?)
    } else {
        None
    };
    Ok((gateway, qr))
}

#[derive(Default)]
struct MobilePage {
    gateway: Option<Gateway>,
    qr: Option<Arc<RenderImage>>,
    notice: Option<&'static str>,
    busy: bool,
    task: Option<Task<()>>,
}

pub(super) fn page(window: &mut Window, cx: &mut Context<Workspace>) -> Div {
    // 离开此页时 GPUI 释放页面状态，一并停止查询并丢弃二维码。
    let page = window.use_keyed_state("mobile-pairing", cx, |_, cx| {
        let mut page = MobilePage::default();
        page.run(Action::Status, cx);
        page
    });
    col().child(page)
}

impl MobilePage {
    fn run(&mut self, mut action: Action, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice = None;
        if action != Action::Status {
            cx.notify();
        }
        // 操作替换上一次的轮询任务，旧状态响应不会覆盖新二维码。
        self.task = Some(cx.spawn(async move |this, cx| {
            loop {
                let result = cx
                    .background_executor()
                    .spawn(async move { request(action) })
                    .await;
                let Ok(delay) = this.update(cx, |page, cx| {
                    page.busy = false;
                    match result {
                        Ok((mut gateway, image)) => {
                            page.apply(action, &mut gateway, image, cx);
                            page.gateway = Some(gateway);
                        }
                        Err(_) => {
                            page.qr = None;
                            page.gateway = None;
                            if action != Action::Status {
                                page.notice = Some(t(
                                    "Action result unknown. Please check the local gateway and active authorizations.",
                                    "操作结果未知，请检查本机网关和授权数量。",
                                ));
                            }
                        }
                    }
                    cx.notify();
                    if page.qr.is_some() { 1 } else { 5 }
                }) else {
                    break;
                };
                cx.background_executor()
                    .timer(Duration::from_secs(delay))
                    .await;
                action = Action::Status;
            }
        }));
    }

    fn apply(
        &mut self,
        action: Action,
        gateway: &mut Gateway,
        image: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        if let Some(image) = image {
            self.qr = Some(image);
        } else if self.qr.is_some()
            && let Some(old) = &self.gateway
            && (old.expires != gateway.expires || old.seconds_left() == 0)
        {
            self.qr = None;
            self.notice = Some(if old.seconds_left() == 0 {
                t(
                    "QR code expired. Please generate a new one.",
                    "二维码已过期，请重新生成。",
                )
            } else {
                t(
                    "QR code was used or refreshed.",
                    "二维码已使用或已更新。",
                )
            });
        }
        if action == Action::Revoke {
            self.notice = Some(t("All authorizations revoked.", "已撤销全部授权。"));
        } else if action == Action::Token
            && let Some(token) = gateway.token.take()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(token));
            self.notice = Some(t(
                "Access token copied. Paste it into the token field on your phone.",
                "访问令牌已复制，请粘贴到手机的访问令牌框。",
            ));
        }
    }

    fn confirm_revoke(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            t("Revoke all mobile authorizations?", "撤销全部移动端授权？"),
            Some(t(
                "All access tokens and pending QR codes will be invalidated immediately. Paired phones will need to scan again.",
                "所有访问令牌和待用二维码将立即失效，已配对的手机需要重新扫码。",
            )),
            &[t("Revoke All", "撤销全部授权"), t("Cancel", "取消")],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |page, cx| page.run(Action::Revoke, cx));
            }
        })
        .detach();
    }
}

impl Render for MobilePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = col()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .gap_4()
            .child(heading(t("Mobile", "移动端")));
        let card = || {
            col()
                .px_4()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .bg(Surfaces::new(cx).card)
        };
        let Some(gateway) = &self.gateway else {
            let (status, detail) = if self.busy {
                (t("Checking local gateway…", "正在检查本机网关…"), String::new())
            } else if let Some(state) = cx.try_global::<crate::mobile_gateway::Status>() {
                (state.title, state.detail.clone())
            } else {
                (
                    t("Local gateway disconnected", "本机网关未连接"),
                    t(
                        "Configure mobile-gateway.json in the data directory and restart to connect.",
                        "在数据目录配置 mobile-gateway.json 并重启即可连接。",
                    )
                    .into(),
                )
            };
            return page
                .child(
                    card().child(option_row_with_hint(
                        status,
                        detail,
                        Button::new("mobile-retry")
                            .outline()
                            .label(t("Retry", "重新检测"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|page, _, _, cx| page.run(Action::Status, cx))),
                        cx,
                    )),
                )
                .when_some(self.notice, |d, text| d.child(hint(text, cx)));
        };
        let online = gateway.online;
        let status = if online {
            t("Cloud connected", "云端已连接")
        } else {
            t("Connecting to cloud…", "正在连接云端…")
        };
        let label = if self.qr.is_some() {
            t("Refresh QR Code", "刷新二维码")
        } else {
            t("Generate Pairing QR Code", "生成配对二维码")
        };
        let active_tokens_hint = if is_zh() {
            format!("{} 个有效令牌 · 撤销前持续有效", gateway.active)
        } else if gateway.active == 1 {
            "1 active token · Valid until revoked".to_owned()
        } else {
            format!("{} active tokens · Valid until revoked", gateway.active)
        };
        page.child(
            card()
                .child(option_row_with_hint(
                    t("Workbench URL", "工作台地址"),
                    gateway.origin.clone(),
                    row()
                        .gap_2()
                        .whitespace_nowrap()
                        .child(dot(online, cx))
                        .child(status),
                    cx,
                ))
                .child(
                    col()
                        .w_full()
                        .min_w_0()
                        .py_3()
                        .gap_1()
                        .text_sm()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(option_label(t("Authorization scope", "授权范围")))
                        .child(hint(
                            tf!(
                                "{} · Manage sessions, switch models, and send/receive messages",
                                "{} · 可管理会话、调整模型与收发消息",
                                gateway.workspace
                            ),
                            cx,
                        )),
                ),
        )
        .child(
            card()
                .py_4()
                .items_center()
                .gap_3()
                .when(online, |c| {
                    c.when_some(self.qr.clone(), |c, qr| {
                        c.child(img(qr).size(px(224.))).child(hint(
                            tf!(
                                "Single-use, expires in {}s",
                                "单次有效，{} 秒后过期",
                                gateway.seconds_left()
                            ),
                            cx,
                        ))
                    })
                })
                .child(hint(
                    t(
                        "Scan with the yi-code mobile app or system camera to pair",
                        "用手机 yi-code 或系统相机扫码配对",
                    ),
                    cx,
                ))
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            Button::new("mobile-generate")
                                .primary()
                                .icon(IconName::QrCode)
                                .label(label)
                                .accessibility_label(label)
                                .disabled(self.busy || !online)
                                .on_click(
                                    cx.listener(|page, _, _, cx| page.run(Action::Generate, cx)),
                                ),
                        )
                        .child(
                            Button::new("mobile-token")
                                .outline()
                                .label(t("Generate & Copy Token", "生成并复制令牌"))
                                .disabled(self.busy || !online)
                                .on_click(
                                    cx.listener(|page, _, _, cx| page.run(Action::Token, cx)),
                                ),
                        ),
                )
                .when_some(self.notice, |c, text| c.child(hint(text, cx))),
        )
        .child(
            card().child(option_row_with_hint(
                t("Access authorizations", "访问授权"),
                active_tokens_hint,
                Button::new("mobile-revoke")
                    .outline()
                    .label(t("Revoke All", "撤销全部授权"))
                    .disabled(self.busy || (gateway.active == 0 && gateway.seconds_left() == 0))
                    .on_click(cx.listener(|page, _, w, cx| page.confirm_revoke(w, cx))),
                cx,
            )),
        )
    }
}
