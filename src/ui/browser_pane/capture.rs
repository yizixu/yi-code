use super::*;
use anyhow::{Context as _, Result, ensure};
use image::{ImageEncoder, ImageFormat, codecs::png::PngEncoder};
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use yi_session::{i18n::t, tf};

const ANNOTATION_OVERLAY_JS: &str = include_str!("annotation_overlay.js");
const ANNOTATION_MSG_TYPE: &str = "yi_code_annotation";

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
pub(super) struct CssRect {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) width: f64,
    pub(super) height: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AnnotatedElement {
    #[serde(default)]
    pub(super) id: String,
    #[serde(default)]
    pub(super) tag_name: String,
    #[serde(default)]
    pub(super) selector: String,
    #[serde(default)]
    pub(super) text: String,
    #[serde(default)]
    pub(super) html_preview: String,
    #[serde(default)]
    pub(super) styles: String,
    #[serde(default)]
    pub(super) rect: CssRect,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AnnotatedRegion {
    #[serde(default)]
    pub(super) id: String,
    #[serde(default)]
    pub(super) rect: CssRect,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AnnotatedStroke {
    #[serde(default)]
    pub(super) id: String,
    #[serde(default)]
    pub(super) color: String,
    #[serde(default)]
    pub(super) width: f64,
    #[serde(default)]
    pub(super) point_count: usize,
    #[serde(default)]
    pub(super) bounds: CssRect,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AnnotatedStyleChange {
    #[serde(default)]
    pub(super) target_id: String,
    #[serde(default)]
    pub(super) selector: String,
    #[serde(default)]
    pub(super) property: String,
    #[serde(default)]
    pub(super) previous_value: String,
    #[serde(default)]
    pub(super) value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AnnotationPayload {
    #[serde(default)]
    pub(super) page_url: String,
    #[serde(default)]
    pub(super) page_title: String,
    #[serde(default)]
    pub(super) comment: String,
    #[serde(default)]
    pub(super) elements: Vec<AnnotatedElement>,
    #[serde(default)]
    pub(super) regions: Vec<AnnotatedRegion>,
    #[serde(default)]
    pub(super) strokes: Vec<AnnotatedStroke>,
    #[serde(default)]
    pub(super) style_changes: Vec<AnnotatedStyleChange>,
}

fn default_dpr() -> f64 {
    1.0
}

#[derive(Debug, Deserialize)]
struct AnnotationEnvelope {
    #[serde(rename = "type")]
    msg_type: String,
    action: String,
    #[serde(default)]
    payload: Option<AnnotationPayload>,
    #[serde(rename = "screenshotRect", default)]
    screenshot_rect: Option<CssRect>,
    #[serde(rename = "targetRects", default)]
    target_rects: Vec<CssRect>,
    #[serde(rename = "devicePixelRatio", default = "default_dpr")]
    device_pixel_ratio: f64,
    #[serde(rename = "viewportWidth", default)]
    viewport_width: f64,
    #[serde(rename = "viewportHeight", default)]
    viewport_height: f64,
}

#[derive(Debug, PartialEq)]
pub(super) enum AnnotationMessage {
    Cancel,
    Submit {
        payload: Box<AnnotationPayload>,
        screenshot_rect: Option<CssRect>,
        target_rects: Vec<CssRect>,
        device_pixel_ratio: f64,
        viewport_width: f64,
        viewport_height: f64,
    },
}

pub(super) fn parse_annotation_message(raw: &str) -> Option<AnnotationMessage> {
    let env: AnnotationEnvelope = serde_json::from_str(raw).ok()?;
    if env.msg_type != ANNOTATION_MSG_TYPE {
        return None;
    }
    match env.action.as_str() {
        "cancel" => Some(AnnotationMessage::Cancel),
        "submit" => Some(AnnotationMessage::Submit {
            payload: Box::new(env.payload?),
            screenshot_rect: env.screenshot_rect,
            target_rects: env.target_rects,
            device_pixel_ratio: env.device_pixel_ratio,
            viewport_width: env.viewport_width,
            viewport_height: env.viewport_height,
        }),
        _ => None,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AnnotationThemePayload {
    color_scheme: &'static str,
    radius: &'static str,
    background: String,
    foreground: String,
    popover: String,
    popover_foreground: String,
    primary: String,
    primary_foreground: String,
    muted: String,
    muted_foreground: String,
    accent: String,
    accent_foreground: String,
    border: String,
    input: String,
    ring: String,
}

fn hsla_to_css_rgba(color: Hsla) -> String {
    let rgba = color.to_rgb();
    let r = (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = rgba.a.clamp(0.0, 1.0);
    if (a - 1.0).abs() < 1e-3 {
        format!("rgb({r}, {g}, {b})")
    } else {
        format!("rgba({r}, {g}, {b}, {a:.3})")
    }
}

fn build_theme_json(cx: &App) -> String {
    let theme = cx.theme();
    let payload = AnnotationThemePayload {
        color_scheme: if theme.is_dark() { "dark" } else { "light" },
        radius: "10px",
        background: hsla_to_css_rgba(theme.background),
        foreground: hsla_to_css_rgba(theme.foreground),
        popover: hsla_to_css_rgba(theme.popover),
        popover_foreground: hsla_to_css_rgba(theme.popover_foreground),
        primary: hsla_to_css_rgba(theme.ring),
        primary_foreground: hsla_to_css_rgba(theme.primary_foreground),
        muted: hsla_to_css_rgba(theme.secondary),
        muted_foreground: hsla_to_css_rgba(theme.muted_foreground),
        accent: hsla_to_css_rgba(theme.list_hover),
        accent_foreground: hsla_to_css_rgba(theme.foreground),
        border: hsla_to_css_rgba(theme.border),
        input: hsla_to_css_rgba(theme.input),
        ring: hsla_to_css_rgba(theme.ring),
    };
    serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned())
}

pub(super) fn push_annotation_theme(wv: &NativeWebView, cx: &App) {
    let theme_json = build_theme_json(cx);
    let script =
        format!("window.__yiCodeAnnotation && window.__yiCodeAnnotation.applyTheme({theme_json});");
    let _ = wv.execute_script_async(&script);
}

/// Crops a full-viewport WebView2 PNG capture to `crop_rect` using T3 Code's exact
/// `cropAnnotationScreenshot` semantics (CSS px scaled into image pixels, skipping
/// captures where every target lies completely offscreen).
pub(super) fn crop_annotation_png(
    png_bytes: &[u8],
    crop_rect: Option<CssRect>,
    device_pixel_ratio: f64,
    viewport_width: f64,
    viewport_height: f64,
    target_rects: &[CssRect],
) -> Result<Option<Vec<u8>>> {
    let rgba = image::load_from_memory_with_format(png_bytes, ImageFormat::Png)
        .context(t("Failed to decode webpage screenshot", "无法解码网页截图"))?
        .to_rgba8();
    let full_w = rgba.width();
    let full_h = rgba.height();
    ensure!(
        full_w > 0 && full_h > 0,
        "{}",
        t("Invalid webpage screenshot dimensions", "网页截图尺寸无效")
    );

    let fallback_scale = if device_pixel_ratio.is_finite() && device_pixel_ratio > 0.0 {
        device_pixel_ratio
    } else {
        1.0
    };
    let scale_x = if viewport_width.is_finite() && viewport_width > 1.0 {
        f64::from(full_w) / viewport_width
    } else {
        fallback_scale
    };
    let scale_y = if viewport_height.is_finite() && viewport_height > 1.0 {
        f64::from(full_h) / viewport_height
    } else {
        fallback_scale
    };

    // Match T3 Code: if every target is scrolled completely outside the viewport, don't attach
    // an unrelated clamped strip.
    if !target_rects.is_empty() {
        let any_visible = target_rects.iter().any(|r| {
            (r.width > 0.0 || r.height > 0.0)
                && r.x * scale_x < f64::from(full_w)
                && r.y * scale_y < f64::from(full_h)
                && (if r.width == 0.0 {
                    r.x >= 0.0
                } else {
                    r.x + r.width > 0.0
                })
                && (if r.height == 0.0 {
                    r.y >= 0.0
                } else {
                    r.y + r.height > 0.0
                })
        });
        if !any_visible {
            return Ok(None);
        }
    }

    let Some(rect) = crop_rect.filter(|r| {
        r.x.is_finite()
            && r.y.is_finite()
            && r.width.is_finite()
            && r.height.is_finite()
            && r.width > 0.0
            && r.height > 0.0
    }) else {
        return Ok(Some(png_bytes.to_vec()));
    };

    let x = (rect.x * scale_x).floor().max(0.0) as u32;
    let y = (rect.y * scale_y).floor().max(0.0) as u32;
    let right = ((rect.x + rect.width) * scale_x)
        .ceil()
        .clamp(0.0, f64::from(full_w)) as u32;
    let bottom = ((rect.y + rect.height) * scale_y)
        .ceil()
        .clamp(0.0, f64::from(full_h)) as u32;
    if right <= x || bottom <= y {
        return Ok(None);
    }

    let cropped = image::imageops::crop_imm(&rgba, x, y, right - x, bottom - y).to_image();
    let mut out = Vec::new();
    let encoder = PngEncoder::new(Cursor::new(&mut out));
    encoder
        .write_image(
            cropped.as_raw(),
            cropped.width(),
            cropped.height(),
            image::ExtendedColorType::Rgba8,
        )
        .context(t(
            "Failed to encode cropped annotation PNG",
            "编码标注裁剪 PNG 失败",
        ))?;
    Ok(Some(out))
}

pub(super) fn format_annotation_reference(payload: &AnnotationPayload) -> String {
    let mut lines = Vec::new();
    let trimmed_url = payload.page_url.trim();
    let trimmed_title = payload.page_title.trim();

    if !trimmed_title.is_empty() && !trimmed_url.is_empty() {
        lines.push(tf!(
            "Webpage Annotation: \"{trimmed_title}\" ({trimmed_url})",
            "网页标注：「{trimmed_title}」({trimmed_url})"
        ));
    } else if !trimmed_url.is_empty() {
        lines.push(tf!(
            "Webpage Annotation: {trimmed_url}",
            "网页标注：{trimmed_url}"
        ));
    } else {
        lines.push(t("Webpage Annotation: Current Page", "网页标注：当前页面").to_owned());
    }

    if !payload.elements.is_empty() {
        lines.push(tf!(
            "Selected Elements ({}):",
            "选中元素（{} 个）：",
            payload.elements.len()
        ));
        for el in &payload.elements {
            let selector = if !el.selector.trim().is_empty() {
                el.selector.trim()
            } else if !el.tag_name.trim().is_empty() {
                el.tag_name.trim()
            } else {
                "element"
            };
            let w = el.rect.width.round().max(0.0) as u32;
            let h = el.rect.height.round().max(0.0) as u32;
            let mut item = format!("- `{selector}` ({w}×{h}px)");
            if !el.text.trim().is_empty() {
                item.push_str(&tf!(" — \"{}\"", " — 「{}」", el.text.trim()));
            }
            lines.push(item);
            if !el.styles.trim().is_empty() {
                lines.push(tf!(
                    "  - Styles: `{}`",
                    "  - 样式：`{}`",
                    el.styles.trim()
                ));
            }
            if !el.html_preview.trim().is_empty() {
                let preview = el.html_preview.trim();
                let short = if preview.chars().count() > 220 {
                    let s: String = preview.chars().take(220).collect();
                    format!("{s}…")
                } else {
                    preview.to_owned()
                };
                lines.push(tf!("  - HTML: `{short}`", "  - HTML：`{short}`"));
            }
        }
    }

    if !payload.regions.is_empty() {
        let desc: Vec<String> = payload
            .regions
            .iter()
            .map(|r| {
                format!(
                    "({}, {}, {}×{}px)",
                    r.rect.x.round() as i32,
                    r.rect.y.round() as i32,
                    r.rect.width.round().max(0.0) as u32,
                    r.rect.height.round().max(0.0) as u32
                )
            })
            .collect();
        let sep = t(", ", "、");
        lines.push(tf!(
            "Selected Regions: {}",
            "框选区域：{}",
            desc.join(sep)
        ));
    }

    if !payload.strokes.is_empty() {
        lines.push(tf!(
            "Freehand Annotations: {} (see attached screenshot)",
            "自由涂鸦标注：{} 处（详见附带截图）",
            payload.strokes.len()
        ));
    }

    if !payload.style_changes.is_empty() {
        lines.push(t("Style Adjustment Suggestions:", "样式微调建议：").to_owned());
        for change in &payload.style_changes {
            let target = if !change.selector.trim().is_empty() {
                format!("`{}` ", change.selector.trim())
            } else {
                String::new()
            };
            lines.push(format!(
                "- {target}`{}`: `{}` → `{}`",
                change.property.trim(),
                change.previous_value.trim(),
                change.value.trim()
            ));
        }
    }

    lines.join("\n")
}

pub(super) fn build_annotation_context(
    payload: &AnnotationPayload,
) -> crate::attachment::ContextAttachment {
    let summary = if !payload.page_title.trim().is_empty() {
        payload.page_title.trim().to_owned()
    } else {
        payload.page_url.trim().to_owned()
    };
    crate::attachment::ContextAttachment {
        label: t("Webpage Annotation", "网页标注").to_owned(),
        summary,
        content: format_annotation_reference(payload),
    }
}

#[cfg(test)]
pub(super) fn format_annotation_prompt(payload: &AnnotationPayload) -> String {
    merge_composer_text(&format_annotation_reference(payload), &payload.comment)
}

pub(in crate::ui) fn merge_composer_text(existing: &str, addition: &str) -> String {
    let addition = addition.trim();
    if addition.is_empty() {
        return existing.to_owned();
    }
    if existing.trim().is_empty() {
        addition.to_owned()
    } else {
        format!("{}\n\n{}", existing.trim_end(), addition)
    }
}

impl Workspace {
    pub(in crate::ui) fn is_browser_annotating(&self) -> bool {
        self.browser.annotating_tab.is_some()
    }

    pub(in crate::ui) fn toggle_browser_annotation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_id = self
            .browser
            .groups
            .get(&self.browser_scope())
            .and_then(BrowserGroup::active_tab)
            .map(|tab| tab.id);
        if active_id.is_some() && self.browser.annotating_tab == active_id {
            self.cancel_browser_annotation(window, cx);
        } else {
            self.start_browser_annotation(window, cx);
        }
    }

    pub(in crate::ui) fn start_browser_annotation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.panels.open || self.active_side_tab() != Some(SideTab::Browser) {
            self.click(Click::SideTab(SideTab::Browser), window, cx);
        }

        // Tear down any existing annotation on another tab first.
        if self.browser.annotating_tab.is_some() {
            self.cancel_browser_annotation(window, cx);
        }

        let scope = self.browser_scope();
        let Some((tab_id, wv)) = self
            .browser
            .groups
            .get(&scope)
            .and_then(BrowserGroup::active_tab)
            .and_then(|tab| tab.ready_native().map(|wv| (tab.id, wv.clone())))
        else {
            self.push_notice(
                notices::NoticeLevel::Info,
                t(
                    "Open a webpage first before using page annotation",
                    "请先打开任意网页后再使用页面标注功能",
                ),
                cx,
            );
            return;
        };

        let theme_json = build_theme_json(cx);
        let script = format!(
            "{ANNOTATION_OVERLAY_JS}\nwindow.__yiCodeAnnotation && window.__yiCodeAnnotation.start({theme_json}, false);"
        );
        if let Err(err) = wv.execute_script_async(&script) {
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!("Failed to start page annotation: {err:#}", "启动页面标注失败：{err:#}"),
                cx,
            );
            return;
        }
        wv.focus();
        self.browser.annotating_tab = Some(tab_id);
        cx.notify();
    }

    pub(in crate::ui) fn cancel_browser_annotation(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browser.annotation_capture_task = None;
        let Some(tab_id) = self.browser.annotating_tab.take() else {
            return;
        };
        if let Some(wv) = self.find_ready_browser_webview(tab_id) {
            let _ = wv.execute_script_async(
                "window.__yiCodeAnnotation && window.__yiCodeAnnotation.teardown(false);",
            );
            wv.focus_parent();
        }
        cx.notify();
    }

    pub(super) fn handle_browser_web_message(
        &mut self,
        tab_id: Uuid,
        raw: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.browser.annotating_tab != Some(tab_id) {
            return;
        }
        let Some(msg) = parse_annotation_message(&raw) else {
            return;
        };
        match msg {
            AnnotationMessage::Cancel => {
                if self.browser.annotating_tab == Some(tab_id) {
                    self.browser.annotating_tab = None;
                    self.browser.annotation_capture_task = None;
                    if let Some(wv) = self.find_ready_browser_webview(tab_id) {
                        wv.focus_parent();
                    }
                    cx.notify();
                }
            }
            AnnotationMessage::Submit {
                payload,
                screenshot_rect,
                target_rects,
                device_pixel_ratio,
                viewport_width,
                viewport_height,
            } => {
                let Some(wv) = self.find_ready_browser_webview(tab_id) else {
                    self.browser.annotating_tab = None;
                    cx.notify();
                    return;
                };
                let rx = match wv.capture_preview_png_async() {
                    Ok(rx) => rx,
                    Err(err) => {
                        let _ = wv.execute_script_async(
                            "window.__yiCodeAnnotation && window.__yiCodeAnnotation.restoreAfterError();",
                        );
                        self.push_notice(
                            notices::NoticeLevel::Error,
                            tf!(
                                "Failed to capture annotated region: {err:#}",
                                "截取标注区域失败：{err:#}"
                            ),
                            cx,
                        );
                        return;
                    }
                };
                self.browser.annotation_capture_task =
                    Some(cx.spawn_in(window, async move |this, cx| {
                        let captured = rx.recv().await;
                        let cropped = match captured {
                            Ok(Ok(bytes)) => {
                                cx.background_executor()
                                    .spawn(async move {
                                        crop_annotation_png(
                                            &bytes,
                                            screenshot_rect,
                                            device_pixel_ratio,
                                            viewport_width,
                                            viewport_height,
                                            &target_rects,
                                        )
                                        .map_err(|e| format!("{e:#}"))
                                    })
                                    .await
                            }
                            Ok(Err(err)) => Err(err),
                            Err(_) => Err(t(
                                "Webpage screenshot task was interrupted unexpectedly",
                                "网页截图任务意外中断",
                            )
                            .to_owned()),
                        };
                        let _ = this.update_in(cx, |s, w, cx| {
                            s.browser.annotation_capture_task = None;
                            let screenshot_png = match cropped {
                                Ok(opt) => opt,
                                Err(err) => {
                                    s.push_notice(
                                        notices::NoticeLevel::Warning,
                                        tf!(
                                            "Region capture failed; inserting annotation text only: {err}",
                                            "选区截图失败，将仅带入标注文字：{err}"
                                        ),
                                        cx,
                                    );
                                    None
                                }
                            };
                            let context = build_annotation_context(&payload);
                            match s.insert_browser_selection_into_composer(
                                context,
                                payload.comment.clone(),
                                screenshot_png,
                                w,
                                cx,
                            ) {
                                Ok(message) => {
                                    if s.browser.annotating_tab == Some(tab_id) {
                                        s.browser.annotating_tab = None;
                                    }
                                    if let Some(wv) = s.find_ready_browser_webview(tab_id) {
                                        let _ = wv.execute_script_async(
                                            "window.__yiCodeAnnotation && window.__yiCodeAnnotation.teardown(false);",
                                        );
                                        wv.focus_parent();
                                    }
                                    s.push_notice(notices::NoticeLevel::Success, message, cx);
                                }
                                Err(reason) => {
                                    if let Some(wv) = s.find_ready_browser_webview(tab_id) {
                                        let _ = wv.execute_script_async(
                                            "window.__yiCodeAnnotation && window.__yiCodeAnnotation.restoreAfterError();",
                                        );
                                    }
                                    s.push_notice(notices::NoticeLevel::Warning, reason, cx);
                                }
                            }
                            cx.notify();
                        });
                    }));
            }
        }
    }

    fn find_ready_browser_webview(&self, tab_id: Uuid) -> Option<Rc<native::NativeWebView>> {
        self.browser
            .groups
            .values()
            .flat_map(|g| g.tabs.iter())
            .find(|t| t.id == tab_id)
            .and_then(|t| t.ready_native().cloned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    fn make_png(w: u32, h: u32) -> Vec<u8> {
        let mut img = RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                img.put_pixel(x, y, Rgba([x as u8, y as u8, 200, 255]));
            }
        }
        let mut bytes = Vec::new();
        PngEncoder::new(Cursor::new(&mut bytes))
            .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgba8)
            .unwrap();
        bytes
    }

    #[::core::prelude::v1::test]
    fn crop_annotation_png_scales_css_rect_and_rejects_offscreen_targets() {
        // 200x100 physical PNG for a 100x50 CSS viewport (2x scale)
        let png = make_png(200, 100);
        let rect = CssRect {
            x: 10.0,
            y: 5.0,
            width: 40.0,
            height: 20.0,
        };
        let cropped = crop_annotation_png(&png, Some(rect), 2.0, 100.0, 50.0, &[rect])
            .unwrap()
            .expect("cropped png");
        let decoded = image::load_from_memory(&cropped).unwrap().to_rgba8();
        assert_eq!((decoded.width(), decoded.height()), (80, 40));

        // Completely offscreen target returns Ok(None)
        let offscreen = CssRect {
            x: 300.0,
            y: 300.0,
            width: 20.0,
            height: 20.0,
        };
        assert_eq!(
            crop_annotation_png(&png, Some(offscreen), 2.0, 100.0, 50.0, &[offscreen]).unwrap(),
            None
        );
    }

    #[::core::prelude::v1::test]
    fn parses_annotation_web_messages_and_ignores_foreign_payloads() {
        assert_eq!(
            parse_annotation_message(r#"{"type":"other","action":"cancel"}"#),
            None
        );
        assert_eq!(
            parse_annotation_message(r#"{"type":"yi_code_annotation","action":"cancel"}"#),
            Some(AnnotationMessage::Cancel)
        );
        let submit = r#"{
            "type": "yi_code_annotation",
            "action": "submit",
            "payload": {
                "pageUrl": "http://localhost:5173",
                "pageTitle": "Demo",
                "comment": "改大圆角",
                "elements": [{
                    "id": "element_1",
                    "tagName": "button",
                    "selector": "button#save",
                    "text": "保存",
                    "htmlPreview": "<button id=\"save\">保存</button>",
                    "styles": "border-radius:4px",
                    "rect": { "x": 10, "y": 20, "width": 80, "height": 32 }
                }],
                "regions": [],
                "strokes": [],
                "styleChanges": [{
                    "targetId": "element_1",
                    "selector": "button#save",
                    "property": "border-radius",
                    "previousValue": "4px",
                    "value": "12px"
                }]
            },
            "screenshotRect": { "x": 0, "y": 0, "width": 120, "height": 80 },
            "targetRects": [{ "x": 10, "y": 20, "width": 80, "height": 32 }],
            "devicePixelRatio": 1.25,
            "viewportWidth": 400,
            "viewportHeight": 600
        }"#;
        match parse_annotation_message(submit) {
            Some(AnnotationMessage::Submit {
                payload,
                device_pixel_ratio,
                ..
            }) => {
                assert_eq!(payload.elements.len(), 1);
                assert_eq!(payload.style_changes.len(), 1);
                assert_eq!(payload.comment, "改大圆角");
                assert!((device_pixel_ratio - 1.25).abs() < 1e-6);
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }

    #[::core::prelude::v1::test]
    fn formats_annotation_prompt_with_elements_regions_strokes_and_style_diffs() {
        let payload = AnnotationPayload {
            page_url: "http://localhost:5173/checkout".into(),
            page_title: "Checkout".into(),
            comment: "请把按钮改为紫色圆角".into(),
            elements: vec![AnnotatedElement {
                id: "element_1".into(),
                tag_name: "button".into(),
                selector: "button#pay".into(),
                text: "立即支付".into(),
                html_preview: "<button id=\"pay\">立即支付</button>".into(),
                styles: "color:rgb(255,255,255)".into(),
                rect: CssRect {
                    x: 10.0,
                    y: 20.0,
                    width: 120.0,
                    height: 40.0,
                },
            }],
            regions: vec![AnnotatedRegion {
                id: "region_1".into(),
                rect: CssRect {
                    x: 5.0,
                    y: 10.0,
                    width: 200.0,
                    height: 100.0,
                },
            }],
            strokes: vec![AnnotatedStroke {
                id: "stroke_1".into(),
                color: "#7c6ef6".into(),
                width: 4.0,
                point_count: 15,
                bounds: CssRect {
                    x: 0.0,
                    y: 0.0,
                    width: 50.0,
                    height: 50.0,
                },
            }],
            style_changes: vec![AnnotatedStyleChange {
                target_id: "element_1".into(),
                selector: "button#pay".into(),
                property: "border-radius".into(),
                previous_value: "6px".into(),
                value: "12px".into(),
            }],
        };
        let ctx = build_annotation_context(&payload);
        assert_eq!(ctx.label, "Webpage Annotation");
        assert_eq!(ctx.summary, "Checkout");
        assert!(!ctx.content.contains("请把按钮改为紫色圆角"));
        let attachments = crate::attachment::Attachments {
            contexts: vec![ctx],
            ..Default::default()
        };
        let combined = attachments.prompt_text("请把按钮改为紫色圆角");
        assert!(combined.starts_with("请把按钮改为紫色圆角\n\nWebpage Annotation: \"Checkout\""));
        assert!(combined.contains("`button#pay` `border-radius`: `6px` → `12px`"));

        let prompt = format_annotation_prompt(&payload);
        assert!(prompt.contains("\"Checkout\" (http://localhost:5173/checkout)"));
        assert!(prompt.contains("`button#pay` (120×40px) — \"立即支付\""));
        assert!(prompt.contains("Selected Regions: (5, 10, 200×100px)"));
        assert!(prompt.contains("Freehand Annotations: 1"));
        assert!(prompt.contains("`button#pay` `border-radius`: `6px` → `12px`"));
        assert!(prompt.contains("请把按钮改为紫色圆角"));
        assert_eq!(
            merge_composer_text("已有草稿", &prompt),
            format!("已有草稿\n\n{prompt}")
        );
    }
}
