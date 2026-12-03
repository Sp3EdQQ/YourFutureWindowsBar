//! Transitions, as Tarve's native motion tracks (native/src/tree.rs `MotionTrack`): a property
//! whose target changes moves from its current value to the new one over the transition's
//! duration with the same easing curves (ease = smoothstep, the cubic in/out curves, a damped
//! spring); colours move channel by channel.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::BOOL;
use windows::Win32::UI::WindowsAndMessaging::{
    SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};

use super::color::Color;
use super::style::{Animation, Easing, Prop, StateStyle, Transform, Transition};

/// Keyframe animations (pulses, blinks) stand still: focus mode.
static STILL: AtomicBool = AtomicBool::new(false);

pub fn set_still(still: bool) {
    STILL.store(still, Ordering::Relaxed);
}

/// Reduced motion: Windows' "Animation effects" is off (Settings > Accessibility > Visual
/// effects), the switch browsers read for `prefers-reduced-motion`. Nothing travels, grows or
/// shrinks: transitions of position, size and transform jump to their end (after their delay,
/// still ending, so `onTransitionEnd` fires), `motionFrom` keeps only its opacity, and keyframe
/// animations that move stand still. Fades, colour changes and opacity pulses run on.
static REDUCED: AtomicBool = AtomicBool::new(false);

pub fn reduced_motion() -> bool {
    REDUCED.load(Ordering::Relaxed)
}

pub fn set_reduced_motion(reduced: bool) {
    REDUCED.store(reduced, Ordering::Relaxed);
}

/// SPI_GETCLIENTAREAANIMATION: whether Windows animates (the "Animation effects" switch).
const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
/// SPI_SETCLIENTAREAANIMATION: the action of the WM_SETTINGCHANGE sent when that switch flips.
const SPI_SETCLIENTAREAANIMATION: u32 = 0x1043;

/// Windows animates: "Animation effects" is on (or cannot be read).
fn system_animates() -> bool {
    let mut on = BOOL(1);
    let ok = unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(SPI_GETCLIENTAREAANIMATION),
            0,
            Some(&mut on as *mut BOOL as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || on.as_bool()
}

/// Reduces motion while Windows' "Animation effects" is off, now and whenever it is switched;
/// a switch shows from the next transition on.
pub fn follow_system_motion() {
    set_reduced_motion(!system_animates());
    std::mem::forget(crate::native::shell_events::on_shell_event(|e| {
        if let crate::native::shell_events::ShellEvent::Setting { action, .. } = e
            && *action == SPI_SETCLIENTAREAANIMATION
        {
            set_reduced_motion(!system_animates());
        }
    }));
}

/// A change of `prop` moves something on screen: position, size or transform.
fn moves(prop: Prop) -> bool {
    matches!(
        prop,
        Prop::Width | Prop::Height | Prop::Top | Prop::Right | Prop::Bottom | Prop::Left | Prop::Transform
    )
}

/// Keyframe animation `a` moves its element (a transform in its keyframes).
fn shifts(a: &Animation) -> bool {
    a.from.transform.is_some() || a.to.as_ref().is_some_and(|t| t.transform.is_some())
}

/// Tarve's easing curves.
pub fn ease(e: Easing, p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0) as f64;
    let v = match e {
        Easing::Linear => p,
        Easing::Ease => p * p * (3.0 - 2.0 * p),
        Easing::EaseIn => p * p * p,
        Easing::EaseOut => 1.0 - (1.0 - p).powi(3),
        Easing::EaseInOut => {
            if p < 0.5 {
                4.0 * p * p * p
            } else {
                1.0 - (-2.0 * p + 2.0).powi(3) / 2.0
            }
        }
        Easing::Spring => spring(p),
    };
    v as f32
}

/// Damped spring over the unit interval: about 9% overshoot at 0.4, settled at 1.
fn spring(p: f64) -> f64 {
    if p >= 1.0 {
        return 1.0;
    }
    1.0 - (-6.0 * p).exp() * (std::f64::consts::PI * 2.5 * p).cos()
}

/// An animatable value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    Num(f32),
    Color(Color),
    Transform(Transform),
}

impl Value {
    fn lerp(a: Value, b: Value, t: f32) -> Value {
        let m = |x: f32, y: f32| x + (y - x) * t;
        match (a, b) {
            (Value::Num(x), Value::Num(y)) => Value::Num(m(x, y)),
            (Value::Color(x), Value::Color(y)) => Value::Color(Color {
                r: m(x.r, y.r),
                g: m(x.g, y.g),
                b: m(x.b, y.b),
                a: m(x.a, y.a),
            }),
            (Value::Transform(x), Value::Transform(y)) => Value::Transform(Transform::lerp(x, y, t)),
            _ => b,
        }
    }

    /// Every number in it is finite (no NaN or infinity).
    pub fn finite(&self) -> bool {
        match self {
            Value::Num(v) => v.is_finite(),
            Value::Color(c) => [c.r, c.g, c.b, c.a].iter().all(|v| v.is_finite()),
            Value::Transform(_) => true,
        }
    }

    pub fn num(self) -> Option<f32> {
        match self {
            Value::Num(v) => Some(v),
            _ => None,
        }
    }
    pub fn color(self) -> Option<Color> {
        match self {
            Value::Color(c) => Some(c),
            _ => None,
        }
    }
    pub fn transform(self) -> Option<Transform> {
        match self {
            Value::Transform(t) => Some(t),
            _ => None,
        }
    }
}

struct Track {
    target: Value,
    from: Value,
    start: Instant,
    duration_ms: f32,
    easing: Easing,
    running: bool,
}

impl Track {
    /// Shows `target`, not moving.
    fn at(target: Value, now: Instant) -> Track {
        Track {
            target,
            from: target,
            start: now,
            duration_ms: 0.0,
            easing: Easing::Linear,
            running: false,
        }
    }

    /// From `from` to `target` through `t`, after its delay; `instant`: in no time (reduced
    /// motion), reaching `target` once the delay is over.
    fn through(from: Value, target: Value, t: Transition, now: Instant, instant: bool) -> Track {
        Track {
            target,
            from,
            start: now + Duration::from_secs_f32(t.delay.max(0.0) / 1000.0),
            duration_ms: if instant { 0.0 } else { t.duration },
            easing: t.easing,
            running: true,
        }
    }

    fn value(&self, now: Instant) -> (Value, bool) {
        if !self.running {
            return (self.target, true);
        }
        if now < self.start || (now == self.start && self.duration_ms > 0.0) {
            return (self.from, false);
        }
        let elapsed = now.duration_since(self.start).as_secs_f32() * 1000.0;
        let p = if self.duration_ms <= 0.0 {
            1.0
        } else {
            (elapsed / self.duration_ms).min(1.0)
        };
        if p >= 1.0 {
            return (self.target, true);
        }
        (Value::lerp(self.from, self.target, ease(self.easing, p)), false)
    }
}

/// A running keyframe animation of one element.
struct AnimTrack {
    animation: Animation,
    start: Instant,
}

/// The tracks of one window, by element identity and property.
#[derive(Default)]
pub struct Motion {
    tracks: HashMap<(u64, Prop), Track>,
    /// Identities seen this frame: tracks of elements gone are dropped after it.
    seen: Vec<(u64, Prop)>,
    running: bool,
    anims: HashMap<u64, AnimTrack>,
    anims_seen: Vec<u64>,
    /// Transitions that reached their target this frame (`onTransitionEnd`).
    finished: Vec<(u64, Prop)>,
    /// Reduced motion for this frame (`REDUCED`, read as it begins).
    reduced: bool,
}

impl Motion {
    /// The properties of element `ident` in a running transition (the frame statistics).
    pub fn running_props(&self, ident: u64) -> Vec<Prop> {
        self.tracks
            .iter()
            .filter(|((id, _), t)| *id == ident && t.running)
            .map(|((_, p), _)| *p)
            .collect()
    }

    /// The value to show now for `prop` of element `ident` whose style asks for `target`. A
    /// changed target starts a transition from the value shown so far (when `transition` is set);
    /// the first value of an element shows as is.
    pub fn value(
        &mut self,
        ident: u64,
        prop: Prop,
        target: Value,
        transition: Option<Transition>,
        now: Instant,
    ) -> Value {
        self.value_from(ident, prop, target, transition, now, None)
    }

    /// `value`, with `from` (`motionFrom`) as where a new element's value starts: it moves to
    /// `target` through `transition` (none: it shows `target` at once). Under reduced motion a
    /// property that moves gets there in no time.
    pub fn value_from(
        &mut self,
        ident: u64,
        prop: Prop,
        target: Value,
        transition: Option<Transition>,
        now: Instant,
        from: Option<Value>,
    ) -> Value {
        let key = (ident, prop);
        self.seen.push(key);
        // A target that is not a number never equals itself: a transition to it would restart
        // every frame and keep the window rendering for good. It shows as it is.
        let transition = if target.finite() { transition } else { None };
        let same_kind = |a: &Value, b: &Value| std::mem::discriminant(a) == std::mem::discriminant(b);
        let instant = self.reduced && moves(prop);
        let track = match self.tracks.entry(key) {
            Entry::Vacant(slot) => slot.insert(match (from, transition) {
                (Some(f), Some(t)) if t.duration > 0.0 && f != target && same_kind(&f, &target) => {
                    Track::through(f, target, t, now, instant)
                }
                _ => Track::at(target, now),
            }),
            Entry::Occupied(slot) => {
                let track = slot.into_mut();
                if track.target != target {
                    let (shown, _) = track.value(now);
                    *track = match transition {
                        Some(t) if t.duration > 0.0 && same_kind(&shown, &target) => {
                            Track::through(shown, target, t, now, instant)
                        }
                        _ => Track::at(target, now),
                    };
                }
                track
            }
        };
        let (value, done) = track.value(now);
        if done {
            if track.running {
                self.finished.push(key);
            }
            track.running = false;
        } else {
            self.running = true;
        }
        value
    }

    /// The eased progress (0–1, from `from` towards `to`) of element `ident`'s keyframe
    /// `animation` now, or None once it has run its iterations (the style's own values show
    /// again). A changed animation starts over; an unchanged one runs on. In focus mode none runs,
    /// under reduced motion none that moves.
    pub fn animate(&mut self, ident: u64, animation: &Animation, now: Instant) -> Option<f32> {
        self.anims_seen.push(ident);
        let track = self.anims.entry(ident).or_insert_with(|| AnimTrack {
            animation: animation.clone(),
            start: now,
        });
        if track.animation != *animation {
            *track = AnimTrack {
                animation: animation.clone(),
                start: now,
            };
        }
        let a = &track.animation;
        let still = STILL.load(Ordering::Relaxed) || (self.reduced && shifts(a));
        if a.duration.is_nan() || a.duration <= 0.0 || !a.duration.is_finite() || still {
            return None;
        }
        let elapsed = now.saturating_duration_since(track.start).as_secs_f32() * 1000.0 - a.delay.max(0.0);
        let runs = elapsed.max(0.0) / a.duration;
        let iterations = if a.iterations > 0.0 { a.iterations } else { 1.0 };
        if runs >= iterations {
            return None;
        }
        self.running = true;
        let run = runs.floor();
        let mut p = runs - run;
        if a.alternate && (run as u64) % 2 == 1 {
            p = 1.0 - p;
        }
        Some(ease(a.easing, p))
    }

    /// The transitions that ended since the last call (element identity, property).
    pub fn take_finished(&mut self) -> Vec<(u64, Prop)> {
        std::mem::take(&mut self.finished)
    }

    /// Starts a frame: forget which tracks ran, and take up the reduced-motion setting.
    pub fn begin(&mut self) {
        self.seen.clear();
        self.anims_seen.clear();
        self.running = false;
        self.reduced = reduced_motion();
    }

    /// Ends a frame: drops the tracks of elements no longer there. True while some track runs
    /// (the window asks for another frame).
    pub fn end(&mut self) -> bool {
        if self.tracks.len() > self.seen.len() {
            let seen: std::collections::HashSet<_> = self.seen.iter().copied().collect();
            self.tracks.retain(|k, _| seen.contains(k));
        }
        if self.anims.len() > self.anims_seen.len() {
            let seen: std::collections::HashSet<_> = self.anims_seen.iter().copied().collect();
            self.anims.retain(|k, _| seen.contains(k));
        }
        self.running
    }
}

/// The paint `p` with keyframe animation `a` at eased progress `t` laid over it: each property
/// `from` names goes from its `from` value to its `to` value (the paint's own when `to` leaves it
/// out; opacity 1 and no transform when the paint has none either).
pub fn keyframes(p: &mut StateStyle, a: &Animation, t: f32) {
    let to = a.to.as_ref();
    if let Some(f) = a.from.opacity {
        let end = to.and_then(|s| s.opacity).or(p.opacity).unwrap_or(1.0);
        p.opacity = Some(f + (end - f) * t);
    }
    if let Some(f) = a.from.transform {
        let end = to
            .and_then(|s| s.transform)
            .or(p.transform)
            .unwrap_or(Transform::IDENTITY);
        p.transform = Some(Transform::lerp(f, end, t));
    }
    let color = |from: Option<Color>, to: Option<Color>, own: Option<Color>| -> Option<Color> {
        let f = from?;
        let end = to.or(own).unwrap_or(Color::TRANSPARENT);
        Value::lerp(Value::Color(f), Value::Color(end), t).color()
    };
    if a.from.background.is_some() {
        p.background = color(a.from.background, to.and_then(|s| s.background), p.background);
    }
    if a.from.foreground.is_some() {
        p.foreground = color(a.from.foreground, to.and_then(|s| s.foreground), p.foreground);
    }
    if a.from.border_color.is_some() {
        p.border_color = color(a.from.border_color, to.and_then(|s| s.border_color), p.border_color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn curves_match_tarve() {
        assert_eq!(ease(Easing::Linear, 0.25), 0.25);
        assert_eq!(ease(Easing::EaseOut, 0.5), 0.875);
        assert_eq!(ease(Easing::EaseInOut, 0.25), 0.0625);
        assert!((ease(Easing::Spring, 0.4) - 1.08).abs() < 0.03);
        assert_eq!(ease(Easing::Spring, 1.0), 1.0);
    }

    #[test]
    fn a_changed_target_transitions_from_the_shown_value() {
        let mut m = Motion::default();
        let t0 = Instant::now();
        let tr = Some(Transition::new(100.0, Easing::Linear));
        assert_eq!(m.value(1, Prop::Width, Value::Num(10.0), tr, t0), Value::Num(10.0));
        assert_eq!(m.value(1, Prop::Width, Value::Num(20.0), tr, t0), Value::Num(10.0));
        let mid = m
            .value(1, Prop::Width, Value::Num(20.0), tr, t0 + Duration::from_millis(50))
            .num()
            .unwrap();
        assert!((mid - 15.0).abs() < 0.01, "{mid}");
        m.begin();
        assert_eq!(
            m.value(1, Prop::Width, Value::Num(20.0), tr, t0 + Duration::from_millis(150)),
            Value::Num(20.0)
        );
        assert!(!m.end());
        // Without a transition a change jumps.
        assert_eq!(m.value(1, Prop::Width, Value::Num(5.0), None, t0), Value::Num(5.0));
    }

    #[test]
    fn motion_from_enters_from_its_values() {
        let mut m = Motion::default();
        let t0 = Instant::now();
        let tr = Some(Transition::new(100.0, Easing::Linear));
        let from = Some(Value::Num(0.0));
        assert_eq!(
            m.value_from(7, Prop::Width, Value::Num(30.0), tr, t0, from),
            Value::Num(0.0)
        );
        let mid = m
            .value_from(
                7,
                Prop::Width,
                Value::Num(30.0),
                tr,
                t0 + Duration::from_millis(50),
                from,
            )
            .num()
            .unwrap();
        assert!((mid - 15.0).abs() < 0.01, "{mid}");
        // Without a transition it shows its own value at once.
        assert_eq!(
            m.value_from(8, Prop::Width, Value::Num(30.0), None, t0, from),
            Value::Num(30.0)
        );
    }

    #[test]
    fn keyframes_pulse_and_stop() {
        let mut m = Motion::default();
        let t0 = Instant::now();
        let a = Animation::new(StateStyle::new().opacity(0.35), 600.0)
            .iterations(6.0)
            .alternate()
            .easing(Easing::Linear);
        assert_eq!(m.animate(1, &a, t0), Some(0.0));
        let half = m.animate(1, &a, t0 + Duration::from_millis(300)).unwrap();
        assert!((half - 0.5).abs() < 0.01);
        // The second run goes backwards.
        let back = m.animate(1, &a, t0 + Duration::from_millis(750)).unwrap();
        assert!((back - 0.75).abs() < 0.01, "{back}");
        assert_eq!(m.animate(1, &a, t0 + Duration::from_millis(3601)), None);
        let mut p = StateStyle::new();
        keyframes(&mut p, &a, 0.5);
        assert!((p.opacity.unwrap() - 0.675).abs() < 1e-4);
    }

    #[test]
    fn reduced_motion_jumps_what_moves_and_keeps_fades() {
        // The frame's flag, not the process-wide one: tests run in parallel.
        let mut m = Motion {
            reduced: true,
            ..Motion::default()
        };
        let t0 = Instant::now();
        let tr = Some(Transition::new(260.0, Easing::EaseOut));
        let ms = |n| t0 + Duration::from_millis(n);

        // A transform (the dock hiding) takes 0 ms, and its transition still ends.
        let shown = Value::Transform(Transform::IDENTITY);
        let hidden = Value::Transform(Transform::translate(0.0, 40.0));
        assert_eq!(m.value(1, Prop::Transform, shown, tr, t0), shown);
        assert_eq!(m.value(1, Prop::Transform, hidden, tr, t0), hidden);
        assert_eq!(m.take_finished(), vec![(1, Prop::Transform)]);
        assert!(m.running_props(1).is_empty());

        // motionFrom keeps only its opacity: the position is there at once (and its transition
        // ends, as the bar's colour sweep waits for), the fade runs.
        let top = m.value_from(2, Prop::Top, Value::Num(0.0), tr, t0, Some(Value::Num(-40.0)));
        assert_eq!(top, Value::Num(0.0));
        assert_eq!(m.take_finished(), vec![(2, Prop::Top)]);
        let fade = Some(Value::Num(0.0));
        assert_eq!(
            m.value_from(2, Prop::Opacity, Value::Num(1.0), tr, t0, fade),
            Value::Num(0.0)
        );
        let mid = m
            .value_from(2, Prop::Opacity, Value::Num(1.0), tr, ms(130), fade)
            .num()
            .unwrap();
        assert!(mid > 0.0 && mid < 1.0, "{mid}");

        // A colour still blends.
        let (dark, light) = (Value::Color(Color::TRANSPARENT), Value::Color(Color::WHITE));
        let linear = Some(Transition::new(100.0, Easing::Linear));
        m.value(3, Prop::Background, dark, linear, t0);
        m.value(3, Prop::Background, light, linear, t0);
        let half = m.value(3, Prop::Background, light, linear, ms(50)).color().unwrap();
        assert!((half.a - 0.5).abs() < 0.01, "{half:?}");

        // A delay is still waited out; then the size jumps.
        let delayed = Some(Transition {
            delay: 100.0,
            ..Transition::new(200.0, Easing::Linear)
        });
        m.value(4, Prop::Width, Value::Num(10.0), delayed, t0);
        assert_eq!(m.value(4, Prop::Width, Value::Num(20.0), delayed, t0), Value::Num(10.0));
        assert_eq!(
            m.value(4, Prop::Width, Value::Num(20.0), delayed, ms(101)),
            Value::Num(20.0)
        );
        assert_eq!(m.take_finished(), vec![(4, Prop::Width)]);

        // A bounce stands still; an opacity pulse runs on.
        let bounce = Animation::new(StateStyle::new().transform(Transform::IDENTITY), 120.0)
            .to(StateStyle::new().transform(Transform::translate(0.0, -12.0)))
            .easing(Easing::Linear);
        assert_eq!(m.animate(5, &bounce, ms(60)), None);
        let pulse = Animation::new(StateStyle::new().opacity(0.35), 600.0).easing(Easing::Linear);
        m.animate(6, &pulse, t0);
        let p = m.animate(6, &pulse, ms(300)).unwrap();
        assert!((p - 0.5).abs() < 0.01, "{p}");

        // With motion on, the same transform moves.
        m.reduced = false;
        assert_eq!(m.value(1, Prop::Transform, shown, tr, t0), hidden);
        assert!(m.take_finished().is_empty());
    }
}
