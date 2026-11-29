//! The settings page, shown in place of the channel list.

use gpui::{AnyElement, Context, Div, FontWeight, KeyDownEvent, div, prelude::*, px, rgb};
use scanner::db::Db;
use scanner::engine::{self, ScanMode};
use scanner::settings::AUTO_DEVICE;

use crate::theme::{self, theme};
use crate::widgets::{button, reachable, segment, segments, stepper, switch, tip};
use crate::{Knob, SCAN_MODES, ScannerView, ThemeSearch, kept_recordings_dir};

const THEME_LIST_WIDTH: f32 = 220.;
const THEME_LIST_HEIGHT: f32 = 180.;
const AUDIO_LIST_WIDTH: f32 = 320.;
/// The page is no wider than is comfortable to read across.
const PAGE_WIDTH: f32 = 920.;
/// Narrower than this, controls go below what they are for.
const BESIDE_MIN_WIDTH: f32 = 760.;

const SHORTCUTS: [(&str, &str); 9] = [
    ("/", "Search channels and calls"),
    ("H", "Hold the channel that is playing, or stop holding"),
    ("S", "Skip the channel that is playing"),
    ("R", "Replay the last call, or stop replaying"),
    ("M", "Mute"),
    ("P", "Pause or resume scanning"),
    ("Ctrl ,", "Open or close Settings"),
    ("Esc", "Close Settings, stop replaying, or clear the search"),
    ("Tab", "Move between controls; Space presses, arrows move a slider"),
];

/// A group of settings under a heading.
fn group(title: &'static str, rows: impl IntoIterator<Item = Div>) -> Div {
    let mut first = true;
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .gap_2()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(theme().muted))
                .child(title),
        )
        .child(
            div()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(rgb(theme().border))
                .bg(rgb(theme().panel))
                .children(rows.into_iter().map(|row| {
                    let line = !std::mem::replace(&mut first, false);
                    row.when(line, |row| row.border_t_1().border_color(rgb(theme().border)))
                })),
        )
}

impl ScannerView {
    /// Themes whose names contain what has been typed, in any letter case.
    fn matching_themes(&self) -> Vec<String> {
        let query = self
            .theme_search
            .as_ref()
            .map(|s| s.query.to_lowercase())
            .unwrap_or_default();
        self.themes
            .iter()
            .filter(|name| name.to_lowercase().contains(&query))
            .cloned()
            .collect()
    }

    fn choose_theme(&mut self, name: String) {
        // A theme that can't be read falls back to the default.
        self.error = theme::select(&name).err();
        let chosen = if self.error.is_none() {
            name
        } else {
            theme::DEFAULT.into()
        };
        self.update_settings(false, |s| s.theme = chosen);
        self.theme_search = None;
    }

    /// Typing while the theme list is open: letters narrow it down, the
    /// arrows move through it, Enter picks and Escape closes.
    fn theme_search_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let matches = self.matching_themes();
        let Some(search) = &mut self.theme_search else { return };
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "escape" => self.theme_search = None,
            "enter" => {
                if let Some(name) = matches.get(search.highlighted) {
                    self.choose_theme(name.clone());
                }
            }
            "down" => search.highlighted = (search.highlighted + 1).min(matches.len().saturating_sub(1)),
            "up" => search.highlighted = search.highlighted.saturating_sub(1),
            "backspace" => {
                search.query.pop();
                search.highlighted = 0;
            }
            _ => {
                let shortcut = keystroke.modifiers.control || keystroke.modifiers.platform || keystroke.modifiers.alt;
                let Some(typed) = keystroke.key_char.as_ref().filter(|_| !shortcut) else {
                    return;
                };
                search.query.push_str(typed);
                search.highlighted = 0;
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The theme setting's control: the current theme, which drops down
    /// into a list that can be searched by typing.
    fn theme_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.settings.theme.clone();
        let picker = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(THEME_LIST_WIDTH))
            .gap_1()
            .child(
                reachable(div().id("theme-current").border_1().border_color(rgb(theme().border)))
                    .py_1()
                    .flex()
                    .justify_between()
                    .px_2()
                    .rounded_md()
                    .text_sm()
                    .bg(rgb(theme().raised))
                    .cursor_pointer()
                    .hover(|style| style.opacity(0.8))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.theme_search = match this.theme_search {
                            Some(_) => None,
                            None => {
                                this.themes = theme::available();
                                window.focus(&this.theme_focus);
                                Some(ThemeSearch::default())
                            }
                        };
                        cx.notify();
                    }))
                    .child(div().truncate().child(current.clone()))
                    .child(div().flex_none().text_color(rgb(theme().muted)).child("▾")),
            );
        let Some(search) = &self.theme_search else {
            return picker.into_any_element();
        };
        let matches = self.matching_themes();
        let highlighted = search.highlighted.min(matches.len().saturating_sub(1));
        picker
            .track_focus(&self.theme_focus)
            .on_key_down(cx.listener(|this, event, _, cx| this.theme_search_key(event, cx)))
            .child(
                div()
                    .px_2()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(theme().accent))
                    .text_sm()
                    .child(if search.query.is_empty() {
                        div().text_color(rgb(theme().muted)).child("Type to search…")
                    } else {
                        div().child(format!("{}▏", search.query))
                    }),
            )
            .child(
                div()
                    .id("theme-list")
                    .max_h(px(THEME_LIST_HEIGHT))
                    .overflow_y_scroll()
                    .rounded_md()
                    .bg(rgb(theme().panel))
                    .border_1()
                    .border_color(rgb(theme().border))
                    .when(matches.is_empty(), |list| {
                        list.child(
                            div()
                                .px_2()
                                .text_sm()
                                .text_color(rgb(theme().muted))
                                .child("No themes match."),
                        )
                    })
                    .children(matches.into_iter().enumerate().map(|(i, name)| {
                        let chosen = name.clone();
                        div()
                            .id(("theme", i))
                            .px_2()
                            .text_sm()
                            .truncate()
                            .cursor_pointer()
                            .when(i == highlighted, |item| item.bg(rgb(theme().raised)))
                            .when(name == current, |item| item.text_color(rgb(theme().accent_text)))
                            .hover(|style| style.bg(rgb(theme().raised)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.choose_theme(chosen.clone());
                                cx.notify();
                            }))
                            .child(name)
                    })),
            )
            .into_any_element()
    }

    /// Every audio output that can be picked, with what to call it: the
    /// default, those connected, and the saved one even if it isn't.
    fn audio_choices(&self) -> Vec<(String, String)> {
        let saved = &self.settings.audio_device;
        let mut choices = vec![(String::new(), "System default".to_string())];
        choices.extend(self.audio_devices.iter().map(|d| (d.id.clone(), d.name.clone())));
        if !choices.iter().any(|(id, _)| id == saved) {
            choices.push((saved.clone(), format!("{saved} (not connected)")));
        }
        choices
    }

    /// The audio output setting's control: the current output, which drops
    /// down into a list of the others.
    fn audio_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.settings.audio_device.clone();
        let choices = self.audio_choices();
        let shown = choices
            .iter()
            .find(|(id, _)| *id == current)
            .map(|(_, name)| name.clone());
        let picker = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(AUDIO_LIST_WIDTH))
            .gap_1()
            .child(
                reachable(div().id("audio-current").border_1().border_color(rgb(theme().border)))
                    .py_1()
                    .flex()
                    .justify_between()
                    .px_2()
                    .rounded_md()
                    .text_sm()
                    .bg(rgb(theme().raised))
                    .cursor_pointer()
                    .hover(|style| style.opacity(0.8))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.audio_list_open = !this.audio_list_open;
                        // Anything plugged in since the page opened.
                        this.audio_devices = audio::devices();
                        cx.notify();
                    }))
                    .child(div().truncate().children(shown))
                    .child(div().flex_none().text_color(rgb(theme().muted)).child("▾")),
            );
        if !self.audio_list_open {
            return picker.into_any_element();
        }
        picker
            .child(
                div()
                    .id("audio-list")
                    .max_h(px(THEME_LIST_HEIGHT))
                    .overflow_y_scroll()
                    .rounded_md()
                    .bg(rgb(theme().panel))
                    .border_1()
                    .border_color(rgb(theme().border))
                    .children(choices.into_iter().enumerate().map(|(i, (id, name))| {
                        let chosen = id == current;
                        div()
                            .id(("audio", i))
                            .px_2()
                            .text_sm()
                            .truncate()
                            .cursor_pointer()
                            .when(chosen, |item| item.text_color(rgb(theme().accent_text)))
                            .hover(|style| style.bg(rgb(theme().raised)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.audio_list_open = false;
                                // The output only opens when a scan starts.
                                this.update_settings(!chosen, |s| s.audio_device = id.clone());
                                cx.notify();
                            }))
                            .child(name)
                    })),
            )
            .into_any_element()
    }

    /// `width` is what the page has to itself.
    pub fn settings_page(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let s = &self.settings;
        let (scan, dwell, stay, save) = (s.scan, s.dwell_secs, s.max_stay_secs, s.save_recordings);
        let (spectrum, normalize) = (s.show_spectrum, s.normalize);
        let (device, ppm, bias_tee) = (s.device.clone(), s.ppm, s.bias_tee);
        let rate = self.rate();
        let audio_connected = s.audio_device.is_empty() || self.audio_devices.iter().any(|d| d.id == s.audio_device);
        let beside = width >= BESIDE_MIN_WIDTH;
        // One setting: its name, what it does, and the control for it.
        let row = |name: &'static str, about: String, control: AnyElement| {
            div()
                .w_full()
                .flex()
                .when(!beside, |row| row.flex_col().items_start().gap_2())
                .when(beside, |row| row.items_center().gap_6())
                .px_4()
                .py_3()
                .child(
                    div()
                        .when(beside, |text| text.flex_1())
                        .when(!beside, |text| text.w_full())
                        .min_w_0()
                        .child(div().child(name))
                        .child(div().text_sm().text_color(rgb(theme().muted)).child(about)),
                )
                .child(control)
        };
        // Controls that have no effect as things are.
        let idle = |on: bool, control: Div| control.when(!on, |c| c.opacity(0.4)).into_any_element();
        let hopping = scan == ScanMode::HopBands;

        let receiver = group(
            "Receiver",
            [
                row(
                    "Receiver",
                    match &self.radio {
                        Some(radio) => format!("Using {}.", radio.name),
                        None => "None found. Plug one in, then press Look again.".to_string(),
                    },
                    div()
                        .flex()
                        .flex_wrap()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .child(
                            segments()
                                // Automatic, then every kind of receiver there is a driver for.
                                .children(
                                    std::iter::once((AUTO_DEVICE, "Automatic"))
                                        .chain(engine::drivers().iter().map(|d| (d.id(), d.name())))
                                        .map(|(saved_as, title)| {
                                            segment(saved_as, title, saved_as == device).on_click(cx.listener(
                                                move |this, _, _, cx| {
                                                    this.update_settings(false, |s| s.device = saved_as.to_string());
                                                    this.look_again();
                                                    cx.notify();
                                                },
                                            ))
                                        }),
                                ),
                        )
                        .when(self.radio.is_none(), |kinds| {
                            kinds.child(
                                button("look-again", "Look again", true, theme().accent).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.look_again();
                                        cx.notify();
                                    },
                                )),
                            )
                        })
                        .into_any_element(),
                ),
                row(
                    "Gain",
                    "Raise it for weak signals; lower it if strong ones cause noise on other channels.".into(),
                    div()
                        .flex_none()
                        .child(self.slider(Knob::Gain, true, 140., cx))
                        .into_any_element(),
                ),
                row(
                    "Frequency correction",
                    "For an RTL-SDR or HackRF whose crystal is off, in parts per million. If channels sound \
                     distorted or never open, adjust this first. An Airspy doesn't need it."
                        .into(),
                    stepper(
                        format!("{ppm} ppm"),
                        button("ppm-down", "−", false, theme().accent).on_click(cx.listener(move |this, _, _, cx| {
                            this.update_settings(true, |s| s.ppm = (ppm - 1).clamp(-200, 200));
                            cx.notify();
                        })),
                        button("ppm-up", "+", false, theme().accent).on_click(cx.listener(move |this, _, _, cx| {
                            this.update_settings(true, |s| s.ppm = (ppm + 1).clamp(-200, 200));
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                ),
                row(
                    "Bias tee",
                    "Sends power up the antenna cable for an amplifier at the antenna. Leave off unless you have \
                     one: it can damage antennas that are a DC short."
                        .into(),
                    switch("bias-tee", bias_tee)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_settings(true, |s| s.bias_tee = !bias_tee);
                            cx.notify();
                        }))
                        .into_any_element(),
                ),
            ],
        );

        let scanning = group(
            "Scanning",
            [
                row(
                    "Scan mode",
                    SCAN_MODES
                        .iter()
                        .find(|mode| mode.0 == scan)
                        .map_or("", |mode| mode.3)
                        .to_string(),
                    segments()
                        .children(SCAN_MODES.iter().map(|&(mode, saved_as, title, about)| {
                            segment(saved_as, title, mode == scan)
                                .tooltip(tip(about))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.update_settings(true, |s| s.scan = mode);
                                    cx.notify();
                                }))
                        }))
                        .into_any_element(),
                ),
                row(
                    "Sample rate",
                    match (rate, scan) {
                        (None, _) => "Appears once a receiver is found.".to_string(),
                        (Some(_), ScanMode::Channels) => {
                            "Scanning one channel at a time always uses the lowest rate.".to_string()
                        }
                        (Some(_), _) => format!(
                            "Receives a band about {:.1} MHz wide at once. A lower rate is lighter on the computer \
                             and USB but covers less, so there is more hopping between bands.",
                            self.usable_span_hz().unwrap_or(0.0) / 1e6
                        ),
                    },
                    match &self.radio {
                        None => div().into_any_element(),
                        Some(radio) => idle(
                            scan != ScanMode::Channels,
                            segments().children(radio.rates.iter().enumerate().map(|(i, &offered)| {
                                let label = format!("{} MSPS", offered as f64 / 1e6);
                                segment(("rate", i), label, Some(offered) == rate).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.update_settings(true, |s| s.sample_rate = offered);
                                        cx.notify();
                                    },
                                ))
                            })),
                        ),
                    },
                ),
                row(
                    "Squelch",
                    "How far over the background noise a signal must be to count. Lower hears weaker signals, \
                     and more noise. The mark on each channel's meter shows where it is."
                        .into(),
                    div()
                        .flex_none()
                        .child(self.slider(Knob::Squelch, true, 140., cx))
                        .into_any_element(),
                ),
                row(
                    "Time on a quiet band",
                    match hopping {
                        true => "How long to listen to a band with no traffic before moving to the next.".into(),
                        false => "Only used when hopping between bands.".into(),
                    },
                    idle(
                        hopping,
                        stepper(
                            format!("{dwell:.1} s"),
                            button("dwell-down", "−", false, theme().accent).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.update_settings(true, |s| s.dwell_secs = (dwell - 0.5).clamp(0.5, 10.0));
                                    cx.notify();
                                },
                            )),
                            button("dwell-up", "+", false, theme().accent).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.update_settings(true, |s| s.dwell_secs = (dwell + 0.5).clamp(0.5, 10.0));
                                    cx.notify();
                                },
                            )),
                        ),
                    ),
                ),
                row(
                    "Longest turn on a busy band",
                    match hopping {
                        true => "A band with constant traffic is left after this long, between transmissions, so \
                                 the others get a turn."
                            .into(),
                        false => "Only used when hopping between bands.".into(),
                    },
                    idle(
                        hopping,
                        stepper(
                            format!("{stay:.0} s"),
                            button("stay-down", "−", false, theme().accent).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.update_settings(true, |s| s.max_stay_secs = (stay - 5.0).clamp(5.0, 120.0));
                                    cx.notify();
                                },
                            )),
                            button("stay-up", "+", false, theme().accent).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.update_settings(true, |s| s.max_stay_secs = (stay + 5.0).clamp(5.0, 120.0));
                                    cx.notify();
                                },
                            )),
                        ),
                    ),
                ),
            ],
        );

        let sound = group(
            "Sound and recording",
            [
                row(
                    "Volume",
                    "How loud calls play.".into(),
                    div()
                        .flex_none()
                        .child(self.slider(Knob::Volume, true, 140., cx))
                        .into_any_element(),
                ),
                row(
                    "Audio output",
                    if audio_connected {
                        "Where the sound plays.".to_string()
                    } else {
                        "Not connected, so the sound plays on the system default for now.".to_string()
                    },
                    self.audio_picker(cx),
                ),
                row(
                    "Normalize volume",
                    "Bring every channel to the same loudness, whether the transmitter is quiet or loud, analog \
                     or P25, so the volume control alone sets how loud it plays."
                        .to_string(),
                    switch("normalize", normalize)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_settings(false, |s| s.normalize = !normalize);
                            if let Some(s) = &this.session {
                                s.controls.set_normalize(!normalize);
                            }
                            cx.notify();
                        }))
                        .into_any_element(),
                ),
                row(
                    "Keep recordings",
                    format!(
                        "Every call is recorded so it can be replayed from the activity log. On: all kept in {}. \
                         Off: deleted when the app closes, except on channels marked Rec.",
                        kept_recordings_dir().display()
                    ),
                    switch("save-recordings", save)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_settings(true, |s| s.save_recordings = !save);
                            cx.notify();
                        }))
                        .into_any_element(),
                ),
            ],
        );

        let appearance = group(
            "Appearance",
            [
                row(
                    "Spectrum",
                    "Show what each receiver picks up across its band, with a mark at every channel. Drag its \
                     bottom edge to resize it."
                        .to_string(),
                    switch("show-spectrum", spectrum)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_settings(false, |s| s.show_spectrum = !spectrum);
                            cx.notify();
                        }))
                        .into_any_element(),
                ),
                row(
                    "Theme",
                    format!(
                        "Colours for the app. Add your own as .json files in {}.",
                        theme::dir().display()
                    ),
                    self.theme_picker(cx),
                ),
            ],
        );

        let shortcuts = group(
            "Keyboard shortcuts",
            SHORTCUTS.map(|(key, does)| {
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_4()
                    .py_2()
                    .text_sm()
                    .child(
                        div()
                            .flex_none()
                            .w(px(64.))
                            .flex()
                            .child(div().px_2().rounded_md().bg(rgb(theme().raised)).child(key)),
                    )
                    .child(div().flex_1().min_w_0().text_color(rgb(theme().muted)).child(does))
            }),
        );

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_3()
                    .child(div().text_xl().font_weight(FontWeight::BOLD).child("Settings"))
                    .child(
                        button("settings-done", "Done", false, theme().accent)
                            .px_3()
                            .tooltip(tip("Back to the channels (Esc)"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_settings(false);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("settings-page")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .pb_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_6()
                            .w(px((width - 32.).min(PAGE_WIDTH)))
                            .child(receiver)
                            .child(scanning)
                            .child(sound)
                            .child(appearance)
                            .child(shortcuts)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(theme().muted))
                                    .child(format!("Channel database: {}", Db::default_path().display())),
                            ),
                    ),
            )
    }
}
