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
    /// How high its feet were at the end.
    feet: f32,
}

fn walk(map: &Map, start: Vec2, prey: Vec2, verbose: bool) -> Walk {
    walk_up(map, start, (prey, map.height_at(prey)), verbose)
}

/// A walk after a prey with its feet `prey_feet` high: up on something, or on the ground.
fn walk_up(map: &Map, start: Vec2, (prey, prey_feet): (Vec2, f32), verbose: bool) -> Walk {
    let field = map.flow_field([Map::center(Map::tile_of(prey))]);
    let routed = map.flow_distance(&field, start).is_some();
    let ticks = (SECONDS * TICK_HZ as f32) as u32;
    let step = SPEED * TICK_DT;
    let mut pos = start;
    let mut feet = map.height_at(start);
    let mut pursuit = Pursuit::default();
    let mut climb_ticks = 0;
    let mut trail = Vec::new();
    for t in 0..ticks {
        // By a prey up on something only once it's up there with it.
        let level = prey_feet <= map.height_at(prey) + STEP_UP || feet >= prey_feet - STEP_UP;
        if pos.distance(prey) <= REACH && level && map.shot_clear((pos, feet), (prey, prey_feet)) {
            return Walk { outcome: if routed { Outcome::Reached } else { Outcome::NoRoute }, routed, climb_ticks, end: pos, feet };
        }
        if t % 32 == 0 {
            trail.push(pos);
        }
        let act = pursuit.act(map, Some(&field), (pos, feet), (prey, prey_feet), t);
        if verbose && t % 48 == 0 {
            println!("  t={t:4} pos=({:.2},{:.2}) d={:?} act={act:?}", pos.x, pos.y, map.flow_distance(&field, pos));
        }
        match act {
            Act::Walk(walking) => pos = walk_step(map, pos, feet, walking, step),
            Act::Climb(next, up) => {
                (pos, feet) = (next, up);
                climb_ticks += 1;
                continue;
            }
            Act::Idle => {}
        }
        // On what's under it, or fallen to it.
        feet = map.floor_at(pos, feet);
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
    Walk { outcome, routed, climb_ticks, end: pos, feet }
}

/// The tiles with something on them a body can be up on (a roof, a wall's top, a stack of
/// crates), and how high that is.
fn perches(map: &Map) -> Vec<(IVec2, f32)> {
    map.tiles()
        .map(|(t, _)| (t, map.surface_at(Map::center(t), f32::INFINITY)))
        .filter(|&(t, top)| top.is_finite() && !map.on_foot(Map::center(t), top))
        .collect()
}

/// Prey up on something with no way up on foot, monsters on the ground: each walks to where it
/// climbs from and climbs, and ends up there with its prey. `(walks, the ones that didn't)`.
fn perch_walks(map: &Map, walks: usize, mut rnd: impl FnMut() -> f32) -> (usize, Vec<String>) {
    let perches = perches(map);
    let ground: Vec<IVec2> = map.tiles().filter(|(t, _)| map.walkable(*t)).map(|(t, _)| t).collect();
    if perches.is_empty() {
        return (0, Vec::new());
    }
    let mut failed = Vec::new();
    for _ in 0..walks {
        let (perch, top) = perches[(rnd() * perches.len() as f32) as usize];
        let prey = Map::center(perch);
        let start = map.stand(ground[(rnd() * ground.len() as f32) as usize]);
        let w = walk_up(map, start, (prey, top), false);
        if w.end.distance(prey) > REACH || w.feet < top - STEP_UP {
            failed.push(format!("start={start} prey={prey} {top} m up: ended at {} {} m up after {} ticks of climbing", w.end, w.feet, w.climb_ticks));
        }
    }
    (walks, failed)
}

fn seeded(mut seed: u64) -> impl FnMut() -> f32 {
    move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f32 / (1u64 << 53) as f32
    }
}

/// Run: `cargo test -p arena-shared mob_perch_audit -- --ignored --nocapture`.
#[test]
#[ignore]
fn mob_perch_audit() {
    for id in MapId::ALL {
        let map = id.map();
        let (walks, failed) = perch_walks(map, 150, seeded(0xC0FF_EE11_D00D_F00D));
        println!("{id:?}: {} perches; {} of {walks} climbs ended up with the prey", perches(map).len(), walks - failed.len());
        for line in failed.iter().take(4) {
            println!("    {line}");
        }
    }
}

/// A prey up on a roof or a wall is climbed to: the monster ends standing up there by it.
#[test]
fn a_monster_climbs_to_prey_up_on_something() {
    for id in MapId::ALL {
        let (walks, failed) = perch_walks(id.map(), 6, seeded(0xC0FF_EE11_D00D_F00D));
        assert!(failed.is_empty(), "{id:?}: {} of {walks} climbs didn't get there: {failed:?}", failed.len());
    }
}

/// The spot a monster climbs from (`Map::closest_on_foot`) is the nearest one it can walk to,
/// with nothing over it, whose straight line to its prey comes over no ground nothing stands on
/// (a chasm, deep water, the forest); the nearest of all only where there's no such spot. And
/// somewhere that is another spot than the nearest: it walks round.
#[test]
fn a_climb_starts_where_its_line_keeps_off_chasms() {
    let mut round = 0;
    for id in MapId::ALL {
        let map = id.map();
        let from = map.spawn_points[0];
        // Everywhere it can walk to from there, with nothing over it.
        let start = map.walk_start(from).unwrap();
        let mut seen = std::collections::HashSet::from([start]);
        let mut queue = std::collections::VecDeque::from([start]);
        while let Some(at) = queue.pop_front() {
            for (next, _) in map.steps(at, true) {
                if seen.insert(next) {
                    queue.push_back(next);
                }
            }
        }
        let open: Vec<IVec2> = seen.into_iter().filter(|t| map.on_foot(map.stand(*t), map.surface_at(map.stand(*t), f32::INFINITY))).collect();
        let perches = perches(map);
        let some = perches.len() / 100 + 1;
        for (i, (perch, top)) in perches.iter().enumerate() {
            let prey = Map::center(*perch);
            let away = |t: IVec2| Map::center(t).distance_squared(prey);
            // Every perch whose nearest spot's line is over such ground, and some of the rest.
            let first = open.iter().copied().min_by(|a, b| away(*a).total_cmp(&away(*b))).unwrap();
            if i % some != 0 && !map.crosses_unstandable(map.stand(first), prey) {
                continue;
            }
            let mut nearest = open.clone();
            nearest.sort_by(|a, b| away(*a).total_cmp(&away(*b)));
            let spot = map.closest_on_foot(from, prey).unwrap();
            let clear = nearest.iter().copied().find(|t| !map.crosses_unstandable(map.stand(*t), prey));
            let at = Map::tile_of(spot);
            assert_eq!(spot, map.stand(at), "{id:?}: the spot for {prey} is no tile's stand");
            assert_eq!(away(at), away(clear.unwrap_or(nearest[0])), "{id:?}: not the nearest spot for {prey} that it should be: {spot}");
            if clear.is_some() {
                assert!(!map.crosses_unstandable(spot, prey), "{id:?}: the climb from {spot} to {prey} comes over ground nothing stands on");
                // Round to another spot than the nearest: the climb from there gets to the prey.
                if away(at) > away(nearest[0]) {
                    round += 1;
                    let w = walk_up(map, spot, (prey, *top), false);
                    assert!(w.end.distance(prey) <= REACH && w.feet >= top - STEP_UP, "{id:?}: the climb from {spot} to {prey} ended at {} {} m up", w.end, w.feet);
                }
            }
        }
    }
    assert!(round > 0, "nowhere is the nearest spot's line over a chasm: nothing walked round");
}

/// A prey in the air over a chasm, leaping it, has no spot whose line keeps off it, and isn't
/// climbed out after: a monster on the lip beside it, with no route to it, keeps off the chasm
/// till it lands.
#[test]
fn a_monster_keeps_off_a_chasm_its_prey_leaps() {
    let map = MapId::Gorge.map();
    let mut leaps = 0;
    for (t, _) in map.tiles().filter(|&(_, tile)| tile == Tile::Chasm) {
        let Some(lip) = STEPS.iter().map(|d| t + *d).find(|n| map.routable(*n)) else { continue };
        let prey = Map::center(t);
        let prey_feet = (map.relief)(prey) + 1.0;
        let (mut pos, mut feet) = (map.stand(lip), map.height_at(map.stand(lip)));
        let mut pursuit = Pursuit::default();
        for now in 0..TICK_HZ as u32 {
            // As `walk_up` applies it: a climb's step as it is, anything else down on what's under it.
            match pursuit.act(map, None, (pos, feet), (prey, prey_feet), now) {
                Act::Climb(next, up) => (pos, feet) = (next, up),
                act => {
                    if let Act::Walk(walking) = act {
                        pos = walk_step(map, pos, feet, walking, SPEED * TICK_DT);
                    }
                    feet = map.floor_at(pos, feet);
                }
            }
            assert!(!map.unstandable(Map::tile_of(pos)), "from {lip} after {prey} over the chasm, it went out over it to {pos}");
        }
        leaps += 1;
    }
    assert!(leaps > 0, "no chasm with ground beside it");
}

/// Where the water is waded, a monster's route runs through it: to a prey standing in it, and
/// across it to one on the far bank.
#[test]
fn a_monster_wades_to_prey_in_the_water() {
    let mut waded = 0;
    for id in MapId::ALL {
        let map = id.map();
        let water: Vec<IVec2> = map.tiles().filter(|&(t, tile)| tile == Tile::Water && map.routable(t)).map(|(t, _)| t).collect();
        assert_eq!(water.is_empty(), !map.wades, "{id:?}: water routed over only where it's waded");
        let ground: Vec<IVec2> = map.tiles().filter(|(t, _)| map.walkable(*t)).map(|(t, _)| t).collect();
        let mut rnd = seeded(0x0DDB_A11A_57EE_D5ED);
        for _ in 0..if map.wades { 6 } else { 0 } {
            let prey = map.stand(water[(rnd() * water.len() as f32) as usize]);
            let start = map.stand(ground[(rnd() * ground.len() as f32) as usize]);
            let w = walk(map, start, prey, false);
            assert!(w.routed && w.outcome == Outcome::Reached, "{id:?}: from {start} to {prey} in the water: {:?}, ended at {}", w.outcome, w.end);
            assert_eq!(w.climb_ticks, 0, "{id:?}: climbed on the way to prey in the water");
            waded += 1;
        }
    }
    assert!(waded > 0, "no map's water is waded");
}

/// `sim::walk_step`: straight along `dir`, else sliding along one axis.
fn walk_step(map: &Map, pos: Vec2, feet: f32, dir: Vec2, step: f32) -> Vec2 {
    if dir == Vec2::ZERO {
        return pos;
    }
    let walk = dir * step;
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
        // Somewhere on open ground a body fits: not in a wall's line, or a post.
        let point = |rnd: &mut dyn FnMut() -> f32| loop {
            let t = open[(rnd() * open.len() as f32) as usize];
            let p = t.as_vec2() + Vec2::new(0.2 + 0.6 * rnd(), 0.2 + 0.6 * rnd());
            if map.fits_on(t, p) {
                return p;
            }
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
