//! The pieces the app's screens are put together from.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    AnyElement, AnyView, App, Bounds, Context, Div, ElementId, FontWeight, KeyDownEvent, MouseButton, Pixels, Rgba,
    SharedString, Stateful, Window, canvas, div, prelude::*, px, relative, rgb,
};

use crate::theme::theme;

/// The keyboard was used last, rather than the mouse: what has the focus
/// is outlined only then.
static KEYBOARD: AtomicBool = AtomicBool::new(false);

pub fn set_keyboard(used: bool) {
    KEYBOARD.store(used, Ordering::Relaxed);
}

pub fn keyboard() -> bool {
    KEYBOARD.load(Ordering::Relaxed)
}

/// A colour let through to what is behind it.
pub fn faded(color: u32, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..rgb(color) }
}

struct Tooltip(SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // The outer part keeps it clear of the mouse pointer.
        div().pl_2().pt_2().child(
            div()
                .max_w(px(320.))
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(rgb(theme().border))
                .bg(rgb(theme().raised))
                .text_xs()
                .text_color(rgb(theme().text))
                .child(self.0.clone()),
        )
    }
}

pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| Tooltip(text.clone())).into()
}

pub fn section_title(title: impl Into<SharedString>) -> Div {
    div()
        .px_4()
        .pt_3()
        .pb_1()
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(theme().muted))
        .child(title.into())
}

fn bare(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px_2()
        .rounded_md()
        .border_1()
        .border_color(faded(theme().accent, 0.))
        .text_sm()
        .cursor_pointer()
        // Keep clicks from also dragging the window by its header.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(label.into())
}

/// Lets the Tab key reach something, outlining it when it has.
pub fn reachable(element: Stateful<Div>) -> Stateful<Div> {
    element
        .tab_index(0)
        .when(keyboard(), |e| e.focus(|style| style.border_color(rgb(theme().accent))))
}

fn filled(button: Stateful<Div>, active: bool, color: u32) -> Stateful<Div> {
    let (bg, fg) = match active {
        true => (color, theme().on(color)),
        false => (theme().raised, theme().text),
    };
    button
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .hover(|style| style.opacity(0.85))
        .active(|style| style.opacity(0.7))
}

/// A push button; `active` fills it with `color`.
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, active: bool, color: u32) -> Stateful<Div> {
    reachable(filled(bare(id, label), active, color)).py(px(2.))
}

/// A button in a form, where the Tab key goes between fields instead.
pub fn form_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    color: u32,
) -> Stateful<Div> {
    filled(bare(id, label), active, color).px_3().py_1()
}

/// A button that stays in the background until it is on or pointed at, for
/// where there are a great many of them.
pub fn quiet_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    color: u32,
) -> Stateful<Div> {
    let button = bare(id, label).px(px(6.));
    reachable(match active {
        true => filled(button, true, color),
        false => button
            .text_color(rgb(theme().muted))
            .hover(|style| style.bg(rgb(theme().raised)).text_color(rgb(theme().text))),
    })
}

/// A button for an action that follows from what is on the screen.
pub fn primary_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button(id, label, true, theme().accent)
        .px_3()
        .py_1()
        .font_weight(FontWeight::BOLD)
}

/// An on/off switch.
pub fn switch(id: &'static str, on: bool) -> Stateful<Div> {
    let t = theme();
    reachable(
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_1()
            .rounded_md()
            .border_1()
            .border_color(faded(t.accent, 0.))
            .cursor_pointer()
            .text_sm()
            .text_color(rgb(if on { t.text } else { t.muted }))
            .child(if on { "On" } else { "Off" })
            .child(
                div()
                    .flex()
                    .items_center()
                    .when(on, |track| track.justify_end())
                    .w(px(36.))
                    .h(px(20.))
                    .p(px(2.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(if on { t.accent } else { t.muted }))
                    .bg(rgb(if on { t.accent } else { t.bg }))
                    .child(
                        div()
                            .size(px(14.))
                            .rounded_full()
                            .bg(rgb(if on { t.on(t.accent) } else { t.muted })),
                    ),
            ),
    )
}

/// Several choices side by side, of which one is in force.
pub fn segments() -> Div {
    div()
        .flex()
        .flex_wrap()
        .flex_none()
        .gap(px(2.))
        .p(px(2.))
        .rounded_md()
        .bg(rgb(theme().panel))
        .border_1()
        .border_color(rgb(theme().border))
}

/// One of the choices in [`segments`].
pub fn segment(id: impl Into<ElementId>, label: impl Into<SharedString>, chosen: bool) -> Stateful<Div> {
    quiet_button(id, label, chosen, theme().accent).px_2()
}

pub fn stepper(value: String, down: Stateful<Div>, up: Stateful<Div>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .text_sm()
        .child(down)
        .child(div().w(px(64.)).flex().justify_center().child(value))
        .child(up)
}

/// The part of a slider that shows where it is, `at` from 0 to 1. Where it
/// was drawn goes into `bounds`, for working out what a click on it means.
pub fn slider_track(at: f32, width: f32, bounds: Rc<Cell<Bounds<Pixels>>>) -> Div {
    let t = theme();
    div()
        .relative()
        .flex_none()
        .w(px(width))
        .h(px(20.))
        .child(
            div()
                .absolute()
                .top(px(8.))
                .w_full()
                .h(px(4.))
                .rounded_full()
                .bg(rgb(t.raised))
                .child(div().h_full().w(relative(at)).rounded_full().bg(rgb(t.accent))),
        )
        .child(
            div()
                .absolute()
                .top(px(4.))
                .left(px(at * (width - 12.)))
                .size(px(12.))
                .rounded_full()
                .bg(rgb(t.text)),
        )
        .child(
            canvas(move |area, _, _| bounds.set(area), |_, _, _, _| ())
                .absolute()
                .size_full(),
        )
}

/// A message across the top of a screen, with what can be done about it.
pub fn banner(text: String, color: u32) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .px_4()
        .py_2()
        .border_b_1()
        .border_color(rgb(theme().border))
        .bg(rgb(theme().panel))
        .text_sm()
        .child(div().flex_none().w(px(3.)).h(px(18.)).rounded_full().bg(rgb(color)))
        .child(div().flex_1().min_w_0().child(text))
}

/// A screen with nothing to show yet: what is the matter, and what to do.
pub fn empty_state(title: &'static str, about: String) -> Div {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .p_4()
        .child(div().text_xl().font_weight(FontWeight::BOLD).child(title))
        .child(
            div()
                .max_w(px(520.))
                .text_center()
                .text_color(rgb(theme().muted))
                .child(about),
        )
}

/// Shown beside a channel whose traffic can't be listened to.
pub fn encrypted_badge(label: String) -> AnyElement {
    div()
        .flex_none()
        .px_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(theme().hold))
        .text_xs()
        .text_color(rgb(theme().hold_text))
        .child(label)
        .into_any_element()
}

/// A line of text being typed, and where in it.
#[derive(Clone, Default)]
pub struct TextInput {
    text: String,
    /// Byte offset of the caret, always between characters.
    caret: usize,
}

impl From<&str> for TextInput {
    fn from(text: &str) -> Self {
        Self {
            text: text.into(),
            caret: text.len(),
        }
    }
}

impl TextInput {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text with the caret in it; `masked` shows dots for the text.
    pub fn with_caret(&self, masked: bool) -> String {
        let show = |s: &str| match masked {
            true => "•".repeat(s.chars().count()),
            false => s.to_string(),
        };
        let (before, after) = self.text.split_at(self.caret);
        // The thinner line has a space after it, which only shows before text.
        let caret = if after.is_empty() { '▏' } else { '|' };
        format!("{}{caret}{}", show(before), show(after))
    }

    /// Where the caret goes one character back, or one word.
    fn back(&self, word: bool) -> usize {
        let before = &self.text[..self.caret];
        if word {
            let trimmed = before.trim_end();
            return trimmed
                .char_indices()
                .rev()
                .find(|(_, c)| c.is_whitespace())
                .map_or(0, |(i, c)| i + c.len_utf8());
        }
        before.char_indices().next_back().map_or(0, |(i, _)| i)
    }

    /// As [`back`](Self::back), forwards.
    fn forward(&self, word: bool) -> usize {
        let after = &self.text[self.caret..];
        if word {
            let skipped = after.len() - after.trim_start().len();
            let rest = &after[skipped..];
            return self.caret + skipped + rest.find(char::is_whitespace).unwrap_or(rest.len());
        }
        self.caret + after.chars().next().map_or(0, char::len_utf8)
    }

    fn insert(&mut self, typed: &str) {
        let typed: String = typed.chars().filter(|c| !c.is_control()).collect();
        self.text.insert_str(self.caret, &typed);
        self.caret += typed.len();
    }

    /// Apply a key press: characters go in at the caret, the arrows, Home
    /// and End move it, Backspace and Delete remove, and Ctrl+V pastes.
    /// Returns whether the key was one of those.
    pub fn key(&mut self, event: &KeyDownEvent, cx: &App) -> bool {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let command = modifiers.control || modifiers.platform;
        let word = modifiers.control || modifiers.alt;
        match keystroke.key.as_str() {
            "left" => self.caret = self.back(word),
            "right" => self.caret = self.forward(word),
            "home" => self.caret = 0,
            "end" => self.caret = self.text.len(),
            "backspace" => {
                let to = self.back(word);
                self.text.replace_range(to..self.caret, "");
                self.caret = to;
            }
            "delete" => {
                let to = self.forward(word);
                self.text.replace_range(self.caret..to, "");
            }
            "v" if command => {
                let pasted = cx.read_from_clipboard().and_then(|item| item.text());
                self.insert(&pasted.unwrap_or_default());
            }
            _ => match &keystroke.key_char {
                // Alt with AltGr's Ctrl types characters on some layouts,
                // which then come as `key_char` with neither held.
                Some(typed) if !(command || modifiers.alt) => self.insert(typed),
                _ => return false,
            },
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_input_moves_by_character_and_word() {
        let mut input = TextInput::from("Café à deux");
        assert_eq!(input.with_caret(false), "Café à deux▏");
        input.caret = input.back(true);
        assert_eq!(input.with_caret(false), "Café à |deux");
        input.caret = input.back(true);
        input.caret = input.back(false);
        input.caret = input.back(false);
        assert_eq!(input.with_caret(false), "Caf|é à deux");
        input.insert("x\n");
        assert_eq!(input.with_caret(false), "Cafx|é à deux");
        assert_eq!(input.with_caret(true), "••••|••••••••");
        input.caret = input.forward(false);
        assert_eq!(input.with_caret(false), "Cafxé| à deux");
        input.caret = input.forward(true);
        assert_eq!(input.with_caret(false), "Cafxé à| deux");
        input.caret = input.text.len();
        assert_eq!(input.forward(true), input.text.len());
        assert_eq!(TextInput::default().back(true), 0);
    }
}
