// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! Speed curves: the arithmetic the commands share.
//!
//! A curve is a handful of `(at, speed)` points over the clip, joined by
//! straight lines; the engine's [`SpeedCurve`] turns them into a time map.

use concat_core::SpeedCurve;

use crate::model::SpeedPoint;

/// The engine's curve for these points, or None when they make no curve.
pub fn curve_of(points: &[SpeedPoint]) -> Option<SpeedCurve> {
    let raw: Vec<(f64, f64)> = points
        .iter()
        .map(|point: &SpeedPoint| (point.at, point.speed))
        .collect();
    SpeedCurve::new(&raw)
}

/// Source seconds per timeline second over a whole clip with these points;
/// the constant rate's equivalent for a curve.
pub fn mean_of(points: &[SpeedPoint]) -> f64 {
    curve_of(points).map(|curve| curve.mean()).unwrap_or(1.0)
}

/// Split a normalized speed curve into two local windows and return the
/// consumed source fraction at the seam. The native engine owns integration.
pub fn split_curve(points:&[SpeedPoint],at:f64)->Option<(Vec<SpeedPoint>,Vec<SpeedPoint>,f64)> {
    if !at.is_finite() || at<=0.0 || at>=1.0 { return None; }
    let curve=curve_of(points)?;
    let seam=curve.speed_at(at);
    let left_seam=curve.points().iter().find(|p|p.0==at).map(|p|p.1).unwrap_or(seam);
    let right_seam=curve.points().iter().rev().find(|p|p.0==at).map(|p|p.1).unwrap_or(seam);
    let mut left:Vec<_>=curve.points().iter().filter(|p|p.0<at)
        .map(|p|SpeedPoint{at:p.0/at,speed:p.1}).collect();
    left.push(SpeedPoint{at:1.0,speed:left_seam});
    let mut right=vec![SpeedPoint{at:0.0,speed:right_seam}];
    right.extend(curve.points().iter().filter(|p|p.0>at)
        .map(|p|SpeedPoint{at:(p.0-at)/(1.0-at),speed:p.1}));
    Some((left,right,curve.consumed(at)))
}

/// Source offset at a normalized time, extending the endpoint rate outside
/// the original clip. Used by trims without stretching the retained ramp.
pub fn extended_consumed(curve:&SpeedCurve,at:f64)->f64 {
    if at<0.0 { at*curve.points()[0].1 }
    else if at>1.0 { curve.consumed(1.0)+(at-1.0)*curve.points().last().unwrap().1 }
    else { curve.consumed(at) }
}

/// Restrict a curve to a retained interval, with constant endpoint extension.
pub fn window_curve(curve:&SpeedCurve,from:f64,to:f64)->Vec<SpeedPoint> {
    let rate=|at:f64,right:bool| {
        (if right {curve.points().iter().rev().find(|p|p.0==at).map(|p|p.1)}
        else {curve.points().iter().find(|p|p.0==at).map(|p|p.1)})
            .unwrap_or_else(||curve.speed_at(at))
    };
    let mut points=vec![SpeedPoint{at:0.0,speed:rate(from,true)}];
    points.extend(curve.points().iter().filter(|p|p.0>from&&p.0<to)
        .map(|p|SpeedPoint{at:(p.0-from)/(to-from),speed:p.1}));
    points.push(SpeedPoint{at:1.0,speed:rate(to,false)});
    points
}

#[cfg(test)]
mod split_tests {
    use super::*;
    #[test]
    fn trim_windows_preserve_source_mapping_with_extensions() {
        let curve=SpeedCurve::new(&[(0.0,0.5),(0.4,3.0),(0.4,1.0),(1.0,2.0)]).unwrap();
        for (from,to) in [(-0.3,1.0),(0.4,1.0),(0.0,0.7),(0.0,1.4)] {
            let window=curve_of(&window_curve(&curve,from,to)).unwrap();
            for step in 0..=100 {
                let t=step as f64/100.0;
                let expected=extended_consumed(&curve,from+(to-from)*t)-extended_consumed(&curve,from);
                assert!(((to-from)*window.consumed(t)-expected).abs()<1e-10);
            }
        }
    }
    #[test]
    fn split_windows_preserve_source_mapping() {
        let points=vec![SpeedPoint{at:0.0,speed:0.5},SpeedPoint{at:0.4,speed:3.0},
            SpeedPoint{at:0.4,speed:1.0},SpeedPoint{at:1.0,speed:2.0}];
        let original=curve_of(&points).unwrap();
        for at in [0.2,0.4,0.8] {
            let (l,r,seam)=split_curve(&points,at).unwrap();
            let l=curve_of(&l).unwrap();let r=curve_of(&r).unwrap();
            for step in 0..=100 {
                let t=step as f64/100.0;
                assert!((at*l.consumed(t)-original.consumed(at*t)).abs()<1e-10);
                assert!((seam+(1.0-at)*r.consumed(t)-original.consumed(at+(1.0-at)*t)).abs()<1e-10);
            }
        }
    }
}
