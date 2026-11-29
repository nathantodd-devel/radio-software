//! The main screen: the header, the list of systems, what is playing, the
//! channels and the activity log.

use gpui::{
    AnyElement, Context, CursorStyle, Decorations, Div, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, PathPromptOptions, Pixels, ResizeEdge, Stateful, Window, div, prelude::*, px, relative, rgb,
    uniform_list,
};
use scanner::session::{self, Live, Session};

use crate::theme::theme;
use crate::widgets::{
    banner, button, empty_state, encrypted_badge, faded, keyboard, primary_button, quiet_button, reachable,
    section_title, segment, segments, set_keyboard, slider_track, tip,
};
use crate::{Divider, Drag, Filter, Knob, ScannerView, TITLE, spectrum};

/// Signal level that fills a channel's meter, in dB over the noise floor.
const METER_FULL_DB: f32 = 40.0;
const METER_WIDTH: f32 = 64.;
/// Thickness of the strips between panels that resize them.
const DIVIDER: f32 = 5.;
/// Width of the strips along the window edges that resize it.
const RESIZE_BORDER: f32 = 5.;
const RESIZE_CORNER: f32 = 14.;

// Below these window widths things make way for the rest.
const SIDEBAR_MIN_WIDTH: f32 = 860.;
const TITLE_MIN_WIDTH: f32 = 1100.;
const SQUELCH_MIN_WIDTH: f32 = 900.;
// Below these widths of the channel list, its columns do.
const DESCRIPTION_MIN_WIDTH: f32 = 840.;
const HEARD_MIN_WIDTH: f32 = 680.;
const CALLS_MIN_WIDTH: f32 = 600.;
/// The least the channels need for the activity log to be beside them.
const CHANNELS_MIN_WIDTH: f32 = 600.;

// The columns of the channel list.
const ID_WIDTH: f32 = 72.;
const NAME_WIDTH: f32 = 140.;
const CALLS_WIDTH: f32 = 36.;
const HEARD_WIDTH: f32 = 62.;
const REC_WIDTH: f32 = 38.;
const PRI_WIDTH: f32 = 34.;
const HOLD_WIDTH: f32 = 44.;
const SKIP_WIDTH: f32 = 42.;
const EDIT_WIDTH: f32 = 40.;

fn channel_count(n: usize) -> String {
    match n {
        1 => "1 channel".into(),
        n => format!("{n} channels"),
    }
}

/// A range of frequencies in MHz: a single one, for a range of nothing.
fn mhz_range(lo_hz: f64, hi_hz: f64) -> String {
    let (lo, hi) = (format!("{:.1}", lo_hz / 1e6), format!("{:.1}", hi_hz / 1e6));
    if lo == hi {
        format!("{:.4} MHz", lo_hz / 1e6)
    } else {
        format!("{lo}–{hi} MHz")
    }
}

/// A window in which the list of systems is there only when asked for.
fn compact(window: &Window) -> bool {
    window.viewport_size().width < px(SIDEBAR_MIN_WIDTH)
}

impl ScannerView {
    /// A strip that resizes the panel beside it when dragged.
    fn divider(&self, which: Divider, cx: &mut Context<Self>) -> Div {
        let strip = if which == Divider::Spectrum {
            div()
                .flex_none()
                .h(px(DIVIDER))
                .w_full()
                .cursor(CursorStyle::ResizeUpDown)
        } else {
            div()
                .flex_none()
                .w(px(DIVIDER))
                .h_full()
                .cursor(CursorStyle::ResizeLeftRight)
        };
        let dragging = matches!(self.drag, Some(Drag::Divider { divider, .. }) if divider == which);
        strip
            .when(dragging, |strip| strip.bg(rgb(theme().accent)))
            .when(!dragging, |strip| strip.hover(|strip| strip.bg(rgb(theme().border))))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let s = &this.settings;
                    let (from, size) = match which {
                        Divider::Sidebar => (event.position.x, s.sidebar_width),
                        Divider::Activity => (event.position.x, s.activity_width),
                        Divider::Spectrum => (event.position.y, s.spectrum_height),
                    };
                    this.drag = Some(Drag::Divider {
                        divider: which,
                        from: f32::from(from),
                        size,
                    });
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
    }

    /// The slider for a setting, with what it is set to.
    pub fn slider(&self, knob: Knob, on_page: bool, width: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        let (lo, hi, _) = knob.range();
        let value = self.knob(knob);
        let shown = match knob {
            Knob::Squelch => format!("{value:.0} dB"),
            Knob::Volume => format!("{:.0}%", value / hi * 100.),
            Knob::Gain => format!("{value:.0}"),
        };
        let bounds = self.sliders[knob as usize][usize::from(on_page)].clone();
        reachable(
            div()
                .id((if on_page { "page-slider" } else { "slider" }, knob as usize))
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_1()
                .rounded_md()
                .border_1()
                .border_color(faded(theme().accent, 0.))
                .text_sm()
                .child(
                    slider_track((value - lo) / (hi - lo), width, bounds)
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                this.drag = Some(Drag::Knob {
                                    knob,
                                    on_page,
                                    was: this.knob(knob),
                                });
                                this.slide(knob, on_page, event.position.x);
                                // Not a drag of the window by its header.
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                )
                .child(div().w(px(44.)).child(shown))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                    let steps = match event.keystroke.key.as_str() {
                        "left" | "down" => -1.,
                        "right" | "up" => 1.,
                        _ => return,
                    };
                    this.nudge(knob, steps);
                    cx.stop_propagation();
                    cx.notify();
                })),
        )
    }

    fn header(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Wayland compositors like GNOME's draw no title bar for us, so this
        // bar is one: drag to move, double-click to maximize.
        let own_frame = matches!(window.window_decorations(), Decorations::Client { .. });
        let width = window.viewport_size().width;
        let compact = compact(window);
        let (muted, paused) = (self.muted, self.paused);
        let show_settings = self.show_settings;
        let label = |text: &'static str| div().text_sm().text_color(rgb(theme().muted)).child(text);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_4()
            .py_2()
            .bg(rgb(theme().panel))
            .border_b_1()
            .border_color(rgb(theme().border))
            .when(own_frame, |bar| {
                bar.on_mouse_down(MouseButton::Left, |event, window, _| {
                    if event.click_count == 2 {
                        window.zoom_window();
                    } else {
                        window.start_window_move();
                    }
                })
                .on_mouse_down(MouseButton::Right, |event, window, _| {
                    window.show_window_menu(event.position)
                })
            })
            .when(compact, |bar| {
                let shown = self.show_systems;
                bar.child(
                    button("systems-toggle", "Systems", shown, theme().accent)
                        .tooltip(tip("Choose what to scan"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.show_systems = !shown;
                            cx.notify();
                        })),
                )
            })
            .when(width >= px(TITLE_MIN_WIDTH), |bar| {
                bar.child(div().flex_none().font_weight(FontWeight::BOLD).child(TITLE))
            })
            .child(div().flex_1())
            .when(width >= px(SQUELCH_MIN_WIDTH), |bar| {
                bar.child(
                    div()
                        .id("squelch-control")
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .tooltip(tip("How far over the noise a signal must be to open a channel"))
                        .child(label("Squelch"))
                        .child(self.slider(Knob::Squelch, false, 90., cx)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .when(!compact, |volume| volume.child(label("Volume")))
                    .child(self.slider(Knob::Volume, false, 90., cx)),
            )
            .child(
                button("mute", if muted { "Unmute" } else { "Mute" }, muted, theme().error)
                    .tooltip(tip(if muted {
                        "The sound is off. Turn it back on (M)"
                    } else {
                        "Turn the sound off (M). Calls are still logged and recorded"
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_muted(!muted);
                        cx.notify();
                    })),
            )
            .child(
                button("pause", if paused { "Resume" } else { "Pause" }, paused, theme().hold)
                    .tooltip(tip(if paused {
                        "Start scanning again (P)"
                    } else {
                        "Stop scanning and let other programs use the receiver (P)"
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_paused(!paused);
                        cx.notify();
                    })),
            )
            .child(
                button("settings", "Settings", show_settings, theme().accent)
                    .tooltip(tip("Settings and keyboard shortcuts (Ctrl+,)"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_settings(!show_settings);
                        cx.notify();
                    })),
            )
            .when(own_frame, |bar| {
                let control = |id: &'static str, label: &'static str| quiet_button(id, label, false, theme().accent);
                bar.child(
                    div()
                        .flex()
                        .flex_none()
                        .gap_1()
                        .pl_2()
                        .child(control("minimize", "–").on_click(|_, window, _| window.minimize_window()))
                        .child(control("maximize", "□").on_click(|_, window, _| window.zoom_window()))
                        .child(control("close", "✕").on_click(|_, window, _| window.remove_window())),
                )
            })
    }

    /// The list of systems. `over` the rest, when there is no room beside it.
    fn sidebar(&self, over: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div().id("systems").flex_1().min_h_0().overflow_y_scroll().pb_2();
        if self.systems.is_empty() {
            list = list.child(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(rgb(theme().muted))
                    .child("None yet. Add one below."),
            );
        }
        let mut location = None;
        for system in &self.systems {
            if location != Some(&system.location) {
                location = Some(&system.location);
                let title = if system.location.is_empty() {
                    "No county".to_string()
                } else {
                    system.location.clone()
                };
                list = list.child(section_title(title));
            }
            list = list.child(self.system_row(system, cx));
        }
        let t = theme();
        let chosen = self.selected.len();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(if over { 280. } else { self.settings.sidebar_width }))
            .h_full()
            .border_r_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.panel))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_4()
                    .pt_3()
                    .pb_1()
                    .child(div().font_weight(FontWeight::BOLD).child("Systems"))
                    .child(div().text_xs().text_color(rgb(t.muted)).child(match chosen {
                        0 => "none selected".to_string(),
                        n => format!("{n} selected"),
                    })),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_col()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .border_t_1()
                    .border_color(rgb(t.border))
                    .child(div().text_xs().text_color(rgb(t.muted)).child("Add a system"))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                button("import", "From file…", false, t.accent)
                                    .tooltip(tip("Import a channel file, or a CSV exported from RadioReference"))
                                    .on_click(cx.listener(|_, _, _, cx| Self::pick_import(cx))),
                            )
                            .child(
                                button("new-system", "New…", false, t.accent)
                                    .tooltip(tip("Start an empty system and add channels to it"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.edit_system(None, window);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                button("radioreference", "RadioReference…", false, t.accent)
                                    .tooltip(tip("Import from RadioReference.com (needs a premium account)"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.import_from_radioreference(window);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }

    fn system_row(&self, system: &scanner::db::System, cx: &mut Context<Self>) -> Div {
        let t = theme();
        let (id, selected) = (system.id, self.selected.contains(&system.id));
        let (channels, range) = match system.hi_hz > 0.0 {
            true => (channel_count(system.channels), mhz_range(system.lo_hz, system.hi_hz)),
            false => ("No channels yet".to_string(), String::new()),
        };
        div()
            .group("system")
            .flex()
            .items_center()
            .gap_1()
            .mx_2()
            .pr_1()
            .rounded_md()
            .when(selected, |item| item.bg(rgb(t.raised)))
            .when(!selected, |item| item.hover(|style| style.bg(faded(t.raised, 0.5))))
            .child(
                reachable(
                    div()
                        .id(("system", id as usize))
                        .flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(faded(t.accent, 0.)),
                )
                .cursor_pointer()
                .tooltip(tip(format!(
                    "{}{}{}",
                    if selected { "Stop scanning " } else { "Scan " },
                    system.name,
                    if range.is_empty() {
                        String::new()
                    } else {
                        format!(": {range}")
                    }
                )))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_system(id);
                    cx.notify();
                }))
                // A box that is ticked: several can be.
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(16.))
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(if selected { t.accent } else { t.muted }))
                        .text_xs()
                        .when(selected, |mark| {
                            mark.bg(rgb(t.accent)).text_color(rgb(t.on(t.accent))).child("✓")
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().truncate().child(system.name.clone()))
                        .child(div().text_xs().truncate().text_color(rgb(t.muted)).child(channels)),
                ),
            )
            .child(
                quiet_button(("edit-system", id as usize), "Edit", false, t.accent)
                    .tooltip(tip("Rename, add channels or delete"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_system(Some(id), window);
                        cx.notify();
                    })),
            )
    }

    fn pick_import(cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import channel file".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                this.update(cx, |this, cx| {
                    paths.iter().for_each(|path| this.import(path));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// What is playing, or what the scanner is doing instead, and what can
    /// be done about it. Always the same height, so nothing moves about as
    /// calls come and go.
    fn now_playing(&self, session: &Session, live: &Live, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        let pinned = session.controls.pinned();
        let replaying = session.controls.replaying();
        let stopped = live.error.is_some();
        // What state it is in, in what colour; what to call it; and more.
        let (state, color, text_color, title, detail) = match (&live.error, live.playing, pinned) {
            (Some(error), ..) => (
                "Stopped",
                t.error,
                t.error_text,
                "Receiver stopped".to_string(),
                error.clone(),
            ),
            (None, ..) if replaying => {
                let call = live.log.iter().find(|call| Some(call.id) == self.replay_call);
                (
                    "Replay",
                    t.priority,
                    t.priority_text,
                    call.map_or("A recorded call".to_string(), |call| call.name.clone()),
                    call.map_or(String::new(), |call| format!("Heard at {}", call.time)),
                )
            }
            (None, Some(c), _) => {
                let e = &session.plan.entries[c];
                let mut detail = [e.desc.clone(), e.id()]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join("  ·  ");
                let call = live.log.iter().find(|call| call.channel == Some(c));
                if let Some(unit) = call.and_then(|call| call.unit) {
                    detail.push_str(&format!("  ·  unit {unit}"));
                }
                let title = match call {
                    // The catch-all entry goes by the talkgroup calling.
                    Some(call) if live.open[c] => call.name.clone(),
                    _ => e.tag.clone(),
                };
                let state = if pinned == Some(c) {
                    "On air · holding"
                } else {
                    "On air"
                };
                (state, t.accent, t.accent_text, title, detail)
            }
            (None, None, Some(c)) => {
                let e = &session.plan.entries[c];
                (
                    "Holding",
                    t.hold,
                    t.hold_text,
                    e.tag.clone(),
                    format!("Waiting for traffic on {}", e.id()),
                )
            }
            (None, None, None) => {
                let (lo, hi, _) = session.plan.span();
                let channels = channel_count(session.plan.entries.len());
                let detail = match live.band {
                    // Several receivers at once: where each one is.
                    _ if live.tunings().is_some() => live.tunings().unwrap_or_default(),
                    // One channel at a time: each "band" is a single frequency.
                    Some((index, count, lo, hi)) if lo == hi => {
                        format!("Frequency {} of {count}, {:.4} MHz", index + 1, lo / 1e6)
                    }
                    Some((index, count, lo, hi)) => {
                        format!("Band {} of {count}, {}", index + 1, mhz_range(lo, hi))
                    }
                    None => mhz_range(lo, hi),
                };
                let title = format!("Listening to {channels}");
                ("Scanning", t.muted, t.muted, title, detail)
            }
        };

        let mut actions = div().flex().flex_none().items_center().gap_2();
        if stopped {
            actions = actions.child(
                primary_button("look-again-stopped", "Look for the receiver again").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.look_again();
                        cx.notify();
                    },
                )),
            );
        } else if replaying {
            actions = actions.child(
                button("stop-replay", "Stop replay", true, t.priority)
                    .px_3()
                    .py_1()
                    .tooltip(tip("Back to live calls (R)"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.stop_replay();
                        cx.notify();
                    })),
            );
        } else {
            if let Some(c) = pinned.or(live.playing) {
                let held = pinned.is_some();
                actions = actions.child(
                    button("hold-now", if held { "Stop holding" } else { "Hold" }, held, t.hold)
                        .px_3()
                        .py_1()
                        .tooltip(tip(if held {
                            "Go back to scanning every channel (H)"
                        } else {
                            "Stay on this channel (H)"
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.hold(c, !held);
                            cx.notify();
                        })),
                );
            }
            if let Some(c) = live.playing {
                actions = actions.child(
                    button("skip-now", "Skip", false, t.error)
                        .px_3()
                        .py_1()
                        .tooltip(tip("Ignore this channel from now on (S)"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.skip(c, true);
                            cx.notify();
                        })),
                );
            }
            let last = live
                .log
                .iter()
                .find_map(|call| Some((call.id, call.recording.clone()?)));
            if let Some((id, recording)) = last {
                actions = actions.child(
                    button("replay-last", "Replay last", false, t.priority)
                        .px_3()
                        .py_1()
                        .tooltip(tip("Play the last call that ended again (R)"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.replay(id, recording.clone());
                            cx.notify();
                        })),
                );
            }
        }

        let quiet = state == "Scanning";
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_4()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(rgb(t.border))
            .when(!quiet, |now| now.bg(faded(color, 0.08)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(text_color))
                            .child(div().flex_none().size_2().rounded_full().bg(rgb(color)))
                            .child(state)
                            .when(self.muted, |line| {
                                line.child(div().text_color(rgb(t.error_text)).child("Muted"))
                            }),
                    )
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::BOLD)
                            .truncate()
                            .text_color(rgb(if quiet { t.muted } else { t.text }))
                            .child(title),
                    )
                    .child(
                        div()
                            .h(px(20.))
                            .text_sm()
                            .truncate()
                            .text_color(rgb(t.muted))
                            .child(detail),
                    ),
            )
            .child(actions)
    }

    /// The titles of the channel list's columns.
    fn channel_titles(&self, width: f32) -> Div {
        let column = |width: f32, title: &'static str| div().flex_none().w(px(width)).child(title);
        div()
            .flex()
            .flex_none()
            .gap_2()
            .px_4()
            .py_1()
            .text_xs()
            .text_color(rgb(theme().muted))
            .border_b_1()
            .border_color(rgb(theme().border))
            .child(div().flex_none().size_2())
            .child(column(ID_WIDTH, "Channel"))
            .child(if width >= DESCRIPTION_MIN_WIDTH {
                column(NAME_WIDTH, "Name")
            } else {
                div().flex_1().min_w_0().child("Name")
            })
            .when(width >= DESCRIPTION_MIN_WIDTH, |row| {
                row.child(div().flex_1().min_w_0().child("Description"))
            })
            .child(column(METER_WIDTH, "Signal"))
            .when(width >= CALLS_MIN_WIDTH, |row| row.child(column(CALLS_WIDTH, "Calls")))
            .when(width >= HEARD_MIN_WIDTH, |row| row.child(column(HEARD_WIDTH, "Heard")))
            .child(
                div()
                    .flex_none()
                    .w(px(REC_WIDTH + PRI_WIDTH + HOLD_WIDTH + SKIP_WIDTH + EDIT_WIDTH)),
            )
    }

    fn channel_row(&self, c: usize, width: f32, session: &Session, live: &Live, cx: &mut Context<Self>) -> Div {
        let t = theme();
        let e = &session.plan.entries[c];
        let skipped = session.controls.skipped(c);
        let pinned = session.controls.pinned() == Some(c);
        let priority = session.controls.priority(c);
        let recorded = session.controls.recorded(c);
        let (open, playing) = (live.open[c], live.playing == Some(c));
        let encrypted = live.encrypted_label(&session.plan, c);
        let level = (live.levels[c] / METER_FULL_DB).clamp(0.0, 1.0);
        let squelch = (self.settings.squelch_db / METER_FULL_DB).clamp(0.0, 1.0);
        let described = width >= DESCRIPTION_MIN_WIDTH;
        let name_color = if playing {
            t.accent_text
        } else if open || encrypted.is_some() {
            t.text
        } else {
            t.muted
        };
        let dim = |row: Div| row.when(skipped, |row| row.opacity(0.45));
        let mark = |width: f32, button: Stateful<Div>| div().flex_none().flex().w(px(width)).child(button);

        div()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .h(px(30.))
            .w_full()
            .text_sm()
            .when(playing, |row| row.bg(faded(t.accent, 0.14)))
            .when(!playing, |row| row.hover(|style| style.bg(rgb(t.panel))))
            .child(
                div()
                    .flex_none()
                    .size_2()
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(match (open, encrypted.is_some()) {
                        (true, _) => t.accent,
                        (false, true) => t.hold,
                        (false, false) => t.border,
                    }))
                    .when(open, |dot| dot.bg(rgb(t.accent)))
                    .when(!open && encrypted.is_some(), |dot| dot.bg(rgb(t.hold))),
            )
            .child(
                dim(div())
                    .flex_none()
                    .w(px(ID_WIDTH))
                    .truncate()
                    .text_color(rgb(t.muted))
                    .child(e.id()),
            )
            .child(
                dim(div())
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(described, |name| name.flex_none().w(px(NAME_WIDTH)))
                    .when(!described, |name| name.flex_1())
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(name_color))
                            .when(playing, |name| name.font_weight(FontWeight::BOLD))
                            .child(e.tag.clone()),
                    )
                    // Traffic that can't be listened to: shown, never played.
                    .when_some(encrypted.clone().filter(|_| !described), |name, label| {
                        name.child(encrypted_badge(label))
                    }),
            )
            .when(described, |row| {
                row.child(
                    dim(div())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(t.muted))
                        .child(e.desc.clone()),
                )
                .when_some(encrypted, |row, label| row.child(encrypted_badge(label)))
            })
            .child(
                div()
                    .flex_none()
                    .relative()
                    .w(px(METER_WIDTH))
                    .h(px(10.))
                    .child(
                        div()
                            .absolute()
                            .top(px(3.))
                            .w_full()
                            .h(px(4.))
                            .rounded_full()
                            .bg(rgb(t.raised))
                            .child(div().h_full().w(relative(level)).rounded_full().bg(rgb(if open {
                                t.accent
                            } else {
                                t.muted
                            }))),
                    )
                    // Where the squelch is.
                    .child(
                        div()
                            .absolute()
                            .left(relative(squelch))
                            .w(px(1.))
                            .h_full()
                            .bg(faded(t.muted, 0.7)),
                    ),
            )
            .when(width >= CALLS_MIN_WIDTH, |row| {
                row.child(
                    div()
                        .flex_none()
                        .w(px(CALLS_WIDTH))
                        .text_color(rgb(t.muted))
                        .child(match live.calls[c] {
                            0 => String::new(),
                            n => n.to_string(),
                        }),
                )
            })
            .when(width >= HEARD_MIN_WIDTH, |row| {
                row.child(
                    div()
                        .flex_none()
                        .w(px(HEARD_WIDTH))
                        .text_color(rgb(t.muted))
                        .child(live.last_heard[c].clone().unwrap_or_default()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .child(mark(
                        REC_WIDTH,
                        quiet_button(("record", c), "Rec", recorded, t.error)
                            .tooltip(tip("Always keep this channel's recordings. Also makes it a priority"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_recorded(c, !recorded);
                                cx.notify();
                            })),
                    ))
                    .child(mark(
                        PRI_WIDTH,
                        quiet_button(("priority", c), "Pri", priority, t.priority)
                            .tooltip(tip("Priority: interrupts whatever else is playing"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_priority(c, !priority);
                                cx.notify();
                            })),
                    ))
                    .child(mark(
                        HOLD_WIDTH,
                        quiet_button(("hold", c), "Hold", pinned, t.hold)
                            .tooltip(tip("Stay on this channel only"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.hold(c, !pinned);
                                cx.notify();
                            })),
                    ))
                    .child(mark(
                        SKIP_WIDTH,
                        quiet_button(("skip", c), "Skip", skipped, t.error)
                            .tooltip(tip("Ignore this channel"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.skip(c, !skipped);
                                cx.notify();
                            })),
                    ))
                    // The catch-all entry isn't a channel in the database.
                    .child(match e.channel_id {
                        Some(channel) => mark(
                            EDIT_WIDTH,
                            quiet_button(("edit", c), "Edit", false, t.accent)
                                .tooltip(tip("Change, move or delete the channel"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit_channel(0, Some(channel), window);
                                    cx.notify();
                                })),
                        ),
                        None => div().flex_none().w(px(EDIT_WIDTH)),
                    }),
            )
    }

    /// The search box and toggles above the channel list. `shown` of
    /// `total` channels pass the filter; `beside` if the activity log is in
    /// view without being switched to.
    fn filter_bar(
        &self,
        shown: usize,
        total: usize,
        beside: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let typing = self.filter_focus.is_focused(window);
        let (active_only, heard_only) = (self.filter.active_only, self.filter.heard_only);
        let query = &self.filter.query;
        let activity = self.show_activity && !beside;
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .when(!beside, |bar| {
                bar.child(
                    segments()
                        .child(segment("show-channels", "Channels", !activity).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.show_activity = false;
                                cx.notify();
                            },
                        )))
                        .child(segment("show-activity", "Activity", activity).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.show_activity = true;
                                cx.notify();
                            },
                        ))),
                )
            })
            .child(
                div()
                    .id("filter")
                    .track_focus(&self.filter_focus)
                    .tab_index(0)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            // Escape clears the search and gives the keyboard back.
                            "escape" => {
                                this.filter.query = Default::default();
                                window.focus(&this.root_focus);
                            }
                            "enter" => window.focus(&this.root_focus),
                            "tab" => return,
                            _ => {
                                if !this.filter.query.key(event, cx) {
                                    return;
                                }
                            }
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.filter_focus);
                        cx.notify();
                    }))
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py(px(2.))
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if typing { theme().accent } else { theme().border }))
                    .bg(rgb(theme().panel))
                    .text_sm()
                    .truncate()
                    .cursor_text()
                    .child(match (query.text().is_empty(), typing) {
                        (true, false) => div()
                            .truncate()
                            .text_color(rgb(theme().muted))
                            .child("Search: name, frequency, talkgroup, unit…  ( / )"),
                        (_, true) => div().child(query.with_caret(false)),
                        (false, false) => div().truncate().child(query.text().to_string()),
                    }),
            )
            .child(
                button("filter-active", "Active", active_only, theme().accent)
                    .tooltip(tip("Only channels transmitting now"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.filter.active_only = !active_only;
                        cx.notify();
                    })),
            )
            .child(
                button("filter-heard", "Heard", heard_only, theme().accent)
                    .tooltip(tip("Only channels heard since the scan started"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.filter.heard_only = !heard_only;
                        cx.notify();
                    })),
            )
            .when(self.filter.is_set(), |bar| {
                bar.child(
                    div()
                        .flex_none()
                        .text_sm()
                        .text_color(rgb(theme().muted))
                        .child(format!("{shown} of {total}")),
                )
                .child(
                    button("filter-clear", "Clear", false, theme().accent).on_click(cx.listener(|this, _, _, cx| {
                        this.filter = Filter::default();
                        cx.notify();
                    })),
                )
            })
    }

    fn activity(&self, session: &Session, live: &Live, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = theme();
        let replaying = session.controls.replaying();
        let calls: Vec<(usize, &session::Call)> = live
            .log
            .iter()
            .enumerate()
            .filter(|(_, call)| self.shows_call(call))
            .collect();
        div()
            .id("activity")
            .h_full()
            .min_w_0()
            .overflow_y_scroll()
            .pb_2()
            .when(calls.is_empty(), |log| {
                log.child(
                    div()
                        .px_4()
                        .py_2()
                        .text_sm()
                        .text_color(rgb(t.muted))
                        .child(match live.log.is_empty() {
                            true => "Nothing heard yet. Calls appear here as they come in.",
                            false => "No calls match the search.",
                        }),
                )
            })
            .children(calls.into_iter().map(|(i, call)| {
                let replayed = replaying && self.replay_call == Some(call.id);
                let on_air = call.secs.is_none();
                let mut detail = format!("{}  ·  {:+.0} dB", call.time, call.snr_db);
                if let Some(unit) = call.unit {
                    detail.push_str(&format!("  ·  unit {unit}"));
                }
                // Finished calls can be played back from their recording.
                let replay = match &call.recording {
                    Some(recording) => {
                        let (id, recording) = (call.id, recording.clone());
                        quiet_button(("replay", i), if replayed { "■" } else { "▶" }, replayed, t.priority)
                            .tooltip(tip(if replayed { "Stop replaying" } else { "Replay this call" }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if replayed {
                                    this.stop_replay();
                                } else {
                                    this.replay(id, recording.clone());
                                }
                                cx.notify();
                            }))
                            .into_any_element()
                    }
                    None => div().into_any_element(),
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py(px(3.))
                    .when(replayed, |row| row.bg(faded(t.priority, 0.14)))
                    .when(!replayed, |row| row.hover(|style| style.bg(faded(t.raised, 0.5))))
                    .child(div().flex().flex_none().w(px(28.)).justify_center().child(replay))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .truncate()
                                    .text_color(rgb(match (on_air && call.played, call.played) {
                                        (true, _) => t.accent_text,
                                        (_, true) => t.text,
                                        _ => t.muted,
                                    }))
                                    .child(call.name.clone()),
                            )
                            .child(div().text_xs().truncate().text_color(rgb(t.muted)).child(detail)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .items_end()
                            .text_xs()
                            .text_color(rgb(t.muted))
                            .child(match call.secs {
                                Some(secs) => div().child(format!("{secs:.0} s")),
                                None => div().text_color(rgb(t.accent_text)).child("on air"),
                            })
                            // Something else was on the speaker, so it wasn't heard.
                            .when(!call.played && !on_air, |end| end.child("not played")),
                    )
            }))
    }

    /// What went wrong, or is worth knowing, with what to do about it.
    fn banners(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let t = theme();
        let mut banners = Vec::new();
        if let Some(error) = &self.error {
            banners.push(banner(error.clone(), t.error).child(
                quiet_button("dismiss-error", "Dismiss", false, t.accent).on_click(cx.listener(|this, _, _, cx| {
                    this.error = None;
                    cx.notify();
                })),
            ));
        }
        if let Some(notice) = &self.notice {
            banners.push(
                banner(notice.clone(), t.accent)
                    .when_some(self.undo_skip, |banner, c| {
                        banner.child(button("undo-skip", "Undo", false, t.accent).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.skip(c, false);
                                cx.notify();
                            },
                        )))
                    })
                    .child(
                        quiet_button("dismiss-notice", "Dismiss", false, t.accent).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.notice = None;
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        banners
    }

    /// What is shown while nothing is being scanned: why, and the way on.
    fn idle(&self, cx: &mut Context<Self>) -> Div {
        if self.db.is_none() {
            return empty_state(
                "The channel database couldn't be opened",
                "Close any other copy of the program, check the message above, and start it again.".into(),
            );
        }
        if self.radio.is_none() {
            return empty_state(
                "No receiver found",
                "Plug in an Airspy, HackRF or RTL-SDR and close any other program that is using it.".into(),
            )
            .child(
                primary_button("look-again-main", "Look again").on_click(cx.listener(|this, _, _, cx| {
                    this.look_again();
                    cx.notify();
                })),
            )
            .when_some(self.error.clone(), |state, error| {
                state.child(
                    div()
                        .max_w(px(520.))
                        .pt_4()
                        .text_xs()
                        .text_center()
                        .text_color(rgb(theme().muted))
                        .child(error),
                )
            });
        }
        if self.systems.is_empty() {
            return empty_state(
                "Add a system to begin",
                "A system is a list of channels to scan. Import one from a file or from RadioReference, or start \
                 a new one."
                    .into(),
            )
            .child(
                primary_button("import-first", "Import from file…")
                    .on_click(cx.listener(|_, _, _, cx| Self::pick_import(cx))),
            );
        }
        if self.paused {
            return empty_state(
                "Paused",
                "Nothing is being scanned, and other programs can use the receiver.".into(),
            )
            .child(
                primary_button("resume", "Resume scanning").on_click(cx.listener(|this, _, _, cx| {
                    this.set_paused(false);
                    cx.notify();
                })),
            );
        }
        if self.selected.is_empty() {
            return empty_state(
                "Choose what to scan",
                "Tick one or more systems in the list to start scanning them together.".into(),
            );
        }
        empty_state(
            "Not scanning",
            "The selected systems couldn't be scanned: see the message above.".into(),
        )
    }

    /// The channels being scanned, with everything about them. `width` is
    /// what there is for all of it.
    fn scanning(&self, main: Div, session: &Session, width: f32, window: &Window, cx: &mut Context<Self>) -> Div {
        let live = session.live.lock().unwrap();
        let total = session.plan.entries.len();
        let shown: Vec<usize> = (0..total).filter(|&c| self.shows_channel(c, session, &live)).collect();
        let spectra = match self.settings.show_spectrum {
            true => spectrum::panels(session, &live, self.settings.spectrum_height),
            false => Vec::new(),
        };
        let has_spectra = !spectra.is_empty();
        let activity_width = self.settings.activity_width;
        let beside = width - activity_width - DIVIDER >= CHANNELS_MIN_WIDTH;
        let list_width = if beside {
            width - activity_width - DIVIDER
        } else {
            width
        };

        let count = shown.len();
        let channels = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.channel_titles(list_width))
            .when(shown.is_empty(), |list| {
                list.child(div().px_4().py_3().text_sm().text_color(rgb(theme().muted)).child(
                    match self.filter.query.text().trim().is_empty() {
                        true if self.filter.active_only => "Nothing is transmitting right now.",
                        true => "Nothing has been heard yet.",
                        false => "No channels match the search.",
                    },
                ))
            })
            .child(
                // Only the rows in view are made.
                uniform_list(
                    "channels",
                    count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let Some(session) = &this.session else {
                            return Vec::new();
                        };
                        let live = session.live.lock().unwrap();
                        shown
                            .get(range)
                            .unwrap_or_default()
                            .iter()
                            .filter(|&&c| c < session.plan.entries.len())
                            .map(|&c| this.channel_row(c, list_width, session, &live, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .min_h_0(),
            );

        let body = div().flex().flex_1().min_h_0().min_w_0();
        let body = if beside {
            body.child(channels).child(self.divider(Divider::Activity, cx)).child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(activity_width))
                    .h_full()
                    .border_l_1()
                    .border_color(rgb(theme().border))
                    .bg(rgb(theme().panel))
                    .child(section_title("Activity").flex_none())
                    .child(self.activity(session, &live, cx).flex_1().min_h_0()),
            )
        } else if self.show_activity {
            body.child(self.activity(session, &live, cx).flex_1())
        } else {
            body.child(channels)
        };

        main.child(self.now_playing(session, &live, cx))
            .children(spectra)
            .when(has_spectra, |main| main.child(self.divider(Divider::Spectrum, cx)))
            .child(self.filter_bar(count, total, beside, window, cx))
            .child(body)
    }
}

impl Render for ScannerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = compact(window);
        let window_width = f32::from(window.viewport_size().width);
        let width = if compact {
            window_width
        } else {
            window_width - self.settings.sidebar_width - DIVIDER
        };
        let main = div().flex_1().min_w_0().h_full().flex().flex_col().overflow_hidden();
        // While no receiver is found, the screen that says so says why.
        let explained = self.session.is_none()
            && self.radio.is_none()
            && self.db.is_some()
            && !self.show_settings
            && self.editor.is_none();
        let main = match explained {
            true => main,
            false => main.children(self.banners(cx)),
        };
        let main = match &self.session {
            _ if self.editor.is_some() => main.child(self.editor_page(self.editor.as_ref().unwrap(), cx)),
            _ if self.show_settings => main.child(self.settings_page(width, cx)),
            None => main.child(self.idle(cx)),
            Some(session) => self.scanning(main, session, width, window, cx),
        };
        let over: Option<AnyElement> = (compact && self.show_systems).then(|| {
            div()
                .id("systems-over")
                .absolute()
                .size_full()
                .flex()
                .occlude()
                .bg(faded(theme().bg, 0.6))
                .child(self.sidebar(true, cx))
                // Clicking beside the list closes it.
                .child(
                    div()
                        .id("systems-close")
                        .flex_1()
                        .h_full()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_systems = false;
                            cx.notify();
                        })),
                )
                .into_any_element()
        });

        div()
            .track_focus(&self.root_focus)
            .on_key_down(cx.listener(Self::shortcut))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme().bg))
            .text_color(rgb(theme().text))
            .child(self.header(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .flex()
                    .overflow_hidden()
                    .when(!compact, |body| {
                        body.child(self.sidebar(false, cx))
                            .child(self.divider(Divider::Sidebar, cx))
                    })
                    .child(main)
                    .children(over),
            )
            .children(resize_handles(window))
            // A divider keeps following the mouse once it leaves the strip.
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| this.drag_to(event, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.end_drag(cx)))
            .capture_any_mouse_down(cx.listener(|_, _, _, cx| {
                if keyboard() {
                    set_keyboard(false);
                    cx.notify();
                }
            }))
    }
}

/// Strips along the edges and corners that resize the window, for when the
/// compositor leaves the window frame to us.
fn resize_handles(window: &Window) -> Vec<Div> {
    if !matches!(window.window_decorations(), Decorations::Client { .. })
        || window.is_maximized()
        || window.is_fullscreen()
    {
        return Vec::new();
    }
    let (border, corner) = (px(RESIZE_BORDER), px(RESIZE_CORNER));
    let handle = |edge: ResizeEdge, cursor: CursorStyle, place: fn(Div, Pixels, Pixels) -> Div| {
        place(div().absolute(), border, corner)
            .cursor(cursor)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                window.start_window_resize(edge);
            })
    };
    use CursorStyle::{ResizeLeftRight, ResizeUpDown, ResizeUpLeftDownRight, ResizeUpRightDownLeft};
    vec![
        handle(ResizeEdge::Top, ResizeUpDown, |d, b, _| {
            d.top_0().left_0().right_0().h(b)
        }),
        handle(ResizeEdge::Bottom, ResizeUpDown, |d, b, _| {
            d.bottom_0().left_0().right_0().h(b)
        }),
        handle(ResizeEdge::Left, ResizeLeftRight, |d, b, _| {
            d.left_0().top_0().bottom_0().w(b)
        }),
        handle(ResizeEdge::Right, ResizeLeftRight, |d, b, _| {
            d.right_0().top_0().bottom_0().w(b)
        }),
        // Corners go last so they sit on top of the edges.
        handle(ResizeEdge::TopLeft, ResizeUpLeftDownRight, |d, _, c| {
            d.top_0().left_0().size(c)
        }),
        handle(ResizeEdge::TopRight, ResizeUpRightDownLeft, |d, _, c| {
            d.top_0().right_0().size(c)
        }),
        handle(ResizeEdge::BottomLeft, ResizeUpRightDownLeft, |d, _, c| {
            d.bottom_0().left_0().size(c)
        }),
        handle(ResizeEdge::BottomRight, ResizeUpLeftDownRight, |d, _, c| {
            d.bottom_0().right_0().size(c)
        }),
    ]
}
