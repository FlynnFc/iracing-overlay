# Head tracking from a webcam

Webcam head tracking for iRacing, built into Race Overlay: look into a corner
with a small turn of the head, lean to see past the A-pillar, and have the view
**stay put** when the driver does something that is not looking — takes a
drink, glances at a button box, leans out of the seat. No TrackIR hardware, no
opentrack, no second app.

This is the design. Decisions are made, defaults are chosen, and every input
that can be missing has a stated behaviour. Phases are ordered so that the
riskiest unknown is retired first and each phase ships something usable.

## What was verified before writing this

Everything below was checked on this machine on 2026-10-10, not recalled.

| Fact | How it was established |
| --- | --- |
| iRacing takes head tracking **only** through the TrackIR client interface | `iRacingSim64DX11.exe` (297 MB, 2026-10-06 build) contains `NaturalPoint\NATURALPOINT\NPClient Location`, `NPClient64.dll` and exactly these imports: `NP_GetData NP_GetSignature NP_QueryVersion NP_ReCenter NP_RegisterProgramProfileID NP_RegisterWindowHandle NP_RequestData NP_StartCursor NP_StartDataTransmission NP_StopCursor NP_StopDataTransmission NP_UnregisterWindowHandle`. No `FT_SharedMem` (FreeTrack) string, no `TrackIR.exe` string, no Tobii string. |
| No in-sim option is needed | `Documents\iRacing\app.ini`, `core.ini`, `camera.ini`, `controls.cfg` contain no TrackIR/head-tracking key. Beam Eye Tracker's iRacing page says "No change required in iRacing settings"; only a sim relaunch after first install, because the registry is read at sim start. |
| iRacing now ships **Easy Anti-Cheat** | `E:\Iracing\iRacing\EasyAntiCheat\Settings.json` names `iRacingSim64DX11.exe`; the sim binary references `easyanticheat_x64.dll` and `EAC_KICK_DQ`. Beam (a commercial product) ships an NPClient64.dll adapted from opentrack's and documents iRacing support in 2026, so a sim-loaded TrackIR client DLL is tolerated today. This is still the first thing Phase 1 proves. |
| TrackIR game ID for iRacing is **14101** and the data is **not encrypted** | opentrack's `settings/facetracknoir supported games.csv` row `192;iRacing;FreeTrack20;V160;V;vn88holden ;14101;00C0103AF1AA730A236900`; `csv/csv.cpp` line 93 zeroes the key table for every `V160` row, and `contrib/npclient/npclient.c` only applies its `enhance()` obfuscation when the table is non-zero. The checksum is still computed. |
| The exact client protocol | `contrib/npclient/npclient.c` (opentrack, master): struct layout, signature strings, scaling, checksum, status codes. Local copies at `C:\Users\masta\AppData\Local\Temp\npclient.c` and `csv.cpp`. |
| No tracker software is installed, no NaturalPoint registry key exists | `reg query HKCU\Software\NaturalPoint` — not found; no opentrack/AITrack/TrackIR/Tobii/Eyeware directories under Program Files. We start from a clean registry. |
| Flynn's camera is a **UGREEN Camera** (USB, with a microphone) | `Get-PnpDevice`; status *Unknown* at the time of writing, i.e. not currently enumerated — probably unplugged. Its formats and frame rates are unknown until it is plugged in. |
| Camera capture needs **no new crate** | `windows` 0.62.2 (already a dependency) has `Media_Capture`, `Media_Capture_Frames`, `Media_MediaProperties`, `Graphics_Imaging`, `Devices_Enumeration`, `Foundation_Collections`, `Storage_Streams`, `Win32_System_WinRT`, `Win32_System_Registry`, `Win32_System_Memory`. |
| Inference crate candidates | `tract-onnx` 0.23.8 (pure Rust, static, no DLL); `ort` 2.0.0-rc.13 (ONNX Runtime 1.28; rc.11 is already in the local cargo cache from another project). |
| Models | OpenSeeFace (emilianavt), **BSD 2-clause** for code *and* models: `mnv3_detection_opt.onnx` (224×224 in), `lm_model{0..4}_opt.onnx` (224×224 in, 66 landmarks, `[1,198,28,28]` out: 66 heatmaps + 66 x-offsets + 66 y-offsets), with a 70-point 3D face model and a 21-point contour subset for PnP in `tracker.py`. Model 0 is fastest, 3 the default and most accurate. AITrack is built on the same landmark model. |

## The load-bearing decisions

1. **Speak TrackIR to the sim.** We ship our own `NPClient64.dll`, point the
   NaturalPoint registry value at it, and iRacing loads it exactly as it would
   NaturalPoint's. There is no other route in: the sim has no FreeTrack, no
   UDP, no file input. The DLL is loaded *by the sim's own code path*, which is
   the sanctioned TrackIR SDK mechanism — nothing is injected.
2. **Our own shared memory, not FreeTrack's.** The DLL reads a mapping we
   define (`Local\RaceOverlayHeadLink`), not `FT_SharedMem`. We are not an
   opentrack output; coupling to its layout buys nothing and inherits its 16 ms
   mutex wait on the sim's render thread. Ours is a seqlock: a reader never
   blocks.
3. **Landmarks + PnP, not a direct pose regressor.** OpenSeeFace's landmark
   model gives a *per-point confidence*, and that confidence collapsing over
   the mouth while the eyes stay confident is the drink/hand-at-face signal.
   A pose-only network (opentrack's `neuralnet` tracker) cannot tell "mouth
   covered" from "turned away". Kept in reserve if PnP jitter disappoints.
4. **Capture with Windows Media Foundation through WinRT `MediaCapture`.**
   The OS decodes MJPEG/NV12 to BGRA8 for us and `SharedReadOnly` mode lets
   the camera be shared with OBS/Discord. No `nokhwa`, no `opencv`.
5. **Pure-Rust inference by default, measured first.** `tract-onnx` keeps the
   product a single signed exe. Phase 0 measures it; if the landmark model
   costs more than the budget below, `ort` is the fallback (static link if
   its prebuilt Windows binaries allow it, else `onnxruntime.dll` beside the
   exe — a shipping change Flynn must sign off on).
6. **The overlay owns the mapping.** iRacing applies TrackIR data raw: no
   curves, no deadzone, no smoothing of its own. Deadzone, gain, limits,
   response shape and smoothing all live here, with defaults that need no
   tuning for a single-screen cockpit.
7. **Attention is a state, and every state says what the view does.** Four
   states — `Tracking`, `Hold`, `Drink`, `Away` — each with an entry rule,
   an exit rule with hysteresis, and an explicit output policy (follow,
   freeze, ease to centre). No state ever lets the view jump.

## Architecture

```
 UGREEN webcam ──► capture thread (WinRT MediaFrameReader, BGRA8, latest-wins slot)
                        │
                        ▼
                 tracker thread (BELOW_NORMAL priority, not EcoQoS)
                   detect (when lost) ─► crop ─► landmarks (66 + conf) ─► PnP (6DoF)
                     ─► centre offset ─► One Euro filter ─► attention state machine
                     ─► per-axis mapping ─► shared memory (seqlock)   ─► status to UI
                                                   │
                                                   ▼
                 iRacingSim64DX11.exe ─loads─► NPClient64.dll ─reads─► tir_data per frame
```

Code layout (new):

| Path | Contents |
| --- | --- |
| `crates/head-link/` | rlib, **no dependencies**: the `#[repr(C)]` shared-memory layout, its magic/version, the seqlock read/write helpers, TrackIR unit constants. Used by both sides so they cannot drift. |
| `crates/npclient/` | cdylib named `NPClient64` → `NPClient64.dll`. The TrackIR client. |
| `src/bin/race-overlay/head/mod.rs` | `HeadTracker::spawn(config) -> HeadHandle`; `HeadHandle::{status, recentre, set_config, preview_frame}`. |
| `head/capture.rs` | camera enumeration, format choice, frame reader, reacquire loop. |
| `head/model.rs` | tract sessions, preprocessing, heatmap decoding, detection decoding. |
| `head/pose.rs` | 3D face model constants, Gauss–Newton PnP, Euler extraction. |
| `head/filter.rs` | One Euro filter (hand-rolled, ~40 lines; no crate). |
| `head/state.rs` | the attention state machine — pure, no I/O, unit-tested on scripted sequences. |
| `head/mapping.rs` | centre, deadzone, expo curve, gain, clamp — pure, unit-tested. |
| `head/link.rs` | shared-memory writer, registry install/verify/restore, "is the sim polling" readout. |
| `ui/head_status.rs` | the status chip panel. |
| `assets/models/` | `mnv3_detection_opt.onnx`, `lm_model0_opt.onnx`, `lm_model3_opt.onnx`, `LICENSE-OpenSeeFace.txt`. |

The root `Cargo.toml` becomes a workspace root (it stays the `race-tools`
package) with `members = ["crates/head-link", "crates/npclient"]`. The lint
block moves to `[workspace.lints]` and each member sets `lints.workspace = true`
so the DLL is held to the same bar. `cargo build --release` at the root must
produce both `race-overlay.exe` and `NPClient64.dll` in `target/release/`.

## The link: `NPClient64.dll` and the shared memory

### What the DLL must do

Export, `extern "system"`, undecorated (x64 has no decoration), every function
iRacing imports plus the harmless `NPPriv_*` stubs opentrack also exports:

| Export | Behaviour |
| --- | --- |
| `NP_QueryVersion(*mut u16)` | writes `0x0500`, returns 0 |
| `NP_GetSignature(*mut TirSignature)` | fills the 200+200 byte signature; returns 0 |
| `NP_RegisterProgramProfileID(u16)` | stores the id in shm `game_id` (expect **14101**); returns 0 |
| `NP_ReCenter()` | increments shm `recentre_requests`; returns 0 |
| `NP_GetData(*mut TirData)` | the hot path, below |
| `NP_RegisterWindowHandle`, `NP_UnregisterWindowHandle`, `NP_RequestData`, `NP_StartCursor`, `NP_StopCursor`, `NP_StartDataTransmission`, `NP_StopDataTransmission`, `NP_GetParameter`, `NP_SetParameter`, `NPPriv_*` | return 0 |

`TirData` is 68 bytes, `#[repr(C)]`: `status: i16, frame: i16, cksum: u32,
roll: f32, pitch: f32, yaw: f32, tx: f32, ty: f32, tz: f32, padding: [f32; 9]`.
`TirSignature` is `dll: [u8; 200], app: [u8; 200]`.

The signature strings are XOR-obfuscated in `npclient.c`. **Decode them from
the two tables in that file programmatically** (a tiny build-time or test-time
decode is fine) rather than retyping; the expected plaintexts are
`precise head tracking\n put your head into the game\n now go look around\n\n Copyright EyeControl Technologies`
and
`hardware camera\n software processing data\n track user movement\n\n Copyright EyeControl Technologies`,
NUL-padded to 200 bytes each.

`NP_GetData`, every call (the sim calls it once per rendered frame):

1. If the mapping is not open, try `CreateFileMappingW` (create-or-open) at
   most once per second; on failure write zeros, `status = 1`, return 1.
2. Seqlock-read the host block (retry up to 3 times on a torn read; on a
   fourth tear reuse the last good values).
3. Fresh = `host_heartbeat_ms` within 1000 ms of `GetTickCount64()` and
   `state != Off`. If not fresh: zeros, `status = DISABLED (1)`, return 1.
4. Units: `yaw = yaw_deg * 16383 / 180` (same for pitch, roll);
   `tx = x_mm * 16383 / 500` (same for y, z); clamp each to ±16383.
   Axis signs are a single `SIGNS: [f32; 6]` table in `head-link`, verified
   in the sim in Phase 1 (see acceptance).
5. `frame` = running counter (wraps, as `i16`); `padding` zeroed;
   `cksum = 0` then `cksum = checksum(&bytes[0..68])` using the exact
   routine at `npclient.c:204` (`c = size`; per 4-byte block `c += a0;
   a2 ^= c << 5; a2 <<= 11; c ^= a2; c += c >> 11`; final avalanche
   `c ^= c<<3; c += c>>5; c ^= c<<4; c += c>>17; c ^= c<<25; c += c>>6`),
   on the little-endian bytes of the struct, with `a0`/`a2` read as *signed*
   16-bit values and all arithmetic in wrapping `i32`. 68 is a multiple of 4,
   so the tail cases never run — but port them anyway and test them.
6. No `enhance()` step: iRacing's table is all zeros. Keep the function and
   the table in the code behind the game id so another sim can be added by
   data, but iRacing's entry is `[0; 8]`.
7. Bump `poll_count`, write `dll_last_poll_ms`, `status = OK (0)`, return 0.

Rules for code that runs inside the sim's process: **no allocation after the
first call, no panics across the FFI boundary (`panic = "abort"` plus no
`unwrap`/`expect` in any export), no locks, no file I/O, no logging** except
`OutputDebugStringW` when `RACE_HEADLINK_DEBUG=1` is set in the environment.
Typical `NP_GetData` cost must be under a microsecond.

### Shared memory

Name `Local\RaceOverlayHeadLink`. Either side may create it (`Local\` is the
session namespace, so the sim and the overlay — same user, same session —
see one object; if the sim ever runs elevated it can still open a
medium-integrity object). The DLL may well be first: iRacing can be started
before the overlay, and it keeps a handle so the object survives an overlay
restart.

```
#[repr(C)] struct HeadLink {
    magic: u32,              // b"RHLK"; mismatch → the DLL treats the mapping as absent
    version: u32,            // 1
    seq: u32,                // seqlock; odd while the host is writing
    state: u32,              // 0 Off, 1 Tracking, 2 Hold, 3 Drink, 4 Away
    host_heartbeat_ms: u64,  // GetTickCount64() at the last host write
    yaw_deg: f32, pitch_deg: f32, roll_deg: f32,
    x_mm: f32, y_mm: f32, z_mm: f32,     // after centre, filter, state policy and mapping
    // DLL → host
    game_id: u32,            // from NP_RegisterProgramProfileID
    poll_count: u32,         // +1 per NP_GetData
    recentre_requests: u32,  // +1 per NP_ReCenter
    dll_last_poll_ms: u64,
}
```

Host write: `seq += 1` (odd, Release), fields, `seq += 1` (even, Release).
DLL read: `s1 = seq (Acquire)`; if odd retry; copy; `s2 = seq`; accept iff
`s1 == s2`. The host writes once per tracker frame and, while no camera frame
is arriving, re-stamps the heartbeat every 250 ms so a stalled camera does not
read as a dead host (the state machine, not staleness, decides what the sim
sees).

### Registry

Value `Path` (REG_SZ) under
`HKCU\Software\NaturalPoint\NATURALPOINT\NPClient Location`, set to the
directory containing `NPClient64.dll` with a trailing backslash — the sim
appends the file name. That is `race-overlay.exe`'s own directory; the DLL
ships beside it (the release zip and the signed build both place it there).

- **On enable:** read the existing value; if present and not ours, store it in
  `head.previous_npclient_path` and show it on the settings page ("Replaced
  the TrackIR link that pointed at …"). Write ours.
- **On every overlay start with `head.enabled`:** verify the value is ours;
  if something (a TrackIR install, opentrack) changed it, re-point and record
  the displaced value. If `NPClient64.dll` is missing beside the exe, do not
  touch the registry; show "NPClient64.dll is missing beside race-overlay.exe".
- **On disable:** restore `previous_npclient_path` if the current value is
  ours; otherwise leave it alone. Clear the stored previous value.
- **Sim already running** when the link is installed or repaired: the settings
  page says "Restart iRacing to pick up head tracking" (the sim read the
  registry at start). Detect with the existing process-name check used by
  `focus.rs` and `iracing_process_name`.
- Registry write refused (policy, odd permissions): shown verbatim, tracking
  stays off.

## The tracker

### Capture

`MediaFrameSourceGroup::FindAllAsync` → colour sources. Pick the configured
device id, else the first camera; if the configured one is absent, fall back
to the first and say so in the status ("Using <name>; <configured> not
found"). Format choice, in order of preference, from the source's
`SupportedFormats`:

1. highest frame rate with height in 480..=720 (so `640×480@60` beats
   `1280×720@30`), 2. `1280×720@30`, 3. anything ≥ 30 fps, 4. whatever
   exists. Frame rate matters more than pixels here: at 60–90 cm a face is
   150–250 px wide in a 640-wide frame, far more than the 224 px crop uses.

Open with `ExclusiveControl` to set that format; if that fails (another app
owns the camera), reopen `SharedReadOnly` and accept its current format.
Request `Bgra8` from `CreateFrameReaderAsync` so the OS does MJPEG/NV12
conversion. The reader callback copies the frame into a latest-wins slot and
signals the tracker thread; frames that arrive while a frame is being
processed are dropped, never queued — latency over completeness.

Reacquire: on any capture error or a device-removed event, retry every 2 s,
state `Away` with reason `NoCamera`, chip reads `NO CAMERA`. If camera access
is denied, the message is "Windows is blocking camera access for desktop apps"
with a button that opens `ms-settings:privacy-webcam`.

### Detection and landmarks (port of OpenSeeFace `tracker.py`)

Port, do not reinvent: `detect_faces()`, the crop logic, `landmarks()`
(including its heatmap argmax + `logit`-decoded sub-cell offsets and the
x/y naming swap), `face_3d`, `contour_pts`. Preprocessing is RGB, resize to
224×224, `(x/255 − mean)/std` with ImageNet mean/std, NCHW `f32`.

- Detector runs only when no face is being tracked. While tracking, the next
  crop is the previous landmarks' box expanded 10 % horizontally and 12.5 %
  vertically (OpenSeeFace's numbers).
- Face confidence = mean heatmap peak over the 66 points. Tracked while
  ≥ 0.6; lost below 0.5 (hysteresis). Two faces in frame: keep the one
  overlapping the previous box; on fresh acquisition take the largest.
- Quality presets: **Accurate** = `lm_model3`, **Fast** = `lm_model0`. The
  default is Accurate if Phase 0 measures it within budget, else Fast.
- Landmark layout is iBUG-68 minus the two inner mouth corners: 0–16 jaw,
  17–26 brows, 27–35 nose, 36–47 eyes, 48–65 mouth. Verify by drawing them
  in the preview before trusting any index group below.

### Pose

Gauss–Newton PnP on the 21 contour points against `face_3d` (6 parameters:
rotation vector + translation), warm-started from the previous frame; on
acquisition start from identity rotation and `tz` estimated from the box
width. Weight each point by its confidence (Huber on the residual). Camera
matrix as OpenSeeFace assumes: `f = frame width`, principal point at the
centre, no distortion. Reject the solve (treat as *lost* for this frame) if
the RMS reprojection error exceeds 6 px at 224-crop scale or fewer than 15 of
the 21 points have confidence ≥ 0.3. Euler angles from the rotation matrix
as yaw/pitch/roll in degrees; translation in mm.

Sign convention inside the overlay: yaw positive = head turned to the
driver's **left**, pitch positive = **up**, roll positive = left ear
**down**, x positive = **left**, y positive = **up**, z positive = **toward
the screen**. The DLL's `SIGNS` table converts to whatever the sim wants.

### Filter

One Euro per axis on the centred raw pose, run every frame regardless of
state so re-entry blends from a sane value. `d_cutoff = 1 Hz`,
`beta = 0.03`. `min_cutoff` comes from the **Smoothing** slider (0–100, log
scale 4 Hz → 0.4 Hz); default 45 ≈ 1.4 Hz. No other smoothing anywhere.

## Centre and mapping

`centre` is a 6-vector subtracted from the raw pose. It is set by:

- **auto, on enable:** the median of the first 1 s of `Tracking`;
- **recentre:** a new bind action `Action::RecentreHead` (slug
  `recentre_head`, added to `Action::ALL` so `--bind` and the Controls page
  pick it up), the settings button, and the sim's own `NP_ReCenter` (the DLL
  counter) — all take the current filtered raw pose instantly;
- **drift guard (default on):** while `Tracking`, if the filtered raw pose
  has stayed within ±2° / ±10 mm of some resting offset for 30 s and that
  offset is under 10° / 60 mm, pull `centre` toward it with τ = 60 s. A
  driver who settles into the seat differently mid-stint is recentred
  without noticing; a driver holding a 20° stare into a corner is not.

Per axis: `enabled`, `deadzone`, `gain`, `limit` (input), `cap` (output),
plus one shared `expo` (0–1). With `v = |x| − deadzone` clamped to
`[0, limit − deadzone]` and `u = v / (limit − deadzone)`:

```
shaped = u·(1 − expo) + u²·expo
out    = sign(x) · gain · (limit − deadzone) · shaped, clamped to ±cap
```

Defaults — opinionated, chosen for a single screen, all editable:

| Axis | On | Deadzone | Gain | Limit (in) | Cap (out) | Why |
| --- | --- | --- | --- | --- | --- | --- |
| Yaw | yes | 0.8° | 3.0 | 40° | 120° | a 25° head turn shows the apex and the mirror |
| Pitch | yes | 1.0° | 2.0 | 30° | 60° | dash and far horizon without craning |
| Roll | **no** | 1.0° | 1.0 | 20° | 30° | roll in a cockpit disorients; opt in |
| X (lateral) | yes | 10 mm | 1.0 | 250 mm | 250 mm | lean past the A-pillar |
| Y (vertical) | no | 10 mm | 1.0 | 150 mm | 150 mm | rarely wanted |
| Z (forward) | no | 10 mm | 1.0 | 250 mm | 250 mm | fights FOV; opt in |

`expo` default 0.35. Everything is odd-symmetric, monotonic, continuous at
the deadzone edge, and exactly 0 inside it — all four are unit tests.

## Attention: the four states

Measured each frame (all on the *centred, filtered* pose unless noted):

| Signal | Definition |
| --- | --- |
| `face_conf` | mean landmark confidence (raw) |
| `upper_conf` | mean over brows, eyes, nose bridge (indices 17..=47) |
| `lower_conf` | mean over mouth (48..=65) and chin (5..=11) |
| `lower_occluded` | `lower_conf < 0.35 && upper_conf > 0.55` |
| `looking_away` | `|yaw| > 45°` or `pitch < −25°` or `|x| > 300 mm` or `z < −350 mm` |
| `at_edge` | face box within 4 % of a frame edge, or narrower than 12 % of frame width |
| `lost` | no detection, `face_conf < 0.5`, or PnP rejected |

Timings are in milliseconds so the camera's frame rate does not change the
feel.

| From → To | Enter when | What the sim sees |
| --- | --- | --- |
| Tracking → Hold | `lost` on one frame | last output, unchanged |
| Hold → Tracking | `face_conf ≥ 0.6` for 2 frames | blend to live over 250 ms |
| Hold → Away | 1500 ms in Hold | ease to centre over 400 ms |
| Tracking → Drink | `lower_occluded` for 150 ms | **freeze** at the output from 250 ms *before* onset (500 ms ring buffer — the rising hand already disturbed the solve). After 4 s still in Drink, ease to centre over 1 s. |
| Drink → Tracking | `!lower_occluded` for 200 ms and `face_conf ≥ 0.6` | blend to live over 300 ms |
| Drink → Away | `lost` for 1500 ms | ease to centre over 400 ms |
| Tracking → Away | `looking_away` or `at_edge` for 150 ms | ease to centre over 400 ms, hold centre |
| Away → Tracking | `face_conf ≥ 0.7` for 330 ms **and** `|yaw| < 30°`, `pitch > −15°`, translations under 70 % of their limits | blend to live over 500 ms |

While `Away`, the detector runs at 10 Hz and the landmark model only when it
finds a face — about 3 % of a core. "Drink" is also what a chin-scratch or a
hand over the mouth produces; that is intended, since the wanted behaviour
(hold still) is the same, and the chip simply says `DRINK`. Drink detection
can be switched off; then `lower_occluded` feeds `lost` instead.

A blend is a linear interpolation from the held output to the live output in
*output* space; an ease-to-centre is the same toward zero. Neither is ever
skipped, including when the user toggles the feature on or off (off eases to
centre, then stops writing).

## Settings, chip, tray, binds

**Settings page** `Page::HeadTracking` ("Head Tracking" — "Look into the
corner with a webcam, and keep the view still when you don't."), placed after
Faster Class, with the usual Layout / Content tabs:

- *Content:* Enable; Camera (names from enumeration, "First available");
  Quality (Accurate / Fast); Smoothing slider; the six-axis table; Expo;
  Look-away angle (default 45°); Drink detection (on); Auto-centre drift
  (on); **Recentre** button plus a pointer to the Controls page for the bind;
  **Link** block — registry path, DLL present, `game_id`, "iRacing is
  polling: 142/s" or "iRacing is not polling" or "Restart iRacing to pick up
  head tracking", with a **Repair link** button; **Preview** toggle showing
  the camera frame with the 66 landmarks, the box, the state and the pose,
  at ≤ 15 fps and only while the page is open.
- *Layout:* the chip's position and scale, like every other panel.

**Status chip** — a fifth `Panel::HeadTracking` ("Head Tracking" in the
tray), draggable and saved like the others, shown only while `head.enabled`
and `head.show_status`. One straight-edged block: `HEAD` and the state word
— `TRACKING`, `HOLD`, `DRINK` (amber), `AWAY`, or the error texts
`NO CAMERA`, `NO LINK`, `SIM NOT POLLING`. No slanted geometry.

**Config** `[head]` in `OverlayConfig` with `#[serde(default)]` throughout so
an old settings file loads untouched: `enabled` (false), `camera_id` (""),
`quality`, `smoothing`, `axes`, `expo`, `look_away_yaw`, `drink_detection`,
`auto_centre_drift`, `show_status` (true), `position`, `scale`,
`previous_npclient_path` (`Option<String>`). Saved through the existing
whole-file path — never a per-field save list.

**Diagnostics** (no GUI, print to the attached console like the other
`--dump-*` modes):

- `--head-link-status` — registry value, DLL presence, mapping present,
  `game_id`, polls in the last second, last poll age, `recentre_requests`.
- `--head-sweep=<axis>` — with **no camera**, drives a slow ±20° (or ±100 mm)
  triangle wave on one axis into the link for 30 s. This is how Phase 1 is
  proven in the sim and how each axis sign is settled.
- `--head-dump[=<seconds>]` — runs the full pipeline headless and prints
  fps, per-stage ms, state and pose twice a second. This is what Flynn sends
  when something feels wrong.

## Performance

The tracker thread is set to `THREAD_PRIORITY_BELOW_NORMAL` and is **not**
marked EcoQoS. This is a deliberate exception to `perf.rs`: EcoQoS pushes a
thread to efficiency cores and behind every foreground thread, which for a
latency-bound loop means tens of milliseconds of added, *variable* delay.
Below-normal priority still yields every contended slice to the sim's
normal-priority threads; it just does not volunteer for the slow cores when
the fast ones are free. The capture callback runs on WinRT's thread.

Budget per camera frame (one core), Accurate preset:

| Stage | Budget |
| --- | --- |
| frame copy from the reader | 0.5 ms |
| crop + resize + normalise | 0.5 ms |
| landmark model (224×224) | **≤ 12 ms** — the Phase 0 gate |
| heatmap decode + PnP (warm) | 0.3 ms |
| filter, state, mapping, shm | < 0.1 ms |
| detector (only when lost) | ≤ 8 ms |

Latency to the sim, 30 fps camera: ~33 ms frame + exposure/USB ~25 ms +
pipeline ~14 ms + filter lag ~15 ms ≈ **90 ms**; a 60 fps mode brings it
near 60 ms. Both are usable; neither is TrackIR's 10–20 ms, which is the
honest ceiling of a webcam and why the deadzone and expo exist. Steady CPU
target: ≤ 25 % of one core while `Tracking`, ≤ 3 % while `Away`.

## Edge cases, enumerated

- **No camera plugged in:** feature stays enabled, chip `NO CAMERA`, reacquire
  every 2 s, link heartbeat continues with `Away` output (centre).
- **Camera unplugged mid-race:** as above; the view eases to centre.
- **Camera owned by OBS/Discord:** `SharedReadOnly` fallback; format is theirs.
- **Windows privacy toggle off for desktop apps:** explicit message + button.
- **Sim started before the overlay:** the DLL sees no mapping and returns
  `DISABLED` until the overlay starts; then it works with no sim restart.
- **Overlay restarted mid-session:** the DLL's handle keeps the object; the
  new host opens the same memory; the heartbeat makes it live again.
- **Overlay updated while the sim runs:** `NPClient64.dll` is locked by the
  sim; the update must wait for the sim to exit — note in the manual.
- **Real TrackIR or opentrack installed:** we displace their registry value
  and say so; disable restores it.
- **Antivirus flags `NPClient64.dll`** (Kaspersky did for Beam): it is signed
  with the same certificate as the exe; the manual explains the false
  positive.
- **Two faces:** the overlapping one, never a mid-track switch.
- **Mirrored camera stream, camera mounted off-centre or rolled:** centre
  absorbs offsets; the sign table settles direction; a mirrored stream is
  caught by the Phase 2 direction check.
- **Spectating, in the garage, alt-tabbed, `hide_in_garage`:** tracking and
  the link carry on; the sim ignores TrackIR when it is not drawing a
  cockpit, and hiding panels never pauses tracking.
- **VR:** iRacing ignores TrackIR in VR; the settings page says so.
- **Demo mode, `--screenshot`, licence preview:** head tracking never starts.
- **Toggling enable while driving:** off eases to centre then stops; on
  starts in `Away` and auto-centres on first stable tracking.
- **Settings file from before this feature:** all defaults, feature off.

## Privacy

Frames live only in RAM and only for the current step. Nothing is written to
disk, nothing leaves the machine, and the preview exists only while the
settings page shows it. If team sync ever carries the attention state
(Phase 5, optional) it is the state word and nothing else.

## Testing and acceptance

**Unit (pure, run in CI):** checksum against vectors (compile `npclient.c`'s
`cksum` with the MSVC toolchain that ships beside Rust's linker, or hand-trace
a 4-byte and a 68-byte input, and pin the values); the tail cases of the
checksum; seqlock torn-read retry; mapping curve properties (odd, monotonic,
zero in the deadzone, continuous at its edge, capped); One Euro step and
convergence; the state machine on scripted signal sequences — a 3 s drink, a
glance at the button box, a 2-frame glitch, a 10 s absence and return, a long
drink that eases to centre, drink detection switched off; registry
install/verify/restore with a fake previous value; config round-trip and
loading a pre-feature file.

**Phase 0 measurements** are written into a *Results* section at the bottom
of this file, the way `dash-ocr.md` did it.

**Flynn's in-sim script** (only he can run it; each phase's last line):

1. Phase 1: enable → settings shows the link installed → start iRacing →
   `--head-link-status` shows `game_id 14101` and polling → on track,
   `--head-sweep=yaw`: the view sweeps left-right. Repeat per axis and note
   any reversed direction; the fix is one entry in `SIGNS`.
2. Phase 2: plug in the UGREEN camera → chip `TRACKING` → turn head left:
   view turns left, deadzone absorbs breathing, no jitter at rest →
   recentre on the wheel button works → `--head-dump` reports the frame
   rate and the per-stage times.
3. Phase 3: take a drink: chip `DRINK`, view does not move; look down at the
   wheel: chip `AWAY`, view eases to centre; look back: `TRACKING` within
   half a second; leave the seat and return: same.

## Phases

**Phase 0 — spikes (half a day).** A throwaway bin: load `mnv3_detection`
and `lm_model3`/`lm_model0` with `tract-onnx`, run 200 iterations each on a
real or synthetic 224×224 input, report ms. If `lm_model3` > 12 ms, test
`ort` with its default prebuilt binaries and check whether the exe runs from
an empty directory (static) or needs `onnxruntime.dll`. Separately, open the
camera through WinRT `MediaCapture` in a plain process and print the first
ten frames' timestamps and format. Decide the crate and the default preset;
record the numbers.

**Phase 1 — the link (ships: proof the sim accepts us under EAC).**
`crates/head-link`, `crates/npclient`, workspace, `head/link.rs`, registry
install/verify/restore, `--head-link-status`, `--head-sweep`, release zip and
signing include the DLL. Done when Flynn's script step 1 passes. Needs no
camera; it is first because it is the only part that can fail for reasons we
cannot code around.

**Phase 2 — tracking (ships: usable head tracking).** Capture, models,
PnP, filter, centre, mapping, the `[head]` config, the settings page without
preview, the `RecentreHead` bind, `--head-dump`. Done when script step 2
passes and `--head-dump` shows the budget met.

**Phase 3 — attention (ships: the reason this exists).** The state machine,
the ring-buffer freeze, blends and eases, the drift guard, the status chip
panel (tray, General page, layout tab). Done when script step 3 passes.

**Phase 4 — polish.** Preview with landmarks, quality presets in the UI,
every error path above with its message, manual section, README feature
block (rendered by the overlay itself, per the house rule), `check_config`
line for the link.

**Phase 5 — optional, ask first.** Attention state in team sync so the crew
chief sees `DRINK`/`AWAY`; opentrack's `neuralnet` pose model as an
alternative backend if PnP jitter is the limiting factor; a 32-bit
`NPClient.dll` for other sims.

## Calibrating attention

Flynn asked (2026-10-10) for "a calibration UI for setting how much looking
to the left or right should be considered normal … helping the program detect
the difference between you turning your head to look at the apex and turning
your head to look at someone in the room or drink some water." The defaults
above still need no tuning; calibration is optional and only moves
thresholds. Every transition stays debounced and every change of view still
blends or eases, so a threshold that changes mid-look never makes the view
jump.

**Where.** A **CALIBRATE** section on the Head Tracking page's Content tab,
after CENTRE (recentre first, then calibrate). The thresholds in force are
always stated in words ("Away beyond 45° of turn, 25° down or 300 mm of lean;
back under 30°, 15° and 175 mm. A drink is a lower face under 0.35."). The
live readout and the capture buttons appear only with tracking on and a
centre set; otherwise one line says why. **Reset to defaults** is always
there.

**Live readout** — straight-edged bars in theme colours, no assets, redrawn at
15 fps or better while shown:

- *Turn* and *Lean* are centred bars (left is the driver's left), *Down* runs
  from level to the right. Each spans 1.5× its way out. Inside the way back is
  the racing zone (green), past the way out the away zone (amber), and between
  them a grey band where the state holds — the hysteresis, drawn. Thin marker
  at the way back, amber marker at the way out, a green tick at a captured
  racing look, a white block for the head now.
- *Mouth* (lower-face confidence) with an amber marker at the covered
  threshold, and *Eyes* (upper-face confidence) with a marker at 0.55: a
  mouth under its mark with the eyes over theirs is a drink.

**Look captures.** "This is as far as I look while racing" and "This is me
looking away". A press gives the driver **2 s to get into the look** (someone
looking at a friend cannot see the screen, so no "press while holding"), then
records **1 s** and takes, over the tracked frames, the median of |yaw|,
max(0, −pitch) and |x| — turn, down and lean as magnitudes. A capture needs
at least 5 tracked frames and the face in at least one frame in three. The two
captures are remembered for the session (not saved); each new one replaces its
kind and recomputes, in either order.

**The maths, per axis** (turn, down, lean), with `r` the racing look, `w` the
look away and `gap = w − r`:

- `gap` under the axis's minimum — **8°, 8°, 40 mm** — leaves the axis alone.
- Way out = `round(midpoint(r, w))`, clamped to **15–90°** (turn; the
  Look-away slider's range was widened from 25–90° to match, so the slider
  never clamps a calibrated value), **10–60°** (down), **60–500 mm** (lean);
  if the clamp puts it outside the two looks the axis is left alone.
- Way back = `round(r + gap / 4)`, held at least the machine's minimum
  hysteresis (3°, 20 mm) inside the way out.
- Turn writes `look_away_yaw` and `attention.return_yaw`; down writes
  `look_down`/`return_down`; lean writes `lean_out_mm`/`return_lean_mm`.
  Example: racing 24°, away 52° → "Turning: away beyond 38°; back under 31°."

Only axes the look away actually moved change, so "look at a friend" sets the
turn and "look down at the wheel's buttons" sets looking down, from the same
racing capture. That is also the one thing to tell the driver: show both looks
in the same direction (the page says so).

*Decision — the two-thirds rule is not applied to a calibrated way back.* The
brief asked for the way back "never above the 2/3 rule's result if that is
tighter", but `(3r + w)/4 ≤ (r + w)/3` only when `w ≥ 5r`, so the cap would
override nearly every capture — including the brief's own example, which it
would turn into "back under 25°" — and put the way back *inside* the racing
look: a driver returning from Away at their usual apex look would stay
centred until they turned further in. Separation is guaranteed by the state
machine instead (below). The two-thirds rule still derives every way back
that has not been set.

**Sip capture.** "Take a sip" (disabled while drink detection is off). Rest
is the median lower-face confidence, eyes seen, over the **1 s before the
press** (the driver was looking at the button, mouth clear). The capture
watches up to **10 s**. The dip is the lowest lower-face confidence while the
eyes stay above 0.55; it must be at least 0.12 below rest. Threshold =
`midpoint(rest, dip)` to two decimals, clamped to **0.2–0.6**. The sip is then
replayed against that threshold exactly as the state machine sees it —
covered and eyes seen for 150 ms, a lost frame before the drink restarting
the onset — and the page says "Detected after 165 ms, covered for 2.1 s …".
It ends 0.5 s after the mouth reads clear again, or at 10 s.

**Config.** `[head.attention]`, `#[serde(default)]`, defaults equal to the
state machine's constants so a file from before calibration behaves exactly
as it did (tested: such a file yields `Rules::default()`, the plan's table):

| Field | Default | Meaning |
| --- | --- | --- |
| `return_yaw` | absent | way back from a turn; absent → `min(30°, ⅔ look_away_yaw)` |
| `look_down` | 25 | degrees below straight ahead that are away |
| `return_down` | absent | absent → `min(15°, ⅔ look_down)` |
| `lean_out_mm` | 300 | sideways lean that is away |
| `return_lean_mm` | absent | absent → `min(70 % of the x limit, ⅔ lean_out_mm)` |
| `lean_back_mm` | 350 | sitting back that is away (way back derived, as before) |
| `lower_covered_below` | 0.35 | lower-face confidence under which the mouth is covered |

`look_away_yaw` stays where it is in `[head]`. Absent `return_*` values are
not written. Moving the Look-away slider by hand clears `return_yaw`, so the
way back follows the new angle. Saved through the whole-file path; the
tracker reads the config every step, so a result applies on the next frame.

**State machine.** `Rules` carries every field above; the machine reads them
through `Rules::thresholds`, which clamps each way out to a sane range (10°
floor for rotations, 50–1000 mm for leans, non-numbers fall back to the
plan's), takes each way back as set or derives it, then holds it in
`[gap, way out − gap]` with `gap` 3° or 20 mm — strictly inside the way out
and always reachable from straight ahead — and holds the covered threshold to
0.2–0.6. At the defaults nothing is clamped. A test sweeps seven pathological
settings (zero, negative, NaN, infinite, a way back at or past the way out,
zero and huge translation limits) across turn, down, lean and sit-back,
holding the head at every distance from centre with jitter of 0.4× the gap,
and asserts Away and Tracking never swap more than once.

**Plumbing.** `HeadStatus` gains the upper and lower confidences and
`tracked`; the tracker keeps a 12 s ring of `(time, pose, confidences)` per
camera frame (`HeadHandle::samples_since`). `HeadControl::calibrate` takes the
page's requests; `HeadControl::update`, which runs every frame, moves a
capture on and writes its result, and the app saves it. Captures and their
maths are pure (`head/calibrate.rs`) and unit-tested on synthetic samples.

**Edge cases.**

- *No face during a capture:* racing — "Your face was tracked in 3 of 31
  frames …", nothing changes. Away — a lost face *is* already away (Hold, then
  centre after 1.5 s), so the page says that and nothing changes.
- *Captures too close:* "Those two looks are only 5° apart (turning) — at
  least 8° is needed …"; a look away no further out than the racing look, or
  a midpoint outside the allowed range, is reported the same way. Nothing
  changes.
- *Drink not detected:* "Nothing detected — try again with the bottle closer
  to your mouth"; if the camera lost the whole face for a third of the
  window, it says so (the view holds anyway); a dip shorter than the 150 ms
  onset says how long it lasted; no face at rest before the press asks the
  driver to sit as they race and press again.
- *Head tracking switched off mid-capture:* the capture stops and says so.
- *Settings window closed mid-capture:* the capture still finishes and
  applies (`update` runs every frame).
- *Demo, screenshot, licence preview:* requests are ignored, as for every
  other head-tracking action.

**Not yet verified in use.** The page has not been clicked; the captures'
timings on the real camera, the readability of the bars and the sip
threshold on Flynn's own bottle need his run: calibrate a racing look and a
look at someone beside him, check the result line, look past and back across
the new threshold (chip `AWAY` then `TRACKING`, no flicker resting between),
then "Take a sip".

## Setup assistant: the Head Tracking page, redesigned

Flynn, 2026-10-10, after driving with it: "a bit more like Apple, simple and
easy for the user, any calibration, show visuals of where the user should
look." The page as first built is a control panel: a six-axis table, sliders,
a link block and a CALIBRATE section of bars and buttons. It becomes two
things: a **front page** that says how things are and offers three actions,
and a **setup assistant** that walks the driver through calibration one
screen at a time, with a picture of where to look on each. Everything the
control panel had survives under **Advanced**, collapsed.

### Front page

- **Status card**, top: one line in large type — `Tracking`, `Hold`,
  `Drink`, `Away`, or the problem (`No camera`, `Camera blocked`, `Restart
  iRacing to connect`) — with two small facts under it: camera rate and
  whether the sim is connected (`iRacing connected · 282 polls/s`, or `Not
  connected`). The dots-on-black preview sits beside it, small.
- **Three buttons**, large, in a row: **Recentre**, **Set up**, **Feel**.
- **Feel** is the one tuning most drivers will ever touch: two rows of three
  big choices. *Movement*: Subtle / Natural / Immersive (yaw gain 1.5 / 2.5 /
  3.5, pitch 1.2 / 1.8 / 2.5, expo 0.5 / 0.4 / 0.3). *Steadiness*: Steady /
  Balanced / Quick (smoothing 75 / 60 / 40). Natural and Balanced are the
  defaults. A choice that does not match the saved values shows none of the
  three selected and a small "Custom" tag; picking one overwrites.
- **Advanced**, a collapsing header at the bottom: the axis table, deadzones,
  limits, expo and smoothing as numbers, the look-away angle, drink detection,
  drift guard, the link block with its repair button, and the chip settings.
  Nothing is removed; it is just not the first thing seen.

### Setup assistant

A single panel that replaces the page content while it runs, one step at a
time, with a step counter (`2 of 5`), a title in large type, one sentence of
instruction, a **picture**, and one primary button. Back and Cancel are small
text buttons. Each step confirms itself before the button enables: the
driver is never asked to guess whether it worked.

1. **Camera.** "Put the camera on top of your screen, roughly centred, and sit
   how you drive." Picture: the dots-on-black preview, large, with a status
   line that updates live — *We can see you* (green), *Move closer*, *More
   light on your face*, *We cannot see a face yet*. Continue enables after
   one second of tracking.
2. **Centre.** "Look straight ahead at where the horizon is when you drive."
   Picture: a screen outline with a single target at its centre. The button
   says *Set centre*; pressing it counts 3-2-1 in large type, captures, and
   shows a tick with *Centre set*.
3. **Racing looks.** "Look as far into a corner as you ever do while racing —
   first to the left, then to the right." Picture: the screen outline with a
   target that moves to the left edge, waits for the capture, then to the
   right edge. Each capture is the one-second median the calibrator already
   takes, after a two-second settle shown as a countdown. Then one more
   target at the bottom edge: "Now look down at your wheel, as you do to
   check it." These set the *racing* extents.
4. **Looking away.** "Now look at something beside your screen — a friend,
   your phone, a button box." Picture: the screen outline with a target
   outside it, to the side, and a second one below the screen. Sets the
   *away* extents; the assistant then shows the result in words, as the
   calibrator already phrases it: *Turning: away beyond 38°, back under 31°*.
   If the two looks were too close it says so and offers *Try again*.
5. **Drink.** "Take a sip from your bottle." Picture: a simple bottle-to-mouth
   glyph, straight-edged. Watches ten seconds; shows *Got it — detected after
   160 ms* or *Nothing detected; try with the bottle closer to your mouth*
   and *Try again* / *Skip*.
6. **Done.** "Head tracking is set up." Three lines: centre set, racing and
   away extents in degrees, drink detection on/off. One button: *Finish*.
   Settings are saved as each step completes, not only at the end, so a
   cancelled assistant keeps the steps already confirmed.

### Pictures

Drawn with the painter, straight-edged, in the theme colours: a screen
outline (a 16:9 rectangle with a thin base, the driver sitting below it), a
target (a ring and a dot) that is placed inside, at an edge, or outside the
screen; the target pulses gently (ring radius ±15 % at 1 Hz) while a capture
is waited for and holds still, filled, once taken. No icons, no images, no
slanted geometry.

### Rules

- The assistant can be left at any step; nothing taken so far is lost.
- It never moves the view: captures read the tracker, they do not change the
  centre until *Set centre* says so, and the sim keeps whatever centre it had.
- Every number the assistant writes goes through the same calibrator maths
  and the same config fields as the Advanced controls, so the two cannot
  disagree.
- Keyboard: Enter is the primary button, Escape is Cancel.

## Eyes: gaze as well as head

Flynn, 2026-10-10: "Can we have it eye track instead / as well as face track?"
As well as, never instead: a webcam at 60–90 cm sees an iris about ten pixels
across, so the best gaze estimate it can give is **±3–5° with per-person
calibration**, against TrackIR-class head pose at well under 1° and a Tobii
Eye Tracker 5's ~0.5–1° (which iRacing supports natively, with infrared
illumination and a dedicated sensor — the honest answer to "real" eye
tracking). What webcam gaze is good for is exactly the two things head pose
cannot tell: whether the eyes are *on the screen at all*, and a gentle lean
of the view toward where on the screen the driver is looking.

### What it adds

1. **Gaze-assisted attention.** A head that stays forward while the eyes
   drop to a phone or slide to a passenger is `Away` today only if the head
   moves enough. With gaze, `looking_away` also fires when both eyes are
   off-screen for the same 150 ms, and `Away → Tracking` additionally wants
   eyes on-screen. This is the certain win: coarse gaze is plenty for
   on-screen / off-screen.
2. **Gaze lean** (what Tobii calls Extended View): the view pans a little
   toward where the eyes rest on the screen — glance at the mirror and the
   mirror comes to you without a head turn. Scaled so the screen edges give
   at most ±8° of view (Subtle ±4°, Natural ±8°, Off), with a large central
   dead zone (the middle third of the screen gives nothing) and heavy
   smoothing (0.4 Hz), because gaze noise is the price of a webcam. **Off by
   default**: it is a taste, and it changes what "centre" means while the
   eyes wander. Head and gaze simply add.
3. **Never a replacement.** Big looks are head looks, physiologically and in
   every sim that has tried otherwise.

### How

- **Model:** OpenSeeFace's `mnv3_gaze32_split_opt.onnx` (BSD 2-clause, same
  family as the landmarks): 32×32 crops of each eye, cut from the landmark
  eye corners (36–41 and 42–47), the left crop mirrored, ~1 ms per eye under
  ONNX Runtime. Its output is a per-eye 2D gaze offset. `MediaPipe Iris`
  (Apache 2.0) is the alternative if its iris landmarks prove steadier on
  this camera; the spike decides.
- **Calibration is a step in the setup assistant:** "Follow the dot" — five
  targets (centre, four corners) on the screen outline, two seconds each,
  fitting a per-person linear map from gaze offset (plus head yaw/pitch, since
  the eyes-in-head angle depends on both) to screen position. Stored under
  `[head.gaze]`; without it, gaze lean stays off and on-screen detection uses
  a wide default band.
- *As built (2026-10-11):* the network is an **iris locator**, not a gaze
  regressor — an 8×8 heatmap and offsets per 32×32 crop, decoded to the iris
  centre in pixels — so it is exactly the "iris inside its eye corners"
  observation the calibration below wants. `gaze_on_screen` is an
  `Option<bool>` (`None` is the "unknown" that changes nothing), and where
  the eyes rest reaches the view through the lean in `head::mapping`, not
  through a second `Signals` field. See Results, "The eyes".
- **Signals:** `gaze_on_screen: bool` and `gaze: [f32; 2]` (screen position,
  −1..1) join `Signals`; the state machine uses the first, the mapping the
  second. Both eyes must agree; one eye hidden (glasses glare, hand) means
  "unknown", which changes nothing.
- **Phase 0 for eyes:** a `--head-dump` column with the raw per-eye gaze
  while Flynn looks at the four screen corners, to measure the noise and
  the range this camera actually gives before any UI is built. If the
  corner-to-corner span is not at least five times the noise, gaze lean is
  not offered and only on-screen detection ships.

### The use case, in Flynn's words

"When driving normally I wanna be able to use my eyes to look left/right
within the view of the windscreen, like into an apex or at a brake board,
and if I turn my head it's more to look further to see mirrors or my
passenger/driver side window." So: **eyes own the windscreen, the head owns
everything beyond it.** That is a two-regime mapping, not one curve:

- **Gaze lean** is the windscreen look: a bounded pan, ±10° of view at the
  screen's edges, nothing in the middle third, so an apex or a brake board
  drifts toward centre as the eyes settle on it. It is on by default *once
  calibrated*, because this is the point of the feature; never on without
  a calibration.
- **Head** keeps its curve, with the first ~5° softened (expo, deadzone), so
  the small head drift that comes with an eye glance does not double it.
- **Hand-over:** gaze weight fades from 1 to 0 as head yaw goes from 10° to
  20°. Eye crops foreshorten and gaze estimates go bad exactly when the head
  turns to a mirror, and that is when the head should rule anyway. The two
  add; the fade keeps the sum honest.

### Tricks that move the needle on a webcam

Ranked by how much they buy:

1. **Capture at the camera's highest resolution for the eyes.** Gaze error
   is set by pixels across the iris: ~10 at 640×480, ~25–30 at 1080p. The
   face crop for landmarks is downsampled anyway, so only the eye crops pay
   for the resolution. Costs a bigger frame copy (~2–3 ms at 1080p) and the
   OS's MJPEG decode; the format picker gets a second preference list for
   when gaze is on. The spike measures the UGREEN's modes first.
2. **Model-based gaze, not a regressor.** Iris landmarks (`MediaPipe Iris`,
   Apache 2.0, 64×64 crops) plus an eyeball model: the eyeball centre sits a
   fixed distance behind the eye corners in the head frame, the iris centre
   is on its surface, so gaze is a vector from one to the other, rotated by
   the head pose. Geometry generalises across people with a one-point
   calibration; a learned 32×32 regressor does not. The human iris is
   11.7 mm across in everyone, which also gives distance for free.
3. **Fixations, not samples.** Eyes jump (saccades) and then rest
   (fixations, 150 ms+). The lean target moves only to fixations and glides
   there; saccade frames are dropped. This removes most of what reads as
   jitter and is how every commercial tracker's "extended view" behaves.
4. **Both eyes, confidence-gated.** Average the two (noise down by √2); drop
   an eye the moment its crop confidence falls (glasses glare, a hand).
5. **The sim knows where you are looking.** Telemetry says when the car is
   on a straight — steering near zero, speed up, no lateral g — and a driver
   on a straight is looking at the road ahead. That is a free, continuous
   calibration anchor nobody with a plain webcam app has: gaze bias is
   re-zeroed slowly (τ ≈ 20 s) during those seconds, so the calibration
   never drifts through a stint. Nothing is inferred in corners.
6. **Calibration that matches the use.** The assistant's "follow the dot"
   runs seven targets — centre, left and right edges, the four corners — at
   the driver's real seating position, with the head still, then repeats
   centre and the two edges with the head turned 10° each way, so the fit
   learns the head coupling. Thirty seconds total. Stored per driver.
7. **Closer and lit.** Pixels on the iris scale with closeness: the camera
   step in the assistant shows "face is 28 % of the frame — closer is
   better, aim for a third", and warns on backlight (a bright window behind
   the driver flattens the eyes). The exposure-priority fix already keeps
   the frame rate.
8. **Smoothing tuned for gaze, not head.** 0.4 Hz at rest and a slower
   speed coefficient, because the lean is a settle, not a track.

What none of this changes: a brake board the size of a few degrees is at
the edge of what a webcam resolves. The lean is a drift of the view toward
the board, not a pointer on it, and the design above makes that drift calm
rather than exact.

### Seeing what it thinks: the gaze marker

Flynn: "allow a setting to draw something on the overlay mapping to where it
thinks I'm looking so I can give feedback / tune." The overlay already covers
the screen and passes clicks through, so this is one painter call:

- **Show where I'm looking**, a switch on the Head Tracking front page next to
  Feel (not buried under Advanced: it is how the driver judges the feature).
  Off by default; it never ships on in a release build's defaults.
- Two marks at the estimated screen position: a faint small ring for the raw
  per-frame estimate and a solid dot for the current fixation — so the
  driver can see both the noise and what the lean actually follows. A short
  fading trail (the last 300 ms of fixations) shows where it has been.
- A third mark, a small cross, for the head's own aim when head tracking is
  on, so "is that the eyes or the head?" is answered by looking.
- Colours from the theme; the dot turns to the caution colour while the
  eyes are judged off-screen and vanishes while an eye is not seen. Nothing
  is drawn while the attention state is `Drink` or `Away`.
- The same marker runs inside the setup assistant's "follow the dot" step,
  so the driver sees the fit tighten as calibration proceeds, and in a
  **Check** step at the end: "look around the screen; the dot should sit
  where you look. Too far out? Adjust the lean below." with the lean
  strength and the dead-zone size as two sliders right there.
- `--head-dump` gains the gaze columns (per-eye raw, fused, fixation,
  on-screen flag) so a recording of "it was off to the left at the apex"
  can be read later.

### Calibration: mapping what the camera sees to where you look

Flynn: "a calibration where you get me to look at certain spots and you can
map what that looks like on the camera." That is item 6 above, made
explicit:

- At each target the assistant records, for one second after a settle, the
  **raw camera observations**: both irises' positions inside their eye
  corners, the eye openness, and the head pose — not a gaze guess, the
  measurements themselves. Ten targets, ten clusters of ~30 samples.
- The map from observation to screen position is fitted on those samples:
  a low-order polynomial in iris offset with head yaw and pitch as inputs,
  the same model for everyone, the coefficients per driver. Samples stay in
  the config (`[head.gaze.samples]`, a few hundred numbers), so the fit can
  be redone later without redoing the looking — for instance after the
  model or the maths improves.
- The fit is **checked before it is used**: each target is predicted from
  the other nine (leave-one-out), and the assistant says the result in
  plain words — "On this camera your gaze lands within about 3° of where
  you look" — then enables the lean only if that error is under the lean's
  dead zone, and suggests the next step if not: closer, more light, or a
  higher camera mode.
- A **Check** screen follows, with the gaze marker on: look anywhere, see
  where the dot sits, redo any single target by clicking it on the screen
  outline.
- The straight-road re-zero (trick 5) only ever shifts the fitted centre;
  it never alters the fitted shape, so a stint cannot bend the calibration.

Sequenced after the setup-assistant redesign lands, because it touches the
same files (`state.rs`, `mod.rs`, `settings.rs`) and the assistant is where
its calibration lives.

## Eyes, second pass: state of the art on a webcam

Flynn, 2026-10-11, after driving with the first pass: "the eyes track really
badly, can we do it a bit better? State of the art here." His settings at
the time: Fast landmarks, smoothing at maximum, yaw gain 1.5, ten
calibration dots recorded. Reading the first pass against that, three weak
links, in order of damage:

1. **The iris model.** `OpenSeeFace`'s gaze net sees a 32×32 eye and answers
   an 8×8 heatmap: an iris that is ten pixels wide in the frame becomes
   three cells, and the spike already found a per-eye bias of a quarter of
   the range. Nothing downstream can recover what this throws away.
2. **The reading frame.** The iris is read against eye corners that come from
   the 66-point landmark model — the noisiest points it has, and with Fast
   landmarks noisier still. Corner jitter *is* gaze jitter.
3. **The map.** First-order, ten dots, no per-eye terms, a rest point taken
   from whatever the eyes did when the head was centred.

### The design

- **Iris from a purpose-built model at native resolution.** `MediaPipe
  Iris` (Apache 2.0; ONNX via PINTO's zoo, entry 049 — the agent verifies
  the file's input/output shapes and keeps the licence beside it): a 64×64
  eye crop in, **71 eyelid-contour points and 5 iris points** out. The crop
  is cut from the **1080p frame** around the eye, so the eye's ~75 px fill
  the crop almost natively and the iris is ~28 px across — three times the
  first pass. The 66-point landmarks only place the crop; the reading is the
  iris centre against the model's *own* eyelid contour (inner and outer
  corners, upper and lower lid apex), which is a far steadier frame than the
  66 points, and gives openness that actually closes on a blink.
- **A 478-point face mesh as the alternative and the arbiter.** The
  MediaPipe Face Landmarker port at 256×256 (Apache 2.0, iris points
  included, blendshapes if the port carries them — `eyeLookIn/Out/Up/Down`
  are trained gaze-ish signals) is evaluated against the iris model on the
  same recorded frames. Whichever reads Flynn's own dots with the smaller
  miss ships; the other stays as code only if it costs nothing.
- **An eyeball, not a lookup.** Per eye, the iris centre lies on a sphere
  whose centre sits a fixed offset behind the eye-contour centre in the head
  frame; gaze is the ray from sphere centre through iris centre, rotated by
  the head pose, intersected with the screen plane. Calibration fits, per
  driver: the two sphere centres and radii, the screen's position and size
  in front of the face, and a residual second-order correction. Ten dots ×
  ~30 frames = 300 samples carry that comfortably; ridge-regularised;
  checked leave-one-dot-out and reported in **degrees**, and in words.
- **Both eyes, weighted.** Each eye's estimate carries its own confidence
  (iris model score × openness × how central the iris is); the fused point is
  the confidence-weighted mean, and an eye drops out below 0.5. A blink is
  openness below 0.3 for either eye: no sample.
- **Saccades by velocity.** On the screen point, a Kalman filter with a
  constant-velocity model; a step whose innovation exceeds three standard
  deviations starts a saccade, during which nothing updates; the first
  150 ms of steady samples after it is the new fixation. The marker's dot
  moves only then. This replaces the radius rule.
- **Landmarks follow the eyes.** With the eyes on, the tracker uses the
  Accurate landmark model whatever the Quality setting says; a Fast crop
  placement moves the eye crops around.
- **Record to compare, locally, with consent.** A `--head-record-eyes=<dir>`
  mode (and a switch on the Check step, off by default, labelled plainly:
  "Save my eye crops for tuning") writes, during *Follow the dot* only, the
  two 64×64 eye crops, the landmarks, the head pose and the dot's position
  per frame to that folder — never a full frame, never anywhere but that
  folder, deleted by the driver. It is how the two models and the fit are
  compared on Flynn's own eyes offline, and how a regression is caught
  later without asking him to look at dots again.
- **Target and honesty.** The leave-one-out miss after calibration on this
  camera should land at **2.5° or better**; the first pass's noise floor was
  1.5° frame to frame before any fit. If it does not, the Check step says the
  number and the lean stays off; the marker still works, because seeing why
  is the point.
- **What is deliberately not shipped:** appearance-based gaze CNNs (L2CS-Net
  and the like). Their weights are trained on research-only datasets
  (Gaze360, MPIIGaze, ETH-XGaze), which is a licence a sold product cannot
  carry. They may be run offline on the recording to learn the ceiling; they
  do not go in the exe.

### Unchanged

The two regimes (eyes own the windscreen, head owns beyond it), the lean's
shape, the fade with head yaw, the marker, the assistant's steps, the
straight-road re-zero. The first pass's pipeline is replaced underneath them.

## Eyes, third pass: a reading frame that holds still

From "Second pass, first real eyes" (Results): the fit was not the problem,
the reading was. Built 2026-10-11, in this order, each measured:

- **A. The frame** (`head::canthi`). The iris is read against the 66
  landmarks' canthi (36/39, 42/45), held in the head's frame: a similarity
  fitted each frame to the head's rigid points (jaw ends 0, 1, 15, 16 and
  the nose 27–35 — no eye point, centroid at about the canthi's depth), the
  canthi averaged inside it with τ = 0.5 s and carried back with that
  frame's similarity, reset on face loss. The iris network supplies only
  the iris: its centre is the least-squares circle through its five points
  (centre and four edges), which also gives the radius. The offset is taken
  in the image's axes over the held inter-canthus distance — not along the
  eye line, which would turn every look by the head's roll in a model
  without roll; the evaluator scores the eye-line projection too.
- **B. The iris's ellipse**: the four edges fitted as a centred ellipse
  where sane (minor/major ≥ 0.4, axes within ½–2× the circle); its
  `sin α` along the minor axis is a second view of the gaze, which the fit
  blends in by a fitted share (ridge 0.3 toward naught), its sign from the
  position.
- **C. The lids**: the upper lid's height above the held eye line and the
  lids' gap (each the mean of three contour points about the apex) add to
  the reading down, fitted weights with ridge 1.0, against their values at
  the centre dot. Down is weighted as the weaker axis in the fit
  (σ 0.08 half-screens against 0.05 across).
- **D. Crops** cut from the held canthi. `CROP_SCALE` stays 2.3: an iris
  centred on the canthus reaches 0.72 eye widths from the crop's centre
  against a half-side of 1.15 — the margin is there; widening would cost
  iris pixels and leave the network's training framing. Iris radius in
  pixels is in every dump line and the summary.
- **E. Dots at ±0.6** of the half-width and half-height (were ±0.85/±0.8):
  about 19° of eye turn on a 34-inch screen at 70 cm, against 26–28°. The
  head-turned repeats stay. The assistant's picture places them where they
  are on the screen.
- **F. Recording on by default** during *Follow the dot* for this tuning
  period (`head::control::RECORD_EYES_BY_DEFAULT`; the shipping default
  returns to off), the Check step's switch reading "Saving your eye crops
  for tuning — delete %APPDATA%\race\eye-recordings when done". Each frame
  keeps the two crops, all 66 landmarks with confidences, the held canthi,
  all five iris points, the lids, the network's corners and the dot.
  `--head-eval-eyes` scores eleven readings side by side — the second
  pass's frame, raw landmark canthi, held canthi (live) in image and
  eye-line axes, held over 4 s, held and One-Euro-filtered, held with lids,
  ellipse and both, and the face mesh in its own and the held frame — each
  with its leave-one-out miss, every dot's miss, its frame-to-frame noise
  in degrees, and what the readings did (left-to-right and top-to-bottom
  span, wander within a dot), then names the best against 2.5°.
- **G. The gate**: `--head-dump` prints the camera's format, each eye's
  width and iris radius in pixels and its ellipse, the reading's noise in
  every frame side by side (and, with two more network runs a frame, the
  second pass whole: crop off this frame's landmarks, centre against the
  network's corners), each part's jitter in pixels, and the gate: rest noise
  across ≤ 0.010 eye widths with the live frame. Rows and fit are version 3;
  the second pass's are dropped on load.

## Assumptions made on Flynn's behalf

- Single screen, seated 60–90 cm from a camera mounted on top of the monitor,
  roughly centred. The defaults assume that; everything is adjustable.
- Roll off, Y and Z off by default. Yaw, pitch and lateral lean on.
- A status chip on screen by default while the feature is on.
- Attention state is not shared with the team until he asks.
- The camera's frame rate is unknown; the format picker prefers 60 fps if the
  UGREEN offers it.

## References

- opentrack `contrib/npclient/npclient.c` (protocol, checksum, signature
  tables) and `csv/csv.cpp` (key handling) — local copies in
  `C:\Users\masta\AppData\Local\Temp\`; upstream
  `https://github.com/opentrack/opentrack`. Write our own Rust; the layout,
  constants and strings are protocol facts.
- OpenSeeFace `https://github.com/emilianavt/OpenSeeFace` — `tracker.py` for
  the decode, crop, `face_3d`, `contour_pts`; `models/` for the ONNX files;
  BSD 2-clause, keep the licence text beside the models.
- Beam Eye Tracker iRacing page `https://beam.eyeware.tech/games/iracing/`
  — current commercial precedent for a sim-loaded NPClient64.dll.
- `dash-ocr.md` in this folder for the house style of a measured phase.

## Results

### Phase 0 (2026-10-10): the graph is settled, the clock is not

iRacing was running for the whole of the session that built Phases 0–3, so by
the house rule nothing was compiled or launched: **no timing exists yet.** What
could be established without running anything was, by reading the shipped
models' ONNX graphs directly; the timing is one command away.

**What the models actually are** — read from the files, not the plan:

| File | Size | Input | Outputs |
| --- | --- | --- | --- |
| `mnv3_detection_opt.onnx` | 0.57 MB | `input` `[N,3,224,224]` | `output` `[N,2,56,56]`, `maxpool` `[N,2,56,56]` |
| `lm_model0_opt.onnx` (Fast) | 1.9 MB | `input` `[N,3,224,224]` | `output` `[N,198,28,28]` |
| `lm_model3_opt.onnx` (Accurate) | 13.5 MB | `input` `[N,3,224,224]` | `output` `[N,198,28,28]` |

All three are opset 11, exported from PyTorch 1.3 and then saved by ONNX
Runtime's optimiser — that is what `_opt` means — and **every one contains
`FusedConv`**, an ONNX Runtime contrib op (domain `com.microsoft`): 23, 20 and
25 of them. `tract-onnx` 0.23.8 has no such op (its registry was searched), so
the models do not load in tract as shipped. The fused nodes are simple — three
inputs, no fused residual, activation `Relu` or `Clip(0, 6)` and nothing else —
so `head::model::rewrite_fused_convs` splits each back into a standard `Conv`
plus `Relu`/`Clip` on the protobuf before tract sees it, and refuses any other
shape rather than guess. Everything else in the graphs (`Conv`, `Clip`, `Add`,
`Mul`, `Div`, `GlobalAveragePool`, `Shape`/`Slice`/`Concat`, linear
`align_corners` `Resize`, `MaxPool`) is in tract's opset-11 support.

**Two corrections to this plan**, both from the reference itself:

- `contour_pts` in `tracker.py` (master) is **14 points**, `[0, 1, 8, 15, 16,
  27..=35]`, not 21 — the 21 is the size of a placeholder array in
  `FaceInfo.reset()`. The port fits the 14, and "15 of 21 confident" became
  "10 of 14": the same five-sevenths.
- `tracker.py` hands its landmarks to `solvePnP` as (row, column) with a
  left-handed face model, the two reflections cancelling. The port names the
  row/column swap honestly in the decoder and negates the model instead, so
  the solve runs in ordinary camera coordinates and the identity rotation
  means "facing the camera".

**Decision: `tract-onnx`, default preset Accurate — provisional on the
measurement.** Nothing measured argues for `ort` yet, and staying in pure Rust
keeps the product one signed exe with no `onnxruntime.dll`. The throwaway
spike bin became a mode instead: **`race-overlay.exe --head-bench`** loads all
three models through the same rewrite and tract path the tracker uses, runs
each 200 times on one core after 10 warm-up runs, prints min/median/mean/p95,
and states the verdict against the 12 ms gate:

- Accurate's median ≤ 12 ms: keep Accurate the default.
- Accurate misses, Fast meets it: change `HeadQuality`'s `#[default]` in
  `config.rs` to `Fast` and record it here.
- Both miss: evaluate `ort` 2.0.0-rc.13 as the plan says, including whether
  its default build needs `onnxruntime.dll` beside the exe — not yet done.

The camera half of the spike — open the camera through WinRT, print the format
and the first ten frames' timestamps — is part of `--head-dump`, which prints
the chosen format and the first ten frames' arrival times once they come.

### Measured (2026-10-10, evening, sim closed)

`--head-bench` under `tract-onnx` 0.23.8, one core, 200 runs after 10 warm-ups:

| Network | min | median | p95 |
| --- | --- | --- | --- |
| face detector | 24.3 ms | 24.9 ms | 26.2 ms |
| landmarks, Accurate (`lm_model3`) | 37.6 ms | 38.7 ms | 41.0 ms |
| landmarks, Fast (`lm_model0`) | 15.5 ms | 17.8 ms | 18.8 ms |

Neither meets the 12 ms gate, so the plan's fallback was measured with a
throwaway bin outside the repo (`%LOCALAPPDATA%\Temp\ort-spike`), same
protocol, `ort` 2.0.0-rc.11 wrapping ONNX Runtime 1.23, on the models **as
shipped** (no `FusedConv` rewrite — ONNX Runtime executes its own contrib op):

| Network | 1 intra thread, median | 4 threads, median |
| --- | --- | --- |
| face detector | 4.4 ms | — |
| landmarks, Accurate | **9.8 ms** | 4.4 ms |
| landmarks, Fast | 3.9 ms | 2.0 ms |

Four to five times faster than tract, and Accurate fits the one-core budget.
The spike's exe, copied alone into an empty directory, ran: pyke's prebuilt
ONNX Runtime for `x86_64-pc-windows-msvc` links **statically**, so the product
stays a single exe (the default `copy-dylibs` feature drops an unneeded 18 MB
`DirectML.dll` into `target/`; it is switched off). A release exe with ORT in
it is ~20 MB; with tract it was 26 MB.

**Decision: `ort` (pinned `=2.0.0-rc.11`, the version proven here), one
intra-op thread, Accurate the default.** One thread because the tracker
thread is the only worker and 9.8 ms sits inside a 30 fps camera period;
a spinning ONNX Runtime pool would be exactly the bad neighbour `perf.rs`
exists to prevent. The `FusedConv` rewrite and the protobuf dependency go.

**GPU, asked and answered.** With Accurate at 9.8 ms on one CPU thread,
inference is a quarter of the budget and a third of the camera's frame
period. A GPU provider (DirectML) would take it to ~2 ms but on the same
hardware queue iRacing renders from, where a 2 ms job thirty times a second
is frame-pacing noise the sim would feel and the CPU never would. GPU stays
off; it is not needed.

`--head-dump=20` with the UGREEN camera, tract build, Accurate: the camera
opened at **640×480 @ 30 fps (YUY2)** — its best mode — but delivered frames
47–80 ms apart (~16 fps) in evening room light, which is the camera's
auto-exposure stretching to 1/15 s. The tracker ran at 17 fps, bound by the
39 ms landmark cost. The face tracked at confidence 0.90–0.92 from 2 s in,
auto-centred, and the states, centring and mapping behaved (at rest the sent
yaw was 0.0 inside the deadzone; small deliberate moves came through at the
configured gain). Two camera notes for later: more light on the face is the
single biggest latency lever this hardware offers, and a "frame-rate
priority" exposure setting (cap auto-exposure at 1/30 s through
`VideoDeviceController`) is the software equivalent — a Phase 4 item.

### After the port (2026-10-10, later the same evening)

`--head-bench` from the ported build, one thread: detector **4.2 ms**,
Accurate **9.4 ms**, Fast **3.8 ms** (medians; p95 4.6 / 9.9 / 4.0). Verdict
printed by the tool: Accurate within budget, kept as the default.
`--head-dump=20`: landmarks 9.9–12.1 ms per frame, confidence 0.82–0.93,
tracking continuously from 2.5 s; the tracker now processes every frame the
camera sends, and the camera's ~16 fps delivery is the only limit left.
Clippy: zero errors in head-tracking code; `cargo test`: 771 + 10 + 13 + 9
passed, 1 pre-existing ignored. Exe 28.9 MB.

**A packaging fact the empty-directory test could not show.** The exe
imports no `onnxruntime.dll`, but pyke's Windows build of ONNX Runtime is
always the DirectML-capable one, so the import table now carries
`DirectML.dll` (by ordinal 2), `d3d12.dll`, `dxgi.dll`, `MSVCP140.dll`,
`MSVCP140_1.dll`, `setupapi.dll` and `dbghelp.dll`, none delay-loaded.
`VCRUNTIME140.dll` was already required, so the Visual C++ 2015–2022
redistributable is not a new requirement, only a wider one. DirectML, D3D12
and DXGI ship inside Windows 10 1903 and later — but ordinal 2 is a DirectML
1.1 export, present from Windows 10 2004. Two ways to make that a
non-issue: ship the 18 MB `DirectML.dll` that `copy-dylibs` provides beside
the exe, or state Windows 10 2004+ as the floor (iRacing's own floor is at
least that). **Flynn's call; the zip ships nothing extra until he makes it.**
This machine: DirectML 1.15, VC++ 14.51. Note that no DirectML *execution
provider* is ever registered — the GPU is not used; the DLL is merely an
import of the runtime build.

Still owed: Flynn's in-sim step 1 (nothing has polled the DLL yet: every
dump so far shows `sim polls -`).

### The camera's frame rate (2026-10-10, late evening)

The ~16 fps delivery was the UGREEN's UVC **auto-exposure priority** flag
letting the sensor stretch exposure to 1/15 s in evening light (the
first-frame spacings were all multiples of ~16 ms, the sensor's exposure
step). Getting at that flag took three attempts, each of which is a fact
worth keeping:

- `WinRT`'s `ExposurePriorityVideoControl` is **not offered** by this camera
  (it is the driver-extended control, not the UVC one).
- The `WinRT` `VideoDeviceController` does **not** implement the `DirectShow`
  `IAMCameraControl` interface: `cast` answers `E_NOINTERFACE`.
- The flag is reachable through the camera's `DirectShow` capture filter,
  found by `ICreateDevEnum` and matched to the frame-source group by device
  path — **after stripping the trailing interface-class GUID**, because the
  frame-source group reports `KSCATEGORY_VIDEO_CAMERA` and `DirectShow`
  reports `KSCATEGORY_VIDEO` for the same camera. The set must happen
  **before** `MediaCapture` opens the camera; once the frame server holds it
  exclusively, a second client is not let near its controls.

`head/capture.rs::uvc_priority_off` does that, `exposure_note` folds the
outcome (or the step that failed, with its `HRESULT`) into the camera note the
settings page and `--head-dump` show. Result, same room, same light:

| | before | after |
| --- | --- | --- |
| first-frame spacing | 47–80 ms | **32 ms** |
| tracker rate | 16.8 fps | **30.8 fps** |
| confidence | 0.90 | 0.90 |
| landmarks | 10.2 ms | 10.1 ms |

No setting: there is no case where a tracker wants a late frame over a
darker one, and auto exposure itself stays on. The remaining latency floor
is the camera's own 30 fps mode.

### The link, first contact with the sim (2026-10-10, night)

With head tracking switched on and the sim restarted, `--head-link-status`
showed no mapping and no polls, and `--head-sweep=yaw` moved nothing. In
order, what was established:

- **Easy Anti-Cheat did not refuse the DLL.** A rebuild while the sim ran
  failed with `Access is denied` on `NPClient64.dll`: the sim had it loaded.
  (Inside the protected process nothing is visible — its module list reads
  as empty — so the file lock is the usable signal.)
- **The handshake is right.** From a plain process the DLL answers
  `NP_GetSignature` with strings byte-identical to the reference tables,
  `NP_QueryVersion` with `0x0500`, and registers and polls normally.
- **The defect was ours, on both sides.** A named section loses its *name*
  the moment its last handle closes, even while mapped views keep the memory
  alive. Both the DLL and the overlay closed the section handle right after
  mapping, so each side owned a private orphan and the other side's "create"
  made a second one: the sim was polling all along and the DLL was answering
  *disabled* because it never saw a host. A PowerShell probe that kept its
  handle open was visible to our status code at once, which gave it away.
  The fix keeps the handle open for the life of the process on both sides,
  with a by-name visibility test on each.
- **Two diagnostics came out of it:** the DLL now counts process attaches in
  `DllMain` and the status shows `attached`, so "iRacing has loaded the link"
  is readable before any poll; and a rebuild while the sim runs is itself a
  probe for whether the sim holds the DLL.

**Gate passed (2026-10-10, 22:11).** After the handle fix and a sim restart:
`attached 1`, `game id 14101`, **polls 265–295 per second** (the sim's own
frame rate), and `--head-sweep=yaw` moved the view — Flynn: "Yep it's
working!" With the overlay running, the status reads `host Tracking,
heartbeat 32 ms ago` while the sim polls: camera → tracker → link → DLL →
sim, live. Easy Anti-Cheat tolerated the unsigned, locally built DLL.

### First drive (2026-10-10, 22:15–22:30)

Flynn, with the camera driving the sim: "up and down are the wrong way,
it's very shakey". Three changes, verified live:

- **Pitch flipped** in `SIGNS`, which the overlay now applies as it publishes
  (`head_link::apply_signs`) rather than the DLL per poll — a flip is an exe
  rebuild, never a sim restart. Yaw was right.
- **Smoothing default 45 → 60** (`default_head_smoothing`, the one source)
  and the One Euro speed coefficient 0.03 → 0.015: the camera's landmark
  noise at the default yaw gain was a visible shake, and the filter was
  opening up on every small movement.
- **Preview is dots on black.** No camera pixel leaves the tracker thread;
  the texture plumbing is gone (Flynn: "blacked out and just show the dots").

Still Flynn's: whether Natural feel wants a lower yaw gain than 3.0; the
setup-assistant redesign above is being built to make that choice a
three-way button rather than a number.

### The redesign landed (2026-10-10, 23:14)

Front page, Feel presets and the six-step assistant are built
(`ui/settings/head.rs`, `head/setup.rs`, `head/pictures.rs`), 26 new tests,
clippy clean in head-tracking code, screenshots in `output/head-settings-*.png`
from a demo-mode fake tracker (`demo::head_page`). Departures from the spec,
each for a reason the agent gave: defaults moved to the Natural/Balanced
preset values (yaw 2.5, pitch 1.8, expo 0.4) so a fresh install does not read
"Custom"; Recentre on the front page counts 3-2-1 because the button lives in
the settings window, where an instant capture would take a turned head; the
Off/On switch sits on the status card; a failed look-away offers Skip as well
as Try again; Enter/Escape reach the assistant through a replay of only those
two keys while the pointer is over the overlay, since the window never takes
keyboard focus. Nothing on it has been clicked by a person yet. The camera
picker stays under Advanced.

### The eyes (2026-10-10 night – 2026-10-11)

Built while Flynn had the overlay and iRacing open, so: debug builds only,
nothing launched but `--head-*` console modes and hidden `--demo
--screenshot` runs (temporary `APPDATA`), the real settings file and the
registry untouched. **A release build is still owed.**

**The camera.** `--head-cameras` (new) lists every format: the UGREEN offers
**80**, from 320×240 to **1920×1080 at 30 fps** (MJPG, and NV12 decoded from
it); 1280×960, 1280×720, 1024×768 and 800×600 at 30 too; YUY2 only up to
640×480 at 30 (1080p YUY2 is 5 fps). The head picks 640×480 @ 30 YUY2, as
before; the eyes pick 1920×1080 @ 30 MJPG.

**The spike** (`--head-dump=60 --head-dump-csv=…`, 1766 frames, Fast
landmarks, the camera shared with the running overlay at 640×480 YUY2,
Flynn at the screen in the iRacing UI, not asked to look anywhere):

| | measured |
| --- | --- |
| eye, corner to corner | 24.6 px median (iris ≈ 10 px, as the plan guessed) |
| both eyes seen | 100 % of tracked frames; iris confidence median 0.92–0.99, 5th percentile 0.61 |
| lids (landmarks) | 0.19–0.25 eye widths apart on every frame: the landmark lids do not show blinks |
| rest noise, both eyes averaged | across **0.0104**, down **0.0064** eye widths frame to frame (≈1.5° and 0.9° of eye turn); 0.011 / 0.007 within 330 ms windows; 0.016 / 0.009 within 1 s windows |
| each eye alone, across | right 0.018, left 0.009 |
| on the screen (default map) | σ ≈ 0.065 half-screens each way, frame to frame |
| span covered (2nd–98th percentile) | across 0.122, down 0.082 eye widths — what Flynn happened to look at |
| eyes + crops + decode | 1.7 ms a frame in the tracker (debug Rust), 1.45 ms median in `--head-bench` |

The geometry says an edge-to-edge look spans about 0.31 eye widths across
and 0.19 down (27-inch screen at 70 cm): **20–30× the rest noise**, and even
the incidental span of this run was **11.6× across and 12.8× down**. **Gate
passed** — on what was seen, a lower bound — so D–F were built. Still owed:
the true corner-to-corner span with Flynn looking at the four corners, which
"Follow the dot" now records as a side effect (its samples are kept).

Two facts the spike turned up. On drawn eyes (an ignored test that runs the
real network, `the_network_finds_a_drawn_iris_in_either_eye`) each eye alone
reads an iris toward its *outer* corner too far (−0.27 for −0.20) and toward
its inner corner too short, the two eyes mirror images, so their **mean** is
within 0.05 everywhere — which is why everything uses the mean, and why the
right eye read noisier in the live run (the head turned ~10° left put that
eye's iris in its overshooting half). And the landmark lids never close on a
blink, so blinks are caught by the iris confidence (floor 0.6, set from the
5th percentile above) and by fixations needing 150 ms; the fixation radius
is 0.2 half-screens, three times the measured screen noise.

**What was built**, all of it tested on scripted or synthetic data (48 new
tests; `cargo test` 866 + 14 + 10 + 9 pass, 2 ignored):

- `head/gaze.rs`: eye crops (OpenSeeFace's `prepare_eye`, rotate-crop-flip-
  resize folded into one bilinear sample, its transposed tensor layout),
  the decode, readings in eye widths against the corners, the default map
  (eye angle on a 0.4-eye-width sphere plus head angle), fixations, and the
  on-screen judgement — both eyes seen and agreeing, unknown past 20° of
  head turn. The eyes' rest is taken with the head's centre (automatic or
  Recentre), or unasked after two square seconds if the eyes are switched on
  later.
- `--head-dump` gains a second line per sample (each eye's across, down,
  openness, confidence; both together; the fixation; on screen or not) and
  an end-of-run measurement with the gate's verdict; `--head-dump-csv=<path>`
  writes every frame. `--head-bench` adds the eye network and the frame copy
  (640×480 0.05 ms, 1920×1080 0.40 ms).
- **The marker** (`ui/gaze_marker.rs`): a switch, *Show where I'm looking*,
  on its own card under Recentre / Set up / Feel; off by default. Ring at the
  raw estimate, dot at the fixation with a 300 ms trail, a cross (two
  straight bars) where the head points; caution colour and held at the edge
  off-screen; eye marks gone while an eye is unseen; nothing in Drink or Away.
  A foreground layer, no input. It reads the eyes but changes nothing the
  sim sees.
- **Attention** (`head/state.rs`): with *Use my eyes* on, both eyes off the
  screen for the same 150 ms is looking away, and coming back from Away also
  wants them on it; unknown changes nothing. Five scripted tests.
- **The lean** (`head/mapping.rs`, `Lean`): nothing in the middle third, up
  to ±10° (Natural) or ±5° (Subtle) at the edges, fixations only, settling at
  0.4 Hz, weight 1 → 0 as head yaw goes 10° → 20°, added to the head's yaw
  (the first 5° of head turn coming in as a square while it leans). It acts
  only with the eyes on, a lean chosen and a fit whose check is inside the
  dead zone (`GazeConfig::leans`); switched off, it glides away.
- **Calibration** (`head/gaze_fit.rs`, the assistant's new steps 6 and 7 of
  8): *Follow the dot* draws ten dots on the real screen — centre, edges,
  corners with the head still; both edges with the head turned toward them;
  the centre with it turned aside — records one second after a 1.2 s settle,
  keeps up to 15 rows a dot in `[[head.gaze.samples]]`, and fits a
  first-order map (iris across and down, head yaw and pitch; ten dots cannot
  pin a second-order one down and still be checked) by lightly ridged least
  squares. *Check* says the leave-one-out miss in words ("…within about 5 %
  of the screen's width…"), colours each dot by its own miss, redoes a
  clicked dot, holds the lean and dead-zone controls, and offers *Use my
  eyes* only for a fit inside the dead zone. A fit is written once seven
  dots exist, so an abandoned run keeps the last complete calibration; the
  page reset keeps it too. Advanced has an EYES section, including *Fit
  again from the saved dots*.
- **The straight-road re-zero**: `Speed`, `SteeringWheelAngle` and
  `LatAccel` are now read into the snapshot (`PlayerMotion`); over 25 m/s,
  under 0.05 rad and 1.5 m/s² is a straight. After a second of one, the
  fitted centre shifts across (only across: on a straight the eyes sit on the
  road, below the horizon) with τ = 20 s, held to ±0.4 half-screens.
- **Camera format**: with the eyes or the marker on in the settings, the
  tracker opens the camera in its most pixels at 30 fps or more (1080p MJPG
  here). Settings only — the assistant's dots read the eyes in whatever
  format is open, so a head-only setup never reopens the camera.

Screenshots: `output/head-eyes-front.png`, `head-eyes-setup-6.png` (Follow the
dot), `-7` (Check), `-8` (Done), `head-eyes-marker.png`.

**Open, and Flynn's:**

- Run *Set up* through *Follow the dot* and *Check*: the dots' leave-one-out
  miss is the real gate for the lean, and the samples give the corner span.
- With the marker on, judge it in the car: does the dot sit where he looks,
  and does it go amber only off the screen?
- The 1080p mode's cost was not measured live — the overlay held the camera.
  Switch the marker on, then `--head-dump` from a console with the overlay's
  head tracking off: the `copy` stage includes the system's MJPEG decode. If
  it costs too much, or the head's centre sits differently at 1080p than at
  640×480 (unmeasured: the two modes may frame the sensor differently), the
  eyes' format preference is one line in `head/capture.rs`.
- The detector sees a 1080p frame squeezed to 224×224 with no prefilter; it
  ran only at 640×480 here.
- A note for the next dump: run beside an overlay whose camera has fallen
  back to shared mode, a `--head-dump` was granted exclusive control and then
  received no frames at all (twice, 2026-10-11); the overlay kept tracking.
  Switching head tracking off and on in the overlay gives it the camera
  exclusively again.

**Release build with the eyes (2026-10-11, 00:14).** `--head-bench`: eye
network, both crops and decode, **0.74 ms** median (p95 0.90); frame copy
0.04 ms at 640×480, 0.31 ms at 1080p; Accurate landmarks 9.8 ms. The overlay
runs on it. Note for the next person: the first release build failed with
`Access is denied` on `race-overlay.exe` because **two** overlay processes
were running — kill every instance and wait for exit before a release build,
and never run two overlays (they would fight over the link and the camera).
Owed: Flynn's Follow-the-dot run, which is the true gate for the lean.

### The eyes, second pass (2026-10-11)

Built with the overlay closed: debug builds
for everything, plus an optimised copy in `target\eyes-bench` for timings
only (`target\release` untouched); nothing launched but console modes; the
real settings file and the registry untouched (its hash checked before and
after `--check-config`). **A release build is owed.**

**The models**, both Apache 2.0, licences and a `NOTICE-MediaPipe.txt`
(source URLs, SHA-256) beside them in `assets/models`:

- `iris_landmark.onnx` — MediaPipe Iris, PINTO 049's
  `20_new_20211209/saved_model_64x64/model_float32.onnx` (tf2onnx, opset
  11). Verified by running drawn eyes through it: input `input_1`
  `[1, 3, 64, 64]` RGB in `[0, 1]` (0–255 gives nonsense); outputs
  `output_eyes_contours_and_brows` `[1, 213]` — 71 × (x, y, z) in the
  crop's pixels, 0–8 the lower lid outer corner to inner, 9–15 the upper
  lid — and `output_iris` `[1, 15]`, centre then right, top, left,
  bottom. Batch one only; no score output, so each eye's score is its
  iris's own roundness and size.
- `face_landmarker.onnx` — the 478-point Face Landmarker as ported by
  `yakhyo/mediapipe-face-mesh-onnx` (opset 17): `[N, 3, 256, 256]` RGB in
  `[0, 1]` to `[N, 478, 3]` crop pixels and a face-presence logit. The port
  does not export the blendshape head, so `eyeLookIn/Out/Up/Down` are not on
  offer.

**Measured.** `--head-bench`, the optimised copy pinned to the performance
cores. The 12900KF's efficiency cores run all of it about 2.3× slower —
Accurate landmarks 22.6 ms, both eyes 10.9 ms, together past a 30 fps
frame — so a tracker thread Windows parks on them falls behind the camera
with the eyes on; it already did, more narrowly, without them:

| | median ms |
| --- | --- |
| MediaPipe Iris, one eye, run and decode | 1.89 |
| both eyes with their crops from a 1080p frame | 4.58 |
| face mesh with its 714-pixel crop | 9.55 |
| Accurate landmarks (for comparison) | 9.96 |

From `target\debug` unpinned the iris ran 4.6 ms an eye (efficiency-core
speed) and the crops far slower — debug Rust.

**The fit, on a synthetic driver** (`gaze_fit::rig`: perspective
projection, 3D corners at different depths, eyes converging on each dot,
4° and 1.5° between optical and visual axes, an eyeball 5 % smaller than the
prior), whole screen, head at −10° to +10°:

| readings | error over the screen, mean / max | leave-one-dot-out |
| --- | --- | --- |
| exact | 0.13° / 0.34° | 0.15° |
| noise 0.004 eye widths, pose 0.3° | 0.15° / 0.38° | 0.20° |
| and the eyes 0.5° off each dot | 0.42° / 0.62° | 0.71° |
| noise 0.008, pose 0.5°, 1° off each dot | 0.76° / 1.18° | 1.35° |

The screen came back 49.1° × 28.9° against the rig's 49.0° × 29.0°. The
first numpy prototype missed by up to 1.2°: its ray met the screen at
tan β, not tan β / cos α, which the second-order residual could not hide
because nothing samples the top and bottom middle — fixed before the port.
Fit and check of ten dots: 138 ms in a debug build.

**Live: not obtained.** `--head-dump=30` (debug) found the camera held by
another app and shared at 1920×1080 NV12, 30 fps, but no face in view for
the whole run: the detector's best score was 0.02 against its 0.6, with the
1080p frame both sampled and area-averaged. Owed, seated.

**What was built:**

- `head/iris.rs`: MediaPipe's eye ROI (2.3 × the corner distance, square,
  levelled) from the 66 landmarks, box-filtered to 64×64 from the full
  frame, the driver's left eye mirrored, the decode back to camera pixels.
- `head/mesh.rs`: the face mesh's region (MediaPipe's tracking ROI from the
  last mesh; from the 66 landmarks raised a fifth and grown 2.1× when there
  is none), its decode, irises assigned to eyes by distance.
- `head/gaze.rs`: readings against the network's own corners in image axes,
  openness against each eye's own usual opening, confidence (score ×
  openness from 60 % × centrality, which costs at most a quarter — an eye
  looking hard down at a phone must not drop out, it is the look the eyes
  are for), the 0.5 dropout, the 0.3 blink, the confidence-weighted fusion,
  and the constant-velocity Kalman fixations: a 3σ innovation starts a
  saccade, 150 ms of steady samples is the new fixation, the noise learnt
  from the fixations themselves.
- `head/gaze_fit.rs`: the eyeball model (per-eye bias, radius, depth behind
  the corners; the screen's size, centre and distance; the eyes' position
  from the head's pose; an eight-term second-order residual), fitted
  maximum-a-posteriori by Levenberg–Marquardt with each dot weighted as one
  look, checked leave-one-dot-out in degrees. The lean needs 2.5° and the
  dead zone. Samples and fit are version 2; the first pass's are dropped on
  load (Flynn's ten dots and his 0.68-half-screen fit with them).
- `head/eye_record.rs`: the recording and `--head-eval-eyes`.
- The tracker runs Accurate landmarks whenever the eyes are read; the
  whole-frame detector input is area-averaged when the frame is 2.5× the
  input both ways (only 1080p), the first pass's open item; the Check step
  has *Save my eye crops for tuning*; Follow the dot says when the eyes are
  too small to the camera.

**Default iris source: MediaPipe Iris**, until a recording says otherwise:
it sees the eye at three times the mesh's pixels, costs half as much, and
was built for exactly this. `[head.gaze] iris_source = "mesh"` switches.

**Open, and Flynn's:** follow the dots with *Save my eye crops for tuning*
on, then `race-overlay.exe --head-eval-eyes=%APPDATA%\race\eye-recordings`:
its verdict picks the source and says whether the 2.5° holds on this camera.
Then a seated `--head-dump=60` for the live noise.

**Second eye pass, release build (2026-10-11, 14:55).** `--head-bench`:
MediaPipe Iris 1.88 ms per eye (p95 3.27); the face mesh 10.4 ms a frame;
Accurate landmarks 9.6 ms. `mnv3_gaze32_split_opt.onnx` removed from
`assets/models/`. The overlay runs on it. Owed: Flynn's recorded Follow-the-dot
run and `--head-eval-eyes`, which choose the iris source and give the first
real-eye miss in degrees; and a seated `--head-dump=60` for live noise. Watch
for the tracker thread landing on efficiency cores: landmarks plus both eyes
there is ~33 ms, a whole 30 fps frame.

### Second pass, first real eyes (2026-10-11, afternoon)

Flynn followed the ten dots on the second pass. The Check step said: "your
gaze lands within about 5.7° of where you look — 34 % of the screen's width;
the lean needs 2.5°". The ten dots' stored rows, read directly:

| | centre dot | far-left vs far-right (±0.85) | within-dot noise at the edges |
| --- | --- | --- | --- |
| right eye, across | sd 0.004 | span ≈ 0.07 eye widths | 0.04–0.05 |
| left eye, across | sd 0.006 | span ≈ 0.11 | 0.05–0.08 |
| both, down (±0.80) | | span ≈ 0.015 | 0.005–0.013 |

A seated `--head-dump` the same hour: eye 45 px corner to corner, iris 0.44
of it, rest noise **0.025** eye widths across (right alone 0.034, left 0.036)
— against **0.010** on the first pass's frame. So the second pass reads
*noisier at rest* and its edge-to-edge span is a third of the 0.31 the
geometry predicts, and the noise grows tenfold at the edge dots. The fit is
not the problem; the reading is. Two causes, both in the reading frame: the
iris is read against the iris model's *own* contour corners, which jitter
frame to frame and slide toward the iris at extreme gaze (cancelling the
signal), where the first pass's frame was the slower landmark corners; and
±0.85 of a 34-inch screen at 70 cm is a ~28° eye rotation, at which the iris
is foreshortened and half under the canthus. Head yaw sat at 7–13° through
the run: the camera is off to one side. Third pass below.

### The eyes, third pass (2026-10-11, late afternoon)

Built as "Eyes, third pass" describes; debug builds and console modes only,
the settings file and registry untouched. Every dump found the camera
**held by another app and shared at 1920×1080 NV12, 30 fps** — the overlay
was not running — so the eyes' format was whatever that app chose.

**The gate, seated `--head-dump=30`** (debug build, Flynn at the desk but
coming and going — two runs saw no face at all):

| run | eye, corner to corner (frame) | rest noise across, both eyes | right / left alone |
| --- | --- | --- | --- |
| before, the second pass's build (15:10) | 52 px (network corners) | 0.0077 | 0.0064 / 0.0141 |
| first third-pass build, an active run | 59/55 px (held canthi) | 0.0190 — every frame alike: raw 0.0176, network corners 0.0179 | 0.0295 / 0.0186 |
| canthi held and One-Euro-filtered | 63/64 px | 0.0078; raw 0.0063, second pass whole 0.0070 | 0.0073 / 0.0103 |
| held, filtered, against following | 65/68 px | 0.0088 filtered, 0.0061 following, 0.0054 raw | |
| held canthi following the head frame (as shipped) | 64.5/68.3 px, iris radius 12.2/13.9 px, ellipse 0.96/0.90 | 0.0055 — passed; raw 0.0053, second pass whole 0.0053, filtered 0.0068 | 0.0065 / 0.0089 |
| **the final build, Flynn still for most of it** (520 of 537 frames tracked) | **55.2/57.9 px**, iris radius 10.9/11.6 px, ellipse 0.95/0.91 | **0.0050 — passed**; raw 0.0051, second pass whole 0.0059, network corners 0.0065, filtered 0.0065 | 0.0067 / 0.0075 |

What the comparison says, all within single runs so the conditions are
shared:

- **The noise is measurement, not the eyes moving**: the two eyes'
  half-difference is as noisy as their mean in every window, so it is
  independent per eye. It varies threefold between runs (lighting, how
  much Flynn moved), which is why the gate needs side-by-side frames.
- **The frame no longer adds noise**: in the final run's still stretches
  (yaw σ 0.04–0.43°, 2-second windows) the live reading's noise is
  0.0041–0.0051 against raw landmarks' 0.0038–0.0061 and the second pass's
  0.0044–0.0111; in moving stretches of the run before it stays with raw
  (0.0084–0.0090 against 0.0063–0.0111) where the filtered canthi lagged to
  0.0126–0.0148.
- **A One Euro filter on the corners was worse**, and was taken out: part of
  what moves the iris frame to frame is the head itself, which the canthi
  share and a filter takes out of them (`head::canthi`).
- **The iris itself dominates**: its centre jitters 0.6–1.0 px a frame at
  rest (2.5 px in the active run) against 0.4 px for the held canthi, and
  the network's own centre jitters exactly as much as the least-squares
  circle (0.57/0.75 px both, final run): the circle costs nothing and buys
  little.

What this pass cannot say yet: whether the span at the dots comes back.
Rest noise was never the second pass's failure — the span and the edge
dots were — and the held canthi beat raw landmark canthi only if the
landmark model's corners also slide toward the iris at the edge of a look.
At 0.0055 eye widths (about 0.85° of eye turn a frame, both eyes, ~0.2°
over a dot's held second) the noise leaves room for 2.5°; a synthetic
driver whose network corners slide two fifths of the way with the iris
(`eye_record` tests) reads 0.35° leave-one-out against the held canthi and
2.32° in the second pass's frame.

**Tests**: 901 + 14 + 10 + 9 pass, 3 ignored (both network tests pass with
`--ignored`); clippy clean outside the known `iraceplan`, `licence`, `sync`
and `relative` errors.

**Open, and Flynn's**: *Set up → Follow the dot* again (ten dots, nearer
the middle now; the recording happens by itself and the Check step says
so), then `race-overlay.exe --head-eval-eyes=%APPDATA%\race\eye-recordings`:
its verdict names the reading with the smallest leave-one-out miss and its
spans say whether the held canthi brought the edge-to-edge span back
(0.07/0.11 eye widths in the second pass at ±0.85; the geometry says
about 0.24 at ±0.6). If raw canthi or the 4 s hold beat the live frame there, that is one
line in `head::canthi`; if the lids or the ellipse add nothing, one line in
`gaze_fit::LIVE_FEATURES`. A release build is owed.

### Third pass, the optics floor (2026-10-11, 16:20)

Flynn re-followed the dots (now at ±0.6) on the third pass, recording on.
`--head-eval-eyes` over the recording, eleven reading variants: every one
sees a left-to-right iris shift of **0.05 eye widths** between the far dots
(both eyes, every frame) against a within-dot wander of 0.02 at the centre
and 0.04–0.05 at the sides; vertical shift 0.015. Leave-one-dot-out misses
7–26°, the live variant (held canthi + lids + ellipse) best at **6.97°**.
The reading frame no longer matters: all frames agree on the span, so the
signal itself is small. Measured on the saved crops independently of any
model (a dark-blob centroid over ~70 frames per dot): the eye moved about
**7 frame pixels** between the far dots and under 2 between top and bottom;
crops average 165–172/255 brightness (washed out) and are visibly soft.

Why: the UGREEN is an **85° fixed-focus lens** (focus optimised near 51 cm,
per the maker's own CM647 copy) at roughly 70 cm. At that geometry 1920
pixels span ~1.3 m of scene, so an iris is ~18 px across and ±19° of eye
rotation moves it only ±6 px; one pixel of iris localisation is **~3° of
gaze**, and a blurred iris is localised to a pixel at best. The 2.5° target
is at this camera's physical floor at this distance; the 7° measured is
about twice that floor. No reading variant, model or fit changes the lens.

Two levers, in order of cost:

1. **Geometry.** Closer and narrower. The same camera at ~45–50 cm (its focus
   sweet spot, mounted at the base of the screen) doubles the pixels per
   degree and sharpens the image: ~1.5° per pixel. A camera with a 65–70°
   lens, 4K sensor and autofocus (Logitech Brio class, 65° mode) at 60 cm
   gives ~45 px per cm: an iris of ~50 px, ±17 px per ±19°, well under a
   degree per pixel — "state of the art on a webcam" is mostly that lens.
   A dedicated infrared tracker (Tobii Eye Tracker 5, native in iRacing)
   is the hardware answer for sub-degree without any of this.
2. **Software, within the floor.** What is left to do without a new camera:
   tell the driver, in the camera step, how big their eyes are to the
   camera and what to change ("eyes 57 px wide; closer or a narrower lens
   gets you under 30 px per eye… aim for 100"); a **rough lean** that uses
   the coarse signal honestly — three zones (left third, middle, right
   third) from fixation-averaged gaze with hysteresis, offered when the
   miss is inside a third of the half-screen rather than 2.5°, labelled as
   rough; sub-pixel iris localisation from the crop's own dark blob fused
   with the model's centre; and an exposure nudge (−1 EV) when the face
   reads over 160/255, since the washed-out skin halves iris contrast.

The precise lean stays gated at 2.5°; the rough lean is the product for this
camera at this distance, if Flynn wants it.

### Within the floor: what shipped (2026-10-11, 17:00)

Built on the recording above (`head/optics.rs` and friends):

- **Camera guidance.** The camera step and the front page say "eyes N px
  wide" (scaled to the eyes' 1080p format) and what that allows — under 40
  px "too far for eye tracking; head tracking is fine", 40–90 "rough eye
  tracking only: closer, or a narrower lens", over 90 "good" — and "too much
  light on your face" over 160/255. The bands are a minimum: the measured
  miss in Check still decides.
- **Exposure nudge.** With the eyes on and the face over 160/255 for 3 s, one
  stop less exposure through `VideoDeviceController.Exposure`; automatic
  again when the eyes go off, the face drops under 100/255, or the camera
  closes; a marker in `%TEMP%` restores it after a crash. The UGREEN reports
  the control (auto, −6, range −13…−1). Not yet exercised live.
- **Sub-pixel iris (dark blob fused with the model) — off.** On the recording
  it was worse: 11.65° fused, 12.17° alone, against 6.97° live; on these
  washed-out crops the darkest pixels sit at 0.61 of the mean, so the blob is
  found on fewer than a third of the crops. One constant turns it on.
- **Rough lean.** A "Rough" toggle in the LEAN row: both-eye fixations of
  300 ms+, three zones, 200 ms and 15 % hysteresis, the full Subtle/Natural
  amount. Offered by Check when the miss *across* is within a third of the
  half-screen (~10° on this screen).
- **The recording qualifies for neither lean.** Miss across 0.54
  half-screens live, 0.38 for the best reading (the face mesh against its
  own corners); the rough gate wants 0.33. And the Check's "6.97°" is in
  the fit's own idea of the screen (20° × 34°); in real screen terms the
  miss is ~31 % of the width, ~18°. The reading moved **3.0 px** between
  the ±0.6 dots where the eyeball geometry says ~14. During the agent's own
  dump Flynn's eyes measured 36–40 px: further back still.

So, honestly: with this camera at this distance, eye tracking does not work,
and the software now says so to the driver in pixels. The next measurement
that can change the verdict is a camera at ~50 cm or a narrower lens —
`--head-eval-eyes` and the Check step qualify any new setup the same way.
