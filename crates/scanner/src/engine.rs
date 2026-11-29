//! The receive loop: samples in from a radio receiver, speaker audio, recordings and
//! [`Event`]s out. Blocking; front ends run it on a thread of its own and
//! steer it through [`Controls`].

use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufReader, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::Duration;

use chrono::Local;
use radiocore::normalize::Normalizer;
use radiocore::{Channelizer, Complex32, NfmChannel, NfmConfig, P25Channel, P25Frame, P25p2Channel, P25p2Frame};
use receiver::{Block, Driver, Receiver};

use crate::plan::{self, BIN_HZ, Entry, Kind, Listener, Plan};
use crate::wav;

const CHANNEL_BINS: usize = 96; // 48 kHz per channel
const CHANNEL_RATE: f32 = 48_000.0;
const AUDIO_RATE: u32 = 16_000;
const IF_CUTOFF_HZ: f64 = 9_000.0;
/// Fraction of the sample rate taken to be usable when reading samples
/// from stdin, and by [`usable_span_hz`]: an Airspy's.
const DEFAULT_USABLE_BANDWIDTH: f64 = 0.9;
/// Blocks (milliseconds) between [`Event::Levels`] reports.
const LEVEL_BLOCKS: u64 = 100;
/// Blocks between [`Event::Spectrum`] reports; each is the average of them.
const SPECTRUM_BLOCKS: u64 = 100;
/// Columns in a [`Event::Spectrum`] report.
pub const SPECTRUM_COLUMNS: usize = 512;
/// The spectrum shown is the band's span with this much more either side,
/// as a share of it, and never narrower than [`SPECTRUM_MIN_SPAN_HZ`].
const SPECTRUM_MARGIN: f64 = 0.05;
const SPECTRUM_MIN_SPAN_HZ: f64 = 100_000.0;
/// Decoded P25 speech as audio; at this scale it sits about level with the
/// analog channels at the same volume setting.
const P25_LEVEL: f32 = 1.0 / 32768.0;
/// P25 voice arrives 180 ms at a time; this much is buffered (in 16 kHz
/// samples) before a call starts playing, so playback doesn't run dry.
const P25_PREBUFFER: usize = 4320;
/// Seconds of reception to throw away while the tuner settles: after the
/// device starts, and after each change of band.
const START_SETTLE_SECS: f64 = 0.3;
const RETUNE_SETTLE_SECS: f64 = 0.1;
/// Scanning one channel at a time: how long to look at a channel before
/// deciding nothing is there, and how far off the channel to tune so that it
/// isn't at the centre of the passband, where the tuner's own leakage lands.
const CHANNEL_CHECK_SECS: f32 = 0.05;
const CHANNEL_OFFSET_HZ: f64 = 300_000.0;
/// How near a frequency a control channel names must be to one in the plan
/// to be taken as that one.
const GRANT_MATCH_HZ: f64 = 1_000.0;
/// How long a channel stays marked as carrying encrypted traffic after the
/// last sign of it: speech comes every 180 ms, the control channel's
/// reminders that a call is going about once a second.
const ENCRYPTED_HOLD_SECS: f32 = 1.5;

/// Where the samples come from.
#[derive(Clone)]
pub enum Source {
    /// Every receiver attached, of every kind in [`drivers`]. With more
    /// than one, the bands are shared between them.
    Auto,
    /// Every receiver of the kind whose driver has this id ("airspy",
    /// "rtlsdr"...), from [`drivers`].
    Kind(String),
    /// The receivers this driver opens, which needn't be one of
    /// [`drivers`]: anything implementing the `receiver` crate's traits.
    Driver(Arc<dyn Driver>),
    /// USB devices the operating system has opened for us (Android, where
    /// a program can't open them itself): each goes to whichever of
    /// [`drivers`] handles its ids.
    Usb(Vec<UsbDevice>),
    /// 16-bit I/Q read from stdin.
    Stdin,
}

/// A USB device the operating system has opened for the program.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UsbDevice {
    pub vendor: u16,
    pub product: u16,
    /// The file descriptor of the connection, which stays the caller's to
    /// close once nothing is using the device.
    pub fd: i32,
}

/// The USB (vendor, product) ids of every device [`drivers`] can use when
/// the operating system does the opening: what to ask it for.
pub fn usb_ids() -> Vec<(u16, u16)> {
    drivers().iter().flat_map(|driver| driver.usb_ids()).collect()
}

/// The kinds of receiver that come with the scanner, in the order they are
/// looked for.
pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![
        Arc::new(airspy::Driver),
        Arc::new(hackrf::Driver),
        Arc::new(rtlsdr::Driver),
    ]
}

/// How the channels of a plan are covered.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ScanMode {
    /// Receive everything at once; refuse a plan too spread out for that.
    OneBand,
    /// Receive a whole band at once, and take turns between bands when the
    /// plan needs more than one.
    HopBands,
    /// Listen to one frequency at a time, moving on when it is quiet: slow
    /// to notice traffic, but light on the computer and the USB link.
    Channels,
}

impl ScanMode {
    const IDS: [(ScanMode, &str); 3] = [
        (ScanMode::OneBand, "band"),
        (ScanMode::HopBands, "hop"),
        (ScanMode::Channels, "channel"),
    ];

    /// A short name for the mode, for command lines and saved settings.
    pub fn id(self) -> &'static str {
        Self::IDS.iter().find(|m| m.0 == self).map_or("", |m| m.1)
    }

    /// The mode with this [`id`](Self::id).
    pub fn from_id(id: &str) -> Option<Self> {
        Self::IDS.iter().find(|m| m.1 == id).map(|m| m.0)
    }
}

pub struct Config {
    /// Receiver gain, from 0 to 21 (`receiver::GAIN_LEVELS`), which each
    /// driver spreads over its device's range.
    pub gain: u8,
    /// Correction for the receiver's frequency reference, in parts per
    /// million; for cheap RTL-SDRs. Accurate receivers ignore it.
    pub ppm: i32,
    /// Power an amplifier at the antenna through the coax.
    pub bias_tee: bool,
    /// Seconds to stay on a channel after it goes quiet.
    pub hold_secs: f32,
    /// Directory to save every transmission to, as WAV files.
    pub record: Option<PathBuf>,
    /// Directory to save the transmissions of channels marked for recording
    /// to, whether or not everything else is being saved.
    pub record_marked: Option<PathBuf>,
    /// Sample rate; `None` for the fastest the device offers.
    /// Scanning one channel at a time always uses the slowest.
    pub rate: Option<u32>,
    pub source: Source,
    /// Play audio through the speakers.
    pub audio: bool,
    /// Which output to play it on; `None` for the system's default.
    pub audio_device: Option<String>,
    pub scan: ScanMode,
    /// Seconds to listen to a quiet band before moving to the next; when
    /// scanning one channel at a time, how long to wait on a signal for the
    /// channel to open.
    pub dwell_secs: f32,
    /// Seconds after which a band that stays busy is left anyway, between
    /// transmissions, so the other bands get a turn.
    pub max_stay_secs: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            gain: 17,
            ppm: 0,
            bias_tee: false,
            hold_secs: 1.5,
            record: None,
            record_marked: None,
            rate: None,
            source: Source::Auto,
            audio: true,
            audio_device: None,
            scan: ScanMode::HopBands,
            dwell_secs: 1.5,
            max_stay_secs: 20.0,
        }
    }
}

/// Knobs that can be turned while the engine runs.
pub struct Controls {
    stop: AtomicBool,
    muted: AtomicBool,
    normalize: AtomicBool,
    volume: AtomicU32,
    squelch_db: AtomicU32,
    pinned: AtomicUsize,
    skipped: Vec<AtomicBool>,
    priority: Vec<AtomicBool>,
    recorded: Vec<AtomicBool>,
    /// A recording to play (or `None` to stop playing one), until the engine
    /// picks the request up.
    replay_request: Mutex<Option<Option<PathBuf>>>,
    replaying: AtomicBool,
}

impl Controls {
    /// Controls for running `plan`, with its channels' saved skips and
    /// priorities applied.
    pub fn new(plan: &Plan, volume: f32, squelch_db: f32) -> Self {
        Self {
            stop: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            normalize: AtomicBool::new(false),
            volume: AtomicU32::new(volume.to_bits()),
            squelch_db: AtomicU32::new(squelch_db.to_bits()),
            pinned: AtomicUsize::new(usize::MAX),
            skipped: plan.entries.iter().map(|e| AtomicBool::new(e.skip)).collect(),
            priority: plan.entries.iter().map(|e| AtomicBool::new(e.priority)).collect(),
            recorded: plan.entries.iter().map(|e| AtomicBool::new(e.record)).collect(),
            replay_request: Mutex::new(None),
            replaying: AtomicBool::new(false),
        }
    }

    /// Ask [`run`] to return.
    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }

    pub fn muted(&self) -> bool {
        self.muted.load(Relaxed)
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Relaxed);
    }

    /// Whether every channel is brought to the same loudness, so the
    /// volume setting sets how loud everything is.
    pub fn normalize(&self) -> bool {
        self.normalize.load(Relaxed)
    }

    pub fn set_normalize(&self, normalize: bool) {
        self.normalize.store(normalize, Relaxed);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Relaxed))
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume.store(volume.to_bits(), Relaxed);
    }

    /// Carrier level over the noise floor needed to open a channel.
    pub fn squelch_db(&self) -> f32 {
        f32::from_bits(self.squelch_db.load(Relaxed))
    }

    pub fn set_squelch_db(&self, db: f32) {
        self.squelch_db.store(db.to_bits(), Relaxed);
    }

    /// The one channel being listened to, when not scanning.
    pub fn pinned(&self) -> Option<usize> {
        Some(self.pinned.load(Relaxed)).filter(|&c| c != usize::MAX)
    }

    pub fn set_pinned(&self, channel: Option<usize>) {
        self.pinned.store(channel.unwrap_or(usize::MAX), Relaxed);
    }

    /// Skipped channels are ignored entirely: not played, logged or recorded.
    pub fn skipped(&self, channel: usize) -> bool {
        self.skipped[channel].load(Relaxed)
    }

    pub fn set_skipped(&self, channel: usize, skipped: bool) {
        self.skipped[channel].store(skipped, Relaxed);
    }

    /// Priority channels interrupt whatever else is playing.
    pub fn priority(&self, channel: usize) -> bool {
        self.priority[channel].load(Relaxed)
    }

    pub fn set_priority(&self, channel: usize, priority: bool) {
        self.priority[channel].store(priority, Relaxed);
    }

    /// Channels marked for recording have their calls saved to
    /// [`Config::record_marked`].
    pub fn recorded(&self, channel: usize) -> bool {
        self.recorded[channel].load(Relaxed)
    }

    pub fn set_recorded(&self, channel: usize, recorded: bool) {
        self.recorded[channel].store(recorded, Relaxed);
    }

    /// Play a recording made by this engine in place of live audio.
    pub fn replay(&self, recording: PathBuf) {
        *self.replay_request.lock().unwrap() = Some(Some(recording));
    }

    pub fn stop_replay(&self) {
        *self.replay_request.lock().unwrap() = Some(None);
    }

    /// Whether a recording is playing.
    pub fn replaying(&self) -> bool {
        self.replaying.load(Relaxed)
    }
}

pub enum Event<'a> {
    /// A transmission started; `playing` if it is the one on the speaker.
    /// For P25 calls, `talkgroup` and the calling radio's `unit` ID are
    /// given when the call carried them.
    Opened {
        channel: usize,
        snr_db: f32,
        playing: bool,
        talkgroup: Option<u16>,
        unit: Option<u32>,
    },
    /// A transmission ended after `secs` seconds; `recording` is its file
    /// if recording is on. `unit` is as in `Opened`, for calls that only
    /// named their radio partway through.
    Closed {
        channel: usize,
        secs: f32,
        unit: Option<u32>,
        recording: Option<PathBuf>,
    },
    /// An encrypted call started (`on`) or ended on a channel. It isn't
    /// decoded, played or recorded: this only says it is there, and for
    /// which talkgroup when that is known.
    Encrypted {
        channel: usize,
        on: bool,
        talkgroup: Option<u16>,
    },
    /// The channel on the speaker changed.
    Playing(Option<usize>),
    /// Carrier level over the noise floor for every channel, in dB.
    Levels(&'a [f32]),
    /// The next millisecond of what is playing, as 16 kHz mono audio: the
    /// same samples the speaker gets. Not sent while nothing is playing.
    Audio(&'a [i16]),
    /// The receivers being scanned with, by name. Sent once, at the start.
    Receivers(&'a [String]),
    /// Receiver `receiver` (its place in [`Event::Receivers`]) is tuned to
    /// its band `index` of `count`, covering `lo_hz` to `hi_hz`.
    Band {
        receiver: usize,
        index: usize,
        count: usize,
        lo_hz: f64,
        hi_hz: f64,
    },
    /// What receiver `receiver` picked up over the last tenth of a second
    /// from `lo_hz` to `hi_hz`: the power in each of [`SPECTRUM_COLUMNS`]
    /// equal slices of that span, in dB of full scale.
    Spectrum {
        receiver: usize,
        lo_hz: f64,
        hi_hz: f64,
        db: &'a [f32],
    },
}

/// Sample rate used when the device can't be asked (reading from stdin).
const DEFAULT_RATE: u32 = 10_000_000;

/// A receiver that was found, and what it can do.
#[derive(Clone)]
pub struct Radio {
    /// What it is. From [`probe`], when several receivers will be used
    /// together, all their names.
    pub name: String,
    /// The sample rates it offers.
    pub rates: Vec<u32>,
    /// The one of `rates` to run at when none has been chosen.
    pub default_rate: u32,
    usable_bandwidth: f64,
}

impl Radio {
    /// The rate to run at: `chosen` if it is offered, otherwise the
    /// default.
    pub fn rate_or_default(&self, chosen: u32) -> u32 {
        if self.rates.contains(&chosen) {
            chosen
        } else {
            self.default_rate
        }
    }

    /// Widest spread of frequencies, in Hz, one tuning can cover at `rate`.
    pub fn usable_span_hz(&self, rate: u32) -> f64 {
        rate as f64 * self.usable_bandwidth
    }

    fn of(device: &dyn Receiver) -> Result<Self, String> {
        let name = device.name();
        let rates = device.sample_rates().map_err(|e| e.to_string())?;
        if rates.is_empty() {
            return Err(format!("the {name} offers no sample rates"));
        }
        let default_rate = device.default_rate().map_err(|e| e.to_string())?;
        let fastest = rates.iter().copied().max().unwrap_or(DEFAULT_RATE);
        Ok(Radio {
            name,
            default_rate: if rates.contains(&default_rate) {
                default_rate
            } else {
                fastest
            },
            rates,
            usable_bandwidth: device.usable_bandwidth(),
        })
    }

    /// The sample rate to run at, of those on offer: the slowest when
    /// scanning one channel at a time, otherwise the one `cfg` names if it
    /// is offered, or the receiver's default.
    fn rate(&self, cfg: &Config) -> u32 {
        match (cfg.scan, cfg.rate) {
            (ScanMode::Channels, _) => self.rates.iter().copied().min().unwrap_or(DEFAULT_RATE),
            (_, Some(rate)) => self.rate_or_default(rate),
            (_, None) => self.default_rate,
        }
    }
}

/// Open every receiver `source` asks for: all that are attached, of the
/// kinds it names.
fn open_all(source: &Source) -> Result<Vec<Box<dyn Receiver>>, String> {
    let kinds = match source {
        Source::Driver(driver) => vec![driver.clone()],
        Source::Kind(id) => {
            let drivers = drivers();
            let Some(driver) = drivers.iter().find(|d| d.id() == id) else {
                let known: Vec<&str> = drivers.iter().map(|d| d.id()).collect();
                return Err(format!(
                    "there is no {id:?} receiver driver; there are: {}",
                    known.join(", ")
                ));
            };
            vec![driver.clone()]
        }
        Source::Auto => drivers(),
        Source::Usb(devices) => return open_usb(devices),
        Source::Stdin => return Err("stdin is not a receiver".into()),
    };
    let (mut devices, mut failures) = (Vec::new(), Vec::new());
    for driver in &kinds {
        match driver.open_all() {
            Ok(found) => devices.extend(found),
            Err(e) => failures.push(format!("{}: {e}", driver.name())),
        }
    }
    match (devices.is_empty(), source) {
        (false, _) => Ok(devices),
        (true, Source::Auto) => Err(format!("No receiver found. {}", failures.join("; "))),
        // One kind was asked for: its own words will do.
        (true, _) => Err(failures
            .concat()
            .split_once(": ")
            .map_or_else(String::new, |f| f.1.to_string())),
    }
}

/// Open the devices the operating system has opened for us, each with the
/// driver that handles its kind.
fn open_usb(devices: &[UsbDevice]) -> Result<Vec<Box<dyn Receiver>>, String> {
    let drivers = drivers();
    let (mut opened, mut failures) = (Vec::new(), Vec::new());
    for device in devices {
        let id = (device.vendor, device.product);
        let Some(driver) = drivers.iter().find(|driver| driver.usb_ids().contains(&id)) else {
            failures.push(format!("no driver handles USB device {:04x}:{:04x}", id.0, id.1));
            continue;
        };
        match driver.open_fd(device.fd) {
            Ok(receiver) => opened.push(receiver),
            Err(e) => failures.push(format!("{}: {e}", driver.name())),
        }
    }
    match (opened.is_empty(), failures.is_empty()) {
        (false, _) => Ok(opened),
        (true, true) => Err("No receiver found.".into()),
        (true, false) => Err(failures.join(". ")),
    }
}

/// A receiver that will be scanned with, and how.
struct Found {
    /// `None` when samples come from stdin instead.
    device: Option<Box<dyn Receiver>>,
    radio: Radio,
    rate: u32,
}

impl Found {
    fn usable_span_hz(&self) -> f64 {
        self.radio.usable_span_hz(self.rate)
    }
}

/// Find the receivers `cfg` asks for, the one that covers the most first.
fn find(cfg: &Config) -> Result<Vec<Found>, String> {
    if let Source::Stdin = cfg.source {
        let rate = cfg.rate.unwrap_or(DEFAULT_RATE);
        let radio = Radio {
            name: "stdin".into(),
            rates: vec![rate],
            default_rate: rate,
            usable_bandwidth: DEFAULT_USABLE_BANDWIDTH,
        };
        return Ok(vec![Found {
            device: None,
            radio,
            rate,
        }]);
    }
    let mut found = Vec::new();
    for device in open_all(&cfg.source)? {
        let radio = Radio::of(device.as_ref())?;
        let rate = radio.rate(cfg);
        found.push(Found {
            device: Some(device),
            radio,
            rate,
        });
    }
    if let (Some(rate), true) = (cfg.rate, cfg.scan != ScanMode::Channels)
        && !found.iter().any(|f| f.rate == rate)
    {
        let offered: Vec<String> = found[0].radio.rates.iter().map(|r| r.to_string()).collect();
        return Err(format!(
            "the {} has no {rate} samples/s mode; it offers {}",
            found[0].radio.name,
            offered.join(", ")
        ));
    }
    // Two of a kind are told apart by number.
    let names: Vec<String> = found.iter().map(|f| f.radio.name.clone()).collect();
    for (i, f) in found.iter_mut().enumerate() {
        if names.iter().filter(|name| **name == names[i]).count() > 1 {
            let nth = names[..=i].iter().filter(|name| **name == names[i]).count();
            f.radio.name = format!("{} #{nth}", names[i]);
        }
    }
    found.sort_by(|a, b| b.usable_span_hz().total_cmp(&a.usable_span_hz()));
    Ok(found)
}

/// Find the receivers `cfg` asks for and say what the one that covers the
/// most can do; its name is all of theirs. They must not be in use when
/// asking.
pub fn probe(cfg: &Config) -> Result<Radio, String> {
    let found = find(cfg)?;
    let names: Vec<&str> = found.iter().map(|f| f.radio.name.as_str()).collect();
    Ok(Radio {
        name: names.join(" + "),
        ..found[0].radio.clone()
    })
}

/// The sample rates to choose from: the ones the receiver offers.
pub fn sample_rates(cfg: &Config) -> Result<Vec<u32>, String> {
    Ok(probe(cfg)?.rates)
}

/// The sample rate `cfg` will run at.
pub fn sample_rate(cfg: &Config) -> Result<u32, String> {
    Ok(find(cfg)?[0].rate)
}

/// Widest spread of frequencies, in Hz, one tuning of an Airspy can cover
/// at `rate`. For whichever receiver is attached, see
/// [`Radio::usable_span_hz`].
pub fn usable_span_hz(rate: u32) -> f64 {
    rate as f64 * DEFAULT_USABLE_BANDWIDTH
}

/// How often a wait for samples looks at whether the scan has been told to
/// stop, and how long a radio may send nothing before it is given up on.
const STOP_CHECK: Duration = Duration::from_millis(50);
const SILENT_RADIO: Duration = Duration::from_secs(3);
/// With several receivers, how far one may fall behind the others before it
/// skips ahead, and how far behind it is left: their clocks never quite
/// agree, and opening each takes a moment.
const MOST_BEHIND_SECS: f64 = 0.2;
const CAUGHT_UP_SECS: f64 = 0.05;

/// A stream of samples being scanned.
enum Input {
    Stdin(BufReader<io::StdinLock<'static>>, Vec<u8>),
    Radio {
        device: Box<dyn Receiver>,
        blocks: mpsc::Receiver<Block>,
        /// Samples received but not yet handed on.
        queue: VecDeque<i16>,
        rate: u32,
        /// Samples still to be thrown away while the tuner settles.
        settling: usize,
        /// Whether to keep pace with other receivers.
        paced: bool,
    },
}

/// What came of asking an [`Input`] for samples.
enum Got {
    Samples,
    /// Nothing usable: the tuner is settling after a change of frequency.
    Settling,
    Ended,
}

impl Input {
    /// Start `device` receiving at `center_hz`; from stdin without one.
    fn open(
        device: Option<Box<dyn Receiver>>,
        center_hz: f64,
        rate: u32,
        paced: bool,
        cfg: &Config,
    ) -> Result<Self, String> {
        let Some(mut device) = device else {
            return Ok(Input::Stdin(
                BufReader::with_capacity(1 << 20, io::stdin().lock()),
                Vec::new(),
            ));
        };
        let settings = receiver::Settings {
            sample_rate: rate,
            gain: cfg.gain,
            ppm: cfg.ppm,
            bias_tee: cfg.bias_tee,
        };
        device.configure(&settings).map_err(|e| e.to_string())?;
        let blocks = device.start().map_err(|e| e.to_string())?;
        let mut input = Input::Radio {
            device,
            blocks,
            queue: VecDeque::new(),
            rate,
            settling: 0,
            paced,
        };
        input.tune(center_hz, START_SETTLE_SECS)?;
        Ok(input)
    }

    /// Change frequency. What was received before is dropped, and so is
    /// what arrives while the tuner settles; nothing waits for that, so
    /// other receivers carry on meanwhile.
    fn tune(&mut self, center_hz: f64, settle_secs: f64) -> Result<(), String> {
        if let Input::Radio {
            device,
            blocks,
            queue,
            rate,
            settling,
            ..
        } = self
        {
            device
                .set_frequency(center_hz.round() as u32)
                .map_err(|e| e.to_string())?;
            queue.clear();
            while blocks.try_recv().is_ok() {}
            *settling = (*rate as f64 * settle_secs) as usize;
        }
        Ok(())
    }

    /// Fill `iq`, waiting for the samples if need be.
    fn read(&mut self, iq: &mut [Complex32], stop: &AtomicBool) -> Got {
        let sample = |i: i16, q: i16| Complex32::new(i as f32 / 32768.0, q as f32 / 32768.0);
        match self {
            Input::Stdin(reader, raw) => {
                raw.resize(iq.len() * 4, 0);
                if reader.read_exact(raw).is_err() {
                    return Got::Ended;
                }
                for (s, b) in iq.iter_mut().zip(raw.as_chunks::<4>().0) {
                    *s = sample(i16::from_le_bytes([b[0], b[1]]), i16::from_le_bytes([b[2], b[3]]));
                }
            }
            Input::Radio {
                blocks,
                queue,
                rate,
                settling,
                paced,
                ..
            } => {
                if *paced {
                    // Everything that has arrived, to see how far behind this is.
                    while let Ok(block) = blocks.try_recv() {
                        queue.extend(block.iq);
                    }
                    let samples = |secs: f64| (*rate as f64 * secs) as usize * 2;
                    if queue.len() > samples(MOST_BEHIND_SECS) {
                        queue.drain(..(queue.len() - samples(CAUGHT_UP_SECS)) & !1);
                    }
                }
                // Waiting for the radio is never open-ended: asked to stop, or
                // with nothing from it for a while, this gives up, so that a
                // radio that has gone quiet (pulled out, or powered down by a
                // phone) can't leave the scan, and whoever is waiting for it
                // to stop, hanging.
                let mut waited = Duration::ZERO;
                while queue.len() < iq.len() * 2 {
                    match blocks.recv_timeout(STOP_CHECK) {
                        Ok(block) => {
                            queue.extend(block.iq);
                            waited = Duration::ZERO;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            waited += STOP_CHECK;
                            if stop.load(Relaxed) || waited >= SILENT_RADIO {
                                return Got::Ended;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => return Got::Ended,
                    }
                }
                if *settling > 0 {
                    queue.drain(..iq.len() * 2);
                    *settling = settling.saturating_sub(iq.len());
                    return Got::Settling;
                }
                for s in iq.iter_mut() {
                    *s = sample(queue.pop_front().unwrap(), queue.pop_front().unwrap());
                }
            }
        }
        Got::Samples
    }
}

fn to_pcm(audio: &[f32], volume: f32, pcm: &mut Vec<i16>) {
    pcm.clear();
    pcm.extend(
        audio
            .iter()
            .map(|v| (v * volume * 32767.0).clamp(-32767.0, 32767.0) as i16),
    );
}

/// A receiver on one channelizer output.
enum Rx {
    /// Analog FM, feeding plan entry `row`.
    Nfm {
        channel: Box<NfmChannel>,
        row: usize,
    },
    P25(Box<P25Rx>),
}

/// A P25 frequency, and the calls on it.
#[derive(Default)]
struct P25Rx {
    /// The trunked system this frequency belongs to, if it is one.
    system: i64,
    /// For a conventional channel: its plan entry, and the network access
    /// code calls must carry to count.
    fixed: Option<(usize, Option<u16>)>,
    channel: P25Channel,
    frames: Vec<P25Frame>,
    /// The same frequency taken as Phase 2, when the system uses it so.
    tdma: Tdma,
    /// The calls there can be at once: a Phase 1 call, then one in each of
    /// a Phase 2 channel's two time slots.
    calls: [Call; 3],
}

/// How long a control channel's word that a talkgroup is in a time slot is
/// good for, in channel samples, without its being repeated or the call
/// being heard.
const TDMA_GRANT_SAMPLES: usize = 2 * CHANNEL_RATE as usize;

/// A talkgroup a control channel has said is in a time slot.
struct Granted {
    talkgroup: u16,
    unit: Option<u32>,
    /// Channel samples since it was last said, or the call last heard.
    age: usize,
}

/// A frequency taken as Phase 2. It is listened to only while the control
/// channel says there are calls on it: the control channel is also the only
/// thing that says whose they are.
#[derive(Default)]
struct Tdma {
    channel: P25p2Channel,
    frames: Vec<P25p2Frame>,
    granted: [Option<Granted>; 2],
    listening: bool,
}

impl Tdma {
    fn process(&mut self, samples: &[Complex32]) {
        for granted in &mut self.granted {
            if let Some(grant) = granted {
                grant.age += samples.len();
                if grant.age > TDMA_GRANT_SAMPLES {
                    *granted = None;
                }
            }
        }
        if self.granted.iter().all(Option::is_none) {
            self.stop();
            return;
        }
        self.listening = true;
        let frames = &mut self.frames;
        self.channel.process(samples, |frame| frames.push(frame));
    }

    fn stop(&mut self) {
        if std::mem::take(&mut self.listening) {
            self.channel.resync();
        }
        self.granted = [None, None];
        self.frames.clear();
    }
}

/// One conversation on a P25 frequency.
#[derive(Default)]
struct Call {
    /// Plan entry this call is playing on.
    row: Option<usize>,
    talkgroup: Option<u16>,
    unit: Option<u32>,
    /// Decoded speech at the audio rate, waiting to be played.
    fifo: VecDeque<f32>,
    playing: bool,
    ended: bool,
    /// Last 8 kHz samples, for interpolating up to the audio rate.
    last: [f32; 3],
}

impl Call {
    /// Queue 8 kHz speech for playback at 16 kHz.
    fn queue(&mut self, pcm: &[i16]) {
        for &s in pcm {
            let x = s as f32 * P25_LEVEL;
            let [a, b, c] = self.last;
            // Half-band interpolation: the in-between sample from its four
            // neighbours, then the sample itself.
            self.fifo.push_back((9.0 * (b + c) - (a + x)) / 16.0);
            self.fifo.push_back(c);
            self.last = [b, c, x];
        }
    }
}

impl P25Rx {
    /// Drop everything in progress: the receiver is being tuned elsewhere.
    fn leave(&mut self) {
        self.channel.resync();
        self.frames.clear();
        self.tdma.stop();
        self.calls = Default::default();
    }
}

/// One tuning of a receiver and the channels received while it is tuned
/// there.
struct Band {
    lo_hz: f64,
    hi_hz: f64,
    center_hz: f64,
    /// What [`Event::Spectrum`] reports cover while tuned here.
    spectrum_hz: (f64, f64),
    channelizer: Channelizer,
    rxs: Vec<Rx>,
    /// Upper bound on the analog channels' noise floors.
    floor_cap: f32,
}

/// One receiver, and the bands it takes turns on.
struct Tuner {
    name: String,
    input: Input,
    bands: Vec<Band>,
    /// Which band it is on.
    tuned: usize,
    iq: Vec<Complex32>,
    /// Whether the last block read was samples from the tuned band, not
    /// the tuner settling.
    ready: bool,
    /// Blocks since anything was heard on the tuned band.
    idle_blocks: u32,
    /// Blocks spent on the tuned band this turn.
    turn_blocks: u32,
    /// A band a control channel has just said a wanted call is on.
    jump: Option<usize>,
    /// The band to go back to after following a call: the control
    /// channel's.
    return_to: Option<usize>,
    /// The power summed over `spectrum_blocks` blocks of the tuned band,
    /// for the next [`Event::Spectrum`].
    spectrum: Vec<f32>,
    spectrum_blocks: u32,
}

/// Receive until the input ends or [`Controls::stop`] is called.
pub fn run(plan: &Plan, cfg: &Config, controls: &Controls, mut on_event: impl FnMut(Event)) -> Result<(), String> {
    if plan.frequencies().next().is_none() {
        return Err("nothing to scan: no channels selected".into());
    }
    let found = find(cfg)?;
    if found.iter().any(|f| f.rate as f64 % (2.0 * BIN_HZ) != 0.0) {
        return Err("sample rate must be a multiple of 1000".into());
    }
    let from_stdin = found[0].device.is_none();
    let by_channel = cfg.scan == ScanMode::Channels;
    // One channel at a time is the same as hopping between bands, with
    // every frequency a band of its own.
    let spans: Vec<f64> = found
        .iter()
        .map(|f| if by_channel { 0.0 } else { f.usable_span_hz() })
        .collect();
    let mut shares = plan.share(&spans);
    if by_channel {
        for band in shares.iter_mut().flatten() {
            band.center_hz += CHANNEL_OFFSET_HZ;
        }
    }
    let tunings: usize = shares.iter().map(Vec::len).sum();
    if cfg.scan == ScanMode::OneBand && shares.iter().any(|share| share.len() > 1) {
        let (lo, hi, _) = plan.span();
        return Err(match &found[..] {
            [one] => format!(
                "these channels spread over {:.1} MHz and the {} covers {:.1} MHz at a time at this sample rate; \
                 change the scan mode to hop between the {tunings} bands",
                (hi - lo) / 1e6,
                one.radio.name,
                one.usable_span_hz() / 1e6,
            ),
            many => format!(
                "these channels spread over {:.1} MHz and need {tunings} bands, with {} receivers to cover them; \
                 change the scan mode to hop between bands",
                (hi - lo) / 1e6,
                many.len(),
            ),
        });
    }
    if tunings > 1 && from_stdin {
        return Err("scanning more than one band needs a receiver to retune; stdin carries one".into());
    }

    let rows = plan.entries.len();
    let block_len = CHANNEL_BINS / 2;
    let mut squelch_db = controls.squelch_db();
    // Where each plan entry is heard: (receiver, band). A talkgroup's is the
    // first with one of its system's frequencies.
    let mut row_place: Vec<Option<(usize, usize)>> = vec![None; rows];
    // A receiver there is nothing left over for isn't started.
    let used: Vec<(Found, Vec<plan::Band>)> = found
        .into_iter()
        .zip(shares)
        .filter(|(_, share)| !share.is_empty())
        .collect();
    let mut layouts = Vec::new();
    // Every trunked system's frequencies, and the (receiver, band) each is
    // listened to on: where a call the control channel announces will be.
    let mut trunked_at: Vec<(i64, f64, usize, usize, usize)> = Vec::new();
    for (t, (found, share)) in used.iter().enumerate() {
        let mut bands: Vec<Band> = Vec::new();
        for (b, tuning) in share.iter().enumerate() {
            let (mut offsets, mut rxs) = (Vec::new(), Vec::new());
            for &(freq_hz, listener) in &tuning.listeners {
                offsets.push(freq_hz - tuning.center_hz);
                rxs.push(match listener {
                    Listener::Row(row) => {
                        row_place[row] = Some((t, b));
                        match plan.entries[row].kind {
                            Kind::Analog {
                                tone_hz, dcs, narrow, ..
                            } => Rx::Nfm {
                                channel: Box::new(NfmChannel::new(NfmConfig {
                                    sample_rate: CHANNEL_RATE,
                                    block_len,
                                    max_deviation: if narrow { 2500.0 } else { 5000.0 },
                                    tone_hz,
                                    dcs,
                                    squelch: 10f32.powf(squelch_db / 10.0),
                                })),
                                row,
                            },
                            Kind::Digital { nac, .. } => Rx::P25(Box::new(P25Rx {
                                fixed: Some((row, nac)),
                                ..P25Rx::default()
                            })),
                            Kind::Talkgroup { .. } | Kind::OtherTalkgroups { .. } => {
                                unreachable!("not tied to a frequency")
                            }
                        }
                    }
                    Listener::Trunked { system } => {
                        for (row, e) in plan.entries.iter().enumerate() {
                            let on_system = matches!(e.kind, Kind::Talkgroup { system: s, .. } | Kind::OtherTalkgroups { system: s } if s == system);
                            if on_system && row_place[row].is_none() {
                                row_place[row] = Some((t, b));
                            }
                        }
                        trunked_at.push((system, freq_hz, t, b, rxs.len()));
                        Rx::P25(Box::new(P25Rx {
                            system,
                            ..P25Rx::default()
                        }))
                    }
                });
            }
            let channelizer = Channelizer::new(found.rate as f64, BIN_HZ, CHANNEL_BINS, IF_CUTOFF_HZ, &offsets);
            assert_eq!(block_len, channelizer.out_len());
            // Wider than the band to show its edges, but not past what the
            // receiver hands over.
            let mid = (tuning.lo_hz + tuning.hi_hz) / 2.0;
            let half = ((tuning.hi_hz - tuning.lo_hz) * (0.5 + SPECTRUM_MARGIN)).max(SPECTRUM_MIN_SPAN_HZ / 2.0);
            let edge = found.rate as f64 / 2.0 - BIN_HZ;
            let spectrum_hz = (
                (mid - half).max(tuning.center_hz - edge),
                (mid + half).min(tuning.center_hz + edge),
            );
            bands.push(Band {
                lo_hz: tuning.lo_hz,
                hi_hz: tuning.hi_hz,
                center_hz: tuning.center_hz,
                spectrum_hz,
                channelizer,
                rxs,
                floor_cap: f32::INFINITY,
            });
        }
        layouts.push(bands);
    }
    // The entry for a trunked call: its talkgroup's, or its system's catch-all.
    let talkgroup_row = |system: i64, talkgroup: Option<u16>| {
        let listed =
            |e: &Entry| matches!(e.kind, Kind::Talkgroup { system: s, id } if s == system && Some(id) == talkgroup);
        let other = |e: &Entry| matches!(e.kind, Kind::OtherTalkgroups { system: s } if s == system);
        plan.entries
            .iter()
            .position(listed)
            .or_else(|| plan.entries.iter().position(other))
    };

    for dir in cfg.record.iter().chain(&cfg.record_marked) {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut speaker = if cfg.audio {
        Some(audio::Output::open(AUDIO_RATE, cfg.audio_device.as_deref())?)
    } else {
        None
    };
    let several = used.len() > 1;
    let mut tuners = Vec::new();
    for ((found, _), bands) in used.into_iter().zip(layouts) {
        let iq = vec![Complex32::ZERO; bands[0].channelizer.hop()];
        tuners.push(Tuner {
            name: found.radio.name,
            input: Input::open(found.device, bands[0].center_hz, found.rate, several, cfg)?,
            bands,
            tuned: 0,
            iq,
            ready: false,
            idle_blocks: 0,
            turn_blocks: 0,
            jump: None,
            return_to: None,
            spectrum: vec![0.0; SPECTRUM_COLUMNS],
            spectrum_blocks: 0,
        });
    }

    let audio_len = block_len / 3;
    let block_secs = block_len as f32 / CHANNEL_RATE;
    let hold_blocks = (cfg.hold_secs / block_secs) as u32;
    let encrypted_hold_blocks = (ENCRYPTED_HOLD_SECS / block_secs) as u32;
    let dwell_blocks = (cfg.dwell_secs / block_secs) as u32;
    let max_stay_blocks = (cfg.max_stay_secs / block_secs) as u32;
    let check_blocks = (CHANNEL_CHECK_SECS / block_secs) as u32;
    let mut audio = vec![Vec::with_capacity(audio_len); rows];
    let mut open = vec![false; rows];
    let mut open_blocks = vec![0u32; rows];
    // What feeds each open entry: (receiver, channel of its tuned band, and
    // for P25 which of the channel's calls).
    let mut row_rx: Vec<Option<(usize, usize, usize)>> = vec![None; rows];
    // The radio heard on each open P25 entry, once it has said who it is.
    let mut row_unit: Vec<Option<u32>> = vec![None; rows];
    // Entries carrying encrypted traffic: blocks left before they are taken
    // to have gone quiet, and the talkgroup, if known. `encrypted_shown` is
    // what has been reported.
    let mut encrypted_left = vec![0u32; rows];
    let mut encrypted_tg: Vec<Option<u16>> = vec![None; rows];
    let mut encrypted_shown = vec![false; rows];
    let mut recorders: Vec<Option<(wav::Writer, PathBuf)>> = (0..rows).map(|_| None).collect();
    // Each channel keeps its own, so it is at the right level as soon as it
    // is heard again.
    let mut normalizers: Vec<Normalizer> = (0..rows).map(|_| Normalizer::new(AUDIO_RATE as f32)).collect();
    let mut pcm = Vec::with_capacity(audio_len);
    let silence = vec![0i16; audio_len];
    let mut floors = Vec::with_capacity(rows);
    let mut levels = vec![0.0; rows];
    let mut current: Option<usize> = None;
    let mut playing: Option<usize> = None;
    let mut replay: Option<(Vec<i16>, usize)> = None;
    let mut idle_blocks = 0u32;
    let mut blocks = 0u64;
    let mut failure = None;
    // The receiver that stopped sending, if one did.
    let mut ended = None;

    let names: Vec<String> = tuners.iter().map(|tuner| tuner.name.clone()).collect();
    on_event(Event::Receivers(&names));
    let announce = |receiver: usize, tuner: &Tuner, on_event: &mut dyn FnMut(Event)| {
        on_event(Event::Band {
            receiver,
            index: tuner.tuned,
            count: tuner.bands.len(),
            lo_hz: tuner.bands[tuner.tuned].lo_hz,
            hi_hz: tuner.bands[tuner.tuned].hi_hz,
        });
    };
    for (t, tuner) in tuners.iter().enumerate() {
        announce(t, tuner, &mut on_event);
    }

    // Calls announced by control channels in the block being worked on.
    struct Grant {
        system: i64,
        talkgroup: u16,
        freq_hz: f64,
        unit: Option<u32>,
        /// For a Phase 2 call: its time slot, and the network, system and
        /// site the control channel says it is (if it has yet).
        slot: Option<u8>,
        identity: Option<(u32, u16, u16)>,
        /// The control channel says the call is encrypted.
        encrypted: bool,
    }
    let mut grants: Vec<Grant> = Vec::new();

    'scan: while !controls.stop.load(Relaxed) {
        // The same stretch of time from every receiver.
        for (t, tuner) in tuners.iter_mut().enumerate() {
            match tuner.input.read(&mut tuner.iq, &controls.stop) {
                Got::Samples => tuner.ready = true,
                Got::Settling => {
                    tuner.ready = false;
                    continue;
                }
                Got::Ended => {
                    ended = Some(t);
                    break 'scan;
                }
            }
            let band = &mut tuner.bands[tuner.tuned];
            let floor_cap = band.floor_cap;
            let rxs = &mut band.rxs;
            band.channelizer.process(&tuner.iq, |i, samples| match &mut rxs[i] {
                Rx::Nfm { channel, row } => {
                    audio[*row].clear();
                    open[*row] = channel.process(samples, floor_cap, &mut audio[*row]) && !controls.skipped(*row);
                    row_rx[*row] = Some((t, i, 0));
                }
                Rx::P25(rx) => {
                    let frames = &mut rx.frames;
                    rx.channel.process(samples, |frame| frames.push(frame));
                    rx.tdma.process(samples);
                }
            });
            let (lo_hz, hi_hz) = band.spectrum_hz;
            band.channelizer
                .add_power(lo_hz - band.center_hz, hi_hz - band.center_hz, &mut tuner.spectrum);
            tuner.spectrum_blocks += 1;

            for (i, rx) in rxs.iter_mut().enumerate() {
                let Rx::P25(rx) = rx else { continue };
                for frame in std::mem::take(&mut rx.frames) {
                    match frame {
                        P25Frame::Voice {
                            nac,
                            talkgroup,
                            source,
                            pcm,
                        } => {
                            let row = match rx.fixed {
                                Some((row, wanted)) => wanted.is_none_or(|w| w == nac).then_some(row),
                                // The talkgroup can arrive a frame after the voice does.
                                None => talkgroup_row(rx.system, talkgroup),
                            };
                            let call = &mut rx.calls[0];
                            if call.row != row && !call.playing {
                                if let Some(old) = call.row.take() {
                                    row_rx[old] = None;
                                }
                                // The same call can be on two sites' frequencies.
                                if let Some(row) = row.filter(|&row| row_rx[row].is_none()) {
                                    row_rx[row] = Some((t, i, 0));
                                    call.row = Some(row);
                                    call.talkgroup = talkgroup;
                                }
                            }
                            if let Some(row) = call.row {
                                call.unit = source.or(call.unit);
                                row_unit[row] = call.unit;
                                call.queue(&pcm);
                            }
                        }
                        P25Frame::Encrypted { nac, talkgroup, .. } => {
                            let row = match rx.fixed {
                                Some((row, wanted)) => wanted.is_none_or(|w| w == nac).then_some(row),
                                // Without a talkgroup there is no telling whose it is.
                                None => talkgroup.and_then(|_| talkgroup_row(rx.system, talkgroup)),
                            };
                            if let Some(row) = row.filter(|&row| !controls.skipped(row)) {
                                encrypted_left[row] = encrypted_hold_blocks;
                                encrypted_tg[row] = talkgroup;
                            }
                        }
                        P25Frame::End => rx.calls[0].ended = true,
                        // A control channel saying where a call is. Only
                        // a trunked system's own is listened to.
                        P25Frame::Grant {
                            talkgroup,
                            freq_hz,
                            source,
                            slot,
                            encrypted,
                        } => {
                            if rx.fixed.is_none() {
                                grants.push(Grant {
                                    system: rx.system,
                                    talkgroup,
                                    freq_hz,
                                    unit: source,
                                    slot,
                                    identity: rx.channel.identity(),
                                    encrypted,
                                });
                            }
                        }
                    }
                }
                for frame in std::mem::take(&mut rx.tdma.frames) {
                    match frame {
                        P25p2Frame::Voice { slot, pcm } => {
                            // Whose the speech is, only the control channel says.
                            let Some(granted) = &mut rx.tdma.granted[usize::from(slot)] else {
                                continue;
                            };
                            granted.age = 0;
                            let which = 1 + usize::from(slot);
                            let call = &mut rx.calls[which];
                            // Another talkgroup's turn in the slot is another call.
                            if call.talkgroup != Some(granted.talkgroup) {
                                if let Some(old) = call.row {
                                    row_rx[old] = None;
                                    open[old] = false;
                                }
                                *call = Call {
                                    talkgroup: Some(granted.talkgroup),
                                    ..Call::default()
                                };
                            }
                            let row = talkgroup_row(rx.system, call.talkgroup);
                            if call.row.is_none()
                                && let Some(row) = row.filter(|&row| row_rx[row].is_none())
                            {
                                row_rx[row] = Some((t, i, which));
                                call.row = Some(row);
                            }
                            if let Some(row) = call.row {
                                call.unit = granted.unit.or(call.unit);
                                row_unit[row] = call.unit;
                                call.queue(&pcm);
                            }
                        }
                        P25p2Frame::Encrypted { slot } => {
                            let Some(granted) = &mut rx.tdma.granted[usize::from(slot)] else {
                                continue;
                            };
                            granted.age = 0;
                            let talkgroup = Some(granted.talkgroup);
                            if let Some(row) = talkgroup_row(rx.system, talkgroup).filter(|&row| !controls.skipped(row))
                            {
                                encrypted_left[row] = encrypted_hold_blocks;
                                encrypted_tg[row] = talkgroup;
                            }
                        }
                        P25p2Frame::End { slot } => rx.calls[1 + usize::from(slot)].ended = true,
                    }
                }
                for call in &mut rx.calls {
                    let Some(row) = call.row else {
                        call.ended = false;
                        continue;
                    };
                    call.playing |= call.fifo.len() >= P25_PREBUFFER || call.ended;
                    audio[row].clear();
                    open[row] = false;
                    if call.playing {
                        if call.fifo.is_empty() && call.ended {
                            row_rx[row] = None;
                            *call = Call::default();
                        } else {
                            audio[row].extend((0..audio_len).map(|_| call.fifo.pop_front().unwrap_or(0.0)));
                            open[row] = !controls.skipped(row);
                        }
                    }
                }
            }
        }

        // A wanted call announced on a frequency that a receiver isn't on at
        // the moment: that receiver is sent there.
        for grant in grants.drain(..) {
            let row = talkgroup_row(grant.system, Some(grant.talkgroup)).filter(|&row| !controls.skipped(row));
            // An encrypted call is only marked: there is nothing to go and
            // hear. Reminders that it is still going don't say it is
            // encrypted, but keep it marked.
            if let Some(row) = row
                && (grant.encrypted || encrypted_left[row] > 0 && encrypted_tg[row] == Some(grant.talkgroup))
            {
                encrypted_left[row] = encrypted_hold_blocks;
                encrypted_tg[row] = Some(grant.talkgroup);
                continue;
            }
            let wanted = row.is_some();
            let place = trunked_at
                .iter()
                .find(|at| at.0 == grant.system && (at.1 - grant.freq_hz).abs() < GRANT_MATCH_HZ);
            let (true, Some(&(_, _, t, band, i))) = (wanted, place) else {
                continue;
            };
            // A Phase 2 call: the frequency is listened to that way, for the
            // talkgroup in its time slot.
            if let (Some(slot), Some((wacn, system, nac)), Rx::P25(rx)) =
                (grant.slot, grant.identity, &mut tuners[t].bands[band].rxs[i])
                && let Some(granted) = rx.tdma.granted.get_mut(usize::from(slot))
            {
                rx.tdma.channel.set_identity(wacn, system, nac);
                // Reminders that a call is still going don't say who is talking.
                let unit = match granted {
                    Some(old) if old.talkgroup == grant.talkgroup => grant.unit.or(old.unit),
                    _ => grant.unit,
                };
                *granted = Some(Granted {
                    talkgroup: grant.talkgroup,
                    unit,
                    age: 0,
                });
            }
            if tuners[t].tuned != band {
                tuners[t].jump = Some(band);
            }
        }

        if blocks.is_multiple_of(LEVEL_BLOCKS) {
            if controls.squelch_db() != squelch_db {
                squelch_db = controls.squelch_db();
                for rx in tuners.iter_mut().flat_map(|t| &mut t.bands).flat_map(|b| &mut b.rxs) {
                    if let Rx::Nfm { channel, .. } = rx {
                        channel.set_squelch(10f32.powf(squelch_db / 10.0));
                    }
                }
            }
            levels.fill(0.0);
            for tuner in tuners.iter_mut().filter(|tuner| tuner.ready) {
                let band = &mut tuner.bands[tuner.tuned];
                // Most channels are idle most of the time, so the median floor
                // is a fair picture of the band's noise.
                floors.clear();
                floors.extend(band.rxs.iter().filter_map(|rx| match rx {
                    Rx::Nfm { channel, .. } => Some(channel.floor()).filter(|f| f.is_finite()),
                    Rx::P25(_) => None,
                }));
                if !floors.is_empty() {
                    floors.sort_by(f32::total_cmp);
                    band.floor_cap = floors[floors.len() / 2] * 2.0;
                }
                for rx in &band.rxs {
                    match rx {
                        Rx::Nfm { channel, row } => levels[*row] = channel.snr_db(),
                        Rx::P25(rx) => {
                            for row in rx.calls.iter().filter_map(|call| call.row) {
                                levels[row] = rx.channel.snr_db();
                            }
                        }
                    }
                }
            }
            on_event(Event::Levels(&levels));
        }
        if blocks.is_multiple_of(SPECTRUM_BLOCKS) {
            for (t, tuner) in tuners
                .iter_mut()
                .enumerate()
                .filter(|(_, tuner)| tuner.spectrum_blocks > 0)
            {
                let blocks = tuner.spectrum_blocks as f32;
                for p in &mut tuner.spectrum {
                    *p = 10.0 * (*p / blocks).max(1e-20).log10();
                }
                let (lo_hz, hi_hz) = tuner.bands[tuner.tuned].spectrum_hz;
                on_event(Event::Spectrum {
                    receiver: t,
                    lo_hz,
                    hi_hz,
                    db: &tuner.spectrum,
                });
                tuner.spectrum.fill(0.0);
                tuner.spectrum_blocks = 0;
            }
        }
        blocks += 1;

        let priority = (0..rows).find(|&c| open[c] && controls.priority(c));
        if let Some(pin) = controls.pinned() {
            current = Some(pin);
        } else if let Some(urgent) = priority.filter(|_| !current.is_some_and(|c| open[c] && controls.priority(c))) {
            current = Some(urgent);
            idle_blocks = 0;
        } else {
            match current {
                Some(c) if open[c] => idle_blocks = 0,
                Some(_) if idle_blocks < hold_blocks => idle_blocks += 1,
                _ => {
                    current = open.iter().position(|&o| o);
                    idle_blocks = 0;
                }
            }
        }
        let now_playing = current.filter(|&c| open[c]);

        let (volume, normalize) = (controls.volume(), controls.normalize());
        // Normalised audio has the volume applied already.
        let scale = if normalize { 1.0 } else { volume };
        for c in 0..rows {
            if open[c] && open_blocks[c] == 0 {
                let e = &plan.entries[c];
                let feed = row_rx[c].map(|(t, i, call)| (&tuners[t].bands[tuners[t].tuned].rxs[i], call));
                let (snr_db, talkgroup, unit) = match feed {
                    Some((Rx::P25(rx), call)) => (rx.channel.snr_db(), rx.calls[call].talkgroup, rx.calls[call].unit),
                    Some((Rx::Nfm { channel, .. }, _)) => (channel.snr_db(), None, None),
                    None => (0.0, None, None),
                };
                on_event(Event::Opened {
                    channel: c,
                    snr_db,
                    playing: now_playing == Some(c),
                    talkgroup,
                    unit,
                });
                // A marked channel's calls go to their own place if there is one.
                let marked = cfg.record_marked.as_ref().filter(|_| controls.recorded(c));
                if let Some(dir) = marked.or(cfg.record.as_ref()) {
                    let name = format!(
                        "{}_{}_{}.wav",
                        Local::now().format("%Y%m%d-%H%M%S%.3f"),
                        talkgroup
                            .map_or(e.id(), |tg| format!("TG{tg}"))
                            .replace(|ch: char| !ch.is_alphanumeric() && ch != '.', ""),
                        e.tag.replace(|ch: char| !ch.is_alphanumeric(), "_")
                    );
                    let path = dir.join(name);
                    match wav::Writer::create(&path, AUDIO_RATE) {
                        Ok(w) => recorders[c] = Some((w, path)),
                        Err(err) => eprintln!("scanner: can't record: {err}"),
                    }
                }
            }
            if open[c] {
                open_blocks[c] += 1;
                if normalize {
                    normalizers[c].process(&mut audio[c], volume);
                }
                if let Some((w, _)) = &mut recorders[c] {
                    to_pcm(&audio[c], scale, &mut pcm);
                    w.write(&pcm);
                }
            } else if open_blocks[c] > 0 {
                let recording = recorders[c].take().map(|(w, path)| {
                    w.finish();
                    path
                });
                on_event(Event::Closed {
                    channel: c,
                    secs: open_blocks[c] as f32 * block_secs,
                    unit: row_unit[c].take(),
                    recording,
                });
                open_blocks[c] = 0;
            }
        }
        for c in 0..rows {
            encrypted_left[c] = encrypted_left[c].saturating_sub(1);
            // A call in the clear on the same entry takes over from it.
            let on = encrypted_left[c] > 0 && !open[c];
            if on != encrypted_shown[c] {
                encrypted_shown[c] = on;
                on_event(Event::Encrypted {
                    channel: c,
                    on,
                    talkgroup: encrypted_tg[c],
                });
            }
        }
        if now_playing != playing {
            playing = now_playing;
            on_event(Event::Playing(playing));
        }

        if let Some(request) = controls.replay_request.lock().unwrap().take() {
            replay = request
                .and_then(|path| wav::read(&path).ok())
                .map(|samples| (samples, 0));
        }
        if let Some((samples, at)) = &mut replay {
            let end = (*at + audio_len).min(samples.len());
            pcm.clear();
            pcm.extend_from_slice(&samples[*at..end]);
            pcm.resize(audio_len, 0);
            *at = end;
            if end == samples.len() {
                replay = None;
            }
        }
        controls.replaying.store(replay.is_some(), Relaxed);

        // A recording being replayed (already in `pcm`) takes the place of
        // live audio.
        let sounding = !controls.muted() && (replay.is_some() || playing.is_some());
        if let (Some(c), None) = (playing, &replay) {
            to_pcm(&audio[c], scale, &mut pcm);
        }
        if sounding {
            on_event(Event::Audio(&pcm));
        }
        if let Some(out) = &mut speaker {
            // Written every block, silence included, to keep the output running.
            if out.write(if sounding { &pcm } else { &silence }).is_err() {
                break;
            }
        }

        // A receiver with more than one band moves on from a quiet one after
        // a while, and from a busy one between transmissions once it has
        // had its turn; a held channel keeps its band tuned.
        for (t, tuner) in tuners.iter_mut().enumerate() {
            if tuner.bands.len() < 2 || !tuner.ready {
                continue;
            }
            // Whether an entry is being heard, or would be, on this receiver.
            let here = |row: usize| row_rx[row].map(|feed| feed.0).or(row_place[row].map(|place| place.0)) == Some(t);
            let held = controls
                .pinned()
                .and_then(|row| row_place[row])
                .filter(|place| place.0 == t);
            let band = &tuner.bands[tuner.tuned];
            let in_call = |rx: &Rx| matches!(rx, Rx::P25(rx) if rx.calls.iter().any(|call| call.row.is_some()));
            let busy =
                current.is_some_and(here) || (0..rows).any(|c| open[c] && here(c)) || band.rxs.iter().any(in_call);
            tuner.idle_blocks = if busy { 0 } else { tuner.idle_blocks + 1 };
            tuner.turn_blocks += 1;
            let overstayed = tuner.turn_blocks >= max_stay_blocks && !playing.is_some_and(here);
            // One channel at a time doesn't wait out the dwell on a channel
            // with nothing on it.
            let signal = |rx: &Rx| match rx {
                Rx::Nfm { channel, .. } => channel.signal_present(),
                Rx::P25(rx) => rx.channel.signal_present(),
            };
            let empty = by_channel && !busy && tuner.turn_blocks >= check_blocks && !band.rxs.iter().any(signal);
            // Bands with only skipped channels on them aren't worth a turn.
            let wanted = |band: &Band| {
                band.rxs.iter().any(|rx| match rx {
                    Rx::Nfm { row, .. } => !controls.skipped(*row),
                    Rx::P25(rx) => rx.fixed.is_none_or(|(row, _)| !controls.skipped(row)),
                })
            };
            // The trunked systems whose control channel is on this band. If
            // every other band is only more of those systems' frequencies,
            // there is no reason to leave: the control channel says when
            // there is something on them.
            let controlled: Vec<i64> = band
                .rxs
                .iter()
                .filter_map(|rx| match rx {
                    Rx::P25(rx) if rx.fixed.is_none() && rx.channel.is_control() => Some(rx.system),
                    _ => None,
                })
                .collect();
            let only_controlled = |other: &Band| {
                other
                    .rxs
                    .iter()
                    .all(|rx| matches!(rx, Rx::P25(rx) if rx.fixed.is_none() && controlled.contains(&rx.system)))
            };
            let tuned = tuner.tuned;
            let parked = !controlled.is_empty()
                && tuner
                    .bands
                    .iter()
                    .enumerate()
                    .all(|(b, other)| b == tuned || only_controlled(other));
            // A call being played isn't dropped for one just announced.
            let jump = tuner.jump.take().filter(|_| !playing.is_some_and(here));
            let leaving = tuner.idle_blocks >= dwell_blocks || overstayed || empty;
            let next = match (held, jump) {
                (Some((_, band)), _) => band,
                (None, Some(band)) => {
                    if !controlled.is_empty() {
                        tuner.return_to = Some(tuned);
                    }
                    band
                }
                // After following a call, straight back to the control channel.
                (None, None) if leaving && tuner.return_to.is_some() => tuner.return_to.take().unwrap_or(tuned),
                (None, None) if leaving && !parked => (1..tuner.bands.len())
                    .map(|step| (tuned + step) % tuner.bands.len())
                    .find(|&band| wanted(&tuner.bands[band]))
                    .unwrap_or(tuned),
                (None, None) => tuned,
            };
            if next == tuner.tuned {
                continue;
            }
            if current.is_some_and(here) {
                current = None;
            }
            // Whatever was being received here ends now.
            for rx in &mut tuner.bands[tuner.tuned].rxs {
                match rx {
                    Rx::Nfm { channel, row } => {
                        channel.resync();
                        open[*row] = false;
                        row_rx[*row] = None;
                    }
                    Rx::P25(rx) => {
                        for row in rx.calls.iter().filter_map(|call| call.row) {
                            open[row] = false;
                            row_rx[row] = None;
                        }
                        rx.leave();
                    }
                }
            }
            tuner.tuned = next;
            tuner.idle_blocks = 0;
            tuner.turn_blocks = 0;
            // A spectrum report is all of one band.
            tuner.spectrum.fill(0.0);
            tuner.spectrum_blocks = 0;
            if let Err(e) = tuner.input.tune(tuner.bands[next].center_hz, RETUNE_SETTLE_SECS) {
                failure = Some(format!("{}: {e}", tuner.name));
                break 'scan;
            }
            announce(t, tuner, &mut on_event);
        }
    }

    // Calls cut short by stopping end here, so that nothing is left open.
    for (c, recorder) in recorders.into_iter().enumerate() {
        let recording = recorder.map(|(w, path)| {
            w.finish();
            path
        });
        if open_blocks[c] > 0 {
            on_event(Event::Closed {
                channel: c,
                secs: open_blocks[c] as f32 * block_secs,
                unit: row_unit[c].take(),
                recording,
            });
        }
    }
    drop(speaker);
    if let Some(failure) = failure {
        return Err(failure);
    }
    if let (Some(t), false, false) = (ended, from_stdin, controls.stop.load(Relaxed)) {
        return Err(format!("the {} stopped sending samples (unplugged?)", tuners[t].name));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const RATE: u32 = 1_024_000;
    const CHANNEL_HZ: f64 = 155_000_000.0;

    /// A receiver that isn't a radio at all: it plays back two seconds of
    /// an FM signal on whatever frequency it is tuned to. Anything that
    /// implements the traits can be scanned with.
    struct Playback {
        tuned_to: Arc<Mutex<Vec<u32>>>,
        settings: Option<receiver::Settings>,
        /// Send samples no faster than a radio would, as receivers scanned
        /// together must; otherwise as fast as they are taken.
        real_time: bool,
    }

    impl Receiver for Playback {
        fn name(&self) -> String {
            "playback".into()
        }

        fn sample_rates(&self) -> receiver::Result<Vec<u32>> {
            Ok(vec![RATE])
        }

        fn usable_bandwidth(&self) -> f64 {
            0.8
        }

        fn configure(&mut self, settings: &receiver::Settings) -> receiver::Result<()> {
            self.settings = Some(*settings);
            Ok(())
        }

        fn set_frequency(&mut self, hz: u32) -> receiver::Result<()> {
            self.tuned_to.lock().unwrap().push(hz);
            Ok(())
        }

        fn start(&mut self) -> receiver::Result<mpsc::Receiver<Block>> {
            assert_eq!(
                self.settings.map(|s| (s.sample_rate, s.gain, s.ppm)),
                Some((RATE, 9, -3))
            );
            let (send, blocks) = mpsc::sync_channel(8);
            let real_time = self.real_time;
            std::thread::spawn(move || {
                // A narrow FM carrier at the centre of the passband, with a
                // 1 kHz tone and a 114.8 Hz CTCSS tone, keyed for 1.4 s.
                let (mut phase, mut noise) = (0.0f32, 1u32);
                let mut hiss = move || {
                    noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (noise >> 8) as f32 / 8_388_608.0 - 1.0
                };
                for block in 0..250 {
                    let keyed = (60..200).contains(&block);
                    let mut iq = Vec::with_capacity(RATE as usize / 50);
                    for n in 0..RATE as usize / 100 {
                        let t = (block * (RATE as usize / 100) + n) as f32 / RATE as f32;
                        let deviation = 1500.0 * (TAU * 1000.0 * t).sin() + 350.0 * (TAU * 114.8 * t).sin();
                        phase = (phase + TAU * deviation / RATE as f32) % TAU;
                        let level = if keyed { 0.3 } else { 0.0 };
                        iq.push(((level * phase.cos() + 0.003 * hiss()) * 32767.0) as i16);
                        iq.push(((level * phase.sin() + 0.003 * hiss()) * 32767.0) as i16);
                    }
                    if real_time {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    if send.send(Block { iq, dropped: 0 }).is_err() {
                        return;
                    }
                }
            });
            Ok(blocks)
        }

        fn stop(&mut self) -> receiver::Result<()> {
            Ok(())
        }
    }

    /// Finds as many playback receivers as its number says are attached.
    struct PlaybackDriver(Arc<Mutex<Vec<u32>>>, usize);

    impl Driver for PlaybackDriver {
        fn id(&self) -> &'static str {
            "playback"
        }

        fn name(&self) -> &'static str {
            "Playback"
        }

        fn open(&self) -> receiver::Result<Box<dyn Receiver>> {
            Ok(Box::new(Playback {
                tuned_to: self.0.clone(),
                settings: None,
                real_time: self.1 > 1,
            }))
        }

        fn open_all(&self) -> receiver::Result<Vec<Box<dyn Receiver>>> {
            (0..self.1).map(|_| self.open()).collect()
        }
    }

    #[test]
    fn scans_with_any_driver() {
        let (plan, _) = Plan::parse("155.0, 114.8, n, Test, A test channel\n", "test", None).unwrap();
        let tuned_to = Arc::new(Mutex::new(Vec::new()));
        let cfg = Config {
            source: Source::Driver(Arc::new(PlaybackDriver(tuned_to.clone(), 1))),
            gain: 9,
            ppm: -3,
            audio: false,
            ..Config::default()
        };
        assert_eq!(probe(&cfg).unwrap().rates, [RATE]);

        let controls = Controls::new(&plan, 3.0, 6.0);
        let (mut opened, mut closed_after) = (0, 0.0);
        // Where each spectrum report was loudest, and how far above its
        // median that was.
        let mut peaks = Vec::new();
        let result = run(&plan, &cfg, &controls, |event| match event {
            Event::Opened { channel: 0, .. } => opened += 1,
            Event::Closed { secs, .. } => closed_after = secs,
            Event::Spectrum { lo_hz, hi_hz, db, .. } => {
                assert_eq!(db.len(), SPECTRUM_COLUMNS);
                assert!(lo_hz < CHANNEL_HZ && CHANNEL_HZ < hi_hz && hi_hz - lo_hz >= SPECTRUM_MIN_SPAN_HZ);
                let loudest = (0..db.len()).max_by(|&a, &b| db[a].total_cmp(&db[b])).unwrap();
                let mut sorted = db.to_vec();
                sorted.sort_by(f32::total_cmp);
                let column_hz = (hi_hz - lo_hz) / db.len() as f64;
                peaks.push((
                    lo_hz + (loudest as f64 + 0.5) * column_hz,
                    db[loudest] - sorted[db.len() / 2],
                ));
            }
            _ => {}
        });
        // The playback runs out, which the engine reports as the device going away.
        assert!(result.unwrap_err().contains("playback"));
        assert_eq!(*tuned_to.lock().unwrap(), [CHANNEL_HZ as u32]);
        assert_eq!(opened, 1);
        // Keyed for 1.4 s; the tone takes a little while to be recognised.
        assert!((1.0..1.6).contains(&closed_after), "open for {closed_after} s");
        // While keyed, the spectrum stands out on the channel.
        let keyed: Vec<_> = peaks.iter().filter(|(_, over)| *over > 30.0).collect();
        assert!(keyed.len() >= 10, "{peaks:?}");
        assert!(
            keyed.iter().all(|(hz, _)| (hz - CHANNEL_HZ).abs() < 5_000.0),
            "{keyed:?}"
        );
    }

    #[test]
    fn scans_with_several_receivers_at_once() {
        // Two channels much too far apart for one tuning.
        let text = "155.0, 114.8, n, Low, A test channel\n460.0, 114.8, n, High, Another\n";
        let (plan, _) = Plan::parse(text, "test", None).unwrap();
        let scan = |receivers: usize| {
            let tuned_to = Arc::new(Mutex::new(Vec::new()));
            let cfg = Config {
                source: Source::Driver(Arc::new(PlaybackDriver(tuned_to.clone(), receivers))),
                gain: 9,
                ppm: -3,
                audio: false,
                dwell_secs: 0.2,
                ..Config::default()
            };
            let controls = Controls::new(&plan, 3.0, 6.0);
            let (mut names, mut opened, mut longest) = (Vec::new(), [0; 2], [0.0f32; 2]);
            let result = run(&plan, &cfg, &controls, |event| match event {
                Event::Receivers(found) => names = found.to_vec(),
                Event::Opened { channel, .. } => opened[channel] += 1,
                Event::Closed { channel, secs, .. } => longest[channel] = longest[channel].max(secs),
                _ => {}
            });
            assert!(result.unwrap_err().contains("playback"));
            let mut tuned_to = tuned_to.lock().unwrap().clone();
            tuned_to.sort();
            (names, opened, longest, tuned_to)
        };

        // With a receiver each, both are heard from start to finish and
        // neither receiver ever retunes.
        let (names, opened, longest, tuned_to) = scan(2);
        assert_eq!(names, ["playback #1", "playback #2"]);
        assert_eq!(tuned_to, [155_000_000, 460_000_000]);
        assert_eq!(opened, [1, 1]);
        assert!(
            longest.iter().all(|secs| (1.0..1.6).contains(secs)),
            "open for {longest:?} s"
        );

        // A third has nothing left to do, and isn't started.
        let (names, _, _, tuned_to) = scan(3);
        assert_eq!(names, ["playback #1", "playback #2"]);
        assert_eq!(tuned_to.len(), 2);

        // One receiver has to take turns, and so retunes.
        let (names, _, _, tuned_to) = scan(1);
        assert_eq!(names, ["playback"]);
        assert!(tuned_to.len() > 2, "tuned to {tuned_to:?}");
    }

    #[test]
    fn sends_system_opened_usb_devices_to_their_drivers() {
        // What to ask the system for: every driver's devices.
        let ids = usb_ids();
        assert!(ids.contains(&(0x1d50, 0x60a1)), "the Airspy");
        assert!(ids.contains(&(0x0bda, 0x2838)), "the usual RTL-SDR");
        // A device no driver claims is refused by name; one that a driver
        // does claim gets as far as that driver (which can't use the
        // descriptor of something that isn't a radio).
        let source = |vendor, product| Config {
            source: Source::Usb(vec![UsbDevice {
                vendor,
                product,
                fd: -1,
            }]),
            ..Config::default()
        };
        assert!(probe(&source(0x1234, 0x5678)).err().unwrap().contains("1234:5678"));
        let refused = probe(&source(0x0bda, 0x2838)).err().unwrap();
        assert!(refused.starts_with("RTL-SDR: "), "{refused}");
        assert!(
            probe(&Config {
                source: Source::Usb(Vec::new()),
                ..Config::default()
            })
            .is_err()
        );
    }

    #[test]
    fn names_the_drivers_it_knows() {
        let ids: Vec<&str> = drivers().iter().map(|d| d.id()).collect();
        assert_eq!(ids, ["airspy", "hackrf", "rtlsdr"]);
        let cfg = Config {
            source: Source::Kind("teapot".into()),
            ..Config::default()
        };
        assert!(probe(&cfg).err().unwrap().contains("airspy, hackrf, rtlsdr"));
    }
}
