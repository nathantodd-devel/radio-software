//! Editing the channel database from the app: forms for a system, for a
//! channel and for importing from RadioReference, shown in place of the
//! channel list.

use gpui::{AnyElement, Context, FontWeight, KeyDownEvent, Window, div, prelude::*, px, rgb};
use scanner::plan::{Entry, Kind, Plan};
use scanner::radioreference::{self, Credentials, Imported};

use crate::ScannerView;
use crate::theme::theme;
use crate::widgets::{TextInput, form_button, segment, segments};

/// Frequencies the receivers can tune, in MHz.
const TUNABLE_MHZ: std::ops::RangeInclusive<f64> = 24.0..=1800.0;
const FIELD_WIDTH: f32 = 420.;

/// What kind of channel is being edited.
#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    FmWide,
    FmNarrow,
    P25,
    Talkgroup,
}

impl Mode {
    const ALL: [(Mode, &'static str); 4] = [
        (Mode::FmWide, "FM wide"),
        (Mode::FmNarrow, "FM narrow"),
        (Mode::P25, "P25 channel"),
        (Mode::Talkgroup, "P25 talkgroup"),
    ];
}

pub enum Editing {
    /// A system; `None` for one that doesn't exist yet.
    System(Option<i64>),
    /// A channel of `system`; the entry holds what the form doesn't show.
    Channel { system: i64, entry: Entry, mode: Mode },
    /// An import from RadioReference.com: of a county's conventional
    /// channels if `county`, otherwise of a trunked system. `busy` while
    /// the import is under way.
    RadioReference { county: bool, busy: bool },
}

struct Field {
    label: &'static str,
    hint: &'static str,
    value: TextInput,
}

/// A form that is open.
pub struct Editor {
    what: Editing,
    fields: Vec<Field>,
    /// The field being typed into.
    active: usize,
    /// Delete was clicked once; a second click does it.
    confirm_delete: bool,
    error: Option<String>,
    /// Something has been changed that closing would lose.
    changed: bool,
    /// Closing was asked for with changes unsaved; a second time does it.
    confirm_discard: bool,
}

// Fields of the system form.
const NAME: usize = 0;
const LOCATION: usize = 1;
const SITE_FREQUENCIES: usize = 2;
// Fields of the channel form (NAME is shared).
const DESCRIPTION: usize = 1;
const FREQUENCY: usize = 2;
const TONE: usize = 3;
const NAC: usize = 4;
const TALKGROUP: usize = 5;
// Fields of the RadioReference form.
const RR_USERNAME: usize = 0;
const RR_PASSWORD: usize = 1;
const RR_APP_KEY: usize = 2;
const RR_ID: usize = 3;

impl Editor {
    fn field(label: &'static str, hint: &'static str, value: String) -> Field {
        Field {
            label,
            hint,
            value: value.as_str().into(),
        }
    }

    /// The fields that apply to what is being edited.
    fn visible(&self) -> Vec<usize> {
        match &self.what {
            Editing::System(_) => vec![NAME, LOCATION, SITE_FREQUENCIES],
            Editing::RadioReference { .. } => vec![RR_USERNAME, RR_PASSWORD, RR_APP_KEY, RR_ID],
            Editing::Channel { mode, .. } => match mode {
                Mode::FmWide | Mode::FmNarrow => vec![NAME, DESCRIPTION, FREQUENCY, TONE],
                Mode::P25 => vec![NAME, DESCRIPTION, FREQUENCY, NAC],
                Mode::Talkgroup => vec![NAME, DESCRIPTION, TALKGROUP],
            },
        }
    }

    fn text(&self, field: usize) -> &str {
        self.fields[field].value.text().trim()
    }

    /// The channel the form describes, or what is wrong with it.
    fn channel(&self, entry: &Entry, mode: Mode) -> Result<Entry, String> {
        let freq_hz = || -> Result<f64, String> {
            let mhz: f64 = self
                .text(FREQUENCY)
                .parse()
                .map_err(|_| "Frequency must be a number of MHz, like 154.34")?;
            if !TUNABLE_MHZ.contains(&mhz) {
                return Err(format!(
                    "Frequency must be between {} and {} MHz",
                    TUNABLE_MHZ.start(),
                    TUNABLE_MHZ.end()
                ));
            }
            Ok((mhz * 1e6).round())
        };
        let optional = |field: usize| Some(self.text(field)).filter(|t| !t.is_empty());
        let kind = match mode {
            Mode::FmWide | Mode::FmNarrow => {
                let (tone_hz, dcs) = scanner::plan::parse_squelch(self.text(TONE))
                    .ok_or("Tone must be a CTCSS frequency in Hz, like 114.8, a DCS code, like D023, or empty")?;
                Kind::Analog {
                    freq_hz: freq_hz()?,
                    tone_hz,
                    dcs,
                    narrow: mode == Mode::FmNarrow,
                }
            }
            Mode::P25 => Kind::Digital {
                freq_hz: freq_hz()?,
                nac: optional(NAC)
                    .map(|n| u16::from_str_radix(n, 16).map_err(|_| "NAC must be three hex digits, like 293, or empty"))
                    .transpose()?,
            },
            Mode::Talkgroup => Kind::Talkgroup {
                system: 0,
                id: self
                    .text(TALKGROUP)
                    .parse()
                    .map_err(|_| "Talkgroup must be a number from 0 to 65535")?,
            },
        };
        if self.text(NAME).is_empty() {
            return Err("The channel needs a name".into());
        }
        Ok(Entry {
            channel_id: entry.channel_id,
            skip: entry.skip,
            priority: entry.priority,
            record: entry.record,
            kind,
            tag: self.text(NAME).to_string(),
            desc: self.text(DESCRIPTION).to_string(),
        })
    }

    /// The system form's site frequencies in Hz, or what is wrong with them.
    fn site_frequencies(&self) -> Result<Vec<f64>, String> {
        let mut freqs = Vec::new();
        for part in self.text(SITE_FREQUENCIES).split([',', ' ']).filter(|p| !p.is_empty()) {
            let mhz: f64 = part
                .parse()
                .map_err(|_| format!("{part:?} is not a frequency in MHz"))?;
            if !TUNABLE_MHZ.contains(&mhz) {
                return Err(format!("{part} MHz is outside what receivers can tune"));
            }
            freqs.push((mhz * 1e6).round());
        }
        Ok(freqs)
    }
}

impl ScannerView {
    /// Open the form for a system, or for a new one.
    pub fn edit_system(&mut self, id: Option<i64>, window: &mut Window) {
        let system = id.and_then(|id| self.systems.iter().find(|s| s.id == id));
        let sites = id
            .and_then(|id| self.db.as_ref()?.p25_frequencies(id).ok())
            .unwrap_or_default();
        let sites: Vec<String> = sites.iter().map(|hz| format!("{}", hz / 1e6)).collect();
        self.open_editor(
            Editor {
                what: Editing::System(id),
                fields: vec![
                    Editor::field(
                        "Name",
                        "What it is called in the list, like City Police",
                        system.map(|s| s.name.clone()).unwrap_or_default(),
                    ),
                    Editor::field(
                        "County",
                        "Shown as the heading it is listed under",
                        system.map(|s| s.location.clone()).unwrap_or_default(),
                    ),
                    Editor::field(
                        "P25 trunked site frequencies",
                        "MHz, separated by commas; only for a trunked system with talkgroups",
                        sites.join(", "),
                    ),
                ],
                active: NAME,
                confirm_delete: false,
                error: None,
                changed: false,
                confirm_discard: false,
            },
            window,
        );
    }

    /// Open the form for a channel, or for a new one in `system`.
    pub fn edit_channel(&mut self, system: i64, id: Option<i64>, window: &mut Window) {
        let existing = id.and_then(|id| self.db.as_ref()?.channel(id).ok());
        let (system, entry) = existing.unwrap_or((
            system,
            Entry {
                channel_id: None,
                skip: false,
                priority: false,
                record: false,
                kind: Kind::Analog {
                    freq_hz: 0.0,
                    tone_hz: None,
                    dcs: None,
                    narrow: true,
                },
                tag: String::new(),
                desc: String::new(),
            },
        ));
        let mhz = |hz: f64| {
            if hz > 0.0 {
                format!("{}", hz / 1e6)
            } else {
                String::new()
            }
        };
        let (mode, freq, tone, nac, talkgroup) = match entry.kind {
            Kind::Analog {
                freq_hz,
                tone_hz,
                dcs,
                narrow,
            } => (
                if narrow { Mode::FmNarrow } else { Mode::FmWide },
                mhz(freq_hz),
                scanner::plan::squelch_text(tone_hz, dcs),
                String::new(),
                String::new(),
            ),
            Kind::Digital { freq_hz, nac } => (
                Mode::P25,
                mhz(freq_hz),
                String::new(),
                nac.map(|n| format!("{n:03X}")).unwrap_or_default(),
                String::new(),
            ),
            Kind::Talkgroup { id, .. } => (
                Mode::Talkgroup,
                String::new(),
                String::new(),
                String::new(),
                id.to_string(),
            ),
            Kind::OtherTalkgroups { .. } => return,
        };
        self.open_editor(
            Editor {
                fields: vec![
                    Editor::field("Name", "Short name shown in the list", entry.tag.clone()),
                    Editor::field("Description", "Optional", entry.desc.clone()),
                    Editor::field("Frequency", "MHz, like 154.34", freq),
                    Editor::field("CTCSS tone", "Hz, like 114.8; empty to open on any signal", tone),
                    Editor::field("NAC", "Three hex digits, like 293; empty for any", nac),
                    Editor::field("Talkgroup", "Decimal number, like 865", talkgroup),
                ],
                what: Editing::Channel { system, entry, mode },
                active: NAME,
                confirm_delete: false,
                error: None,
                changed: false,
                confirm_discard: false,
            },
            window,
        );
    }

    /// Open the form for importing from RadioReference.com. The username
    /// and application key are remembered from last time; the password
    /// never is.
    pub fn import_from_radioreference(&mut self, window: &mut Window) {
        let saved = |key: &str| self.db.as_ref().and_then(|db| db.setting(key)).unwrap_or_default();
        self.open_editor(
            Editor {
                what: Editing::RadioReference {
                    county: false,
                    busy: false,
                },
                fields: vec![
                    Editor::field(
                        "Username",
                        "Your RadioReference username, not your email address",
                        saved("rr_username"),
                    ),
                    Editor::field("Password", "Not saved", String::new()),
                    Editor::field(
                        "Application key",
                        "Issued by RadioReference to developers on request",
                        saved("rr_app_key"),
                    ),
                    Editor::field(
                        "ID",
                        "The number in the page address: …/db/sid/6919 or …/db/browse/ctid/223",
                        String::new(),
                    ),
                ],
                active: RR_USERNAME,
                confirm_delete: false,
                error: None,
                changed: false,
                confirm_discard: false,
            },
            window,
        );
    }

    /// Fetch what the RadioReference form asks for, off the UI's thread,
    /// and add it to the database when it arrives.
    fn start_radioreference_import(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else { return };
        let Editing::RadioReference { county, busy: false } = editor.what else {
            return;
        };
        let creds = Credentials {
            username: editor.text(RR_USERNAME).to_string(),
            password: editor.fields[RR_PASSWORD].value.text().to_string(),
            app_key: editor.text(RR_APP_KEY).to_string(),
        };
        let id: Result<i64, _> = editor.text(RR_ID).parse();
        let (Ok(id), false) = (
            id,
            creds.username.is_empty() || creds.password.is_empty() || creds.app_key.is_empty(),
        ) else {
            editor.error = Some("Fill in the username, password, application key and a numeric ID".into());
            return;
        };
        if let Some(db) = &self.db {
            db.set_setting("rr_username", &creds.username).ok();
            db.set_setting("rr_app_key", &creds.app_key).ok();
        }
        editor.what = Editing::RadioReference { county, busy: true };
        editor.error = None;
        let fetch = cx.background_executor().spawn(async move {
            if county {
                radioreference::county_systems(&creds, id)
            } else {
                radioreference::trunked_system(&creds, id).map(|system| vec![system])
            }
        });
        cx.spawn(async move |this, cx| {
            let fetched = fetch.await;
            this.update(cx, |this, cx| {
                this.finish_radioreference_import(fetched);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn finish_radioreference_import(&mut self, fetched: Result<Vec<Imported>, String>) {
        // The form may have been closed while waiting; the import still counts.
        let added = fetched.and_then(|systems| {
            let db = self.db.as_mut().ok_or("no channel database")?;
            let mut summary = Vec::new();
            for system in systems {
                db.add_system(&system.name, &system.location, &system.plan)?;
                let mut line = format!("Imported {} ({} channels)", system.name, system.plan.entries.len());
                if !system.notes.is_empty() {
                    line.push_str(&format!(": {}", system.notes.join("; ")));
                }
                summary.push(line);
            }
            Ok(summary.join(". "))
        });
        match added {
            Ok(summary) => {
                if matches!(
                    self.editor.as_ref().map(|e| &e.what),
                    Some(Editing::RadioReference { .. })
                ) {
                    self.editor = None;
                }
                self.reload_systems();
                self.notice = Some(summary);
            }
            Err(e) => {
                if let Some(editor) = &mut self.editor
                    && let Editing::RadioReference { busy, .. } = &mut editor.what
                {
                    *busy = false;
                    editor.error = Some(e);
                } else {
                    self.error = Some(e);
                }
            }
        }
    }

    /// Close any form that is open, unless that would lose changes: then
    /// it only says so, and the next time closes it. Returns whether it is
    /// closed.
    pub fn leave_editor(&mut self) -> bool {
        match &mut self.editor {
            Some(editor) if editor.changed && !editor.confirm_discard => {
                editor.confirm_discard = true;
                editor.error = Some("Your changes aren't saved. Save them, or choose Discard changes.".into());
                false
            }
            editor => {
                *editor = None;
                true
            }
        }
    }

    fn open_editor(&mut self, editor: Editor, window: &mut Window) {
        if !self.leave_editor() {
            return;
        }
        self.show_systems = false;
        self.notice = None;
        self.editor = Some(editor);
        self.show_settings = false;
        window.focus(&self.editor_focus);
    }

    /// Typing in the open form: Tab moves between fields, Enter saves and
    /// Escape closes without saving.
    fn editor_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else { return };
        let visible = editor.visible();
        let at = visible.iter().position(|&f| f == editor.active).unwrap_or(0);
        match event.keystroke.key.as_str() {
            "escape" => {
                self.leave_editor();
            }
            "enter" => self.save_editor(false, window, cx),
            "tab" => {
                let step = if event.keystroke.modifiers.shift {
                    visible.len() - 1
                } else {
                    1
                };
                editor.active = visible[(at + step) % visible.len()];
            }
            _ => {
                let active = editor.active;
                let before = editor.fields[active].value.text().to_string();
                if !editor.fields[active].value.key(event, cx) {
                    return;
                }
                if editor.fields[active].value.text() != before {
                    editor.changed = true;
                    editor.confirm_discard = false;
                    editor.error = None;
                }
                editor.confirm_delete = false;
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Write the form to the database and rescan with the result. On a
    /// problem the form stays open and says what it is. Afterwards a form
    /// for a channel opens if there is `another` to add, or if a new system
    /// has none yet.
    fn save_editor(&mut self, another: bool, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.editor.as_ref().map(|e| &e.what),
            Some(Editing::RadioReference { .. })
        ) {
            return self.start_radioreference_import(cx);
        }
        let (Some(editor), Some(db)) = (&self.editor, &mut self.db) else {
            return;
        };
        let saved = match &editor.what {
            Editing::System(id) => (|| {
                if editor.text(NAME).is_empty() {
                    return Err("The system needs a name".to_string());
                }
                let sites = editor.site_frequencies()?;
                let id = match id {
                    Some(id) => {
                        db.rename_system(*id, editor.text(NAME), editor.text(LOCATION))?;
                        *id
                    }
                    None => db.add_system(editor.text(NAME), editor.text(LOCATION), &Plan::default())?,
                };
                db.set_p25_frequencies(id, &sites)?;
                Ok(Some(id))
            })(),
            Editing::Channel { system, entry, mode } => editor
                .channel(entry, *mode)
                .and_then(|channel| db.save_channel(*system, &channel))
                .map(|_| Some(*system)),
            Editing::RadioReference { .. } => Ok(None),
        };
        let new_system = matches!(editor.what, Editing::System(None));
        match saved {
            Ok(system) => {
                // A new system is made to be scanned.
                if let (true, Some(id)) = (new_system, system) {
                    self.selected.push(id);
                }
                self.close_editor();
                if let (true, Some(id)) = (another || new_system, system) {
                    self.edit_channel(id, None, window);
                }
            }
            Err(e) => self.editor.as_mut().unwrap().error = Some(e),
        }
    }

    /// Delete what the form is editing; the first call only asks.
    fn delete_edited(&mut self) {
        let (Some(editor), Some(db)) = (&mut self.editor, &mut self.db) else {
            return;
        };
        if !editor.confirm_delete {
            editor.confirm_delete = true;
            return;
        }
        let deleted = match &editor.what {
            Editing::System(Some(id)) => db.remove_system(*id),
            Editing::Channel { entry, .. } => entry.channel_id.map_or(Ok(()), |id| db.delete_channel(id)),
            Editing::System(None) | Editing::RadioReference { .. } => Ok(()),
        };
        match deleted {
            Ok(()) => self.close_editor(),
            Err(e) => editor.error = Some(e),
        }
    }

    /// Move the channel being edited up or down its system's list.
    fn move_edited(&mut self, up: bool) {
        let (Some(editor), Some(db)) = (&mut self.editor, &mut self.db) else {
            return;
        };
        if let Editing::Channel { entry, .. } = &editor.what
            && let Some(id) = entry.channel_id
        {
            editor.error = db.move_channel(id, up).err();
            self.rescan();
        }
    }

    /// Close the form and scan with whatever changed.
    fn close_editor(&mut self) {
        self.editor = None;
        self.rescan();
    }

    fn rescan(&mut self) {
        self.reload_systems();
        self.remember_selection();
        self.start();
    }

    pub fn editor_page(&self, editor: &Editor, cx: &mut Context<Self>) -> AnyElement {
        let (title, exists) = match &editor.what {
            Editing::System(id) => (if id.is_some() { "Edit system" } else { "New system" }, id.is_some()),
            Editing::Channel { entry, .. } => (
                if entry.channel_id.is_some() {
                    "Edit channel"
                } else {
                    "New channel"
                },
                entry.channel_id.is_some(),
            ),
            Editing::RadioReference { .. } => ("Import from RadioReference", false),
        };
        let importing = matches!(editor.what, Editing::RadioReference { busy: true, .. });
        let mut page = div()
            .id("editor")
            .track_focus(&self.editor_focus)
            .on_key_down(cx.listener(|this, event, window, cx| this.editor_key(event, window, cx)))
            .flex_1()
            .h_full()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .px_4()
                    .pt_3()
                    .pb_1()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .child(title),
            );

        if let Editing::Channel { mode, .. } = &editor.what {
            let current = *mode;
            page = page.child(
                div()
                    .flex()
                    .px_4()
                    .py_2()
                    .child(segments().children(Mode::ALL.iter().map(|&(mode, label)| {
                        segment(label, label, mode == current)
                            .tab_stop(false)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(editor) = &mut this.editor
                                    && let Editing::Channel { mode: chosen, .. } = &mut editor.what
                                {
                                    *chosen = mode;
                                    editor.active = NAME;
                                    editor.changed = true;
                                }
                                cx.notify();
                            }))
                    }))),
            );
        }

        if let Editing::RadioReference { county, .. } = editor.what {
            let choices = [(false, "Trunked system (P25)"), (true, "County (conventional)")];
            page = page.child(
                div()
                    .flex()
                    .px_4()
                    .py_2()
                    .child(segments().children(choices.map(|(choice, label)| {
                        segment(label, label, choice == county)
                            .tab_stop(false)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(editor) = &mut this.editor
                                    && let Editing::RadioReference { county, .. } = &mut editor.what
                                {
                                    *county = choice;
                                }
                                cx.notify();
                            }))
                    }))),
            );
        }

        let is_import = matches!(editor.what, Editing::RadioReference { .. });
        for field in editor.visible() {
            let Field { label, hint, value } = &editor.fields[field];
            let active = field == editor.active;
            // Passwords are shown as dots.
            let masked = is_import && field == RR_PASSWORD;
            let shown = match masked {
                true => "•".repeat(value.text().chars().count()),
                false => value.text().to_string(),
            };
            page = page.child(
                div()
                    .px_4()
                    .py_1()
                    .child(div().text_sm().text_color(rgb(theme().muted)).child(*label))
                    .child(
                        div()
                            .id(("field", field))
                            .max_w(px(FIELD_WIDTH))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(if active { theme().accent } else { theme().border }))
                            .bg(rgb(theme().panel))
                            .cursor_text()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(editor) = &mut this.editor {
                                    editor.active = field;
                                }
                                window.focus(&this.editor_focus);
                                cx.notify();
                            }))
                            .child(match (shown.is_empty(), active) {
                                (_, true) => div().child(value.with_caret(masked)),
                                // Holds the place of a line of text.
                                (true, false) => div().child(" "),
                                (false, false) => div().child(shown),
                            }),
                    )
                    // Always there, so that nothing moves as fields are
                    // filled in, and help isn't mistaken for a value.
                    .child(div().pt_1().text_xs().text_color(rgb(theme().muted)).child(*hint)),
            );
        }

        if let Some(error) = &editor.error {
            page = page.child(
                div()
                    .px_4()
                    .py_2()
                    .text_sm()
                    .text_color(rgb(theme().error_text))
                    .child(error.clone()),
            );
        }

        let mut actions = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .px_4()
            .py_3()
            .child(
                form_button(
                    "save",
                    match (is_import, importing) {
                        (false, _) => "Save",
                        (true, false) => "Import",
                        (true, true) => "Importing…",
                    },
                    !importing,
                    theme().accent,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.save_editor(false, window, cx);
                    cx.notify();
                })),
            )
            .child(
                form_button(
                    "cancel",
                    if editor.confirm_discard {
                        "Discard changes"
                    } else {
                        "Cancel"
                    },
                    editor.confirm_discard,
                    theme().error,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.leave_editor();
                    cx.notify();
                })),
            );
        if matches!(&editor.what, Editing::Channel { entry, .. } if entry.channel_id.is_none()) {
            actions = actions.child(
                form_button("save-another", "Save and add another", false, theme().accent).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.save_editor(true, window, cx);
                        cx.notify();
                    },
                )),
            );
        }
        if exists {
            if matches!(editor.what, Editing::Channel { .. }) {
                for (id, label, up) in [("move-up", "Move up", true), ("move-down", "Move down", false)] {
                    actions = actions.child(form_button(id, label, false, theme().accent).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.move_edited(up);
                            cx.notify();
                        },
                    )));
                }
            }
            if let Editing::System(Some(system)) = editor.what {
                actions = actions.child(
                    form_button("add-channel", "Add channel", false, theme().accent).on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.edit_channel(system, None, window);
                            cx.notify();
                        },
                    )),
                );
            }
            let label = match (&editor.what, editor.confirm_delete) {
                (_, false) => "Delete…".to_string(),
                (Editing::System(Some(id)), true) => {
                    let channels = self.systems.iter().find(|s| s.id == *id).map_or(0, |s| s.channels);
                    format!("Delete it and its {channels} channels?")
                }
                (_, true) => "Really delete it?".to_string(),
            };
            actions = actions.max_w(px(720.)).child(div().flex_1()).child(
                form_button("delete", label, editor.confirm_delete, theme().error).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.delete_edited();
                        cx.notify();
                    },
                )),
            );
        }
        page.child(actions)
            .child(
                div()
                    .px_4()
                    .text_sm()
                    .text_color(rgb(theme().muted))
                    .child(match editor.what {
                        Editing::System(_) => "Tab moves between fields, Enter saves, Escape cancels.",
                        Editing::RadioReference { .. } => {
                            "Needs a RadioReference premium subscription and an application key. A county \
                             import makes one system per category and can take a minute. Analog FM and \
                             unencrypted P25 are imported; everything else is left out."
                        }
                        Editing::Channel { .. } => {
                            "Tab moves between fields, Enter saves, Escape cancels. \
                         Channels higher in the list win when several are active."
                        }
                    }),
            )
            .into_any_element()
    }
}
