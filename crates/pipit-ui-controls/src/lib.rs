use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{
    Button as KitButton, ButtonRounded, ButtonVariant, ButtonVariants,
};
use gpui_kit::component::menu::DropdownMenu;
use gpui_kit::component::{Disableable, Icon, Selectable, Sizable, Size};
use gpui_kit::*;

#[derive(Clone, Copy)]
pub struct ButtonMetrics {
    pub height: Pixels,
    pub radius: Pixels,
    pub font_size: Pixels,
}

impl Global for ButtonMetrics {}

impl Default for ButtonMetrics {
    fn default() -> Self {
        Self {
            height: px(28.0),
            radius: px(8.0),
            font_size: px(12.0),
        }
    }
}

#[derive(IntoElement)]
pub struct Button {
    inner: KitButton,
    label: Option<SharedString>,
    has_children: bool,
    preserve_layout: bool,
    has_accessibility_label: bool,
}

macro_rules! forward {
    ($($method:ident($($argument:ident: $argument_type:ty),*);)*) => {
        $(pub fn $method(mut self, $($argument: $argument_type),*) -> Self {
            self.inner = self.inner.$method($($argument),*);
            self
        })*
    };
}

impl Button {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            inner: KitButton::new(id),
            label: None,
            has_children: false,
            preserve_layout: false,
            has_accessibility_label: false,
        }
    }

    pub fn preserve_layout(mut self) -> Self {
        self.preserve_layout = true;
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        let full_label = label.into();
        if !self.has_accessibility_label {
            self.inner = self.inner.accessibility_label(full_label.clone());
        }
        self.label = Some(full_label);
        self
    }

    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.inner = self.inner.icon(icon.into());
        self
    }

    pub fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.inner = self.inner.accessibility_label(label);
        self.has_accessibility_label = true;
        self
    }

    forward! {
        outline();
        rounded(rounded: impl Into<ButtonRounded>);
        accessibility_id(id: impl Into<SharedString>);
        tooltip(tooltip: impl Into<SharedString>);
        tooltip_placement(placement: gpui_kit::base::Placement);
        tooltip_show_delay(delay: std::time::Duration);
        tooltip_with_action(tooltip: impl Into<SharedString>, action: &dyn Action, context: Option<&str>);
        loading(loading: bool);
        loading_icon(icon: impl Into<Icon>);
        compact();
        on_click(handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static);
        on_hover(handler: impl Fn(&bool, &mut Window, &mut App) + 'static);
        track_focus(focus_handle: &FocusHandle);
        aria_expanded(expanded: bool);
        tab_index(tab_index: isize);
        tab_stop(tab_stop: bool);
        dropdown_caret(dropdown_caret: bool);
        toggled(toggled: bool);
    }
}

impl Styled for Button {
    fn style(&mut self) -> &mut StyleRefinement {
        self.inner.style()
    }
}

impl InteractiveElement for Button {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.inner.interactivity()
    }
}

impl ParentElement for Button {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        let elements = elements.into_iter().collect::<Vec<_>>();
        self.has_children |= !elements.is_empty();
        self.inner.extend(elements);
    }
}

impl Disableable for Button {
    fn disabled(mut self, disabled: bool) -> Self {
        self.inner = self.inner.disabled(disabled);
        self
    }
}

impl Selectable for Button {
    fn selected(mut self, selected: bool) -> Self {
        self.inner = self.inner.selected(selected);
        self
    }

    fn is_selected(&self) -> bool {
        self.inner.is_selected()
    }

    fn open(mut self, open: bool) -> Self {
        self.inner = self.inner.open(open);
        self
    }

    fn is_open(&self) -> bool {
        self.inner.is_open()
    }
}

impl Sizable for Button {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.inner = self.inner.with_size(size);
        self
    }
}

impl ButtonVariants for Button {
    fn with_variant(mut self, variant: ButtonVariant) -> Self {
        self.inner = self.inner.with_variant(variant);
        self
    }
}

impl DropdownMenu for Button {}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let metrics = cx
            .try_global::<ButtonMetrics>()
            .copied()
            .unwrap_or_default();
        let icon_only = self.label.is_none() && !self.has_children;
        let mut button = self.inner;
        if !self.preserve_layout {
            button = button
                .xsmall()
                .h(metrics.height)
                .min_h(metrics.height)
                .max_h(metrics.height)
                .flex_shrink_0()
                .py_0()
                .px(px(10.0))
                .rounded(metrics.radius)
                .font_weight(FontWeight::MEDIUM)
                .shadow_none();
            if icon_only {
                button = button.w(metrics.height).min_w(metrics.height).px_0();
            }
        }
        if let Some(label) = self.label {
            button = button.child(
                div()
                    .text_size(metrics.font_size)
                    .line_height(relative(1.25))
                    .whitespace_nowrap()
                    .child(label.clone())
                    .test_text(label),
            );
        }
        button
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::button::ButtonVariants;
    use gpui_kit::component::{Disableable, Sizable};
    use gpui_kit::{
        Context, IntoElement, ParentElement, Render, Styled, TestAppContext, Window, div, px,
    };

    #[gpui_kit::test]
    fn shared_geometry_wins_over_local_sizes_and_keeps_button_semantics(cx: &mut TestAppContext) {
        use gpui_kit::base::test_support::texts;
        use gpui_kit::test::TestWindowExt;
        use std::cell::Cell;
        use std::rc::Rc;

        struct Harness(Rc<Cell<usize>>);

        impl Render for Harness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let clicks = self.0.clone();
                div()
                    .flex()
                    .gap(px(8.0))
                    .child(
                        super::Button::new("primary")
                            .primary()
                            .large()
                            .h(px(44.0))
                            .label("保存连接")
                            .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
                    )
                    .child(
                        super::Button::new("secondary")
                            .outline()
                            .xsmall()
                            .h(px(18.0))
                            .label("取消")
                            .disabled(true),
                    )
                    .child(
                        super::Button::new("icon")
                            .ghost()
                            .size(px(20.0))
                            .icon(gpui_kit::component::IconName::Plus)
                            .accessibility_label("添加"),
                    )
                    .child(
                        super::Button::new("dynamic")
                            .label("生产环境主机")
                            .loading(true),
                    )
            }
        }

        cx.update(gpui_kit::init);
        for height in [26.0, 28.0, 34.0] {
            cx.update(|cx| {
                cx.set_global(super::ButtonMetrics {
                    height: px(height),
                    ..Default::default()
                });
            });
            let clicks = Rc::new(Cell::new(0));
            let (_, visual_cx) = cx.add_window_view({
                let clicks = clicks.clone();
                move |_, _| Harness(clicks)
            });
            visual_cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                for id in ["primary", "secondary", "icon", "dynamic"] {
                    assert_eq!(window.find(id).bounds().size.height, px(height), "{id}");
                }
                assert_eq!(window.find("icon").bounds().size.width, px(height));
                assert_eq!(window.find("primary").label(), Some("保存连接"));
                assert_eq!(window.find("dynamic").label(), Some("生产环境主机"));
                assert!(
                    texts(window)
                        .iter()
                        .any(|text| text.text() == "生产环境主机")
                );
                assert_eq!(window.find("secondary").disabled(), Some(true));
                assert_eq!(window.find("primary").role(), Some(gpui_kit::Role::Button));
                window.click("primary", cx);
                window.click("secondary", cx);
            });
            assert_eq!(clicks.get(), 1);
        }
    }
}
