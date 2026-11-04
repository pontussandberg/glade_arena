//! The mob walk audit: `cargo test -p arena-shared mob_walk_audit -- --ignored --nocapture`.
//!
//! The rule the monsters are held to: a monster walks the natural route to its prey whenever one
//! exists on foot (the flow field: the same steps a walker takes, no jumping), and climbs only
//! when none does. Each walk here is run as the server runs it: `Map::steer` decides where the
//! monster goes (`brain::steer`), the sim walks it (`step_player`: a walk slides along what's in the
//! way, a move goes through `next_waypoint`), and it climbs (`brain::climb_spot`) after three
//! seconds without getting anywhere out of reach. Walks are seeded, so a run is repeatable.

use super::*;
use crate::config::{TICK_DT, TICK_HZ};

const WALKS: usize = 600;
const SECONDS: f32 = 120.0;
const REACH: f32 = 1.2;
const SPEED: f32 = 3.2;
const CLIMB_AFTER: f32 = 2.0;
const CLIMB_SPEED: f32 = 2.2;
const CLIMB_GIVE_UP: f32 = 10.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Outcome {
    Reached,
    /// On a route, but stopped moving for the last ten seconds.
    Stalled,
    /// On a route, moving, but over and over the same few places.
    Looped,
    /// On a route, still making its way when the time ran out.
    Slow,
    /// No route on foot: reached only if climbing got it there.
    NoRoute,
}

struct Walk {
    outcome: Outcome,
    routed: bool,
    climbs: u32,
    end: Vec2,
}

/// `brain::climb_spot`: the nearest standing spot within 6 tiles on higher ground than `from`, and
/// nearer `prey` by a meter.
fn climb_spot(map: &Map, from: Vec2, prey: Vec2) -> Option<Vec2> {
    let here = Map::tile_of(from);
    let rise = map.height_at(from) + 0.5;
    let nearer = from.distance(prey) - 1.0;
    (-6..=6)
        .flat_map(|dy| (-6..=6).map(move |dx| here + IVec2::new(dx, dy)))
        .filter(|t| map.walkable(*t))
        .map(|t| map.stand(t))
        .filter(|p| map.height_at(*p) > rise && p.distance(prey) < nearer)
        .min_by(|a, b| a.distance_squared(from).total_cmp(&b.distance_squared(from)))
}

fn walk(map: &Map, start: Vec2, prey: Vec2, verbose: bool) -> Walk {
    let field = map.flow_field([Map::center(Map::tile_of(prey))]);
    let routed = map.flow_distance(&field, start).is_some();
    let ticks = (SECONDS * TICK_HZ as f32) as u32;
    let step = SPEED * TICK_DT;
    let mut pos = start;
    let mut unrouted_since: Option<u32> = None;
    let mut climbing: Option<(Vec2, u32)> = None;
    let mut climbs = 0;
    let mut trail = Vec::new();
    for t in 0..ticks {
        if pos.distance(prey) <= REACH && map.shot_clear((pos, map.height_at(pos)), (prey, map.height_at(prey))) {
            return Walk { outcome: if routed { Outcome::Reached } else { Outcome::NoRoute }, routed, climbs, end: pos };
        }
        // `brain::think`'s climb: a step at a time, toward the spot, once there's no route for a while.
        if t % 32 == 0 {
            trail.push(pos);
        }
        if let Some((spot, until)) = climbing {
            let next = pos + (spot - pos).normalize_or_zero() * (CLIMB_SPEED * TICK_DT).min(pos.distance(spot));
            if pos.distance(spot) < 0.25 || t >= until || !map.line_open(pos, next) {
                climbing = None;
            } else {
                pos = next;
                continue;
            }
        }
        if map.routed(&field, pos) {
            unrouted_since = None;
        } else {
            let since = *unrouted_since.get_or_insert(t);
            if t >= since + (CLIMB_AFTER * TICK_HZ as f32) as u32 {
                if let Some(spot) = climb_spot(map, pos, prey) {
                    climbing = Some((spot, t + (CLIMB_GIVE_UP * TICK_HZ as f32) as u32));
                    unrouted_since = None;
                    climbs += 1;
                }
            }
        }
        let (move_to, walking) = map.steer(Some(&field), pos, prey);
        if verbose && t % 48 == 0 {
            println!("  t={t:4} pos=({:.2},{:.2}) d={:?} next={:?} move_to={move_to:?} walk={walking:?}", pos.x, pos.y, field.dist.get(0).and(map.flow_distance(&field, pos)), map.next_step(&field, pos));
        }
        if let Some(goal) = move_to {
            if let Some(waypoint) = map.next_waypoint(pos, goal) {
                let to = waypoint - pos;
                pos = if to.length() <= step { waypoint } else { pos + to.normalize() * step };
            }
        } else if walking != Vec2::ZERO {
            // `sim::walk_step`: straight, else sliding along one axis.
            let walk = walking * step;
            let feet = map.height_at(pos);
            if let Some(next) = [walk, walk.with_y(0.0), walk.with_x(0.0)].into_iter().map(|s| pos + s).find(|&n| map.line_walkable_at(pos, n, feet)) {
                pos = next;
            }
        }
    }
    let recent = &trail[trail.len().saturating_sub(10)..];
    let spread = recent.iter().map(|p| p.distance(*recent.last().unwrap_or(&pos))).fold(0.0f32, f32::max);
    let cells: std::collections::HashSet<(i32, i32)> = trail.iter().map(|p| ((p.x * 4.0).floor() as i32, (p.y * 4.0).floor() as i32)).collect();
    let outcome = match (routed, spread < 0.5, cells.len() < 40) {
        (false, ..) => Outcome::NoRoute,
        (true, true, _) => Outcome::Stalled,
        (true, false, true) => Outcome::Looped,
        (true, false, false) => Outcome::Slow,
    };
    Walk { outcome, routed, climbs, end: pos }
}

#[test]
#[ignore]
fn mob_walk_audit() {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f32 / (1u64 << 53) as f32
    };
    let mut failures = 0;
    for id in MapId::ALL {
        let map = id.map();
        let open: Vec<IVec2> = map.tiles().filter(|(t, _)| map.walkable(*t)).map(|(t, _)| t).collect();
        let mut point = |rnd: &mut dyn FnMut() -> f32| {
            let t = open[(rnd() * open.len() as f32) as usize];
            t.as_vec2() + Vec2::new(0.2 + 0.6 * rnd(), 0.2 + 0.6 * rnd())
        };
        let (mut reached, mut stalled, mut looped, mut slow, mut routed_climbs) = (0, 0, 0, 0, 0);
        let (mut no_route, mut no_route_reached) = (0, 0);
        let mut examples = Vec::new();
        for _ in 0..WALKS {
            let start = point(&mut rnd);
            let prey = point(&mut rnd);
            let w = walk(map, start, prey, false);
            if matches!(w.outcome, Outcome::Stalled | Outcome::Looped) && std::env::var("AUDIT_TRACE").is_ok_and(|m| m == format!("{id:?}")) && examples.is_empty() {
                println!("TRACE {id:?} start={start:?} prey={prey:?}");
                walk(map, start, prey, true);
            }
            match w.outcome {
                Outcome::Reached => reached += 1,
                Outcome::Stalled => stalled += 1,
                Outcome::Looped => looped += 1,
                Outcome::Slow => slow += 1,
                Outcome::NoRoute => {
                    no_route += 1;
                    if w.end.distance(prey) <= REACH {
                        no_route_reached += 1;
                    }
                }
            }
            if w.routed {
                routed_climbs += w.climbs;
                if !matches!(w.outcome, Outcome::Reached) {
                    failures += 1;
                    if examples.len() < 3 {
                        examples.push(format!("    {:?} start={start:?} prey={prey:?} end={:?}", w.outcome, w.end));
                    }
                }
            }
        }
        let routed = WALKS - no_route;
        println!(
            "{id:?}: {reached}/{routed} on a route reached; stalled {stalled}, looped {looped}, slow {slow}; climbs on routed walks {routed_climbs}; no route {no_route} ({no_route_reached} reached by climbing)"
        );
        for e in examples {
            println!("{e}");
        }
    }
    assert_eq!(failures, 0, "monsters with a walkable route that didn't reach their prey");
}
