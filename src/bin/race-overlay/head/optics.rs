// Rust guideline compliant 2026-02-16

//! What the camera's optics leave the eyes: how many pixels an eye gets,
//! what that allows, and how the face is lit.
//!
//! Pixels set the eyes' error before any network or fit does (the plan's
//! "Third pass, the optics floor", 2026-10-11). Flynn's UGREEN — an 85°
//! fixed-focus lens, sharpest near 51 cm, used at about 70 cm in 1920×1080
//! — gives each eye 57 pixels corner to corner and an iris 18–20 across,
//! soft and washed out (crops at 165–172 of 255). One pixel of iris is
//! about 3° of the eye's turn ([`degrees_per_pixel`]), and between dots
//! ±19° apart the readings moved 3–7 pixels; the best of eleven ways of
//! reading his dots missed them by 7° as the fit saw the screen — 31 % of
//! its width — against the precise lean's 2.5°. No reading, model or fit
//! changes the lens, so this module says so, and does the one thing
//! software can about the light:
//!
//! - **Eye size** ([`EyeSize`]): the setup assistant's camera step and the
//!   front page's status line say how wide the eyes are to the camera and
//!   what that allows — too far for eye tracking, rough only, or good — in
//!   words that name the lever: the camera closer, or a narrower lens.
//! - **Light** ([`washed_out`]): a face whose eye crops read over
//!   [`WASHED_OUT`] of 255 is "too much light on your face": the skin and
//!   sclera crowd the iris's contrast.
//! - **The exposure nudge** ([`Nudge`]): with the eyes on and the face
//!   washed out, the camera is asked for one stop less exposure
//!   (`head::capture` does the asking), and given its own automatic
//!   exposure back when the eyes go off — or when the face then reads too
//!   dark, the room's light having changed.
//! - **What the camera sees** ([`Seen`], [`EyeView`]): the tracker's running
//!   average of the eyes' width, the iris's radius and the crops' light,
//!   published in the status for all of the above and for `--head-dump`.

use super::gaze_fit::EYEBALL_RADIUS;

/// Where a fixation's iris sits, as an error in pixels: the eyes'
/// resolution budget, and what [`EyeSize`]'s bands are worked out from.
///
/// One frame places a webcam iris to about 2 pixels: the readings' wander
/// within a held dot on Flynn's recording was 0.025 eye widths at the
/// centre and 0.05 at the sides — 1.4 to 2.9 px of a 57-pixel eye — and the
/// network's own centre jitters 0.6–1.0 px a frame even at rest. The two
/// eyes' errors are independent (the third pass: their half-difference is
/// as noisy as their mean), so a fixation read with both is good to
/// 2 / √2 ≈ 1.4 px. More frames take little more off: what carries from
/// frame to frame (the blur, the network's pull toward the middle of the
/// eye, the canthi) does not average away. Measured on the same recording
/// (`--head-eval-eyes`, 2026-10-11): the leave-one-dot-out miss across,
/// turned into iris pixels, was 1.35 px.
const FIXATION_ERROR_PX: f32 = 1.4;

/// Eyes at least this wide, corner to corner in pixels, are good for eye
/// tracking: a fixation's error, [`FIXATION_ERROR_PX`] of
/// [`degrees_per_pixel`], is then within the precise lean's 2.5° —
/// 1.4 × 1.72° = 2.4° at 90 px (2.5° exactly at 87). A single frame would
/// need about 125 px (2 px × 1.24°), which the lean never acts on: it
/// follows fixations. In practice: the UGREEN at about 45 cm, or a camera
/// with a 65–70° lens at 60–70 cm.
///
/// Necessary, not sufficient: it is what the pixels allow a reading that
/// moves as far as the eyeball does. On Flynn's soft, washed-out crops the
/// reading moved 3 px between the dots ±19° apart where the eyeball says
/// 14 — `MediaPipe` Iris sees a 64-pixel crop whatever the eye's size, so
/// past about 28 px more pixels buy it sharpness and less noise, not
/// finer steps — and the Check step's measured miss, not the eyes' size,
/// decides the lean.
pub const GOOD_EYE_PX: f32 = 90.0;

/// Eyes narrower than this, in pixels, are too far for eye tracking at
/// all: at 40 px one pixel of iris is 3.9°, a fixation's error 5.4°, and
/// its spread either way (twice that, 11°) passes a third of the
/// half-screen — about 10° on a 34-inch screen at 70 cm, and 8° on a
/// 27-inch at 67 cm — so even the rough lean's three zones
/// (`mapping::Zones`) would be told apart by chance, however well the
/// pixels were read. The head's pose needs no such pixels: head tracking
/// is fine at any of these sizes.
pub const ROUGH_EYE_PX: f32 = 40.0;

/// A face whose eye crops average more than this on the 0–255 scale is
/// washed out: Flynn's measured 165–172 with the iris visibly grey against
/// the skin, where a well-exposed face sits at 100–140.
pub const WASHED_OUT: f32 = 160.0;

/// Once nudged, a face reading under this is too dark — the room's light
/// has dropped — and the camera is given its automatic exposure back. Well
/// under what one stop takes a washed-out face to (160 is about 117 after
/// it, through a camera's 2.2 gamma), so a nudge never undoes itself.
pub const TOO_DARK: f32 = 100.0;

/// How long the face must have read washed out (or, nudged, too dark),
/// in milliseconds, before the exposure is changed: a hand or a passing
/// light is not the room.
const NUDGE_AFTER_MS: u64 = 3000;

/// After a change of exposure the camera's own settle and [`Seen`]'s
/// average take this long, in milliseconds, before the light is judged
/// again.
const NUDGE_SETTLE_MS: u64 = 3000;

/// After the exposure is given back for a dark face, no nudge for this
/// long, in milliseconds: the room is changing, and a camera chasing it
/// every few seconds would be worse than a washed-out face.
const NUDGE_REST_MS: u64 = 60_000;

/// [`Seen`]'s time constant, in seconds: a second of frames, steady enough
/// to read off a status line, quick enough to follow the driver moving the
/// camera.
const SEEN_SECS: f32 = 1.0;

/// Nothing seen for this long, in milliseconds, and [`Seen`] has nothing
/// to say: the face was lost.
const SEEN_STALE_MS: u64 = 1000;

/// One pixel of iris position, in degrees of the eye's turn, for an eye
/// `eye_px` pixels from corner to corner.
///
/// The iris centre turns on a ball of [`EYEBALL_RADIUS`] eye widths, so a
/// degree moves it `radius × eye_px × π / 180` pixels: 0.37 px on a
/// 57-pixel eye, one pixel 2.7° — the "about 3°" measured on Flynn's rig.
/// Infinite for an eye of no width.
#[must_use]
pub fn degrees_per_pixel(eye_px: f32) -> f32 {
    #[expect(clippy::cast_possible_truncation, reason = "an anatomical constant of order one")]
    let radius = EYEBALL_RADIUS as f32;
    let per_degree = radius * eye_px * std::f32::consts::PI / 180.0;
    if per_degree.is_finite() && per_degree > 0.0 { 1.0 / per_degree } else { f32::INFINITY }
}

/// How far off a fixation read on eyes `eye_px` wide can be expected to
/// be, in degrees of the eye's turn, by what the pixels allow:
/// [`FIXATION_ERROR_PX`] of [`degrees_per_pixel`]. A floor, not a forecast
/// — see [`GOOD_EYE_PX`].
#[must_use]
pub fn fixation_error_deg(eye_px: f32) -> f32 {
    FIXATION_ERROR_PX * degrees_per_pixel(eye_px)
}

/// What eyes of a size allow — see [`GOOD_EYE_PX`] and [`ROUGH_EYE_PX`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EyeSize {
    /// Under [`ROUGH_EYE_PX`]: head tracking only.
    TooFar,
    /// Enough for the rough lean's three zones, not for the precise lean.
    Rough,
    /// From [`GOOD_EYE_PX`]: the precise lean is within reach.
    Good,
}

impl EyeSize {
    /// The size class of eyes `eye_px` wide, corner to corner.
    #[must_use]
    pub fn of(eye_px: f32) -> Self {
        if eye_px >= GOOD_EYE_PX {
            Self::Good
        } else if eye_px >= ROUGH_EYE_PX {
            Self::Rough
        } else {
            Self::TooFar
        }
    }

    /// What it means, in the driver's words.
    #[must_use]
    pub fn advice(self) -> &'static str {
        match self {
            Self::TooFar => "too far for eye tracking; head tracking is fine",
            Self::Rough => "rough eye tracking only: move the camera closer (about 50 cm) or use a narrower lens",
            Self::Good => "good for eye tracking",
        }
    }
}

/// Whether eye crops reading `light` (0–255) are washed out.
#[must_use]
pub fn washed_out(light: f32) -> bool {
    light > WASHED_OUT
}

/// The eyes to the camera in one phrase — "eyes 57 px wide — rough eye
/// tracking only: …" — and "too much light on your face" after it when
/// `light` says so.
#[must_use]
pub fn describe(eye_px: f32, light: Option<f32>) -> String {
    let mut words = format!("eyes {eye_px:.0} px wide \u{2014} {}", EyeSize::of(eye_px).advice());
    if light.is_some_and(washed_out) {
        words.push_str("; too much light on your face");
    }
    words
}

/// What the camera sees of the eyes, averaged over the last second.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EyeView {
    /// The eyes' width corner to corner — both eyes' landmark canthi,
    /// averaged — in the frame's pixels.
    pub eye_px: f32,
    /// The width of the frame those pixels are of.
    pub frame_width: usize,
    /// The iris's radius in pixels, while the eyes are read.
    pub iris_px: Option<f32>,
    /// The eye crops' mean brightness, 0–255.
    pub light: f32,
}

impl EyeView {
    /// The eyes' width in a frame `width` pixels wide: the eyes' own
    /// format (`head::capture`) when the camera runs in another — head
    /// tracking alone takes a smaller one — else as seen.
    #[must_use]
    pub fn eye_px_at(&self, width: Option<u32>) -> f32 {
        let seen = f32::from(u16::try_from(self.frame_width).unwrap_or(u16::MAX));
        match width {
            Some(width) if seen > 0.0 => self.eye_px * f32::from(u16::try_from(width).unwrap_or(u16::MAX)) / seen,
            _ => self.eye_px,
        }
    }
}

/// The tracker's running averages behind [`EyeView`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Seen {
    view: Option<EyeView>,
    /// When the eyes' width and the light were last seen.
    last_ms: u64,
    /// When the iris was last read.
    iris_ms: Option<u64>,
}

impl Seen {
    /// One tracked frame `frame_width` pixels wide: the eyes `eye_px` wide,
    /// their crops reading `light`. A new frame size starts afresh.
    pub fn observe(&mut self, now_ms: u64, eye_px: f32, light: f32, frame_width: usize) {
        if !(eye_px.is_finite() && light.is_finite()) {
            return;
        }
        let fresh = self
            .view
            .filter(|view| view.frame_width == frame_width && now_ms.saturating_sub(self.last_ms) <= SEEN_STALE_MS);
        self.view = Some(match fresh {
            Some(view) => {
                let pull = pull(now_ms.saturating_sub(self.last_ms));
                EyeView {
                    eye_px: view.eye_px + (eye_px - view.eye_px) * pull,
                    light: view.light + (light - view.light) * pull,
                    ..view
                }
            }
            None => EyeView { eye_px, frame_width, iris_px: None, light },
        });
        self.last_ms = now_ms;
    }

    /// The iris read on this frame, `iris_px` in radius.
    pub fn observe_iris(&mut self, now_ms: u64, iris_px: f32) {
        let Some(view) = self.view.as_mut().filter(|_| iris_px.is_finite()) else {
            return;
        };
        let known = view.iris_px.zip(self.iris_ms).filter(|(_, at)| now_ms.saturating_sub(*at) <= SEEN_STALE_MS);
        view.iris_px = Some(match known {
            Some((radius, at)) => radius + (iris_px - radius) * pull(now_ms.saturating_sub(at)),
            None => iris_px,
        });
        self.iris_ms = Some(now_ms);
    }

    /// What has been seen, if anything within the last second.
    #[must_use]
    pub fn view(&self, now_ms: u64) -> Option<EyeView> {
        let view = self.view.filter(|_| now_ms.saturating_sub(self.last_ms) <= SEEN_STALE_MS)?;
        let iris_fresh = self.iris_ms.is_some_and(|at| now_ms.saturating_sub(at) <= SEEN_STALE_MS);
        Some(EyeView { iris_px: view.iris_px.filter(|_| iris_fresh), ..view })
    }

    /// Forgets everything.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// An exponential average's pull for a step of `millis`.
fn pull(millis: u64) -> f32 {
    let seconds = f32::from(u16::try_from(millis).unwrap_or(u16::MAX)) / 1000.0;
    1.0 - (-seconds / SEEN_SECS).exp()
}

/// What the exposure nudge asks of the camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exposure {
    /// Leave it as it is.
    Hold,
    /// One stop less than the camera's own choice.
    Lower,
    /// Back to the camera's own automatic exposure.
    Restore,
}

/// The exposure nudge between looks, one per open camera — see the module
/// docs.
#[derive(Debug, Clone, Copy, Default)]
pub struct Nudge {
    /// When the exposure was lowered, while it is.
    lowered_at: Option<u64>,
    /// Since when the face has read washed out (or, lowered, too dark).
    since: Option<u64>,
    /// No nudge before this, after a dark face gave the exposure back.
    rest_until: Option<u64>,
    /// The camera would not: nothing more is asked of it.
    declined: bool,
}

impl Nudge {
    /// One look at `now_ms`: whether the eyes are on (the camera opened in
    /// their format) and the face's light, if a face is seen.
    pub fn step(&mut self, now_ms: u64, eyes_on: bool, light: Option<f32>) -> Exposure {
        if let Some(lowered_at) = self.lowered_at {
            if !eyes_on {
                *self = Self { declined: self.declined, ..Self::default() };
                return Exposure::Restore;
            }
            let settled = now_ms.saturating_sub(lowered_at) >= NUDGE_SETTLE_MS;
            if !self.held(now_ms, settled && light.is_some_and(|light| light < TOO_DARK)) {
                return Exposure::Hold;
            }
            *self = Self { rest_until: Some(now_ms + NUDGE_REST_MS), ..Self::default() };
            return Exposure::Restore;
        }
        let resting = self.rest_until.is_some_and(|until| now_ms < until);
        let washed = eyes_on && !self.declined && !resting && light.is_some_and(washed_out);
        if !self.held(now_ms, washed) {
            return Exposure::Hold;
        }
        self.lowered_at = Some(now_ms);
        self.since = None;
        Exposure::Lower
    }

    /// The camera declined to lower its exposure: it is not asked again.
    pub fn declined(&mut self) {
        self.declined = true;
        self.lowered_at = None;
    }

    /// Whether the exposure is lowered.
    #[cfg(test)]
    #[must_use]
    pub fn lowered(&self) -> bool {
        self.lowered_at.is_some()
    }

    /// Whether `condition` has held for [`NUDGE_AFTER_MS`], counting it.
    fn held(&mut self, now_ms: u64, condition: bool) -> bool {
        if !condition {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now_ms);
        now_ms.saturating_sub(since) >= NUDGE_AFTER_MS
    }
}

#[cfg(test)]
mod tests {
    use super::super::gaze_fit::LEAN_MISS_DEG;
    use super::*;

    #[test]
    fn one_pixel_is_about_three_degrees_on_a_57_pixel_eye() {
        let at_57 = degrees_per_pixel(57.0);
        assert!((2.6..3.0).contains(&at_57), "{at_57}");
        assert!((degrees_per_pixel(114.0) * 2.0 - at_57).abs() < 1e-4, "inversely with the eye's width");
        assert!(degrees_per_pixel(0.0).is_infinite());
    }

    #[test]
    fn the_bands_follow_from_a_fixations_error() {
        let fixation = fixation_error_deg;
        assert!(fixation(GOOD_EYE_PX) <= LEAN_MISS_DEG, "good eyes reach the precise lean: {}", fixation(GOOD_EYE_PX));
        assert!(fixation(GOOD_EYE_PX - 5.0) > LEAN_MISS_DEG - 0.15, "and not by much more than they need");
        let spread = 2.0 * fixation(ROUGH_EYE_PX);
        assert!(
            (9.5..12.0).contains(&spread),
            "at the rough edge a fixation spreads a third of a half-screen: {spread}"
        );
        assert_eq!(EyeSize::of(39.9), EyeSize::TooFar);
        assert_eq!(EyeSize::of(57.0), EyeSize::Rough);
        assert_eq!(EyeSize::of(90.0), EyeSize::Good);
    }

    #[test]
    fn the_words_say_the_size_what_it_means_and_the_light() {
        assert_eq!(
            describe(57.4, Some(168.0)),
            "eyes 57 px wide \u{2014} rough eye tracking only: move the camera closer (about 50 cm) or use a narrower \
             lens; too much light on your face"
        );
        assert_eq!(
            describe(31.0, Some(120.0)),
            "eyes 31 px wide \u{2014} too far for eye tracking; head tracking is fine"
        );
        assert_eq!(describe(104.0, None), "eyes 104 px wide \u{2014} good for eye tracking");
    }

    #[test]
    fn what_is_seen_is_averaged_forgotten_and_scaled_to_the_eyes_format() {
        let mut seen = Seen::default();
        assert!(seen.view(0).is_none());
        for frame in 0..60_u64 {
            seen.observe(frame * 33, 28.0, 150.0, 960);
            seen.observe_iris(frame * 33, 4.5);
        }
        let view = seen.view(60 * 33).expect("seen");
        assert!((view.eye_px - 28.0).abs() < 1e-3 && (view.light - 150.0).abs() < 1e-3, "{view:?}");
        assert_eq!(view.iris_px, Some(4.5));
        assert!((view.eye_px_at(Some(1920)) - 56.0).abs() < 1e-3, "twice as wide at full resolution");
        assert!((view.eye_px_at(None) - 28.0).abs() < 1e-3);
        seen.observe(2100, 32.0, 170.0, 960);
        let moved = seen.view(2100).expect("seen");
        assert!(moved.eye_px > 28.0 && moved.eye_px < 32.0, "a step is averaged in: {moved:?}");
        assert!(seen.view(2100 + SEEN_STALE_MS + 1).is_none(), "a lost face says nothing");
        seen.observe(5000, 60.0, 120.0, 1920);
        assert!((seen.view(5000).expect("seen").eye_px - 60.0).abs() < 1e-3, "a new frame size starts afresh");
        assert_eq!(seen.view(5000).and_then(|view| view.iris_px), None, "an iris not read lately is not shown");
    }

    /// Steps `nudge` every 250 ms for `millis` from `*now`, and returns
    /// what it asked for other than holding.
    fn run(nudge: &mut Nudge, now: &mut u64, millis: u64, eyes: bool, light: Option<f32>) -> Vec<Exposure> {
        let mut asked = Vec::new();
        for _ in 0..millis / 250 {
            *now += 250;
            let step = nudge.step(*now, eyes, light);
            if step != Exposure::Hold {
                asked.push(step);
            }
        }
        asked
    }

    #[test]
    fn a_washed_out_face_is_nudged_once_and_given_back_when_the_eyes_go_off() {
        let (mut nudge, mut now) = (Nudge::default(), 0);
        assert!(run(&mut nudge, &mut now, 10_000, false, Some(170.0)).is_empty(), "the eyes off: nothing");
        assert!(run(&mut nudge, &mut now, 2500, true, Some(170.0)).is_empty(), "not before three seconds");
        assert_eq!(run(&mut nudge, &mut now, 1000, true, Some(170.0)), [Exposure::Lower]);
        assert!(nudge.lowered());
        assert!(run(&mut nudge, &mut now, 10_000, true, Some(118.0)).is_empty(), "lowered once, and it holds");
        assert_eq!(run(&mut nudge, &mut now, 500, false, Some(118.0)), [Exposure::Restore], "eyes off: given back");
        assert!(!nudge.lowered());
        assert!(run(&mut nudge, &mut now, 5000, true, Some(150.0)).is_empty(), "a well-lit face is left alone");
    }

    #[test]
    fn a_face_gone_dark_gets_the_cameras_own_exposure_back_and_a_rest() {
        let (mut nudge, mut now) = (Nudge::default(), 0);
        assert_eq!(run(&mut nudge, &mut now, 5000, true, Some(175.0)), [Exposure::Lower]);
        assert_eq!(run(&mut nudge, &mut now, 10_000, true, Some(80.0)), [Exposure::Restore], "the room went dark");
        assert!(run(&mut nudge, &mut now, 10_000, true, Some(175.0)).is_empty(), "and no new nudge straight away");
        assert_eq!(run(&mut nudge, &mut now, 60_000, true, Some(175.0)), [Exposure::Lower], "but after a minute");
        let (mut declined, mut now) = (Nudge::default(), 0);
        declined.declined();
        assert!(run(&mut declined, &mut now, 10_000, true, Some(200.0)).is_empty(), "a camera that would not");
    }
}
