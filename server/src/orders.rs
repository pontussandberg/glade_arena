//! Players' orders, applied the moment they arrive (`PlayerCommand`), and their fighters
//! walking where they were sent.

use super::*;

use arena_shared::sim;

use crate::rooms::{InRoom, Lobby};

/// Server-only: walks, attack clicks, rolls, Space, Shift and the attack button's holds ordered for ticks
/// still to come (`PlayerCommand::Walk`'s, `Attack`'s, `Roll`'s, `Jump`'s, `Sprint`'s and `Draw`'s tick), in the order they
/// were sent, each with the tick it arrived on; and the arrival tick of the walk being stepped
/// now (told back in `Walking`).
#[derive(Component, Default)]
pub struct WalkOrders {
    pending: std::collections::VecDeque<(u32, PlayerCommand, u32)>,
    received: u32,
}

/// The furthest ahead (ticks) an order is kept for: one for later is taken as for then. A
/// client's schedule runs a round trip ahead, never this far.
const MOST_LEAD_TICKS: u32 = TICK_HZ as u32;

/// The most orders kept waiting: past it the oldest is dropped.
const MOST_PENDING: usize = 4 * MOST_LEAD_TICKS as usize;

impl WalkOrders {
    /// Takes `command`, ordered for `tick`, arriving at `now`: at once if its tick has come,
    /// else kept for it. A walk, Space, Shift or the attack button's hold stands from its tick on until
    /// one sent after it (as the client's prediction has it: `SentWalks`), so one of its kind
    /// kept for a later tick than this one's is never taken; each attack click is its own, and
    /// each roll's press.
    fn order(&mut self, input: &mut PlayerInput, command: PlayerCommand, tick: u32, now: u32) {
        if !matches!(command, PlayerCommand::Attack(..) | PlayerCommand::Roll(..)) {
            let kind = std::mem::discriminant(&command);
            self.pending.retain(|(t, kept, _)| *t <= tick || std::mem::discriminant(kept) != kind);
        }
        if tick > now {
            if self.pending.len() >= MOST_PENDING {
                self.pending.pop_front();
            }
            self.pending.push_back((tick.min(now + MOST_LEAD_TICKS), command, now));
        } else {
            if let PlayerCommand::Walk(..) = command {
                self.received = now;
            }
            command.apply(input);
        }
    }
}

/// Server-only: a fighter whose player has stepped out to the room's lobby while the match is
/// on (`RoomRequest::LeaveArena`). It stays where it stood, takes no orders, and can be struck
/// and killed like any other; its player takes it up again as it was by coming back in.
#[derive(Component)]
pub(crate) struct Unmanned;

/// Each client's commands change its own fighter's intent, the moment they arrive. A link only
/// ever drives the fighter it controls; commands while it has none (still picking a class), or
/// while its player is out in the lobby (`Unmanned`), are dropped. Moving never cancels an attack
/// winding up: the fighter walks through it, and the walking keys never drop a click
/// (`PlayerCommand::apply`); an attack started goes off.
pub(super) fn apply_commands(
    timeline: Res<LocalTimeline>,
    mut links: Query<&mut MessageReceiver<PlayerCommand>, With<ClientOf>>,
    mut players: Query<(&ControlledBy, &mut PlayerInput, &mut WalkOrders, Has<Unmanned>)>,
) {
    let now = timeline.tick().0;
    for (controlled_by, mut input, mut orders, unmanned) in &mut players {
        let Ok(mut receiver) = links.get_mut(controlled_by.owner) else { continue };
        for command in receiver.receive() {
            // Read and dropped: what was still on its way as they stepped out isn't kept for later.
            if unmanned {
                continue;
            }
            match command {
                // A walk (or an attack click, a roll, Space, Shift, or the attack button's hold)
                // for a tick to come waits for it (`take_due_orders`).
                PlayerCommand::Walk(_, tick)
                | PlayerCommand::Attack(_, tick)
                | PlayerCommand::Jump(_, tick)
                | PlayerCommand::Draw(_, tick)
                | PlayerCommand::Sprint(_, tick)
                | PlayerCommand::Roll(_, tick) => {
                    orders.order(&mut input, command, tick, now)
                }
                _ => command.apply(&mut input),
            }
        }
    }
}

/// After a tick: an attack click, Space, a roll's key and the abilities' keys pressed have been
/// seen, used or not (one before the last attack is done, or while an ability cools down, is dropped, not kept
/// for later). Every fighter's, in play or not: a key pressed while dead doesn't go off on
/// respawn (Space held still jumps: `PlayerInput::jumping`).
pub(super) fn use_up_clicks(mut players: Query<&mut PlayerInput>) {
    for mut input in &mut players {
        if input.fire || input.jump || input.roll != Vec2::ZERO || input.casts().next().is_some() {
            input.fire = false;
            input.jump = false;
            input.roll = Vec2::ZERO;
            input.casts = default();
        }
    }
}

/// A fighter that came down in a deep chasm (`Map::fell_in`) falls to its death, its own: no
/// one's kill.
pub(super) fn fall_into_chasms(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    lobby: Res<Lobby>,
    mut fighters: Query<(Entity, &PlayerId, &Pos, &InRoom, &arena_shared::protocol::Motion, &mut Health), InPlay>,
) {
    let now = timeline.tick().0;
    for (entity, id, pos, room, motion, mut health) in &mut fighters {
        if health.0 > 0 && lobby.map(room).fell_in(pos.0, motion.height) {
            health.0 = 0;
            info!(victim = ?id.0, "fell into a chasm");
            commands.entity(entity).try_insert(Dead { respawn_at: now + RESPAWN_TICKS, placed: false, killer: id.0 });
        }
    }
}

/// Orders whose tick has come (or gone by) take now, in the order they were sent: before the
/// tick's walking and attacks (`move_players`, `combat::attack`). Every fighter's, in play or
/// not, so none pile up while it's dead: a click that comes due then is used up with the rest
/// (`use_up_clicks`), not saved for the respawn.
pub(super) fn take_due_orders(timeline: Res<LocalTimeline>, mut players: Query<(&mut PlayerInput, &mut WalkOrders)>) {
    let now = timeline.tick().0;
    for (mut input, mut orders) in &mut players {
        if !orders.pending.iter().any(|(tick, ..)| *tick <= now) {
            continue;
        }
        let WalkOrders { pending, received } = &mut *orders;
        pending.retain(|&(tick, command, arrived)| {
            if tick > now {
                return true;
            }
            if let PlayerCommand::Walk(..) = command {
                *received = arrived;
            }
            command.apply(&mut input);
            false
        });
    }
}

/// Walking (or dashing, or rolling), with momentum, and jumping and falling (`sim::move_player_boosted`).
/// Arriving forgets the destination, so nothing lingers. A frenzy speeds up
/// walking, like a rift, and a shot winding up slows it (`sim::winding_speed`). A player's
/// fighter (`ControlledBy`: not a monster or a dummy) isn't rooted by its windup: the sim is
/// shown no swing. It doesn't sprint through one either (`sim::walked_input`), and its stamina
/// is stepped with its walk.
pub(super) fn move_players(
    timeline: Res<LocalTimeline>,
    lobby: Res<Lobby>,
    rifts: Res<Rifts>,
    mut players: Query<(&PlayerId, &mut Pos, &ClassId, &mut PlayerInput, (&AttackState, Has<ControlledBy>, Has<crate::replays::Replay>), &mut Dashing, &Chilled, &Hasted, &InRoom, &Frenzy, Option<&Sluggish>, (&mut Walking, &WalkOrders), (&mut arena_shared::protocol::Motion, &mut Stamina, &mut Rolling)), InPlay>,
) {
    let now = timeline.tick().0;
    for (id, mut pos, class, mut input, (attack, player, replay), mut dashing, chilled, hasted, room, frenzy, sluggish, (mut walking, orders), (mut motion, mut stamina, mut rolling)) in &mut players {
        // A replay bot plays a player's take back: it walks through its windups as a player does.
        let player = player || replay;
        let map = lobby.map(room);
        let mut next = *dashing;
        let winding = sim::winding_speed(*class, attack);
        let stepped = sim::walked_input(&input, attack);
        let attack = if player { AttackState { swing: None, ..*attack } } else { *attack };
        // Hasted in its own rift (the most hasting, if it stands in several).
        let boost = rifts.0.iter().filter(|(r, rift)| r == room && rift.owner == id.0 && rift.holds(map, (pos.0, motion.height, class.def().hit_size(false)), now)).fold(1.0f32, |most, (_, rift)| most.max(1.0 + rift.haste));
        let boost = boost * (1.0 + frenzy.at(now as TickTime)) * sluggish.map_or(1.0, |s| s.0) * winding;
        let (mut moving, mut spent, mut rolled) = (*motion, *stamina, *rolling);
        pos.set_if_neq(Pos(sim::move_player_boosted(map, pos.0, &stepped, *class, &attack, &mut next, &mut moving, (&mut spent, &mut rolled), chilled, hasted, now, boost)));
        dashing.set_if_neq(next);
        motion.set_if_neq(moving);
        stamina.set_if_neq(spent);
        rolling.set_if_neq(rolled);
        // The press has been taken, or dropped (held, Space jumps again: `PlayerInput::jumping`),
        // and a roll's with it.
        input.jump = false;
        if input.roll != Vec2::ZERO {
            input.roll = Vec2::ZERO;
        }
        walking.set_if_neq(Walking(input.walk, orders.received));
        if input.move_to.is_some_and(|point| sim::arrived(map, pos.0, point)) {
            input.move_to = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ticks and commands kept waiting.
    fn kept(orders: &WalkOrders) -> Vec<(u32, PlayerCommand)> {
        orders.pending.iter().map(|&(tick, command, _)| (tick, command)).collect()
    }

    #[test]
    fn a_walk_sent_after_one_for_later_stands_in_its_place() {
        let (mut orders, mut input, now) = (WalkOrders::default(), PlayerInput::default(), 100);
        orders.order(&mut input, PlayerCommand::Walk(Vec2::X, now + 10), now + 10, now);
        orders.order(&mut input, PlayerCommand::Walk(Vec2::ZERO, now + 5), now + 5, now);
        assert_eq!(kept(&orders), vec![(now + 5, PlayerCommand::Walk(Vec2::ZERO, now + 5))], "the walk for later was still kept");
        // Already due, it takes at once and the one kept for later is dropped too.
        orders.order(&mut input, PlayerCommand::Walk(Vec2::Y, now), now, now);
        assert!(kept(&orders).is_empty() && input.walk == Vec2::Y);
    }

    #[test]
    fn every_attack_click_is_kept_and_none_too_far_ahead() {
        let (mut orders, mut input, now) = (WalkOrders::default(), PlayerInput::default(), 100);
        orders.order(&mut input, PlayerCommand::Attack(Vec2::X, now + 6), now + 6, now);
        orders.order(&mut input, PlayerCommand::Attack(Vec2::X, now + 3), now + 3, now);
        orders.order(&mut input, PlayerCommand::Walk(Vec2::X, u32::MAX), u32::MAX, now);
        let ticks: Vec<u32> = kept(&orders).iter().map(|(tick, _)| *tick).collect();
        assert_eq!(ticks, vec![now + 6, now + 3, now + MOST_LEAD_TICKS]);
        for tick in 0..MOST_PENDING as u32 * 2 {
            orders.order(&mut input, PlayerCommand::Attack(Vec2::X, now + 1 + tick % 4), now + 1 + tick % 4, now);
        }
        assert!(orders.pending.len() <= MOST_PENDING, "kept {} orders", orders.pending.len());
    }
}
