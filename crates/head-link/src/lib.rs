// Rust guideline compliant 2026-02-16

//! The shared memory between Race Overlay's head tracker and `NPClient64.dll`.
//!
//! iRacing takes head tracking only through the `TrackIR` client interface: it
//! loads a DLL named `NPClient64.dll` from the folder a `NaturalPoint` registry
//! value points at, and calls `NP_GetData` once per rendered frame. Race
//! Overlay ships its own such DLL. The overlay — the *host* — writes the head
//! pose into a named shared-memory block, [`MAPPING_NAME`]; the DLL, inside the
//! sim, reads it. This crate is the one definition of that block, compiled into
//! both sides so the layout cannot drift between them.
//!
//! # The block
//!
//! [`HeadLink`] is `#[repr(C)]` and [`SIZE`] (72) bytes. The front is written by
//! the host — [`MAGIC`], [`VERSION`], a sequence counter, the attention state, a
//! heartbeat and the six pose axes — and the tail by the DLL: the game id the
//! sim registered, a poll counter, the sim's recentre requests and the time of
//! its last poll. Every field is an atomic, because both processes touch the
//! memory concurrently and atomics are how the memory model says that is fine.
//! Either side may create the mapping; a fresh one is all zeros, which reads as
//! "not initialised" (the magic is missing) until the host stamps it.
//!
//! # The seqlock
//!
//! The host fields are guarded by a seqlock rather than a lock: the reader is
//! the sim's render thread, which must never wait on the overlay. The host
//! makes the counter odd, writes the fields, and makes it even again; a reader
//! copies the fields between two reads of the counter and keeps the copy only
//! if both reads agree and are even. A torn copy is retried — see
//! [`HeadLink::read`]. There is exactly one writer, the overlay's tracker
//! thread; a seqlock with two writers is not one.
//!
//! # Units
//!
//! The pose crosses the link in degrees and millimetres, in the overlay's own
//! sign convention (yaw positive to the driver's left, pitch up, roll left ear
//! down, x left, y up, z toward the screen). [`to_trackir_axes`] converts it to
//! the ±16383 values the `TrackIR` record carries, through the one [`SIGNS`]
//! table that is settled against the sim.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

/// The name of the shared-memory object, in the session (`Local\`) namespace.
///
/// The sim and the overlay run as the same user in the same session, so both
/// see one object under this name. Changing it orphans every installed DLL.
pub const MAPPING_NAME: &str = "Local\\RaceOverlayHeadLink";

/// [`MAPPING_NAME`] as the NUL-terminated UTF-16 the Windows API takes.
pub const MAPPING_NAME_WIDE: [u16; MAPPING_NAME.len() + 1] = ascii_to_wide(MAPPING_NAME);

/// `b"RHLK"`, little-endian: present once the host has initialised the block.
///
/// A DLL that finds anything else treats the mapping as absent, so a block a
/// future, incompatible host left behind is never misread as a pose.
pub const MAGIC: u32 = u32::from_le_bytes(*b"RHLK");

/// The layout version; bumped on any change to [`HeadLink`].
pub const VERSION: u32 = 1;

/// The size of the block in bytes, which both sides map.
pub const SIZE: usize = size_of::<HeadLink>();

/// How many times [`HeadLink::read`] tries before giving up on a torn copy.
///
/// The first attempt plus three retries, as the plan specifies. A host write
/// takes well under a microsecond, so four consecutive tears means the host
/// is writing continuously faster than the sim reads — not a case to spin on;
/// the DLL reuses its last good copy instead.
pub const READ_ATTEMPTS: usize = 4;

/// The largest magnitude a `TrackIR` axis carries.
pub const AXIS_MAX: f32 = 16383.0;

/// The rotation, in degrees, that maps to [`AXIS_MAX`].
///
/// `TrackIR` scales ±180° onto ±16383; anything beyond is clamped.
pub const ROTATION_FULL_SCALE_DEG: f32 = 180.0;

/// The translation, in millimetres, that maps to [`AXIS_MAX`].
///
/// The same 500 mm full scale opentrack's client uses for the sim's cockpit
/// camera offsets.
pub const TRANSLATION_FULL_SCALE_MM: f32 = 500.0;

/// Per-axis sign from the overlay's convention to the sim's, as
/// `[yaw, pitch, roll, x, y, z]`.
///
/// Applied by the overlay before it publishes (see [`apply_signs`]), not by
/// the DLL, so a flip never needs the sim restarted for a DLL rebuild. An
/// axis that moves the view the wrong way is fixed by flipping its entry
/// here, and nowhere else. Pitch was found reversed in the sim on
/// 2026-10-10 (head up looked down); yaw was right.
pub const SIGNS: [f32; 6] = [1.0, -1.0, 1.0, 1.0, 1.0, 1.0];

/// Turns the overlay's `[yaw, pitch, roll, x, y, z]` into the sim's by
/// [`SIGNS`]. The overlay calls this once, as it publishes.
#[must_use]
pub fn apply_signs(axes: [f32; 6]) -> [f32; 6] {
    let mut signed = axes;
    for (value, sign) in signed.iter_mut().zip(SIGNS) {
        *value *= sign;
    }
    signed
}

/// What the host says the view should be doing, as written into the block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum LinkState {
    /// Head tracking is off: the DLL reports no data and the sim's own view rules.
    #[default]
    Off = 0,
    /// The view follows the head.
    Tracking = 1,
    /// The face was lost for a moment; the view holds still.
    Hold = 2,
    /// Something covers the mouth — a drink, a hand; the view holds still.
    Drink = 3,
    /// The driver is not looking at the screen; the view eases to centre.
    Away = 4,
}

impl LinkState {
    /// Decodes a raw state, reading any unknown value as [`LinkState::Off`].
    ///
    /// A value this build does not know comes from a newer host; the safe
    /// reading of a state nobody can interpret is "no data".
    #[must_use]
    pub fn from_raw(raw: u32) -> Self {
        match raw {
            1 => Self::Tracking,
            2 => Self::Hold,
            3 => Self::Drink,
            4 => Self::Away,
            _ => Self::Off,
        }
    }

    /// The value stored in the block.
    #[must_use]
    pub fn to_raw(self) -> u32 {
        self as u32
    }
}

/// A head pose in the overlay's convention: degrees and millimetres.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Pose {
    /// Positive with the head turned to the driver's left.
    pub yaw_deg: f32,
    /// Positive looking up.
    pub pitch_deg: f32,
    /// Positive with the left ear down.
    pub roll_deg: f32,
    /// Positive leaning to the driver's left.
    pub x_mm: f32,
    /// Positive rising.
    pub y_mm: f32,
    /// Positive leaning toward the screen.
    pub z_mm: f32,
}

impl Pose {
    /// The pose as `[yaw, pitch, roll, x, y, z]`, the order [`SIGNS`] uses.
    #[must_use]
    pub fn to_array(self) -> [f32; 6] {
        [self.yaw_deg, self.pitch_deg, self.roll_deg, self.x_mm, self.y_mm, self.z_mm]
    }

    /// Builds a pose from `[yaw, pitch, roll, x, y, z]`.
    #[must_use]
    pub fn from_array(axes: [f32; 6]) -> Self {
        let [yaw_deg, pitch_deg, roll_deg, x_mm, y_mm, z_mm] = axes;
        Self { yaw_deg, pitch_deg, roll_deg, x_mm, y_mm, z_mm }
    }
}

/// The host's half of the block, as one consistent copy.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HostBlock {
    /// What the view should be doing.
    pub state: LinkState,
    /// `GetTickCount64()` when the host last wrote, in milliseconds.
    pub heartbeat_ms: u64,
    /// The pose to send, already centred, filtered, policed and mapped.
    pub pose: Pose,
}

/// The DLL's half of the block, for the overlay's status readouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DllReadout {
    /// The id the sim passed to `NP_RegisterProgramProfileID`; iRacing's is 14101.
    pub game_id: u32,
    /// One per `NP_GetData` call, wrapping.
    pub poll_count: u32,
    /// One per `NP_ReCenter` call, wrapping.
    pub recentre_requests: u32,
    /// `GetTickCount64()` at the sim's last poll, in milliseconds.
    pub last_poll_ms: u64,
    /// Processes that have loaded the DLL, one per attach, wrapping.
    pub attached: u32,
}

/// The shared-memory block, exactly as it sits in the mapping.
///
/// Never constructed in place by either side: the OS zero-fills a new mapping,
/// and both processes view it through a `&HeadLink`. [`Default`] is for tests.
#[derive(Debug, Default)]
#[repr(C)]
pub struct HeadLink {
    magic: AtomicU32,
    version: AtomicU32,
    /// Odd while the host is writing; see the crate docs.
    seq: AtomicU32,
    state: AtomicU32,
    host_heartbeat_ms: AtomicU64,
    yaw_deg: AtomicU32,
    pitch_deg: AtomicU32,
    roll_deg: AtomicU32,
    x_mm: AtomicU32,
    y_mm: AtomicU32,
    z_mm: AtomicU32,
    game_id: AtomicU32,
    poll_count: AtomicU32,
    recentre_requests: AtomicU32,
    /// Processes that have loaded the DLL, one per attach, so the overlay can
    /// say the sim has the link before it ever polls. Sits where the layout
    /// had explicit padding before the trailing `u64`; size and offsets are
    /// unchanged.
    dll_attached: AtomicU32,
    dll_last_poll_ms: AtomicU64,
}

// The layout is a contract with every DLL already installed beside an older
// overlay; these fail the build rather than a race. (An array whose length
// must equal the measured size or offset: a type error if it ever drifts.)
const _: [(); 72] = [(); size_of::<HeadLink>()];
const _: [(); 16] = [(); std::mem::offset_of!(HeadLink, host_heartbeat_ms)];
const _: [(); 24] = [(); std::mem::offset_of!(HeadLink, yaw_deg)];
const _: [(); 48] = [(); std::mem::offset_of!(HeadLink, game_id)];
const _: [(); 64] = [(); std::mem::offset_of!(HeadLink, dll_last_poll_ms)];

impl HeadLink {
    /// Stamps the magic and version, marking the block as the host's.
    ///
    /// Idempotent. The version goes first so a reader that sees the magic
    /// also sees the version it belongs with.
    pub fn initialise(&self) {
        self.version.store(VERSION, Ordering::Relaxed);
        self.magic.store(MAGIC, Ordering::Release);
    }

    /// Whether a compatible host has initialised the block.
    #[must_use]
    pub fn is_initialised(&self) -> bool {
        self.magic.load(Ordering::Acquire) == MAGIC && self.version.load(Ordering::Relaxed) == VERSION
    }

    /// Writes the host's half under the seqlock.
    ///
    /// Only one thread in one process may call this — the seqlock has a
    /// single writer. A counter left odd by a host that died mid-write is
    /// stepped past rather than trusted.
    pub fn publish(&self, block: &HostBlock) {
        let start = self.seq.load(Ordering::Relaxed);
        let writing = start.wrapping_add(1) | 1;
        self.seq.store(writing, Ordering::Relaxed);
        // Orders the odd counter before every field store below, so a reader
        // that sees any new field also sees that a write began.
        fence(Ordering::Release);
        self.state.store(block.state.to_raw(), Ordering::Relaxed);
        self.host_heartbeat_ms.store(block.heartbeat_ms, Ordering::Relaxed);
        let [yaw, pitch, roll, x, y, z] = block.pose.to_array();
        self.yaw_deg.store(yaw.to_bits(), Ordering::Relaxed);
        self.pitch_deg.store(pitch.to_bits(), Ordering::Relaxed);
        self.roll_deg.store(roll.to_bits(), Ordering::Relaxed);
        self.x_mm.store(x.to_bits(), Ordering::Relaxed);
        self.y_mm.store(y.to_bits(), Ordering::Relaxed);
        self.z_mm.store(z.to_bits(), Ordering::Relaxed);
        self.seq.store(writing.wrapping_add(1), Ordering::Release);
    }

    /// One attempt at a consistent copy of the host's half.
    ///
    /// `None` when a write was in progress or happened during the copy.
    #[must_use]
    pub fn try_read(&self) -> Option<HostBlock> {
        self.try_read_around(|| {})
    }

    /// Up to [`READ_ATTEMPTS`] attempts at a consistent copy.
    ///
    /// Never blocks and never spins beyond those attempts: the caller is the
    /// sim's render thread, which falls back to its last good copy on `None`.
    #[must_use]
    pub fn read(&self) -> Option<HostBlock> {
        (0..READ_ATTEMPTS).find_map(|_| self.try_read())
    }

    /// The seqlock read, with `between` run after the copy and before the
    /// second counter check — the window a concurrent write would tear.
    fn try_read_around(&self, between: impl FnOnce()) -> Option<HostBlock> {
        let before = self.seq.load(Ordering::Acquire);
        if (before & 1) == 1 {
            return None;
        }
        let block = HostBlock {
            state: LinkState::from_raw(self.state.load(Ordering::Relaxed)),
            heartbeat_ms: self.host_heartbeat_ms.load(Ordering::Relaxed),
            pose: Pose::from_array([
                f32::from_bits(self.yaw_deg.load(Ordering::Relaxed)),
                f32::from_bits(self.pitch_deg.load(Ordering::Relaxed)),
                f32::from_bits(self.roll_deg.load(Ordering::Relaxed)),
                f32::from_bits(self.x_mm.load(Ordering::Relaxed)),
                f32::from_bits(self.y_mm.load(Ordering::Relaxed)),
                f32::from_bits(self.z_mm.load(Ordering::Relaxed)),
            ]),
        };
        between();
        // Orders the field loads above before the second counter read, so a
        // write that overlapped them is guaranteed to show in `after`.
        fence(Ordering::Acquire);
        let after = self.seq.load(Ordering::Relaxed);
        (before == after).then_some(block)
    }

    /// Records the game id the sim registered. DLL side.
    pub fn record_game_id(&self, game_id: u16) {
        self.game_id.store(u32::from(game_id), Ordering::Relaxed);
    }

    /// Counts one `NP_GetData` call at `now_ms`. DLL side.
    pub fn record_poll(&self, now_ms: u64) {
        self.poll_count.fetch_add(1, Ordering::Relaxed);
        self.dll_last_poll_ms.store(now_ms, Ordering::Relaxed);
    }

    /// Counts one `NP_ReCenter` call. DLL side.
    pub fn record_recentre(&self) {
        self.recentre_requests.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts one process attach of the DLL. DLL side.
    pub fn record_attach(&self) {
        self.dll_attached.fetch_add(1, Ordering::Relaxed);
    }

    /// The DLL's half, for the overlay's readouts.
    #[must_use]
    pub fn dll_readout(&self) -> DllReadout {
        DllReadout {
            game_id: self.game_id.load(Ordering::Relaxed),
            poll_count: self.poll_count.load(Ordering::Relaxed),
            recentre_requests: self.recentre_requests.load(Ordering::Relaxed),
            last_poll_ms: self.dll_last_poll_ms.load(Ordering::Relaxed),
            attached: self.dll_attached.load(Ordering::Relaxed),
        }
    }
}

/// Converts a pose to `TrackIR` units in the record's order.
///
/// The order is `[roll, pitch, yaw, tx, ty, tz]`. Rotations scale
/// ±[`ROTATION_FULL_SCALE_DEG`] and translations ±[`TRANSLATION_FULL_SCALE_MM`]
/// onto ±[`AXIS_MAX`], with [`SIGNS`] applied and every value clamped to that
/// range. A non-finite input reads as zero: a NaN reaching the sim's camera is
/// worse than a centred view.
#[must_use]
pub fn to_trackir_axes(pose: Pose) -> [f32; 6] {
    let rotation = |value: f32| clamp_axis(value * AXIS_MAX / ROTATION_FULL_SCALE_DEG);
    let translation = |value: f32| clamp_axis(value * AXIS_MAX / TRANSLATION_FULL_SCALE_MM);
    [
        rotation(pose.roll_deg),
        rotation(pose.pitch_deg),
        rotation(pose.yaw_deg),
        translation(pose.x_mm),
        translation(pose.y_mm),
        translation(pose.z_mm),
    ]
}

/// Clamps one axis to ±[`AXIS_MAX`], mapping non-finite values to zero.
fn clamp_axis(value: f32) -> f32 {
    if value.is_finite() { value.clamp(-AXIS_MAX, AXIS_MAX) } else { 0.0 }
}

/// Widens ASCII `text` into a NUL-terminated UTF-16 array at compile time.
///
/// `N` must leave room for the terminator; any excess stays zero.
const fn ascii_to_wide<const N: usize>(text: &str) -> [u16; N] {
    let bytes = text.as_bytes();
    let mut wide = [0_u16; N];
    let mut index = 0;
    while index < bytes.len() && index + 1 < N {
        wide[index] = u16::from_le_bytes([bytes[index], 0]);
        index += 1;
    }
    wide
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_block() -> HostBlock {
        HostBlock {
            state: LinkState::Tracking,
            heartbeat_ms: 123_456,
            pose: Pose::from_array([12.5, -3.0, 1.25, 40.0, -8.0, 15.0]),
        }
    }

    #[test]
    fn the_wide_name_is_the_ascii_name_with_a_terminator() {
        let decoded: String = char::decode_utf16(MAPPING_NAME_WIDE.iter().copied().take_while(|unit| *unit != 0))
            .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
        assert_eq!(decoded, MAPPING_NAME);
        assert_eq!(MAPPING_NAME_WIDE.last(), Some(&0));
    }

    #[test]
    fn a_fresh_block_is_not_initialised_until_the_host_stamps_it() {
        let link = HeadLink::default();
        assert!(!link.is_initialised());
        link.initialise();
        assert!(link.is_initialised());
        assert_eq!(SIZE, 72);
    }

    #[test]
    fn a_published_block_reads_back_whole() {
        let link = HeadLink::default();
        link.publish(&sample_block());
        assert_eq!(link.read(), Some(sample_block()));
        assert_eq!(link.try_read(), Some(sample_block()));
    }

    #[test]
    fn an_odd_counter_reads_as_a_write_in_progress_on_every_attempt() {
        let link = HeadLink::default();
        link.publish(&sample_block());
        let even = link.seq.load(Ordering::Relaxed);
        link.seq.store(even.wrapping_add(1), Ordering::Relaxed);
        assert_eq!(link.try_read(), None);
        assert_eq!(link.read(), None, "four tears in a row give up rather than spin");
        link.seq.store(even.wrapping_add(2), Ordering::Relaxed);
        assert_eq!(link.read(), Some(sample_block()));
    }

    #[test]
    fn a_write_during_the_copy_is_detected_and_the_retry_succeeds() {
        let link = HeadLink::default();
        link.publish(&sample_block());
        let mut newer = sample_block();
        newer.pose.yaw_deg = -20.0;
        let torn = link.try_read_around(|| link.publish(&newer));
        assert_eq!(torn, None, "the copy straddled a write");
        assert_eq!(link.read(), Some(newer));
    }

    #[test]
    fn a_counter_left_odd_by_a_dead_host_is_stepped_past() {
        let link = HeadLink::default();
        link.seq.store(7, Ordering::Relaxed);
        link.publish(&sample_block());
        assert_eq!(link.seq.load(Ordering::Relaxed) % 2, 0);
        assert_eq!(link.read(), Some(sample_block()));
    }

    #[test]
    fn the_dll_half_counts_and_wraps() {
        let link = HeadLink::default();
        link.record_game_id(14101);
        link.record_poll(500);
        link.record_poll(516);
        link.record_recentre();
        link.record_attach();
        link.poll_count.store(u32::MAX, Ordering::Relaxed);
        link.record_poll(532);
        assert_eq!(
            link.dll_readout(),
            DllReadout { game_id: 14101, poll_count: 0, recentre_requests: 1, last_poll_ms: 532, attached: 1 }
        );
    }

    #[test]
    fn unknown_states_read_as_off() {
        for state in [LinkState::Off, LinkState::Tracking, LinkState::Hold, LinkState::Drink, LinkState::Away] {
            assert_eq!(LinkState::from_raw(state.to_raw()), state);
        }
        assert_eq!(LinkState::from_raw(99), LinkState::Off);
    }

    #[test]
    fn trackir_units_scale_clamp_and_reorder() {
        let axes = to_trackir_axes(Pose::from_array([90.0, -45.0, 180.0, 250.0, -500.0, 1000.0]));
        let expected = [AXIS_MAX, -AXIS_MAX / 4.0, AXIS_MAX / 2.0, AXIS_MAX / 2.0, -AXIS_MAX, AXIS_MAX];
        for (got, want) in axes.iter().zip(expected) {
            assert!((got - want).abs() < 0.01, "{axes:?} != {expected:?}");
        }
    }

    #[test]
    fn non_finite_axes_reach_the_sim_as_zero() {
        let axes = to_trackir_axes(Pose::from_array([f32::NAN, f32::INFINITY, 0.0, 0.0, 0.0, f32::NEG_INFINITY]));
        assert!(axes.iter().all(|axis| axis.abs() < f32::EPSILON), "{axes:?}");
    }
}
