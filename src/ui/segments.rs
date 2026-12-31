//! Theme and sizing shared by fixed tab lists and independently toggled choices.
use super::*;
use gpui::base::{Tab, Tabs, Toggle, ToggleGroup};

fn track<T: Styled>(group: T, surfaces: &Surfaces) -> T {
    group
        .flex()
        .items_center()
        .p_0p5()
        .gap_1()
        .rounded(px(9.))
        .bg(surfaces.inset)
        .border_1()
        .border_color(surfaces.line)
}

fn item<T: Styled + InteractiveElement>(
    control: T,
    selected: bool,
    surfaces: &Surfaces,
    cx: &App,
) -> T {
    let control = control
        .min_w_0()
        .h(px(26.))
        .px_2()
        .gap_1()
        .rounded(px(7.))
        .border_1()
        .text_xs()
        .line_height(relative(1.45))
        .cursor_pointer()
        .focus_visible(|style| style.border_color(cx.theme().ring));
    if selected {
        control
            .bg(surfaces.tint)
            .border_color(surfaces.accent_edge)
            .text_color(cx.theme().ring)
            .font_weight(FontWeight::SEMIBOLD)
    } else {
        control
            .border_color(transparent_black())
            .text_color(surfaces.sub)
            .hover(|style| style.bg(surfaces.over).text_color(surfaces.soft))
    }
}

pub(super) fn segmented_tabs(id: impl Into<ElementId>, surfaces: &Surfaces) -> Tabs {
    track(Tabs::new(id), surfaces).w_full()
}

pub(super) fn tab_item(
    id: impl Into<ElementId>,
    selected: bool,
    surfaces: &Surfaces,
    cx: &App,
) -> Tab {
    item(Tab::new(id).selected(selected), selected, surfaces, cx)
        .flex_1()
        .styles(|styles| styles.disabled(|style| style.cursor_default().opacity(0.55)))
}

pub(super) fn segmented_tab(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    surfaces: &Surfaces,
    cx: &App,
) -> Tab {
    let label = label.into();
    tab_item(id, selected, surfaces, cx)
        .accessibility_label(label.clone())
        .child(div().min_w_0().truncate().child(label))
}

pub(super) fn icon_tab(
    id: impl Into<ElementId>,
    label: &'static str,
    icon: Icon,
    selected: bool,
    surfaces: &Surfaces,
    cx: &App,
) -> Tab {
    tab_item(id, selected, surfaces, cx)
        .accessibility_label(label)
        .flex_auto()
        .child(icon.xsmall())
        .child(div().min_w_0().truncate().child(label))
}

pub(super) fn segmented_toggles(id: impl Into<ElementId>, surfaces: &Surfaces) -> ToggleGroup {
    track(ToggleGroup::new(id), surfaces)
}

pub(super) fn segmented_toggle(
    id: impl Into<ElementId>,
    pressed: bool,
    surfaces: &Surfaces,
    cx: &App,
) -> Toggle {
    item(Toggle::new(id).pressed(pressed), pressed, surfaces, cx)
        .styles(|styles| styles.disabled(|style| style.cursor_default().opacity(0.55)))
}

pub(super) fn agent_tabs(
    id: &'static str,
    title: &'static str,
    current: Agent,
    disabled: impl Fn(Agent) -> bool,
    select: fn(&mut Workspace, Agent, &mut Window, &mut Context<Workspace>),
    cx: &Context<Workspace>,
) -> Tabs {
    let surfaces = Surfaces::new(cx);
    segmented_tabs(id, &surfaces)
        .aria_label(title)
        .gap_0p5()
        .children(Agent::ALL.into_iter().enumerate().map(|(index, agent)| {
            let selected = current == agent;
            icon_tab(
                (id, index),
                agent.name(),
                agent_icon(agent, cx),
                selected,
                &surfaces,
                cx,
            )
            .px(px(4.))
            .gap(px(4.))
            .set_position(index + 1, Agent::ALL.len())
            .accessibility_label(format!("{title} · {}", agent.name()))
            .disabled(disabled(agent))
            .when(!selected, |tab| {
                tab.on_click(cx.listener(move |workspace, _, window, cx| {
                    select(workspace, agent, window, cx);
                    cx.notify();
                }))
            })
        }))
}
