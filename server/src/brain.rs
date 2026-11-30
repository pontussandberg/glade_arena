//! How the waves' monsters fight (`MobDef`): each tick, each one picks the nearest prey (a player,
//! or a decoy), gets about the way its `brain` says (straight at it, or keeping its distance), and
//! attacks once it's in reach, as a player's commands would (`PlayerInput`). Around walls it
//! follows its room's flow field (`Fields`): one search for every monster in the room, instead
//! of one each. Its `tricks` go off when they're due: what they do to others is noted as `Deed`s
//! and done right after (`do_deeds`), once the monsters have all had their think.

use std::collections::HashMap;
use std::f32::consts::TAU;

use super::*;

use arena_shared::abilities::AbilitySlot;
use arena_shared::classes::{Brain, Chill, Shell, Trick};
use arena_shared::map::{Act, FlowField, Map, Pursuit};
use arena_shared::rooms::{RoomKey, ZOMBIES};

use crate::fx::spawn_fx;
use crate::items::{By, Delayed, Pending, arm, blast};
use crate::rooms::{InRoom, Lobby};

// Elites' twists (`Affix`), and a Volatile wave's.

/// How long a frostbound elite's hits freeze.
pub(crate) const FROSTBOUND_ROOT_TICKS: u32 = 16;

/// A blast where a monster died: `fuse` ticks later, `damage` (at wave 1's might) within `radius`.
pub(crate) struct Boom {
    pub(crate) fuse: u32,
    pub(crate) radius: f32,
    pub(crate) damage: i32,
}

/// A volatile elite's, and any monster's on a Volatile wave.
pub(crate) const VOLATILE_BLAST: Boom = Boom { fuse: 26, radius: 2.6, damage: 24 };
pub(crate) const VOLATILE_WAVE_BLAST: Boom = Boom { fuse: 20, radius: 2.0, damage: 14 };

/// What a splitting elite splits into as it dies, and how many.
pub(crate) const SPLITS_INTO: &str = "gnawer";
pub(crate) const SPLITS_INTO_COUNT: u32 = 3;

/// Server-only: a monster of the waves, or a zombie of a match or of practice (worth no bounty).
#[derive(Component)]
pub(crate) struct Mob {
    /// Gold for everyone in the run when it dies.
    pub(crate) bounty: u32,
    /// It has burst already (`Trick::Burst`): not again as it dies.
    pub(crate) burst: bool,
    /// When each of its tricks may go again.
    pub(crate) ready_at: Vec<u32>,
    /// When it may use a trick again after its last (`TRICK_PAUSE_TICKS`), whichever that was.
    tricks_from: u32,
    /// Which way round its prey it closes in from, so a pack surrounds rather than stacks.
    pub(crate) flank: f32,
    pub(crate) enraged: bool,
    /// Who called it up, if it was summoned.
    pub(crate) raised_by: Option<Entity>,
    /// A kiter backs off until the first tick, and may again from the second: in short bursts,
    /// standing its ground in between, so it can be caught.
    retreat: (u32, u32),
    /// How it gets at its prey: the route, or, with none on foot, the closest spot it can reach on
    /// foot and a climb from there (`Pursuit`).
    pursuit: Pursuit,
    /// Since when it has had no way to its prey (`no_way`, `STUCK_TICKS`).
    no_way_since: u32,
    /// Which way its walks have taken it of late, on the whole (`HEADING_EASE`): short when they
    /// keep turning back on themselves.
    heading: Vec2,
}

/// How long a monster may have no way to its prey (`no_way`), without fighting it, before it's
/// taken for stuck: moved to the lair nearest its prey to come in again (on a map with no
/// lairs, the start nearest it), and written up (`report_stuck`). A wave only ends when every
/// monster is dead, and one stuck where the party can't get at it would hold it open for good.
/// How far a lair must be from where it stands to be moved to, so one stuck at its lair isn't
/// put back there.
const STUCK_TICKS: u32 = 20 * TICK_HZ as u32;
const STUCK_LAIR_AWAY: f32 = 2.0;

/// How much of a monster's heading (`Mob::heading`) each tick's walk makes up, and how much of
/// one it must keep for a walk to be a way (`no_way`).
const HEADING_EASE: f32 = 0.05;
const HEADING_KEPT: f32 = 0.5;

/// Whether a monster after its prey has no way to it this tick, going by what its pursuit told
/// it to do (`Pursuit::act`): nothing (no route on foot, nowhere to climb from, a climb given
/// up), or a walk into something, its step one the map lets it take no part of (`steps`: the
/// step, as the sim walks it), or a walk back the way it came, over and over: pacing on the
/// spot, its `heading` gone short, every step clear but none getting it anywhere. A step or a
/// climb the map allows is a way, however little the crowd round it lets it get on: waiting
/// behind the others, pressing on toward its prey, it keeps its heading, and it's never stuck.
/// Once it has fallen off a climb it gave up (`fell`: `Pursuit::fell`), nothing it does is,
/// till it has a route on foot or stands by its prey: walking back to climb again, and the
/// climb, would otherwise start the clock again each time round.
fn no_way(act: Act, fell: bool, heading: Vec2, steps: impl FnOnce(Vec2) -> bool) -> bool {
    fell || match act {
        Act::Idle => true,
        Act::Walk(dir) => heading.length() < HEADING_KEPT || !steps(dir),
        Act::Climb(..) => false,
    }
}

/// Where stuck monsters are written up, a line each, to be looked into: this is a failsafe for
/// something gone wrong in how they find their way, and each one is a case of it. Past the most
/// it's let grow to, the rest are only in the log, so a map that gets them stuck over and over
/// can't fill the disk.
const STUCK_REPORTS: &str = "reports/stuck-monsters.csv";
const STUCK_REPORTS_MAX_BYTES: u64 = 1 << 20;

/// A monster was found stuck: in the log, and a line in the reports file (written off the
/// simulation's thread, by one writer, in turn).
fn report_stuck(map: arena_shared::map::MapId, class: ClassId, at: Vec2, prey: Vec2) {
    static WRITER: std::sync::OnceLock<std::sync::mpsc::Sender<String>> = std::sync::OnceLock::new();
    let name = &class.def().name;
    warn!(?map, class = name, at = %at, prey = %prey, "a monster stood stuck: moved away to come in again");
    let line = format!("{},{map:?},{name},{:.2},{:.2},{:.2},{:.2}\n", crate::highscores::today(), at.x, at.y, prey.x, prey.y);
    let writer = WRITER.get_or_init(|| {
        let (writer, lines) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut full = false;
            for line in lines {
                match write_report(&line) {
                    Ok(true) => {}
                    Ok(false) if full => {}
                    Ok(false) => {
                        full = true;
                        warn!(path = STUCK_REPORTS, "the stuck monsters' reports are full: the rest are only in the log");
                    }
                    Err(why) => warn!(%why, "the stuck monster couldn't be written up"),
                }
            }
        });
        writer
    });
    let _ = writer.send(line);
}

/// `line` added to the stuck monsters' reports (headed, if it's the first): whether there was room.
fn write_report(line: &str) -> std::io::Result<bool> {
    use std::io::Write as _;
    let path = std::path::Path::new(STUCK_REPORTS);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let size = std::fs::metadata(path).ok().map(|meta| meta.len());
    if size.is_some_and(|size| size >= STUCK_REPORTS_MAX_BYTES) {
        return Ok(false);
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    if size.is_none() {
        file.write_all(b"date,map,monster,x,y,prey_x,prey_y\n")?;
    }
    file.write_all(line.as_bytes())?;
    Ok(true)
}

impl Mob {
    pub(crate) fn new(class: ClassId, now: u32, bounty: u32, raised_by: Option<Entity>) -> Mob {
        let def = class.def().mob.as_ref();
        let tricks = def.map_or(&[][..], |m| &m.tricks[..]);
        // Each trick's first go comes a while in, not all at once.
        let ready_at = tricks.iter().map(|trick| now + trick_every(trick).map_or(0, |every| fastrand::u32(every / 3..=every))).collect();
        Mob { bounty, burst: false, ready_at, tricks_from: 0, flank: fastrand::f32() * TAU, enraged: false, raised_by, retreat: (0, 0), pursuit: Pursuit::default(), no_way_since: now, heading: Vec2::ZERO }
    }

    /// Whether its trick `i` may go off at `now`: its own time has come (`ready_at`), and unless
    /// it's one that comes over the monster (`comes_over`), the pause after its last trick is over.
    fn may_trick(&self, i: usize, comes_over: bool, now: u32) -> bool {
        now >= self.ready_at.get(i).copied().unwrap_or(0) && (comes_over || now >= self.tricks_from)
    }

    /// Its trick `i` went off at `now`: not again for `every` (if it's one that goes off now and
    /// then), and none of its others for a short while (`TRICK_PAUSE_TICKS`).
    fn tricked(&mut self, i: usize, every: Option<u32>, now: u32) {
        self.wait(i, every, now);
        self.tricks_from = now + TRICK_PAUSE_TICKS;
    }

    /// Its trick `i`'s time came at `now`, whether or not there was anything for it to do: not
    /// again for `every`.
    fn wait(&mut self, i: usize, every: Option<u32>, now: u32) {
        if let (Some(every), Some(at)) = (every, self.ready_at.get_mut(i)) {
            *at = now + every;
        }
    }
}

/// How long a monster waits after any trick of its before it uses another, each still keeping
/// to its own time (`Mob::ready_at`): two that come due together go off one after the other,
/// never on one tick. Its plain attack is no trick, and neither waits nor is waited for.
const TRICK_PAUSE_TICKS: u32 = TICK_HZ as u32;

/// Whether a trick is something that comes over the monster rather than something it uses: it
/// doesn't wait for the pause between tricks (`TRICK_PAUSE_TICKS`), nor start one.
fn comes_over(trick: &Trick) -> bool {
    matches!(trick, Trick::Enrage { .. })
}

/// How often a trick that goes off now and then does.
fn trick_every(trick: &Trick) -> Option<u32> {
    match trick {
        Trick::Summon { every_ticks, .. }
        | Trick::Mend { every_ticks, .. }
        | Trick::Ring { every_ticks, .. }
        | Trick::Fan { every_ticks, .. }
        | Trick::Mortar { every_ticks, .. }
        | Trick::Blink { every_ticks, .. } => Some(*every_ticks),
        _ => None,
    }
}

/// Server-only: each room's flow field toward its prey: when it was made, and the tiles the prey
/// stood on then (made again only once they've moved).
#[derive(Resource, Default)]
pub(crate) struct Fields(HashMap<RoomKey, (u32, Vec<IVec2>, FlowField)>);

/// How far a mortar throws.
const MORTAR_REACH: f32 = 14.0;
/// How near its prey must be, and in sight, for a summoner to call its own up.
const SUMMON_REACH: f32 = 14.0;

/// Where a volley of `count` shells comes down: the first right on `target`, the rest round it
/// `scatter` out (from `angle`), evenly as far as open ground allows, each on a spot of its own: one
/// with nowhere to land isn't thrown, never two on one spot.
fn shell_spots(map: &Map, target: Vec2, count: u32, scatter: f32, angle: f32) -> Vec<Vec2> {
    let rest = count.saturating_sub(1);
    let tries = rest.max(1) * 2;
    let round: Vec<Vec2> = (0..tries).map(|n| target + Vec2::from_angle(angle + TAU * n as f32 / tries as f32) * scatter).filter(|spot| map.walkable_at(*spot)).collect();
    let step = (round.len() as f32 / rest.max(1) as f32).max(1.0);
    std::iter::once(target).chain((0..rest).filter_map(|n| round.get((n as f32 * step) as usize).copied())).collect()
}

/// What a blinking monster leaves behind (`Trick::Blink::leaves`): how far its burst reaches,
/// and how soon it goes off.
const BLINK_LEAVES_RADIUS: f32 = 2.4;
const BLINK_LEAVES_FUSE: u32 = 20;

/// How long a kiter backs off at a time, and how often it may.
const RETREAT_TICKS: u32 = 48;
const RETREAT_EVERY_TICKS: u32 = 160;

/// How often a room's flow field is made again.
const FIELD_EVERY_TICKS: u32 = 12;

/// What a monster's trick does to others: done by `do_deeds`.
pub(crate) enum Deed {
    Burst { by: By, entity: Entity, at: Vec2, radius: f32, damage: i32, color: FxColor },
    Mend { room: InRoom, at: Vec2, radius: f32, amount: i32 },
    Summon { room: InRoom, class: ClassId, count: u32, at: Vec2, might: f32, raiser: Entity },
    Shots { side: Side, shots: Vec<Projectile>, might: f32 },
    Mortar { by: By, from: Vec2, at: Vec2, radius: f32, damage: i32, fuse: u32, shell: Shell },
    /// Gone from `from`, there at `to`, leaving `leaves` damage behind (`Trick::Blink`).
    Blink { by: By, entity: Entity, from: Vec2, to: Vec2, leaves: i32 },
    /// A step of a climb: on to `to` (`Mob::climbing`), a little at a time so it reads as climbing.
    ClimbStep { entity: Entity, to: Vec2, feet: f32 },
}

/// Server-only: deeds to do this tick.
#[derive(Resource, Default)]
pub(crate) struct Deeds(Vec<Deed>);

type Prey<'w, 's> = Query<'w, 's, (&'static Pos, &'static InRoom, &'static Team, &'static Motion), (With<PlayerId>, Without<Zombie>, Without<Untouchable>, Without<Sheltered>, Without<crate::dummies::Dummy>, InPlay)>;

/// How near its prey (center to center) a monster of `def` starts its attack from: a little
/// inside what the attack reaches, so it lands on prey that stands still.
fn strike_reach(def: &arena_shared::classes::ClassDef) -> f32 {
    match def.attack.kind.shot() {
        Some(shot) => shot.edge_reach() * 0.85,
        None => def.attack.hit_span(false).map_or(1.0, |(_, far)| far) * 0.8,
    }
}

/// Each monster's think: whom it goes for, where it walks, whether it attacks, and its tricks.
#[allow(clippy::type_complexity)]
pub(super) fn think(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    lobby: Res<Lobby>,
    mut fields: ResMut<Fields>,
    mut deeds: ResMut<Deeds>,
    mut mobs: Query<
        (Entity, &PlayerId, &ClassId, (&Pos, &Motion), (&InRoom, &Team), &mut PlayerInput, (&Cooldowns, Option<&Chilled>), (&Health, &MaxHealth), &mut Mob, Option<&Might>, &mut Hasted),
        InPlay,
    >,
    prey: Prey,
) {
    let now = timeline.tick().0;
    // The rooms that have monsters in play, and their fields, fresh enough.
    let mut rooms: Vec<InRoom> = mobs.iter().map(|(_, _, _, _, (room, _), ..)| *room).collect();
    rooms.sort_by_key(|r| r.key);
    rooms.dedup();
    fields.0.retain(|key, _| rooms.iter().any(|r| r.key == *key));
    for room in &rooms {
        if fields.0.get(&room.key).is_some_and(|(at, ..)| now < at + FIELD_EVERY_TICKS) {
            continue;
        }
        // Toward the prey a route can run to: one up on something is climbed to (`Pursuit`).
        let map = lobby.map(room);
        let mut tiles: Vec<IVec2> = prey.iter().filter(|(p, r, _, at)| *r == room && map.on_foot(p.0, at.height)).map(|(p, ..)| Map::tile_of(p.0)).collect();
        tiles.sort_by_key(|t| (t.x, t.y));
        tiles.dedup();
        match fields.0.get_mut(&room.key) {
            Some((at, was, _)) if *was == tiles => *at = now,
            _ => {
                let field = lobby.map(room).flow_field(tiles.iter().map(|t| Map::center(*t)));
                fields.0.insert(room.key, (now, tiles, field));
            }
        }
    }
    // Who's summoned whom, for the summoners' caps.
    let mut raised_count: HashMap<Entity, u32> = HashMap::new();
    for (.., mob, _, _) in &mobs {
        if let Some(raiser) = mob.raised_by {
            *raised_count.entry(raiser).or_default() += 1;
        }
    }
    for (entity, id, class, (pos, motion), (room, team), mut input, (cooldowns, chilled), (health, max), mut mob, might, mut hasted) in &mut mobs {
        let def = class.def();
        let Some(mob_def) = def.mob.as_ref() else { continue };
        let map = lobby.map(room);
        let might = crate::combat::might_of(might);
        let side = (*room, *team);
        input.walk = Vec2::ZERO;
        input.fire = false;
        let target = prey
            .iter()
            .filter(|(_, r, t, _)| *r == room && t.0 != ZOMBIES)
            .map(|(p, .., at)| (p.0, at.height))
            .min_by(|a, b| a.0.distance_squared(pos.0).total_cmp(&b.0.distance_squared(pos.0)));
        let Some((target, target_feet)) = target else {
            // Nothing to go for: standing is waiting, not being stuck.
            mob.no_way_since = now;
            input.move_to = None;
            continue;
        };
        let to = target - pos.0;
        let dist = to.length();
        let sees = map.shot_clear((pos.0, motion.height), (target, target_feet));
        // Whether a strike from where it stands would come through its prey, as high or low as
        // that is (a shot flies up to it or down): one up on a roof isn't struck from under it.
        let level = def.attack.kind.shot().is_some() || arena_shared::sim::swing_reaches(motion.height, target_feet, 1.0);
        // Where it can hit from: a little inside its reach, so it lands on prey that stands still.
        let reach = strike_reach(def);
        // Its way to the prey: the route when there is one; else to the closest spot it can reach on
        // foot, and a climb from there (`Pursuit`). Walking is a direction, which the sim slides.
        let field = fields.0.get(&room.key).map(|(.., field)| field);
        let act = mob.pursuit.act(map, field, (pos.0, motion.height), (target, target_feet), now);
        if let Act::Walk(dir) = act {
            mob.heading = mob.heading.lerp(dir, HEADING_EASE);
        }
        // Stuck (`STUCK_TICKS`): to the lair nearest its prey, to come at it afresh from there.
        // Standing in reach of prey it can see, and strike as high or low as it is, is fighting,
        // not being stuck, and so is having a way to it (`no_way`): the clock starts again. Under
        // prey up on a roof, with no way up, it isn't. Nor is waiting for prey in the air over
        // ground nothing stands on (leaping a chasm) to land, which it doesn't climb out after.
        let fights = dist <= reach && sees && level;
        let leaps = map.unstandable(Map::tile_of(target));
        if fights || leaps || !no_way(act, mob.pursuit.fell(), mob.heading, |dir| map.step_clear(pos.0, dir, def.move_speed * TICK_DT)) {
            mob.no_way_since = now;
        } else if now.saturating_sub(mob.no_way_since) >= STUCK_TICKS
            && let Some(lair) = (if map.lairs.is_empty() { &map.spawn_points } else { &map.lairs })
                .iter()
                .copied()
                .filter(|lair| lair.distance(pos.0) > STUCK_LAIR_AWAY)
                .min_by(|a, b| a.distance_squared(target).total_cmp(&b.distance_squared(target)))
        {
            report_stuck(lobby.map_id(room), *class, pos.0, target);
            mob.no_way_since = now;
            mob.pursuit = Pursuit::default();
            input.move_to = None;
            deeds.0.push(Deed::ClimbStep { entity, to: lair, feet: map.height_at(lair) });
            continue;
        }
        let (way, climb) = match act {
            Act::Walk(dir) => (dir, None),
            Act::Climb(to, feet) => (Vec2::ZERO, Some((to, feet))),
            Act::Idle => (Vec2::ZERO, None),
        };
        let walk_to = |input: &mut PlayerInput, _goal: Vec2| {
            input.move_to = None;
            input.walk = way;
        };
        // Close in from its own side of the prey.
        let flanked = target + Vec2::from_angle(mob.flank) * (reach * 0.5).min(1.2);
        match mob_def.brain {
            Brain::Chase if dist <= reach && sees && level => {
                input.move_to = None;
                input.aim = to;
                input.fire = true;
            }
            Brain::Chase => walk_to(&mut input, if dist < 5.0 { flanked } else { target }),
            Brain::Kite { keep } if dist < keep * 0.55 && (now < mob.retreat.0 || now >= mob.retreat.1) => {
                if now >= mob.retreat.0 {
                    mob.retreat = (now + RETREAT_TICKS, now + RETREAT_EVERY_TICKS);
                }
                // Too close: back off, sideways along a wall if it must.
                let away = (-to).normalize_or_zero();
                let ways = [away, away.perp(), -away.perp()];
                let back = ways.into_iter().map(|d| pos.0 + d * 3.0).find(|p| map.walkable_at(*p) && map.line_walkable(pos.0, *p));
                input.move_to = back;
                // Standing in waded water (a walk to a point is routed over dry ground only), the
                // same ways as far as it could walk them from its feet, walked as a direction,
                // which the sim wades. Not up on something there: it stands where it is.
                let tile = Map::tile_of(pos.0);
                let wading = back.is_none() && map.routable(tile) && !map.walkable(tile) && map.on_foot(pos.0, motion.height);
                let wade = if wading {
                    ways.into_iter().find(|d| {
                        let spot = pos.0 + *d * 3.0;
                        map.routable(Map::tile_of(spot)) && map.line_walkable_at(pos.0, spot, motion.height)
                    })
                } else {
                    None
                };
                input.walk = wade.unwrap_or_default();
                if back.is_none() && wade.is_none() && sees {
                    input.aim = to;
                    input.fire = true;
                }
            }
            Brain::Kite { keep } if dist <= reach.max(keep) && sees => {
                input.move_to = None;
                input.aim = to;
                input.fire = dist <= reach;
                if !input.fire {
                    walk_to(&mut input, target);
                }
            }
            Brain::Kite { .. } => walk_to(&mut input, target),
        }
        // Winding up or striking: it stands its ground.
        if input.fire {
            input.walk = Vec2::ZERO;
        }
        // Climbing, it does nothing on foot. One that shoots hangs where it is on the way while
        // it has a shot; one that strikes climbs on till it stands by its prey.
        if let Some((to, feet)) = climb {
            input.move_to = None;
            input.walk = Vec2::ZERO;
            input.fire &= def.attack.kind.shot().is_some();
            let (to, feet) = if input.fire { (pos.0, motion.height) } else { (to, feet) };
            deeds.0.push(Deed::ClimbStep { entity, to, feet });
        }
        for (i, trick) in mob_def.tricks.iter().enumerate() {
            if !mob.may_trick(i, comes_over(trick), now) {
                continue;
            }
            let every = trick_every(trick);
            // Whether its time is used up (`Mob::wait`), and whether it did anything
            // (`Mob::tricked`): a summoner with all it may have up has nothing to call.
            let (mut fired, mut used) = (false, false);
            match trick {
                Trick::Lunge { slot, within } => {
                    let slot = AbilitySlot(*slot);
                    let ready = def.ability(slot).is_some_and(|a| now >= cooldowns.usable_at(slot, a));
                    // Not rooted or knocked up, which drops the dash unused (`abilities::step`):
                    // ordered anyway, it would hold its other tricks up for nothing.
                    let held = chilled.is_some_and(|c| c.rooted_at(now) || c.lifted_at(now));
                    // Not off the face of what it's climbing.
                    if ready && !held && sees && climb.is_none() && dist > 2.0 && dist < *within {
                        // Through its prey, not just up to it.
                        input.order_cast(slot, to + to.normalize_or_zero() * 1.5);
                        used = true;
                    }
                }
                Trick::Slam { slot, within } => {
                    let slot = AbilitySlot(*slot);
                    let ready = def.ability(slot).is_some_and(|a| now >= cooldowns.usable_at(slot, a));
                    if ready && dist < *within {
                        input.order_cast(slot, to);
                        used = true;
                    }
                }
                Trick::Burst { within, damage, radius, color } if dist < *within && !mob.burst => {
                    mob.burst = true;
                    used = true;
                    let by = By { id: id.0, class: *class, side, source: Source::Trick };
                    deeds.0.push(Deed::Burst { by, entity, at: pos.0, radius: *radius, damage: mighty(*damage, might), color: *color });
                }
                Trick::Burst { .. } => {}
                // Only with prey near and in sight, as its other attacks are: not across the map.
                Trick::Summon { class: kind, count, max, .. } if sees && dist < SUMMON_REACH => {
                    fired = true;
                    let up = raised_count.get(&entity).copied().unwrap_or(0);
                    if up < *max
                        && let Some(kind) = ClassId::by_key(kind)
                    {
                        used = true;
                        let count = (*count).min(max - up);
                        deeds.0.push(Deed::Summon { room: *room, class: kind, count, at: pos.0, might, raiser: entity });
                    }
                }
                Trick::Summon { .. } => {}
                Trick::Mend { radius, amount, .. } => {
                    (fired, used) = (true, true);
                    deeds.0.push(Deed::Mend { room: *room, at: pos.0, radius: *radius, amount: *amount });
                }
                // A ring goes out every way, so it's held till there's prey it could reach and see
                // (a fan is thrown at its prey already).
                Trick::Ring { .. } if !(sees && def.attack.kind.shot().is_some_and(|shot| dist <= shot.edge_reach())) => {}
                Trick::Ring { count, .. } | Trick::Fan { count, .. } => {
                    let Some(shot) = def.attack.kind.shot().filter(|_| *count > 0) else { continue };
                    (fired, used) = (true, true);
                    let (from, step) = match trick {
                        Trick::Fan { spread, .. } => (to.to_angle() - spread / 2.0, spread / count.saturating_sub(1).max(1) as f32),
                        _ => (mob.flank, TAU / *count as f32),
                    };
                    let shots = (0..*count)
                        .map(|n| {
                            let dir = Vec2::from_angle(from + step * n as f32);
                            // Level, from as high as its feet are (a terrace, a roof).
                            Projectile { owner: id.0, class: *class, origin: pos.0 + dir * (PLAYER_RADIUS + shot.radius), dir, spawn_tick: now, ability: None, crit: false, extra: false, climb: 0.0, lift: motion.height }
                        })
                        .collect();
                    deeds.0.push(Deed::Shots { side, shots, might });
                }
                Trick::Mortar { damage, radius, fuse_ticks, count, scatter, shell, .. } => {
                    // Only at prey it can reach with a throw.
                    if dist < MORTAR_REACH {
                        (fired, used) = (true, true);
                        let by = By { id: id.0, class: *class, side, source: Source::Trick };
                        for at in shell_spots(map, target, *count, *scatter, mob.flank) {
                            deeds.0.push(Deed::Mortar { by, from: pos.0, at, radius: *radius, damage: mighty(*damage, might), fuse: *fuse_ticks, shell: *shell });
                        }
                    }
                }
                // Not while climbing: it would land with its feet held as high as the climb's.
                Trick::Blink { within, distance, leaves, .. } if dist < *within && climb.is_none() => {
                    // As far away from its prey as there's open ground for: straight away first,
                    // then turning further round, the whole way if it must, then a shorter hop.
                    // Never through a wall, nor into somewhere it can't be got at: onto open
                    // ground, along a line it could walk from as high as its feet are (out of
                    // water it wades in, down off what it stands on).
                    let away = (-to).normalize_or(Vec2::X);
                    let turns = (0..12).map(|n| (n as f32 / 2.0).ceil() * if n % 2 == 0 { 1.0 } else { -1.0 } * TAU / 12.0);
                    let spot = [*distance, *distance * 0.6]
                        .into_iter()
                        .flat_map(|reach| turns.clone().map(move |turn| (reach, turn)))
                        .map(|(reach, turn)| pos.0 + away.rotate(Vec2::from_angle(turn)) * reach)
                        .find(|spot| map.walkable_at(*spot) && map.line_walkable_at(pos.0, *spot, motion.height) && spot.distance(target) > *within);
                    if let Some(to) = spot {
                        (fired, used) = (true, true);
                        input.move_to = None;
                        input.fire = false;
                        let by = By { id: id.0, class: *class, side, source: Source::Trick };
                        deeds.0.push(Deed::Blink { by, entity, from: pos.0, to, leaves: mighty(*leaves, might) });
                    }
                }
                Trick::Blink { .. } => {}
                Trick::Enrage { below } => {
                    if !mob.enraged && (health.0 as f32) < below * max.0 as f32 {
                        mob.enraged = true;
                        hasted.0 = Span { from: now + 1, until: u32::MAX };
                        commands.entity(entity).try_insert(Might(might * 1.3));
                        spawn_fx(&mut commands, *room, Fx::at(FxKind::Blast(FxColor::Blood), pos.0, 3.0, now, 16));
                    }
                }
            }
            if used {
                mob.tricked(i, every, now);
            } else if fired {
                mob.wait(i, every, now);
            }
            // Gone from here: its other tricks wait for it to be there (they'd go off from here).
            if fired && matches!(trick, Trick::Blink { .. }) {
                break;
            }
        }
    }
}

/// What the monsters' tricks did to others this tick (`Deed`).
#[allow(clippy::too_many_arguments)]
pub(super) fn do_deeds(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    mut lobby: ResMut<Lobby>,
    mut deeds: ResMut<Deeds>,
    mut log: ResMut<HitLog>,
    mut pending: ResMut<Pending>,
    mut targets: Targets,
) {
    let now = timeline.tick().0;
    for deed in std::mem::take(&mut deeds.0) {
        match deed {
            Deed::Burst { by, entity, at, radius, damage: burst, color } => {
                blast(&mut commands, &mut log, now, &mut targets, by, at, radius, burst, Chill::default(), color);
                // It's spent: it bursts itself, a blow of all it has left.
                if let Ok((_, id, _, pos, mut health, mut chilled, mut hits, ..)) = targets.get_mut(entity) {
                    let (id, at, rest) = (id.0, pos.0, health.0);
                    let blow = Blow::ability(rest, Chill::default());
                    damage(&mut commands, &mut log, now, (entity, id, at), (&mut health, &mut chilled, &mut hits), blow, (id, by.class, "a burst"), (by.side, Source::Trick, None));
                }
            }
            Deed::Mend { room, at, radius, amount } => {
                spawn_fx(&mut commands, room, Fx::at(FxKind::Mend, at, radius, now, 24));
                for (_, _, (r, team), pos, mut health, _, mut hits, max, _) in &mut targets {
                    if *r == room && team.0 == ZOMBIES && pos.0.distance(at) <= radius {
                        mend(&mut health, max, &mut hits, amount);
                    }
                }
            }
            Deed::Summon { room, class, count, at, might, raiser } => {
                for spot in crate::waves::ring_spots(lobby.map(&room), at, count, 1.6).collect::<Vec<_>>() {
                    crate::waves::spawn_mob(&mut commands, &mut lobby, now, room, class, spot, 1.0, might, Some(raiser));
                }
            }
            Deed::Mortar { by, from, at, radius, damage, fuse, shell } => {
                // What's coming shows where it'll land, until it does.
                let (warning, look) = match shell {
                    Shell::Bomb => {
                        spawn_fx(&mut commands, by.side.0, Fx::between(FxKind::Lob(FxColor::Poison), from, at, radius, now, fuse));
                        (FxKind::Warn(FxColor::Poison), FxKind::Blast(FxColor::Poison))
                    }
                    Shell::Lightning => (FxKind::Warn(FxColor::Storm), FxKind::Blast(FxColor::Storm)),
                    Shell::Meteor => (FxKind::Meteor, FxKind::Blast(FxColor::Fire)),
                };
                let shell = Delayed { by, at, radius, damage, chill: Chill::default(), fire_at: now + fuse, look };
                arm(&mut commands, &mut pending, now, shell, warning);
            }
            Deed::Blink { by, entity, from, to, leaves } => {
                commands.entity(entity).try_insert(Pos(to));
                spawn_fx(&mut commands, by.side.0, Fx::between(FxKind::Blink, from, to, 1.0, now, 12));
                if leaves > 0 {
                    let left = Delayed { by, at: from, radius: BLINK_LEAVES_RADIUS, damage: leaves, chill: Chill::default(), fire_at: now + BLINK_LEAVES_FUSE, look: FxKind::Blast(FxColor::Void) };
                    arm(&mut commands, &mut pending, now, left, FxKind::Warn(FxColor::Void));
                }
            }
            Deed::ClimbStep { entity, to, feet } => {
                commands.entity(entity).try_insert((Pos(to), Motion::held(feet)));
            }
            Deed::Shots { side, shots, might } => {
                for shot in shots {
                    spawn_projectile(&mut commands, shot, side, might);
                }
            }
        }
    }
}

/// How far apart (center to center, for monsters of their figure's size) monsters keep, and the
/// most a crowded one is nudged a tick.
const ELBOW_ROOM: f32 = 0.85;
const NUDGE: f32 = 0.06;

/// Monsters don't stand in each other: crowding ones are nudged apart (where the ground lets
/// them walk from as high as their feet are: wading and up on a roof too), so a pack spreads
/// round its prey instead of piling into one body. One clear over or under another (up on a
/// roof, on the face of what it climbs) isn't crowded by it.
pub(super) fn spread_out(lobby: Res<Lobby>, mut mobs: Query<(&mut Pos, &Motion, &InRoom, &ClassId, &Dashing), (With<Mob>, InPlay)>) {
    // By room: each is only ever crowded by those in its own.
    let mut by_room: HashMap<RoomKey, Vec<(usize, Vec2, f32, f32)>> = HashMap::new();
    for (i, (pos, motion, room, class, _)) in mobs.iter().enumerate() {
        by_room.entry(room.key).or_default().push((i, pos.0, class.def().size(), motion.height));
    }
    for (i, (mut pos, motion, room, class, dashing)) in mobs.iter_mut().enumerate() {
        if dashing.0.is_some() {
            continue;
        }
        let size = class.def().size();
        let mut push = Vec2::ZERO;
        for &(j, other, other_size, other_feet) in by_room.get(&room.key).map_or(&[][..], |v| &v[..]) {
            if i == j || clear_over((motion.height, size), (other_feet, other_size)) {
                continue;
            }
            let apart = pos.0 - other;
            let room_for = ELBOW_ROOM * (size + other_size) / 2.0;
            if apart.length_squared() >= room_for * room_for {
                continue;
            }
            // Exactly on top: apart some way of their own.
            let away = apart.try_normalize().unwrap_or(Vec2::from_angle(i as f32));
            push += away * (room_for - apart.length());
        }
        let push = push.clamp_length_max(NUDGE);
        if push != Vec2::ZERO {
            let next = pos.0 + push;
            if lobby.map(room).shove_walkable_at(pos.0, next, motion.height) {
                pos.0 = next;
            }
        }
    }
}

/// Whether a body with its feet `feet` high, `size` its size, and another are clear over or
/// under each other: the feet of one up over the other's head. Such don't crowd each other.
fn clear_over((feet, size): (f32, f32), (other_feet, other_size): (f32, f32)) -> bool {
    feet >= other_feet + BODY_HEIGHT * other_size || other_feet >= feet + BODY_HEIGHT * size
}

/// How much of two bodies' hit widths they insist on between their centers (soft collision:
/// half, so neither is a wall), and the most one gives way a tick.
const GIVE_WAY: f32 = 0.5;
const GIVE_RATE: f32 = 0.08;

/// Heroes and monsters don't stand inside each other: a hero (a player's fighter, a replay bot)
/// overlapping anyone -- or anyone overlapping a hero -- gives way, a step a tick, where the
/// ground lets it walk from as high as its feet are (wading and up on a roof too). Soft, not
/// solid: half their hit widths between centers, slow enough that a dash or a shove still
/// drives through, and one jumped clear over another passes freely.
/// Monsters among themselves keep their own elbow room (`spread_out`); dummies, decoys and the
/// shopkeeper stand where they're put.
#[allow(clippy::type_complexity)]
pub(super) fn press_apart(
    lobby: Res<Lobby>,
    mut fighters: Query<
        (Entity, &mut Pos, &InRoom, &ClassId, Has<Elite>, &arena_shared::protocol::Motion, &Dashing, (Has<ControlledBy>, Has<crate::replays::Replay>)),
        (InPlay, With<PlayerId>, Without<crate::Dummy>, Without<Untouchable>, Without<crate::items::Decoy>),
    >,
) {
    let mut by_room: HashMap<RoomKey, Vec<(Entity, Vec2, f32, f32, bool)>> = HashMap::new();
    for (body, pos, room, class, elite, motion, _, (player, replay)) in fighters.iter() {
        let size = class.def().hit_size(elite);
        by_room.entry(room.key).or_default().push((body, pos.0, size, motion.height, player || replay));
    }
    for (body, mut pos, room, class, elite, motion, dashing, (player, replay)) in fighters.iter_mut() {
        if dashing.0.is_some() {
            continue;
        }
        let (hero, size) = (player || replay, class.def().hit_size(elite));
        let mut push = Vec2::ZERO;
        for &(other_body, other, other_size, other_feet, other_hero) in by_room.get(&room.key).map_or(&[][..], |v| &v[..]) {
            if body == other_body || !(hero || other_hero) || clear_over((motion.height, size), (other_feet, other_size)) {
                continue;
            }
            let apart = pos.0 - other;
            let room_for = PLAYER_RADIUS * (size + other_size) * GIVE_WAY;
            if apart.length_squared() >= room_for * room_for {
                continue;
            }
            let away = apart.try_normalize().unwrap_or(Vec2::from_angle(body.index().index() as f32));
            push += away * (room_for - apart.length());
        }
        let push = push.clamp_length_max(GIVE_RATE);
        if push != Vec2::ZERO {
            let next = pos.0 + push;
            if lobby.map(room).shove_walkable_at(pos.0, next, motion.height) {
                pos.0 = next;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use arena_shared::map::MapId;

    /// A zombie's swipe, begun with a hero standing as far off as it starts one from
    /// (`strike_reach`), lands on a hero who only turns to walk straight back once they've seen
    /// it coming (`REACTION_TICKS` in), and misses one who steps aside from its start. The
    /// zombie stands through its windup and its swipe goes the way it started (`combat::attack`);
    /// the hero's steps are the sim's, each tick's walk taken before the swipe is judged.
    #[test]
    fn a_zombies_swipe_lands_on_a_hero_who_turns_to_walk_back_and_misses_a_sidestep() {
        /// How long a player takes to see a swipe start and get a key down.
        const REACTION_TICKS: u32 = TICK_HZ as u32 / 4;
        let map = MapId::Wilds.map();
        let zombie = ClassId::by_key("zombie").unwrap();
        let (at, away) = (map.shop.unwrap() + Vec2::new(0.0, -4.0), Vec2::NEG_Y);
        let reach = strike_reach(zombie.def());
        let windup = zombie.def().attack.windup_ticks(1.0);
        assert!(REACTION_TICKS < windup, "a swipe quicker than it can be seen coming");
        // Whether the swipe lands on `hero`, standing at its reach until `wait` ticks into the
        // windup and walking `way` from then.
        let lands = |hero: ClassId, wait: u32, way: Vec2| {
            let mut pos = at + away * reach;
            let mut motion = Motion { height: map.height_at(pos), ..default() };
            for tick in 1..=windup {
                let input = PlayerInput { walk: if tick > wait { way } else { Vec2::ZERO }, ..default() };
                let next = arena_shared::sim::move_player(map, pos, &input, hero, &default(), &mut default(), &mut motion, (&mut default(), &mut default()), &default(), &default(), tick);
                assert!(tick <= wait || next != pos, "no open ground to walk {way} over");
                pos = next;
            }
            arena_shared::sim::melee_hits(map, (at, map.height_at(at)), away, (false, 0.0), zombie, (pos, motion.height, hero.def().hit_size(false)))
        };
        for hero in ClassId::playable() {
            let name = &hero.def().id;
            assert!(lands(hero, windup, away), "{name}: standing in its reach, the swipe missed");
            assert!(lands(hero, REACTION_TICKS, away), "{name}: walked straight back out of a swipe they'd seen start");
            assert!(!lands(hero, 0, away.perp()), "{name}: a step aside from its start was still hit");
        }
    }

    /// A volley never lands two shells on one spot, against a wall or out in the open.
    #[test]
    fn shells_each_land_on_a_spot_of_their_own() {
        let map = MapId::Wilds.map();
        let open = map.shop.unwrap() + Vec2::new(0.0, -4.0);
        // Hard by a wall: a walkable tile with one next to it that isn't.
        let by_wall = map.tiles().map(|(t, _)| Map::center(t)).find(|p| map.walkable_at(*p) && !map.walkable_at(*p + Vec2::X)).unwrap();
        for target in [open, by_wall] {
            let spots = shell_spots(map, target, 5, 3.0, 0.4);
            assert_eq!(spots[0], target);
            assert!(spots.iter().all(|s| map.walkable_at(*s)), "a shell off open ground: {spots:?}");
            for (i, a) in spots.iter().enumerate() {
                assert!(spots[i + 1..].iter().all(|b| a.distance(*b) > 0.5), "two shells on one spot: {spots:?}");
            }
        }
        assert_eq!(shell_spots(map, open, 5, 3.0, 0.4).len(), 5, "out in the open, all of them");
        assert_eq!(shell_spots(map, open, 1, 3.0, 0.4), vec![open]);
    }

    /// Tricks that come due together go off a pause apart, one a tick at most, each as soon as
    /// the pause lets it; one's own time still holds it back after that, and what comes over a
    /// monster (`comes_over`) neither waits nor is waited for.
    #[test]
    fn tricks_go_off_a_pause_apart() {
        let lich = ClassId::by_key("pale_lich").unwrap();
        let tricks = &lich.def().mob.as_ref().unwrap().tricks;
        assert!(tricks.len() >= 3 && !tricks.iter().any(comes_over), "the lich's tricks have changed: {tricks:?}");
        let start = 1000;
        let mut mob = Mob::new(lich, start, 0, None);
        // All due at once, as `think` goes through them each tick: every one goes off whenever
        // it may.
        mob.ready_at.iter_mut().for_each(|at| *at = start);
        let every = 3 * TRICK_PAUSE_TICKS + 5;
        let mut went: Vec<(u32, usize)> = Vec::new();
        for now in start..start + 8 * TRICK_PAUSE_TICKS {
            for i in 0..tricks.len() {
                if mob.may_trick(i, false, now) {
                    mob.tricked(i, Some(every), now);
                    went.push((now, i));
                }
            }
        }
        assert_eq!(went[..3], [(start, 0), (start + TRICK_PAUSE_TICKS, 1), (start + 2 * TRICK_PAUSE_TICKS, 2)], "not one after the other, a pause apart");
        assert!(went.windows(2).all(|pair| pair[1].0 - pair[0].0 >= TRICK_PAUSE_TICKS), "two tricks within the pause: {went:?}");
        // The first again only once its own time is over, though the pause was over sooner.
        assert_eq!(went[3], (start + every, 0), "its own time didn't hold it: {went:?}");
        // What comes over it goes off in the pause; a trick with nothing to do starts none.
        let now = went.last().unwrap().0 + 1;
        mob.ready_at.iter_mut().for_each(|at| *at = now);
        assert!(!mob.may_trick(1, false, now) && mob.may_trick(1, true, now));
        let now = now + TRICK_PAUSE_TICKS;
        mob.wait(1, Some(every), now);
        assert!(!mob.may_trick(1, false, now) && mob.may_trick(2, false, now), "a trick that did nothing held the others up");
    }

    /// A monster has no way when its pursuit has nothing for it, or walks it into something the
    /// map lets it take no step into, or back and forth on the spot, or has fallen off a climb it
    /// gave up. A step the map allows is a way whoever stands in it, and so is a climb.
    #[test]
    fn only_one_with_no_way_is_stuck() {
        let map = MapId::Wilds.map();
        let step = 0.07;
        let steps = |pos: Vec2| move |dir: Vec2| map.step_clear(pos, dir, step);
        let open = map.shop.unwrap() + Vec2::new(0.0, -4.0);
        assert!(no_way(Act::Idle, false, Vec2::X, steps(open)), "with nothing to do it has no way");
        for dir in [Vec2::X, Vec2::Y, Vec2::NEG_X, Vec2::NEG_Y, Vec2::ONE.normalize()] {
            assert!(!no_way(Act::Walk(dir), false, dir, steps(open)), "a step over open ground is a way: {dir}");
            assert!(no_way(Act::Walk(dir), false, dir * 0.1, steps(open)), "pacing back and forth, a step is no way: {dir}");
            assert!(no_way(Act::Walk(dir), true, dir, steps(open)), "fallen off a climb, a step is no way: {dir}");
        }
        assert!(!no_way(Act::Climb(open, 1.0), false, Vec2::ZERO, steps(open)), "a climb is a way");
        assert!(no_way(Act::Climb(open, 1.0), true, Vec2::ZERO, steps(open)), "fallen off a climb, climbing again is no way");
        // Hard up against the forest at the map's edge, as far as it could walk: on into it
        // there's no step to take, back out or along it there is.
        let edge = map.tiles().map(|(t, _)| t).find(|t| map.walkable(*t) && map.get(*t + IVec2::X) == arena_shared::map::Tile::Forest).expect("ground by the forest");
        let mut at = Map::center(edge);
        while map.step_clear(at, Vec2::X, step) {
            at += Vec2::X * map.step_taken(at, Vec2::X, step);
        }
        assert!(no_way(Act::Walk(Vec2::X), false, Vec2::X, steps(at)), "into the forest is no way");
        assert!(!no_way(Act::Walk(Vec2::NEG_X), false, Vec2::NEG_X, steps(at)), "back out from the forest is a way");

        // A few seconds of walking after its prey from `at`, its heading kept as `think` keeps
        // it: walked as the sim walks it, or held where it is by a crowd. How many of the last
        // second's ticks it had no way.
        let walking = |at: Vec2, prey: Vec2, held: bool| {
            let field = map.flow_field([Map::center(Map::tile_of(prey))]);
            let (mut pursuit, mut pos, mut heading) = (Pursuit::default(), at, Vec2::ZERO);
            let second = TICK_HZ as u32;
            (0..3 * second)
                .filter(|&now| {
                    let act = pursuit.act(map, Some(&field), (pos, map.height_at(pos)), (prey, map.height_at(prey)), now);
                    if let Act::Walk(dir) = act {
                        heading = heading.lerp(dir, HEADING_EASE);
                    }
                    let none = no_way(act, false, heading, steps(pos));
                    if let Act::Walk(dir) = act
                        && !held
                    {
                        let walk = dir * step;
                        pos = [walk, walk.with_y(0.0), walk.with_x(0.0)].into_iter().map(|s| pos + s).find(|&n| map.line_walkable_at(pos, n, map.height_at(pos))).unwrap_or(pos);
                    }
                    none && now >= 2 * second
                })
                .count()
        };
        // Held back by a crowd on open ground, it still has a way every tick.
        assert_eq!(walking(open, open + Vec2::new(5.0, 0.0), true), 0, "held back by a crowd, it has a way");
        // Where the walk audit stalls, behind a boulder (`Map::pursue_dir`), its pursuit walks it
        // back and forth on the spot, a clear step each way: no way, every tick.
        let (at, prey) = (Vec2::new(23.533035, -26.587568), Vec2::new(30.624933, -24.204006));
        assert_eq!(walking(at, prey, false), TICK_HZ as usize, "pacing behind the boulder, it has no way");

        // Up on something after prey up on something else, it climbs after it. Given up hanging
        // off a face, it falls, and nothing is a way till it has a route on foot again.
        let hold = MapId::Hold.map();
        let perches: Vec<(Vec2, f32)> =
            hold.tiles().map(|(t, _)| (Map::center(t), hold.surface_at(Map::center(t), f32::INFINITY))).filter(|&(p, top)| top.is_finite() && !hold.on_foot(p, top)).collect();
        let (perch, top) = perches[0];
        let up_there = *perches.iter().find(|(p, _)| p.distance(perch) > 3.0).expect("another perch");
        let mut pursuit = Pursuit::default();
        let act = pursuit.act(hold, None, (perch, top), up_there, 0);
        assert!(matches!(act, Act::Climb(..)) && !pursuit.fell(), "up on a perch, it climbs after its prey: {act:?}");
        let act = pursuit.act(hold, None, (perch, top + 1.0), up_there, arena_shared::map::CLIMB_GIVE_UP_TICKS);
        assert!(act == Act::Idle && pursuit.fell(), "given up hanging, it falls: {act:?}");
        let ground: Vec<Vec2> = hold.tiles().filter(|&(t, _)| hold.routable(t) && hold.on_foot(hold.stand(t), hold.height_at(hold.stand(t)))).map(|(t, _)| hold.stand(t)).collect();
        let to = ground[0];
        let field = hold.flow_field([to]);
        let from = *ground.iter().find(|p| p.distance(to) > 3.0 && hold.routed(&field, **p)).expect("ground with a route to it");
        let act = pursuit.act(hold, Some(&field), (from, hold.height_at(from)), (to, hold.height_at(to)), arena_shared::map::CLIMB_GIVE_UP_TICKS + 1);
        assert!(matches!(act, Act::Walk(_)) && !pursuit.fell(), "with a route on foot it has a way again: {act:?}");
    }
}
