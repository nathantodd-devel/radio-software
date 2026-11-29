//! Desktop front end for the scanner.

// On Windows, don't open a console window alongside the app.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod editor;
mod settings_page;
mod spectrum;
mod theme;
mod view;
mod widgets;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, Application, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, MouseMoveEvent, Pixels, TitlebarOptions,
    Window, WindowBounds, WindowDecorations, WindowOptions, prelude::*, px, size,
};
use scanner::db::{Db, System};
use scanner::engine::{self, Config, Radio, ScanMode};
use scanner::plan::Plan;
use scanner::session::{self, Live, Session};
use scanner::settings::Settings;
use widgets::TextInput;

const REFRESH: Duration = Duration::from_millis(100);

const TITLE: &str = "Digital Mobile Police Scanner";
const DEFAULT_SIZE: (f32, f32) = (1460., 760.);
const MIN_SIZE: (f32, f32) = (640., 320.);
/// How small and large the panels can be dragged to, in pixels.
const SIDEBAR_WIDTHS: (f32, f32) = (150., 520.);
const ACTIVITY_WIDTHS: (f32, f32) = (240., 760.);
const SPECTRUM_HEIGHTS: (f32, f32) = (60., 600.);
/// Share of the display a new window may take up.
const MAX_DISPLAY_SHARE: f32 = 0.85;
/// The scan modes: what each is known as (see `ScanMode::id`), called, and does.
const SCAN_MODES: [(ScanMode, &str, &str, &str); 3] = [
    (
        ScanMode::OneBand,
        "band",
        "One band",
        "Everything selected is received at once. Systems too far apart for that can't be scanned together.",
    ),
    (
        ScanMode::HopBands,
        "hop",
        "Hop between bands",
        "A whole band is received at once. When the selected systems need more than one band, the scanner \
         takes turns on each, and calls on the others are missed meanwhile.",
    ),
    (
        ScanMode::Channels,
        "channel",
        "One channel at a time",
        "Like a traditional scanner: each channel is checked in turn. Lightest on the computer and USB, but \
         slow to notice traffic, and trunked P25 systems work poorly this way.",
    ),
];

/// Where recordings that are kept go: beside the channel database.
fn kept_recordings_dir() -> PathBuf {
    Db::default_path().with_file_name("recordings")
}

/// Where recordings go when they are only kept for replaying this session.
fn replay_dir() -> PathBuf {
    std::env::temp_dir().join(format!("dmps-replay-{}", std::process::id()))
}

struct ScannerView {
    /// `None` if the channel database couldn't be opened.
    db: Option<Db>,
    systems: Vec<System>,
    /// Systems being scanned together, in the order they were picked.
    selected: Vec<i64>,
    /// The receiver that was found when last looked for, and what it can do.
    radio: Option<Radio>,
    /// `None` while nothing is selected or the scan couldn't start.
    session: Option<Session>,
    /// The activity log from before the scan was last restarted.
    history: session::History,
    /// What went wrong last, shown until the next action succeeds.
    error: Option<String>,
    /// Something worth knowing that isn't an error, such as what an import
    /// brought in; shown until the next action.
    notice: Option<String>,
    settings: Settings,
    /// No sound. Kept here so that it outlasts the scan being restarted.
    muted: bool,
    /// Stopped by the user, which lets other programs have the receiver.
    paused: bool,
    /// The channel the notice is about having skipped, which it offers to
    /// undo.
    undo_skip: Option<usize>,
    /// The call being replayed, or that last was.
    replay_call: Option<u64>,
    /// In a window without room for both, showing the activity log rather
    /// than the channels.
    show_activity: bool,
    /// In a window without room for it, showing the list of systems anyway.
    show_systems: bool,
    /// Where the keyboard is when it isn't in something in particular.
    root_focus: FocusHandle,
    /// Where each slider was last drawn: the one in the header and the one
    /// on the settings page, for each [`Knob`].
    sliders: [[Rc<Cell<Bounds<Pixels>>>; 2]; 3],
    /// Showing the settings page in place of the channels.
    show_settings: bool,
    /// The themes on offer, as of when the settings page was opened.
    themes: Vec<String>,
    /// The theme list, while it is dropped down.
    theme_search: Option<ThemeSearch>,
    /// Keyboard focus for typing into the theme list.
    theme_focus: FocusHandle,
    /// The audio outputs on offer, as of when the settings page was opened.
    audio_devices: Vec<audio::Device>,
    /// The audio output list is dropped down.
    audio_list_open: bool,
    /// The form for a system or channel, while one is being edited.
    editor: Option<editor::Editor>,
    editor_focus: FocusHandle,
    /// What the channel list and activity log are narrowed down to.
    filter: Filter,
    filter_focus: FocusHandle,
    /// What is being dragged, if anything is.
    drag: Option<Drag>,
}

/// A strip between panels that is dragged to resize them.
#[derive(Clone, Copy, PartialEq)]
enum Divider {
    Sidebar,
    Activity,
    Spectrum,
}

/// A setting with a slider.
#[derive(Clone, Copy, PartialEq)]
enum Knob {
    Squelch,
    Volume,
    Gain,
}

impl Knob {
    /// The lowest and highest it goes, and the steps between.
    fn range(self) -> (f32, f32, f32) {
        match self {
            Knob::Squelch => (3., 30., 1.),
            Knob::Volume => (0.5, 10., 0.5),
            Knob::Gain => (0., 21., 1.),
        }
    }
}

/// What the mouse is dragging.
#[derive(Clone, Copy, PartialEq)]
enum Drag {
    /// A divider: where the mouse started on the axis it moves along, and
    /// the size the panel was then.
    Divider { divider: Divider, from: f32, size: f32 },
    /// A slider, the one on the settings page or the other; and what it
    /// was set to at first.
    Knob { knob: Knob, on_page: bool, was: f32 },
}

/// Which channels and calls to show.
#[derive(Default)]
struct Filter {
    /// Words that must all appear in a channel's number, name or description.
    query: TextInput,
    /// Only channels with a transmission on them right now.
    active_only: bool,
    /// Only channels that have been heard since the scan started.
    heard_only: bool,
}

impl Filter {
    fn is_set(&self) -> bool {
        !self.query.text().trim().is_empty() || self.active_only || self.heard_only
    }

    /// Whether every word of the query is somewhere in `text`, in any
    /// letter case.
    fn matches(&self, text: &str) -> bool {
        let text = text.to_lowercase();
        self.query
            .text()
            .to_lowercase()
            .split_whitespace()
            .all(|word| text.contains(word))
    }
}

/// What has been typed into the open theme list, and where in it the
/// keyboard is.
#[derive(Default)]
struct ThemeSearch {
    query: String,
    /// Index into the themes that match the query.
    highlighted: usize,
}

impl ScannerView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            db: None,
            systems: Vec::new(),
            selected: Vec::new(),
            radio: None,
            session: None,
            history: session::History::default(),
            error: None,
            notice: None,
            settings: Settings::load(None),
            muted: false,
            paused: false,
            undo_skip: None,
            replay_call: None,
            show_activity: false,
            show_systems: false,
            root_focus: cx.focus_handle(),
            sliders: Default::default(),
            show_settings: false,
            themes: Vec::new(),
            theme_search: None,
            theme_focus: cx.focus_handle(),
            audio_devices: Vec::new(),
            audio_list_open: false,
            editor: None,
            editor_focus: cx.focus_handle(),
            filter: Filter::default(),
            filter_focus: cx.focus_handle(),
            drag: None,
        };
        match Db::open(&Db::default_path()) {
            Ok(db) => view.db = Some(db),
            Err(e) => view.error = Some(e),
        }
        view.settings = Settings::load(view.db.as_ref());
        if let Err(e) = theme::select(&view.settings.theme) {
            view.error = Some(e);
        }
        view.find_receiver();
        // Pick up where the last run left off, or with the first system.
        view.selected = view.settings.selected.clone();
        view.reload_systems();
        if view.selected.is_empty() {
            view.selected = view.systems.first().map(|s| s.id).into_iter().collect();
        }
        if view.error.is_none() {
            view.start();
        }

        // So that shortcuts work from the start, and go on working when
        // what had the focus goes away.
        window.focus(&view.root_focus);
        cx.on_focus_lost(window, |this, window, _| window.focus(&this.root_focus))
            .detach();

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        // The engine owns the receiver and the audio player; shut it down
        // before the process goes away.
        cx.on_app_quit(|this, _| {
            this.session = None;
            std::fs::remove_dir_all(replay_dir()).ok();
            async {}
        })
        .detach();
        view
    }

    fn reload_systems(&mut self) {
        if let Some(db) = &self.db {
            match db.systems() {
                Ok(systems) => self.systems = systems,
                Err(e) => self.error = Some(e),
            }
        }
        self.selected.retain(|id| self.systems.iter().any(|s| s.id == *id));
    }

    fn plan(&self, systems: &[i64]) -> Result<Plan, String> {
        self.db.as_ref().ok_or("no channel database")?.plan(systems)
    }

    /// Stop scanning, keeping the activity log for the next scan.
    fn stop_scanning(&mut self) {
        if let Some(session) = self.session.take() {
            self.history = session.end();
        }
    }

    /// Look for the kind of receiver the settings ask for. It can't be
    /// asked what it offers while it is in use, so this stops any scan.
    fn find_receiver(&mut self) {
        self.stop_scanning();
        let source = Config {
            source: self.settings.source(),
            ..Config::default()
        };
        match engine::probe(&source) {
            Ok(radio) => self.radio = Some(radio),
            Err(e) => {
                self.radio = None;
                self.error = Some(e);
            }
        }
    }

    /// Look for a receiver again, after one is plugged in, and scan with it
    /// if one turns up.
    fn look_again(&mut self) {
        self.error = None;
        self.notice = None;
        self.paused = false;
        self.find_receiver();
        if self.radio.is_some() {
            self.start();
        }
    }

    /// Scan the selected systems.
    fn start(&mut self) {
        // Only one scan can hold the receiver: stop the old one first.
        self.stop_scanning();
        self.undo_skip = None;
        if self.radio.is_none() {
            // What went wrong looking for one is still the problem.
            return;
        }
        self.error = None;
        if self.selected.is_empty() || self.paused {
            return;
        }
        match self.plan(&self.selected) {
            Ok(plan) => {
                let config = Config {
                    source: self.settings.source(),
                    rate: self.rate(),
                    gain: self.settings.gain,
                    ppm: self.settings.ppm,
                    bias_tee: self.settings.bias_tee,
                    scan: self.settings.scan,
                    dwell_secs: self.settings.dwell_secs,
                    max_stay_secs: self.settings.max_stay_secs,
                    audio_device: self.settings.audio_output(),
                    // Always recorded, so calls can be replayed from the log;
                    // channels marked for recording are always kept.
                    record: Some(self.recordings_dir()),
                    record_marked: Some(kept_recordings_dir()),
                    ..Config::default()
                };
                let (volume, squelch_db) = (self.settings.volume, self.settings.squelch_db);
                let history = std::mem::take(&mut self.history);
                let session = Session::start_after(plan, config, volume, squelch_db, history);
                session.controls.set_normalize(self.settings.normalize);
                session.controls.set_muted(self.muted);
                self.session = Some(session);
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// The sample rate to run at: the chosen one if the receiver offers it,
    /// otherwise its default. `None` if no receiver was found.
    fn rate(&self) -> Option<u32> {
        Some(self.radio.as_ref()?.rate_or_default(self.settings.sample_rate))
    }

    /// Widest spread of frequencies, in Hz, the receiver covers in one
    /// tuning at the rate in use.
    fn usable_span_hz(&self) -> Option<f64> {
        Some(self.radio.as_ref()?.usable_span_hz(self.rate()?))
    }

    /// Where this run's recordings go: beside the channel database if they
    /// are being kept, otherwise somewhere that is cleared on exit.
    fn recordings_dir(&self) -> PathBuf {
        if self.settings.save_recordings {
            kept_recordings_dir()
        } else {
            replay_dir()
        }
    }

    /// Add a system to the scan or take it out. Without multi-band
    /// scanning, systems too far apart in frequency to share one tuning
    /// replace the selection instead.
    fn toggle_system(&mut self, id: i64) {
        self.notice = None;
        // Picking something to scan is asking for it to be scanned.
        self.paused = false;
        if let Some(i) = self.selected.iter().position(|s| *s == id) {
            self.selected.remove(i);
        } else {
            let mut both = self.selected.clone();
            both.push(id);
            let fits = self.plan(&both).is_ok_and(|plan| {
                let (lo, hi, _) = plan.span();
                self.usable_span_hz().is_some_and(|span| hi - lo <= span)
            });
            self.selected = if fits || self.settings.scan != ScanMode::OneBand {
                both
            } else {
                vec![id]
            };
        }
        self.remember_selection();
        self.start();
    }

    fn remember_selection(&mut self) {
        self.update_settings(false, |_| {});
    }

    /// Change settings, remember them, and restart the scan if `restart`
    /// (for the ones the receiver only reads when it starts).
    fn update_settings(&mut self, restart: bool, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings);
        // The selection is saved with the settings.
        self.settings.selected = self.selected.clone();
        if let Some(db) = &self.db {
            self.settings.save(db);
        }
        if restart {
            self.start();
        }
    }

    /// What a slider's setting is.
    fn knob(&self, knob: Knob) -> f32 {
        match knob {
            Knob::Squelch => self.settings.squelch_db,
            Knob::Volume => self.settings.volume,
            Knob::Gain => f32::from(self.settings.gain),
        }
    }

    /// Set a slider's setting, for now without saving it.
    fn turn(&mut self, knob: Knob, value: f32) {
        let (lo, hi, step) = knob.range();
        let value = ((value / step).round() * step).clamp(lo, hi);
        let controls = self.session.as_ref().map(|s| &s.controls);
        match knob {
            Knob::Squelch => {
                self.settings.squelch_db = value;
                controls.inspect(|c| c.set_squelch_db(value));
            }
            Knob::Volume => {
                self.settings.volume = value;
                controls.inspect(|c| c.set_volume(value));
                // Turning it up or down is asking to hear it.
                if self.muted {
                    self.set_muted(false);
                }
            }
            Knob::Gain => self.settings.gain = value as u8,
        }
    }

    /// Save what a slider was set to. The receiver only reads its gain when
    /// it starts.
    fn turned(&mut self, knob: Knob, was: f32) {
        let changed = self.knob(knob) != was;
        self.update_settings(changed && knob == Knob::Gain, |_| {});
    }

    /// Move a slider by a number of its steps.
    fn nudge(&mut self, knob: Knob, steps: f32) {
        let was = self.knob(knob);
        self.turn(knob, was + steps * knob.range().2);
        self.turned(knob, was);
    }

    /// Set a slider to where the mouse is along it.
    fn slide(&mut self, knob: Knob, on_page: bool, x: Pixels) {
        let bounds = self.sliders[knob as usize][usize::from(on_page)].get();
        let width = f32::from(bounds.size.width).max(1.);
        let (lo, hi, _) = knob.range();
        let at = (f32::from(x - bounds.origin.x) / width).clamp(0., 1.);
        self.turn(knob, lo + at * (hi - lo));
    }

    /// Follow the mouse while a divider or slider is dragged.
    fn drag_to(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            // Let go where the release wasn't seen.
            return self.end_drag(cx);
        }
        match drag {
            Drag::Knob { knob, on_page, .. } => self.slide(knob, on_page, event.position.x),
            Drag::Divider { divider, from, size } => {
                // With several receivers the drag is shared between their spectra.
                let receivers = self
                    .session
                    .as_ref()
                    .map_or(1, |session| session.live.lock().unwrap().receivers.len().max(1));
                let clamp = |size: f32, (lo, hi): (f32, f32)| size.clamp(lo, hi).round();
                let (x, y) = (f32::from(event.position.x) - from, f32::from(event.position.y) - from);
                let s = &mut self.settings;
                match divider {
                    Divider::Sidebar => s.sidebar_width = clamp(size + x, SIDEBAR_WIDTHS),
                    Divider::Activity => s.activity_width = clamp(size - x, ACTIVITY_WIDTHS),
                    Divider::Spectrum => s.spectrum_height = clamp(size + y / receivers as f32, SPECTRUM_HEIGHTS),
                }
            }
        }
        cx.notify();
    }

    /// Done dragging: what was changed is saved for next time.
    fn end_drag(&mut self, cx: &mut Context<Self>) {
        match self.drag.take() {
            Some(Drag::Divider { .. }) => self.update_settings(false, |_| {}),
            Some(Drag::Knob { knob, was, .. }) => self.turned(knob, was),
            None => return,
        }
        cx.notify();
    }

    fn import(&mut self, path: &Path) {
        let Some(db) = &mut self.db else { return };
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let added = Plan::from_file(path, None).and_then(|(plan, _)| {
            let id = db.add_system(&name, "Imported", &plan)?;
            Ok((id, plan.entries.len()))
        });
        match added {
            Ok((id, channels)) => {
                self.error = None;
                self.notice = Some(match channels {
                    1 => format!("Imported {name} with 1 channel."),
                    n => format!("Imported {name} with {n} channels."),
                });
                self.reload_systems();
                // Nothing else to scan: it must be what it was imported for.
                if self.selected.is_empty() {
                    self.selected = vec![id];
                    self.remember_selection();
                    self.start();
                }
            }
            Err(e) => self.error = Some(format!("Couldn't import {}: {e}", path.display())),
        }
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        if let Some(s) = &self.session {
            s.controls.set_muted(muted);
        }
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.notice = None;
        self.start();
    }

    // What can be done to a channel. The marks are remembered with it in
    // the database; the catch-all entry isn't a channel there.

    fn set_mark(&self, c: usize, set: fn(&Db, i64, bool) -> Result<(), String>, on: bool) {
        let channel = self.session.as_ref().and_then(|s| s.plan.entries.get(c)?.channel_id);
        if let (Some(db), Some(channel)) = (&self.db, channel) {
            set(db, channel, on).ok();
        }
    }

    /// Stay on a channel, or go back to scanning them all.
    fn hold(&mut self, c: usize, on: bool) {
        let Some(s) = &self.session else { return };
        s.controls.set_pinned(on.then_some(c));
        if on && s.controls.skipped(c) {
            s.controls.set_skipped(c, false);
            self.set_mark(c, Db::set_skip, false);
        }
    }

    fn skip(&mut self, c: usize, on: bool) {
        let Some(s) = &self.session else { return };
        s.controls.set_skipped(c, on);
        if on && s.controls.pinned() == Some(c) {
            s.controls.set_pinned(None);
        }
        self.notice = on.then(|| format!("Skipping {} until you turn Skip off.", s.plan.entries[c].tag));
        self.undo_skip = on.then_some(c);
        self.set_mark(c, Db::set_skip, on);
    }

    fn set_priority(&mut self, c: usize, on: bool) {
        let Some(s) = &self.session else { return };
        s.controls.set_priority(c, on);
        self.set_mark(c, Db::set_priority, on);
    }

    fn set_recorded(&mut self, c: usize, on: bool) {
        let Some(s) = &self.session else { return };
        s.controls.set_recorded(c, on);
        self.set_mark(c, Db::set_record, on);
        if on {
            // A channel worth recording is one not to miss: it becomes a
            // priority channel too (which can then be turned off on its own).
            s.controls.set_priority(c, true);
            s.controls.set_skipped(c, false);
            self.set_mark(c, Db::set_skip, false);
        }
    }

    /// The newest call that can be replayed.
    fn last_call(&self) -> Option<(u64, PathBuf)> {
        let live = self.session.as_ref()?.live.lock().unwrap();
        live.log
            .iter()
            .find_map(|call| Some((call.id, call.recording.clone()?)))
    }

    fn replay(&mut self, id: u64, recording: PathBuf) {
        if let Some(s) = &self.session {
            s.controls.replay(recording);
            self.replay_call = Some(id);
        }
    }

    fn open_settings(&mut self, open: bool) {
        if open && !self.leave_editor() {
            return;
        }
        self.show_settings = open;
        self.theme_search = None;
        self.themes = theme::available();
        self.audio_devices = audio::devices();
        self.audio_list_open = false;
    }

    /// Keyboard shortcuts, for when nothing is being typed into.
    fn shortcut(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if keystroke.key == "tab" {
            widgets::set_keyboard(true);
        }
        let command = modifiers.control || modifiers.platform;
        let (playing, held, replaying) = self.session.as_ref().map_or((None, None, false), |s| {
            let live = s.live.lock().unwrap();
            (live.playing, s.controls.pinned(), s.controls.replaying())
        });
        let typing = self.filter_focus.is_focused(window)
            || self.theme_focus.is_focused(window)
            || self.editor_focus.contains_focused(window, cx);
        match keystroke.key.as_str() {
            "tab" if modifiers.shift => window.focus_prev(),
            "tab" => window.focus_next(),
            "," if command => self.open_settings(!self.show_settings),
            "f" if command => self.focus_search(window),
            _ if typing || command || modifiers.alt => return,
            "escape" if self.show_settings => self.open_settings(false),
            "escape" if replaying => self.stop_replay(),
            "escape" => self.notice = None,
            "/" => self.focus_search(window),
            "m" => self.set_muted(!self.muted),
            "p" => self.set_paused(!self.paused),
            "r" if replaying => self.stop_replay(),
            "r" => {
                if let Some((id, recording)) = self.last_call() {
                    self.replay(id, recording);
                }
            }
            "h" => match (held, playing) {
                (Some(c), _) => self.hold(c, false),
                (None, Some(c)) => self.hold(c, true),
                (None, None) => return,
            },
            "s" => match playing {
                Some(c) if !replaying => self.skip(c, true),
                _ => return,
            },
            _ => {
                cx.notify();
                return;
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn stop_replay(&self) {
        if let Some(s) = &self.session {
            s.controls.stop_replay();
        }
    }

    fn focus_search(&mut self, window: &mut Window) {
        if self.session.is_none() || !self.leave_editor() {
            return;
        }
        self.show_settings = false;
        window.focus(&self.filter_focus);
    }

    /// Whether the filter lets a channel be shown.
    fn shows_channel(&self, c: usize, session: &Session, live: &Live) -> bool {
        let e = &session.plan.entries[c];
        (!self.filter.active_only || live.open[c] || live.encrypted[c].is_some())
            && (!self.filter.heard_only || live.calls[c] > 0)
            && self.filter.matches(&format!("{} {} {}", e.id(), e.tag, e.desc))
    }

    /// Whether the filter's words let a call in the activity log be shown.
    fn shows_call(&self, call: &session::Call) -> bool {
        let talkgroup = call.talkgroup.map_or(String::new(), |tg| format!("talkgroup {tg}"));
        let unit = call.unit.map_or(String::new(), |unit| format!("unit {unit}"));
        self.filter.matches(&format!(
            "{} {} {} {talkgroup} {unit}",
            call.label, call.name, call.description
        ))
    }
}

fn main() {
    // The app takes no options, but can say what it is.
    match std::env::args().nth(1).as_deref() {
        Some("-v" | "--version") => {
            println!("scanner-ui {} ({TITLE})", scanner::update::VERSION);
            println!("FFTs by {}", scanner::fft_backend());
            return;
        }
        // What the installer's updater task runs: this program rather than
        // `scanner update` because on Windows it has no console to flash up.
        Some("--update-quietly") => {
            let installed_in = std::env::current_exe()
                .ok()
                .and_then(|exe| Some(exe.parent()?.to_path_buf()));
            let updated = match installed_in {
                Some(dir) if !scanner::update::is_build_dir(&dir) => scanner::update::update_quietly(&dir),
                _ => Err("not an installed copy".to_string()),
            };
            std::process::exit(if updated.is_ok() { 0 } else { 1 })
        }
        Some("-h" | "--help") => {
            println!("usage: scanner-ui    the {TITLE} desktop app\n       scanner-ui --version");
            return;
        }
        _ => {}
    }
    Application::new().run(|cx: &mut App| {
        // Never open larger than the screen can show.
        let mut window_size = size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1));
        if let Some(display) = cx.primary_display().or_else(|| cx.displays().into_iter().next()) {
            let screen = display.bounds().size;
            window_size.width = window_size.width.min(screen.width * MAX_DISPLAY_SHARE);
            window_size.height = window_size.height.min(screen.height * MAX_DISPLAY_SHARE);
        }
        let bounds = Bounds::centered(None, window_size, cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(TITLE.into()),
                    ..Default::default()
                }),
                // Asking for server-side decorations gets none at all on
                // GNOME; draw our own wherever the compositor leaves it to us.
                window_decorations: Some(WindowDecorations::Client),
                window_min_size: Some(size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
                app_id: Some("com.fairhouse.dmps".into()),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| ScannerView::new(window, cx)),
        )
        .unwrap();
        cx.on_window_closed(|cx| cx.quit()).detach();
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_needs_every_word() {
        let filter = |query: &str| Filter {
            query: query.into(),
            ..Filter::default()
        };
        let channel = "488.3125 San Mateo PD1 San Mateo Police Dispatch";
        assert!(filter("").matches(channel));
        assert!(filter("  ").matches(channel));
        assert!(filter("mateo DISPATCH").matches(channel));
        assert!(filter("488.3").matches(channel));
        assert!(!filter("mateo fire").matches(channel));
        assert!(!filter("").is_set() && filter("x").is_set());
    }
}
