// Rust guideline compliant 2026-02-16

//! `NPClient64.dll`: the `TrackIR` client iRacing loads, fed by Race Overlay.
//!
//! iRacing reads the `NaturalPoint` registry value `NPClient Location`, loads
//! `NPClient64.dll` from that folder, and calls the `NP_*` exports below —
//! `NP_GetData` once per rendered frame. Race Overlay points the value at its
//! own folder, so the sim loads this DLL through its own, sanctioned code
//! path; nothing is injected. The pose comes from the overlay through the
//! shared memory `head_link` defines: this DLL maps it (creating it if the sim
//! started first), reads the host's half under the seqlock, converts it to
//! `TrackIR` units, and writes the record the sim asked for. It also counts the
//! sim's polls and recentre requests into the DLL's half, which is how the
//! overlay knows the sim is listening.
//!
//! # Rules for code that runs inside the sim
//!
//! Every export runs on one of iRacing's threads, `NP_GetData` on its render
//! thread, so: no allocation after the first call (the one-time read of
//! `RACE_HEADLINK_DEBUG` is the only one), no locks, no file I/O, no logging
//! unless that variable is `1` — and then only `OutputDebugStringW`, for a few
//! one-off events — and no panics. Nothing here unwraps or indexes out of a
//! computed range, and the workspace's release profile aborts rather than
//! unwind should the impossible happen. A typical `NP_GetData` is a handful of
//! atomic loads, a 68-byte checksum and a copy: well under a microsecond.
//!
//! # When there is no data
//!
//! The record says "disabled" — status 1, zero axes — whenever the mapping
//! cannot be opened (retried at most once a second), the host has not
//! initialised it, the host's heartbeat is more than a second old, or the host
//! says tracking is off. The sim then keeps its own view, which is what it
//! does with no tracker at all.

// The crate must be named `NPClient64` and its exports `NP_*`: those are the
// names the sim looks up. `allow` rather than `expect`, because the test
// harness build of this crate is an executable, for which rustc skips the
// crate-name check and the expectation would go unfulfilled.
#![allow(non_snake_case, reason = "the DLL and export names are fixed by the TrackIR interface")]

mod protocol;

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};

use head_link::{HeadLink, HostBlock, LinkState, Pose};
use windows::Win32::Foundation::{CloseHandle, HMODULE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::core::{BOOL, PCWSTR};

/// How long to wait after a failed attempt before trying to open the mapping
/// again, in milliseconds.
///
/// `NP_GetData` runs every frame; a failing `CreateFileMappingW` sixty times
/// a second would be pure waste on the sim's render thread, and a second is
/// far below how long anyone waits for head tracking to come back.
const OPEN_RETRY_MS: u64 = 1000;

/// How old the host's heartbeat may be and still count as live, in
/// milliseconds.
///
/// The host writes every camera frame and re-stamps at least every 250 ms
/// while frames are not arriving, so a second without a stamp means the
/// overlay has stopped or hung — the view goes back to the sim's own.
const FRESH_WINDOW_MS: u64 = 1000;

/// The game id stored before the sim has registered one.
///
/// `TrackIR` ids are 16-bit, so this can never collide with a real one.
const NO_GAME: u32 = u32::MAX;

/// The mapped shared memory, once open; null until then.
///
/// Never unmapped: the view keeps the named object alive across overlay
/// restarts — the overlay reopens the same memory — and process exit releases
/// it with everything else.
static VIEW: AtomicPtr<HeadLink> = AtomicPtr::new(std::ptr::null_mut());

/// The earliest tick at which the next open attempt may be made.
static NEXT_OPEN_MS: AtomicU64 = AtomicU64::new(0);

/// The record's running frame counter.
static FRAME: AtomicU16 = AtomicU16::new(0);

/// The id the sim registered, kept here as well so a mapping opened after
/// registration still learns it.
static GAME_ID: AtomicU32 = AtomicU32::new(NO_GAME);

/// The last consistent host copy, reused when four reads in a row tear.
static LAST_STATE: AtomicU32 = AtomicU32::new(0);
static LAST_HEARTBEAT_MS: AtomicU64 = AtomicU64::new(0);
static LAST_POSE: [AtomicU32; 6] = [const { AtomicU32::new(0) }; 6];

/// Whether debug output is on: unknown until the first export runs.
static DEBUG: AtomicU8 = AtomicU8::new(DEBUG_UNKNOWN);
const DEBUG_UNKNOWN: u8 = 0;
const DEBUG_OFF: u8 = 1;
const DEBUG_ON: u8 = 2;

/// Whether the first poll has been logged, so it is logged once.
static FIRST_POLL_SEEN: AtomicBool = AtomicBool::new(false);

/// Fills the record the sim reads every frame.
///
/// Returns the record's status: 0 with live data, 1 without.
///
/// # Safety
///
/// `data` must be null or valid for writes of 68 bytes — the sim's own
/// `tir_data` struct. A null pointer is ignored.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "system" fn NP_GetData(data: *mut [u8; protocol::RECORD_SIZE]) -> i32 {
    prime_debug();
    let now_ms = tick();
    let frame = FRAME.fetch_add(1, Ordering::Relaxed).wrapping_add(1).cast_signed();
    let live = open_view(now_ms).and_then(|link| {
        link.record_poll(now_ms);
        if !FIRST_POLL_SEEN.swap(true, Ordering::Relaxed) {
            log("first poll", None);
        }
        live_block(link, now_ms)
    });
    let (status, axes) = match live {
        Some(block) => (protocol::STATUS_OK, head_link::to_trackir_axes(block.pose)),
        None => (protocol::STATUS_DISABLED, [0.0; 6]),
    };
    let bytes = protocol::record(status, frame, axes, protocol::key_for(GAME_ID.load(Ordering::Relaxed)));
    if !data.is_null() {
        // SAFETY: the caller guarantees `data` is valid for writes of the
        // whole record, and a byte array has alignment 1.
        unsafe { data.write(bytes) };
    }
    i32::from(status)
}

/// Writes the two signature strings the sim checks the client against.
///
/// Returns 0, or 1 if `signature` is null.
///
/// # Safety
///
/// `signature` must be null or valid for writes of 400 bytes — the sim's
/// `tir_signature` struct of two 200-byte strings.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "system" fn NP_GetSignature(signature: *mut [u8; protocol::SIGNATURE_SIZE]) -> i32 {
    prime_debug();
    if signature.is_null() {
        return 1;
    }
    // SAFETY: the caller guarantees `signature` is valid for writes of the
    // whole struct, and a byte array has alignment 1.
    unsafe { signature.write(protocol::signature()) };
    0
}

/// Reports the `TrackIR` interface version, 5.0.
///
/// Returns 0, or 1 if `version` is null.
///
/// # Safety
///
/// `version` must be null or valid for writes of a `u16`.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "system" fn NP_QueryVersion(version: *mut u16) -> i32 {
    prime_debug();
    if version.is_null() {
        return 1;
    }
    // SAFETY: the caller guarantees `version` is valid for writes of a
    // `u16`; `write_unaligned` asks nothing of its alignment.
    unsafe { version.write_unaligned(protocol::INTERFACE_VERSION) };
    0
}

/// Records the title's id — 14101 for iRacing — for the overlay to show.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NP_RegisterProgramProfileID(game_id: u16) -> i32 {
    prime_debug();
    GAME_ID.store(u32::from(game_id), Ordering::Relaxed);
    if let Some(link) = open_view(tick()) {
        link.record_game_id(game_id);
    }
    log("registered game ", Some(u64::from(game_id)));
    0
}

/// Counts a recentre request from the sim's own recentre control.
///
/// The overlay watches the counter and recentres on its side; there is no
/// centre to reset in here.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NP_ReCenter() -> i32 {
    prime_debug();
    if let Some(link) = open_view(tick()) {
        link.record_recentre();
    }
    log("recentre", None);
    0
}

/// Accepted and ignored: the sim's window is not needed to deliver data.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NP_RegisterWindowHandle(_window: *mut c_void) -> i32 {
    0
}

/// Accepted and ignored.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NP_UnregisterWindowHandle() -> i32 {
    0
}

/// Accepted and ignored: every axis is always sent.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NP_RequestData(_request: u16) -> i32 {
    0
}

/// Accepted and ignored: there is no `TrackIR` cursor to drive.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NP_StartCursor() -> i32 {
    0
}

/// Accepted and ignored.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NP_StopCursor() -> i32 {
    0
}

/// Accepted and ignored: data flows whenever the overlay is tracking.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NP_StartDataTransmission() -> i32 {
    0
}

/// Accepted and ignored.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NP_StopDataTransmission() -> i32 {
    0
}

/// Accepted and ignored: the client has no tunable parameters.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NP_GetParameter(_parameter: i32, _value: i32) -> i32 {
    0
}

/// Accepted and ignored.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NP_SetParameter(_parameter: i32, _value: i32) -> i32 {
    0
}

/// A private `TrackIR` stub, exported because opentrack's client exports it.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NPPriv_ClientNotify() -> i32 {
    0
}

/// A private `TrackIR` stub.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NPPriv_GetLastError() -> i32 {
    0
}

/// A private `TrackIR` stub.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NPPriv_SetData() -> i32 {
    0
}

/// A private `TrackIR` stub.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NPPriv_SetLastError() -> i32 {
    0
}

/// A private `TrackIR` stub.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NPPriv_SetParameter() -> i32 {
    0
}

/// A private `TrackIR` stub.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NPPriv_SetSignature() -> i32 {
    0
}

/// A private `TrackIR` stub.
#[unsafe(no_mangle)]
#[must_use]
pub extern "system" fn NPPriv_SetVersion() -> i32 {
    0
}

/// `GetTickCount64()`: the clock the host stamps its heartbeat with.
fn tick() -> u64 {
    // SAFETY: takes no arguments and reads a system counter.
    unsafe { GetTickCount64() }
}

/// The shared memory, opening (or creating) it if it is not open yet.
///
/// `None` while it cannot be opened; attempts are spaced [`OPEN_RETRY_MS`]
/// apart so a failure costs nothing on the frames in between.
fn open_view(now_ms: u64) -> Option<&'static HeadLink> {
    let existing = VIEW.load(Ordering::Acquire);
    if !existing.is_null() {
        // SAFETY: a non-null `VIEW` was mapped by `map_view` with at least
        // `head_link::SIZE` bytes, page-aligned, and is never unmapped, so it
        // is valid for the rest of the process. `HeadLink` is all atomics, so
        // sharing it with the overlay's process is sound.
        return Some(unsafe { &*existing });
    }
    if now_ms < NEXT_OPEN_MS.load(Ordering::Relaxed) {
        return None;
    }
    NEXT_OPEN_MS.store(now_ms.saturating_add(OPEN_RETRY_MS), Ordering::Relaxed);
    let mapped = map_view()?;
    let link = match VIEW.compare_exchange(std::ptr::null_mut(), mapped, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            log("mapping open", None);
            mapped
        }
        Err(winner) => {
            // Another thread of the sim opened it first; keep theirs.
            // SAFETY: `mapped` came from `MapViewOfFile` just now and was
            // never published, so nothing else refers to it.
            let _ = unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: mapped.cast::<c_void>() }) };
            winner
        }
    };
    // SAFETY: as for `existing` above — `link` is a published, never-unmapped
    // view of at least `head_link::SIZE` bytes.
    let link = unsafe { &*link };
    let game_id = GAME_ID.load(Ordering::Relaxed);
    if let Ok(game_id) = u16::try_from(game_id) {
        link.record_game_id(game_id);
    }
    Some(link)
}

/// Creates or opens the named mapping and maps a view of it.
///
/// The section handle is deliberately kept open for the life of the process.
/// A named section loses its name the moment its last handle closes, even
/// while a view keeps the memory alive, and the overlay can only find it by
/// name; closing it here made every create look absent from outside
/// (2026-10-10). The view holds the memory, the handle holds the name.
fn map_view() -> Option<*mut HeadLink> {
    let size = u32::try_from(head_link::SIZE).ok()?;
    let name = head_link::MAPPING_NAME_WIDE;
    // SAFETY: a pagefile-backed section (`INVALID_HANDLE_VALUE`) with default
    // security; `name` is a NUL-terminated wide string that outlives the call.
    let mapping =
        unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size, PCWSTR(name.as_ptr())) }
            .ok()?;
    // SAFETY: `mapping` is a live section of at least `head_link::SIZE` bytes
    // (an existing one created smaller makes this fail, not misbehave).
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, head_link::SIZE) };
    let pointer = view.Value.cast::<HeadLink>();
    if pointer.is_null() {
        // SAFETY: `mapping` came from `CreateFileMappingW` above and, with no
        // view on it, is closed exactly once.
        let _ = unsafe { CloseHandle(mapping) };
        return None;
    }
    Some(pointer)
}

/// The host's block if it is live: initialised, fresh and not off.
///
/// A torn read falls back to the last consistent copy, which is then judged
/// on its own heartbeat like any other.
fn live_block(link: &HeadLink, now_ms: u64) -> Option<HostBlock> {
    if !link.is_initialised() {
        return None;
    }
    let block = match link.read() {
        Some(block) => {
            remember(&block);
            block
        }
        None => last_good(),
    };
    let fresh = now_ms.abs_diff(block.heartbeat_ms) <= FRESH_WINDOW_MS;
    (fresh && block.state != LinkState::Off).then_some(block)
}

/// Stores a consistent copy for [`last_good`].
fn remember(block: &HostBlock) {
    LAST_STATE.store(block.state.to_raw(), Ordering::Relaxed);
    LAST_HEARTBEAT_MS.store(block.heartbeat_ms, Ordering::Relaxed);
    for (slot, value) in LAST_POSE.iter().zip(block.pose.to_array()) {
        slot.store(value.to_bits(), Ordering::Relaxed);
    }
}

/// The last consistent copy [`remember`] stored; all zeros (off) before one.
fn last_good() -> HostBlock {
    let mut axes = [0.0_f32; 6];
    for (axis, slot) in axes.iter_mut().zip(&LAST_POSE) {
        *axis = f32::from_bits(slot.load(Ordering::Relaxed));
    }
    HostBlock {
        state: LinkState::from_raw(LAST_STATE.load(Ordering::Relaxed)),
        heartbeat_ms: LAST_HEARTBEAT_MS.load(Ordering::Relaxed),
        pose: Pose::from_array(axes),
    }
}

/// Windows calls this as the sim loads and unloads the DLL.
///
/// On load the mapping is opened straight away and the attach counted, so the
/// overlay can tell "iRacing has loaded the link" from "iRacing has not asked
/// for a pose yet" — the difference between an anti-cheat refusing the DLL
/// and the sim simply not polling. Only kernel32 calls are made, which is what
/// the loader lock allows.
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(_instance: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    /// `DLL_PROCESS_ATTACH` as `winnt.h` defines it, spelled out rather than
    /// pulling in a crate feature for one number.
    const PROCESS_ATTACH: u32 = 1;
    if reason == PROCESS_ATTACH {
        prime_debug();
        // SAFETY: `GetTickCount64` reads a kernel counter; no preconditions.
        let now_ms = unsafe { GetTickCount64() };
        if let Some(link) = open_view(now_ms) {
            link.record_attach();
            log("attached", None);
        }
    }
    BOOL(1)
}

/// Settles whether debug output is on, on the first call of any export.
///
/// The environment read is the one allocation this DLL makes; doing it at
/// the first export, whichever that is, keeps every later call free of it.
fn prime_debug() {
    if DEBUG.load(Ordering::Relaxed) != DEBUG_UNKNOWN {
        return;
    }
    let on = std::env::var_os("RACE_HEADLINK_DEBUG").is_some_and(|value| value == "1");
    DEBUG.store(if on { DEBUG_ON } else { DEBUG_OFF }, Ordering::Relaxed);
}

/// Sends one line to the debugger when `RACE_HEADLINK_DEBUG=1`.
///
/// Built in a stack buffer: no allocation, and a message too long for it is
/// cut rather than refused. Only for one-off events, never per frame.
fn log(message: &str, value: Option<u64>) {
    if DEBUG.load(Ordering::Relaxed) != DEBUG_ON {
        return;
    }
    let mut line = WideLine::default();
    line.push_str("RaceOverlay NPClient64: ");
    line.push_str(message);
    if let Some(value) = value {
        line.push_number(value);
    }
    line.push_str("\n");
    // SAFETY: `WideLine` always keeps its last unit NUL, so the pointer is a
    // NUL-terminated wide string that outlives the call.
    unsafe { OutputDebugStringW(PCWSTR(line.units.as_ptr())) };
}

/// A fixed, NUL-terminated UTF-16 line for [`log`].
#[derive(Debug)]
struct WideLine {
    units: [u16; 128],
    length: usize,
}

impl Default for WideLine {
    fn default() -> Self {
        Self { units: [0; 128], length: 0 }
    }
}

impl WideLine {
    /// Appends `text`, stopping one unit short of the end for the terminator.
    fn push_str(&mut self, text: &str) {
        for unit in text.encode_utf16() {
            if self.length + 1 >= self.units.len() {
                return;
            }
            if let Some(slot) = self.units.get_mut(self.length) {
                *slot = unit;
                self.length += 1;
            }
        }
    }

    /// Appends `value` in decimal.
    fn push_number(&mut self, mut value: u64) {
        let mut digits = [0_u8; 20];
        let mut count = 0;
        loop {
            if let Some(slot) = digits.get_mut(count) {
                *slot = b'0' + (value % 10).to_le_bytes()[0];
                count += 1;
            }
            value /= 10;
            if value == 0 || count == digits.len() {
                break;
            }
        }
        let mut text = [0_u8; 20];
        for (target, digit) in text.iter_mut().zip(digits.iter().take(count).rev()) {
            *target = *digit;
        }
        if let Some(Ok(text)) = text.get(..count).map(std::str::from_utf8) {
            self.push_str(text);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_open_view_is_findable_by_name_from_outside() {
        let _link = super::open_view(super::tick()).expect("the mapping opens");
        // SAFETY: `MAPPING_NAME_WIDE` is NUL-terminated and outlives the call.
        let found = unsafe {
            windows::Win32::System::Memory::OpenFileMappingW(
                windows::Win32::System::Memory::FILE_MAP_ALL_ACCESS.0,
                false,
                windows::core::PCWSTR(head_link::MAPPING_NAME_WIDE.as_ptr()),
            )
        };
        let handle = found.expect("the section keeps its name while the view lives");
        // SAFETY: a handle this test opened and closes exactly once.
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
    }

    use super::*;

    fn tracking_at(heartbeat_ms: u64) -> HostBlock {
        HostBlock { state: LinkState::Tracking, heartbeat_ms, pose: Pose::from_array([10.0, 0.0, 0.0, 0.0, 0.0, 0.0]) }
    }

    #[test]
    fn an_uninitialised_block_is_not_live() {
        let link = HeadLink::default();
        link.publish(&tracking_at(1000));
        assert_eq!(live_block(&link, 1000), None, "no magic yet");
        link.initialise();
        assert_eq!(live_block(&link, 1000), Some(tracking_at(1000)));
    }

    #[test]
    fn a_stale_heartbeat_or_an_off_host_is_not_live() {
        let link = HeadLink::default();
        link.initialise();
        link.publish(&tracking_at(1000));
        assert!(live_block(&link, 2000).is_some(), "exactly a second old still counts");
        assert_eq!(live_block(&link, 2001), None, "older than a second does not");
        link.publish(&HostBlock { state: LinkState::Off, ..tracking_at(2001) });
        assert_eq!(live_block(&link, 2001), None);
    }

    #[test]
    fn numbers_are_written_in_decimal() {
        let mut line = WideLine::default();
        line.push_str("game ");
        line.push_number(14101);
        let text = String::from_utf16_lossy(&line.units[..line.length]);
        assert_eq!(text, "game 14101");
        let mut zero = WideLine::default();
        zero.push_number(0);
        assert_eq!(String::from_utf16_lossy(&zero.units[..zero.length]), "0");
    }

    #[test]
    fn a_long_line_is_cut_and_stays_terminated() {
        let mut line = WideLine::default();
        line.push_str(&"x".repeat(500));
        assert_eq!(line.length, line.units.len() - 1);
        assert_eq!(line.units.last(), Some(&0));
    }
}
