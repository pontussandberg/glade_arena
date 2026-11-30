//! Our own fighter drawn where our keys will have taken it by the time the server says so
//! (`PredictedWalk`); and every fighter's transform kept on its position.

use super::*;

use std::collections::VecDeque;

use arena_shared::sim;

use crate::Me;
use crate::feedback::{AttackClock, ME_BEHIND_TICKS};
use crate::arena::{to_gameplay, to_world};

/// How much of what the server put the prediction off by is shown away each second.
const CORRECTION_RATE: f32 = 8.0;
/// Ticks between a key going out and the server's state with it coming back, over the round
/// trip itself (the server's own step and the packets' framing): the first guess at the lead,
/// until the server has told how early a walk got there (`PredictedWalk::lead`).
const PREDICT_SLACK_TICKS: f32 = 2.0;
/// How many ticks before the one it's for a walk should reach the server: the lead is pulled
/// toward that, so a late packet doesn't make it late, and no more is waited than need be.
const MARGIN_TICKS: f32 = 1.0;
/// How much of each walk's earliness or lateness the lead takes on.
const LEAD_PULL: f32 = 0.2;
/// How many ticks ahead of the server's latest position the prediction will walk at most (a
/// stalled connection doesn't run off).
const PREDICT_MOST_TICKS: u32 = 64;

/// Our own fighter, drawn where it will be once the server has our keys
/// rather than where it was: its latest position walked on by the walks we've sent since
/// (`SentWalks`), a round trip's worth (`predict_me`), by the same sim the server walks it with.
/// Where the server turns out to disagree, the difference is shown away smoothly rather than
/// snapped.
#[derive(Component, Default)]
pub(crate) struct PredictedWalk {
    /// The latest position, motion and attack from the server, and the tick they're from.
    base: Option<Base>,
    /// The motion, the attack, the stamina and the roll the server last sent, to tell news from
    /// the server.
    motion_seen: Motion,
    attack_seen: AttackState,
    stamina_seen: Stamina,
    rolling_seen: Rolling,
    /// How high we're predicted to be, over the gameplay plane (`shown_height`).
    pub(crate) height: f32,
    /// How much stamina we're predicted to have left (`Stamina::left`): what our bar shows.
    pub(crate) stamina: f32,
    /// The roll we're predicted to be in the middle of, if any: which way, and how far through
    /// it (0 to 1). What our figure is posed by (`rig`), from the key, not the server's word.
    pub(crate) roll: Option<(Vec2, f32)>,
    /// What it last drew, to tell a new position from the server (anything else) from its own.
    drawn: Vec2,
    /// How far what's drawn still is from the prediction the server's latest position gives.
    error: Vec2,
    /// How many ticks past the server's latest position our newest walk is ordered for: kept so
    /// each reaches the server `MARGIN_TICKS` early, by when `Walking` says each arrived; none
    /// seen yet at first.
    lead: Option<f32>,
    /// Which way the server last said it stepped us (`Walking`), to catch each change.
    server_walk: Vec2,
    /// The dash the last prediction was stepped with (none, mostly): what the server's news
    /// moves the prediction by is reckoned from the same dash, else a dash just ended would be
    /// stepped from the old base without its last step and the fighter drawn a step back for a
    /// frame.
    dashing: Dashing,
    /// How far (meters) the last correction worth noticing moved the prediction (shown in the
    /// status line, to see what a glide was).
    last_fix: f32,
}

impl PredictedWalk {
    /// The lead learned so far (ticks), if any change of our keys has been measured.
    pub(super) fn lead(&self) -> Option<f32> {
        self.lead
    }

    /// How far the last correction worth noticing moved the prediction (meters).
    pub(super) fn last_fix(&self) -> f32 {
        self.last_fix
    }

    /// How far what's drawn still is from the prediction (meters): the glide left to show away.
    pub(super) fn error(&self) -> f32 {
        self.error.length()
    }

}

/// Which way the walk last ordered for `tick` or an earlier one went (none: standing).
fn walk_at(sends: &VecDeque<(u32, Vec2)>, tick: u32) -> Vec2 {
    sends.iter().rev().find(|(t, _)| *t <= tick).map_or(Vec2::ZERO, |(_, way)| *way)
}

/// The server's latest word on us that a prediction walks on from: the tick it's from, and our
/// position, motion, attack, stamina and roll then.
type Base = (u32, Vec2, Motion, AttackState, Stamina, Rolling);

/// Where we are at tick `at` (fractional, between two ticks' steps), how high, how much stamina
/// we have left by then and our latest roll: walked on from `base` tick by tick by `step`, each
/// tick by the walk ordered for it, our attack, our stamina and our roll stepped along with it.
fn predict(sends: &VecDeque<(u32, Vec2)>, base: Base, at: TickTime, mut step: impl FnMut(Vec2, Motion, (&mut AttackState, &mut Stamina, &mut Rolling), Vec2, u32) -> (Vec2, Motion)) -> (Vec2, f32, f32, Rolling) {
    let (base_tick, mut pos, mut motion, mut attack, mut stamina, mut rolling) = base;
    let last = (at.floor() as u32).max(base_tick).min(base_tick + PREDICT_MOST_TICKS);
    let mut before = (pos, motion.height);
    for tick in base_tick + 1..=last + 1 {
        before = (pos, motion.height);
        (pos, motion) = step(pos, motion, (&mut attack, &mut stamina, &mut rolling), walk_at(sends, tick), tick);
    }
    let between = at.fract() as f32;
    (before.0.lerp(pos, between), before.1 + (motion.height - before.1) * between, stamina.left, rolling)
}

/// Our fighter's position: predicted from the server's latest position
/// (see `PredictedWalk`). A new position from the server replaces the base; what that changes in the
/// prediction goes into the error shown away. A position that hasn't changed since is still news
/// each tick (the server only sends one when it changes). Each walk we send is ordered for the
/// newest tick stepped here (`WalkSchedule`), so the server steps it from the very tick the
/// prediction does, and a stop lands where the server stops. How far ahead that is starts from
/// the ping and is then kept so each walk reaches the server a little early (`MARGIN_TICKS`),
/// by when `Walking` says it arrived. A change of the lead moves the prediction; that too is
/// shown away smoothly.
pub(super) fn predict_me(
    mut commands: Commands,
    time: Res<Time<Real>>,
    clock: AttackClock,
    map: Res<crate::rooms::CurrentMap>,
    (sends, draws, attacks, jumps, sprints, rolls): (Res<crate::SentWalks>, Res<crate::SentDraws>, Res<crate::SentAttacks>, Res<crate::SentJumps>, Res<crate::SentSprints>, Res<crate::SentRolls>),
    mut schedule: ResMut<crate::WalkSchedule>,
    link: Query<&Link, With<Client>>,
    mut me: Query<(Entity, &mut Pos, (&Motion, Option<&AttackState>, Option<&Stamina>, Option<&Rolling>), &ClassId, Option<&Dashing>, Option<&Chilled>, Option<&Hasted>, (Option<&Frenzy>, Option<&Fury>, Option<&PracticeHaste>), Option<&Walking>, Option<&mut PredictedWalk>, Option<&Health>), With<Me>>,
) {
    let Some(latest) = clock.latest_tick() else { return };
    let rtt = link.single().map_or(0.0, |link| link.stats.rtt.as_secs_f32());
    let guessed_lead = rtt * TICK_HZ as f32 + PREDICT_SLACK_TICKS;
    let (map, draws, attacks, jumps, sprints, rolls) = (map.map(), &*draws, &*attacks, &*jumps, &*sprints, &*rolls);
    for (entity, mut pos, (motion, attack, stamina, rolling), class, dashing, chilled, hasted, (frenzy, fury, practice), walking, predicted, health) in &mut me {
        let (stamina, rolling) = (stamina.copied().unwrap_or_default(), rolling.copied().unwrap_or_default());
        let Some(mut predicted) = predicted else {
            commands.entity(entity).insert(PredictedWalk { drawn: pos.0, motion_seen: *motion, stamina_seen: stamina, rolling_seen: rolling, stamina: stamina.left, height: motion.height, server_walk: walking.map_or(Vec2::ZERO, |w| w.0), ..default() });
            schedule.0 = 0;
            continue;
        };
        // Dead, nothing of ours is stepped (the server doesn't step the dead): shown where the
        // server last had it, not falling on away from that and pulled back to it with each word
        // from the server. Back, it's predicted again from where the server puts it.
        if health.is_some_and(|health| health.0 == 0) {
            let at = if pos.0 != predicted.drawn { pos.0 } else { predicted.base.map_or(pos.0, |(_, p, ..)| p) };
            *predicted = PredictedWalk { drawn: at, motion_seen: *motion, stamina_seen: stamina, rolling_seen: rolling, stamina: stamina.left, height: motion.height, server_walk: predicted.server_walk, lead: predicted.lead, ..default() };
            if pos.0 != at {
                pos.0 = at;
            }
            continue;
        }
        let sends = &sends.0;
        let lead_before = predicted.lead.unwrap_or(guessed_lead);
        let mut lead = lead_before;
        if let Some(walking) = walking
            && walking.0 != predicted.server_walk
        {
            predicted.server_walk = walking.0;
            // The walk the server just stepped was ordered for a tick, and it tells which tick it
            // got the order on: the lead is pulled toward getting it there `MARGIN_TICKS` early.
            // Not by a walk ordered for at once (a new fighter's first frame has no schedule yet,
            // and keys held are sent on it): that one tells nothing of how early it came.
            if let Some((ordered_for, _)) = sends.iter().rev().find(|(_, way)| *way == walking.0)
                && *ordered_for != 0
            {
                // Of two whole ticks: taken apart before it's narrowed, as any tick is.
                let margin = (*ordered_for as i64 - walking.1 as i64) as f32;
                let pull = if predicted.lead.is_some() { LEAD_PULL } else { 1.0 };
                lead = (lead + (MARGIN_TICKS - margin) * pull).clamp(0.0, PREDICT_MOST_TICKS as f32 / 2.0);
                predicted.lead = Some(lead);
            }
        }
        let at_before = clock.now(true) + (ME_BEHIND_TICKS + lead_before) as TickTime;
        let at = clock.now(true) + (ME_BEHIND_TICKS + lead) as TickTime;
        // The next walk we send is for the newest tick stepped here: never one before the last
        // sent, unless that was left far ahead by a lead that shrank.
        let next = at.floor() as u32 + 1;
        schedule.0 = if schedule.0 > next + 4 { next } else { schedule.0.max(next) };
        // The server's step for one tick of ours: walking (never rooted by a windup, as a player's
        // mode; faster in a frenzy, slower while a shot winds up, as the server walks it; sprinting
        // as Shift was sent, on the stamina it has left by then; rolling as Q or E was), jumping
        // as Space was sent (held, it jumps again just as it lands), or a dash running on; then our attack, as the server steps it after the walk
        // (`combat::attack`), by the clicks and the attack button as we sent them, so we know
        // just when a shot starts winding up and goes off. A dash that has gone its length (or
        // is knocked off its feet) is dropped before the tick's move, as the server drops it
        // (`abilities::step`), so the walk goes on from where it ended instead of waiting for
        // the server to say so.
        let (chilled, hasted, frenzy, fury) = (chilled.copied().unwrap_or_default(), hasted.copied().unwrap_or_default(), frenzy.copied().unwrap_or_default(), fury.copied());
        let step = |mut dashing: Dashing| {
            move |from: Vec2, mut motion: Motion, (attack, stamina, rolling): (&mut AttackState, &mut Stamina, &mut Rolling), walk: Vec2, tick: u32| {
                if dashing.0.is_some_and(|dash| dash.over()) || chilled.rooted_at(tick) || chilled.lifted_at(tick) {
                    dashing.0 = None;
                }
                let input = PlayerInput { walk, aim: Vec2::X, jump_held: jumps.jumping_at(tick), sprint: sprints.held_at(tick), roll: rolls.pressed_at(tick), ..default() };
                let input = sim::walked_input(&input, attack);
                let boost = (1.0 + frenzy.at(tick as TickTime)) * sim::winding_speed(*class, attack);
                let to = sim::move_player_boosted(map, from, &input, *class, &AttackState::default(), &mut dashing, &mut motion, (stamina, rolling), &chilled, &hasted, tick, boost);
                // Knocked up, or rolling, no attacking, and one winding up is lost.
                *attack = if chilled.lifted_at(tick) || sim::rolls_through(rolling, tick) {
                    sim::interrupt_attack(*attack)
                } else {
                    let clicked = PlayerInput { aim: Vec2::X, fire: attacks.clicked_at(tick), draw: draws.held_at(tick), ..default() };
                    let (next, _) = sim::release_attack(tick, PeerId::Server, *class, to, clicked.draw, *attack);
                    let haste = attack_haste(tick as TickTime, (Some(&frenzy), fury.as_ref(), practice));
                    sim::start_attack_hasted(tick, *class, &clicked, next, haste)
                };
                (to, motion)
            }
        };
        let dashing = dashing.copied().unwrap_or_default();
        // A dash just started is news to take at once (the dash itself isn't predicted), not
        // shown away: it's stepped from the old base too.
        let was_dashing = if predicted.dashing.0.is_some() { predicted.dashing } else { dashing };
        predicted.dashing = dashing;
        // News of our motion too (the server sends it with the position, or alone in the air).
        let moved = *motion != predicted.motion_seen;
        predicted.motion_seen = *motion;
        // And of our attack (a click taken, a shot gone off).
        let attack = attack.copied().unwrap_or_default();
        let attacked = attack != predicted.attack_seen;
        predicted.attack_seen = attack;
        // And of our stamina (spent, or filling as we stand).
        let spent = stamina != predicted.stamina_seen;
        predicted.stamina_seen = stamina;
        // And of our roll (started, or cut short).
        let rolled = rolling != predicted.rolling_seen;
        predicted.rolling_seen = rolling;
        let fresh = pos.0 != predicted.drawn || moved || attacked || spent || rolled;
        let newer = predicted.base.is_none_or(|(tick, ..)| tick < latest);
        // What the server's news (or the lead's change) moves the prediction by goes into the
        // error, so what's drawn doesn't jump.
        if fresh || newer {
            let base = match predicted.base {
                Some((_, p, m, a, s, r)) if !fresh => (latest, p, m, a, s, r),
                _ => (latest, if pos.0 != predicted.drawn { pos.0 } else { predicted.base.map_or(pos.0, |(_, p, ..)| p) }, *motion, attack, stamina, rolling),
            };
            if let Some(old) = predicted.base {
                let was = predict(sends, old, at_before, step(was_dashing)).0;
                let is = predict(sends, base, at, step(dashing)).0;
                predicted.error += was - is;
                if (was - is).length() >= 0.02 {
                    predicted.last_fix = (was - is).length();
                }
            }
            predicted.base = Some(base);
        } else if let Some(base) = predicted.base
            && at != at_before
        {
            predicted.error += predict(sends, base, at_before, step(dashing)).0 - predict(sends, base, at, step(dashing)).0;
        }
        let Some(base) = predicted.base else { continue };
        let (prediction, height, left, rolled) = predict(sends, base, at, step(dashing));
        predicted.height = height;
        predicted.stamina = left;
        predicted.roll = rolled.0.and_then(|roll| roll.progress(at).map(|through| (roll.dir, through)));
        // A jump (a respawn) isn't eased.
        if predicted.error.length() > JUMP {
            predicted.error = Vec2::ZERO;
        }
        predicted.error *= (-CORRECTION_RATE * time.delta_secs()).exp();
        let drawn = prediction + predicted.error;
        predicted.drawn = drawn;
        if pos.0 != drawn {
            pos.0 = drawn;
        }
    }
}

/// How high (meters) a knock-up this long (ticks) or longer throws a fighter at the top; a
/// shorter one is a lower hop (a stagger, not a launch).
const LIFT_HEIGHT: f32 = 0.45;
const FULL_LIFT_TICKS: f32 = 24.0;

/// How high over the gameplay plane a fighter at `p` is shown: where its motion has it, or our
/// own where it's predicted to be; on the ground for one with no motion of its own.
pub(crate) fn shown_height(map: &arena_shared::map::Map, motion: Option<&Motion>, predicted: Option<&PredictedWalk>, p: Vec2) -> f32 {
    predicted.map(|predicted| predicted.height).or(motion.map(|motion| motion.height)).unwrap_or_else(|| map.height_at(p))
}

/// What a fighter at `p` stands on, how high (`shown_height` in the air, what's under it): where
/// what it sets off on the ground (a nova, a quake) is shown.
pub(crate) fn ground_under(map: &arena_shared::map::Map, motion: Option<&Motion>, predicted: Option<&PredictedWalk>, p: Vec2) -> f32 {
    map.surface_under(p, shown_height(map, motion, predicted, p) + 1e-3)
}

/// How far off what it stands on a knock-up has a fighter at `now` (`Chilled::lifted`): up and
/// back down over the knock-up, none before it or once it's over.
pub(crate) fn knocked_up(chilled: &Chilled, now: TickTime) -> f32 {
    let span = chilled.lifted;
    if !span.covers(now) {
        return 0.0;
    }
    let ticks = (span.until - span.from).max(1) as f32;
    let t = ticks_since(now, span.from) / ticks;
    LIFT_HEIGHT * (ticks / FULL_LIFT_TICKS).min(1.0) * 4.0 * t * (1.0 - t)
}

/// Knocked up (`knocked_up`): off the ground on the timeline it's shown on; set down again once
/// it's over. (A fighter with a rig is put there by its pose, which takes the knock-up along:
/// `rig::pose_rigs`.)
pub(super) fn lift_fighters(
    clock: crate::feedback::AttackClock,
    map: Res<crate::rooms::CurrentMap>,
    mut q: Query<(&Chilled, Option<&Motion>, Option<&PredictedWalk>, &mut Transform, Has<crate::Me>)>,
) {
    for (chilled, motion, predicted, mut transform, me) in &mut q {
        let y = shown_height(map.map(), motion, predicted, to_gameplay(transform.translation)) + knocked_up(chilled, clock.now(me));
        if transform.translation.y != y {
            transform.translation.y = y;
        }
    }
}

/// Every fighter's transform on its position, as high as its motion has it (on the ground, or
/// in a jump or a fall; one with no motion of its own on the ground: `Map::height_at`).
pub(super) fn sync_transforms(
    map: Res<crate::rooms::CurrentMap>,
    mut q: Query<(&Pos, Option<&Motion>, &mut Transform), (Or<(Changed<Pos>, Changed<Motion>)>, Without<Projectile>)>,
) {
    for (pos, motion, mut transform) in &mut q {
        transform.translation = to_world(pos.0, motion.map_or_else(|| map.map().height_at(pos.0), |motion| motion.height));
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// A knock-up has a fighter off what it stands on only while it lasts: up to its highest
    /// halfway through, down again at its end, and not at all before or after.
    #[test]
    fn a_knock_up_lifts_only_while_it_lasts_and_most_halfway() {
        let chilled = Chilled { lifted: Span { from: 100, until: 100 + FULL_LIFT_TICKS as u32 }, ..default() };
        let at = |tick: f64| knocked_up(&chilled, tick);
        let (start, end) = (100.0, 100.0 + FULL_LIFT_TICKS as f64);
        assert_eq!((at(start - 1.0), at(end), at(end + 5.0)), (0.0, 0.0, 0.0));
        assert!((at((start + end) / 2.0) - LIFT_HEIGHT).abs() < 1e-4, "not at its highest halfway: {}", at((start + end) / 2.0));
        assert!(at(start + 2.0) > 0.0 && at(start + 2.0) < at(start + 6.0), "not rising as it starts");
        assert_eq!(knocked_up(&Chilled::default(), 50.0), 0.0, "lifted with no knock-up");
    }
}
