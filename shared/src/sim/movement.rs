//! Getting about: walking toward where a player was sent (faster in a rift, slower chilled),
//! arriving, spawn points, waygates and pickups underfoot.

use super::*;

use lightyear::prelude::PeerId;

use crate::classes::{AbilityKind, ClassId};
use crate::map::{Map, STEP_UP};
use crate::config::{AIR_ACCEL, AIR_CONTROL_SPEED, GRAVITY, GROUND_ACCEL, GROUND_FRICTION, HOP_KEEP, HOP_MOST_SPEED, HOP_WINDOW_TICKS, JUMP_HEIGHT, RISE_GRAVITY, ROLL_SPEED, SPRINT_SPEED, STEP_DOWN, STOP_SPEED};
use crate::protocol::{AttackState, Chilled, Dashing, Hasted, LastSwing, Motion, PlayerInput, Roll, Rolling, Stamina, Waygate};

/// Advance a player one tick on `map`: straight the way its keys walk it, or else toward the
/// point it was told to walk to (point-and-click), pathfinding there. Unreachable or missing
/// targets mean standing still. Marsh slows the step by the ground it starts on.
pub fn step_player(map: &Map, pos: Vec2, input: &PlayerInput, speed: f32) -> Vec2 {
    let speed = speed * map.speed_factor_at(pos);
    if let Some(dir) = input.walk.try_normalize() {
        return walk_step(map, pos, dir * speed * TICK_DT);
    }
    let Some(target) = input.move_to else { return pos };
    let Some(waypoint) = map.next_waypoint(pos, target) else { return pos };
    let to_waypoint = waypoint - pos;
    let step = speed * TICK_DT;
    if to_waypoint.length() <= step { waypoint } else { pos + to_waypoint.normalize() * step }
}

/// One step straight by `step`, sliding along whatever blocks it (just its free axis), or
/// standing if both are blocked.
fn walk_step(map: &Map, pos: Vec2, step: Vec2) -> Vec2 {
    [step, step.with_y(0.0), step.with_x(0.0)]
        .into_iter()
        .map(|s| pos + s)
        .find(|&next| map.line_walkable(pos, next))
        .unwrap_or(pos)
}

/// One tick (`tick`) of a player's movement: frozen in place while rooted, dashing, standing
/// still while winding up an attack, or walking at its class's speed (with momentum: see
/// `move_player_boosted`). A slow or a haste changes how fast it walks and dashes alike (a dash
/// still goes its full distance, just slower or faster: each step comes off what's `left` of
/// it here, and `abilities::step` ends it once that's none). Marsh slows walking, not dashing.
#[allow(clippy::too_many_arguments)]
pub fn move_player(
    map: &Map,
    pos: Vec2,
    input: &PlayerInput,
    class: ClassId,
    attack: &AttackState,
    dashing: &mut Dashing,
    motion: &mut Motion,
    (stamina, rolling): (&mut Stamina, &mut Rolling),
    chilled: &Chilled,
    hasted: &Hasted,
    tick: u32,
) -> Vec2 {
    move_player_boosted(map, pos, input, class, attack, dashing, motion, (stamina, rolling), chilled, hasted, tick, 1.0)
}

/// `move_player`, its walking (not its dashing) `boost` times as fast: standing in its own rift.
///
/// Walking has momentum (`motion`): the keys ask for a speed and a way, and the ground
/// accelerates the walker toward it (`GROUND_ACCEL`) and slows it when they ask for nothing
/// (`GROUND_FRICTION`, high: only a short slide to a stop); in the air the keys only steer a little
/// (`AIR_ACCEL` up to `AIR_CONTROL_SPEED`). A boost (or a slow: a shot winding up,
/// `winding_speed`) changes the speed asked for, not the speed it's going: the ground brings it
/// to that in a few steps, the air hardly at all. Whatever blocks a step stops that part of the
/// motion. Up and down: on the ground it follows the ground, up a slope and down one (not off a
/// ledge: `STEP_DOWN`); `input.jumping()` on the ground sends it up (`jump_speed`); in the air it
/// falls (`GRAVITY`) until the ground. A dash carries on the way it was going when it set out
/// (`Dash::carry`), steered by the walking keys, the dash on top. A dash or a click-to-walk sets the motion by where it
/// went, so a dash off a ledge flies on out, and one out of a run comes out of it faster; a click-to-walk goes on at its speed, not sliding
/// on what it went the tick before, and slides to a stop only once it's dropped.
///
/// Sprinting (`input.sprint`) asks for more speed (`SPRINT_SPEED`) while its keys walk it over
/// the ground, and spends its `stamina` each tick it does; any other tick the stamina rests, and
/// fills (`Stamina::step`). Not in the air, standing, dashing or held, where it would spend for
/// nothing.
///
/// A roll (`input.roll`, a press) starts, on the ground or in the air, if nothing holds it, it
/// isn't dashing and its stamina pays for it (`Stamina::roll`); else the press is dropped. One pressed in the
/// middle of another takes its place (the other way to turn back, the same way to go on): only
/// the stamina says how many. While it lasts the fighter is thrown that way
/// at its pace (`ROLL_SPEED` times its walk, slowed and hasted and bogged down as its walk is),
/// whatever its keys ask: stepped as a walk is, so what stops a walk stops it and a ledge it
/// goes off it falls from; and a jump out of it ends it there, taking its burst along. Over, it leaves the fighter going that
/// fast that way (`motion`), for the ground to slow as it does anything faster than a walk.
/// Held in place or dashing off, a roll under way is over there and then.
///
/// Hops: speed above its walking pace (a roll's burst, a sprint's, a dash's) is the ground's to
/// rub off, but not for the first few ticks after it comes down or out of a roll
/// (`HOP_WINDOW_TICKS`, `Motion::landed_at`), and a jump takes it along: all of its walking
/// pace and most of what it had over it (`HOP_KEEP`, each jump), never more than a hop goes
/// (`HOP_MOST_SPEED` times its pace). So with Space held (jumping the tick it lands) a burst
/// lasts hop after hop, a little less each time; let go, it's back to a walk a few steps after
/// it lands. The air's steering turns a hopper, and may speed one up, but not past that most.
/// The pace all that is measured by is its walk's as slowed or hasted now, on the ground it
/// takes off from: chilled, or taking off out of a marsh or water, a hopper keeps that much
/// less.
#[allow(clippy::too_many_arguments)]
pub fn move_player_boosted(
    map: &Map,
    pos: Vec2,
    input: &PlayerInput,
    class: ClassId,
    attack: &AttackState,
    dashing: &mut Dashing,
    motion: &mut Motion,
    (stamina, rolling): (&mut Stamina, &mut Rolling),
    chilled: &Chilled,
    hasted: &Hasted,
    tick: u32,
    boost: f32,
) -> Vec2 {
    let speed = chilled.speed_factor(tick) * hasted.speed_factor(tick);
    let held = chilled.rooted_at(tick) || chilled.lifted_at(tick);
    // Its feet, and what it stands on there (the ground, a roof, crates), by which it walks.
    let feet = motion.height;
    // Still going up, it's in the air, whatever it brushed the top of on the way.
    let grounded = feet <= map.floor_at(pos, feet) + 1e-3 && motion.rise <= 0.0;
    // A roll: held or dashing off, one under way is over; else its key starts one, from the
    // ground or in the air, if the stamina pays for it (in place of one under way, if one is).
    if held || dashing.0.is_some() {
        if rolling.at(tick).is_some() {
            rolling.0 = None;
        }
    } else if let Some(dir) = input.roll.try_normalize()
        && stamina.roll(tick)
    {
        rolling.0 = Some(Roll { started_at: tick, dir });
    }
    // A jump out of a roll under way ends the roll there, and it takes off with the roll's
    // burst: the first hop of a run of them. (Not on the tick it starts: it has no burst yet.)
    if rolling.at(tick).is_some_and(|roll| tick > roll.started_at) && input.jumping() && grounded {
        rolling.0 = None;
    }
    let roll = rolling.at(tick);
    // Leaving the ground this tick, it isn't slowed by it: it takes off as fast as it went.
    let jumps = input.jumping() && grounded && !held && dashing.0.is_none() && roll.is_none();
    // How high its feet are for what's in its way this tick: going up, as high as they get by
    // its end (taking off, as high as the jump lifts them), so it's already up off what it's
    // rising past, and a leap from a chasm's very lip goes out over it.
    let clear = feet + if jumps { jump_speed() } else { motion.rise.max(0.0) } * TICK_DT;
    // Sprinting: only where its keys walk it over the ground this tick.
    let afoot = grounded && !jumps && !held && dashing.0.is_none() && attack.winding_up().is_none() && input.walk != Vec2::ZERO;
    let sprint = if stamina.step(input.sprint && afoot, roll.is_some(), tick) { SPRINT_SPEED } else { 1.0 };
    let mut next = pos;
    if held {
        motion.along = Vec2::ZERO;
    } else if let Some(dash) = &mut dashing.0 {
        let pace = match class.def().ability(dash.slot).map(|ability| ability.kind) {
            Some(AbilityKind::Dash(def)) => def.pace(),
            _ => 0.0,
        };
        if dash.left == dash.length {
            dash.carry = motion.along;
        }
        // Launched, not on rails: the walking keys steer what it carries on top of the dash as
        // they steer a walk, so it strafes off the dash's line or brakes, though they never push
        // it faster than walking; and nothing rubs it down meanwhile, so a run's speed lasts.
        let wish = input.walk.normalize_or_zero();
        if wish != Vec2::ZERO {
            let walk_speed = class.def().move_speed * speed;
            dash.carry += wish * (walk_speed - dash.carry.dot(wish)).clamp(0.0, GROUND_ACCEL * walk_speed * TICK_DT);
        }
        next = dash.step(map, pos, pace * speed, clear);
        motion.along = (next - pos) / TICK_DT;
    } else if let Some(roll) = roll {
        // Thrown the way it rolls at its pace, its keys having no say, stepped as a walk is.
        let ground = if grounded { map.speed_factor_at(pos) } else { 1.0 };
        (next, motion.along) = slide(map, pos, roll.dir * class.def().move_speed * ROLL_SPEED * speed * ground, clear);
        // Coming out of it on the ground, it's as one just come down: its burst is its to hop
        // with. (In the air it has that when it lands.)
        if grounded && rolling.at(tick + 1).is_none() {
            motion.landed_at = Some(tick);
        }
    } else if attack.winding_up().is_some() {
        motion.along = Vec2::ZERO;
    } else if input.walk != Vec2::ZERO || (motion.along != Vec2::ZERO && input.move_to.is_none()) {
        // Slowed by what it walks through (a marsh, wading) only with its feet in it.
        let ground = if grounded { map.speed_factor_at(pos) } else { 1.0 };
        let wish_speed = class.def().move_speed * speed * boost * ground * sprint;
        let wish = input.walk.normalize_or_zero();
        // Its walking pace here and now: what speed over it is a hop's to keep, or the ground's
        // to rub off. (A shot winding up slows its legs, not what it carries.)
        let pace = class.def().move_speed * speed * boost.max(1.0) * ground;
        let mut v = motion.along;
        // Just down and still faster than it walks: the ground leaves it that a few ticks.
        let carried = v.length() > pace && motion.landed_at.is_some_and(|at| tick.wrapping_sub(at) <= HOP_WINDOW_TICKS);
        if grounded && !jumps && !carried {
            let going = v.length();
            if going > 0.0 {
                let drop = going.max(STOP_SPEED) * GROUND_FRICTION * TICK_DT;
                v *= (going - drop).max(0.0) / going;
            }
        }
        if wish != Vec2::ZERO {
            let (cap, accel) = if grounded { (wish_speed, GROUND_ACCEL) } else { (wish_speed.min(AIR_CONTROL_SPEED), AIR_ACCEL) };
            let push = wish * (cap - v.dot(wish)).clamp(0.0, accel * wish_speed * TICK_DT);
            // Taking off, the ground only brings it up to its walking speed, never past it: a
            // key held sideways through a run of jumps turns it less the faster it already
            // goes (and not at all past walking speed: only the air steers it then), instead
            // of a shove each jump that adds up to a sidestep.
            let before = v.length();
            v += if jumps { push * within(v, push, v.length().max(wish_speed)) } else { push };
            // In the air the keys turn it whatever its speed, and add to it only up to the most
            // a hop goes.
            if !grounded {
                v = v.clamp_length_max(before.max(pace * HOP_MOST_SPEED));
            }
        }
        // Taking off, it takes its walking pace and most of what it had over it, up to the most
        // a hop goes.
        let going = v.length();
        if jumps && going > pace {
            v *= (pace + (going - pace) * HOP_KEEP).min(pace * HOP_MOST_SPEED) / going;
        }
        (next, motion.along) = slide(map, pos, v, clear);
    } else if let Some(target) = input.move_to {
        next = step_player(map, pos, input, class.def().move_speed * speed * boost);
        // Arrived, it stands there: it doesn't slide on past the point.
        motion.along = if arrived(map, next, target) { Vec2::ZERO } else { (next - pos) / TICK_DT };
    }
    let under = map.floor_at(next, feet);
    if jumps {
        motion.rise = jump_speed();
    }
    if grounded && motion.rise <= 0.0 && motion.height <= under + STEP_DOWN {
        // On the ground, up or down it.
        motion.height = under;
        motion.rise = 0.0;
    } else {
        // Going up it's pulled back harder than it falls: a quick leap, the same fall.
        motion.rise -= if motion.rise > 0.0 { RISE_GRAVITY } else { GRAVITY } * TICK_DT;
        motion.height += motion.rise * TICK_DT;
        // Its head meeting the underside of something over it (eaves): no higher.
        let ceiling = map.ceiling_at(next, feet);
        if motion.height > ceiling {
            motion.height = ceiling.max(under);
            motion.rise = motion.rise.min(0.0);
        }
        // Down onto what's under it; going up past the top of something low it's stepping over
        // (a chasm's lip, a crate's edge), up onto it and on up.
        if motion.height <= under {
            if motion.rise <= 0.0 {
                motion.landed_at = Some(tick);
            }
            motion.height = under;
            motion.rise = motion.rise.max(0.0);
        }
    }
    next
}

/// A tick's step from `pos` going `v` (m/s), over what's no higher than `clear`: the whole step,
/// or each axis of it that's open; a blocked axis stops that part of the motion. Where it comes
/// to, and how it's going then.
fn slide(map: &Map, pos: Vec2, mut v: Vec2, clear: f32) -> (Vec2, Vec2) {
    let step = v * TICK_DT;
    if map.line_walkable_at(pos, pos + step, clear) {
        return (pos + step, v);
    }
    if map.line_walkable_at(pos, pos + step.with_y(0.0), clear) {
        v.y = 0.0;
        return (pos + step.with_y(0.0), v);
    }
    if map.line_walkable_at(pos, pos + step.with_x(0.0), clear) {
        v.x = 0.0;
        return (pos + step.with_x(0.0), v);
    }
    (pos, Vec2::ZERO)
}

/// How much of `push` (0 to 1) can be added to `v` with it still no faster than `most`.
fn within(v: Vec2, push: Vec2, most: f32) -> f32 {
    let (a, b, c) = (push.length_squared(), v.dot(push), v.length_squared() - most * most);
    if a <= 0.0 {
        return 1.0;
    }
    ((-b + (b * b - a * c).max(0.0).sqrt()) / a).clamp(0.0, 1.0)
}

/// How fast a jump leaves the ground (m/s): enough to reach `JUMP_HEIGHT` against
/// `RISE_GRAVITY`, as it's stepped tick by tick (each tick's pull taken before its rise, which
/// would otherwise cost it about half a tick's rise of its height).
pub fn jump_speed() -> f32 {
    let half_tick = RISE_GRAVITY * TICK_DT / 2.0;
    half_tick + (half_tick * half_tick + 2.0 * RISE_GRAVITY * JUMP_HEIGHT).sqrt()
}

/// Ground a strike tore open (`RiftDef`), hasting `owner` while its body is in it, until `until`
/// (a tick): its lane (from `from` out to `range` from `origin` along `dir`, `width` wide), torn
/// in what the blade came down on there from feet `feet` high (`struck_surface`), and how much
/// faster it walks there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rift {
    pub owner: PeerId,
    pub origin: Vec2,
    pub feet: f32,
    pub dir: Vec2,
    pub from: f32,
    pub range: f32,
    pub width: f32,
    pub until: u32,
    pub haste: f32,
    /// What it burns its striker's foes standing in it for, a pulse, and the share of that its
    /// striker is healed (`RiftDef`).
    pub burn: i32,
    pub leech: f32,
}

impl Rift {
    /// The rift a swing tears open, if its class's strike tears any: over the swing's lane
    /// (empowered or not), from where `owner` stood at `pos` (as far aside as it ran:
    /// `LastSwing::aside`), its feet `feet` high.
    pub fn torn(owner: PeerId, class: ClassId, pos: Vec2, feet: f32, swing: &LastSwing) -> Option<Rift> {
        let attack = &class.def().attack;
        let (rift, (from, range, width)) = (attack.rift?, attack.lane_grown(swing.empowered, swing.grown)?);
        let dir = swing.dir.normalize_or_zero();
        Some(Rift { owner, origin: swing.lane_from(pos), feet, dir, from, range, width, until: swing.tick + rift.ticks, haste: rift.haste, burn: rift.burn, leech: rift.leech })
    }

    /// Is a body at `at`, its feet `feet` high, `size` big (`ClassDef::hit_size`), in it at
    /// `tick`: touching it across the ground,
    /// and standing on what it's torn in there (within a step of it), not up over it (a jump, a
    /// roof) or down under it?
    pub fn holds(&self, map: &Map, (at, feet, size): (Vec2, f32, f32), tick: u32) -> bool {
        let to = at - self.origin;
        let body = PLAYER_RADIUS * size;
        let (along, across) = (to.dot(self.dir), to.perp_dot(self.dir).abs());
        tick < self.until
            && (self.from - body..=self.range + body).contains(&along)
            && across <= self.width / 2.0 + body
            && (feet - struck_surface(map, self.origin, at, self.feet)).abs() <= STEP_UP
    }
}

/// Is a player at `pos` close enough to take the pickup lying at `at`? Only the server decides.
pub fn touches_pickup(pos: Vec2, at: Vec2) -> bool {
    pos.distance(at) <= PICKUP_RADIUS
}

/// Which end of `gate` a player at `pos` stands on, if either (open or not). Only the server
/// decides who goes through.
pub fn gate_end_at(gate: &Waygate, pos: Vec2) -> Option<usize> {
    gate.ends.iter().position(|end| pos.distance(*end) <= GATE_RADIUS)
}

/// How much a heal pickup restores to a player of `max_hp`.
pub fn heal_amount(max_hp: i32) -> i32 {
    (max_hp as f32 * HEAL_FRACTION).ceil() as i32
}

/// True once a player stands on the clicked point (pulled in, if it hugs a wall: where the walk
/// ends, see `Map::next_waypoint`). Exact: `step_player` snaps onto it.
pub fn arrived(map: &Map, pos: Vec2, target: Vec2) -> bool {
    pos == target || (target.is_finite() && pos == map.standing_point(target))
}

/// `map`'s spawn point farthest from every other player (server-side; the result is replicated).
pub fn pick_spawn_point(map: &Map, others: impl IntoIterator<Item = Vec2> + Clone) -> Vec2 {
    let clearance = |p: Vec2| others.clone().into_iter().map(|o| o.distance(p)).fold(f32::MAX, f32::min);
    map.spawn_points
        .iter()
        .copied()
        .max_by(|a, b| clearance(*a).total_cmp(&clearance(*b)))
        .unwrap()
}
