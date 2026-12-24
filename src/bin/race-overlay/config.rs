// Rust guideline compliant 2026-02-16

//! Loading, saving, and shape of `race-overlay.toml`.
//!
//! The file lives in `%APPDATA%\race\`, not beside the executable. The exe
//! sits in `target\release`, which is build output: a `cargo clean`, or
//! deleting `target\` to force a rebuild, took every bind, panel position and
//! scale with it. An older file found beside the exe or in the working
//! directory is migrated there once, on the next run.
//!
//! The overlay and the bind command can both start from an older copy. Update
//! re-reads before applying its one change, while the overlay applies a
//! structural diff from its baseline to a fresh disk copy. Both paths preserve
//! unrelated concurrent settings.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Context;
use race_tools::config::find_beside_exe_or_cwd;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

use crate::input::{Action, Bind};
use crate::tray::Panel;

/// File name this binary reads and writes.
const CONFIG_FILE_NAME: &str = "race-overlay.toml";

/// Folder under `%APPDATA%` these tools keep their settings in.
///
/// Shared with anything else in this repo that needs a per-user file, hence
/// the repo's name rather than this binary's.
const CONFIG_DIR_NAME: &str = "race";

/// Each writer creates a distinct sibling before atomically replacing the
/// settings file. The sequence is only an extra guard after the process id;
/// the write mutex below serializes normal writers too.
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A save is retried by the overlay's normal debounce loop. Never wait long
/// enough for a wedged second process to make the racing UI feel hung.
const CONFIG_LOCK_WAIT_MS: u32 = 250;

/// Configuration for `race-overlay`, persisted across runs.
///
/// Clone lets the overlay retain a baseline and later persist only its
/// structural changes; see [`Self::save_changes`].
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OverlayConfig {
    /// Panel or broadcast presentation, without changing saved placement.
    #[serde(default, alias = "colour_theme")]
    pub visual_theme: crate::ui::theme::VisualTheme,
    /// Settings for the Relative widget.
    #[serde(default)]
    pub relative: RelativeConfig,
    /// Settings for the Standings widget.
    #[serde(default)]
    pub standings: StandingsConfig,
    /// Settings for the Radar Bars widget.
    #[serde(default)]
    pub radar: RadarConfig,
    /// Settings for the Faster Class widget.
    #[serde(default)]
    pub faster_class: FasterClassConfig,
    /// Webcam head tracking and its status chip — see [`HeadConfig`].
    #[serde(default)]
    pub head: HeadConfig,
    /// Only draw the panels while iRacing's own window has focus, so they
    /// don't visually clutter other apps (browser, Discord, etc.) while
    /// you're alt-tabbed away. The overlay stays click-through either way.
    #[serde(default = "default_true")]
    pub only_show_when_iracing_focused: bool,
    /// Process name (case-insensitive) checked against the foreground
    /// window when `only_show_when_iracing_focused` is set.
    #[serde(default = "default_iracing_process_name")]
    pub iracing_process_name: String,
    /// Hide the panels while the car is in the garage, so they don't cover
    /// the setup screen the driver is reading and clicking.
    ///
    /// Driven by `IsInGarage`; layout and demo mode override it, since
    /// positioning a widget is something you do from the garage.
    #[serde(default = "default_true")]
    pub hide_in_garage: bool,
    /// Let OBS capture the overlay's window directly.
    ///
    /// The overlay normally carries `WS_EX_TOOLWINDOW`, which keeps it out of
    /// the taskbar and alt-tab — and, as a side effect, out of OBS's Window
    /// Capture picker, which skips tool windows. Stream mode leaves that
    /// style off so a "Race Overlay" entry appears there (capture method
    /// "Windows 10 (1903 and up)"; the `BitBlt` method cannot read this
    /// window). Off by default because the same change puts the window in
    /// the taskbar and alt-tab, which is noise for anyone not streaming.
    #[serde(default)]
    pub stream_mode: bool,
    /// Wheel and keyboard binds driving the black box; see [`BindsConfig`].
    #[serde(default)]
    pub binds: BindsConfig,
    /// The black box's own settings; see [`BlackBoxConfig`].
    #[serde(default)]
    pub blackbox: BlackBoxConfig,
    /// How manufacturer marks are chosen; see [`LogoConfig`].
    #[serde(default)]
    pub logos: LogoConfig,
    /// Team sync connection settings; see [`SyncConfig`].
    #[serde(default)]
    pub sync: SyncConfig,
    /// Drivers marked as dangerous, by iRacing customer id — see
    /// [`DangerLevel`]. Persisted so a mark made in one session warns of the
    /// same driver in every future one. Keyed by cust-id, not name or
    /// car-index, because that is the one identifier stable across sessions.
    #[serde(default, deserialize_with = "deserialize_danger", skip_serializing_if = "BTreeMap::is_empty")]
    pub danger: BTreeMap<u32, DangerLevel>,
}

/// TOML table keys are strings, including a customer id written without
/// quotes (`[danger]` then `1381357 = "caution"`). Deserializing through an
/// intermediate `toml::Value` for legacy migrations used to leave that key
/// conversion to the value deserializer, which rejects numeric map keys in
/// some TOML versions and makes the *entire* settings file fail to load.
///
/// Decode the keys as the TOML strings they are, then validate and convert
/// them explicitly. Serialization remains the ordinary `BTreeMap<u32, _>`
/// form, so existing files and human-edited numeric keys stay compatible.
fn deserialize_danger<'de, D>(deserializer: D) -> Result<BTreeMap<u32, DangerLevel>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let entries = BTreeMap::<String, DangerLevel>::deserialize(deserializer)?;
    entries
        .into_iter()
        .map(|(customer_id, level)| {
            customer_id.parse::<u32>().map(|customer_id| (customer_id, level)).map_err(|error| {
                serde::de::Error::custom(format!("danger customer id `{customer_id}` is not a u32: {error}"))
            })
        })
        .collect()
}

/// How dangerous a marked driver is, escalating — see `plans/danger-drivers.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DangerLevel {
    /// "Give them room" — a hollow amber marker.
    Caution,
    /// "Watch this one" — a filled amber `!`.
    Warning,
    /// "Expect the worst" — a filled red `!`.
    Severe,
}

impl DangerLevel {
    /// The levels in escalating order, for the right-click menu.
    pub const ALL: [Self; 3] = [Self::Caution, Self::Warning, Self::Severe];

    /// What the context menu calls it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Caution => "Caution",
            Self::Warning => "Warning",
            Self::Severe => "Severe",
        }
    }

    /// The mark after picking `picked` from a menu that currently shows
    /// `current`: picking the level already set clears it, so the same click
    /// both marks and un-marks — one control, no separate "off".
    #[must_use]
    pub fn toggled(current: Option<Self>, picked: Self) -> Option<Self> {
        if current == Some(picked) { None } else { Some(picked) }
    }
}

/// Team sync settings — see `plans/team-sync.md`.
///
/// Off by default and inert until switched on: an overlay with no team to
/// sync with should never touch the network. The subsession, the player's
/// name and their customer id all come from the sim, not from here — only
/// the relay address and the invite the host handed out are configured.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SyncConfig {
    /// Whether to connect to a team relay at all.
    #[serde(default)]
    pub enabled: bool,
    /// The relay URL: the host's `wss://…ts.net` Funnel address for the
    /// team, or `ws://127.0.0.1:<port>` on the host's own machine.
    #[serde(default)]
    pub relay_url: String,
    /// The invite code the host handed out, matched case- and separator-
    /// insensitively by the relay.
    #[serde(default)]
    pub invite: String,
    /// Let teammates set this car's pit service — fuel and tyres — from their
    /// overlay while spectating. Off by default: a remote hand on the pit box
    /// is opted into, not discovered. Armed once per session; each applied
    /// change shows a passive "set by <name>" note rather than a prompt, so a
    /// driver mid-corner is never answering dialogs. See `plans/team-sync.md`.
    #[serde(default)]
    pub allow_team_pit_control: bool,
    /// Run the relay inside this overlay — the one member who hosts ticks
    /// this instead of running `--sync-host` in a terminal. The relay binds
    /// localhost only; teammates reach it through the host's Tailscale
    /// Funnel. While hosting, this overlay connects to its own relay and
    /// `relay_url` is ignored.
    #[serde(default)]
    pub host: bool,
    /// The port the embedded relay listens on — fixed rather than ephemeral
    /// so the `tailscale funnel <port>` command keeps working across
    /// restarts.
    #[serde(default = "default_sync_host_port")]
    pub host_port: u16,
}

/// See [`SyncConfig::host_port`] — the port `--sync-host`'s own example uses.
fn default_sync_host_port() -> u16 {
    41230
}

/// Hand-written so `host_port` defaults to the real port both here and in
/// serde's missing-field path, instead of the derive's zero.
impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            relay_url: String::new(),
            invite: String::new(),
            allow_team_pit_control: false,
            host: false,
            host_port: default_sync_host_port(),
        }
    }
}

impl OverlayConfig {
    /// Whether one panel is on screen, for the tray menu's tick.
    #[must_use]
    pub fn panel_visible(&self, panel: Panel) -> bool {
        match panel {
            Panel::Relative => self.relative.visible,
            Panel::Standings => self.standings.visible,
            Panel::RadarBars => self.radar.visible,
            Panel::FasterClass => self.faster_class.visible,
            // The chip only means something while head tracking is on.
            Panel::HeadTracking => self.head.enabled && self.head.show_status,
        }
    }

    /// Puts every panel back where a fresh install has it.
    ///
    /// For a panel dragged off-screen, or left on a monitor that is no longer
    /// plugged in — the one case where a saved position is worse than none.
    /// The watching layout is cleared for the same reason it exists: a
    /// `watch_pos` dragged off-screen is the same failure as a `pos`, and
    /// "back to a fresh install" means back to one layout.
    pub fn reset_positions(&mut self) {
        self.relative.pos = default_pos();
        self.standings.pos = default_standings_pos();
        self.radar.pos = default_radar_pos();
        self.faster_class.pos = default_faster_class_pos();
        self.head.position = default_head_pos();
        for watch_pos in [
            &mut self.relative.watch_pos,
            &mut self.standings.watch_pos,
            &mut self.radar.watch_pos,
            &mut self.faster_class.watch_pos,
            &mut self.head.watch_position,
        ] {
            *watch_pos = None;
        }
    }

    /// Whether any panel has a watching-layout position saved.
    ///
    /// What the settings window uses to decide the second layout is worth
    /// mentioning at all — until a panel has been dragged while watching,
    /// there is only one layout and nothing to explain.
    #[must_use]
    pub fn has_watch_layout(&self) -> bool {
        [
            self.relative.watch_pos,
            self.standings.watch_pos,
            self.radar.watch_pos,
            self.faster_class.watch_pos,
            self.head.watch_position,
        ]
        .iter()
        .any(Option::is_some)
    }

    /// The `visible` flag of one panel, for the tray menu to flip.
    pub fn panel_visible_mut(&mut self, panel: Panel) -> &mut bool {
        match panel {
            Panel::Relative => &mut self.relative.visible,
            Panel::Standings => &mut self.standings.visible,
            Panel::RadarBars => &mut self.radar.visible,
            Panel::FasterClass => &mut self.faster_class.visible,
            Panel::HeadTracking => &mut self.head.show_status,
        }
    }
}

/// Settings the black box owns rather than reads from the sim.
///
/// `PartialEq` so the app can tell whether a press changed anything worth
/// writing to disk — these are the only settings changed from the wheel
/// rather than by dragging a panel.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct BlackBoxConfig {
    /// Keep the fuel load set to whatever finishes the race, plus
    /// [`BlackBoxConfig::fuel_margin_laps`].
    ///
    /// Ours, not iRacing's: the sim's own Auto Fuel is a black box UI feature
    /// with no SDK equivalent, so this computes the same figure from measured
    /// consumption and arms it through the ordinary fuel command. Off by
    /// default — it takes the fuel decision out of the driver's hands, which
    /// should be opted into rather than discovered mid-stint.
    #[serde(default)]
    pub auto_fuel: bool,
    /// Extra laps of fuel Auto Fuel adds beyond the finish.
    #[serde(default = "default_fuel_margin_laps")]
    pub fuel_margin_laps: f32,
    /// What the three bars on each wheel of the Tires page show.
    #[serde(default)]
    pub tyre_bars: TyreBars,
    /// Page order used by both the rail and wheel navigation. Missing or
    /// duplicate entries are normalised before use.
    #[serde(default = "default_blackbox_page_order")]
    pub page_order: Vec<crate::ui::blackbox::Page>,
    /// Pages the driver has hidden. Session availability still applies;
    /// Relative is restored if no configured page can be shown.
    #[serde(default)]
    pub hidden_pages: Vec<crate::ui::blackbox::Page>,
}

impl Default for BlackBoxConfig {
    fn default() -> Self {
        Self {
            auto_fuel: false,
            fuel_margin_laps: default_fuel_margin_laps(),
            tyre_bars: TyreBars::default(),
            page_order: default_blackbox_page_order(),
            hidden_pages: Vec::new(),
        }
    }
}

fn default_blackbox_page_order() -> Vec<crate::ui::blackbox::Page> {
    crate::ui::blackbox::Page::ALL.to_vec()
}

/// What the three bars across each wheel on the Tires page read.
///
/// The sim publishes both, per tread position, latched at the last stop.
/// Which one a driver wants beside the pressure control is a matter of what
/// they are managing that stint, so it is a setting rather than a choice
/// made for them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TyreBars {
    /// Carcass temperature, judged against the tyre's own mean: which edge
    /// is doing the work.
    #[default]
    Temps,
    /// Tread remaining: how much of each position is left.
    Wear,
}

/// One lap in hand, matching the mockup and covering the usual reasons a
/// race takes longer than projected: a safety car, a slow final lap, a
/// splash of fuel burnt behind traffic.
fn default_fuel_margin_laps() -> f32 {
    1.0
}

/// What each black box action is bound to.
///
/// Every entry is optional: an unbound action simply can't be triggered,
/// which is better than refusing to start. Written by
/// `race-overlay.exe --bind <action>` rather than by hand — button numbers
/// are not something anyone should have to look up.
///
/// The keyboard defaults mirror iRacing's own: `F3` through `F8` select the
/// black box pages there, so the same keys reaching the same pages here means
/// one less thing to relearn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct BindsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page: Option<Bind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_page: Option<Bind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Bind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<Bind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub increment: Option<Bind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decrement: Option<Bind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle: Option<Bind>,
    /// Recentres head tracking — see [`HeadConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recentre_head: Option<Bind>,
}

impl BindsConfig {
    /// Every bound action, in the form the input poller wants.
    #[must_use]
    pub fn pairs(&self) -> Vec<(Action, Bind)> {
        Action::ALL.into_iter().filter_map(|action| self.get(action).cloned().map(|bind| (action, bind))).collect()
    }

    /// This action's bind, if it has one.
    #[must_use]
    pub fn get(&self, action: Action) -> Option<&Bind> {
        match action {
            Action::NextPage => self.next_page.as_ref(),
            Action::PrevPage => self.prev_page.as_ref(),
            Action::Next => self.next.as_ref(),
            Action::Prev => self.prev.as_ref(),
            Action::Increment => self.increment.as_ref(),
            Action::Decrement => self.decrement.as_ref(),
            Action::Toggle => self.toggle.as_ref(),
            Action::RecentreHead => self.recentre_head.as_ref(),
        }
    }

    /// Removes one action's bind, leaving it unbound.
    pub fn clear(&mut self, action: Action) {
        let slot = match action {
            Action::NextPage => &mut self.next_page,
            Action::PrevPage => &mut self.prev_page,
            Action::Next => &mut self.next,
            Action::Prev => &mut self.prev,
            Action::Increment => &mut self.increment,
            Action::Decrement => &mut self.decrement,
            Action::Toggle => &mut self.toggle,
            Action::RecentreHead => &mut self.recentre_head,
        };
        *slot = None;
    }

    /// Replaces one action's bind, for `--bind` to save.
    pub fn set(&mut self, action: Action, bind: Bind) {
        let slot = match action {
            Action::NextPage => &mut self.next_page,
            Action::PrevPage => &mut self.prev_page,
            Action::Next => &mut self.next,
            Action::Prev => &mut self.prev,
            Action::Increment => &mut self.increment,
            Action::Decrement => &mut self.decrement,
            Action::Toggle => &mut self.toggle,
            Action::RecentreHead => &mut self.recentre_head,
        };
        *slot = Some(bind);
    }
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            visual_theme: crate::ui::theme::VisualTheme::default(),
            relative: RelativeConfig::default(),
            standings: StandingsConfig::default(),
            radar: RadarConfig::default(),
            faster_class: FasterClassConfig::default(),
            head: HeadConfig::default(),
            only_show_when_iracing_focused: default_true(),
            iracing_process_name: default_iracing_process_name(),
            hide_in_garage: default_true(),
            stream_mode: false,
            binds: BindsConfig::default(),
            blackbox: BlackBoxConfig::default(),
            logos: LogoConfig::default(),
            sync: SyncConfig::default(),
            danger: BTreeMap::new(),
        }
    }
}

/// Which of the manufacturer mark variants the widgets draw.
///
/// `assets/logos/` holds every brand in four shapes and two inks (see its
/// README and `plans/logo-styles.md`). `style` picks a shape for every
/// brand at once — or `Curated`, the hand-picked mix in the manifest —
/// and `colour` asks for the brand-colour file wherever the manifest says
/// it reads on the overlay's dark ground. A per-brand entry in `overrides`
/// wins over both. Keys are the file names in `assets/logos/` (`bmw`,
/// `alfa-romeo`, `mb`), values a [`LogoVariant`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct LogoConfig {
    /// The shape every brand gets, or the curated mix.
    #[serde(default)]
    pub style: LogoStyle,
    /// Prefer the brand-colour file where it is legible.
    #[serde(default)]
    pub colour: bool,
    /// Per-brand picks that win over `style` and `colour`.
    ///
    /// An entry whose value isn't a known variant is dropped on load with a
    /// note rather than failing the whole file.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", deserialize_with = "deserialize_overrides")]
    pub overrides: BTreeMap<String, LogoVariant>,
}

/// The global choice on the Logos page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogoStyle {
    /// The manifest's hand-picked variant per brand — what ships.
    #[default]
    Curated,
    Icon,
    Badge,
    Horizontal,
    Wordmark,
}

impl LogoStyle {
    /// Every style, in the order the page lists them.
    pub const ALL: [Self; 5] = [Self::Curated, Self::Icon, Self::Badge, Self::Horizontal, Self::Wordmark];

    /// The shape this style forces, or `None` for the curated mix.
    #[must_use]
    pub fn shape(self) -> Option<LogoShape> {
        match self {
            Self::Curated => None,
            Self::Icon => Some(LogoShape::Icon),
            Self::Badge => Some(LogoShape::Badge),
            Self::Horizontal => Some(LogoShape::Horizontal),
            Self::Wordmark => Some(LogoShape::Wordmark),
        }
    }

    /// What the page calls it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Curated => "Curated",
            Self::Icon => "Icon",
            Self::Badge => "Badge",
            Self::Horizontal => "Horizontal",
            Self::Wordmark => "Wordmark",
        }
    }
}

/// The four shapes upstream draws every brand in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogoShape {
    /// The emblem alone.
    Icon,
    /// Emblem over the wordmark (upstream's "Logo").
    Badge,
    /// Emblem beside the wordmark (upstream's "Logo Horizontal").
    Horizontal,
    /// The name alone.
    Wordmark,
}

impl LogoShape {
    /// Every shape, in the order the page lists them.
    pub const ALL: [Self; 4] = [Self::Icon, Self::Badge, Self::Horizontal, Self::Wordmark];

    /// The folder under `assets/logos/` holding the white files of this shape.
    #[must_use]
    pub fn folder(self) -> &'static str {
        match self {
            Self::Icon => "icon",
            Self::Badge => "badge",
            Self::Horizontal => "horizontal",
            Self::Wordmark => "wordmark",
        }
    }

    /// What the page calls it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Icon => "Icon",
            Self::Badge => "Badge",
            Self::Horizontal => "Horizontal",
            Self::Wordmark => "Wordmark",
        }
    }

    /// Whether marks of this shape are wider than they are tall.
    #[must_use]
    pub fn is_wide(self) -> bool {
        matches!(self, Self::Horizontal | Self::Wordmark)
    }
}

/// A shape in one ink: the folder a mark file lives in.
///
/// Written as the folder name — `icon`, `icon-colour`, `badge`, … — in
/// both the manifest and the settings file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LogoVariant {
    pub shape: LogoShape,
    /// Brand colours rather than white.
    pub colour: bool,
}

/// Suffix on a folder name for the brand-colour files.
const COLOUR_SUFFIX: &str = "-colour";

impl LogoVariant {
    /// The white file of `shape`.
    #[must_use]
    pub const fn mono(shape: LogoShape) -> Self {
        Self { shape, colour: false }
    }

    /// The folder under `assets/logos/` this variant's files live in.
    #[must_use]
    pub fn folder(self) -> String {
        if self.colour { format!("{}{COLOUR_SUFFIX}", self.shape.folder()) } else { self.shape.folder().to_owned() }
    }

    /// This variant's white twin (itself, if already white).
    #[must_use]
    pub const fn as_mono(self) -> Self {
        Self { shape: self.shape, colour: false }
    }

    /// What the page calls it.
    #[must_use]
    pub fn label(self) -> String {
        if self.colour { format!("{} (colour)", self.shape.label()) } else { format!("{} (white)", self.shape.label()) }
    }

    /// Parses a folder name; `None` if it names no variant.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (shape, colour) = match text.strip_suffix(COLOUR_SUFFIX) {
            Some(shape) => (shape, true),
            None => (text, false),
        };
        let shape = LogoShape::ALL.into_iter().find(|candidate| candidate.folder() == shape)?;
        Some(Self { shape, colour })
    }
}

impl std::fmt::Display for LogoVariant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.folder())
    }
}

impl Serialize for LogoVariant {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.folder())
    }
}

impl<'de> Deserialize<'de> for LogoVariant {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| serde::de::Error::custom(format!("unknown logo variant `{text}`")))
    }
}

/// Reads `[logos.overrides]`, dropping entries that name no variant.
///
/// A typo in one brand's line is a note on the console, not every setting
/// in the file lost.
fn deserialize_overrides<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, LogoVariant>, D::Error> {
    let raw: BTreeMap<String, String> = BTreeMap::deserialize(deserializer)?;
    let mut overrides = BTreeMap::new();
    for (brand, text) in raw {
        match LogoVariant::parse(&text) {
            Some(variant) => {
                overrides.insert(brand, variant);
            }
            None => println!("note: ignoring logo override `{brand} = \"{text}\"`: not a variant"),
        }
    }
    Ok(overrides)
}

/// iRacing's current 64-bit DX11 sim executable. Configurable in case a
/// different build/name is ever used.
fn default_iracing_process_name() -> String {
    "iracingsim64dx11.exe".to_owned()
}

/// Settings for the Relative widget.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a user-facing column switch in the file; a state machine would misdescribe them"
)]
pub struct RelativeConfig {
    /// Top-left window position, in screen pixels.
    #[serde(default = "default_pos")]
    pub pos: [f32; 2],
    /// Top-left position while watching rather than driving, in screen pixels.
    ///
    /// The second layout `plans/seat-layouts.md` describes: spectating and a
    /// team-mate's stint read the screen differently from driving it, so the
    /// panels keep a place for each. `None` until this panel is first dragged
    /// while watching — [`Self::pos`] stands in until then, so the feature is
    /// invisible until used and older files load unchanged. Only positions
    /// fork; scale, visibility and every other setting are shared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_pos: Option<[f32; 2]>,
    /// Whether to draw the Relative — and with it the whole black box, of
    /// which the Relative is page one. The wheel binds keep working while it
    /// is hidden; they just have nothing to show.
    #[serde(default = "default_true")]
    pub visible: bool,
    /// How many cars ahead of the player to show.
    #[serde(default = "default_count")]
    pub ahead_count: u8,
    /// How many cars behind the player to show.
    #[serde(default = "default_count")]
    pub behind_count: u8,
    /// Size multiplier for this panel — see [`default_scale`].
    #[serde(default = "default_scale")]
    pub scale: f32,
    /// The card's width at scale 1, in pixels — see `ui::relative`.
    ///
    /// The gap and badge columns keep their measured widths whatever this is
    /// set to; what grows and shrinks is the run the driver's name sits in,
    /// which is where the design's 690 spends most of its room. Clamped to
    /// `ui::relative::WIDTH_RANGE` at use.
    #[serde(default = "default_relative_width")]
    pub width: f32,
    /// How far the field can be scrolled from the player's own row before it
    /// stops, in rows. Generous enough to reach a class leader from mid-pack,
    /// bounded so a stuck rotary can't send the panel into empty space.
    #[serde(default = "default_scroll_limit")]
    pub scroll_limit: u8,
    /// Show the car number between the class bar and the driver's name.
    #[serde(default = "default_true")]
    pub show_car_number: bool,
    /// Show the manufacturer's mark after the driver's name.
    #[serde(default = "default_true")]
    pub show_brand: bool,
    /// Show each car's best recent lap after the name and mark.
    #[serde(default = "default_true")]
    pub show_recent_lap: bool,
    /// Show the iRating badge (with its license-color border) before the gap.
    #[serde(default = "default_true")]
    pub show_irating: bool,
    /// Show profile flags in this panel only.
    #[serde(default = "default_true")]
    pub show_flags: bool,
    /// Show off-track counts in this panel's gutter only.
    #[serde(default = "default_true")]
    pub show_off_tracks: bool,
    /// Which recent lap statistic the lap-time column shows.
    #[serde(default)]
    pub lap_metric: RelativeLapMetric,
    /// Column order, with omitted entries appended and duplicates ignored.
    #[serde(default = "default_relative_columns")]
    pub column_order: Vec<RelativeColumn>,
}

impl Default for RelativeConfig {
    fn default() -> Self {
        Self {
            pos: default_pos(),
            watch_pos: None,
            visible: true,
            ahead_count: default_count(),
            behind_count: default_count(),
            scale: default_scale(),
            width: default_relative_width(),
            scroll_limit: default_scroll_limit(),
            show_car_number: true,
            show_brand: true,
            show_recent_lap: true,
            show_irating: true,
            show_flags: true,
            show_off_tracks: true,
            lap_metric: RelativeLapMetric::default(),
            column_order: default_relative_columns(),
        }
    }
}

/// The lap-time statistic shown alongside a driver's name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelativeLapMetric {
    #[default]
    AverageLast3,
    BestLast3,
    LastLap,
}

impl RelativeLapMetric {
    pub const ALL: [Self; 3] = [Self::AverageLast3, Self::BestLast3, Self::LastLap];

    pub fn label(self) -> &'static str {
        match self {
            Self::AverageLast3 => "Average of last 3",
            Self::BestLast3 => "Best of last 3",
            Self::LastLap => "Last completed lap",
        }
    }

    /// Samples are newest first. Missing, non-finite and non-positive lap
    /// times never participate; early in a session the available laps count.
    pub fn value(self, laps: [Option<f32>; 3]) -> Option<f32> {
        let mut valid = laps.into_iter().flatten().filter(|secs| secs.is_finite() && *secs > 0.0);
        match self {
            Self::LastLap => valid.next(),
            Self::BestLast3 => valid.min_by(f32::total_cmp),
            Self::AverageLast3 => {
                let (sum, count) = valid.fold((0.0_f32, 0_u8), |(sum, count), secs| (sum + secs, count + 1));
                (count > 0).then(|| sum / f32::from(count))
            }
        }
    }
}

/// Columns that can be arranged in the Relative. Visibility remains a
/// separate choice, so hiding a column does not forget its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelativeColumn {
    Position,
    CarNumber,
    Driver,
    Manufacturer,
    LapTime,
    Rating,
    Gap,
}

impl RelativeColumn {
    pub const ALL: [Self; 7] =
        [Self::Position, Self::CarNumber, Self::Driver, Self::Manufacturer, Self::LapTime, Self::Rating, Self::Gap];

    pub fn label(self) -> &'static str {
        match self {
            Self::Position => "Position & class",
            Self::CarNumber => "Car number",
            Self::Driver => "Driver name & flag",
            Self::Manufacturer => "Manufacturer",
            Self::LapTime => "Lap time",
            Self::Rating => "iRating",
            Self::Gap => "Gap",
        }
    }
}

fn default_relative_columns() -> Vec<RelativeColumn> {
    RelativeColumn::ALL.to_vec()
}

impl RelativeConfig {
    pub fn ordered_columns(&self) -> Vec<RelativeColumn> {
        let mut order = Vec::with_capacity(RelativeColumn::ALL.len());
        for column in self.column_order.iter().copied().chain(RelativeColumn::ALL) {
            if !order.contains(&column) {
                order.push(column);
            }
        }
        order
    }

    pub fn column_visible(&self, column: RelativeColumn) -> bool {
        match column {
            RelativeColumn::CarNumber => self.show_car_number,
            RelativeColumn::Manufacturer => self.show_brand,
            RelativeColumn::LapTime => self.show_recent_lap,
            RelativeColumn::Rating => self.show_irating,
            RelativeColumn::Position | RelativeColumn::Driver | RelativeColumn::Gap => true,
        }
    }
}

/// The width the Relative's design mockup measures — see `ui::relative`.
fn default_relative_width() -> f32 {
    crate::ui::relative::DESIGN_WIDTH
}

/// Far enough to walk from mid-pack to the front of a full grid.
fn default_scroll_limit() -> u8 {
    60
}

/// Every widget is laid out at the exact pixel dimensions of its design
/// mockup, so `1.0` reproduces the intended design. This scales all of a
/// panel's sizes — text, padding, badges, icons — by the same factor, for
/// displays or seating positions where the intended size doesn't suit.
///
/// Applied by multiplying each dimension at layout time (see
/// `ui::Metrics`), not by transforming the rendered panel, so text stays
/// crisply rasterized at whatever size it ends up.
fn default_scale() -> f32 {
    1.0
}

fn default_pos() -> [f32; 2] {
    [60.0, 60.0]
}

/// Four ahead and four behind, matching the compact relative style this
/// widget mirrors.
fn default_count() -> u8 {
    4
}

fn default_true() -> bool {
    true
}

/// Reorderable timing columns. Driver identity stays in its own band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StandingsColumn {
    Gap,
    Fastest,
    Last,
}
impl StandingsColumn {
    pub const ALL: [Self; 3] = [Self::Gap, Self::Fastest, Self::Last];
    pub fn label(self) -> &'static str {
        match self {
            Self::Gap => "Gap",
            Self::Fastest => "Fastest",
            Self::Last => "Last",
        }
    }
}

/// What the Standings timing column compares each car against.
///
/// The class leader is the conventional broadcast view. The interval view
/// compares a car with the classified car immediately ahead in its class,
/// which stays useful after both cars are a lap down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StandingsGapMode {
    #[default]
    Leader,
    NextClassified,
    /// Alternates the visible comparison on a fixed timer.
    Auto,
}

impl StandingsGapMode {
    pub const ALL: [Self; 3] = [Self::Leader, Self::NextClassified, Self::Auto];

    pub fn label(self) -> &'static str {
        match self {
            Self::Leader => "Class leader",
            Self::NextClassified => "Next classified car",
            Self::Auto => "Alternate GAP / INT",
        }
    }

    pub fn header_label(self) -> &'static str {
        match self {
            Self::Leader => "GAP",
            Self::NextClassified => "INT",
            Self::Auto => "AUTO",
        }
    }

    #[must_use]
    pub fn toggled(self) -> Self {
        match self {
            Self::Leader => Self::NextClassified,
            Self::NextClassified => Self::Auto,
            Self::Auto => Self::Leader,
        }
    }
}

/// Bounds for the alternating GAP/INT interval. The renderer applies this
/// too, so a hand-edited TOML file cannot create a zero-length cycle.
pub const STANDINGS_GAP_AUTO_SECONDS_RANGE: std::ops::RangeInclusive<u32> = 1..=120;

fn default_standings_gap_auto_seconds() -> u32 {
    5
}

fn default_standings_columns() -> Vec<StandingsColumn> {
    StandingsColumn::ALL.to_vec()
}

/// Settings for the Standings widget.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a user-facing column switch in the file; a state machine would misdescribe them"
)]
pub struct StandingsConfig {
    /// Top-left window position, in screen pixels.
    #[serde(default = "default_standings_pos")]
    pub pos: [f32; 2],
    /// Position while watching — see [`RelativeConfig::watch_pos`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_pos: Option<[f32; 2]>,
    #[serde(default = "default_true")]
    pub visible: bool,
    /// Assumed pit-lane time loss, in seconds, used to estimate a post-pit
    /// position. Varies a lot by track and car class — tune to match yours.
    #[serde(default = "default_pit_loss_secs")]
    pub pit_loss_secs: f32,
    /// Size multiplier for this panel — see [`default_scale`].
    #[serde(default = "default_scale")]
    pub scale: f32,
    /// Whether to show the endurance columns — current stint, completed
    /// pit stops, and projected net position. The strategy line across the
    /// card's foot — laps left, stops to go, net position — shows in every
    /// race whatever this is set to.
    #[serde(default)]
    pub endurance_mode: EnduranceMode,
    /// Stationary time, in seconds, at or above which a stop is assumed to
    /// have included tyres — see [`default_tyre_change_secs`].
    #[serde(default = "default_tyre_change_secs")]
    pub tyre_change_secs: f32,
    /// Whether classes other than the player's get a section — just their
    /// leader each. Off by default: the other classes are context, not the
    /// race the player is running, and every section is rows of height the
    /// panel spends over the track. The player's own class is always shown.
    #[serde(default)]
    pub show_other_classes: bool,
    /// While spectating, show every classified driver in the selected class
    /// sections. The table keeps a compact height and scrolls below its
    /// heading, so a large field does not cover the circuit.
    #[serde(default)]
    pub spectator_full: bool,
    /// Number of standings rows visible before the spectator table scrolls.
    /// The rendering code clamps hand-edited values to 8 through 30.
    #[serde(default = "default_standings_full_rows")]
    pub full_rows: usize,
    /// Print each car's current stint length, in laps, beside its stint bar.
    #[serde(default = "default_true")]
    pub show_stint_laps: bool,
    /// Show each car's tyre compound at the end of the timing band: the
    /// compound's letter in a circle, ringed blue for a wet. On by default
    /// but self-hiding: the column only appears when the sim publishes a
    /// compound for at least one car in the session.
    #[serde(default = "default_true")]
    pub show_tyres: bool,
    /// Show how many places each car has gained or lost since the race
    /// began, in a slot after the position plate. Races only — the column
    /// stays out of practice and qualifying either way.
    #[serde(default = "default_true")]
    pub show_position_change: bool,
    /// The driver band's width at scale 1, in pixels — see `ui::standings`.
    ///
    /// The timing and strategy bands keep their measured widths; this is the
    /// band the names sit in, which is where the panel's spare room lives.
    /// Clamped to `ui::standings::NAME_WIDTH_RANGE` at use.
    #[serde(default = "default_standings_name_width")]
    pub name_width: f32,
    #[serde(default = "default_true")]
    pub show_flags: bool,
    #[serde(default = "default_true")]
    pub show_off_tracks: bool,
    /// Whether the timing column is the class-leader deficit or the interval
    /// to the classified car immediately ahead. The heading can also switch
    /// this while the overlay is interactive.
    #[serde(default)]
    pub gap_mode: StandingsGapMode,
    /// Seconds an automatic timing-gap mode keeps GAP or INT before swapping.
    #[serde(default = "default_standings_gap_auto_seconds")]
    pub gap_auto_seconds: u32,
    #[serde(default = "default_standings_columns")]
    pub column_order: Vec<StandingsColumn>,
}

impl Default for StandingsConfig {
    fn default() -> Self {
        Self {
            pos: default_standings_pos(),
            watch_pos: None,
            visible: true,
            pit_loss_secs: default_pit_loss_secs(),
            scale: default_scale(),
            endurance_mode: EnduranceMode::default(),
            tyre_change_secs: default_tyre_change_secs(),
            show_other_classes: false,
            spectator_full: false,
            full_rows: default_standings_full_rows(),
            show_stint_laps: true,
            show_tyres: true,
            show_position_change: true,
            name_width: default_standings_name_width(),
            show_flags: true,
            show_off_tracks: true,
            gap_mode: StandingsGapMode::default(),
            gap_auto_seconds: default_standings_gap_auto_seconds(),
            column_order: default_standings_columns(),
        }
    }
}

impl StandingsConfig {
    /// The safe alternating period used by the renderer for persisted values.
    #[must_use]
    pub fn gap_auto_period_seconds(&self) -> u32 {
        self.gap_auto_seconds.clamp(*STANDINGS_GAP_AUTO_SECONDS_RANGE.start(), *STANDINGS_GAP_AUTO_SECONDS_RANGE.end())
    }
}

fn default_standings_full_rows() -> usize {
    16
}

/// The width the Standings' design mockup gives its driver band — see
/// `ui::standings`.
fn default_standings_name_width() -> f32 {
    crate::ui::standings::DESIGN_NAME_WIDTH
}

/// iRacing exposes no pit-service detail for cars other than the player's,
/// so whether a rival took tyres has to be inferred from how long they sat
/// still. A fuel-only splash is typically under ten seconds; adding four
/// tyres pushes a stop past twenty. Twenty seconds separates the two cleanly
/// for most GT and prototype classes — lower it for classes with quicker
/// tyre changes.
fn default_tyre_change_secs() -> f32 {
    20.0
}

/// When the Standings widget shows its endurance columns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EnduranceMode {
    /// Show them once the session is seen to need more than one stop, and
    /// keep them for the rest of it.
    ///
    /// The default, because the columns are dead width in a sprint race and
    /// essential in anything longer — and which of those you're in is
    /// something the telemetry already knows.
    #[default]
    Auto,
    On,
    Off,
}

/// Settings for the Radar Bars widget.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RadarConfig {
    /// Top-left window position, in screen pixels.
    #[serde(default = "default_radar_pos")]
    pub pos: [f32; 2],
    /// Position while watching — see [`RelativeConfig::watch_pos`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_pos: Option<[f32; 2]>,
    #[serde(default = "default_true")]
    pub visible: bool,
    /// How far apart (in milliseconds of relative time) a car can be and
    /// still register on a bar. This is the span from the middle of a bar to
    /// either end.
    #[serde(default = "default_radar_range_ms")]
    pub range_ms: f32,
    /// How long a car is, in metres — see [`default_car_length_m`].
    #[serde(default = "default_car_length_m")]
    pub car_length_m: f32,
    /// How many car lengths of track each half of a bar covers — see
    /// [`default_range_cars`].
    #[serde(default = "default_range_cars")]
    pub range_cars: f32,
    /// Whether to print each marker's clear gap in metres beside it.
    ///
    /// Off by default: the whole point of drawing your own car on the bar is
    /// that the answer is a shape rather than a number, and a number invites
    /// the eye to stop and read it at exactly the wrong moment.
    #[serde(default)]
    pub show_numbers: bool,
    /// One capsule's width and height, in design pixels (multiplied by
    /// `scale` like every other dimension) — see [`default_radar_bar_size`].
    #[serde(default = "default_radar_bar_size")]
    pub bar_size: [f32; 2],
    /// The clear channel between the two capsules, in design pixels — see
    /// [`default_radar_bar_gap`].
    #[serde(default = "default_radar_bar_gap")]
    pub bar_gap: f32,
    /// Size multiplier for this panel — see [`default_scale`].
    #[serde(default = "default_scale")]
    pub scale: f32,
}

impl Default for RadarConfig {
    fn default() -> Self {
        Self {
            pos: default_radar_pos(),
            watch_pos: None,
            visible: true,
            range_ms: default_radar_range_ms(),
            car_length_m: default_car_length_m(),
            range_cars: default_range_cars(),
            show_numbers: false,
            bar_size: default_radar_bar_size(),
            bar_gap: default_radar_bar_gap(),
            scale: default_scale(),
        }
    }
}

/// One radar capsule's [width, height] in design pixels, measured off the
/// mockup. Height is also the drawing's scale: `range_cars` car lengths
/// have to fit in each half of it, so a shorter bar draws everything
/// proportionally smaller.
fn default_radar_bar_size() -> [f32; 2] {
    [100.0, 705.0]
}

/// The mockup's channel between the capsules — wide enough to read as
/// "either side of the car" rather than as a single split gauge, and to
/// leave the driver's actual car visible between them.
fn default_radar_bar_gap() -> f32 {
    465.0
}

/// Settings for the Faster Class widget — see `plans/faster-class.md`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FasterClassConfig {
    /// Top-left window position, in screen pixels.
    #[serde(default = "default_faster_class_pos")]
    pub pos: [f32; 2],
    /// Position while watching — see [`RelativeConfig::watch_pos`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_pos: Option<[f32; 2]>,
    /// The widget hides itself outside the moments it is for, and never
    /// appears at all in a single-class session, so there is nothing to opt
    /// out of in the usual case: this defaults on.
    #[serde(default = "default_true")]
    pub visible: bool,
    /// Size multiplier for this panel — see [`default_scale`].
    #[serde(default = "default_scale")]
    pub scale: f32,
    /// How many seconds behind a quicker-class car is when the card appears —
    /// see `telemetry::faster_class::DEFAULT_WARN_SECS`.
    #[serde(default = "default_warn_secs")]
    pub warn_secs: f32,
    /// How many seconds behind it is when the card turns red. Clamped to
    /// `warn_secs` at use: the alert escalates the warning, so it cannot come
    /// first — see `telemetry::faster_class::DEFAULT_ALERT_SECS`.
    #[serde(default = "default_alert_secs")]
    pub alert_secs: f32,
    /// Whether the red state flashes. Between full and dimmed rather than on
    /// and off, so it can be turned off by a driver it distracts without the
    /// alternative ever being a blank card.
    #[serde(default = "default_true")]
    pub flash: bool,
}

impl Default for FasterClassConfig {
    fn default() -> Self {
        Self {
            pos: default_faster_class_pos(),
            watch_pos: None,
            visible: true,
            scale: default_scale(),
            warn_secs: default_warn_secs(),
            alert_secs: default_alert_secs(),
            flash: true,
        }
    }
}

/// Webcam head tracking — see `plans/head-tracking.md`.
///
/// Off by default, and inert until switched on: an old settings file loads
/// with every field at its default. The tuning defaults are chosen for one
/// screen with the camera on top of it, 60–90 cm away, and need no changes
/// there. `previous_npclient_path` is the overlay's own bookkeeping — the
/// `TrackIR` link it displaced, put back when tracking is switched off.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is an independent user-facing switch in the file; a state machine would misdescribe them"
)]
pub struct HeadConfig {
    /// Whether head tracking runs at all.
    #[serde(default)]
    pub enabled: bool,
    /// The camera's source-group id; empty means the first camera found.
    #[serde(default)]
    pub camera_id: String,
    /// Which landmark model runs — see [`HeadQuality`].
    #[serde(default)]
    pub quality: HeadQuality,
    /// The Smoothing slider, 0–100: the One Euro filter's rest cutoff on a
    /// log scale from 4 Hz down to 0.4 Hz (see `head::filter`).
    #[serde(default = "default_head_smoothing")]
    pub smoothing: f32,
    /// The six axes' curves.
    #[serde(default)]
    pub axes: HeadAxes,
    /// How far the curve bends from linear toward quadratic, 0–1, shared by
    /// every axis: more expo, a calmer view near centre.
    #[serde(default = "default_head_expo")]
    pub expo: f32,
    /// Yaw past this, in degrees, is looking away rather than into a corner.
    #[serde(default = "default_look_away_yaw")]
    pub look_away_yaw: f32,
    /// The rest of what counts as looking away, and what counts as a drink —
    /// see [`AttentionConfig`].
    #[serde(default)]
    pub attention: AttentionConfig,
    /// Whether a covered mouth freezes the view (a drink) rather than
    /// counting as a lost face.
    #[serde(default = "default_true")]
    pub drink_detection: bool,
    /// Whether the centre drifts, very slowly, to a new resting pose held
    /// for thirty seconds.
    #[serde(default = "default_true")]
    pub auto_centre_drift: bool,
    /// The eyes as well as the head — see [`GazeConfig`].
    #[serde(default)]
    pub gaze: GazeConfig,
    /// Whether the status chip is on screen while head tracking is on.
    #[serde(default = "default_true")]
    pub show_status: bool,
    /// The chip's top-left position, in screen pixels.
    #[serde(default = "default_head_pos")]
    pub position: [f32; 2],
    /// The chip's position while watching — see [`RelativeConfig::watch_pos`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_position: Option<[f32; 2]>,
    /// Size multiplier for the chip — see [`default_scale`].
    #[serde(default = "default_scale")]
    pub scale: f32,
    /// The `TrackIR` client folder the overlay replaced when it installed its
    /// link, put back when head tracking is switched off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_npclient_path: Option<String>,
}

impl Default for HeadConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            camera_id: String::new(),
            quality: HeadQuality::default(),
            smoothing: default_head_smoothing(),
            axes: HeadAxes::default(),
            expo: default_head_expo(),
            look_away_yaw: default_look_away_yaw(),
            attention: AttentionConfig::default(),
            drink_detection: true,
            auto_centre_drift: true,
            gaze: GazeConfig::default(),
            show_status: true,
            position: default_head_pos(),
            watch_position: None,
            scale: default_scale(),
            previous_npclient_path: None,
        }
    }
}

/// What else counts as looking away, beyond the turn, and what is a drink.
///
/// Every value defaults to the plan's — `head::state`'s constants — so a
/// file from before calibration existed behaves exactly as it did. The
/// settings page's Calibrate section writes these from what the driver
/// does; a hand edit is taken as given, then held to a safe range by
/// `head::state::Rules::thresholds`. Rotations are degrees and translations
/// millimetres, all magnitudes. The look-away yaw itself stays
/// [`HeadConfig::look_away_yaw`], where existing files already have it.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct AttentionConfig {
    /// Turning back inside this ends an Away. Absent, it is derived from
    /// `look_away_yaw`: two thirds of it, and at most 30°.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_yaw: Option<f32>,
    /// Looking further down than this, in degrees below straight ahead, is
    /// looking away: at the wheel, a button box, a lap.
    pub look_down: f32,
    /// Looking down less than this ends an Away. Absent: two thirds of
    /// `look_down`, and at most 15°.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_down: Option<f32>,
    /// Leaning sideways further than this is leaving the cockpit view, not
    /// looking past the A-pillar.
    pub lean_out_mm: f32,
    /// Leaning back inside this ends an Away. Absent: two thirds of
    /// `lean_out_mm`, and at most 70 % of the lean axis's limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_lean_mm: Option<f32>,
    /// Sitting further back than this is not driving.
    pub lean_back_mm: f32,
    /// The lower face's landmark confidence (mouth and chin) below this,
    /// with the eyes still seen, is a covered mouth: a drink.
    pub lower_covered_below: f32,
}

impl Default for AttentionConfig {
    fn default() -> Self {
        use crate::head::state;
        Self {
            return_yaw: None,
            look_down: state::LOOK_DOWN_DEG,
            return_down: None,
            lean_out_mm: state::LEAN_OUT_MM,
            return_lean_mm: None,
            lean_back_mm: state::LEAN_BACK_MM,
            lower_covered_below: state::LOWER_COVERED_BELOW,
        }
    }
}

/// The eyes as well as the head — see `head::gaze` and the plan's "Eyes".
///
/// Off by default, and a file from before the eyes loads with all of it
/// off: nothing runs that did not run before. **Show where I'm looking**
/// (`marker`) only draws — it reads the eyes but changes nothing the sim
/// sees. `enabled` is what lets the eyes act: eyes off the screen are
/// looking away, and once calibrated the view leans toward where they rest.
/// The fit and the samples it came from are the setup assistant's.
///
/// The fit and the samples carry a version ([`GAZE_FIT_VERSION`]). The
/// first pass's (2026-10-10) read the iris with another network in another
/// frame, and the second pass's against the eye network's own corners, so a
/// file holding either loads without them — dropped, never misread — and
/// the next save leaves them out.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct GazeConfig {
    /// Whether the eyes count: off the screen is looking away, and — once
    /// calibrated — the view leans toward where they rest.
    pub enabled: bool,
    /// Show where I'm looking: a marker on the overlay where the eyes are
    /// estimated to rest. Changes nothing the sim sees.
    pub marker: bool,
    /// How far the view leans toward where the eyes rest, once calibrated.
    pub lean: GazeLean,
    /// The rough lean: the view leans to [`Self::lean`]'s full amount left
    /// or right, or not at all, by which third of the screen the eyes rest
    /// in — for a camera that cannot place the eyes within the precise
    /// lean's 2.5° (`head::mapping::Zones`). Off by default; the setup
    /// assistant's Check step offers it when the fit allows it and not the
    /// precise lean.
    pub rough: bool,
    /// The middle of the screen that leans nothing, as a share of its
    /// half-width either side of centre: a third, the middle third. The
    /// rough lean's zones are thirds whatever this says.
    pub dead_zone: f32,
    /// Which network finds the irises — see [`IrisSource`]. A file setting
    /// only: the choice is the eye evaluator's (`--head-eval-eyes`), made on
    /// a recording of the driver's own eyes, not a taste.
    pub iris_source: IrisSource,
    /// The driver's fitted eyeball model, once the setup assistant's dots
    /// have been followed.
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "current_fit")]
    pub fit: Option<GazeFitConfig>,
    /// What the camera saw at each dot, so the fit can be redone without
    /// redoing the looking.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "current_samples")]
    pub samples: Vec<GazeTarget>,
}

impl Default for GazeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            marker: false,
            lean: GazeLean::default(),
            rough: false,
            dead_zone: default_gaze_dead_zone(),
            iris_source: IrisSource::default(),
            fit: None,
            samples: Vec::new(),
        }
    }
}

impl GazeConfig {
    /// Whether the tracker should read the eyes at all.
    #[must_use]
    pub fn wants_eyes(&self) -> bool {
        self.enabled || self.marker
    }

    /// Whether the view leans toward the eyes: the eyes on, a lean chosen,
    /// and a fit whose check passed the gate of the lean in force — the
    /// precise one's, or with [`Self::rough`] the rough one's.
    #[must_use]
    pub fn leans(&self) -> bool {
        self.enabled
            && self.lean != GazeLean::Off
            && self
                .fit
                .as_ref()
                .is_some_and(|fit| if self.rough { fit.passes_rough() } else { fit.passes(self.dead_zone) })
    }
}

/// Which network reads the irises.
///
/// Both are Google's `MediaPipe` models (Apache 2.0, licences beside them in
/// `assets/models`); see `head::iris` and `head::mesh`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IrisSource {
    /// `MediaPipe` Iris on a 64×64 crop of each eye cut from the camera's
    /// full-resolution frame: a network built for nothing but the eye, which
    /// sees it at close to the camera's own resolution and finds its lids as
    /// well as its iris. The default until a recording of the driver's own
    /// eyes says otherwise.
    #[default]
    Iris,
    /// `MediaPipe` Face Landmarker's iris points: the whole face in one
    /// 256×256 crop, so each eye gets about a fifth of the pixels.
    Mesh,
}

impl IrisSource {
    /// What the console diagnostics call it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Iris => "MediaPipe Iris",
            Self::Mesh => "face mesh",
        }
    }
}

/// How far the view leans toward where the eyes rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GazeLean {
    /// No lean: the eyes only decide looking away.
    Off,
    /// Half the lean: ±5° of view at the screen's edges.
    Subtle,
    /// ±10° of view at the edges — an apex or a brake board drifts toward
    /// the middle as the eyes settle on it.
    #[default]
    Natural,
}

impl GazeLean {
    /// All three, in the order the settings page lists them.
    pub const ALL: [Self; 3] = [Self::Off, Self::Subtle, Self::Natural];

    /// What the settings page calls it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Subtle => "Subtle",
            Self::Natural => "Natural",
        }
    }

    /// The view's lean at the screen's edge, in degrees of yaw.
    #[must_use]
    pub fn edge_degrees(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Subtle => 5.0,
            Self::Natural => 10.0,
        }
    }
}

/// The version of the eyes' fit and samples this build reads and writes.
///
/// Version 3 (2026-10-11, the third pass) reads the iris against the
/// canthi held still in the head's frame and adds the lids and the iris's
/// ellipse to each row; version 2 read it against `MediaPipe` Iris's own
/// contour corners; the first pass wrote no version, which reads as 0.
pub const GAZE_FIT_VERSION: u32 = 3;

/// A fitted eyeball model — see `head::gaze_fit` for what each value does.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct GazeFitConfig {
    /// [`GAZE_FIT_VERSION`] when written; anything else is not loaded.
    pub version: u32,
    /// Each eye's reading when it looks straight down the camera's axis, in
    /// eye widths across and down: the driver's right eye, then left.
    pub bias: [[f32; 2]; 2],
    /// From the eyeball's centre of rotation to the iris centre, in eye
    /// widths.
    pub radius: f32,
    /// How far behind the eye's corners its centre of rotation sits, in eye
    /// widths.
    pub depth: f32,
    /// The screen's half-width and half-height, each as a tangent seen from
    /// the eyes.
    pub screen: [f32; 2],
    /// Where a look straight down the camera's axis lands, in half-screens.
    pub centre: [f32; 2],
    /// One over the eyes' distance from the screen, per millimetre: how far
    /// the gaze point moves when the head does.
    pub inverse_distance: f32,
    /// The second-order correction on the screen, x then y: four
    /// coefficients each (the other axis, then x², x·y, y²).
    pub residual: [[f32; 4]; 2],
    /// How much the upper lid's height and the lids' gap add to each eye's
    /// reading down, against their values at the centre dot.
    pub lids: [f32; 2],
    /// Each eye's upper lid and lids' gap at the centre dot, in eye widths.
    pub lid_ref: [[f32; 2]; 2],
    /// How far each eye's gaze moves toward what its iris's ellipse says,
    /// 0–1.
    pub ellipse: f32,
    /// The leave-one-dot-out check's typical miss, in degrees.
    pub miss_deg: f32,
    /// The same miss in half-screens, which the dead zone is measured in.
    pub miss: f32,
    /// The miss across alone, in half-screens: the rough lean's gate. A
    /// fit written before the rough lean has none (NaN) until it is fitted
    /// again.
    pub miss_across: f32,
}

impl Default for GazeFitConfig {
    /// Version 0, which is never loaded: what a table from before versions
    /// reads as.
    fn default() -> Self {
        Self {
            version: 0,
            bias: [[0.0; 2]; 2],
            radius: 0.0,
            depth: 0.0,
            screen: [0.0; 2],
            centre: [0.0; 2],
            inverse_distance: 0.0,
            residual: [[0.0; 4]; 2],
            lids: [0.0; 2],
            lid_ref: [[0.0; 2]; 2],
            ellipse: 0.0,
            miss_deg: f32::NAN,
            miss: f32::NAN,
            miss_across: f32::NAN,
        }
    }
}

impl GazeFitConfig {
    /// Whether its check passed: a typical miss within the plan's target in
    /// degrees, and inside the lean's dead zone.
    #[must_use]
    pub fn passes(&self, dead_zone: f32) -> bool {
        self.miss_deg.is_finite() && self.miss_deg <= crate::head::gaze_fit::LEAN_MISS_DEG && self.miss < dead_zone
    }

    /// Whether its check passed the rough lean's gate: a typical miss
    /// across within a third of the half-screen.
    #[must_use]
    pub fn passes_rough(&self) -> bool {
        self.miss_across.is_finite() && self.miss_across <= crate::head::gaze_fit::ROUGH_MISS
    }
}

/// One calibration dot and what the camera saw while the driver looked at
/// it — see `head::gaze_fit::Row` for a row's layout.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct GazeTarget {
    /// [`GAZE_FIT_VERSION`] when written; a first-pass target has none.
    #[serde(default)]
    pub version: u32,
    /// Where the dot was, −1 to 1 each way: x right, y up.
    pub at: [f32; 2],
    /// One row per kept frame. Variable length in the file, so a row of
    /// another version still parses — and is then dropped by its version.
    pub rows: Vec<Vec<f32>>,
}

/// A fit from the file, kept only if it is this build's version.
fn current_fit<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<GazeFitConfig>, D::Error> {
    let fit = Option::<GazeFitConfig>::deserialize(deserializer)?;
    Ok(fit.filter(|fit| fit.version == GAZE_FIT_VERSION))
}

/// The samples from the file, keeping only this build's version.
fn current_samples<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<GazeTarget>, D::Error> {
    let mut samples = Vec::<GazeTarget>::deserialize(deserializer)?;
    samples.retain(|target| target.version == GAZE_FIT_VERSION);
    Ok(samples)
}

/// The middle third of the screen leans nothing.
fn default_gaze_dead_zone() -> f32 {
    1.0 / 3.0
}

/// Which landmark model head tracking runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HeadQuality {
    /// `OpenSeeFace`'s model 3: the most accurate, and the default. A median
    /// of 9.8 ms a frame under ONNX Runtime on one core (2026-10-10, see the
    /// plan's Results), inside the plan's 12 ms budget and well inside a
    /// 30 fps camera's 33 ms, so it costs no frames and no latency.
    #[default]
    Accurate,
    /// Model 0: the fastest, a median of 3.9 ms a frame on one core — for a
    /// machine too slow to run Accurate at the camera's rate, or to leave more
    /// of the CPU to the sim.
    Fast,
}

impl HeadQuality {
    /// Both presets, in the order the settings page lists them.
    pub const ALL: [Self; 2] = [Self::Accurate, Self::Fast];

    /// What the settings page calls it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Accurate => "Accurate",
            Self::Fast => "Fast",
        }
    }
}

/// The six axes' curves, each table defaulting to its own row of the plan.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct HeadAxes {
    #[serde(default = "AxisConfig::yaw")]
    pub yaw: AxisConfig,
    #[serde(default = "AxisConfig::pitch")]
    pub pitch: AxisConfig,
    #[serde(default = "AxisConfig::roll")]
    pub roll: AxisConfig,
    #[serde(default = "AxisConfig::x")]
    pub x: AxisConfig,
    #[serde(default = "AxisConfig::y")]
    pub y: AxisConfig,
    #[serde(default = "AxisConfig::z")]
    pub z: AxisConfig,
}

impl Default for HeadAxes {
    fn default() -> Self {
        Self {
            yaw: AxisConfig::yaw(),
            pitch: AxisConfig::pitch(),
            roll: AxisConfig::roll(),
            x: AxisConfig::x(),
            y: AxisConfig::y(),
            z: AxisConfig::z(),
        }
    }
}

impl HeadAxes {
    /// The axes as `[yaw, pitch, roll, x, y, z]`, the pose's order.
    #[must_use]
    pub fn as_array(&self) -> [&AxisConfig; 6] {
        [&self.yaw, &self.pitch, &self.roll, &self.x, &self.y, &self.z]
    }

    /// The axes, mutably, in the same order.
    pub fn as_array_mut(&mut self) -> [&mut AxisConfig; 6] {
        [&mut self.yaw, &mut self.pitch, &mut self.roll, &mut self.x, &mut self.y, &mut self.z]
    }
}

/// One axis's curve: rotations in degrees, translations in millimetres.
///
/// See `head::mapping::map_axis` for the shape. A field missing from a
/// hand-edited table falls back to a neutral value rather than failing the
/// whole file.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct AxisConfig {
    /// Whether the axis reaches the sim at all.
    pub enabled: bool,
    /// Movement inside this is ignored: breathing, a heartbeat, jitter.
    pub deadzone: f32,
    /// Output per unit of input beyond the deadzone, before expo.
    pub gain: f32,
    /// Input beyond this is treated as this.
    pub limit: f32,
    /// The output never exceeds this.
    pub cap: f32,
}

impl Default for AxisConfig {
    fn default() -> Self {
        Self { enabled: false, deadzone: 1.0, gain: 1.0, limit: 30.0, cap: 30.0 }
    }
}

impl AxisConfig {
    /// Yaw: a 25° head turn shows about 51° — the apex and the mirror.
    ///
    /// The gain is the settings page's Natural movement preset (with the
    /// pitch gain and [`HeadConfig::expo`]), the plan's default Feel. It was
    /// 3.0 before Feel existed; a saved file keeps whatever it saved.
    #[must_use]
    pub fn yaw() -> Self {
        Self { enabled: true, deadzone: 0.8, gain: 2.5, limit: 40.0, cap: 120.0 }
    }

    /// Pitch: the dash and the far horizon without craning. The gain is
    /// Natural's, as for [`Self::yaw`]; it was 2.0.
    #[must_use]
    pub fn pitch() -> Self {
        Self { enabled: true, deadzone: 1.0, gain: 1.8, limit: 30.0, cap: 60.0 }
    }

    /// Roll: off — roll in a cockpit disorients; opt in.
    #[must_use]
    pub fn roll() -> Self {
        Self { enabled: false, deadzone: 1.0, gain: 1.0, limit: 20.0, cap: 30.0 }
    }

    /// Lateral lean: past the A-pillar.
    #[must_use]
    pub fn x() -> Self {
        Self { enabled: true, deadzone: 10.0, gain: 1.0, limit: 250.0, cap: 250.0 }
    }

    /// Vertical: off — rarely wanted.
    #[must_use]
    pub fn y() -> Self {
        Self { enabled: false, deadzone: 10.0, gain: 1.0, limit: 150.0, cap: 150.0 }
    }

    /// Forward and back: off — it fights the field of view; opt in.
    #[must_use]
    pub fn z() -> Self {
        Self { enabled: false, deadzone: 10.0, gain: 1.0, limit: 250.0, cap: 250.0 }
    }
}

/// The Smoothing slider's default: about 1.4 Hz at rest.
fn default_head_smoothing() -> f32 {
    // 45 let the camera's frame-to-frame landmark noise through as a visible
    // shake at the default yaw gain (Flynn, 2026-10-10: "very shakey"); 60 is
    // about 1 Hz at rest, calm without feeling late.
    60.0
}

/// Two fifths of the way to quadratic: small movements calm, the edges
/// still reachable. Natural movement's expo — see [`AxisConfig::yaw`]; it
/// was 0.35.
fn default_head_expo() -> f32 {
    0.4
}

/// A head turned further than this is not looking into a corner — the
/// plan's 45°, owned by `head::state` so the two cannot drift.
fn default_look_away_yaw() -> f32 {
    crate::head::state::LOOK_AWAY_YAW_DEG
}

/// Top right of a 1920×1080 screen, clear of every other panel's seed. A
/// one-time seed, like every panel position.
fn default_head_pos() -> [f32; 2] {
    [1600.0, 60.0]
}

/// See `telemetry::faster_class::DEFAULT_WARN_SECS`.
fn default_warn_secs() -> f32 {
    crate::telemetry::faster_class::DEFAULT_WARN_SECS
}

/// See `telemetry::faster_class::DEFAULT_ALERT_SECS`.
fn default_alert_secs() -> f32 {
    crate::telemetry::faster_class::DEFAULT_ALERT_SECS
}

/// Top of a common 1920x1080 display, in the
/// eyeline, where a warning belongs, and clear of every other panel's seed.
/// A one-time seed like every panel position: wherever it is dragged to is
/// what persists.
fn default_faster_class_pos() -> [f32; 2] {
    [900.0, 60.0]
}

// Relative and Standings are stacked in the same left-hand column with a
// generous vertical gap, since both can grow tall (many rows) but stay
// fairly narrow. None of
// this can be exact — these pure default-value functions can't know actual
// rendered content sizes ahead of time — and every position is just a
// one-time seed anyway, overwritten by wherever the user actually drags
// each panel.
fn default_standings_pos() -> [f32; 2] {
    [60.0, 520.0]
}

/// Roughly bottom-center for a common 1920x1080 display — near where a
/// driver's peripheral vision would naturally check for side traffic,
/// rather than tucked off to one side. Just a one-time seed: like every
/// panel, wherever it gets dragged to is what actually persists.
fn default_radar_pos() -> [f32; 2] {
    [860.0, 760.0]
}

/// A GT3 splash-and-go is typically ~25-35s door-to-door; 30s is a
/// reasonable class-agnostic default.
fn default_pit_loss_secs() -> f32 {
    30.0
}

/// Half a second of relative time, which is roughly a few car lengths at
/// racing speed but — unlike a fixed distance — stays meaningful through
/// slow corners and long straights alike. Chosen over meters because the
/// gap the bars plot is already a time — read off the player's own lap curve,
/// which carries the track's speed profile — so no track-length estimate sits
/// between the data and the display.
fn default_radar_range_ms() -> f32 {
    500.0
}

/// A GT3 is a little over 4.5 m; 4.7 m is a fair figure across the classes
/// this overlay is used in, and the SDK publishes no car length to do better.
///
/// It sets both the scale of the bar and where overlap begins, so raising it
/// makes the widget more cautious and lowering it less. Prototypes are longer
/// than this, Miatas shorter.
fn default_car_length_m() -> f32 {
    4.7
}

/// How much track each half of a bar covers, in car lengths.
///
/// Three is enough to see a car arrive with time to react while still leaving
/// half a car length as a movement of roughly sixty pixels — big enough to
/// judge in peripheral vision, which is the entire point. Cars beyond this
/// draw as a pip at the end of the bar rather than being clamped to it, so
/// widening this trades the magnification that makes overlap readable for
/// warning of cars that are not yet a factor.
fn default_range_cars() -> f32 {
    3.0
}

/// Where settings are read from and written to.
///
/// `%APPDATA%\race\race-overlay.toml`, falling back to beside the executable
/// on the unlikely machine with no `APPDATA` — a path is needed either way,
/// and a portable one is a better failure than none.
#[must_use]
pub fn config_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|value| !value.is_empty()) {
        return PathBuf::from(appdata).join(CONFIG_DIR_NAME).join(CONFIG_FILE_NAME);
    }
    let beside_exe = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join(CONFIG_FILE_NAME)));
    beside_exe.unwrap_or_else(|| PathBuf::from(CONFIG_FILE_NAME))
}

/// A machine-local, cross-process lock around the read-modify-write settings
/// path. The overlay and `--bind` are separate processes; a Rust mutex would
/// only protect threads in one of them. Windows abandons the mutex if a
/// process crashes, which is safe here because each write uses an atomic
/// replace and the next owner re-reads the surviving file.
#[derive(Debug)]
struct ConfigWriteLock(HANDLE);

impl ConfigWriteLock {
    fn acquire() -> anyhow::Result<Self> {
        // SAFETY: the name is a static NUL-terminated Windows string; the
        // returned handle is owned by this guard and closed in `Drop`.
        let handle = unsafe { CreateMutexW(None, false, windows::core::w!("Local\\race-overlay-config-write")) }
            .context("creating race-overlay settings write mutex")?;
        // SAFETY: `handle` is a valid mutex handle made immediately above.
        let result = unsafe { WaitForSingleObject(handle, CONFIG_LOCK_WAIT_MS) };
        if result == WAIT_OBJECT_0 || result == WAIT_ABANDONED {
            Ok(Self(handle))
        } else {
            // SAFETY: no ownership was acquired, but the handle is still ours.
            unsafe { CloseHandle(handle) }.context("closing race-overlay settings write mutex")?;
            anyhow::bail!("waiting for race-overlay settings write mutex returned {result:?}");
        }
    }
}

impl Drop for ConfigWriteLock {
    fn drop(&mut self) {
        // SAFETY: successful construction means this thread owns the mutex;
        // the handle was created by this guard and has not otherwise escaped.
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Serializes the schema through the same TOML shape the file uses. Keeping
/// the merge at this layer makes absent optional values real deletions rather
/// than indistinguishable defaults.
fn config_toml_value(config: &OverlayConfig) -> anyhow::Result<toml::Value> {
    let text = toml::to_string(config).context("serializing race-overlay settings for merge")?;
    toml::from_str(&text).context("reading serialized race-overlay settings for merge")
}

/// Applies every structural change from `baseline` to `edited` onto `target`.
/// Tables recurse so an overlay moving `relative.pos` cannot overwrite a bind
/// or a sync change another process wrote meanwhile. Scalars, arrays, new
/// fields and removed optional fields replace or remove exactly that key.
fn apply_toml_changes(baseline: &toml::Value, edited: &toml::Value, target: &mut toml::Value) {
    let (Some(baseline), Some(edited), Some(target)) = (baseline.as_table(), edited.as_table(), target.as_table_mut())
    else {
        *target = edited.clone();
        return;
    };

    let mut keys: Vec<&str> = baseline.keys().chain(edited.keys()).map(String::as_str).collect();
    keys.sort_unstable();
    keys.dedup();
    for key in keys {
        match (baseline.get(key), edited.get(key)) {
            (Some(before), Some(after)) if before == after => {}
            (Some(_), None) => {
                target.remove(key);
            }
            (None, Some(after)) => {
                target.insert(key.to_owned(), after.clone());
            }
            (Some(before), Some(after)) => {
                let target_value = target.entry(key.to_owned()).or_insert_with(|| before.clone());
                apply_toml_changes(before, after, target_value);
            }
            (None, None) => unreachable!("a union of keys cannot be absent from both tables"),
        }
    }
}

/// Suffix given to a settings file after it has been migrated out of the
/// build folder, so an edit to the stale copy can't look like it did nothing.
const MIGRATED_SUFFIX: &str = "moved";

impl OverlayConfig {
    /// Loads the settings file, migrating an older one into place if needed.
    ///
    /// Returns [`Self::default`] if no settings file exists yet; this app
    /// creates one on first save rather than requiring a hand-authored file.
    ///
    /// # Errors
    /// Returns an error if a settings file exists but is not valid TOML for
    /// this schema. Deliberately not defaulted past: overwriting a file that
    /// merely failed to parse would discard every setting in it.
    pub fn load() -> anyhow::Result<Self> {
        let path = config_path();
        if path.is_file() {
            return Self::load_from(&path);
        }
        match find_beside_exe_or_cwd(CONFIG_FILE_NAME) {
            Some(legacy) => {
                let config = Self::load_from(&legacy)?;
                migrate(&legacy, &path, &config);
                Ok(config)
            }
            None => Ok(Self::default()),
        }
    }

    /// Loads configuration from an explicit TOML file path.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read or parsed.
    pub fn load_from(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// Imports the old global row switches without overriding an explicit
    /// per-panel choice. Obsolete theme keys are accepted and discarded.
    fn parse(text: &str) -> anyhow::Result<Self> {
        let mut value: toml::Value = toml::from_str(text)?;
        if let Some(root) = value.as_table_mut() {
            for key in ["show_flags", "show_off_tracks"] {
                if let Some(legacy) = root.remove(key) {
                    for panel in ["relative", "standings"] {
                        let table = root.entry(panel).or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
                        if let Some(table) = table.as_table_mut() {
                            table.entry(key).or_insert_with(|| legacy.clone());
                        }
                    }
                }
            }
            root.remove("theme");
        }
        Ok(value.try_into()?)
    }

    /// Applies `change` to the settings on disk, leaving every other field.
    ///
    /// The overlay and `--bind` both write this file, each from a copy loaded
    /// when it started. Writing that whole copy back reverted anything the
    /// other had saved since — which is how a bind captured while the overlay
    /// was running disappeared the moment a panel was dragged. Re-reading
    /// immediately before writing keeps both.
    ///
    /// # Errors
    /// Returns an error if the file exists but can't be read or parsed, or if
    /// the result can't be written. Nothing is written in the first case: a
    /// file that failed to parse is a file to look at, not to replace.
    pub fn update(change: impl FnOnce(&mut Self)) -> anyhow::Result<()> {
        let _lock = ConfigWriteLock::acquire()?;
        let mut config = Self::load()?;
        change(&mut config);
        config.save_to_unlocked(&config_path())
    }

    /// Saves only the changes made since `baseline`, preserving settings a
    /// second overlay or `--bind` process wrote after this process started.
    ///
    /// This is deliberately a structural TOML diff rather than a hand-kept
    /// field list. New settings therefore persist automatically, and an
    /// explicit deletion (for example clearing a bind or danger mark) is
    /// carried through too. The disk file is parsed before any write; a
    /// malformed file is never replaced with defaults.
    ///
    /// # Errors
    /// Returns an error if the current on-disk config cannot load or if the
    /// merged result cannot be serialized and atomically written.
    pub fn save_changes(&self, baseline: &Self) -> anyhow::Result<()> {
        let _lock = ConfigWriteLock::acquire()?;
        let disk = Self::load()?;
        let baseline = config_toml_value(baseline)?;
        let edited = config_toml_value(self)?;
        let mut merged = config_toml_value(&disk)?;
        apply_toml_changes(&baseline, &edited, &mut merged);
        let merged: Self = merged.try_into().context("validating merged race-overlay.toml")?;
        merged.save_to_unlocked(&config_path())
    }

    /// Writes this configuration to an explicit TOML file path.
    ///
    /// Writes a temporary file beside the target and renames it over the top,
    /// which is atomic: a Windows shutdown that kills this process mid-write
    /// would otherwise leave a truncated file, and a settings file that no
    /// longer parses is every setting in it gone.
    ///
    /// # Errors
    /// Returns an error if the value can't be serialized, the parent folder
    /// can't be created, or either the write or the rename fails.
    pub fn save_to(&self, path: &Path) -> anyhow::Result<()> {
        let _lock = ConfigWriteLock::acquire()?;
        self.save_to_unlocked(path)
    }

    /// Writes while the caller owns [`ConfigWriteLock`]. Kept separate so
    /// `update` and `save_changes` can hold one lock across their initial
    /// read and final replace, rather than merely serializing the last half.
    fn save_to_unlocked(&self, path: &Path) -> anyhow::Result<()> {
        let text = toml::to_string_pretty(self).context("serializing race-overlay.toml")?;
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let extension = path.extension().and_then(|extension| extension.to_str()).unwrap_or("tmp");
        let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_extension(format!("{extension}.{}.{}.tmp", std::process::id(), sequence));
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)
            .with_context(|| format!("creating {}", temp.display()))?;
        file.write_all(text.as_bytes()).with_context(|| format!("writing {}", temp.display()))?;
        file.sync_all().with_context(|| format!("flushing {}", temp.display()))?;
        drop(file);
        std::fs::rename(&temp, path).with_context(|| format!("renaming {} into place", temp.display()))
    }
}

/// Copies a settings file found beside the exe into [`config_path`].
///
/// Best-effort by design: a migration that fails is a note on the console and
/// a set of settings that still work for this run, not a reason to refuse to
/// start. The old file is renamed rather than deleted, both because deleting
/// a user's file to tidy up is not this program's call and because the new
/// name says plainly that editing it will no longer do anything.
fn migrate(from: &Path, to: &Path, config: &OverlayConfig) {
    if let Err(err) = config.save_to(to) {
        println!("note: could not move {} to {}: {err:#}", from.display(), to.display());
        return;
    }
    let retired = from.with_extension(format!("toml.{MIGRATED_SUFFIX}"));
    if std::fs::rename(from, &retired).is_err() {
        println!("note: settings copied to {}; {} is now unused", to.display(), from.display());
        return;
    }
    println!("note: settings moved to {} (was {})", to.display(), from.display());
}

#[cfg(test)]
mod tests {
    #[test]
    fn recent_metric_uses_three_samples_and_defaults_to_average() {
        use super::RelativeLapMetric as M;
        let laps = [Some(102.0), Some(100.0), Some(101.0)];
        assert_eq!(M::default(), M::AverageLast3);
        assert_eq!(M::AverageLast3.value(laps), Some(101.0));
        assert_eq!(M::BestLast3.value(laps), Some(100.0));
        assert_eq!(M::LastLap.value(laps), Some(102.0));
        assert_eq!(M::AverageLast3.value([None, Some(f32::NAN), Some(-2.0)]), None);
        assert_eq!(M::AverageLast3.value([Some(99.0), None, None]), Some(99.0));
    }

    #[test]
    fn relative_column_order_preserves_choices_and_repairs_duplicates() {
        use super::{RelativeColumn as C, RelativeConfig};
        let config = RelativeConfig { column_order: vec![C::Gap, C::Driver, C::Gap], ..RelativeConfig::default() };
        let columns = config.ordered_columns();
        assert_eq!(&columns[..2], &[C::Gap, C::Driver]);
        assert_eq!(columns.len(), C::ALL.len());
    }

    use super::*;

    #[test]
    fn round_trips_through_toml() {
        let mut cfg = OverlayConfig::default();
        cfg.relative.pos = [123.0, 45.0];
        cfg.relative.ahead_count = 5;

        let text = toml::to_string(&cfg).expect("config must serialize");
        let parsed: OverlayConfig = toml::from_str(&text).expect("config must round-trip");

        assert!((parsed.relative.pos[0] - cfg.relative.pos[0]).abs() < f32::EPSILON);
        assert!((parsed.relative.pos[1] - cfg.relative.pos[1]).abs() < f32::EPSILON);
        assert_eq!(parsed.relative.ahead_count, 5);
    }

    #[test]
    fn empty_config_uses_defaults() {
        let cfg: OverlayConfig = toml::from_str("").expect("empty config must parse");
        assert_eq!(cfg.relative.ahead_count, 4);
        assert_eq!(cfg.relative.behind_count, 4);
        assert!(cfg.standings.visible);
        assert!((cfg.standings.pit_loss_secs - 30.0).abs() < f32::EPSILON);
        assert!(cfg.radar.visible);
        assert!((cfg.radar.range_ms - 500.0).abs() < f32::EPSILON);
        assert!((cfg.radar.car_length_m - 4.7).abs() < f32::EPSILON);
        assert!((cfg.radar.range_cars - 3.0).abs() < f32::EPSILON);
        assert!(!cfg.radar.show_numbers);
        assert!(cfg.only_show_when_iracing_focused);
        assert_eq!(cfg.iracing_process_name, "iracingsim64dx11.exe");
        assert!(cfg.hide_in_garage);
        assert!(!cfg.stream_mode);
        assert!(cfg.faster_class.visible);
        assert!((cfg.faster_class.warn_secs - 4.0).abs() < f32::EPSILON);
        assert!((cfg.faster_class.alert_secs - 1.5).abs() < f32::EPSILON);
        assert!(cfg.faster_class.flash);
    }

    #[test]
    fn every_panel_defaults_to_unscaled() {
        let cfg: OverlayConfig = toml::from_str("").expect("empty config must parse");
        for scale in [cfg.relative.scale, cfg.standings.scale, cfg.radar.scale, cfg.faster_class.scale, cfg.head.scale]
        {
            assert!((scale - 1.0).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn a_settings_file_from_before_head_tracking_loads_with_it_off() {
        let cfg = OverlayConfig::parse("[relative]\npos = [73.0, 211.0]\n[binds.next_page]\nkind = 'key'\nvk = 114\n")
            .expect("a pre-feature file still loads");
        assert_eq!(cfg.head, HeadConfig::default());
        assert!(!cfg.head.enabled);
        assert!(!cfg.panel_visible(Panel::HeadTracking), "no chip while the feature is off");
        assert!(cfg.binds.get(Action::RecentreHead).is_none());
        assert!(cfg.head.axes.yaw.enabled && !cfg.head.axes.roll.enabled && !cfg.head.axes.z.enabled);
        assert!((cfg.head.axes.yaw.gain - 2.5).abs() < f32::EPSILON);
        assert!((cfg.head.axes.x.limit - 250.0).abs() < f32::EPSILON);
        assert!((cfg.head.expo - 0.4).abs() < f32::EPSILON);
        assert!((cfg.head.smoothing - 60.0).abs() < f32::EPSILON);
        assert_eq!(
            cfg.head.quality,
            HeadQuality::Accurate,
            "Accurate is the default: it fits the 12 ms budget under ONNX Runtime; see the plan's Results"
        );
    }

    #[test]
    fn head_settings_round_trip_through_toml() {
        let mut cfg = OverlayConfig::default();
        cfg.head.enabled = true;
        cfg.head.camera_id = String::from(r"\\?\USB#VID_0C45");
        cfg.head.quality = HeadQuality::Fast;
        cfg.head.axes.roll.enabled = true;
        cfg.head.axes.z.gain = 1.5;
        cfg.head.previous_npclient_path = Some(r"C:\TrackIR\".to_owned());
        cfg.head.look_away_yaw = 38.0;
        cfg.head.attention.return_yaw = Some(31.0);
        cfg.head.attention.look_down = 30.0;
        cfg.head.attention.lower_covered_below = 0.48;
        cfg.binds.set(Action::RecentreHead, Bind::Key { vk: 0x7B });
        let text = toml::to_string(&cfg).expect("serializes");
        let parsed = OverlayConfig::parse(&text).expect("loads");
        assert_eq!(parsed.head, cfg.head);
        assert_eq!(parsed.binds.get(Action::RecentreHead), Some(&Bind::Key { vk: 0x7B }));
        assert!(parsed.panel_visible(Panel::HeadTracking));
    }

    #[test]
    fn a_file_from_before_calibration_keeps_the_plans_attention() {
        // Head tracking set up and the look-away angle moved, but no
        // attention table: everything else is the plan's, as it was.
        let cfg = OverlayConfig::parse("[head]\nenabled = true\nlook_away_yaw = 40.0\n").expect("loads");
        let attention = cfg.head.attention;
        assert_eq!(attention, AttentionConfig::default());
        assert!((cfg.head.look_away_yaw - 40.0).abs() < f32::EPSILON, "the existing field is read where it was");
        assert!((HeadConfig::default().look_away_yaw - 45.0).abs() < f32::EPSILON);
        assert_eq!(
            (attention.return_yaw, attention.return_down, attention.return_lean_mm),
            (None, None, None),
            "every way back is derived, as before"
        );
        assert!((attention.look_down - 25.0).abs() < f32::EPSILON);
        assert!((attention.lean_out_mm - 300.0).abs() < f32::EPSILON);
        assert!((attention.lean_back_mm - 350.0).abs() < f32::EPSILON);
        assert!((attention.lower_covered_below - 0.35).abs() < f32::EPSILON);
        let text = toml::to_string(&cfg).expect("serializes");
        assert!(!text.contains("return_"), "an absent way back is not written out:\n{text}");
    }

    #[test]
    fn a_partial_axis_table_keeps_the_other_axes_defaults() {
        let cfg = OverlayConfig::parse("[head.axes.pitch]\nenabled = false\n").expect("loads");
        assert!(!cfg.head.axes.pitch.enabled);
        assert_eq!(cfg.head.axes.yaw, AxisConfig::yaw(), "an absent axis is its own default");
        assert!((cfg.head.axes.pitch.gain - AxisConfig::default().gain).abs() < f32::EPSILON);
    }

    #[test]
    fn resetting_positions_moves_the_head_chip_too() {
        let mut cfg = OverlayConfig::default();
        cfg.head.position = [5.0, 5.0];
        cfg.head.watch_position = Some([7.0, 7.0]);
        assert!(cfg.has_watch_layout());
        cfg.reset_positions();
        assert!((cfg.head.position[0] - default_head_pos()[0]).abs() < f32::EPSILON);
        assert_eq!(cfg.head.watch_position, None);
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "saved layout coordinates must round-trip exactly")]
    fn visual_themes_round_trip_without_changing_saved_layouts() {
        for theme in crate::ui::theme::VisualTheme::ALL {
            let mut cfg = OverlayConfig { visual_theme: theme, ..OverlayConfig::default() };
            cfg.relative.pos = [73.0, 211.0];
            cfg.standings.scale = 0.8;
            let text = toml::to_string(&cfg).expect("serialize colour theme");
            let parsed = OverlayConfig::parse(&text).expect("load colour theme");
            assert_eq!(parsed.visual_theme, theme);
            assert_eq!(parsed.relative.pos, cfg.relative.pos);
            assert!((parsed.standings.scale - cfg.standings.scale).abs() < f32::EPSILON);
        }
        let old = OverlayConfig::parse("theme = 'instrument'\n[relative]\npos = [73.0, 211.0]\n")
            .expect("legacy geometry theme remains ignored");
        assert_eq!(old.visual_theme, crate::ui::theme::VisualTheme::Normal);
        assert_eq!(old.relative.pos, [73.0, 211.0]);
        let future = OverlayConfig::parse("visual_theme = 'future-theme'\n[relative]\npos = [73.0, 211.0]\n")
            .expect("unknown visual theme retains other settings");
        assert_eq!(future.visual_theme, crate::ui::theme::VisualTheme::Normal);
        assert_eq!(future.relative.pos, [73.0, 211.0]);
    }

    #[test]
    fn faster_class_settings_round_trip_through_toml() {
        let mut cfg = OverlayConfig::default();
        cfg.faster_class.pos = [5.0, 6.0];
        cfg.faster_class.warn_secs = 6.5;
        cfg.faster_class.alert_secs = 2.0;
        cfg.faster_class.flash = false;

        let text = toml::to_string(&cfg).expect("config must serialize");
        let parsed: OverlayConfig = toml::from_str(&text).expect("config must round-trip");

        assert!((parsed.faster_class.pos[0] - 5.0).abs() < f32::EPSILON);
        assert!((parsed.faster_class.warn_secs - 6.5).abs() < f32::EPSILON);
        assert!((parsed.faster_class.alert_secs - 2.0).abs() < f32::EPSILON);
        assert!(!parsed.faster_class.flash);
    }

    /// A `race-overlay.toml` written before either of the radar's two unit
    /// changes still loads: the stale `range_m` and `danger_ms` keys are
    /// ignored and the new ones take their defaults, rather than the whole
    /// file failing to parse and silently resetting every panel's saved
    /// position.
    #[test]
    fn configs_predating_the_radars_unit_changes_still_load() {
        let cfg: OverlayConfig = toml::from_str("[radar]\npos = [10.0, 20.0]\nrange_m = 25.0\ndanger_ms = 60.0\n")
            .expect("old config must parse");
        assert!((cfg.radar.pos[0] - 10.0).abs() < f32::EPSILON);
        assert!((cfg.radar.range_ms - 500.0).abs() < f32::EPSILON);
        assert!((cfg.radar.car_length_m - 4.7).abs() < f32::EPSILON);
    }

    /// Retired widget settings are ignored so an existing configuration keeps
    /// every still-supported panel instead of failing to load.
    #[test]
    fn configs_with_the_retired_pit_stall_section_still_load() {
        let cfg: OverlayConfig = toml::from_str(
            "[relative]\nwidth = 812.0\n[pit_stall]\npos = [10.0, 20.0]\nvisible = false\nrange_m = 25.0\n",
        )
        .expect("retired widget settings must be ignored");
        assert!((cfg.relative.width - 812.0).abs() < f32::EPSILON);
        assert!(cfg.standings.visible);
    }

    /// The overlay writes panel positions and `--bind` writes binds, each
    /// from its own copy; a save must not revert the other's. Exercised
    /// through `save_to`/`load_from` rather than `update`, which resolves its
    /// own path and so can't be pointed at a scratch file.
    #[test]
    fn a_save_keeps_what_the_other_writer_put_in_the_file() {
        let dir = std::env::temp_dir().join("race-overlay-merge-test");
        std::fs::create_dir_all(&dir).expect("scratch folder must be creatable");
        let path = dir.join("race-overlay.toml");

        // `--bind` writes a bind into a file the overlay has already loaded.
        let mut bound = OverlayConfig::default();
        bound.binds.set(Action::NextPage, Bind::Key { vk: 0x72 });
        bound.save_to(&path).expect("the bind must save");

        // The overlay then drags a panel: it re-reads, applies only what it
        // owns, and writes back.
        let mut merged = OverlayConfig::load_from(&path).expect("the file must reload");
        merged.relative.pos = [10.0, 20.0];
        merged.save_to(&path).expect("the position must save");

        let parsed = OverlayConfig::load_from(&path).expect("the file must reload");
        assert_eq!(parsed.binds.next_page, Some(Bind::Key { vk: 0x72 }), "the bind survives the panel drag");
        assert!((parsed.relative.pos[0] - 10.0).abs() < f32::EPSILON);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_baseline_diff_preserves_an_external_bind_but_applies_local_panel_changes() {
        let baseline = OverlayConfig::default();
        let mut edited = baseline.clone();
        edited.relative.pos = [10.0, 20.0];

        let mut disk = baseline.clone();
        disk.binds.set(Action::NextPage, Bind::Key { vk: 0x72 });
        disk.sync.enabled = true;

        let before = config_toml_value(&baseline).expect("serialize baseline");
        let after = config_toml_value(&edited).expect("serialize edits");
        let mut merged = config_toml_value(&disk).expect("serialize disk");
        apply_toml_changes(&before, &after, &mut merged);
        let merged: OverlayConfig = merged.try_into().expect("merged config stays valid");

        assert_eq!(merged.binds.next_page, Some(Bind::Key { vk: 0x72 }));
        assert!(merged.sync.enabled);
        assert!((merged.relative.pos[0] - 10.0).abs() < f32::EPSILON);
        assert!((merged.relative.pos[1] - 20.0).abs() < f32::EPSILON);
    }

    #[test]
    fn a_baseline_diff_carries_an_explicit_bind_deletion() {
        let mut baseline = OverlayConfig::default();
        baseline.binds.set(Action::NextPage, Bind::Key { vk: 0x72 });
        let mut edited = baseline.clone();
        edited.binds.clear(Action::NextPage);

        // A different process changed another field after this overlay loaded.
        let mut disk = baseline.clone();
        disk.sync.enabled = true;
        let before = config_toml_value(&baseline).expect("serialize baseline");
        let after = config_toml_value(&edited).expect("serialize edits");
        let mut merged = config_toml_value(&disk).expect("serialize disk");
        apply_toml_changes(&before, &after, &mut merged);
        let merged: OverlayConfig = merged.try_into().expect("merged config stays valid");

        assert_eq!(merged.binds.next_page, None, "clearing a bind is a persisted user change");
        assert!(merged.sync.enabled, "an unrelated external change survives");
    }

    /// A half-written settings file is every setting in it gone, so the write
    /// must never be observable half-done — and must leave no debris.
    #[test]
    fn saving_leaves_no_temporary_file_behind() {
        let dir = std::env::temp_dir().join("race-overlay-atomic-test");
        std::fs::create_dir_all(&dir).expect("scratch folder must be creatable");
        let path = dir.join("race-overlay.toml");

        OverlayConfig::default().save_to(&path).expect("must save");
        assert!(path.is_file());
        assert!(!path.with_extension("toml.tmp").exists(), "the temporary file is renamed, not left");

        // And a second save over an existing file must succeed, which on
        // Windows means the rename has to replace rather than fail.
        OverlayConfig::default().save_to(&path).expect("must overwrite");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Settings live in `%APPDATA%`, not in `target\release` beside the exe,
    /// where a `cargo clean` would take them with it.
    #[test]
    fn settings_do_not_live_in_the_build_folder() {
        let path = config_path();
        assert!(path.ends_with("race-overlay.toml"));
        if std::env::var_os("APPDATA").is_some() {
            assert!(path.parent().is_some_and(|dir| dir.ends_with(CONFIG_DIR_NAME)));
        }
    }

    #[test]
    fn watch_positions_round_trip_and_stay_out_of_untouched_files() {
        let text = toml::to_string(&OverlayConfig::default()).expect("config must serialize");
        assert!(!text.contains("watch_pos"), "an unused watching layout must not appear in the file");

        let mut cfg = OverlayConfig::default();
        cfg.relative.watch_pos = Some([300.0, 40.0]);
        let text = toml::to_string(&cfg).expect("config must serialize");
        let parsed: OverlayConfig = toml::from_str(&text).expect("config must round-trip");
        assert_eq!(parsed.relative.watch_pos, Some([300.0, 40.0]));
        assert_eq!(parsed.standings.watch_pos, None, "panels never dragged while watching stay on one layout");
    }

    /// A `race-overlay.toml` written before the watching layout existed still
    /// loads, with every panel on its single (driving) layout.
    #[test]
    fn configs_predating_the_watching_layout_still_load() {
        let cfg: OverlayConfig = toml::from_str("[relative]\npos = [1.0, 2.0]\n").expect("old config must parse");
        assert_eq!(cfg.relative.watch_pos, None);
        assert!(!cfg.has_watch_layout());
    }

    /// Reset means back to a fresh install, which has one layout.
    #[test]
    fn resetting_positions_clears_the_watching_layout() {
        let mut cfg = OverlayConfig::default();
        cfg.relative.watch_pos = Some([5.0, 6.0]);
        assert!(cfg.has_watch_layout());

        cfg.reset_positions();
        assert!(!cfg.has_watch_layout());
    }

    #[test]
    fn sync_is_off_by_default_and_round_trips() {
        let cfg: OverlayConfig = toml::from_str("").expect("empty config must parse");
        assert!(!cfg.sync.enabled, "sync must be inert until switched on");
        assert!(cfg.sync.relay_url.is_empty());

        assert!(!cfg.sync.allow_team_pit_control, "remote pit control is opt-in, off by default");

        let mut cfg = OverlayConfig::default();
        cfg.sync.enabled = true;
        cfg.sync.relay_url = "wss://box.tail1234.ts.net".to_owned();
        cfg.sync.invite = "ABCD-2345".to_owned();
        cfg.sync.allow_team_pit_control = true;
        let text = toml::to_string(&cfg).expect("must serialize");
        let parsed: OverlayConfig = toml::from_str(&text).expect("must round-trip");
        assert!(parsed.sync.enabled);
        assert_eq!(parsed.sync.relay_url, "wss://box.tail1234.ts.net");
        assert_eq!(parsed.sync.invite, "ABCD-2345");
        assert!(parsed.sync.allow_team_pit_control);
    }

    /// A config written before team sync existed still loads, with sync off.
    #[test]
    fn configs_predating_sync_still_load() {
        let cfg: OverlayConfig = toml::from_str("[relative]\npos = [1.0, 2.0]\n").expect("old config must parse");
        assert!(!cfg.sync.enabled);
    }

    #[test]
    fn danger_marks_round_trip_and_stay_out_of_an_empty_file() {
        let text = toml::to_string(&OverlayConfig::default()).expect("serialize");
        assert!(!text.contains("[danger]"), "no marks, no danger table in the file");

        let mut cfg = OverlayConfig::default();
        cfg.danger.insert(123_456, DangerLevel::Severe);
        cfg.danger.insert(789_012, DangerLevel::Caution);
        let text = toml::to_string(&cfg).expect("serialize");
        let parsed: OverlayConfig = toml::from_str(&text).expect("round-trip");
        assert_eq!(parsed.danger.get(&123_456), Some(&DangerLevel::Severe));
        assert_eq!(parsed.danger.get(&789_012), Some(&DangerLevel::Caution));
    }

    /// `OverlayConfig::load_from` first parses into `toml::Value` so it can
    /// migrate legacy switches. This is the exact path used at startup, and
    /// numeric TOML table keys must not make it discard otherwise valid
    /// binds, positions, and sync settings.
    #[test]
    fn a_numeric_danger_key_survives_the_startup_value_migration_path() {
        let cfg = OverlayConfig::parse(
            r#"
[relative]
pos = [321.0, 45.0]

[binds.next_page]
kind = "key"
vk = 114

[danger]
1381357 = "caution"
"9000001" = "severe"
"#,
        )
        .expect("valid numeric danger keys must load through toml::Value");

        assert_eq!(cfg.binds.next_page, Some(Bind::Key { vk: 114 }), "a danger mark cannot unbind controls");
        assert_eq!(cfg.danger.get(&1_381_357), Some(&DangerLevel::Caution));
        assert_eq!(cfg.danger.get(&9_000_001), Some(&DangerLevel::Severe));
        assert!((cfg.relative.pos[0] - 321.0).abs() < f32::EPSILON);
    }

    #[test]
    fn danger_levels_serialize_lowercase_and_escalate() {
        // The wire form is stable and human-editable; the order is the menu's.
        assert_eq!(DangerLevel::ALL, [DangerLevel::Caution, DangerLevel::Warning, DangerLevel::Severe]);
        let mut cfg = OverlayConfig::default();
        cfg.danger.insert(1, DangerLevel::Warning);
        assert!(toml::to_string(&cfg).expect("serialize").contains("\"warning\""));
    }

    #[test]
    fn picking_a_danger_level_toggles_it() {
        // A fresh pick sets the level; picking the same one again clears it;
        // picking a different one changes it.
        assert_eq!(DangerLevel::toggled(None, DangerLevel::Warning), Some(DangerLevel::Warning));
        assert_eq!(DangerLevel::toggled(Some(DangerLevel::Warning), DangerLevel::Warning), None);
        assert_eq!(DangerLevel::toggled(Some(DangerLevel::Caution), DangerLevel::Severe), Some(DangerLevel::Severe));
    }

    /// A config written before danger marks existed still loads.
    #[test]
    fn configs_predating_danger_marks_still_load() {
        let cfg: OverlayConfig = toml::from_str("[relative]\npos = [1.0, 2.0]\n").expect("old config parses");
        assert!(cfg.danger.is_empty());
    }

    #[test]
    fn logo_variants_read_and_write_as_folder_names() {
        assert_eq!(LogoVariant::parse("icon"), Some(LogoVariant::mono(LogoShape::Icon)));
        assert_eq!(LogoVariant::parse("badge-colour"), Some(LogoVariant { shape: LogoShape::Badge, colour: true }));
        assert_eq!(LogoVariant::parse("colour"), None);
        assert_eq!(LogoVariant::parse("icon-color"), None);
        assert_eq!(LogoVariant { shape: LogoShape::Wordmark, colour: true }.folder(), "wordmark-colour");
    }

    /// A bad override line loses that line, not the file.
    #[test]
    fn a_bad_logo_override_is_dropped_rather_than_failing_the_file() {
        let cfg: OverlayConfig = toml::from_str(
            "[logos]\nstyle = \"badge\"\ncolour = true\n[logos.overrides]\nbmw = \"icon-colour\"\nferrari = \"nope\"\n",
        )
        .expect("config must parse");
        assert_eq!(cfg.logos.style, LogoStyle::Badge);
        assert!(cfg.logos.colour);
        assert_eq!(cfg.logos.overrides.get("bmw"), Some(&LogoVariant { shape: LogoShape::Icon, colour: true }));
        assert!(!cfg.logos.overrides.contains_key("ferrari"));

        let text = toml::to_string(&cfg).expect("must serialize");
        let parsed: OverlayConfig = toml::from_str(&text).expect("must round-trip");
        assert_eq!(parsed.logos, cfg.logos);
    }

    #[test]
    fn width_and_column_settings_round_trip_through_toml() {
        let mut cfg = OverlayConfig::default();
        cfg.relative.width = 520.0;
        cfg.relative.show_brand = false;
        cfg.relative.show_irating = false;
        cfg.standings.name_width = 360.0;

        let text = toml::to_string(&cfg).expect("config must serialize");
        let parsed: OverlayConfig = toml::from_str(&text).expect("config must round-trip");

        assert!((parsed.relative.width - 520.0).abs() < f32::EPSILON);
        assert!(!parsed.relative.show_brand);
        assert!(!parsed.relative.show_irating);
        assert!(parsed.relative.show_car_number, "untouched columns stay on");
        assert!((parsed.standings.name_width - 360.0).abs() < f32::EPSILON);
    }

    /// A `race-overlay.toml` written before the widths and column switches
    /// existed still loads, at the design's own measurements with every
    /// column on.
    #[test]
    fn configs_predating_the_column_settings_still_load() {
        let cfg: OverlayConfig = toml::from_str("[relative]\npos = [1.0, 2.0]\n").expect("old config must parse");
        assert!((cfg.relative.width - 690.0).abs() < f32::EPSILON);
        assert!(cfg.relative.show_car_number && cfg.relative.show_brand);
        assert!(cfg.relative.show_recent_lap && cfg.relative.show_irating);
        assert!((cfg.standings.name_width - 440.0).abs() < f32::EPSILON);
    }

    #[test]
    fn standings_and_radar_round_trip_through_toml() {
        let mut cfg = OverlayConfig::default();
        cfg.standings.pos = [1.0, 2.0];
        cfg.standings.pit_loss_secs = 42.0;
        cfg.radar.pos = [3.0, 4.0];
        cfg.radar.range_ms = 750.0;

        let text = toml::to_string(&cfg).expect("config must serialize");
        let parsed: OverlayConfig = toml::from_str(&text).expect("config must round-trip");

        assert!((parsed.standings.pit_loss_secs - 42.0).abs() < f32::EPSILON);
        assert!((parsed.radar.range_ms - 750.0).abs() < f32::EPSILON);
        assert!((parsed.radar.pos[0] - 3.0).abs() < f32::EPSILON);
    }

    #[test]
    fn standings_gap_mode_defaults_to_class_leader_and_round_trips() {
        let old: OverlayConfig = toml::from_str("[standings]\nvisible = true\n").expect("old config parses");
        assert_eq!(old.standings.gap_mode, StandingsGapMode::Leader);
        assert_eq!(old.standings.gap_auto_period_seconds(), 5);

        let mut cfg = OverlayConfig::default();
        cfg.standings.gap_mode = StandingsGapMode::Auto;
        cfg.standings.gap_auto_seconds = 12;
        let text = toml::to_string(&cfg).expect("serialize");
        assert!(text.contains("gap_mode = \"auto\""));
        assert!(text.contains("gap_auto_seconds = 12"));
        let parsed: OverlayConfig = toml::from_str(&text).expect("round-trip");
        assert_eq!(parsed.standings.gap_mode, StandingsGapMode::Auto);
        assert_eq!(parsed.standings.gap_auto_period_seconds(), 12);
    }

    #[test]
    fn standings_auto_gap_period_defaults_and_clamps_hand_edited_values() {
        let default = StandingsConfig::default();
        assert_eq!(default.gap_auto_period_seconds(), 5);

        let too_short: OverlayConfig =
            toml::from_str("[standings]\ngap_auto_seconds = 0\n").expect("config parses before its render clamp");
        assert_eq!(too_short.standings.gap_auto_period_seconds(), 1);

        let too_long: OverlayConfig =
            toml::from_str("[standings]\ngap_auto_seconds = 999\n").expect("config parses before its render clamp");
        assert_eq!(too_long.standings.gap_auto_period_seconds(), 120);
    }

    #[test]
    fn spectator_standings_view_defaults_to_compact_and_round_trips() {
        let old: OverlayConfig = toml::from_str("[standings]\nvisible = true\n").expect("old config parses");
        assert!(!old.standings.spectator_full);
        assert_eq!(old.standings.full_rows, 16);

        let mut cfg = OverlayConfig::default();
        cfg.standings.spectator_full = true;
        cfg.standings.full_rows = 22;
        let text = toml::to_string(&cfg).expect("serialize");
        assert!(text.contains("spectator_full = true"));
        assert!(text.contains("full_rows = 22"));
        let parsed: OverlayConfig = toml::from_str(&text).expect("round-trip");
        assert!(parsed.standings.spectator_full);
        assert_eq!(parsed.standings.full_rows, 22);
    }

    #[test]
    fn a_first_pass_eye_fit_and_its_dots_are_dropped_not_misread() {
        // The first pass's shape: five coefficients a side, seven-value rows,
        // no version.
        let old = "[head.gaze]\nenabled = true\n\n[head.gaze.fit]\nacross = [0.1, 0.2, 0.3, 0.4, 0.5]\n\
                   down = [0.1, 0.2, 0.3, 0.4, 0.5]\nerror = 0.68\n\n[[head.gaze.samples]]\nat = [0.0, 0.0]\n\
                   rows = [[0.1, 0.2, 0.3, 0.4, 0.2, 1.0, -1.0]]\n";
        let loaded: OverlayConfig = toml::from_str(old).expect("a first-pass file still loads");
        assert!(loaded.head.gaze.enabled, "the rest of the eyes' settings survive");
        assert!(loaded.head.gaze.fit.is_none() && loaded.head.gaze.samples.is_empty());
        assert_eq!(loaded.head.gaze.iris_source, IrisSource::Iris);
        let text = toml::to_string(&loaded).expect("serialize");
        assert!(!text.contains("[head.gaze.fit]") && !text.contains("head.gaze.samples"), "{text}");

        let mut current = OverlayConfig::default();
        current.head.gaze.fit = Some(GazeFitConfig {
            version: GAZE_FIT_VERSION,
            miss_deg: 1.8,
            miss: 0.08,
            miss_across: 0.05,
            ..GazeFitConfig::default()
        });
        current.head.gaze.rough = true;
        current.head.gaze.samples =
            vec![GazeTarget { version: GAZE_FIT_VERSION, at: [0.5, -0.5], rows: vec![vec![0.25; 19]] }];
        current.head.gaze.iris_source = IrisSource::Mesh;
        let text = toml::to_string(&current).expect("serialize");
        let parsed: OverlayConfig = toml::from_str(&text).expect("round-trip");
        assert_eq!(parsed.head.gaze, current.head.gaze, "{text}");

        // The second pass's dots read the iris in another frame: dropped.
        let second = "[head.gaze]\nenabled = true\n\n[head.gaze.fit]\nversion = 2\nradius = 0.7\nmiss_deg = 5.7\n\n\
                      [[head.gaze.samples]]\nversion = 2\nat = [0.0, 0.0]\nrows = [[0.1, 0.2, 0.9, 0.0, 0.0, 0.0, 1.0, \
                      -1.0, 0.0, 0.0, 0.0]]\n";
        let loaded: OverlayConfig = toml::from_str(second).expect("a second-pass file still loads");
        assert!(loaded.head.gaze.enabled && loaded.head.gaze.fit.is_none() && loaded.head.gaze.samples.is_empty());
    }
}
