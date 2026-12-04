// SPDX-License-Identifier: AGPL-3.0-or-later
//! Authoring math only. Renderers continue to consume ordinary native keys.

pub(crate) fn smootherstep(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * t * (10.0 + t * (-15.0 + 6.0 * t))
}

/// Quintic Hermite with endpoint position, velocity and acceleration.
/// Derivatives are in seconds; `span` converts them to the unit interval.
pub(crate) fn quintic(t: f64, span: f64, from: [f64; 3], to: [f64; 3]) -> f64 {
    let [p, v, a] = from;
    let c1 = v * span;
    let c2 = 0.5 * a * span * span;
    let d = to[0] - p - c1 - c2;
    let v = to[1] * span - c1 - 2.0 * c2;
    let a = to[2] * span * span - 2.0 * c2;
    p + t * (c1 + t * (c2 + t * (10.0*d - 4.0*v + 0.5*a
        + t * (-15.0*d + 7.0*v - a + t * (6.0*d - 3.0*v + 0.5*a)))))
}

/// Unit-mass underdamped spring with an explicit displacement and velocity.
/// No frame integration or accumulated numerical energy.
pub(crate) fn spring(t: f64, displacement: f64, velocity: f64, decay: f64, frequency: f64) -> f64 {
    let phase = frequency * t;
    (-decay*t).exp() * (displacement*phase.cos()
        + (velocity + decay*displacement)/frequency*phase.sin())
}

pub(crate) fn log_lerp(from: f64, to: f64, t: f64) -> f64 {
    (from.ln() + (to.ln() - from.ln()) * t).exp()
}

/// Bounded spatial arc-length lookup. Timing is applied to distance after
/// inversion, so curved paths do not acquire accidental speed surges.
pub(crate) fn arc_parameter(path: impl Fn(f64) -> [f64; 2], distance: f64) -> f64 {
    const STEPS: usize = 96;
    let mut lengths = [0.0; STEPS + 1];
    let mut previous = path(0.0);
    for i in 1..=STEPS {
        let point = path(i as f64 / STEPS as f64);
        lengths[i] = lengths[i-1] + (point[0]-previous[0]).hypot(point[1]-previous[1]);
        previous = point;
    }
    let target = distance.clamp(0.0, 1.0) * lengths[STEPS];
    if lengths[STEPS] <= 1e-12 { return distance.clamp(0.0, 1.0); }
    let right = lengths.partition_point(|s| *s < target).clamp(1, STEPS);
    let fraction = (target-lengths[right-1])/(lengths[right]-lengths[right-1]).max(1e-12);
    (right as f64 - 1.0 + fraction) / STEPS as f64
}
