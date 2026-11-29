//! A dash toward the aim, through fighters, cutting each one crossed for `damage`; it stops at
//! walls. Until the dasher's body reaches the cursor (`DashDef::length`), at least
//! `min_distance` (if given; without it, always all the way) and at most `distance`. Covers
//! `distance` in `ticks` at normal speed (longer slowed, shorter hasted), so a shorter one is
//! over sooner; eased out, most of the way is covered early and it comes to rest softly. It
//! comes on top of the way the dasher was already going (`Dash::carry`), so it adds to a run's
//! or a jump's speed instead of taking it away.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use super::AbilitySlot;
use crate::config::{BODY_HEIGHT, PLAYER_RADIUS, TICK_DT};
use crate::map::Map;

#[derive(Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct DashDef {
    pub distance: f32,
    #[serde(default)]
    pub min_distance: Option<f32>,
    pub ticks: u32,
    pub damage: i32,
}

impl DashDef {
    /// How far a dash aimed `aim` (from the dasher to the cursor) goes: until the front of the
    /// dasher's body reaches the cursor (where its aim indicator, the ground its body sweeps,
    /// ends), within its `min_distance` and `distance`; or all the way without a `min_distance`.
    pub fn length(&self, aim: Vec2) -> f32 {
        match self.min_distance {
            Some(min) => (aim.length() - PLAYER_RADIUS).clamp(min, self.distance),
            None => self.distance,
        }
    }

    /// How far it goes a tick at normal speed.
    pub fn pace(&self) -> f32 {
        self.distance / self.ticks as f32
    }

    /// The dash the ability in `slot` starts at `tick`, toward `dir`, aimed `aim`.
    pub fn start(&self, slot: AbilitySlot, dir: Vec2, aim: Vec2, tick: u32) -> Dash {
        let length = self.length(aim);
        Dash { started_at: tick, dir, length, left: length, slot, carry: Vec2::ZERO }
    }
}

/// A dash in progress: moving toward `dir` from `started_at` until it has covered its `length`
/// (`left` is how much of it is still to go). Started by the ability in `slot`: its pace, and
/// the damage it cuts for. `carry` is how fast (m/s) the dasher was already going when it set
/// out (`move_player`): it goes on going that way all through the dash, the dash on top of it,
/// steered by the walking keys as it goes (a strafe off the dash's line), and comes out of it
/// going that fast plus the dash's last stride.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Dash {
    pub started_at: u32,
    pub dir: Vec2,
    pub length: f32,
    pub left: f32,
    pub slot: AbilitySlot,
    pub carry: Vec2,
}

impl Dash {
    /// One tick of it from `pos`, at `pace` (its own, slowed or hasted): where the dasher is
    /// after it. It takes as many ticks as its length at that pace would, but eased out: the way
    /// covered by each tick falls off (quadratically) toward the end, so it sets out fast and
    /// comes to rest softly. How far along that curve it is comes from what's `left`, so a pace
    /// that changes mid-dash (a slow running out, a haste) only changes how fast it goes on along
    /// it: it still ends. With it, the way it carries on (`carry`); a wall in
    /// the way of that stops it (the part of it the wall blocks), leaving the dash on its own. The dash is counted whether or not
    /// a wall (or water's edge, anything unwalkable) stops it; one whose top is under the
    /// dasher's `feet` doesn't (`Map::line_walkable_at`).
    pub fn step(&mut self, map: &Map, pos: Vec2, pace: f32, feet: f32) -> Vec2 {
        let ticks = (self.length / pace.max(1e-6)).ceil().max(1.0);
        // The share of its time gone by, from the share of its way still to go: the way gone is
        // `1 - (1 - time)²` of its length.
        let gone = 1.0 - (self.left / self.length).clamp(0.0, 1.0).sqrt();
        let next = (gone + 1.0 / ticks).min(1.0);
        let step = (self.left - self.length * (1.0 - next).powi(2)).clamp(0.0, self.left);
        self.left -= step;
        let dashed = pos + self.dir * step;
        // Whatever part of the carry a wall blocks stops, as a walk's does.
        for carry in [self.carry, self.carry.with_y(0.0), self.carry.with_x(0.0)] {
            let carried = dashed + carry * TICK_DT;
            if way_clear(map, pos, carried, feet) {
                self.carry = carry;
                return carried;
            }
        }
        self.carry = Vec2::ZERO;
        if way_clear(map, pos, dashed, feet) { dashed } else { pos }
    }

    /// Whether it has gone its whole length. Not quite zero: rounding leaves a sliver after the
    /// last full step.
    pub fn over(&self) -> bool {
        self.left < 1e-4
    }
}

/// How long a piece (meters) a dash's step is checked in (`way_clear`): about a walker's.
const STRIDE: f32 = 0.2;

/// Whether a dasher with its feet `feet` high can go straight from `a` to `b`: checked a stride
/// at a time, each from what the one before came onto. A step is let rise as much as it's long,
/// and a dash's is long: taken whole, it went straight up a sheer face as tall as that. In
/// strides it goes up a ramp or steps, as a walk does, and stops at a face.
fn way_clear(map: &Map, a: Vec2, b: Vec2, feet: f32) -> bool {
    let strides = ((b - a).length() / STRIDE).ceil().max(1.0) as u32;
    let mut feet = feet;
    (0..strides).all(|n| {
        let (from, to) = (a.lerp(b, n as f32 / strides as f32), a.lerp(b, (n + 1) as f32 / strides as f32));
        let clear = map.line_walkable_at(from, to, feet);
        // Up onto what it came to; never down, so one in the air stays as high as it was.
        feet = feet.max(map.floor_at(to, feet));
        clear
    })
}

/// A fighter's dash in progress, if any. Server-authoritative, replicated and shown like
/// `AttackState`.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct Dashing(pub Option<Dash>);

/// Does a dash at `dasher` cut `target`, each with how high its feet are, the target `size` big
/// (`ClassDef::hit_size`)? Bodies touching (side
/// by side, and one not over the other's head), and not through a wall.
pub fn hits(map: &Map, (dasher, from): (Vec2, f32), (target, feet, size): (Vec2, f32, f32)) -> bool {
    dasher.distance(target) <= PLAYER_RADIUS * (1.0 + size) && feet < from + BODY_HEIGHT && feet + BODY_HEIGHT * size > from && map.shot_clear((dasher, from), (target, feet))
}

/// Does a dash that went from `start` to `end` this tick, headed `dir`, its dasher's feet `from`
/// high, cut `target`? Whoever its body touched anywhere on the way (`hits`, where it passed
/// them closest), not only where it came to rest: a step is longer than a body is wide, and one
/// standing right before the dasher was gone through untouched. Not one behind where it set out
/// from this tick: left behind, not dashed into.
pub fn cuts(map: &Map, (start, end, dir, from): (Vec2, Vec2, Vec2, f32), body: (Vec2, f32, f32)) -> bool {
    let target = body.0;
    if (target - start).dot(dir) < 0.0 {
        return false;
    }
    let way = end - start;
    let along = if way.length_squared() > 1e-9 { ((target - start).dot(way) / way.length_squared()).clamp(0.0, 1.0) } else { 1.0 };
    hits(map, (start + way * along, from), body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::MapId;

    /// A step is let rise as much as it's long, and a dash's first is long: taken whole it went
    /// straight up a face too steep to walk, as long as the face was no taller than the step.
    #[test]
    fn a_dash_stops_at_a_face_its_step_is_long_enough_to_have_gone_up() {
        // Somewhere a step as long as a dash's stands well higher at its far end: not walked up,
        // yet within what a step that long taken whole is let rise.
        let found = MapId::ALL.into_iter().find_map(|id| {
            let map = id.map();
            map.tiles().map(|(t, _)| t).filter(|&t| map.walkable(t)).find_map(|t| {
                let a = Map::center(t);
                let feet = map.height_at(a);
                [Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y].into_iter().flat_map(|dir| [1.8, 2.28, 3.18].map(|step| (dir, step))).find_map(|(dir, step)| {
                    let b = a + dir * step;
                    let face = map.height_at(b) - feet > 0.9 && !map.line_walkable(a, b) && map.line_walkable_at(a, b, feet);
                    face.then_some((map, a, dir, step))
                })
            })
        });
        let (map, a, dir, step) = found.expect("a face like that on some map");
        let mut dash = Dash { started_at: 0, dir, length: step, left: step, slot: AbilitySlot(0), carry: Vec2::ZERO };
        // Its whole length in the one step.
        assert_eq!(dash.step(map, a, step, map.height_at(a)), a, "it went up the face");
    }

    #[test]
    fn a_dash_cuts_who_it_goes_through_and_no_one_behind_where_it_set_out() {
        let map = MapId::default().map();
        let a = map.tiles().map(|(t, _)| t).find(|&t| (-2..=4).all(|dx| map.walkable(t + IVec2::X * dx))).map(Map::center).expect("open ground");
        let feet = map.height_at(a);
        let stepped = (a, a + Vec2::X * 2.2, Vec2::X, feet);
        let body = |x: f32| (a + Vec2::X * x, feet, 1.0);
        assert!(cuts(map, stepped, body(0.8)), "one right before it, gone through");
        assert!(!hits(map, (stepped.1, feet), body(0.8)), "(whom where it came to rest alone doesn't reach)");
        assert!(cuts(map, stepped, body(2.7)), "one it came to rest against");
        assert!(!cuts(map, stepped, body(-0.5)), "one behind where it set out");
        assert!(!cuts(map, stepped, body(4.0)), "one further on than it got");
    }
}
