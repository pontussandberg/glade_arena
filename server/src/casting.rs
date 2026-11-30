//! Abilities cast and taking effect: dashes, novas, primes and thrown abilities (`use_abilities`).

use super::*;

use arena_shared::abilities::{self, AbilityDef, AbilityKind, Cast, CastOrder, dash};

use crate::rooms::{InRoom, Lobby};

/// Server-only: who the current dash (started at `.0`) has already cut, so each target is cut
/// once per dash; and where its fighter stood a tick ago (`.2`), which a dash's step this tick
/// set out from (`dash::cuts`).
#[derive(Component, Default)]
pub(super) struct DashHits(pub(super) u32, pub(super) Vec<PeerId>, pub(super) Option<Vec2>);

/// Abilities (`abilities::step`). Thrown ones are spawned. Dashes cut whoever the dasher passes
/// through, each target once per dash; a rooted dasher cuts no one (its dash stops). Novas hit
/// everyone around the caster. A prime readies the next auto-attack. A key press is used up after the tick, whether or not the
/// ability was ready (`use_up_clicks`, as in League); a dash drops the destination like an
/// attack does.
pub(super) fn use_abilities(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    lobby: Res<Lobby>,
    mut users: Query<
        (&PlayerId, &ClassId, (&Pos, &arena_shared::protocol::Motion), &mut PlayerInput, (&mut Cooldowns, &mut Dashing), &mut DashHits, (&InRoom, &Team), &mut AttackState, Option<&Might>, Has<ControlledBy>),
        InPlay,
    >,
    mut targets: Targets,
    mut log: ResMut<HitLog>,
) {
    let now = timeline.tick();
    // Read up front: `targets` holds every player's `Chilled` mutably. A root or slow landing
    // during this loop starts next tick anyway.
    let chills: Vec<(PeerId, Chilled)> = targets.iter().map(|(_, id, .., chilled, _, _, _)| (id.0, *chilled)).collect();
    for (id, class, (pos, motion), mut input, (mut cooldowns, mut dashing), mut hits, (room, team), mut attack, might, player) in &mut users {
        let side = (*room, *team);
        let might = might_of(might);
        let map = lobby.map(room);
        let chilled = chills.iter().find(|(p, _)| *p == id.0).map(|(_, c)| *c).unwrap_or_default();
        // What a hit by `ability` does, and its name for the log.
        let blow = |ability: &'static AbilityDef| {
            let effect = ability.kind.effect();
            (Blow::ability(mighty(effect.damage, might), effect.chill), (id.0, *class, ability.name.as_str()))
        };
        // Cut whoever this tick's dash step went through or reached (`move_players` just made
        // it). Checked before the abilities step, which ends the dash on its last tick: so every
        // step is checked, the last one included, and no one behind where it started is.
        if let Some(dash) = dashing.0
            && !chilled.rooted_at(now.0)
            && !chilled.lifted_at(now.0)
            && let Some((blow, with)) = class.def().ability(dash.slot).map(blow)
        {
            if hits.0 != dash.started_at {
                hits.0 = dash.started_at;
                hits.1.clear();
            }
            // From where it stood a tick ago, unless that's further off than this tick's step
            // took it (it was put somewhere since: a gate, a shove): then only where it is.
            let stepped = motion.along.length() * TICK_DT;
            let from = hits.2.filter(|from| from.distance(pos.0) <= stepped + PLAYER_RADIUS).unwrap_or(pos.0);
            hit_foes(&mut commands, &mut log, now.0, &mut targets, with, (side, Source::Ability(dash.slot)), blow, |target, body| {
                let fresh = !hits.1.contains(&target) && dash::cuts(map, (from, pos.0, dash.dir, motion.height), body);
                if fresh {
                    hits.1.push(target);
                }
                fresh
            });
        }
        hits.2 = Some(pos.0);
        let (mut next_cooldowns, mut next_dashing) = (*cooldowns, *dashing);
        // Pressing the prime again while an attack is primed calls it off: the next attack (or the
        // one winding up) is plain again, and no cooldown starts.
        let mut orders = *input;
        if let Some((_, speed)) = attack.primed {
            let primes = |order: &CastOrder| matches!(class.def().ability(order.slot).map(|ability| ability.kind), Some(AbilityKind::Prime(_)));
            if orders.casts().any(|order| primes(&order)) {
                let winding_up = !attack.released();
                attack.primed = None;
                if let Some(swing) = attack.swing.as_mut().filter(|swing| swing.primed && winding_up) {
                    swing.primed = false;
                    swing.haste -= speed;
                }
            }
            orders.casts = orders.casts.map(|order| order.filter(|order| !primes(order)));
        }
        let casts = abilities::step(now.0, id.0, *class, pos.0, &orders, &chilled, &mut next_cooldowns, &mut next_dashing);
        // Only on change: both are replicated.
        cooldowns.set_if_neq(next_cooldowns);
        dashing.set_if_neq(next_dashing);
        for cast in casts {
            match cast {
                Cast::Throw(projectile) => {
                    // From as high as the caster's feet are; a player's let go from the raised hand
                    // onto the crosshair's line, as an attack's throw is.
                    let projectile = Projectile { lift: motion.height, ..projectile };
                    let projectile = if player { arena_shared::sim::onto_sight(map, projectile, pos.0, input.aside, motion.height) } else { projectile };
                    spawn_projectile(&mut commands, projectile, side, might);
                }
                Cast::Dash => input.move_to = None,
                Cast::Prime { slot, prime } => {
                    attack.primed = Some((slot, prime.attack_speed));
                    // Pressed with the click that started an attack this tick (`attack` runs
                    // first): that's the attack it primes.
                    if let Some(swing) = attack.swing.as_mut().filter(|swing| swing.started_at == now.0 && !swing.primed) {
                        swing.primed = true;
                        swing.haste += prime.attack_speed;
                    }
                }
                Cast::Nova { slot, ability, nova } => {
                    let (blow, with) = blow(ability);
                    hit_foes(&mut commands, &mut log, now.0, &mut targets, with, (side, Source::Ability(slot)), blow, |_, body| nova.hits(map, (pos.0, motion.height), body));
                }
            }
        }
    }
}
