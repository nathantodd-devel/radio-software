//! The page's one view: what is playing, the channels, the activity log, the
//! systems to pick from and the settings. Everything shown comes from the
//! server, and every button only asks the server to change something.

use std::rc::Rc;
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{Context, Div, FontWeight, SharedString, Stateful, Window, div, prelude::*, px, relative, rgb};
use scanner_proto::{Channel, ChannelState, ClientMessage, Options, ServerMessage, Status, System};

use crate::audio::Audio;
use crate::net::{Connection, Incoming};

// Matches the page's background in index.html, so loading hands over to the
// first frame without a flash.
const BG: u32 = 0x121318;
const PANEL: u32 = 0x1c2027;
const RAISED: u32 = 0x2a303a;
const BORDER: u32 = 0x313743;
const TEXT: u32 = 0xe6e9ee;
const MUTED: u32 = 0x8b93a1;
const ACCENT: u32 = 0x4cc38a;
const HOLD: u32 = 0xe0a84c;
const PRIORITY: u32 = 0x6aa6ff;
const ERROR: u32 = 0xe5645c;

/// [`ERROR`] for writing in, on anything here.
const ERROR_TEXT: u32 = 0xf08a83;

/// Signal level that fills a channel's meter, in dB over the noise floor.
const METER_FULL_DB: f32 = 40.0;
/// How long to wait before trying again after losing the server.
const RETRY: Duration = Duration::from_secs(2);
/// From this width up, the systems get a column of their own.
const WIDE: f32 = 900.0;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Channels,
    Activity,
    Systems,
    Settings,
}

const TABS: [(Tab, &str); 4] = [
    (Tab::Channels, "Channels"),
    (Tab::Activity, "Activity"),
    (Tab::Systems, "Systems"),
    (Tab::Settings, "Settings"),
];

pub struct Client {
    /// `None` while the server can't be reached.
    connection: Option<Connection>,
    /// Where a connection puts what it receives.
    incoming: UnboundedSender<Incoming>,
    audio: Rc<Audio>,
    systems: Vec<System>,
    channels: Vec<Channel>,
    /// `None` until the server has said.
    options: Option<Options>,
    status: Status,
    tab: Tab,
    /// The channel whose buttons are showing.
    expanded: Option<usize>,
    /// Show only channels with a transmission on them.
    active_only: bool,
    /// The page is wide enough for the systems to have a column of their own.
    wide: bool,
}

impl Client {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (incoming, mut received) = unbounded();
        let mut client = Self {
            connection: None,
            incoming,
            audio: Rc::new(Audio::default()),
            systems: Vec::new(),
            channels: Vec::new(),
            options: None,
            status: Status::default(),
            tab: Tab::Channels,
            expanded: None,
            active_only: false,
            wide: false,
        };
        client.connect();

        cx.spawn(async move |this, cx| {
            while let Some(incoming) = received.next().await {
                let lost = matches!(incoming, Incoming::Closed);
                if this.update(cx, |this, cx| this.receive(incoming, cx)).is_err() {
                    break;
                }
                if lost {
                    cx.background_executor().timer(RETRY).await;
                    this.update(cx, |this, _| this.connect()).ok();
                }
            }
        })
        .detach();
        client
    }

    fn connect(&mut self) {
        self.connection = Connection::open(self.incoming.clone(), self.audio.clone());
        if self.connection.is_none() {
            // Count it as lost, so it is tried again.
            self.incoming.unbounded_send(Incoming::Closed).ok();
        }
    }

    fn receive(&mut self, incoming: Incoming, cx: &mut Context<Self>) {
        match incoming {
            Incoming::Closed => self.connection = None,
            Incoming::Message(message) => match *message {
                ServerMessage::Systems { systems } => self.systems = systems,
                ServerMessage::Channels { channels } => {
                    self.channels = channels;
                    self.expanded = None;
                }
                ServerMessage::Options(options) => self.options = Some(options),
                ServerMessage::Status(status) => self.status = status,
                // For the page's editor, which has a connection of its own.
                ServerMessage::SystemText { .. } | ServerMessage::Notice { .. } => {}
            },
        }
        cx.notify();
    }

    fn send(&self, message: ClientMessage) {
        if let Some(connection) = &self.connection {
            connection.send(&message);
        }
    }

    /// A button that asks the server for something when clicked.
    fn asks(
        &self,
        button: Stateful<Div>,
        message: impl Fn() -> ClientMessage + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        button.on_click(cx.listener(move |this, _, _, _| this.send(message())))
    }

    // ── What is playing ─────────────────────────────────────────────────

    fn now_playing(&self, cx: &mut Context<Self>) -> Div {
        let status = &self.status;
        let channel = |c: usize| self.channels.get(c);
        let (title, detail, color) = if self.connection.is_none() {
            (
                "Not connected".to_string(),
                "Trying to reach the scanner again…".to_string(),
                ERROR_TEXT,
            )
        } else if let Some(problem) = &status.problem {
            ("Not scanning".into(), problem.clone(), ERROR_TEXT)
        } else if status.replaying {
            ("Replaying".into(), "A recorded call".into(), PRIORITY)
        } else if let Some(playing) = status.playing.and_then(channel) {
            (
                playing.name.clone(),
                format!("{} · {}", playing.description, playing.label),
                ACCENT,
            )
        } else if let Some(held) = status.held.and_then(channel) {
            (held.name.clone(), format!("Holding on {}", held.label), HOLD)
        } else {
            let detail = match status.band {
                // Several receivers at once: where each one is.
                _ if status.receivers.is_some() => status.receivers.clone().unwrap_or_default(),
                Some(band) if band.lo_hz == band.hi_hz => {
                    format!(
                        "Frequency {} of {} · {:.4} MHz",
                        band.index + 1,
                        band.count,
                        band.lo_hz / 1e6
                    )
                }
                Some(band) => format!(
                    "Band {} of {} · {:.1}–{:.1} MHz",
                    band.index + 1,
                    band.count,
                    band.lo_hz / 1e6,
                    band.hi_hz / 1e6
                ),
                None => format!("{} channels", self.channels.len()),
            };
            ("Scanning".into(), detail, MUTED)
        };
        let listening = self.audio.listening();
        let muted = self.options.as_ref().is_some_and(|options| options.muted);
        let mut actions = div().flex().flex_wrap().gap_2();
        let mut any = false;
        if self.connection.is_some() {
            if status.replaying {
                any = true;
                actions = actions.child(self.asks(
                    button("stop-replay-now", "Stop replay", true, PRIORITY),
                    || ClientMessage::StopReplay,
                    cx,
                ));
            } else if status.problem.is_some()
                && (!self.channels.is_empty() || self.options.as_ref().is_some_and(|o| o.receiver.is_none()))
            {
                // Choosing the kind of receiver again makes the scanner look for it.
                if let Some(device) = self.options.as_ref().map(|options| options.device.clone()) {
                    any = true;
                    actions = actions.child(self.asks(
                        button("look-again", "Look for a receiver again", false, ACCENT),
                        move || ClientMessage::SetDevice { id: device.clone() },
                        cx,
                    ));
                }
            } else {
                if let Some(c) = status.held.or(status.playing) {
                    let held = status.held.is_some();
                    any = true;
                    actions = actions.child(self.asks(
                        button("hold-now", if held { "Stop holding" } else { "Hold" }, held, HOLD),
                        move || ClientMessage::Hold {
                            channel: (!held).then_some(c),
                        },
                        cx,
                    ));
                }
                if let Some(c) = status.playing {
                    any = true;
                    actions = actions.child(self.asks(
                        button("skip-now", "Skip", false, ERROR),
                        move || ClientMessage::Skip { channel: c, on: true },
                        cx,
                    ));
                }
                if let Some(last) = status.log.iter().find(|call| call.recorded) {
                    let call = last.id;
                    any = true;
                    actions = actions.child(self.asks(
                        button("replay-last", "Replay last", false, PRIORITY),
                        move || ClientMessage::Replay { call },
                        cx,
                    ));
                }
            }
            if muted {
                any = true;
                actions = actions.child(self.asks(
                    button("unmute-now", "Muted for everyone: unmute", true, ERROR),
                    || ClientMessage::SetMuted { muted: false },
                    cx,
                ));
            }
        }
        // Beside what is playing where there is room, otherwise under it.
        let wide = self.wide;
        let (beside, under) = match (any, wide) {
            (false, _) => (None, None),
            (true, true) => (Some(actions.flex_none()), None),
            (true, false) => (None, Some(actions)),
        };
        div()
            .flex_none()
            .px_4()
            .py_3()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_2xl()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(color))
                                    .truncate()
                                    .child(title),
                            )
                            .child(div().text_sm().truncate().text_color(rgb(MUTED)).child(detail)),
                    )
                    .children(beside)
                    // Sound is off until asked for: browsers won't play any
                    // before the page has been clicked. Until then this is
                    // the thing to press.
                    .child(
                        button(
                            "listen",
                            if listening { "Stop listening" } else { "Listen" },
                            !listening,
                            ACCENT,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if listening {
                                this.audio.stop();
                            } else {
                                this.audio.start();
                            }
                            cx.notify();
                        })),
                    ),
            )
            .children(under.map(|actions| actions.pt_3()))
    }

    // ── Channels ────────────────────────────────────────────────────────

    fn channels(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        if self.channels.is_empty() {
            return scroller("channels").child(note("Channels appear here once a system is being scanned."));
        }
        let active_only = self.active_only;
        let state = |c: usize| self.status.channels.get(c).cloned().unwrap_or_default();
        let shown: Vec<usize> = (0..self.channels.len())
            .filter(|&c| !active_only || state(c).open || state(c).encrypted.is_some())
            .collect();
        scroller("channels")
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_2()
                    .child(heading(match self.channels.len() {
                        1 => "1 channel".to_string(),
                        n => format!("{n} channels"),
                    }))
                    .child(
                        button("active-only", "Active only", active_only, ACCENT).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.active_only = !active_only;
                                cx.notify();
                            },
                        )),
                    ),
            )
            .when(shown.is_empty(), |list| list.child(note("Nothing is transmitting.")))
            .children(shown.into_iter().map(|c| self.channel_row(c, state(c), cx)))
    }

    fn channel_row(&self, c: usize, state: ChannelState, cx: &mut Context<Self>) -> Div {
        let channel = &self.channels[c];
        let (playing, held) = (self.status.playing == Some(c), self.status.held == Some(c));
        let ChannelState {
            open,
            skipped,
            priority,
            recorded,
            ..
        } = state;
        let expanded = self.expanded == Some(c);
        let level = (state.level_db / METER_FULL_DB).clamp(0.0, 1.0);
        let encrypted = state.encrypted.clone();
        let color = if playing {
            ACCENT
        } else if open || encrypted.is_some() {
            TEXT
        } else {
            MUTED
        };
        let summary = div()
            .id(("channel", c))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_2()
            .hover(|style| style.bg(rgb(PANEL)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.expanded = (!expanded).then_some(c);
                cx.notify();
            }))
            .child(
                div()
                    .flex_none()
                    .size_2()
                    .rounded_full()
                    .bg(rgb(match (open, encrypted.is_some()) {
                        (true, _) => ACCENT,
                        (false, true) => HOLD,
                        (false, false) => BORDER,
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(rgb(color))
                                    .child(channel.name.clone()),
                            )
                            // Marks that apply to the channel.
                            .children(held.then(|| mark("Hold", HOLD)))
                            .children(priority.then(|| mark("Pri", PRIORITY)))
                            .children(recorded.then(|| mark("Rec", ERROR_TEXT)))
                            .children(skipped.then(|| mark("Skip", MUTED))),
                    )
                    .child(div().text_sm().truncate().text_color(rgb(MUTED)).child(
                        match channel.description.as_str() {
                            "" => channel.label.clone(),
                            description => format!("{} · {description}", channel.label),
                        },
                    )),
            )
            // Traffic that can't be listened to: shown, never played.
            .when_some(encrypted, |row, label| {
                row.child(
                    div()
                        .flex_none()
                        .px_1()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(HOLD))
                        .text_xs()
                        .text_color(rgb(HOLD))
                        .child(label),
                )
            })
            // There is only room for when it was last heard on a wide page.
            .when(self.wide, |row| {
                row.child(
                    div()
                        .flex_none()
                        .w(px(72.))
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child(state.last_heard.clone().unwrap_or_default()),
                )
            })
            .child(
                div().flex_none().w(px(64.)).h_1().rounded_full().bg(rgb(RAISED)).child(
                    div()
                        .h_full()
                        .w(relative(level))
                        .rounded_full()
                        .bg(rgb(if open { ACCENT } else { MUTED })),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(40.))
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(match state.calls {
                        0 => String::new(),
                        n => format!("×{n}"),
                    }),
            );

        let row = div()
            .when(playing || expanded, |row| row.bg(rgb(PANEL)))
            .when(skipped, |row| row.opacity(0.5))
            .child(summary);
        if !expanded {
            return row;
        }
        row.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .px_4()
                .pb_3()
                .child(self.asks(
                    button(("hold", c), "Hold", held, HOLD),
                    move || ClientMessage::Hold {
                        channel: (!held).then_some(c),
                    },
                    cx,
                ))
                .child(self.asks(
                    button(("skip", c), "Skip", skipped, ERROR),
                    move || ClientMessage::Skip {
                        channel: c,
                        on: !skipped,
                    },
                    cx,
                ))
                .child(self.asks(
                    button(("priority", c), "Priority", priority, PRIORITY),
                    move || ClientMessage::Priority {
                        channel: c,
                        on: !priority,
                    },
                    cx,
                ))
                .child(self.asks(
                    button(("record", c), "Record", recorded, ERROR),
                    move || ClientMessage::Record {
                        channel: c,
                        on: !recorded,
                    },
                    cx,
                )),
        )
    }

    // ── Activity ────────────────────────────────────────────────────────

    fn activity(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        scroller("activity")
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_2()
                    .child(heading("Activity"))
                    .when(self.status.replaying, |title| {
                        title.child(self.asks(
                            button("stop-replay", "Stop replay", true, PRIORITY),
                            || ClientMessage::StopReplay,
                            cx,
                        ))
                    }),
            )
            .when(self.status.log.is_empty(), |log| {
                log.child(note("Nothing heard yet. Calls appear here as they come in."))
            })
            .children(self.status.log.iter().map(|call| {
                let detail = format!(
                    "{}  ·  {:+.0} dB  ·  {}{}{}",
                    call.time,
                    call.snr_db,
                    call.secs.map_or("live".to_string(), |secs| format!("{secs:.0} s")),
                    call.unit.map_or(String::new(), |unit| format!("  ·  unit {unit}")),
                    // Something else was playing at the time.
                    if call.played || call.secs.is_none() {
                        ""
                    } else {
                        "  ·  not played"
                    },
                );
                let id = call.id;
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .child(
                                div()
                                    .truncate()
                                    .text_color(rgb(if call.played { TEXT } else { MUTED }))
                                    .child(call.name.clone()),
                            )
                            .child(div().text_sm().truncate().text_color(rgb(MUTED)).child(detail)),
                    )
                    // Finished calls can be played back from their recording.
                    .when(call.recorded, |row| {
                        row.child(self.asks(
                            button(("replay", id as usize), "Play", false, PRIORITY),
                            move || ClientMessage::Replay { call: id },
                            cx,
                        ))
                    })
            }))
    }

    // ── Systems ─────────────────────────────────────────────────────────

    fn systems(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        scroller("systems")
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_2()
                    .child(heading("Systems"))
                    .child(button("import", "Import…", false, ACCENT).on_click(|_, _, _| page_editor("import", None))),
            )
            .when(self.systems.is_empty(), |list| {
                list.child(note("The channel database is empty. Import a system to begin."))
            })
            .children(self.systems.iter().enumerate().map(|(i, system)| {
                let (id, selected) = (system.id, system.selected);
                let detail = if system.channels == 0 {
                    "No channels yet".to_string()
                } else {
                    format!(
                        "{} channel{} · {:.1}–{:.1} MHz",
                        system.channels,
                        if system.channels == 1 { "" } else { "s" },
                        system.lo_hz / 1e6,
                        system.hi_hz / 1e6
                    )
                };
                // Systems come county by county: each county's name goes
                // above its first.
                let county = (i == 0 || self.systems[i - 1].location != system.location).then(|| {
                    let name = match system.location.as_str() {
                        "" => "No county".to_string(),
                        county => county.to_string(),
                    };
                    div().px_4().pt_3().pb_1().child(heading(name))
                });
                let row = div()
                    .id(("system", id as usize))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .hover(|style| style.bg(rgb(RAISED)))
                    .when(selected, |row| row.bg(rgb(PANEL)))
                    .on_click(cx.listener(move |this, _, _, _| this.send(ClientMessage::ToggleSystem { id })))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size_5()
                            .rounded_sm()
                            .border_1()
                            .border_color(rgb(if selected { ACCENT } else { MUTED }))
                            .text_xs()
                            .when(selected, |mark| mark.bg(rgb(ACCENT)).text_color(rgb(BG)).child("✓")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .child(div().truncate().child(system.name.clone()))
                            .child(div().text_sm().truncate().text_color(rgb(MUTED)).child(detail)),
                    )
                    .child(
                        button(("edit-system", id as usize), "Edit", false, ACCENT).on_click(move |_, _, cx| {
                            // Not also a click on the row, which selects it.
                            cx.stop_propagation();
                            page_editor("edit", Some(id));
                        }),
                    );
                div().children(county).child(row)
            }))
    }

    // ── Settings ────────────────────────────────────────────────────────

    fn settings(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let Some(options) = &self.options else {
            return scroller("settings").child(note("Waiting for the scanner…"));
        };
        // One setting: its name and the control for it.
        let row = |name: &'static str, control: Div| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .px_4()
                .py_3()
                .border_b_1()
                .border_color(rgb(BORDER))
                .child(div().flex_none().child(name))
                .child(control)
        };
        let choices = || div().flex().flex_wrap().justify_end().gap_2();
        let (volume, squelch_db, gain, ppm) = (options.volume, options.squelch_db, options.gain, options.ppm);
        let (muted, bias_tee, normalize) = (options.muted, options.bias_tee, options.normalize);

        let receiver = match (&options.receiver, options.span_hz) {
            (Some(name), Some(span)) => format!("{name} · receives {:.1} MHz at once", span / 1e6),
            (Some(name), None) => name.clone(),
            (None, _) => "No receiver found.".to_string(),
        };
        scroller("settings")
            .child(note(
                "These are the scanner's settings: changing one changes it for everyone listening.",
            ))
            .child(group("Sound"))
            .child(row(
                "Volume",
                stepper(
                    format!("{:.0}%", volume * 10.),
                    self.asks(
                        button("volume-down", "−", false, ACCENT),
                        move || ClientMessage::SetVolume { volume: volume - 0.5 },
                        cx,
                    ),
                    self.asks(
                        button("volume-up", "+", false, ACCENT),
                        move || ClientMessage::SetVolume { volume: volume + 0.5 },
                        cx,
                    ),
                ),
            ))
            .child(row(
                "Mute",
                div().child(self.asks(
                    button("mute", if muted { "On" } else { "Off" }, muted, ERROR),
                    move || ClientMessage::SetMuted { muted: !muted },
                    cx,
                )),
            ))
            .child(row(
                "Normalize volume",
                div().child(self.asks(
                    button("normalize", if normalize { "On" } else { "Off" }, normalize, ACCENT),
                    move || ClientMessage::SetNormalize { on: !normalize },
                    cx,
                )),
            ))
            .child(row(
                "Squelch",
                stepper(
                    format!("{squelch_db:.0} dB"),
                    self.asks(
                        button("squelch-down", "−", false, ACCENT),
                        move || ClientMessage::SetSquelch { db: squelch_db - 1.0 },
                        cx,
                    ),
                    self.asks(
                        button("squelch-up", "+", false, ACCENT),
                        move || ClientMessage::SetSquelch { db: squelch_db + 1.0 },
                        cx,
                    ),
                ),
            ))
            .child(group("Scanning"))
            .child(row(
                "Scan mode",
                choices().children(options.scan_modes.iter().enumerate().map(|(i, mode)| {
                    let id = mode.id.clone();
                    self.asks(
                        button(
                            ("scan-mode", i),
                            mode.name.clone(),
                            mode.id == options.scan_mode,
                            ACCENT,
                        ),
                        move || ClientMessage::SetScanMode { id: id.clone() },
                        cx,
                    )
                })),
            ))
            .child(group("Receiver"))
            .child(row(
                "Receiver",
                choices().children(options.devices.iter().enumerate().map(|(i, device)| {
                    let id = device.id.clone();
                    self.asks(
                        button(("device", i), device.name.clone(), device.id == options.device, ACCENT),
                        move || ClientMessage::SetDevice { id: id.clone() },
                        cx,
                    )
                })),
            ))
            .child(note(receiver))
            .when(!options.sample_rates.is_empty(), |page| {
                page.child(row(
                    "Sample rate",
                    choices().children(options.sample_rates.iter().enumerate().map(|(i, &rate)| {
                        self.asks(
                            button(("rate", i), rate_label(rate), Some(rate) == options.sample_rate, ACCENT),
                            move || ClientMessage::SetSampleRate { rate },
                            cx,
                        )
                    })),
                ))
            })
            .child(row(
                "Gain",
                stepper(
                    format!("{gain}"),
                    self.asks(
                        button("gain-down", "−", false, ACCENT),
                        move || ClientMessage::SetGain {
                            gain: gain.saturating_sub(1),
                        },
                        cx,
                    ),
                    self.asks(
                        button("gain-up", "+", false, ACCENT),
                        move || ClientMessage::SetGain { gain: gain + 1 },
                        cx,
                    ),
                ),
            ))
            .child(row(
                "Frequency correction",
                stepper(
                    format!("{ppm} ppm"),
                    self.asks(
                        button("ppm-down", "−", false, ACCENT),
                        move || ClientMessage::SetPpm { ppm: ppm - 1 },
                        cx,
                    ),
                    self.asks(
                        button("ppm-up", "+", false, ACCENT),
                        move || ClientMessage::SetPpm { ppm: ppm + 1 },
                        cx,
                    ),
                ),
            ))
            .child(row(
                "Antenna power (bias tee)",
                div().child(self.asks(
                    button("bias-tee", if bias_tee { "On" } else { "Off" }, bias_tee, HOLD),
                    move || ClientMessage::SetBiasTee { on: !bias_tee },
                    cx,
                )),
            ))
    }

    fn tab_bar(&self, wide: bool, cx: &mut Context<Self>) -> Div {
        let current = self.tab(wide);
        div()
            .flex()
            .flex_none()
            .bg(rgb(PANEL))
            .border_color(rgb(BORDER))
            .when(wide, |bar| bar.border_b_1())
            .when(!wide, |bar| bar.border_t_1())
            // With a column of their own, the systems need no tab.
            .children(
                TABS.iter()
                    .filter(|(tab, _)| !(wide && *tab == Tab::Systems))
                    .map(|&(tab, title)| {
                        div()
                            .id(title)
                            .cursor_pointer()
                            .flex_1()
                            .flex()
                            .justify_center()
                            .py_3()
                            .text_sm()
                            .hover(|style| style.bg(rgb(RAISED)))
                            .when(wide, |item| item.border_b_2())
                            .when(!wide, |item| item.border_t_2())
                            .border_color(rgb(if tab == current { ACCENT } else { PANEL }))
                            .text_color(rgb(if tab == current { ACCENT } else { MUTED }))
                            .when(tab == current, |item| item.font_weight(FontWeight::BOLD))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.tab = tab;
                                cx.notify();
                            }))
                            .child(title)
                    }),
            )
    }

    /// The tab showing: on a wide page the systems are always in view, so
    /// their tab stands for the channels.
    fn tab(&self, wide: bool) -> Tab {
        match self.tab {
            Tab::Systems if wide => Tab::Channels,
            tab => tab,
        }
    }
}

impl Render for Client {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = window.viewport_size().width >= px(WIDE);
        self.wide = wide;
        let body = match self.tab(wide) {
            Tab::Channels => self.channels(cx),
            Tab::Activity => self.activity(cx),
            Tab::Systems => self.systems(cx),
            Tab::Settings => self.settings(cx),
        };
        let main = div().flex_1().flex().flex_col().overflow_hidden().min_w_0();
        // Within reach of a thumb on a phone.
        let main = match wide {
            true => main.child(self.tab_bar(wide, cx)).child(body),
            false => main.child(body).child(self.tab_bar(wide, cx)),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .child(self.now_playing(cx))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .overflow_hidden()
                    .when(wide, |page| {
                        page.child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_col()
                                .w(px(300.))
                                .border_r_1()
                                .border_color(rgb(BORDER))
                                .child(self.systems(cx)),
                        )
                    })
                    .child(main),
            )
    }
}

/// Open the page's editor for systems (see index.html): `dmps.import()` or
/// `dmps.edit(id)`. It is made of ordinary page elements, where typing,
/// pasting and choosing a file work as they do on any page.
fn page_editor(function: &str, system: Option<i64>) {
    use wasm_bindgen::{JsCast, JsValue};
    let Some(window) = web_sys::window() else { return };
    let Ok(dmps) = js_sys::Reflect::get(&window, &"dmps".into()) else {
        return;
    };
    let function = js_sys::Reflect::get(&dmps, &function.into())
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    if let Some(function) = function {
        let argument = system.map_or(JsValue::NULL, |id| JsValue::from_f64(id as f64));
        function.call1(&dmps, &argument).ok();
    }
}

/// A sample rate as it is usually written: "10 MSPS", "2.048 MSPS".
fn rate_label(rate: u32) -> String {
    let msps = format!("{:.3}", f64::from(rate) / 1e6);
    format!("{} MSPS", msps.trim_end_matches('0').trim_end_matches('.'))
}

/// The scrolling part of a column.
fn scroller(id: &'static str) -> Stateful<Div> {
    div().id(id).flex_1().overflow_y_scroll()
}

fn heading(title: impl Into<SharedString>) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(MUTED))
        .child(title.into())
}

fn note(text: impl Into<SharedString>) -> Div {
    div().px_4().py_3().text_sm().text_color(rgb(MUTED)).child(text.into())
}

/// A button big enough for a finger; `active` fills it with `color`.
fn button(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, active: bool, color: u32) -> Stateful<Div> {
    let (bg, fg) = if active { (color, BG) } else { (RAISED, TEXT) };
    div()
        .id(id)
        .cursor_pointer()
        .flex_none()
        .px_3()
        .py_2()
        .rounded_md()
        .text_sm()
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .hover(|style| style.opacity(0.85))
        .active(|style| style.opacity(0.7))
        .child(label.into())
}

/// A mark that has been put on a channel.
fn mark(label: &'static str, color: u32) -> Div {
    div()
        .flex_none()
        .px_1()
        .rounded_sm()
        .bg(rgb(RAISED))
        .text_xs()
        .text_color(rgb(color))
        .child(label)
}

/// The title of a group of settings.
fn group(title: &'static str) -> Div {
    div().px_4().pt_4().pb_1().child(heading(title))
}

fn stepper(value: String, down: Stateful<Div>, up: Stateful<Div>) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(down)
        .child(div().w(px(72.)).flex().justify_center().child(value))
        .child(up)
}
