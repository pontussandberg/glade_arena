//! The mob walk audit: `cargo test -p arena-shared mob_walk_audit -- --ignored --nocapture`.
//!
//! The rule the monsters are held to: a monster walks the natural route to its prey whenever one
//! exists on foot (the flow field: the same steps a walker takes, no jumping). When none does, it
//! walks to the closest spot it can reach on foot and climbs from there toward the prey
//! (`Pursuit`). Each walk here runs the same `Pursuit::act` the server runs, and applies its action
//! the way the sim does: a walk slides along what's in the way (`sim::walk_step`), a climb steps
//! straight at the prey. Walks are seeded, so a run is repeatable.

use super::*;
use crate::config::{TICK_DT, TICK_HZ};

const WALKS: usize = 600;
const SECONDS: f32 = 120.0;
const REACH: f32 = 1.2;
const SPEED: f32 = 3.2;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Outcome {
    Reached,
    /// On a route, but stopped moving for the last ten seconds.
    Stalled,
    /// On a route, moving, but over and over the same few places.
    Looped,
    /// On a route, still making its way when the time ran out.
    Slow,
    /// No route on foot: reached only if the pursuit (walk to the closest spot, then climb) got it there.
    NoRoute,
}

struct Walk {
    outcome: Outcome,
    routed: bool,
    /// Ticks spent climbing.
    climb_ticks: u32,
    end: Vec2,
}

fn walk(map: &Map, start: Vec2, prey: Vec2, verbose: bool) -> Walk {
    let field = map.flow_field([Map::center(Map::tile_of(prey))]);
    let routed = map.flow_distance(&field, start).is_some();
    let ticks = (SECONDS * TICK_HZ as f32) as u32;
    let step = SPEED * TICK_DT;
    let mut pos = start;
    let mut pursuit = Pursuit::default();
    let mut climb_ticks = 0;
    let mut trail = Vec::new();
    for t in 0..ticks {
        if pos.distance(prey) <= REACH && map.shot_clear((pos, map.height_at(pos)), (prey, map.height_at(prey))) {
            return Walk { outcome: if routed { Outcome::Reached } else { Outcome::NoRoute }, routed, climb_ticks, end: pos };
        }
        if t % 32 == 0 {
            trail.push(pos);
        }
        let act = pursuit.act(map, Some(&field), pos, prey, t);
        if verbose && t % 48 == 0 {
            println!("  t={t:4} pos=({:.2},{:.2}) d={:?} act={act:?}", pos.x, pos.y, map.flow_distance(&field, pos));
        }
        match act {
            Act::Walk(walking) => pos = walk_step(map, pos, walking, step),
            Act::Climb(next) => {
                pos = next;
                climb_ticks += 1;
            }
            Act::Idle => {}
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
    Walk { outcome, routed, climb_ticks, end: pos }
}

/// `sim::walk_step`: straight along `dir`, else sliding along one axis.
fn walk_step(map: &Map, pos: Vec2, dir: Vec2, step: f32) -> Vec2 {
    if dir == Vec2::ZERO {
        return pos;
    }
    let walk = dir * step;
    let feet = map.height_at(pos);
    [walk, walk.with_y(0.0), walk.with_x(0.0)].into_iter().map(|s| pos + s).find(|&n| map.line_walkable_at(pos, n, feet)).unwrap_or(pos)
}

#[test]
#[ignore]
fn mob_walk_audit() {
    let walks: usize = std::env::var("MOB_WALKS").ok().and_then(|v| v.parse().ok()).unwrap_or(WALKS);
    let mut seed: u64 = std::env::var("MOB_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(0x2545_F491_4F6C_DD1D);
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
        let point = |rnd: &mut dyn FnMut() -> f32| {
            let t = open[(rnd() * open.len() as f32) as usize];
            t.as_vec2() + Vec2::new(0.2 + 0.6 * rnd(), 0.2 + 0.6 * rnd())
        };
        let (mut reached, mut stalled, mut looped, mut slow, mut routed_climbs) = (0, 0, 0, 0, 0);
        let (mut no_route, mut no_route_reached) = (0, 0);
        let mut examples = Vec::new();
        for _ in 0..walks {
            let start = point(&mut rnd);
            let prey = point(&mut rnd);
            let w = walk(map, start, prey, false);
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
                routed_climbs += w.climb_ticks;
                if !matches!(w.outcome, Outcome::Reached) {
                    failures += 1;
                    if examples.is_empty() && std::env::var("AUDIT_TRACE").is_ok_and(|m| m == format!("{id:?}")) {
                        walk(map, start, prey, true);
                    }
                    if examples.len() < 3 {
                        examples.push(format!("    {:?} start={start:?} prey={prey:?} end={:?}", w.outcome, w.end));
                    }
                }
            }
        }
        let routed = walks - no_route;
        println!(
            "{id:?}: {reached}/{routed} on a route reached; stalled {stalled}, looped {looped}, slow {slow}; climb ticks on routed walks {routed_climbs}; no route {no_route} ({no_route_reached} reached by climbing)"
        );
        for e in examples {
            println!("{e}");
        }
    }
    assert_eq!(failures, 0, "monsters with a walkable route that didn't reach their prey");
}

/// Prey up on high ground (a roof, a terrace), monsters on the ground round it: each walk run as
/// above. Run: `cargo test -p arena-shared mob_roof_audit -- --ignored --nocapture`.
#[test]
#[ignore]
fn mob_roof_audit() {
    let map = MapId::Hold.map();
    let high: Vec<IVec2> = map.tiles().filter(|(t, _)| map.walkable(*t) && map.height_at(Map::center(*t)) > 1.0).map(|(t, _)| t).collect();
    let ground: Vec<IVec2> = map.tiles().filter(|(t, _)| map.walkable(*t) && map.height_at(Map::center(*t)) < 0.1).map(|(t, _)| t).collect();
    println!("walkable high tiles (height > 1): {}, ground tiles: {}", high.len(), ground.len());
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f32 / (1u64 << 53) as f32
    };
    let (mut ok, mut bad, mut routed_n) = (0, 0, 0);
    for _ in 0..200 {
        let prey = Map::center(high[(rnd() * high.len() as f32) as usize]);
        let start = Map::center(ground[(rnd() * ground.len() as f32) as usize]);
        let field = map.flow_field([prey]);
        if map.routed(&field, start) {
            routed_n += 1;
        }
        let w = walk(&map, start, prey, false);
        if w.end.distance(prey) <= REACH {
            ok += 1;
        } else {
            bad += 1;
            if bad == 1 && std::env::var("AUDIT_TRACE").is_ok() {
                walk(&map, start, prey, true);
            }
            if bad <= 3 {
                println!("  fail: start={start:?} prey={prey:?} outcome={:?} routed={} climb_ticks={} end={:?}", w.outcome, w.routed, w.climb_ticks, w.end);
            }
        }
    }
    println!("roof prey, ground monsters: {ok} reached, {bad} not; {routed_n} of 200 had a ground route");
}

/// Prey on a spot with no walking route to the ground at all (a roof with no stair): monsters
/// walk to the closest spot they can reach and climb. Run:
/// `cargo test -p arena-shared mob_pocket_audit -- --ignored --nocapture`.
#[test]
#[ignore]
fn mob_pocket_audit() {
    for id in MapId::ALL {
        pocket_audit_on(id);
    }
}

fn pocket_audit_on(id: MapId) {
    let map = id.map();
    println!("{id:?}:");
    if map.tiles().all(|(t, _)| map.height_at(Map::center(t)) < 0.5) {
        println!("  no raised ground");
        return;
    }
    let high: Vec<IVec2> = map.tiles().filter(|(t, _)| map.walkable(*t) && map.height_at(Map::center(*t)) > 0.5).map(|(t, _)| t).collect();
    let ground: Vec<IVec2> = map.tiles().filter(|(t, _)| map.walkable(*t) && map.height_at(Map::center(*t)) < 0.1).map(|(t, _)| t).collect();
    let mut seed = 0x51ED_2701_F00D_BEEFu64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f32 / (1u64 << 53) as f32
    };
    // Spots the ground can't walk to: the route from a ground tile never reaches them.
    let mut pockets = Vec::new();
    for _ in 0..400 {
        let t = high[(rnd() * high.len() as f32) as usize];
        let f = map.flow_field([Map::center(t)]);
        let reach = f.dist.iter().filter(|d| **d != u32::MAX).count();
        let g = ground[(rnd() * ground.len() as f32) as usize];
        if map.flow_distance(&f, Map::center(g)).is_none() {
            pockets.push((t, reach));
        }
    }
    println!("high spots tried: 400, with no walk from the ground: {}", pockets.len());
    let (mut ok, mut bad) = (0, 0);
    for (t, _) in pockets.iter().take(60) {
        let prey = Map::center(*t);
        let start = Map::center(ground[(rnd() * ground.len() as f32) as usize]);
        let w = walk(&map, start, prey, false);
        if w.end.distance(prey) <= REACH {
            ok += 1;
        } else {
            bad += 1;
            if bad <= 3 {
                println!("  not reached: start={start:?} prey={prey:?} outcome={:?} climb_ticks={} end={:?}", w.outcome, w.climb_ticks, w.end);
            }
        }
    }
    println!("walled-off prey: {ok} reached (climbing), {bad} not");
}
