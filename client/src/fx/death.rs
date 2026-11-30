//! A monster's death on screen. Where one dies: a puff of dust, gore and bone chips flung up
//! and out (landing and fading where they fall), a dark splotch that lingers on the ground, and
//! its soul rising away as a pale wisp. Elites burst bigger, bosses bigger still — and a kill
//! near your fighter stirs the camera (`camera::Shake`), the bigger the monster the more.

use std::f32::consts::TAU;

use lightyear::prelude::PeerId;

use super::*;
use crate::Me;
use crate::arena::to_world;
use crate::audio::{Reach, Sfx, SoundQueue};
use crate::camera::Shake;
use crate::swish::noise;

/// A fighter's health as we last saw it change, and the running number of its latest hit then
/// (`RecentHits::seq`). A burst plays only for a death we watch happen, not for one already dead
/// when it first appears, and a death is someone's kill only when the hits since add up to it.
#[derive(Component)]
pub(super) struct SeenAlive {
    health: i32,
    seq: u32,
}

/// Whose blow brought a fighter down from `health`, going by the hits it took since the one
/// numbered `seen`: who dealt the last of them, when together they took all it had left. `None`
/// when they didn't, so it died of something that is no hit (a fall into a chasm), which is no
/// one's kill. With hits in between already dropped from the list they can't be added up, and
/// the last one is taken for the blow.
fn killer(hits: &RecentHits, seen: u32, health: i32) -> Option<PeerId> {
    // The list is in the order the hits came.
    let new = &hits.0[hits.0.partition_point(|hit| hit.seq <= seen)..];
    let last = new.last().filter(|hit| hit.kind != HitKind::Heal)?;
    let lost: i32 = new.iter().map(|hit| if hit.kind == HitKind::Heal { -hit.amount } else { hit.amount }).sum();
    let whole = new[0].seq == seen + 1;
    (lost >= health || !whole).then_some(last.by).flatten()
}

/// How hard a kill shakes the camera right next to us, and how far away one still registers.
const SHAKE: f32 = 0.16;
const ELITE_SHAKE: f32 = 0.3;
const BOSS_SHAKE: f32 = 0.6;
const SHAKE_REACH: f32 = 18.0;
const BOSS_SHAKE_REACH: f32 = 60.0;

/// A kill chain: kills this close together (seconds) sound a step higher each, up the scale to
/// `CHAIN_TOP`, so a cleared swarm sings upward — and silence resets it.
const CHAIN_SECONDS: f32 = 2.0;
const CHAIN_STEP: f32 = 0.059;
const CHAIN_TOP: u32 = 8;

#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub(super) fn burst_deaths(
    mut commands: Commands,
    time: Res<Time>,
    art: Res<FxArt>,
    mut shake: ResMut<Shake>,
    mut sounds: ResMut<SoundQueue>,
    me: Query<&Pos, With<Me>>,
    map: Res<crate::rooms::CurrentMap>,
    mut fighters: Query<(Entity, &ClassId, &Pos, &Health, Option<&mut SeenAlive>, Has<Elite>, Option<&arena_shared::protocol::Motion>, Option<&RecentHits>), Changed<Health>>,
    mut seed: Local<u32>,
    mut chain: Local<(f32, u32)>,
) {
    let now = time.elapsed_secs();
    for (fighter, class, pos, health, seen, elite, motion, hits) in &mut fighters {
        let seq = hits.map_or(0, RecentHits::seq);
        let Some(mut seen) = seen else {
            commands.entity(fighter).insert(SeenAlive { health: health.0, seq });
            continue;
        };
        let before = std::mem::replace(&mut *seen, SeenAlive { health: health.0, seq });
        // Players don't burst: they fall where they stood (`downed`).
        if before.health <= 0 || health.alive() || class.def().playable {
            continue;
        }
        *seed = seed.wrapping_add(1);
        let def = class.def();
        let size = crate::rig::drawn_size(*class, elite);
        let bounty = def.mob.as_ref().is_some_and(|mob| mob.bounty > 0);
        // On what it fell on.
        let feet = crate::render::shown_height(map.map(), motion, None, pos.0);
        burst(&mut commands, &art, now, to_world(pos.0, map.map().surface_under(pos.0, feet + 1e-3)), size, def.is_boss(), bounty, *seed);
        let (amount, reach) = match () {
            _ if def.is_boss() => (BOSS_SHAKE, BOSS_SHAKE_REACH),
            _ if elite => (ELITE_SHAKE, SHAKE_REACH),
            _ => (SHAKE, SHAKE_REACH),
        };
        if let Ok(me) = me.single() {
            let away = pos.0.distance(me.0);
            shake.add(amount * (1.0 - away / reach).clamp(0.0, 1.0));
            *chain = if now - chain.0 < CHAIN_SECONDS { (now, (chain.1 + 1).min(CHAIN_TOP)) } else { (now, 0) };
            match def.is_boss() {
                true => sounds.push(Sfx::BossKill, 1.0),
                false => {
                    // Where it fell, as far as a fight carries; our own kill (the blow that
                    // brought it down was ours) as far as our own doing does, so it's never
                    // quite unheard. One that fell to its death is no one's.
                    let killer = hits.and_then(|hits| killer(hits, before.seq, before.health));
                    let gain = if elite { 1.0 } else { 0.8 };
                    sounds.add(Sfx::Kill, gain).from(pos.0, Reach::Combat).by(killer).pitched(1.0 + CHAIN_STEP * chain.1 as f32);
                }
            }
            if bounty {
                sounds.add(Sfx::Coin, 0.3).from(pos.0, Reach::Small).after(0.1);
            }
        }
    }
}

/// A blow striking home: a short-lived glint or two at the victim's body, so the impact has a
/// place, not just a number. Rides on `HitSquash`, which `feedback` refreshes per confirmed hit.
#[allow(clippy::type_complexity)]
pub(super) fn spark_hits(
    mut commands: Commands,
    time: Res<Time>,
    art: Res<FxArt>,
    map: Res<crate::rooms::CurrentMap>,
    hit: Query<(&Pos, &ClassId, Has<Elite>, (Option<&arena_shared::protocol::Motion>, Option<&crate::render::PredictedWalk>)), Changed<crate::rig::HitSquash>>,
    mut seed: Local<u32>,
) {
    let now = time.elapsed_secs();
    for (pos, class, elite, (motion, predicted)) in &hit {
        *seed = seed.wrapping_add(1);
        let r = |k: u32| noise(*seed, k);
        let s = crate::rig::drawn_size(*class, elite);
        let at = to_world(pos.0, crate::render::shown_height(map.map(), motion, predicted, pos.0)) + Vec3::Y * 0.9 * s;
        for k in 0..2 {
            let n = |i: u32| r(k * 7 + i);
            let off = Vec3::new(n(0) - 0.5, n(1) - 0.5, n(2) - 0.5) * 0.5 * s;
            let part = Part::new(now, [0.015, 0.03, 0.12], Ink::Spark, at + off)
                .size(0.2 + 0.15 * n(3))
                .facing(n(4) * std::f32::consts::TAU)
                .grow(0.3)
                .shrink(0.2)
                .spin(8.0);
            put(&mut commands, &art.glint, part);
        }
    }
}

/// The burst itself, on the ground (or whatever it fell on) at `at`, `size` the monster's drawn
/// size, bigger and longer for a boss. A kill that
/// pays (`bounty`) also tosses up a coin or two, so every kill visibly pays.
fn burst(commands: &mut Commands, art: &FxArt, now: f32, at: Vec3, size: f32, boss: bool, bounty: bool, seed: u32) {
    let r = |k: u32| noise(seed, k);
    let s = size * if boss { 1.4 } else { 1.0 };
    // A puff of dust where it fell.
    let dust = art.splotch[(r(0) * VARIANTS as f32) as usize % VARIANTS as usize].clone();
    put(commands, &dust, Part::new(now, [0.04, 0.16, 0.5], Ink::Smoke, at + Vec3::Y * 0.06).size(2.2 * s).grow(0.35).facing(r(1) * TAU));
    // A dark splotch that stays a while, sunk into the grass.
    let splotch = art.splotch[(r(2) * VARIANTS as f32) as usize % VARIANTS as usize].clone();
    let linger = if boss { [0.06, 9.0, 14.0] } else { [0.06, 4.5, 8.0] };
    put(commands, &splotch, Part::new(now, linger, Ink::Blood, at + Vec3::Y * 0.02).size((1.5 + 0.5 * r(3)) * s).grow(0.4).facing(r(4) * TAU));
    // Gore and bone flung up and out, tumbling, lying where they land as they fade.
    let chunks = if boss { 18 } else { 6 + (r(5) * 3.0) as u32 };
    for k in 0..chunks {
        let n = |i: u32| r(10 + k * 7 + i);
        let angle = n(0) * TAU;
        let speed = 1.2 + 2.6 * n(1);
        let velocity = Vec3::new(angle.cos() * speed, 2.0 + 2.6 * n(2), -angle.sin() * speed);
        let tumble = Vec3::new(n(3) - 0.5, n(4) - 0.5, n(5) - 0.5) * 16.0;
        let ink = if n(6) < 0.45 { Ink::Bone } else { Ink::Blood };
        let life = [0.0, 0.7 + 0.5 * n(2), 1.3 + 0.6 * n(1)];
        let part = Part::new(now, life, ink, at + Vec3::Y * 0.5 * s)
            .size((0.07 + 0.09 * n(0)) * s.min(1.6))
            .motion(Motion::Thrown { velocity, gravity: 9.0, tumble })
            .floor(at.y)
            .shrink(0.5);
        put(commands, &art.chunk, part);
    }
    // The kill pays: a coin or two tossed up, spinning, catching the light.
    if bounty {
        for k in 0..2 + boss as u32 * 4 {
            let n = |i: u32| r(400 + k * 5 + i);
            let angle = n(0) * TAU;
            let velocity = Vec3::new(angle.cos() * 0.7 * n(1), 2.6 + 1.2 * n(2), -angle.sin() * 0.7 * n(1));
            let toss = Motion::Thrown { velocity, gravity: 7.0, tumble: Vec3::new(6.0, 2.0, 6.0) };
            let part = Part::new(now + 0.05, [0.03, 0.55, 0.75], Ink::Gold, at + Vec3::Y * 0.6 * s)
                .size(0.14)
                .motion(toss)
                .floor(at.y)
                .shrink(0.4);
            put(commands, &art.coin, part);
        }
    }
    // Its soul slips away: a pale wisp (or a few, off a boss) drifting up, guttering out.
    let souls = if boss { 3 } else { 1 };
    for k in 0..souls {
        let n = |i: u32| r(200 + k * 5 + i);
        let drift = Vec3::new(n(0) - 0.5, 0.0, n(1) - 0.5) * 0.5;
        let rise = Motion::Thrown { velocity: Vec3::Y * (0.9 + 0.4 * n(2)) + drift, gravity: -0.5, tumble: Vec3::ZERO };
        let part = Part::new(now + 0.12 + 0.15 * k as f32, [0.12, 0.9, 1.6], Ink::Wisp, at + Vec3::Y * 0.6 * s)
            .size(0.11 * s.clamp(0.7, 1.8))
            .motion(rise)
            .flicker(0.35)
            .shrink(0.25);
        put(commands, &art.mote, part);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(list: &[(u32, i32, HitKind, Option<PeerId>)]) -> RecentHits {
        RecentHits(list.iter().map(|&(seq, amount, kind, by)| Hit { seq, amount, kind, by }).collect())
    }

    /// A death is the kill of whoever dealt the blow that took the last of the health, and no
    /// one's when the hits since we last saw it don't add up to what it had (it fell).
    #[test]
    fn a_fall_is_no_ones_kill() {
        let (a, b) = (Some(PeerId::Netcode(1)), Some(PeerId::Netcode(2)));
        let (hit, heal) = (HitKind::Damage, HitKind::Heal);
        // The blow that brought it down, alone or after another's in the same update.
        assert_eq!(killer(&hits(&[(1, 30, hit, b), (2, 20, HitKind::Crit, a)]), 1, 20), a);
        assert_eq!(killer(&hits(&[(1, 30, hit, a), (2, 20, hit, b)]), 0, 50), b);
        // Hit a while ago, then a fall: no new hit.
        assert_eq!(killer(&hits(&[(1, 30, hit, a)]), 1, 20), None);
        assert_eq!(killer(&RecentHits::default(), 0, 50), None);
        // Hit and fallen in one update: the hit left it standing.
        assert_eq!(killer(&hits(&[(1, 30, hit, b), (2, 20, hit, a)]), 1, 50), None);
        // A heal in between counts against the hits; a heal last is no blow.
        assert_eq!(killer(&hits(&[(1, 10, heal, None), (2, 20, hit, a)]), 0, 20), None);
        assert_eq!(killer(&hits(&[(1, 10, heal, None), (2, 30, hit, a)]), 0, 20), a);
        assert_eq!(killer(&hits(&[(1, 30, hit, a), (2, 10, heal, None)]), 0, 20), None);
        // Hits in between dropped from the list: the last one is taken for the blow.
        assert_eq!(killer(&hits(&[(5, 1, hit, b), (6, 1, hit, a)]), 2, 50), a);
    }
}
