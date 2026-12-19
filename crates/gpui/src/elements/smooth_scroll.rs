//! Smooth scrolling (Astryx patch R43) and the motion of scroll snapping (Astryx patch R42).
//!
//! The curves are ports of Chromium's: `cc/animation/scroll_offset_animation_curve.cc` (with
//! its factory and `cc/base/features.cc`'s programmatic curve), `cc/input/snap_fling_curve.cc`
//! and `cc/input/snap_fling_controller.cc`, and the cubic Bézier of `ui/gfx/geometry/
//! cubic_bezier.cc` (Copyright The Chromium Authors, BSD-3-Clause), at Chromium's main
//! branch of 2026-11.
//!
//! - A programmatic smooth scroll (CSS `scroll-behavior: smooth`, `scrollTo`, `scrollBy`,
//!   `scrollIntoView` and the snapping that follows a key or a script) eases along
//!   `cubic-bezier(0.4, 0, 0, 1)` for `sqrt(distance) / 60` seconds, at most 1.5 s: desktop
//!   Chromium's `kProgrammaticScrollAnimationOverride` with the `kDeltaBased` duration.
//! - The snap after a gesture, or a wheel's notch in a snap container, eases along
//!   `ease-in-out` for 12 frames at 60 Hz below 120 px, down to 6 frames from 480 px:
//!   `kMouseWheel`'s `kInverseDelta` duration. A new notch retargets it, keeping its
//!   velocity, as `UpdateTarget` does.
//! - A wheel's notch or a key that snaps nothing glides (Astryx patch R79):
//!   `cubic-bezier(0.4, 0.8, 0.6, 1)` for 9 frames at 60 Hz (150 ms), from the event; the next
//!   notch or key goes on from its target, keeping the velocity (`UpdateTarget`).
//! - A fling in a snap container is replaced by `SnapFlingCurve`: a geometric decay of 0.92 a
//!   16 ms frame toward the snap position its momentum predicts.

use std::time::Duration;

use scheduler::Instant;

use super::scroll_snap::{SnapContainer, SnapKind, SnapStrategy, SnapTargets};
use crate::{Point, point};

/// `gfx::CubicBezier`: a timing curve from (0, 0) to (1, 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Bezier {
    ax: f64,
    bx: f64,
    cx: f64,
    ay: f64,
    by: f64,
    cy: f64,
}

/// `kBezierEpsilon`.
const BEZIER_EPSILON: f64 = 1e-7;
/// `kMaxNewtonIterations`.
const MAX_NEWTON_ITERATIONS: usize = 4;

impl Bezier {
    pub fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        let cx = 3. * x1;
        let bx = 3. * (x2 - x1) - cx;
        let ax = 1. - cx - bx;
        let cy = 3. * y1;
        let by = 3. * (y2 - y1) - cy;
        let ay = 1. - cy - by;
        Self {
            ax,
            bx,
            cx,
            ay,
            by,
            cy,
        }
    }

    fn sample_x(&self, t: f64) -> f64 {
        ((self.ax * t + self.bx) * t + self.cx) * t
    }

    fn sample_y(&self, t: f64) -> f64 {
        ((self.ay * t + self.by) * t + self.cy) * t
    }

    fn derivative_x(&self, t: f64) -> f64 {
        (3. * self.ax * t + 2. * self.bx) * t + self.cx
    }

    fn derivative_y(&self, t: f64) -> f64 {
        (3. * self.ay * t + 2. * self.by) * t + self.cy
    }

    /// `SolveCurveX`: the curve's parameter where its x is `x`: Newton's method, then
    /// bisection.
    fn solve_curve_x(&self, x: f64) -> f64 {
        let mut t = x;
        for _ in 0..MAX_NEWTON_ITERATIONS {
            let error = self.sample_x(t) - x;
            if error.abs() < BEZIER_EPSILON {
                return t;
            }
            let derivative = self.derivative_x(t);
            if derivative.abs() < BEZIER_EPSILON {
                break;
            }
            t -= error / derivative;
        }
        let (mut low, mut high) = (0.0f64, 1.0f64);
        t = x.clamp(0., 1.);
        for _ in 0..64 {
            let value = self.sample_x(t);
            if (value - x).abs() < BEZIER_EPSILON {
                return t;
            }
            if x > value {
                low = t;
            } else {
                high = t;
            }
            t = (high - low) / 2. + low;
        }
        t
    }

    /// `Solve`: the curve's y where its x is `x`.
    pub fn value(&self, x: f64) -> f64 {
        let x = x.clamp(0., 1.);
        if x == 0. || x == 1. {
            return x;
        }
        self.sample_y(self.solve_curve_x(x))
    }

    /// `Slope`: dy/dx where the curve's x is `x`.
    pub fn slope(&self, x: f64) -> f64 {
        let t = self.solve_curve_x(x.clamp(0., 1.));
        let dx = self.derivative_x(t);
        let dy = self.derivative_y(t);
        if dx == 0. && dy == 0. {
            return 0.;
        }
        let slope = dy / dx;
        if slope.is_finite() {
            slope
        } else if slope > 0. {
            f64::MAX
        } else {
            f64::MIN
        }
    }
}

/// `kDurationDivisor`: frames to seconds.
const DURATION_DIVISOR: f64 = 60.;
/// `kEaseInOutControlPoints`: CSS `ease-in-out`.
const EASE_IN_OUT: (f64, f64, f64, f64) = (0.42, 0., 0.58, 1.);
/// Desktop Chromium's programmatic scroll curve (`kProgrammaticScrollAnimationOverride`).
const PROGRAMMATIC_CURVE: (f64, f64, f64, f64) = (0.4, 0., 0., 1.);
/// Its longest animation, `max_animation_duration`.
const PROGRAMMATIC_MAX_DURATION: f64 = 1.5;
const INVERSE_DELTA_RAMP_START_PX: f64 = 120.;
const INVERSE_DELTA_RAMP_END_PX: f64 = 480.;
const INVERSE_DELTA_MIN_DURATION: f64 = 6.;
const INVERSE_DELTA_MAX_DURATION: f64 = 12.;
const INVERSE_DELTA_SLOPE: f64 = (INVERSE_DELTA_MIN_DURATION - INVERSE_DELTA_MAX_DURATION)
    / (INVERSE_DELTA_RAMP_END_PX - INVERSE_DELTA_RAMP_START_PX);
const INVERSE_DELTA_OFFSET: f64 =
    INVERSE_DELTA_MAX_DURATION - INVERSE_DELTA_RAMP_START_PX * INVERSE_DELTA_SLOPE;
/// `kEpsilon`.
const CURVE_EPSILON: f64 = 0.01;
/// Astryx patch R79: a wheel notch's glide outside a snap container lasts 9 frames at 60 Hz
/// (150 ms), eased out.
const GLIDE_DURATION: f64 = 9.;
/// Its curve, `cubic-bezier(0.4, 0.8, 0.6, 1)`: it starts at twice its mean speed and comes to
/// rest at its target. A retarget keeps the velocity through the first control point's height
/// (`x1 * slope`), held at most 1 so a glide never runs past its target, and at least `x1`: a
/// segment starts no slower than its mean speed, so a notch that turns the glide around moves
/// the page the other way in the next frame (as Chromium restarts a reversed wheel animation).
const GLIDE_CURVE: (f64, f64, f64, f64) = (0.4, 0.8, 0.6, 1.);

/// `ScrollOffsetAnimationCurve::ScrollType`, which picks the curve and its duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CurveKind {
    /// `kProgrammatic` with `kDeltaBased` durations.
    Programmatic,
    /// `kMouseWheel` with `kInverseDelta` durations: wheel notches and the snap after a
    /// gesture.
    MouseWheel,
    /// Astryx patch R79: a wheel's notches outside a snap container, eased out over a
    /// constant 150 ms.
    Glide,
}

fn maximum_dimension(delta: Point<f32>) -> f64 {
    if delta.x.abs() > delta.y.abs() {
        delta.x as f64
    } else {
        delta.y as f64
    }
}

fn lerp(progress: f64, from: f32, to: f32) -> f32 {
    (from as f64 + (to as f64 - from as f64) * progress) as f32
}

/// `cc::ScrollOffsetAnimationCurve` of the ease-in-out type, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollCurve {
    kind: CurveKind,
    initial: Point<f32>,
    target: Point<f32>,
    timing: Bezier,
    total: f64,
    last_retarget: f64,
}

impl ScrollCurve {
    /// `CreateAnimation` then `SetInitialValue`.
    pub fn new(kind: CurveKind, initial: Point<f32>, target: Point<f32>) -> Self {
        Self {
            kind,
            initial,
            target,
            timing: Self::easing(kind, None),
            total: Self::segment_duration(kind, target - initial),
            last_retarget: 0.,
        }
    }

    /// `EaseInOutSegmentDuration`, in seconds.
    pub fn segment_duration(kind: CurveKind, delta: Point<f32>) -> f64 {
        let delta = maximum_dimension(delta).abs();
        let frames = match kind {
            CurveKind::Programmatic => delta
                .sqrt()
                .min(PROGRAMMATIC_MAX_DURATION * DURATION_DIVISOR),
            CurveKind::MouseWheel => (INVERSE_DELTA_OFFSET + delta * INVERSE_DELTA_SLOPE)
                .clamp(INVERSE_DELTA_MIN_DURATION, INVERSE_DELTA_MAX_DURATION),
            CurveKind::Glide => GLIDE_DURATION,
        };
        frames / DURATION_DIVISOR
    }

    /// `GetEasingFunction`.
    fn easing(kind: CurveKind, slope: Option<f64>) -> Bezier {
        let (x1, y1, x2, y2) = match kind {
            CurveKind::Programmatic => PROGRAMMATIC_CURVE,
            CurveKind::MouseWheel => EASE_IN_OUT,
            CurveKind::Glide => {
                let (x1, y1, x2, y2) = GLIDE_CURVE;
                let y1 = slope.map_or(y1, |slope| (x1 * slope).clamp(x1, 1.));
                return Bezier::new(x1, y1, x2, y2);
            }
        };
        match slope {
            // `EaseInOutWithInitialSlope`.
            Some(slope) => Bezier::new(x1, x1 * slope.clamp(-1000., 1000.), x2, y2),
            None => Bezier::new(x1, y1, x2, y2),
        }
    }

    pub fn target(&self) -> Point<f32> {
        self.target
    }

    /// The whole animation's length, in seconds.
    pub fn duration(&self) -> f64 {
        self.total
    }

    /// `GetValue`: the position `t` seconds in.
    pub fn value(&self, t: f64) -> Point<f32> {
        let duration = self.total - self.last_retarget;
        let t = t - self.last_retarget;
        if duration <= 0. || t >= duration {
            return self.target;
        }
        if t <= 0. {
            return self.initial;
        }
        let progress = self.timing.value(t / duration);
        point(
            lerp(progress, self.initial.x, self.target.x),
            lerp(progress, self.initial.y, self.target.y),
        )
    }

    /// `CalculateVelocity`, in pixels a second.
    fn velocity(&self, t: f64) -> f64 {
        let duration = self.total - self.last_retarget;
        if duration <= 0. {
            return 0.;
        }
        let slope = self.timing.slope((t - self.last_retarget) / duration);
        slope * (maximum_dimension(self.target - self.initial) / duration)
    }

    /// `UpdateTarget`: aims at `new_target` from `t` seconds in, keeping the velocity.
    pub fn update_target(&mut self, t: f64, new_target: Point<f32>) {
        let delayed_by = (self.last_retarget - t).max(0.);
        let t = t.max(self.last_retarget);
        if maximum_dimension(self.target - new_target).abs() < CURVE_EPSILON {
            self.target = new_target;
            return;
        }
        let current = self.value(t);
        let new_delta = new_target - current;
        if maximum_dimension(new_delta).abs() < CURVE_EPSILON {
            self.last_retarget = t;
            self.total = t;
            self.target = new_target;
            return;
        }
        let old_duration = self.total - self.last_retarget;
        if old_duration <= 0. {
            self.total = (Self::segment_duration(self.kind, new_delta) - delayed_by).max(0.);
            self.target = new_target;
            return;
        }
        // `EaseInOutBoundedSegmentDuration`, with `VelocityBasedDurationBound`.
        let velocity = self.velocity(t);
        let segment = (Self::segment_duration(self.kind, new_delta) - delayed_by).max(0.);
        let bound = {
            let new_max = maximum_dimension(new_delta);
            if velocity.abs() < CURVE_EPSILON {
                f64::MAX
            } else {
                let bound = new_max / velocity * 2.5;
                if bound < 0. { f64::MAX } else { bound }
            }
        };
        let new_duration = segment.min(bound);
        if new_duration < CURVE_EPSILON {
            self.target = new_target;
            self.total = t;
            return;
        }
        let new_slope = velocity * (new_duration / maximum_dimension(new_delta));
        self.timing = Self::easing(self.kind, Some(new_slope));
        self.initial = current;
        self.target = new_target;
        self.total = t + new_duration;
        self.last_retarget = t;
    }
}

/// `kDistanceEstimatorScalar` and `kRatio` off Android.
const FLING_RATIO: f64 = 0.92;
/// `kFrameTime`.
const FLING_FRAME: f64 = 0.016;
/// `kMaximumSnapDuration`.
const MAX_SNAP_DURATION: f64 = 5.;
/// `kMaxDecayFactor`.
const MAX_DECAY_FACTOR: f32 = 0.96;
/// `kMaxSlowDecayFactor`.
const MAX_SLOW_DECAY_FACTOR: f32 = 0.99;
/// `kMaxFramesToWaitForDecay`.
const MAX_FRAMES_TO_WAIT_FOR_DECAY: u32 = 3;

fn length(v: Point<f32>) -> f32 {
    (v.x * v.x + v.y * v.y).sqrt()
}

/// `SnapFlingCurve::EstimateDisplacement` with `kSnapFlingDecayPrediction` (on by default):
/// where momentum decaying as it has between its last two deltas would come to rest.
pub(crate) fn estimate_fling_displacement(
    current: Point<f32>,
    previous: Option<Point<f32>>,
    allow_slow_decay: bool,
) -> Option<Point<f32>> {
    let previous = previous?;
    let previous_length = length(previous);
    let current_length = length(current);
    if previous_length > 0. {
        let decay = current_length / previous_length;
        if decay < MAX_DECAY_FACTOR || (allow_slow_decay && decay < 1.) {
            let decay = decay.min(MAX_SLOW_DECAY_FACTOR);
            let scale = 1. / (1. - decay);
            return Some(point(current.x * scale, current.y * scale));
        }
    }
    None
}

/// `cc::SnapFlingCurve`: from where a fling was caught to its snap position, each 16 ms
/// frame moving 0.92 of the last.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SnapFlingCurve {
    start: Point<f32>,
    total_displacement: Point<f32>,
    total_distance: f64,
    first_delta: f64,
    duration: f64,
    ratio: Point<f64>,
    current_displacement: Point<f32>,
    finished: bool,
}

impl SnapFlingCurve {
    pub fn new(start: Point<f32>, target: Point<f32>) -> Self {
        let total_displacement = target - start;
        let total_distance = (total_displacement.x as f64).hypot(total_displacement.y as f64);
        // `EstimateFramesFromDistance`.
        let total_frames =
            (-(1. - total_distance * (1. - 1. / FLING_RATIO)).ln() / FLING_RATIO.ln()).ceil();
        // `CalculateFirstDelta`.
        let first_delta =
            total_distance * (1. - FLING_RATIO) / (1. - FLING_RATIO.powf(total_frames));
        let finished = total_distance == 0.;
        let ratio = if finished {
            point(0., 0.)
        } else {
            point(
                total_displacement.x as f64 / total_distance,
                total_displacement.y as f64 / total_distance,
            )
        };
        Self {
            start,
            total_displacement,
            total_distance,
            first_delta,
            duration: total_frames * FLING_FRAME,
            ratio,
            current_displacement: point(0., 0.),
            finished,
        }
    }

    pub fn target(&self) -> Point<f32> {
        self.start + self.total_displacement
    }

    #[cfg(test)]
    pub fn duration(&self) -> f64 {
        self.duration
    }

    /// `GetScrollDelta` then `UpdateCurrentOffset`, as a position: where the curve is `t`
    /// seconds after it began, and whether it is done.
    pub fn advance(&mut self, t: f64) -> (Point<f32>, bool) {
        if self.finished {
            return (self.target(), true);
        }
        let within_one_pixel = (self.current_displacement.x - self.total_displacement.x).abs() < 1.
            && (self.current_displacement.y - self.total_displacement.y).abs() < 1.;
        if t >= self.duration.min(MAX_SNAP_DURATION) || within_one_pixel {
            self.finished = true;
            self.current_displacement = self.total_displacement;
            return (self.target(), true);
        }
        // `GetCurrentCurveDistance`.
        let frame = t / FLING_FRAME + 1.;
        let distance = (self.first_delta * (1. - FLING_RATIO.powf(frame)) / (1. - FLING_RATIO))
            .min(self.total_distance);
        self.current_displacement = point(
            (distance * self.ratio.x) as f32,
            (distance * self.ratio.y) as f32,
        );
        (self.start + self.current_displacement, false)
    }
}

/// What a running scroll animation is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MotionKind {
    /// A smooth programmatic scroll, or the snap a key or script asked for.
    Programmatic,
    /// A wheel's notches in a snap container, aimed at their snap position.
    Wheel,
    /// Astryx patch R79: a wheel's notches elsewhere, or keys that snap nothing, gliding to
    /// where they would have jumped.
    Glide,
    /// The snap at the end of a gesture or a scrollbar drag.
    GestureSnap,
    /// A fling aimed at its snap position.
    Fling,
}

#[derive(Clone, Copy, Debug)]
enum Curve {
    /// Not started: the first frame takes its starting position.
    Pending(Point<f32>),
    Offset(ScrollCurve),
    Fling(SnapFlingCurve),
}

#[derive(Clone, Copy, Debug)]
struct Animation {
    kind: MotionKind,
    curve: Curve,
    start: Option<Instant>,
    /// The snap targets it lands on, set when it finishes.
    targets: Option<SnapTargets>,
}

impl Animation {
    fn target(&self) -> Point<f32> {
        match self.curve {
            Curve::Pending(target) => target,
            Curve::Offset(curve) => curve.target(),
            Curve::Fling(curve) => curve.target(),
        }
    }
}

/// `SnapFlingController`'s states, with `InputHandler`'s constrained native fling.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum FlingState {
    /// Not in a gesture's momentum, or not predicted yet.
    #[default]
    Idle,
    /// The momentum found no snap position, and runs on as it is.
    Ignored,
    /// Momentum runs on, held inside these ranges (`kConstrainedNativeFling`): a fast fling
    /// toward the first or last snap position, or one inside an area larger than the snapport.
    Constrained {
        x: Option<super::scroll_snap::Range>,
        y: Option<super::scroll_snap::Range>,
    },
    /// A snap fling curve replaced the momentum (`kActive`), and then reached its target
    /// (`kFinished`): the rest of the momentum is dropped.
    Snapping,
}

/// A gesture's bookkeeping for snapping, as `InputHandler` keeps it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SnapGesture {
    /// The window's gesture serial it belongs to.
    pub serial: u64,
    /// `did_scroll_x_for_scroll_gesture_` and `did_scroll_y_for_scroll_gesture_`.
    pub scrolled_x: bool,
    pub scrolled_y: bool,
    /// The fingers have lifted: what follows is momentum.
    pub lifted: bool,
    pub fling: FlingState,
    /// The last momentum delta, as a scroll position delta.
    pub last_inertial_delta: Option<Point<f32>>,
    pub decay_frames: u32,
    /// The gesture awaits its end, to snap.
    pub pending_end: bool,
}

/// One scroller's smooth scrolling and snapping, shared by its element and its
/// [`crate::ScrollHandle`]. Positions are scroll positions: 0 at the start, growing toward
/// the end (GPUI's offsets negated).
#[derive(Default)]
pub(crate) struct ScrollMotion {
    animation: Option<Animation>,
    /// The scroller's snap container as its last prepaint found it; `None` when it does not
    /// snap.
    pub snap: Option<SnapContainer>,
    /// The scroller's CSS `scroll-behavior: smooth`, from its last prepaint.
    pub smooth_style: bool,
    /// The app's reduced motion, from the last prepaint: smooth scrolls become instant.
    pub reduce_motion: bool,
    pub gesture: SnapGesture,
    /// Ends the gesture after its pause, to snap.
    pub end_task: Option<crate::Task<()>>,
    /// The scroller's snapport size from its last prepaint.
    pub viewport: crate::Size<f32>,
    /// When the last frame ticked: the time a retarget between frames counts from.
    last_tick: Option<Instant>,
    /// Astryx patch R79: the most a glide moves the scroller in one frame (a quarter of its last
    /// notch), and where its last frame left the scroller.
    glide_cap: f32,
    glide_last: Option<Point<f32>>,
}

impl std::fmt::Debug for ScrollMotion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScrollMotion")
            .field("animation", &self.animation)
            .field("snap", &self.snap.is_some())
            .finish()
    }
}

impl ScrollMotion {
    /// Whether an animation is under way.
    pub fn is_animating(&self) -> bool {
        self.animation.is_some()
    }

    pub fn animation_kind(&self) -> Option<MotionKind> {
        self.animation.map(|animation| animation.kind)
    }

    /// Where the running animation is headed.
    pub fn animation_target(&self) -> Option<Point<f32>> {
        self.animation.map(|animation| animation.target())
    }

    /// Stops any animation where it is, as user input does.
    pub fn cancel(&mut self) {
        self.animation = None;
    }

    /// Animates to `target`, starting from wherever the next frame finds the scroller
    /// (`ProgrammaticScrollAnimator::AnimateToOffset`): an animation of the same kind already
    /// headed there carries on.
    pub fn animate_to(
        &mut self,
        kind: MotionKind,
        target: Point<f32>,
        targets: Option<SnapTargets>,
    ) {
        if let Some(animation) = self.animation.as_mut()
            && animation.kind == kind
            && animation.target() == target
        {
            animation.targets = targets.or(animation.targets);
            return;
        }
        self.animation = Some(Animation {
            kind,
            curve: Curve::Pending(target),
            start: None,
            targets,
        });
    }

    /// A wheel's notch or a key: aims the running animation of `kind` at `target` keeping
    /// its velocity (`ScrollAnimationUpdateTarget`, `ScrollAnimator::UserScroll`), or starts
    /// one.
    pub fn retarget(
        &mut self,
        kind: MotionKind,
        now: Option<Instant>,
        target: Point<f32>,
        targets: Option<SnapTargets>,
    ) {
        if let Some(animation) = self.animation.as_mut()
            && animation.kind == kind
        {
            match (&mut animation.curve, animation.start, now) {
                (Curve::Offset(curve), Some(start), Some(now)) => {
                    curve.update_target(now.saturating_duration_since(start).as_secs_f64(), target);
                }
                (curve, _, _) => *curve = Curve::Pending(target),
            }
            animation.targets = targets;
            return;
        }
        self.animation = Some(Animation {
            kind,
            curve: Curve::Pending(target),
            start: None,
            targets,
        });
    }

    /// Replaces momentum with a snap fling from `current` to `target`, begun `now`; returns
    /// its first position (`SnapFlingController::Animate` at the event's time).
    pub fn start_fling(
        &mut self,
        now: Instant,
        current: Point<f32>,
        target: Point<f32>,
        targets: SnapTargets,
    ) -> Point<f32> {
        let mut curve = SnapFlingCurve::new(current, target);
        let (position, finished) = curve.advance(0.);
        if finished {
            self.animation = None;
            self.set_targets(targets);
        } else {
            self.animation = Some(Animation {
                kind: MotionKind::Fling,
                curve: Curve::Fling(curve),
                start: Some(now),
                targets: Some(targets),
            });
        }
        position
    }

    /// Advances the animation to `now` from `current`; returns the position to draw at, if
    /// the animation moved it.
    pub fn tick(&mut self, now: Instant, current: Point<f32>) -> Option<Point<f32>> {
        self.last_tick = Some(now);
        let animation = self.animation.as_mut()?;
        if let Curve::Pending(target) = animation.curve {
            let kind = match animation.kind {
                MotionKind::Programmatic => CurveKind::Programmatic,
                MotionKind::Wheel | MotionKind::GestureSnap | MotionKind::Fling => {
                    CurveKind::MouseWheel
                }
                MotionKind::Glide => CurveKind::Glide,
            };
            animation.curve = Curve::Offset(ScrollCurve::new(kind, current, target));
            animation.start = Some(now);
        }
        let elapsed = animation
            .start
            .map(|start| now.saturating_duration_since(start).as_secs_f64())
            .unwrap_or(0.);
        let (mut position, mut finished) = match &mut animation.curve {
            Curve::Offset(curve) => (curve.value(elapsed), elapsed >= curve.duration()),
            Curve::Fling(curve) => curve.advance(elapsed),
            Curve::Pending(target) => (*target, true),
        };
        if animation.kind == MotionKind::Glide {
            // Astryx patch R79: a long frame moves the scroller no more than a quarter of a
            // notch; the rest goes to the frames after, and the glide ends at its target. One
            // that finds the scroller elsewhere than it left it (its range shrank under it, so
            // the frame held it) stops there.
            if self
                .glide_last
                .is_some_and(|last| maximum_dimension(current - last).abs() > 0.5)
            {
                self.animation = None;
                self.glide_last = None;
                return None;
            }
            let target = animation.target();
            let step = position - current;
            let longest = maximum_dimension(step).abs() as f32;
            if longest > self.glide_cap && self.glide_cap > 0. {
                let scale = self.glide_cap / longest;
                position = point(current.x + step.x * scale, current.y + step.y * scale);
            }
            finished = maximum_dimension(target - position).abs() < CURVE_EPSILON;
            if finished {
                position = target;
            }
            self.glide_last = (!finished).then_some(position);
        }
        if finished {
            let targets = animation.targets;
            self.animation = None;
            if let Some(targets) = targets {
                self.set_targets(targets);
            }
        }
        Some(position)
    }

    pub fn set_targets(&mut self, targets: SnapTargets) {
        if let Some(snap) = self.snap.as_mut() {
            snap.set_targets(targets);
        }
    }

    /// `GetSnapPositionAndSetTarget`: where `strategy`'s scroll comes to rest, if it snaps;
    /// the container keeps the areas it found.
    pub fn snap_position(&mut self, strategy: &SnapStrategy) -> Option<Point<f32>> {
        let snap = self.snap.as_mut()?;
        if snap.areas().is_empty() {
            return None;
        }
        let found = snap.find_snap_position(strategy);
        snap.set_targets(found.targets);
        (found.kind != SnapKind::None).then_some(found.position)
    }

    /// Whether a programmatic scroll asking for `behavior` should be smooth: `Auto` follows
    /// the scroller's CSS `scroll-behavior` (Astryx patch R43).
    pub fn smooth_for(&self, behavior: crate::ScrollBehavior) -> bool {
        match behavior {
            crate::ScrollBehavior::Smooth => true,
            crate::ScrollBehavior::Instant => false,
            crate::ScrollBehavior::Auto => self.smooth_style,
        }
    }

    /// Whether a smooth scroll should animate: it asks for one and motion is not reduced.
    pub fn animates(&self, smooth: bool) -> bool {
        smooth && !self.reduce_motion
    }
}

/// A keyboard scroll's unit, as Chromium's `ui::ScrollGranularity` for keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyStep {
    Line,
    Page,
    Document,
}

/// What a scroll event comes to in a scroller with motion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum InputOutcome {
    /// Apply the delta as usual, held inside these ranges if any (a constrained fling).
    Apply(
        Option<(
            Option<super::scroll_snap::Range>,
            Option<super::scroll_snap::Range>,
        )>,
    ),
    /// Handled here: the event stops, and the scroller moves to this position if any.
    Consumed(Option<Point<f32>>),
    /// Astryx patch R79: a wheel's notch this scroller cannot use (it is at its end that way, or
    /// has no range): it goes on to the parent at once, glide or not.
    Pass,
}

fn clamp_position(position: Point<f32>, max: Point<f32>) -> Point<f32> {
    point(
        position.x.clamp(0., max.x.max(0.)),
        position.y.clamp(0., max.y.max(0.)),
    )
}

/// GPUI's offset as a scroll position.
pub(crate) fn position_of(offset: Point<crate::Pixels>) -> Point<f32> {
    point(-f32::from(offset.x), -f32::from(offset.y))
}

/// A scroll position as GPUI's offset.
pub(crate) fn offset_of(position: Point<f32>) -> Point<crate::Pixels> {
    point(
        crate::px(0.) - crate::px(position.x),
        crate::px(0.) - crate::px(position.y),
    )
}

/// `InputHandler::ConstrainFling`: holds `proposed` inside the ranges it may not leave from
/// `current`.
pub(crate) fn constrain_fling(
    current: Point<f32>,
    proposed: Point<f32>,
    x: Option<super::scroll_snap::Range>,
    y: Option<super::scroll_snap::Range>,
) -> Point<f32> {
    let hold = |current: f32, proposed: f32, range: Option<super::scroll_snap::Range>| {
        let Some(range) = range else {
            return proposed;
        };
        let (min, max) = (range.start.min(range.end), range.start.max(range.end));
        let mut proposed = proposed;
        if current <= max {
            proposed = proposed.min(max);
        }
        if current >= min {
            proposed = proposed.max(min);
        }
        proposed
    };
    point(
        hold(current.x, proposed.x, x),
        hold(current.y, proposed.y, y),
    )
}

impl ScrollMotion {
    /// Whether this scroller snaps.
    pub fn snaps(&self) -> bool {
        self.snap.is_some()
    }

    fn snaps_on(&self, delta: Point<f32>) -> bool {
        self.snap.as_ref().is_some_and(|snap| match snap.axis {
            crate::ScrollSnapAxis::None => false,
            crate::ScrollSnapAxis::X => delta.x != 0.,
            crate::ScrollSnapAxis::Y => delta.y != 0.,
            crate::ScrollSnapAxis::Both => delta.x != 0. || delta.y != 0.,
        })
    }

    /// A scroll event this scroller takes: `delta` is how far it asks the scroll position to
    /// move, `serial` the window's gesture. A user's scroll stops the animations of scripts
    /// and keys; in a snap container a wheel's notch aims at its snap position, and momentum
    /// aims at the snap position it predicts (`SnapFlingController`). Elsewhere a `notch`
    /// glides (Astryx patch R79).
    #[allow(clippy::too_many_arguments)]
    pub fn user_scroll(
        &mut self,
        now: Instant,
        current: Point<f32>,
        max: Point<f32>,
        delta: Point<f32>,
        precise: bool,
        notch: bool,
        phase: crate::TouchPhase,
        serial: Option<u64>,
    ) -> InputOutcome {
        if let Some(serial) = serial
            && serial != self.gesture.serial
        {
            self.gesture = SnapGesture {
                serial,
                ..Default::default()
            };
        }
        let lifted = self.gesture.lifted;
        let momentum = precise && lifted && phase == crate::TouchPhase::Moved;
        if matches!(
            phase,
            crate::TouchPhase::Ended | crate::TouchPhase::Cancelled
        ) {
            self.gesture.lifted = true;
        }
        let snapping = self.snaps();
        // `FilterEventForSnap`: a snap fling replaced the rest of the momentum, its end
        // included.
        if snapping && precise && lifted && self.gesture.fling == FlingState::Snapping {
            return InputOutcome::Consumed(None);
        }
        let intended = clamp_position(current + delta, max);
        if !precise && snapping && self.snaps_on(delta) {
            // A notch: its target, then on to the next snap position that way
            // (`CreateSnapStrategy` for an imprecise wheel).
            let base = match self.animation {
                Some(animation) if animation.kind == MotionKind::Wheel => animation.target(),
                _ => current,
            };
            let notch = clamp_position(base + delta, max);
            if intended == current && notch == base {
                return InputOutcome::Apply(None);
            }
            let strategy = SnapStrategy::direction(notch, delta, true);
            let target = self
                .snap_position(&strategy)
                .map_or(notch, |target| clamp_position(target, max));
            let targets = self.snap.as_ref().map(|snap| snap.targets());
            if self.animation_kind() != Some(MotionKind::Wheel) {
                self.animation = None;
            }
            if self.animates(true) {
                if target != current || self.is_animating() {
                    self.retarget(MotionKind::Wheel, Some(now), target, targets);
                }
                return InputOutcome::Consumed(None);
            }
            return InputOutcome::Consumed(Some(target));
        }
        // Astryx patch R79: a wheel's notch glides to where it would have jumped (its delta from
        // the running glide's target, held in the range), eased out over 150 ms, as browsers
        // smooth a wheel for their own pages; a notch during the glide extends it. Where motion
        // is reduced it jumps, as before.
        if notch && self.animates(true) {
            let gliding = self.animation_kind() == Some(MotionKind::Glide);
            let base = match self.animation {
                Some(animation) if gliding => animation.target(),
                _ => current,
            };
            let target = clamp_position(base + delta, max);
            if target == base {
                // At its end that way (or no range): the notch goes on to a scrolling ancestor at
                // once, as a jump's did, even while this scroller's glide still runs.
                return InputOutcome::Pass;
            }
            self.glide_cap = maximum_dimension(delta).abs() as f32 / 4.;
            if gliding {
                self.retarget(MotionKind::Glide, Some(now), target, None);
            } else {
                // From the event's time, so the frame after it moves already.
                self.glide_last = None;
                self.animation = Some(Animation {
                    kind: MotionKind::Glide,
                    curve: Curve::Offset(ScrollCurve::new(CurveKind::Glide, current, target)),
                    start: Some(now),
                    targets: None,
                });
            }
            return InputOutcome::Consumed(None);
        }
        if intended != current {
            // A user's scroll stops a script's, a key's, a snap's or a glide's animation.
            self.animation = None;
        }
        if snapping && precise {
            if momentum {
                if self.gesture.fling == FlingState::Idle
                    && let Some(displacement) = predict_fling(&mut self.gesture, delta)
                    && let Some(snap) = self.snap.as_ref()
                {
                    let strategy = SnapStrategy::displacement(current, displacement, true);
                    let found = snap.find_snap_position(&strategy);
                    if found.kind == SnapKind::None {
                        self.gesture.fling = FlingState::Ignored;
                    } else if found.is_extremity
                        && (!strategy.should_snap_on_x()
                            || displacement.x.abs() >= (found.position.x - current.x).abs())
                        && (!strategy.should_snap_on_y()
                            || displacement.y.abs() >= (found.position.y - current.y).abs())
                    {
                        // A fast fling toward the first or last snap position runs on
                        // natively, held inside it (`kSnapFlingNearExtremes`).
                        self.gesture.fling = FlingState::Constrained {
                            x: Some(found.covered_x.unwrap_or(super::scroll_snap::Range::new(
                                found.position.x,
                                found.position.x,
                            ))),
                            y: Some(found.covered_y.unwrap_or(super::scroll_snap::Range::new(
                                found.position.y,
                                found.position.y,
                            ))),
                        };
                    } else if !found.is_extremity && found.kind == SnapKind::Covered {
                        // Inside an area larger than the snapport, momentum runs on within it.
                        self.gesture.fling = FlingState::Constrained {
                            x: found.covered_x,
                            y: found.covered_y,
                        };
                    } else {
                        let position =
                            self.start_fling(now, current, found.position, found.targets);
                        self.gesture.fling = FlingState::Snapping;
                        return InputOutcome::Consumed(Some(position));
                    }
                }
            } else {
                self.gesture.last_inertial_delta = None;
                self.gesture.decay_frames = 0;
            }
            if let FlingState::Constrained { x, y } = self.gesture.fling {
                return InputOutcome::Apply(Some((x, y)));
            }
        }
        InputOutcome::Apply(None)
    }

    /// After a precise scroll event this scroller took: what it moved, and that its gesture's
    /// end is due.
    pub fn after_user_scroll(&mut self, moved: Point<bool>) {
        self.gesture.scrolled_x |= moved.x;
        self.gesture.scrolled_y |= moved.y;
        if self.snaps() {
            self.gesture.pending_end = true;
        }
    }

    /// `SnapAtScrollEnd` for a gesture: the snap position nearest where it rests, on the
    /// axes it scrolled. Returns a position to jump to when motion is reduced.
    pub fn end_gesture(&mut self, current: Point<f32>) -> Option<Point<f32>> {
        self.gesture.pending_end = false;
        if self.gesture.fling == FlingState::Snapping || self.is_animating() {
            return None;
        }
        let (x, y) = (self.gesture.scrolled_x, self.gesture.scrolled_y);
        self.snap_to(
            current,
            SnapStrategy::end_position(current, x, y),
            MotionKind::GestureSnap,
        )
    }

    /// The snap after a drag of the scrollbar's thumb on one axis.
    pub fn end_drag(&mut self, current: Point<f32>, horizontal: bool) -> Option<Point<f32>> {
        let strategy = SnapStrategy::end_position(current, horizontal, !horizontal);
        self.snap_to(current, strategy, MotionKind::GestureSnap)
    }

    fn snap_to(
        &mut self,
        current: Point<f32>,
        strategy: SnapStrategy,
        kind: MotionKind,
    ) -> Option<Point<f32>> {
        let target = self.snap_position(&strategy)?;
        if target == current {
            return None;
        }
        if self.animates(true) {
            self.animate_to(kind, target, None);
            None
        } else {
            self.animation = None;
            Some(target)
        }
    }

    /// A press on the scrollbar's track: the page's snap position (`CreateForPageScroll`),
    /// if it has one.
    pub fn page_snap(&mut self, current: Point<f32>, direction: Point<f32>) -> Option<Point<f32>> {
        self.animation = None;
        let strategy = SnapStrategy::page_scroll(current, direction, self.viewport, true);
        self.snap_position(&strategy)
    }

    /// A programmatic scroll to `target` (already clamped), snapping as `strategy` says, smooth
    /// or not. Returns the position to set at once, or `None` when it animates.
    pub fn programmatic(
        &mut self,
        current: Point<f32>,
        target: Point<f32>,
        strategy: Option<SnapStrategy>,
        smooth: bool,
        max: Option<Point<f32>>,
    ) -> Option<Point<f32>> {
        let mut target = strategy
            .and_then(|strategy| self.snap_position(&strategy))
            .unwrap_or(target);
        if let Some(max) = max {
            target = clamp_position(target, max);
        }
        if !self.animates(smooth) {
            self.animation = None;
            return Some(target);
        }
        if target == current {
            // `ScrollOffsetIsNoop`: nothing to animate, and a script's animation stops.
            if self.animation_kind() == Some(MotionKind::Programmatic) {
                self.animation = None;
            }
            return None;
        }
        self.animate_to(MotionKind::Programmatic, target, None);
        None
    }

    /// A key's scroll (`ScrollManager::LogicalScroll`): in a snap container, the snap
    /// position for an arrow (`SnapForDirection`), a page (`SnapForPageScroll`) or Home and
    /// End (`SnapForDocumentScroll`), animated as a script's smooth scroll; else a step of
    /// 40 px, a page or the whole way, animated as a keyboard scroll. `direction` is a unit
    /// vector in scroll positions. Returns whether it scrolls (`None`: it cannot, and the key
    /// goes on) and the position to set at once when it doesn't animate.
    pub fn keyboard(
        &mut self,
        current: Point<f32>,
        max: Point<f32>,
        step: KeyStep,
        direction: Point<f32>,
        smooth: bool,
    ) -> Option<Option<Point<f32>>> {
        let extent = point(max.x + self.viewport.width, max.y + self.viewport.height);
        if self.snaps() {
            let strategy = match step {
                KeyStep::Line => SnapStrategy::direction(
                    current,
                    point(
                        direction.x * super::scroll_snap::PIXELS_PER_LINE_STEP,
                        direction.y * super::scroll_snap::PIXELS_PER_LINE_STEP,
                    ),
                    true,
                ),
                KeyStep::Page => SnapStrategy::page_scroll(current, direction, self.viewport, true),
                KeyStep::Document => SnapStrategy::end_position(
                    point(
                        current.x + direction.x * extent.x,
                        current.y + direction.y * extent.y,
                    ),
                    direction.x != 0.,
                    direction.y != 0.,
                ),
            };
            if let Some(target) = self.snap_position(&strategy) {
                let target = clamp_position(target, max);
                if !self.animates(smooth) {
                    self.animation = None;
                    return Some(Some(target));
                }
                if target != current {
                    self.animate_to(MotionKind::Programmatic, target, None);
                }
                return Some(None);
            }
        }
        let length = |size: f32, max: f32| match step {
            KeyStep::Line => super::scroll_snap::PIXELS_PER_LINE_STEP,
            KeyStep::Page => super::scroll_snap::page_step(size),
            KeyStep::Document => max + size,
        };
        let delta = point(
            direction.x * length(self.viewport.width, max.x),
            direction.y * length(self.viewport.height, max.y),
        );
        // `DesiredTargetOffset`: a key during a glide (a key's or a wheel's, Astryx patch R79)
        // goes on from its target.
        let base = match self.animation {
            Some(animation) if animation.kind == MotionKind::Glide => animation.target(),
            _ => current,
        };
        let target = clamp_position(base + delta, max);
        if target == base {
            return None;
        }
        if !self.animates(smooth) {
            self.animation = None;
            return Some(Some(target));
        }
        // Astryx patch R79: a key glides as a wheel's notch does, one motion with it.
        let now = self.last_tick;
        self.retarget(MotionKind::Glide, now, target, None);
        Some(None)
    }
}

/// How long R37 waits after a precise gesture's last event before it ends.
pub(crate) const PRECISE_GESTURE_END: Duration = Duration::from_millis(100);

/// `SnapFlingController::HandleGestureScrollUpdate`'s prediction step: counts the frames
/// momentum decays and predicts where it ends, from the momentum delta `delta` (a scroll
/// position delta).
pub(crate) fn predict_fling(gesture: &mut SnapGesture, delta: Point<f32>) -> Option<Point<f32>> {
    let squared = |v: Point<f32>| v.x * v.x + v.y * v.y;
    if gesture
        .last_inertial_delta
        .is_some_and(|last| squared(delta) < squared(last))
    {
        gesture.decay_frames += 1;
    } else {
        gesture.decay_frames = 0;
    }
    let allow_slow_decay = gesture.decay_frames >= MAX_FRAMES_TO_WAIT_FOR_DECAY;
    let ending = estimate_fling_displacement(delta, gesture.last_inertial_delta, allow_slow_decay);
    gesture.last_inertial_delta = Some(delta);
    ending
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tolerance: f64) -> bool {
        (a - b).abs() <= tolerance
    }

    #[test]
    fn the_bezier_matches_an_independent_solver() {
        // R33's solver (Newton with a bisection fallback) is independent of this one.
        for (x1, y1, x2, y2) in [PROGRAMMATIC_CURVE, EASE_IN_OUT, (0.25, 0.1, 0.25, 1.)] {
            let bezier = Bezier::new(x1, y1, x2, y2);
            for step in 0..=20 {
                let x = step as f64 / 20.;
                let expected =
                    crate::cubic_bezier(x1 as f32, y1 as f32, x2 as f32, y2 as f32, x as f32);
                assert!(
                    close(bezier.value(x), expected as f64, 1e-4),
                    "{x1},{y1},{x2},{y2} at {x}"
                );
            }
        }
        // Slopes: ease-in-out is flat at both ends and steepest in the middle.
        let ease = Bezier::new(0.42, 0., 0.58, 1.);
        assert!(close(ease.slope(0.), 0., 1e-9));
        assert!(close(ease.slope(1.), 0., 1e-9));
        assert!(ease.slope(0.5) > 1.5);
    }

    #[test]
    fn durations_follow_chromium() {
        let d = |kind, dy: f32| ScrollCurve::segment_duration(kind, point(0., dy));
        // kDeltaBased: sqrt(distance) / 60, at most 1.5 s.
        assert!(close(d(CurveKind::Programmatic, 400.), 20. / 60., 1e-9));
        assert!(close(d(CurveKind::Programmatic, -900.), 0.5, 1e-9));
        assert!(close(d(CurveKind::Programmatic, 100_000.), 1.5, 1e-9));
        // Astryx patch R79: a glide (a notch or a key), 9 frames whatever the distance.
        assert!(close(d(CurveKind::Glide, 40.), 0.15, 1e-9));
        assert!(close(d(CurveKind::Glide, 4000.), 0.15, 1e-9));
        // kInverseDelta: 12 frames up to 120 px, 6 from 480 px, linear between.
        assert!(close(d(CurveKind::MouseWheel, 100.), 0.2, 1e-9));
        assert!(close(d(CurveKind::MouseWheel, 300.), 9. / 60., 1e-9));
        assert!(close(d(CurveKind::MouseWheel, 600.), 0.1, 1e-9));
    }

    #[test]
    fn a_curve_eases_from_its_start_to_its_target() {
        let curve = ScrollCurve::new(CurveKind::Programmatic, point(0., 0.), point(0., 400.));
        assert_eq!(curve.value(0.), point(0., 0.));
        assert_eq!(curve.value(curve.duration()), point(0., 400.));
        let half = curve.value(curve.duration() / 2.).y;
        let expected = 400. * crate::cubic_bezier(0.4, 0., 0., 1., 0.5);
        assert!((half - expected).abs() < 0.05, "{half} vs {expected}");
        // cubic-bezier(0.4, 0, 0, 1) is past 80% of the way at half time.
        assert!(half > 320.);
    }

    #[test]
    fn retargeting_keeps_the_velocity() {
        let mut curve = ScrollCurve::new(CurveKind::MouseWheel, point(0., 0.), point(0., 100.));
        let t = curve.duration() / 2.;
        let before = curve.value(t);
        let velocity = curve.velocity(t);
        curve.update_target(t, point(0., 300.));
        assert_eq!(curve.value(t), before, "no jump");
        assert!(close(
            curve.velocity(t),
            velocity,
            velocity.abs() * 0.01 + 1.
        ));
        assert_eq!(curve.value(curve.duration()), point(0., 300.));
    }

    #[test]
    fn a_snap_fling_decays_onto_its_target() {
        let mut curve = SnapFlingCurve::new(point(0., 0.), point(0., 500.));
        let (first, _) = curve.advance(0.);
        // The first frame moves 8% of the rest, as a 0.92 decay does.
        assert!(first.y > 30. && first.y < 50., "{first:?}");
        let mut last = first.y;
        let mut t = 0.;
        loop {
            t += 0.016;
            let (position, finished) = curve.advance(t);
            assert!(position.y >= last);
            last = position.y;
            if finished {
                break;
            }
        }
        assert_eq!(last, 500.);
        assert!(t <= curve.duration() + 0.016);
    }

    #[test]
    fn fling_prediction_waits_for_decay() {
        let mut gesture = SnapGesture::default();
        assert_eq!(
            predict_fling(&mut gesture, point(0., 40.)),
            None,
            "one delta"
        );
        // 40 then 30: a decay of 0.75 ends 30 / 0.25 = 120 further on.
        assert_eq!(
            predict_fling(&mut gesture, point(0., 30.)),
            Some(point(0., 120.))
        );
        // Still accelerating: no prediction.
        let mut gesture = SnapGesture::default();
        predict_fling(&mut gesture, point(0., 30.));
        assert_eq!(predict_fling(&mut gesture, point(0., 40.)), None);
    }

    /// Astryx patch R79: a wheel driven frame by frame at `hz`: a notch of `step` px at each
    /// of `notches` (seconds), in a range of `max`; the position each frame draws, from the
    /// frame after the first notch until the motion stops (and at least `until` seconds).
    fn glide(hz: f64, notches: &[(f64, f32)], max: f32, until: f64) -> Vec<f32> {
        let start = Instant::now();
        let at = |seconds: f64| start + std::time::Duration::from_secs_f64(seconds);
        let mut motion = ScrollMotion::default();
        let mut position = 0f32;
        let mut frames = Vec::new();
        let mut pending = notches.iter().copied().peekable();
        let mut frame = 0u32;
        loop {
            let t = f64::from(frame) / hz;
            while let Some(&(when, step)) = pending.peek()
                && when <= t
            {
                pending.next();
                let outcome = motion.user_scroll(
                    at(when),
                    point(0., position),
                    point(0., max),
                    point(0., step),
                    false,
                    true,
                    crate::TouchPhase::Moved,
                    None,
                );
                if let InputOutcome::Apply(_) = outcome {
                    position = (position + step).clamp(0., max);
                }
            }
            if let Some(moved) = motion.tick(at(t), point(0., position)) {
                position = moved.y;
            }
            if frame > 0 || notches.first().is_some_and(|&(when, _)| when < t) {
                frames.push(position);
            }
            frame += 1;
            if pending.peek().is_none() && !motion.is_animating() && t >= until {
                return frames;
            }
            assert!(frame < 100_000, "the glide never ends");
        }
    }

    fn frame_steps(frames: &[f32]) -> Vec<f32> {
        frames.windows(2).map(|pair| pair[1] - pair[0]).collect()
    }

    #[test]
    fn a_notch_glides_to_its_target_in_150_ms_eased_out() {
        let frames = glide(200., &[(0., 100.)], 1000., 0.);
        assert_eq!(
            *frames.last().unwrap(),
            100.,
            "it ends where the jump would have"
        );
        // 150 ms at 200 Hz: 30 frames, the first already moving.
        assert!(frames[0] > 0., "{frames:?}");
        assert!((29..=31).contains(&frames.len()), "{} frames", frames.len());
        let steps = frame_steps(&frames);
        assert!(steps.iter().all(|&step| step >= 0.), "{steps:?}");
        // Eased out: fastest at the start, slowest at the end.
        assert!(frames[0] > steps[steps.len() - 1] * 4., "{frames:?}");
        // Never more than a quarter of the notch in one frame, at 60 Hz either.
        let at_60 = glide(60., &[(0., 100.)], 1000., 0.);
        let mut all = vec![at_60[0]];
        all.extend(frame_steps(&at_60));
        assert!(all.iter().all(|&step| step <= 25.), "{all:?}");
        assert_eq!(*at_60.last().unwrap(), 100.);
    }

    #[test]
    fn notches_at_a_persons_pace_glide_on_every_frame() {
        for gap in [0.05, 0.065, 0.08] {
            let notches: Vec<_> = (0..12).map(|i| (f64::from(i) * gap, 100.)).collect();
            let frames = glide(200., &notches, 100_000., 0.);
            assert_eq!(*frames.last().unwrap(), 1200., "gap {gap}");
            let steps = frame_steps(&frames);
            // Moved: half a pixel or more, as LAM ASM's wheel suite counts it.
            let moved = steps.iter().filter(|&&step| step >= 0.5).count();
            assert!(
                moved as f64 >= 0.9 * steps.len() as f64,
                "gap {gap}: {moved} of {} frames moved",
                steps.len()
            );
            assert!(
                steps.iter().all(|&step| (0. ..=25.).contains(&step)),
                "gap {gap}: {steps:?}"
            );
        }
    }

    #[test]
    fn a_notch_that_turns_the_glide_around_moves_back_at_once() {
        // Three notches down and three up, a notch every 60 ms, again and again (LAM ASM's wheel
        // suite on a short page): the page moves on 90% of the frames while the wheel turns.
        let notches: Vec<_> = (0..36)
            .map(|i| {
                (
                    f64::from(i) * 0.06,
                    if (i / 3) % 2 == 0 { 100. } else { -100. },
                )
            })
            .collect();
        let frames = glide(200., &notches, 1000., 0.);
        assert_eq!(*frames.last().unwrap(), 0.);
        let during = &frame_steps(&frames)[..(35. * 0.06 * 200.) as usize];
        let moved = during.iter().filter(|step| step.abs() >= 0.5).count();
        assert!(
            moved as f64 >= 0.9 * during.len() as f64,
            "{moved} of {} frames moved",
            during.len()
        );
        assert!(during.iter().all(|step| step.abs() <= 25.), "{during:?}");
    }

    #[test]
    fn a_glide_ends_where_the_jumps_end() {
        // Down to the end, past it, back up and past the start: each notch clamped as a jump.
        let pattern = [
            100., 100., 100., 100., -100., 100., -100., -100., -100., -100., -100.,
        ];
        let notches: Vec<_> = pattern
            .iter()
            .enumerate()
            .map(|(i, &step)| (i as f64 * 0.06, step))
            .collect();
        let mut jumped = 0f32;
        let mut ends = Vec::new();
        for &(_, step) in &notches {
            jumped = (jumped + step).clamp(0., 250.);
            ends.push(jumped);
        }
        let frames = glide(200., &notches, 250., 0.);
        assert_eq!(*frames.last().unwrap(), jumped);
        assert!(
            frames
                .iter()
                .all(|&position| (0. ..=250.).contains(&position))
        );
        // Slow notches too: each glide finished before the next.
        let slow: Vec<_> = notches
            .iter()
            .map(|&(when, step)| (when * 10., step))
            .collect();
        assert_eq!(*glide(200., &slow, 250., 0.).last().unwrap(), jumped);
    }

    #[test]
    fn at_its_end_a_notch_goes_to_the_parent_glide_or_not() {
        let now = Instant::now();
        let mut motion = ScrollMotion::default();
        let notch = |motion: &mut ScrollMotion, current: f32, step: f32| {
            motion.user_scroll(
                now,
                point(0., current),
                point(0., 100.),
                point(0., step),
                false,
                true,
                crate::TouchPhase::Moved,
                None,
            )
        };
        assert_eq!(notch(&mut motion, 100., 100.), InputOutcome::Pass);
        assert_eq!(notch(&mut motion, 50., 100.), InputOutcome::Consumed(None));
        assert_eq!(motion.animation_target(), Some(point(0., 100.)));
        assert_eq!(
            notch(&mut motion, 60., 100.),
            InputOutcome::Pass,
            "its glide cannot go further: the parent's"
        );
        assert_eq!(
            motion.animation_target(),
            Some(point(0., 100.)),
            "the glide runs on"
        );
    }

    #[test]
    fn precise_input_and_reduced_motion_apply_at_once() {
        let now = Instant::now();
        let scroll = |motion: &mut ScrollMotion, precise: bool, notch: bool| {
            motion.user_scroll(
                now,
                point(0., 0.),
                point(0., 1000.),
                point(0., 100.),
                precise,
                notch,
                crate::TouchPhase::Moved,
                None,
            )
        };
        let mut motion = ScrollMotion::default();
        assert_eq!(scroll(&mut motion, true, false), InputOutcome::Apply(None));
        assert!(!motion.is_animating());
        // A line delta that is no notch (a high-resolution wheel's part of one) jumps too.
        assert_eq!(scroll(&mut motion, false, false), InputOutcome::Apply(None));
        // A precise scroll takes over from a glide.
        assert_eq!(
            scroll(&mut motion, false, true),
            InputOutcome::Consumed(None)
        );
        assert!(motion.is_animating());
        assert_eq!(scroll(&mut motion, true, false), InputOutcome::Apply(None));
        assert!(!motion.is_animating());

        let mut reduced = ScrollMotion {
            reduce_motion: true,
            ..ScrollMotion::default()
        };
        assert_eq!(scroll(&mut reduced, false, true), InputOutcome::Apply(None));
        assert!(!reduced.is_animating());
    }

    #[test]
    fn a_key_during_a_glide_goes_on_from_its_target() {
        let now = Instant::now();
        let mut motion = ScrollMotion::default();
        motion.user_scroll(
            now,
            point(0., 0.),
            point(0., 1000.),
            point(0., 100.),
            false,
            true,
            crate::TouchPhase::Moved,
            None,
        );
        let jumped = motion.keyboard(
            point(0., 30.),
            point(0., 1000.),
            KeyStep::Line,
            point(0., 1.),
            false,
        );
        assert_eq!(
            jumped,
            Some(Some(point(
                0.,
                100. + super::super::scroll_snap::PIXELS_PER_LINE_STEP
            )))
        );
    }

    #[test]
    fn a_long_frame_moves_a_glide_a_quarter_notch_at_most() {
        // A notch every 60 ms, frames 40 ms apart (25 Hz): the curve asks for more than a
        // quarter notch a frame; the rest carries over, and it ends where the jumps end.
        let notches: Vec<_> = (0..6).map(|i| (f64::from(i) * 0.06, 100.)).collect();
        for hz in [25., 30., 60.] {
            let frames = glide(hz, &notches, 100_000., 0.);
            assert_eq!(*frames.last().unwrap(), 600., "{hz} Hz");
            let mut all = vec![frames[0]];
            all.extend(frame_steps(&frames));
            assert!(
                all.iter().all(|&step| (0. ..=25.0001).contains(&step)),
                "{hz} Hz: {all:?}"
            );
            // It moves on every frame until it arrives.
            assert!(all.iter().all(|&step| step > 0.), "{hz} Hz: {all:?}");
        }
    }

    #[test]
    fn a_glide_stops_where_its_range_holds_it() {
        let now = Instant::now();
        let at = |ms: u64| now + std::time::Duration::from_millis(ms);
        let mut motion = ScrollMotion::default();
        motion.user_scroll(
            now,
            point(0., 0.),
            point(0., 1000.),
            point(0., 100.),
            false,
            true,
            crate::TouchPhase::Moved,
            None,
        );
        let first = motion.tick(at(20), point(0., 0.)).unwrap();
        assert!(first.y > 0.);
        // The frame held it short of where the glide left it (its range shrank): it stops.
        assert_eq!(motion.tick(at(25), point(0., first.y - 10.)), None);
        assert!(!motion.is_animating());
    }

    #[test]
    fn keys_and_notches_share_one_glide() {
        let start = Instant::now();
        let at = |ms: u64| start + std::time::Duration::from_millis(ms);
        let max = point(0., 10_000.);
        let mut motion = ScrollMotion::default();
        let notch = |motion: &mut ScrollMotion, ms: u64, current: f32| {
            motion.user_scroll(
                at(ms),
                point(0., current),
                max,
                point(0., 100.),
                false,
                true,
                crate::TouchPhase::Moved,
                None,
            )
        };
        assert_eq!(notch(&mut motion, 0, 0.), InputOutcome::Consumed(None));
        let mut position = motion.tick(at(30), point(0., 0.)).unwrap().y;
        // An arrow 30 ms in: one glide, aimed 40 px past the notch's target.
        assert_eq!(
            motion.keyboard(point(0., position), max, KeyStep::Line, point(0., 1.), true),
            Some(None)
        );
        assert_eq!(motion.animation_kind(), Some(MotionKind::Glide));
        assert_eq!(motion.animation_target(), Some(point(0., 140.)));
        let mut last = position;
        for ms in (35..=90).step_by(5) {
            position = motion.tick(at(ms), point(0., position)).unwrap().y;
            assert!(
                position > last,
                "it never stops: {position} after {last} at {ms} ms"
            );
            last = position;
        }
        // A notch 90 ms in goes on from there too.
        assert_eq!(
            notch(&mut motion, 90, position),
            InputOutcome::Consumed(None)
        );
        let mut ms = 90;
        while motion.is_animating() {
            ms += 5;
            if let Some(moved) = motion.tick(at(ms), point(0., position)) {
                position = moved.y;
            }
            assert!(ms < 1000);
        }
        assert_eq!(position, 240., "where the jumps end: 100 + 40 + 100");
    }
}
