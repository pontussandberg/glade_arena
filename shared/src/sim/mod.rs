//! Gameplay rules as pure functions of (state, input, tick).
//!
//! No wall-clock time and no randomness. The server runs them; clients use the few they draw
//! with (where a projectile is at a tick, whether a player has arrived) and the movement and
//! attack steps the prediction of our own fighter replays (`render::glide`). Per-class numbers
//! come from `ClassDef`.

use bevy::prelude::*;

use crate::config::*;

mod movement;
pub use movement::*;
mod attack;
pub use attack::*;
mod shots;
pub use shots::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abilities::dash::DashDef;
    use crate::abilities::{self, AbilityDef, AbilitySlot, Cast, CastOrder, Cooldowns};
    use crate::classes::{AbilityKind, AttackDef, AttackKind, Chill, ClassId, FollowUp, common};
    use crate::map::Map;
    use crate::protocol::{AttackState, Chilled, Dashing, Hasted, LastSwing, Motion, PlayerCommand, PlayerInput, Projectile, Rolling, Stamina, Swing, TickTime, Waygate};
    use lightyear::prelude::PeerId;

    /// The tests walk and fight on the first map.
    fn map() -> &'static Map {
        crate::map::MapId::Crossing.map()
    }

    fn spawns() -> &'static [Vec2] {
        &map().spawn_points
    }

    const SPEED: f32 = 6.0;

    fn aim(aim: Vec2, fire: bool) -> PlayerInput {
        PlayerInput { aim, fire, ..default() }
    }

    fn walk_to(t: IVec2) -> PlayerInput {
        walk_to_point(Map::center(t))
    }

    fn walk_to_point(p: Vec2) -> PlayerInput {
        PlayerInput { move_to: Some(p), ..default() }
    }

    /// The first class whose auto-attack is a projectile / melee (tests don't hard-code classes).
    fn shooter() -> ClassId {
        ClassId::all().find(|c| matches!(c.def().attack.kind, AttackKind::Projectile { .. })).unwrap()
    }
    /// A class whose shot is spent at its range (doesn't fall).
    fn bolter() -> ClassId {
        ClassId::all().find(|c| matches!(c.def().attack.kind, AttackKind::Projectile { falls: false, .. })).unwrap()
    }
    /// A class whose shot is thrown: it drops under gravity from the hand.
    fn thrower() -> ClassId {
        ClassId::all().find(|c| matches!(c.def().attack.kind, AttackKind::Projectile { falls: true, .. })).unwrap()
    }
    fn fighter() -> ClassId {
        ClassId::all().find(|c| matches!(c.def().attack.kind, AttackKind::Melee { .. })).unwrap()
    }

    /// Walks until arrival (or `max_ticks`), checking every step on the way.
    fn walk(from: Vec2, to: IVec2, max_ticks: u32) -> (Vec2, u32) {
        walk_point(from, Map::center(to), max_ticks)
    }

    fn walk_point(from: Vec2, to: Vec2, max_ticks: u32) -> (Vec2, u32) {
        let mut p = from;
        for tick in 0..max_ticks {
            let next = step_player(map(), p, &walk_to_point(to), SPEED);
            assert!(next.distance(p) <= SPEED * TICK_DT + 1e-5, "too fast at tick {tick}");
            assert!(map().walkable_at(next), "walked onto a blocked tile at {next}");
            if next == p {
                return (p, tick);
            }
            p = next;
        }
        (p, max_ticks)
    }

    #[test]
    fn walks_where_its_keys_point_overriding_a_click_and_slides_along_walls() {
        let from = spawns()[0];
        let keys = PlayerInput { walk: Vec2::new(0.0, 2.0), move_to: Some(from + Vec2::new(3.0, 0.0)), ..default() };
        let next = step_player(map(), from, &keys, SPEED);
        assert!(next.abs_diff_eq(from + Vec2::Y * SPEED * TICK_DT, 1e-5), "walked to {next}");

        // Diagonally into blocked ground: never onto it, and still moving along the free axis
        // until both are blocked.
        let mut p = from;
        for dir in [Vec2::new(1.0, 1.0), Vec2::new(-1.0, 1.0), Vec2::new(1.0, -1.0), Vec2::new(-1.0, -1.0)] {
            let keys = PlayerInput { walk: dir, ..default() };
            for _ in 0..2000 {
                let next = step_player(map(), p, &keys, SPEED);
                assert!(next.distance(p) <= SPEED * TICK_DT + 1e-5);
                assert!(map().walkable_at(next), "walked onto a blocked tile at {next}");
                p = next;
            }
        }
    }

    #[test]
    fn walks_to_the_clicked_tile_at_player_speed() {
        let from = spawns()[0];
        let target = Map::tile_of(from) + IVec2::new(0, 3);
        let (end, ticks) = walk(from, target, 500);
        assert_eq!(end, Map::center(target));
        // 3 m at 6 m/s is 0.5 s.
        let half_second = TICK_HZ as u32 / 2;
        assert!((half_second - 1..=half_second + 2).contains(&ticks), "took {ticks} ticks");
    }

    #[test]
    fn walks_to_exactly_the_clicked_point_even_against_a_wall() {
        let from = spawns()[0];
        let off_center = from + Vec2::new(0.27, 2.81);
        assert_eq!(walk_point(from, off_center, 500).0, off_center);
        // A click right against a wall is pulled in to where a body fits, and reached.
        let m = map();
        let wall = m.tiles().find(|(t, tile)| *tile == crate::map::Tile::Wall && m.walkable(*t + IVec2::X)).unwrap().0;
        let clicked = m.walk_target(Map::center(wall + IVec2::X) - Vec2::new(0.49, 0.0), 4).unwrap();
        let (end, ticks) = walk_point(spawns()[3], clicked, TICK_HZ as u32 * 30);
        assert!(arrived(map(), end, clicked), "stuck at {end} after {ticks} ticks, short of {clicked}");
        // A point the client didn't pull in gets pulled in by the sim the same way: never stuck,
        // and arrival is recognized.
        let hugging = Map::center(wall + IVec2::X) - Vec2::new(0.49, 0.0);
        let end = walk_point(spawns()[3], hugging, TICK_HZ as u32 * 30).0;
        assert!(end == clicked && arrived(map(), end, hugging));
        assert_eq!(step_player(map(), from, &walk_to_point(Vec2::NAN), SPEED), from);
    }

    #[test]
    fn walks_around_walls_and_across_the_river() {
        let from = spawns()[1];
        let target = Map::tile_of(spawns()[5]);
        let (end, ticks) = walk(from, target, TICK_HZ as u32 * 30);
        assert_eq!(end, Map::center(target), "stuck after {ticks} ticks");
    }

    #[test]
    fn every_spawn_point_reaches_every_other() {
        for &from in spawns() {
            for &to in spawns() {
                let target = Map::tile_of(to);
                let (end, ticks) = walk(from, target, TICK_HZ as u32 * 30);
                assert_eq!(end, Map::center(target), "{from} -> {to}: stuck after {ticks} ticks");
            }
        }
    }

    #[test]
    fn unreachable_or_missing_target_means_standing_still() {
        let from = spawns()[0];
        let water = map().tiles().find(|(_, t)| *t == crate::map::Tile::Water).unwrap().0;
        assert_eq!(step_player(map(), from, &walk_to(water), SPEED), from);
        assert_eq!(step_player(map(), from, &walk_to(IVec2::new(-50, 3)), SPEED), from);
        assert_eq!(step_player(map(), from, &PlayerInput::default(), SPEED), from);
    }

    /// The whole attack and its windup at normal attack speed.
    fn timers(class: ClassId) -> (u32, u32) {
        let attack = &class.def().attack;
        (attack.period_ticks(1.0), attack.windup_ticks(1.0))
    }

    /// Runs the attack from `from` to `to` (inclusive), clicking toward +X on each tick in
    /// `clicks`, returning the ticks at which attacks went off and the final state.
    fn attack_ticks(class: ClassId, clicks: &[u32], from: u32, to: u32) -> (Vec<u32>, AttackState) {
        let mut state = AttackState::default();
        let mut released = Vec::new();
        for tick in from..=to {
            let input = aim(Vec2::X, clicks.contains(&tick));
            let (next, attack) = step_attack(tick, PeerId::Netcode(1), class, Vec2::ZERO, &input, state);
            state = next;
            if attack.is_some() {
                released.push(tick);
            }
        }
        (released, state)
    }

    #[test]
    fn an_attack_goes_off_after_its_windup_and_is_done_after_its_timer() {
        for class in ClassId::all() {
            let (period, windup) = timers(class);
            assert!(windup < period, "{}", class.def().id);
            let (released, state) = attack_ticks(class, &[10], 10, 10 + period);
            assert_eq!(released, vec![10 + windup], "{}", class.def().id);
            assert_eq!(state.released_at, Some(10 + windup), "{}: last release", class.def().id);
            assert_eq!(state.swing, None, "{}: still attacking after its timer", class.def().id);
        }
    }

    /// Runs `class`'s attack from a click at tick 10, its button held down (`PlayerInput::draw`)
    /// through `held` ticks from the click: the ticks it went off at, and its state on each tick.
    fn draw_ticks(class: ClassId, held: u32, ticks: u32) -> (Vec<u32>, Vec<AttackState>) {
        let (mut state, mut released, mut states) = (AttackState::default(), Vec::new(), Vec::new());
        for tick in 10..10 + ticks {
            let input = PlayerInput { aim: Vec2::X, fire: tick == 10, draw: tick < 10 + held, ..default() };
            let (next, attack) = step_attack(tick, PeerId::Netcode(1), class, Vec2::ZERO, &input, state);
            state = next;
            states.push(state);
            if attack.is_some() {
                released.push(tick);
            }
        }
        (released, states)
    }

    #[test]
    fn a_shot_held_drawn_goes_off_when_let_go_and_its_backswing_runs_from_then() {
        for class in ClassId::all().filter(|&class| shoots(class)) {
            let (period, windup) = timers(class);
            let attack = &class.def().attack;
            // Held a good while past its windup, then let go: it goes off on that tick, not before.
            let held = windup + 40;
            let (released, states) = draw_ticks(class, held, held + period + 1);
            assert_eq!(released, vec![10 + held], "{}: held drawn, it went off at {released:?}", class.def().id);
            // All the while it's held, it's drawn all the way, going off no sooner than the next tick.
            for (k, state) in states.iter().enumerate().take(held as usize).skip(windup as usize) {
                let tick = 10 + k as u32;
                let swing = state.winding_up().unwrap_or_else(|| panic!("{}: not drawn at {tick}", class.def().id));
                assert_eq!(swing.windup_progress(tick as TickTime, attack), 1.0);
                assert_eq!(swing.releases_at(attack), tick + 1, "{}: held at {tick}", class.def().id);
            }
            // Its backswing runs on from the tick it went off: the next may start a backswing later.
            let gone = states[held as usize];
            assert_eq!(gone.released_at, Some(10 + held));
            assert_eq!(gone.swing.map(|swing| swing.ready_at(attack)), Some(10 + held + period - windup), "{}: ready again", class.def().id);
            assert!(states.last().unwrap().swing.is_none(), "{}: still attacking after its backswing", class.def().id);
        }
    }

    #[test]
    fn a_shot_let_go_before_its_windup_is_over_goes_off_then_and_a_swing_is_never_held() {
        for class in ClassId::all() {
            let (period, windup) = timers(class);
            // Let go halfway through the windup: it goes off as it would have.
            let (released, _) = draw_ticks(class, windup / 2, period);
            assert_eq!(released, vec![10 + windup], "{}: tapped", class.def().id);
            // A swing goes off at its time however long its button is held.
            if !shoots(class) {
                let (released, _) = draw_ticks(class, period * 3, period);
                assert_eq!(released, vec![10 + windup], "{}: a swing held back", class.def().id);
            }
        }
    }

    #[test]
    fn clicks_before_the_timer_is_up_are_dropped() {
        for class in ClassId::all() {
            let (period, windup) = timers(class);
            // Clicking every tick: one attack per timer.
            let every_tick: Vec<u32> = (10..10 + 3 * period).collect();
            let (released, _) = attack_ticks(class, &every_tick, 10, 10 + 3 * period);
            assert_eq!(released, vec![10 + windup, 10 + period + windup, 10 + 2 * period + windup], "{}", class.def().id);
            // A click a tick before it's up does nothing, even once it is: it isn't queued.
            let (released, state) = attack_ticks(class, &[10, 9 + period], 10, 10 + 2 * period);
            assert_eq!(released, vec![10 + windup], "{}: a click during the timer was kept", class.def().id);
            assert_eq!(state.swing, None);
        }
    }

    /// `class`'s attack, its `follow_up` quickening it a lot (no class's has to). The quickening
    /// is tested on this, so it stays tested whatever the classes are tuned to.
    fn quickened(class: ClassId) -> AttackDef {
        let mut attack = class.def().attack.clone();
        attack.follow_up = attack.follow_up.map(|f| FollowUp { attack_speed: 1.0, ..f });
        attack
    }

    #[test]
    fn an_armed_follow_up_quickens_the_whole_attack_once_and_only_in_time() {
        let Some(class) = ClassId::all().find(|c| c.def().attack.follow_up.is_some()) else { return };
        let attack = quickened(class);
        let (period, windup) = (attack.period_ticks(1.0), attack.windup_ticks(1.0));
        let speed = attack.speed(true);
        assert!(attack.windup_ticks(speed) < windup && attack.period_ticks(speed) < period, "follow_up doesn't quicken");
        let fire = aim(Vec2::X, true);
        let start = |at: u32, quick_until| {
            let state = AttackState { quick_until: Some(quick_until), ..default() };
            step_attack(at, PeerId::Netcode(1), class, Vec2::ZERO, &fire, state).0
        };
        let quick = start(10, 10).swing.unwrap();
        assert!(quick.quick, "not quick while armed");
        assert_eq!((quick.releases_at(&attack), quick.ready_at(&attack)), (10 + attack.windup_ticks(speed), 10 + attack.period_ticks(speed)));
        let late = start(11, 10).swing.unwrap();
        assert!(!late.quick, "quick after the window");
        assert_eq!(late.releases_at(&attack), 11 + windup);
    }

    #[test]
    fn the_follow_up_lasts_until_an_attack_goes_off_not_a_lost_one() {
        let Some(class) = ClassId::all().find(|c| c.def().attack.follow_up.is_some()) else { return };
        let fire = aim(Vec2::X, true);
        let armed = AttackState { quick_until: Some(100), ..default() };
        let winding = step_attack(10, PeerId::Netcode(1), class, Vec2::ZERO, &fire, armed).0;
        assert!(winding.swing.is_some_and(|s| s.quick), "not empowered while armed");
        // Lost to a knock-up: still armed, and the next attack is empowered.
        let lost = interrupt_attack(winding);
        assert_eq!(lost.quick_until, Some(100), "losing the attack used the follow_up up");
        let again = step_attack(12, PeerId::Netcode(1), class, Vec2::ZERO, &fire, lost).0;
        assert!(again.swing.is_some_and(|s| s.quick), "the attack after a lost one wasn't empowered");
        // Gone off: used up.
        let windup = again.swing.unwrap().windup_ticks(&class.def().attack);
        let (gone, released) = step_attack(12 + windup, PeerId::Netcode(1), class, Vec2::ZERO, &PlayerInput::default(), again);
        assert!(released.is_some());
        assert_eq!(gone.quick_until, None, "an empowered attack that went off kept the follow_up");
    }

    #[test]
    fn a_hit_that_arms_the_follow_up_shortens_what_is_left_of_its_attack() {
        let Some(class) = ClassId::all().find(|c| c.def().attack.follow_up.is_some()) else { return };
        let attack = quickened(class);
        let (period, windup) = (attack.period_ticks(1.0), attack.windup_ticks(1.0));
        let mut swing = Swing { started_at: 10, dir: Vec2::X, quick: false, hastened: false, haste: 0.0, primed: false, held: 0, aside: 0.0 };
        assert_eq!(swing.ready_at(&attack), 10 + period);
        // As the server does when the swing lands.
        swing.hastened = true;
        let backswing = (period - windup) as f32 / attack.speed(true);
        assert_eq!(swing.ready_at(&attack), 10 + windup + backswing.round() as u32);
        assert!(swing.ready_at(&attack) < 10 + period, "a hastened backswing wasn't any shorter");
    }

    #[test]
    fn a_click_shorter_than_the_windup_still_attacks() {
        let class = shooter();
        let (_, windup) = timers(class);
        let (released, _) = attack_ticks(class, &[10], 10, 10 + windup);
        assert_eq!(released, vec![10 + windup]);
    }

    #[test]
    fn only_the_windup_roots_you() {
        for class in ClassId::all() {
            let from = spawns()[0];
            let walk = walk_to(Map::tile_of(from) + IVec2::new(0, 3));
            let (_, windup) = timers(class);
            let (idle, warm) = (Dashing::default(), Chilled::default());
            let moves = |state: &AttackState| move_player(map(), from, &walk, class, state, &mut { idle }, &mut Motion::default(), (&mut default(), &mut default()), &warm, &default(), 11) != from;
            let (_, winding) = attack_ticks(class, &[10], 10, 9 + windup);
            assert!(winding.winding_up().is_some() && !moves(&winding), "{}: moved during the windup", class.def().id);
            let (_, backswing) = attack_ticks(class, &[10], 10, 10 + windup);
            assert!(backswing.swing.is_some() && backswing.winding_up().is_none(), "{}: no backswing", class.def().id);
            assert!(moves(&backswing), "{}: rooted after the attack went off", class.def().id);
            assert!(moves(&AttackState::default()), "rooted without attacking");
        }
    }

    #[test]
    fn a_knock_up_loses_the_windup_but_not_the_backswing() {
        for class in ClassId::all() {
            let (period, windup) = timers(class);
            // Mid-windup: it never goes off, and the next attack may start at once.
            let (_, winding) = attack_ticks(class, &[10], 10, 9 + windup);
            let lost = interrupt_attack(winding);
            assert_eq!(lost.swing, None, "{}", class.def().id);
            let (_, released) = step_attack(10 + windup, PeerId::Netcode(1), class, Vec2::ZERO, &PlayerInput::default(), lost);
            assert!(released.is_none(), "{}: a lost attack went off", class.def().id);
            let restarted = start_attack(10 + windup, class, &aim(Vec2::X, true), lost);
            assert_eq!(restarted.swing.map(|s| s.started_at), Some(10 + windup), "{}: no attack after losing one", class.def().id);
            // After it went off: the timer runs on.
            let (_, backswing) = attack_ticks(class, &[10], 10, 10 + windup);
            assert_eq!(interrupt_attack(backswing), backswing, "{}: a knock-up cut the attack timer short", class.def().id);
            let early = start_attack(9 + period, class, &aim(Vec2::X, true), backswing);
            assert_eq!(early.swing, backswing.swing, "{}: attacked again before the timer was up", class.def().id);
        }
    }

    #[test]
    fn an_order_to_move_drops_an_unseen_click() {
        let mut input = PlayerInput::default();
        PlayerCommand::Attack(Vec2::X, 0).apply(&mut input);
        assert!(input.fire);
        PlayerCommand::Walk(Vec2::ZERO, 0).apply(&mut input);
        assert!(input.fire, "letting go of the walking keys isn't an order to move");
        PlayerCommand::Walk(Vec2::X, 0).apply(&mut input);
        assert!(input.fire, "the walking keys walk through an attack, so they keep the click");
        PlayerCommand::MoveTo(Vec2::ONE).apply(&mut input);
        assert!(!input.fire);
        PlayerCommand::Attack(Vec2::X, 0).apply(&mut input);
        assert!(input.fire && input.move_to.is_some(), "only an attack that starts drops the walk (the server does)");
    }

    #[test]
    fn attack_without_aim_does_nothing() {
        let fire = aim(Vec2::ZERO, true);
        let (state, attack) = step_attack(0, PeerId::Netcode(1), shooter(), Vec2::ZERO, &fire, AttackState::default());
        assert!(attack.is_none() && state.swing.is_none());
    }

    #[test]
    fn projectile_travels_and_hits() {
        let shooter_pos = Vec2::new(-3.0, 0.0);
        let target = Vec2::new(3.0, 0.0);
        let input = aim(target - shooter_pos, true);
        let (_, windup) = timers(shooter());
        let (state, _) = step_attack(0, PeerId::Netcode(1), shooter(), shooter_pos, &input, AttackState::default());
        let Some(Attack::Projectile(proj)) = step_attack(windup, PeerId::Netcode(1), shooter(), shooter_pos, &input, state).1
        else {
            panic!("a projectile class should shoot after its windup");
        };
        let lifetime = proj.class.def().shot(None).unwrap().lifetime_ticks();
        let whole_flight = (proj.spawn_tick as TickTime - 1.0, windup.saturating_add(lifetime) as TickTime);
        assert!(projectile_hits(&proj, whole_flight, (target, 0.0, 1.0)).is_some(), "projectile should hit a target 6 m away in its path");
    }

    /// Hits are swept along the flight, not spot-checked tick by tick: a body standing right
    /// between where a fast shot is one tick and the next is still hit, and so is one right
    /// out of the thrower's hand (closer than the shot's first tick of flight).
    #[test]
    fn a_shot_hits_between_its_ticks_and_point_blank() {
        let proj = Projectile { owner: PeerId::Netcode(1), class: thrower(), origin: Vec2::ZERO, dir: Vec2::X, spawn_tick: 10, ability: None, crit: false, extra: false, climb: 0.0, lift: 0.0 };
        let shot = proj.class.def().shot(None).unwrap();
        let step = shot.speed * crate::config::TICK_DT;
        assert!(step > crate::config::PLAYER_RADIUS + shot.radius, "the thrown spear outflies its own hit window; spot checks would miss between ticks");
        let between = Vec2::X * step * 1.5;
        assert!(projectile_hits(&proj, (10.0, 11.0), (between, 0.0, 1.0)).is_some(), "slipped between two ticks' spots");
        let point_blank = Vec2::X * 0.1;
        assert!(projectile_hits(&proj, (9.0, 10.0), (point_blank, 0.0, 1.0)).is_some(), "missed point blank");
        assert!(projectile_hits(&proj, (10.0, 11.0), (between, SHOT_HEIGHT + 3.0, 1.0)).is_none(), "hit one far above its line");
    }

    /// A body is its full width to a shot crossing at chest height, but only its head's width to
    /// one crossing near its top (`body_radius`): standing beside the line, the chest is clipped
    /// and the head is passed by.
    #[test]
    fn a_shot_narrows_to_the_head_it_flies_past() {
        let proj = Projectile { owner: PeerId::Netcode(1), class: thrower(), origin: Vec2::ZERO, dir: Vec2::X, spawn_tick: 10, ability: None, crit: false, extra: false, climb: 0.0, lift: 0.0 };
        let shot = proj.class.def().shot(None).unwrap();
        let step = shot.speed * crate::config::TICK_DT;
        let beside = Vec2::new(step * 1.5, crate::config::PLAYER_RADIUS + shot.radius - 0.05);
        assert!(projectile_hits(&proj, (10.0, 11.0), (beside, 0.0, 1.0)).is_some(), "its chest is its full width");
        let head_on_the_line = SHOT_HEIGHT - BODY_HEIGHT + 0.1;
        assert!(projectile_hits(&proj, (10.0, 11.0), (beside, head_on_the_line, 1.0)).is_none(), "its head is as wide as its chest");
        assert!(projectile_hits(&proj, (10.0, 11.0), (Vec2::X * step * 1.5, head_on_the_line, 1.0)).is_some(), "a head right on the line isn't hit");
    }

    #[test]
    fn projectile_expires_at_its_range_and_at_walls() {
        // A bolt whose range ends within the map (the frost mage's doesn't).
        let class = ClassId::all().find(|c| matches!(c.def().attack.kind, AttackKind::Projectile { falls: false, range, .. } if range < 30.0)).unwrap();
        let proj = Projectile { owner: PeerId::Netcode(1), class, origin: Vec2::ZERO, dir: Vec2::X, spawn_tick: 5, ability: None, crit: false, extra: false, climb: 0.0, lift: 0.0 };
        let lifetime = class.def().shot(None).unwrap().lifetime_ticks();
        // Flying high over everything, only its range spends it: from the map's west end, so its
        // whole range lies over the map.
        let high = Projectile { lift: 50.0, origin: Vec2::new(-map().size.x as f32 / 2.0 + 2.0, 0.0), ..proj };
        let at = |tick: u32| projectile_pos(&high, tick as TickTime);
        assert!(!projectile_expired(map(), at(5 + lifetime - 1), &high, 5 + lifetime - 1));
        assert!(projectile_expired(map(), at(5 + lifetime), &high, 5 + lifetime));
        assert!(projectile_expired(map(), Vec2::new(100.0, 0.0), &proj, 6), "left the map");
        assert!(projectile_expired(map(), Map::center(lone_ruin()), &proj, 6), "hit a wall");
    }

    #[test]
    fn a_shot_ended_by_a_wall_flew_no_further_and_the_wall_stands_before_who_is_behind_it() {
        let class = ClassId::all().find(|c| matches!(c.def().attack.kind, AttackKind::Projectile { .. })).unwrap();
        let wall = Map::center(lone_ruin());
        let proj = Projectile { owner: PeerId::Netcode(1), class, origin: wall - Vec2::X * 1.5, dir: Vec2::X, spawn_tick: 5, ability: None, crit: false, extra: false, climb: 0.0, lift: 0.0 };
        let spent = (5..40).find(|&t| projectile_expired(map(), projectile_pos(&proj, t as TickTime), &proj, t)).expect("it meets the wall");
        let (met, end) = projectile_met_map(map(), &proj, spent).expect("the map ended it");
        assert!(met > spent as TickTime - 1.0 && met <= spent as TickTime, "met on its last tick's way: {met} of {spent}");
        assert!(end.at.x < wall.x, "short of the wall's middle: {end:?}");
        assert!(projectile_pos(&proj, met).distance(end.at) < 0.05, "the tick it met it at is where it met it");
        // A body's middle either side of the wall, from where the shot ended.
        let middle = |x: f32| (wall + Vec2::X * x, BODY_HEIGHT / 2.0);
        assert!(map_stands_before(map(), &end, middle(1.0)), "the wall stands before one behind it");
        assert!(!map_stands_before(map(), &end, middle(-1.0)), "and not before one in front");
    }

    /// A shot that comes down on top of something ends right on that top: it doesn't stand
    /// before one standing on it, as it does before one under it.
    #[test]
    fn what_a_shot_came_down_on_does_not_stand_before_who_is_on_it() {
        let yard = crate::map::MapId::Yard.map();
        let (t, _) = *yard.crates.iter().find(|&&(_, high)| high == 1).unwrap();
        let (c, top) = (Map::center(t), crate::map::CRATE);
        let end = yard.shot_end((c - Vec2::X * 0.1, top + 1.0), (c, top - 0.5)).expect("it meets the crate's top");
        assert!(end.wall.is_none(), "{end:?}");
        assert!(!map_stands_before(yard, &end, (c + Vec2::X * 0.1, top + BODY_HEIGHT / 2.0)), "one standing on the crate");
        assert!(map_stands_before(yard, &end, (c, top / 2.0)), "one inside it, could there be");
    }

    /// Far into a long-running server's count of ticks, a shot flies and a spell lasts just as
    /// at the start: both go by how long ago a tick was, not by the count itself, which a
    /// narrow float can no longer tell one tick of from the next.
    #[test]
    fn a_shot_flies_the_same_however_high_the_tick() {
        let class = ClassId::all().find(|c| matches!(c.def().attack.kind, AttackKind::Projectile { .. })).unwrap();
        let early = Projectile { owner: PeerId::Netcode(1), class, origin: Vec2::ZERO, dir: Vec2::X, spawn_tick: 5, ability: None, crit: false, extra: false, climb: 0.1, lift: 0.0 };
        // (Odd: a narrow float can't hold this tick itself, let alone a part of the next.)
        let far: u32 = 3_000_000_001;
        let late = Projectile { spawn_tick: far, ..early };
        for flown in [0.0, 0.25, 1.0, 7.5] {
            let (then, now) = (5.0 + flown, far as TickTime + flown);
            assert_eq!(projectile_pos(&early, then), projectile_pos(&late, now), "{flown} ticks on");
            assert_eq!(projectile_height(&early, then), projectile_height(&late, now), "{flown} ticks on");
        }
        assert!(projectile_pos(&late, far as TickTime + 0.25) != projectile_pos(&late, far as TickTime), "a part of a tick moves it");
        let span = crate::protocol::Span { from: far, until: far + 3 };
        assert!(span.covers(far as TickTime + 2.75) && !span.covers(far as TickTime + 3.0) && !span.covers(far as TickTime - 0.25));
        assert_eq!(crate::protocol::ticks_since(far as TickTime + 2.5, far), 2.5);
    }

    /// A ruined wall on its own across x: open ground either side of it.
    fn lone_ruin() -> IVec2 {
        map().tiles().map(|(t, _)| t).find(|&t| map().ruin_at(t).is_some() && [t - IVec2::X * 2, t - IVec2::X, t + IVec2::X, t + IVec2::X * 2].iter().all(|&n| map().walkable(n))).expect("a ruin on its own")
    }

    /// A fighter walked by its keys from `from`, tick after tick: where it is and how it moves.
    fn walk_ticks(from: Vec2, keys: &[(Vec2, u32)], jump_at: Option<u32>) -> Vec<(Vec2, Motion)> {
        let (mut pos, mut motion, mut tick, mut out) = (from, Motion::default(), 0u32, Vec::new());
        for &(walk, ticks) in keys {
            for _ in 0..ticks {
                tick += 1;
                let input = PlayerInput { walk, jump: jump_at == Some(tick), ..default() };
                pos = move_player(map(), pos, &input, fighter(), &AttackState::default(), &mut Dashing::default(), &mut motion, (&mut default(), &mut default()), &default(), &default(), tick);
                out.push((pos, motion));
            }
        }
        out
    }

    /// A way to walk from `from` with open ground for `meters` along it.
    fn open_way(from: Vec2, meters: f32) -> Vec2 {
        [Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y].into_iter().find(|&way| map().line_walkable(from, from + way * meters)).expect("open ground somewhere")
    }

    /// How `class` is walked by its keys the way `way` from `from`, `ticks` ticks, as the server
    /// steps a player's fighter (its windup never roots it; a shot winding up slows it:
    /// `winding_speed`), clicking to attack on the tick `click` (if any) with its button held on
    /// the ticks in `held`, and jumping on the tick `jump` (if any): where it is, how it moves and
    /// its attack, tick by tick (from tick 1).
    fn walk_attacking(class: ClassId, (from, way): (Vec2, Vec2), ticks: u32, click: Option<u32>, held: std::ops::Range<u32>, jump: Option<u32>) -> Vec<(Vec2, Motion, AttackState)> {
        let (mut pos, mut motion, mut attack, mut out) = (from, Motion::default(), AttackState::default(), Vec::new());
        for tick in 1..=ticks {
            let input = PlayerInput { walk: way, aim: way, fire: click == Some(tick), draw: held.contains(&tick), jump: jump == Some(tick), ..default() };
            let boost = winding_speed(class, &attack);
            pos = move_player_boosted(map(), pos, &input, class, &AttackState::default(), &mut Dashing::default(), &mut motion, (&mut default(), &mut default()), &default(), &default(), tick, boost);
            attack = step_attack(tick, PeerId::Netcode(1), class, pos, &input, attack).0;
            out.push((pos, motion, attack));
        }
        out
    }

    #[test]
    fn a_shot_winding_up_slows_the_walk_toward_its_draw_speed_not_at_once_till_it_goes_off() {
        use crate::config::DRAW_SPEED;
        let (class, from) = (shooter(), spawns()[0]);
        let top = class.def().move_speed;
        let (_, windup) = timers(class);
        let way = open_way(from, 14.0);
        // At full speed by the click; held drawn well past its windup, then let go.
        let (click, gone) = (60, 60 + windup + 30);
        let walked = walk_attacking(class, (from, way), gone + 40, Some(click), click..gone, None);
        let speed = |tick: u32| walked[tick as usize - 1].1.along.length();
        let winding = |tick: u32| walked[tick as usize - 1].2.winding_up().is_some();
        assert!((speed(click) - top).abs() < top * 0.02, "walking at {} of {top} m/s before the click", speed(click));
        assert!(winding(click) && winding(gone - 1) && !winding(gone), "the shot didn't wind up from {click} and go off at {gone}");
        // From the windup's start its speed isn't cut: it slows on the ground, a step at a time.
        assert!(speed(click + 1) > top * DRAW_SPEED + 0.1 && speed(click + 1) < speed(click), "slowed at once to {} m/s", speed(click + 1));
        assert!(speed(click + 2) < speed(click + 1), "not slowing");
        for tick in click + 15..=gone {
            assert!((speed(tick) - top * DRAW_SPEED).abs() < top * 0.02, "walking at {} of {top} m/s at {tick}, winding up", speed(tick));
        }
        // Gone off, it speeds up again to its full speed.
        assert!(speed(gone + 2) > speed(gone + 1), "not speeding up again");
        assert!((speed(gone + 40) - top).abs() < top * 0.02, "walking at {} of {top} m/s after the shot", speed(gone + 40));
    }

    #[test]
    fn the_windup_slows_a_tapped_shot_too_and_the_button_alone_or_a_swing_never() {
        use crate::config::DRAW_SPEED;
        let (shot, from) = (shooter(), spawns()[0]);
        let (_, windup) = timers(shot);
        let way = open_way(from, 14.0);
        let top = shot.def().move_speed;
        // Let go at once: slowed all through the windup still, not after it.
        let tapped = walk_attacking(shot, (from, way), 60 + windup + 40, Some(60), 60..61, None);
        let speed = |tick: u32| tapped[tick as usize - 1].1.along.length();
        assert!(speed(60 + windup) < top * DRAW_SPEED + 0.1, "not slowed through the windup: {} m/s", speed(60 + windup));
        assert!((speed(60 + windup + 40) - top).abs() < top * 0.02, "still slowed after the shot: {} m/s", speed(60 + windup + 40));
        // The button held with no attack winding up, or a swing's windup: as fast as a plain walk.
        let plain = |class: ClassId| walk_attacking(class, (from, way), 120, None, 0..0, None).last().unwrap().0;
        let held = walk_attacking(shot, (from, way), 120, None, 60..120, None);
        assert_eq!(held.last().unwrap().0, plain(shot), "the button alone slowed the walk");
        let striker = fighter();
        let swung = walk_attacking(striker, (from, way), 120, Some(60), 60..120, None);
        assert!(swung[60].2.swing.is_some(), "the swing didn't start");
        assert_eq!(swung.last().unwrap().0, plain(striker), "a swing's windup slowed the walk");
    }

    #[test]
    fn a_jump_as_the_shot_winds_up_keeps_its_speed_through_the_air() {
        let (class, from) = (shooter(), spawns()[0]);
        let way = open_way(from, 14.0);
        let held = 60..200;
        let walked = walk_attacking(class, (from, way), 120, Some(60), held.clone(), None);
        let jumped = walk_attacking(class, (from, way), 120, Some(60), held, Some(60));
        let off = jumped[58].1.along.length();
        // In the air it goes on as fast as it took off, winding up or not, till it lands.
        let airborne: Vec<_> = jumped[59..].iter().take_while(|(_, motion, _)| motion.height > 0.0).collect();
        assert!(airborne.len() > 10, "jumped for {} ticks", airborne.len());
        for (_, motion, attack) in &airborne {
            assert!(attack.winding_up().is_some(), "the shot isn't winding up");
            assert!((motion.along.length() - off).abs() < off * 0.01, "slowed in the air: {} of {off} m/s", motion.along.length());
        }
        // So it gets further, winding up, than one that stayed on the ground.
        let (ground, air) = ((walked.last().unwrap().0 - from).dot(way), (jumped.last().unwrap().0 - from).dot(way));
        assert!(air > ground + 0.5, "jumped first it got {air} m, on the ground {ground} m");
    }

    /// A click-to-walk goes at its speed all the way, not a step and a slide, and stands on the
    /// point it was sent to, still sent there or not.
    #[test]
    fn a_click_walk_goes_at_its_speed_and_stands_on_its_point() {
        let (class, from) = (fighter(), spawns()[0]);
        let goal = from + open_way(from, 6.0) * 4.0;
        let step = class.def().move_speed * map().speed_factor_at(from) * TICK_DT;
        let ticks = (from.distance(goal) / step).ceil() as u32;
        let (mut pos, mut motion) = (from, Motion::default());
        for tick in 1..=ticks + 30 {
            let input = PlayerInput { move_to: (tick <= ticks + 10).then_some(goal), ..default() };
            pos = move_player(map(), pos, &input, class, &AttackState::default(), &mut Dashing::default(), &mut motion, (&mut default(), &mut default()), &default(), &default(), tick);
            if tick + 2 == ticks {
                assert_ne!(pos, goal, "there too soon");
            }
            if tick > ticks {
                assert!(pos == goal && motion.along == Vec2::ZERO, "at tick {tick} of {ticks} it's {} m off, going {}", pos.distance(goal), motion.along);
            }
        }
    }

    #[test]
    fn walking_has_momentum_and_slides_to_a_stop() {
        let from = spawns()[0];
        let top = fighter().def().move_speed;
        let run = walk_ticks(from, &[(Vec2::X, 48), (Vec2::ZERO, 96)], None);
        let speed = |i: usize| run[i].1.along.length();
        assert!(speed(0) > 0.0 && speed(0) < top * 0.75, "set off at {} of {top} m/s", speed(0));
        assert!(speed(10) > speed(0), "not getting going");
        assert!((speed(47) - top).abs() < top * 0.02, "running at {} of {top} m/s", speed(47));
        assert!(speed(48) > top * 0.4 && speed(48) < speed(47), "stopped dead, not sliding: {}", speed(48));
        assert!(speed(48 + 40) < top * 0.1, "still sliding at {}", speed(88));
        assert_eq!(speed(143), 0.0, "never came to rest");
        assert!(run[143].0.x > run[47].0.x + 0.1, "slid on less than a short way: {} m", run[143].0.x - run[47].0.x);
    }

    /// A player's fighter stepped as the server steps it (`walk_attacking`), by the input `keys`
    /// gives each tick (from tick 1), its stamina and its roll kept from tick to tick, no
    /// sprinting through a windup (`walked_input`) and no attacking through a roll
    /// (`rolls_through`): where it is, how it moves, its stamina, its attack and its roll, tick
    /// by tick.
    fn sprint_ticks(class: ClassId, from: Vec2, ticks: u32, keys: impl Fn(u32) -> PlayerInput) -> Vec<(Vec2, Motion, Stamina, AttackState, Rolling)> {
        let (mut pos, mut motion, mut stamina, mut rolling, mut attack, mut out) = (from, Motion::default(), Stamina::default(), Rolling::default(), AttackState::default(), Vec::new());
        for tick in 1..=ticks {
            let input = keys(tick);
            let boost = winding_speed(class, &attack);
            pos = move_player_boosted(map(), pos, &walked_input(&input, &attack), class, &AttackState::default(), &mut Dashing::default(), &mut motion, (&mut stamina, &mut rolling), &default(), &default(), tick, boost);
            attack = if rolls_through(&rolling, tick) { interrupt_attack(attack) } else { step_attack(tick, PeerId::Netcode(1), class, pos, &input, attack).0 };
            out.push((pos, motion, stamina, attack, rolling));
        }
        out
    }

    /// `way` and back again, turning every second: a long run on a short stretch of open ground.
    fn to_and_fro(way: Vec2, tick: u32) -> Vec2 {
        if (tick / TICK_HZ as u32).is_multiple_of(2) { way } else { -way }
    }

    #[test]
    fn a_sprint_is_faster_than_a_walk_runs_the_bar_empty_and_starts_again_with_whatever_comes_back() {
        use crate::config::{SPRINT_SPEED, SPRINT_TICKS, STAMINA_REFILL_TICKS, STAMINA_REST_TICKS};
        let (class, from) = (fighter(), spawns()[0]);
        let top = class.def().move_speed;
        let way = open_way(from, 12.0);
        // Shift held all the while.
        let run = sprint_ticks(class, from, SPRINT_TICKS + 2 * STAMINA_REST_TICKS + STAMINA_REFILL_TICKS, |tick| PlayerInput { walk: to_and_fro(way, tick), sprint: true, ..default() });
        let at = |tick: u32| run[tick as usize - 1];
        let speed = |tick: u32| at(tick).1.along.length();
        let almost = TICK_HZ as u32 - 2;
        assert!((speed(almost) - top * SPRINT_SPEED).abs() < top * 0.02, "sprinting at {} of {} m/s", speed(almost), top * SPRINT_SPEED);
        // A full bar lasts its time, to the tick.
        assert!(at(SPRINT_TICKS - 1).2.left > 0.0 && at(SPRINT_TICKS - 1).2.sprinting, "the bar ran out early");
        assert!(at(SPRINT_TICKS).2.left < 1e-4, "the bar outlasted its time: {} left", at(SPRINT_TICKS).2.left);
        // Empty, it walks: no faster than a walk once the ground has slowed it, and nothing comes
        // back before it has rested.
        assert!(!at(SPRINT_TICKS + 1).2.sprinting, "sprinting on an empty bar");
        let rested = SPRINT_TICKS + STAMINA_REST_TICKS;
        assert!((SPRINT_TICKS..rested).all(|tick| at(tick).2.left < 1e-4), "the bar filled before it had rested");
        assert!(at(rested).2.left > 0.0, "the bar didn't fill once rested");
        // A turn is on a second's tick: a little before the next one it's long up to speed.
        let walking = (SPRINT_TICKS / TICK_HZ as u32 + 1) * TICK_HZ as u32 - 2;
        assert!(walking < rested, "the test looks for a walk after the bar has rested");
        assert!((speed(walking) - top).abs() < top * 0.02, "walking at {} of {top} m/s on an empty bar", speed(walking));
        // With Shift still held it sprints on the first of what comes back, at once; and
        // spending that starts the rest over, so held like this the bar never fills.
        let again = (SPRINT_TICKS + 1..=run.len() as u32).find(|&tick| at(tick).2.sprinting).expect("never sprinted again");
        assert_eq!(again, rested + 1, "not sprinting on the first that came back");
        assert!((again..=run.len() as u32).all(|tick| at(tick).2.left < 0.05), "the bar filled with Shift held on it empty");
    }

    #[test]
    fn stamina_fills_after_a_rest_and_is_spent_only_walking_on_the_ground() {
        use crate::config::{SPRINT_TICKS, STAMINA_REFILL_TICKS, STAMINA_REST_TICKS};
        let (class, from) = (fighter(), spawns()[0]);
        let way = open_way(from, 12.0);
        // Half the bar sprinted away, then Shift let go, walking on.
        let half = SPRINT_TICKS / 2;
        let run = sprint_ticks(class, from, half + STAMINA_REST_TICKS + STAMINA_REFILL_TICKS, |tick| PlayerInput { walk: to_and_fro(way, tick), sprint: tick <= half, ..default() });
        let left = |tick: u32| run[tick as usize - 1].2.left;
        assert!((left(half) - 0.5).abs() < 1e-4, "{} left after half its time", left(half));
        assert!((half..half + STAMINA_REST_TICKS).all(|tick| left(tick) == left(half)), "filling before it had rested");
        assert!(left(half + STAMINA_REST_TICKS) > left(half), "not filling once rested");
        assert!(left(half + STAMINA_REST_TICKS + STAMINA_REFILL_TICKS / 2) > 0.999, "half a bar took longer than half its time to fill");
        assert!(run.iter().all(|(_, _, stamina, ..)| stamina.left <= 1.0), "more than a full bar");
        // Shift held standing still spends nothing.
        let stood = sprint_ticks(class, from, TICK_HZ as u32, |_| PlayerInput { sprint: true, ..default() });
        assert!(stood.iter().all(|(_, _, stamina, ..)| stamina.left == 1.0 && !stamina.sprinting), "sprinting on the spot");
        // Nor in the air: a jump out of a sprint spends nothing till it lands.
        let jump_at = TICK_HZ as u32 / 2;
        let leapt = sprint_ticks(class, from, TICK_HZ as u32 * 2, |tick| PlayerInput { walk: way, sprint: true, jump: tick == jump_at, ..default() });
        let airborne: Vec<u32> = (jump_at + 1..=leapt.len() as u32).filter(|&tick| leapt[tick as usize - 1].1.height > 0.0).collect();
        assert!(airborne.len() > 5, "the jump never left the ground");
        let taken_off = leapt[jump_at as usize - 1].2.left;
        assert!(airborne.iter().all(|&tick| !leapt[tick as usize - 1].2.sprinting && leapt[tick as usize - 1].2.left >= taken_off), "spent stamina in the air");
    }

    #[test]
    fn a_sprint_drops_to_a_walk_while_an_attack_winds_up_and_cant_start_in_one() {
        use crate::config::SPRINT_SPEED;
        let (class, from) = (fighter(), spawns()[0]);
        let top = class.def().move_speed;
        let (_, windup) = timers(class);
        let way = open_way(from, 14.0);
        let click = TICK_HZ as u32;
        // Shift held from `shift` on, a click on `click`: through the windup it walks, spending
        // nothing; with the swing off it sprints.
        for shift in [1, click + 2] {
            let run = sprint_ticks(class, from, click + windup + 12, |tick| PlayerInput { walk: way, aim: way, sprint: tick >= shift, fire: tick == click, ..default() });
            let at = |tick: u32| run[tick as usize - 1];
            assert!(at(click + 1).3.winding_up().is_some() && at(click + windup).3.winding_up().is_none(), "the swing isn't where the test thinks");
            assert_eq!(at(click).2.sprinting, shift == 1, "before the click");
            for tick in click + 1..=click + windup {
                assert!(!at(tick).2.sprinting && at(tick).2.left >= at(click).2.left, "sprinting at tick {tick} of the windup (Shift from {shift})");
            }
            let walking = at(click + windup).1.along.length();
            assert!(walking <= top * 1.02, "going {walking} of {top} m/s at the end of the windup");
            assert!(at(click + windup + 1).2.sprinting, "not sprinting once the swing is off");
            let after = at(click + windup + 12).1.along.length();
            assert!((after - top * SPRINT_SPEED).abs() < top * 0.02, "sprinting at {after} after the swing");
        }
    }

    /// How far a roll throws `class` over open ground.
    fn roll_length(class: ClassId) -> f32 {
        use crate::config::{ROLL_SPEED, ROLL_TICKS};
        class.def().move_speed * ROLL_SPEED * ROLL_TICKS as f32 * TICK_DT
    }

    #[test]
    fn a_roll_throws_it_its_length_for_its_cost_and_leaves_it_going_that_fast() {
        use crate::config::{HOP_WINDOW_TICKS, ROLL_COST, ROLL_SPEED, ROLL_TICKS, STAMINA_REST_TICKS};
        let (class, from) = (fighter(), spawns()[0]);
        let burst = class.def().move_speed * ROLL_SPEED;
        let way = open_way(from, 8.0);
        let (press, last) = (5, 5 + ROLL_TICKS - 1);
        // Standing, and with the keys held against it: the same roll, the keys having no say.
        for walk in [Vec2::ZERO, -way] {
            let run = sprint_ticks(class, from, last + 2 * TICK_HZ as u32, |tick| PlayerInput { roll: if tick == press { way * 3.0 } else { Vec2::ZERO }, walk: if tick <= last { walk } else { Vec2::ZERO }, ..default() });
            let at = |tick: u32| run[tick as usize - 1];
            assert!(at(press - 1).4.0.is_none() && (press..=last).all(|tick| at(tick).4.at(tick).is_some()) && at(last + 1).4.at(last + 1).is_none(), "the roll isn't its length in ticks");
            let before = if walk == Vec2::ZERO { from } else { at(press - 1).0 };
            assert!(((at(last).0 - before).dot(way) - roll_length(class)).abs() < 1e-3, "rolled {} m of {}", (at(last).0 - before).dot(way), roll_length(class));
            assert!((press..=last).all(|tick| at(tick).1.along.abs_diff_eq(way * burst, 1e-4)), "not at its pace all through");
            // Paid for as it starts, and nothing back till it has rested from the roll's end.
            assert!((at(press).2.left - (1.0 - ROLL_COST)).abs() < 1e-6, "{} left after a roll", at(press).2.left);
            assert!((press..last + STAMINA_REST_TICKS).all(|tick| at(tick).2.left == at(press).2.left), "filling before it had rested from the roll");
            assert!(at(last + STAMINA_REST_TICKS).2.left > at(press).2.left, "not filling once rested");
            // Over, it's still going that fast for the moment a jump could take it along, and
            // then the ground slows it to a stop.
            assert!((last + 1..=last + HOP_WINDOW_TICKS).all(|tick| at(tick).1.along.abs_diff_eq(way * burst, 1e-4)), "the ground took its burst at once");
            let after = at(last + HOP_WINDOW_TICKS + 1).1.along;
            assert!(after.dot(way) > 0.0 && after.length() < burst, "the ground didn't slow it: {after}");
            assert_eq!(run.last().unwrap().1.along, Vec2::ZERO, "never came to rest");
        }
    }

    #[test]
    fn rolls_wait_for_nothing_but_the_stamina_and_one_takes_anothers_place() {
        use crate::config::{ROLL_COST, ROLL_SPEED, ROLL_TICKS, STAMINA_REST_TICKS};
        let (class, from) = (fighter(), spawns()[0]);
        let way = open_way(from, 8.0);
        // The key hammered every tick, to and fro: a roll each tick, in the middle of the last,
        // for as long as the bar pays.
        let run = sprint_ticks(class, from, 12 * TICK_HZ as u32, |tick| PlayerInput { roll: to_and_fro(way, tick), ..default() });
        let mut starts: Vec<u32> = run.iter().filter_map(|(.., rolling)| rolling.0.map(|roll| roll.started_at)).collect();
        starts.dedup();
        let afforded = (1.0 / ROLL_COST) as u32;
        let back_to_back: Vec<u32> = (1..=afforded).collect();
        assert_eq!(starts[..afforded as usize], back_to_back[..], "rolls back to back don't start a tick apart");
        // One pressed the other way in the middle of a roll turns it back at once.
        let turned = sprint_ticks(class, from, ROLL_TICKS, |tick| PlayerInput { roll: if tick == 1 { way } else if tick == 5 { -way } else { Vec2::ZERO }, ..default() });
        let going = |tick: u32| turned[tick as usize - 1].1.along;
        assert!(going(4).dot(way) > 0.0 && (going(5) + way * class.def().move_speed * ROLL_SPEED).length() < 1e-3, "not turned back at once: {} then {}", going(4), going(5));
        // The bar spent, none till a roll's worth is back.
        let next = starts[afforded as usize];
        assert!(next > back_to_back[afforded as usize - 1] + STAMINA_REST_TICKS, "rolled on an empty bar at {next}");
        let left = |tick: u32| run[tick as usize - 1].2.left;
        assert!(left(next - 1) >= ROLL_COST && left(next - 2) < ROLL_COST, "rolled at {next} on {} of the bar", left(next - 1));
        assert!(run.iter().all(|(_, _, stamina, ..)| stamina.left >= 0.0));
    }

    #[test]
    fn a_roll_starts_on_the_ground_or_in_the_air_only_free_and_one_held_is_cut_short() {
        let (class, from) = (fighter(), spawns()[0]);
        let way = open_way(from, 8.0);
        let rooted = Chilled { rooted: crate::protocol::Span { from: 8, until: 40 }, ..default() };
        let lifted = Chilled { lifted: crate::protocol::Span { from: 8, until: 40 }, ..default() };
        let press = PlayerInput { roll: way, ..default() };
        // One tick's step at tick 10 with the key pressed: whether a roll started.
        let rolls = |chilled: &Chilled, mut dashing: Dashing, mut motion: Motion| {
            let (mut stamina, mut rolling) = (Stamina::default(), Rolling::default());
            move_player(map(), from, &press, class, &AttackState::default(), &mut dashing, &mut motion, (&mut stamina, &mut rolling), chilled, &default(), 10);
            assert_eq!(rolling.0.is_some(), stamina.left < 1.0, "paid for no roll, or rolled for nothing");
            rolling.0.is_some()
        };
        let dash = crate::protocol::Dash { started_at: 9, dir: way, length: 3.0, left: 2.0, slot: AbilitySlot(0), carry: Vec2::ZERO };
        assert!(rolls(&default(), default(), default()), "no roll from the ground with nothing in the way");
        assert!(!rolls(&rooted, default(), default()), "rolled while rooted");
        assert!(!rolls(&lifted, default(), default()), "rolled while knocked up");
        assert!(!rolls(&default(), Dashing(Some(dash)), default()), "rolled mid-dash");
        assert!(rolls(&default(), default(), Motion { height: 1.0, ..default() }), "no roll in the air");
        // Rolling, then rooted: the roll is over there and then, and it stays where it is.
        let (mut pos, mut motion, mut stamina, mut rolling) = (from, Motion::default(), Stamina::default(), Rolling::default());
        for tick in 5..12 {
            let before = pos;
            pos = move_player(map(), pos, &PlayerInput { roll: if tick == 5 { way } else { Vec2::ZERO }, ..default() }, class, &AttackState::default(), &mut default(), &mut motion, (&mut stamina, &mut rolling), &rooted, &default(), tick);
            assert_eq!(rolling.at(tick).is_some(), tick < 8, "tick {tick}");
            assert_eq!(pos != before, tick < 8, "tick {tick}");
        }
    }

    #[test]
    fn a_roll_into_a_wall_stops_at_it() {
        use crate::config::ROLL_TICKS;
        let (m, class) = (map(), fighter());
        // A wall with a few tiles of open ground east of it: rolled at from out there.
        let wall = m.tiles().find(|(t, tile)| *tile == crate::map::Tile::Wall && (1..=3).all(|n| m.walkable(*t + IVec2::X * n))).unwrap().0;
        let from = Map::center(wall + IVec2::X * 3);
        assert!(from.distance(Map::center(wall)) < roll_length(class), "the roll wouldn't reach the wall");
        let (mut pos, mut motion, mut stamina, mut rolling) = (from, Motion { height: m.height_at(from), ..default() }, Stamina::default(), Rolling::default());
        for tick in 1..=ROLL_TICKS {
            pos = move_player(m, pos, &PlayerInput { roll: if tick == 1 { Vec2::NEG_X } else { Vec2::ZERO }, ..default() }, class, &AttackState::default(), &mut default(), &mut motion, (&mut stamina, &mut rolling), &default(), &default(), tick);
            assert!(m.walkable_at(pos), "rolled into the wall at {pos}");
        }
        assert!(pos.x > Map::center(wall).x && from.x - pos.x > 1.0, "rolled from {from} to {pos}, the wall at {}", Map::center(wall));
        assert!(from.x - pos.x < roll_length(class) - 0.3, "the wall didn't stop it short");
        assert_eq!(motion.along, Vec2::ZERO, "still going into the wall");
    }

    #[test]
    fn a_roll_loses_the_attack_winding_up_and_none_starts_till_it_is_over() {
        use crate::config::ROLL_TICKS;
        let (class, from) = (fighter(), spawns()[0]);
        let (_, windup) = timers(class);
        let way = open_way(from, 8.0);
        let (click, roll) = (10, 10 + windup / 2);
        let over = roll + ROLL_TICKS;
        // Clicked, rolled mid-windup, and the button hammered from then on.
        let run = sprint_ticks(class, from, over + windup + 2, |tick| PlayerInput { aim: way, fire: tick == click || tick > roll, roll: if tick == roll { way.perp() } else { Vec2::ZERO }, ..default() });
        let attack = |tick: u32| run[tick as usize - 1].3;
        assert!(attack(roll - 1).winding_up().is_some(), "not winding up before the roll");
        for tick in roll..over {
            assert!(attack(tick).swing.is_none() && attack(tick).released_at.is_none(), "attacking at tick {tick} of the roll");
        }
        // Lost, not held back: the next starts as the roll is over, and goes off in its own time.
        assert_eq!(attack(over).swing.map(|swing| swing.started_at), Some(over), "no attack once the roll is over");
        assert_eq!(attack(over + windup).released_at, Some(over + windup));
    }

    /// The ticks of `run` (`sprint_ticks`, from tick 1) on which it left the ground in a jump.
    fn takeoffs(run: &[(Vec2, Motion, Stamina, AttackState, Rolling)]) -> Vec<u32> {
        (2..=run.len() as u32).filter(|&tick| run[tick as usize - 1].1.rise > 0.0 && run[tick as usize - 2].1.rise <= 0.0).collect()
    }

    #[test]
    fn a_rolls_burst_is_kept_from_hop_to_hop_with_space_held_and_lost_on_the_ground() {
        use crate::config::{HOP_KEEP, HOP_MOST_SPEED, HOP_WINDOW_TICKS, ROLL_SPEED, ROLL_TICKS};
        let (class, from) = (fighter(), spawns()[0]);
        let top = class.def().move_speed;
        let burst = top * ROLL_SPEED;
        let way = open_way(from, 48.0);
        let speed = |run: &[(Vec2, Motion, Stamina, AttackState, Rolling)], tick: u32| run[tick as usize - 1].1.along.length();
        // A roll along the way it walks, Space held from then on: off the ground with the
        // roll's burst the tick after it starts (a jump ends a roll), and again each time it
        // lands.
        let ticks = 5 * TICK_HZ as u32;
        let hopped = sprint_ticks(class, from, ticks, |tick| PlayerInput { walk: way, roll: if tick == 2 { way } else { Vec2::ZERO }, jump_held: tick >= 2, ..default() });
        let hops = takeoffs(&hopped);
        assert_eq!(hops[0], 3, "not off the ground out of the roll: {hops:?}");
        assert!(hops.len() >= 4, "only {} hops in five seconds", hops.len());
        // Each takeoff costs a little of what it has over a walk, and nothing else does.
        let kept = top + (burst - top) * HOP_KEEP.powi(hops.len() as i32);
        assert!((speed(&hopped, ticks) - kept).abs() < 1e-3, "going {} m/s after {} hops, not {kept}", speed(&hopped, ticks), hops.len());
        assert!(speed(&hopped, ticks) > top + (burst - top) * 0.7, "most of the burst gone in {} hops", hops.len());
        assert!(hopped.iter().all(|(_, motion, ..)| motion.along.length() <= top * HOP_MOST_SPEED.max(ROLL_SPEED) + 1e-3), "faster than a hop goes");
        assert_eq!(hopped.last().unwrap().2.left, 1.0, "hopping kept the stamina from filling, or spent it");
        // The same roll, walking on without Space: a walk again within a few steps.
        let walked = sprint_ticks(class, from, ticks, |tick| PlayerInput { walk: way, roll: if tick == 2 { way } else { Vec2::ZERO }, ..default() });
        let settled = 2 + ROLL_TICKS + HOP_WINDOW_TICKS + TICK_HZ as u32 / 4;
        assert!((speed(&walked, settled) - top).abs() < top * 0.02, "going {} of {top} m/s a moment after the roll", speed(&walked, settled));
        // Space let go mid-chain: the hop it's in is the last, and it's back to a walk a few
        // steps after it lands.
        let let_go = hops[1] + 3;
        let dropped = sprint_ticks(class, from, ticks, |tick| PlayerInput { walk: way, roll: if tick == 2 { way } else { Vec2::ZERO }, jump_held: (2..let_go).contains(&tick), ..default() });
        assert_eq!(takeoffs(&dropped), hops[..2], "jumped on without Space");
        let landed = (let_go..ticks).find(|&tick| dropped[tick as usize - 1].1.height == 0.0).expect("never came down");
        assert!(speed(&dropped, landed) > top * 1.5, "lost its speed in the air: {}", speed(&dropped, landed));
        let settled = landed + HOP_WINDOW_TICKS + TICK_HZ as u32 / 4;
        assert!((speed(&dropped, settled) - top).abs() < top * 0.02, "going {} of {top} m/s a moment after landing", speed(&dropped, settled));
    }

    #[test]
    fn walking_then_hopping_gains_nothing_and_a_sprints_speed_hops_on_without_stamina() {
        use crate::config::{HOP_KEEP, SPRINT_SPEED};
        let (class, from) = (fighter(), spawns()[0]);
        let top = class.def().move_speed;
        let way = open_way(from, 30.0);
        let ticks = 4 * TICK_HZ as u32;
        // Walking with Space held: hop after hop at a walk, no faster and no slower.
        let run = sprint_ticks(class, from, ticks, |tick| PlayerInput { walk: way, jump_held: tick > TICK_HZ as u32, ..default() });
        assert!(takeoffs(&run).len() >= 3, "held for three seconds, jumped {} times", takeoffs(&run).len());
        assert!(run.iter().all(|(_, motion, ..)| motion.along.length() <= top + 1e-3), "hopping sped a walk up");
        assert!((run.last().unwrap().1.along.length() - top).abs() < 1e-3, "hopping slowed a walk down");
        // Sprinting, then Space: the sprint's speed goes on from hop to hop, less a little each
        // takeoff, while the stamina (never sprinting on the ground again) fills back up.
        let run = sprint_ticks(class, from, ticks, |tick| PlayerInput { walk: way, sprint: true, jump_held: tick > TICK_HZ as u32, ..default() });
        let hops = takeoffs(&run);
        let kept = top + top * (SPRINT_SPEED - 1.0) * HOP_KEEP.powi(hops.len() as i32);
        assert!(hops.len() >= 3 && (run.last().unwrap().1.along.length() - kept).abs() < top * 0.01, "going {} m/s after {} hops, not {kept}", run.last().unwrap().1.along.length(), hops.len());
        assert!(run.last().unwrap().2.left > run[TICK_HZ as usize].2.left, "hopping spent stamina");
    }

    #[test]
    fn a_hop_never_goes_past_its_most_however_fast_it_came_or_the_air_is_steered() {
        use crate::config::HOP_MOST_SPEED;
        let (class, from) = (fighter(), spawns()[0]);
        let top = class.def().move_speed;
        let most = top * HOP_MOST_SPEED;
        let way = open_way(from, 40.0);
        let side = way.perp();
        // Thrown along at `going`, Space held, the keys steering it `walk` (by how it's going):
        // how it's going, tick by tick.
        let run = |going: f32, chilled: &Chilled, walk: &dyn Fn(Vec2) -> Vec2| {
            let (mut pos, mut motion) = (from, Motion { along: way * going, height: map().height_at(from), ..default() });
            (1..=3 * TICK_HZ as u32)
                .map(|tick| {
                    let input = PlayerInput { walk: walk(motion.along), jump_held: true, ..default() };
                    pos = move_player(map(), pos, &input, class, &AttackState::default(), &mut Dashing::default(), &mut motion, (&mut default(), &mut default()), chilled, &default(), tick);
                    motion.along
                })
                .collect::<Vec<Vec2>>()
        };
        // Faster than a hop goes: taking off it's down to the most at once.
        let thrown = run(most * 1.5, &default(), &|_| Vec2::ZERO);
        assert!(thrown.iter().all(|v| v.length() <= most + 1e-3), "a hop at {} of {most} m/s", thrown[0].length());
        assert!((thrown[0].length() - most).abs() < 1e-3, "taking off too fast left it {} of {most} m/s", thrown[0].length());
        // The key always square across the way it's going (a strafe's best), which adds to its
        // speed every tick in the air: it gains back what the takeoff cost it, up to the most,
        // and from there only turns.
        let strafed = run(most, &default(), &|going| going.perp());
        let fastest = strafed.iter().map(|v| v.length()).fold(0.0, f32::max);
        assert!(strafed[0].length() < most - 0.1, "the takeoff cost it nothing: the test has no gain to look for");
        assert!((fastest - most).abs() < 1e-3, "strafed up to {fastest} of {most} m/s");
        let aloft = TICK_HZ as usize / 2;
        assert!((strafed[aloft].length() - most).abs() < 1e-3 && strafed[aloft].dot(side).abs() > 1.0, "at its most it no longer turns: {}", strafed[aloft]);
        // Slowed, a hop goes that much less far: its next takeoff brings it down to it.
        let slow = Chill { slow: 0.4, slow_ticks: 10 * TICK_HZ as u32, ..default() };
        let mut chilled = Chilled::default();
        chilled.apply(slow, 0);
        let slowed = run(most, &chilled, &|_| Vec2::ZERO);
        assert!((slowed[0].length() - most * chilled.speed_factor(1)).abs() < 1e-3 && chilled.speed_factor(1) < 1.0, "slowed, it took off at {} of {most} m/s", slowed[0].length());
    }

    #[test]
    fn a_jump_rises_to_its_height_and_lands_and_a_level_shot_passes_under_it() {
        use crate::config::JUMP_HEIGHT;
        let run = walk_ticks(spawns()[0], &[(Vec2::ZERO, 64)], Some(5));
        let height = |i: usize| run[i].1.height;
        assert_eq!(height(3), 0.0);
        assert!(height(4) > 0.0, "didn't leave the ground");
        let top = run.iter().map(|(_, m)| m.height).fold(0.0f32, f32::max);
        assert!((top - JUMP_HEIGHT).abs() < 0.08, "jumped to {top} m");
        let landed = 5 + run[5..].iter().position(|(_, m)| m.height == 0.0 && m.rise == 0.0).unwrap();
        assert!(landed < 40, "took {landed} ticks to land");
        assert!(landed > 20, "landed after only {landed} ticks");
        let proj = Projectile { owner: PeerId::Netcode(1), class: bolter(), origin: Vec2::ZERO, dir: Vec2::X, spawn_tick: 0, ability: None, crit: false, extra: false, climb: 0.0, lift: 0.0 };
        let at = projectile_pos(&proj, 3.0);
        assert!(projectile_hits(&proj, (2.0, 3.0), (at, 0.0, 1.0)).is_some(), "standing, it's hit");
        assert!(projectile_hits(&proj, (2.0, 3.0), (at, SHOT_HEIGHT + 0.5, 1.0)).is_none(), "jumped over it");
    }

    /// Walks the yard toward each of `targets` in turn (jumping when on the ground and stuck
    /// short of it, if `hop`), as far as it gets in `ticks` each: where it ends up, and how high.
    fn climb(from: Vec2, targets: &[Vec2], hop: bool, ticks: u32) -> (Vec2, f32) {
        let yard = crate::map::MapId::Yard.map();
        let (mut pos, mut motion, mut tick, mut was) = (from, Motion::default(), 0u32, from);
        for &target in targets {
            for _ in 0..ticks {
                tick += 1;
                let walk = (target - pos).normalize_or_zero();
                let grounded = motion.height <= yard.floor_at(pos, motion.height) + 1e-3;
                let stuck = pos.distance(was) < 0.01 && pos.distance(target) > 0.3;
                was = pos;
                let input = PlayerInput { walk, jump: hop && grounded && stuck, ..default() };
                pos = move_player(yard, pos, &input, fighter(), &AttackState::default(), &mut Dashing::default(), &mut motion, (&mut default(), &mut default()), &default(), &default(), tick);
            }
        }
        (pos, motion.height)
    }

    #[test]
    fn up_the_crates_onto_a_roof_and_up_it_but_not_through_its_walls() {
        let yard = crate::map::MapId::Yard.map();
        let house = yard.houses.iter().find(|house| house.covers(IVec2::new(13, 3))).unwrap();
        let ridge = yard.height_at(house.center()) + house.ridge();
        // From the lane beside the stack, hopping up it a crate at a time along their middles,
        // onto the eaves and up the roof's slope to the ridge.
        let (from, stack) = crate_stack(yard);
        let top = Map::center(stack[2].0);
        let steps = [Map::center(stack[0].0), Map::center(stack[1].0), top, Vec2::new(top.x, house.lo.y as f32 + 1.0), Vec2::new(top.x, house.center().y)];
        let (at, height) = climb(from, &steps, true, 90);
        assert!(house.covers(Map::tile_of(at)), "never got onto the roof: at {at}, {height} m up");
        let under = yard.floor_at(at, height);
        assert!((under - ridge).abs() < 0.1, "not over the ridge: over {under} m, the ridge at {ridge} m");
        // Out along the ridge and down the slope to the eaves' edge, it's still up on the roof;
        // a step past them, it falls.
        let eaves = house.lo.as_vec2().y - crate::map::House::EAVES;
        let (at, height) = climb(from, &[steps[0], steps[1], steps[2], steps[3], steps[4], Vec2::new(11.5, eaves + 0.3)], true, 90);
        assert!(at.y < house.lo.y as f32 && height > 2.0, "not out on the eaves: at {at}, {height} m up");
        let (_, height) = climb(from, &[steps[0], steps[1], steps[2], steps[3], steps[4], Vec2::new(11.5, eaves - 1.0)], false, 90);
        assert!(height < 1e-3, "never fell off past the eaves: {height} m up");
        // Walking, never jumping, it's kept out of the house and stays on the ground.
        let (at, height) = climb(Vec2::new(12.0, 1.0), &[house.center()], false, 120);
        assert!(!house.covers(Map::tile_of(at)) && at.y < 3.0 - 0.25, "walked into the house: {at}");
        assert_eq!(height, 0.0);
        // Nor jumping at its wall from the ground.
        let (at, _) = climb(Vec2::new(12.0, 1.0), &[house.center()], true, 120);
        assert!(at.y < 3.0 - 0.25, "jumped through the house's wall: {at}");
    }

    #[test]
    fn the_yards_water_is_walked_or_jumped_into_and_waded_across() {
        use crate::map::Tile;
        let yard = crate::map::MapId::Yard.map();
        // Its ground dips under its water alone, not its bridges, its ford or its banks.
        for (t, tile) in yard.tiles() {
            let under = yard.height_at(Map::center(t));
            assert_eq!(tile == Tile::Water, under < 0.0, "{tile:?} at {t} is {under} m high");
        }
        // A row across the stream with open level ground either side of it.
        let row = (-50..50)
            .find(|&y| {
                (17..=24).all(|x| {
                    let t = IVec2::new(x, y);
                    let water = (20..22).contains(&x);
                    (yard.get(t) == Tile::Water) == water && (water || (yard.walkable(t) && yard.height_at(Map::center(t)) == 0.0))
                }) && [(17.5, 19.5), (22.5, 24.5)].iter().all(|&(a, b)| yard.line_walkable(Vec2::new(a, y as f32 + 0.5), Vec2::new(b, y as f32 + 0.5)))
            })
            .expect("a crossing of the stream");
        let (west, east) = (Vec2::new(17.5, row as f32 + 0.5), Vec2::new(24.5, row as f32 + 0.5));
        for jumping in [false, true] {
            let (at, height) = climb(west, &[east], jumping, 200);
            assert!(at.distance(east) < 0.3 && height == 0.0, "never got across (jumping: {jumping}): at {at}, {height} m high");
        }
    }

    /// The yard's crate stack, lowest first (tile, how many high), and where on the lane beside
    /// it a climb up it starts.
    fn crate_stack(yard: &Map) -> (Vec2, Vec<(IVec2, u8)>) {
        let mut stack = yard.crates.clone();
        stack.sort_by_key(|&(_, high)| high);
        (Map::center(stack[0].0) - Vec2::Y * 1.3, stack)
    }

    #[test]
    fn the_crates_are_hopped_up_one_at_a_time_along_their_middles() {
        use crate::map::CRATE;
        let yard = crate::map::MapId::Yard.map();
        let (from, stack) = crate_stack(yard);
        let steps: Vec<Vec2> = stack.iter().map(|&(t, _)| Map::center(t)).collect();
        for k in 1..=stack.len() {
            let (t, high) = stack[k - 1];
            let (at, height) = climb(from, &steps[..k], true, 90);
            assert!(at.distance(Map::center(t)) < 0.3, "never got to the middle of the crates at {t}: at {at}");
            assert!((height - CRATE * high as f32).abs() < 1e-3, "not standing on the {high} crates at {t}: {height} m up");
        }
        // Not two at once: from the ground, a jump at the second stack doesn't get up it.
        let (at, height) = climb(steps[1] - Vec2::Y * 1.3, &[steps[1]], true, 90);
        assert!(height < CRATE + 1e-3 && at.distance(steps[1]) > 0.5, "jumped straight up two crates: at {at}, {height} m up");
    }

    /// Walks the yard from `from` toward `target` for `ticks`, never jumping: where it is and how
    /// it's moving after each tick.
    fn walk_yard(from: Vec2, keys: &[(Vec2, u32)]) -> Vec<(Vec2, Motion)> {
        let yard = crate::map::MapId::Yard.map();
        let (mut pos, mut motion, mut tick, mut out) = (from, Motion::default(), 0u32, Vec::new());
        for &(walk, ticks) in keys {
            for _ in 0..ticks {
                tick += 1;
                let input = PlayerInput { walk, ..default() };
                pos = move_player(yard, pos, &input, fighter(), &AttackState::default(), &mut Dashing::default(), &mut motion, (&mut default(), &mut default()), &default(), &default(), tick);
                out.push((pos, motion));
            }
        }
        out
    }

    #[test]
    fn walking_turns_and_stops_without_skating() {
        let top = fighter().def().move_speed;
        // Down the open lane west of the village, then turning north.
        let from = Vec2::new(-34.5, -0.5);
        let ticks = TICK_HZ as u32;
        let run = walk_yard(from, &[(Vec2::X, ticks), (Vec2::Y, ticks)]);
        assert!((run[ticks as usize - 1].1.along.x - top).abs() < top * 0.02, "not running east at full speed");
        // A quarter of a second after turning, nearly nothing of the old way is left, and it's
        // well on its way the new one.
        let turned = run[(ticks + ticks / 4) as usize].1.along;
        assert!(turned.x.abs() < top * 0.1, "still skating east at {} m/s a quarter of a second after turning", turned.x);
        assert!(turned.y > top * 0.9, "only going north at {} m/s", turned.y);
        // Let go, it slides only a little, and comes to rest within a quarter of a second.
        let stop = walk_yard(from, &[(Vec2::X, ticks), (Vec2::ZERO, ticks)]);
        let slid = stop.last().unwrap().0.x - stop[ticks as usize - 1].0.x;
        assert!(slid > 0.02 && slid < 0.4, "slid {slid} m to a stop");
        assert_eq!(stop[(ticks + ticks / 4) as usize].1.along, Vec2::ZERO, "still sliding a quarter of a second after letting go");
    }

    #[test]
    fn holding_jump_jumps_again_each_time_it_lands_and_never_in_the_air() {
        let yard = crate::map::MapId::Yard.map();
        let (mut pos, mut motion, mut takeoffs) = (Vec2::new(-34.5, -0.5), Motion::default(), 0);
        for tick in 1..=4 * TICK_HZ as u32 {
            let before = motion;
            let grounded = before.height <= yard.floor_at(pos, before.height) + 1e-3;
            pos = move_player(yard, pos, &PlayerInput { jump: true, ..default() }, fighter(), &AttackState::default(), &mut Dashing::default(), &mut motion, (&mut default(), &mut default()), &default(), &default(), tick);
            // A jump's kick: going up, from standing or falling (landing only stops the fall).
            if motion.rise > 0.0 && before.rise <= 0.0 {
                assert!(grounded, "jumped in the air on tick {tick}, {} m up", before.height);
                takeoffs += 1;
            }
        }
        assert!(takeoffs >= 3, "held for four seconds, jumped {takeoffs} times");
    }

    #[test]
    fn a_key_held_sideways_through_a_run_of_jumps_hardly_turns_a_fast_run() {
        use crate::config::HOP_KEEP;
        let from = spawns()[0];
        let way = open_way(from, 25.0);
        // A fast run, as fast as a hop may be.
        let top = fighter().def().move_speed;
        let (side, going) = (way.perp(), top * 1.8);
        let (mut pos, mut motion, mut takeoffs) = (from, Motion { along: way * going, height: map().height_at(from), ..default() }, 0);
        for tick in 1..=2 * TICK_HZ as u32 {
            let input = PlayerInput { walk: side, jump_held: true, ..default() };
            let rising = motion.rise > 0.0;
            pos = move_player(map(), pos, &input, fighter(), &AttackState::default(), &mut Dashing::default(), &mut motion, (&mut default(), &mut default()), &default(), &default(), tick);
            takeoffs += i32::from(motion.rise > 0.0 && !rising);
        }
        let (across, on) = (motion.along.dot(side), motion.along.dot(way));
        assert!(across <= crate::config::AIR_CONTROL_SPEED + 1e-3, "turned aside {across} m/s by the key alone");
        // Its run is what its hops leave of it (`HOP_KEEP`), no less for the key.
        let kept = top + (going - top) * HOP_KEEP.powi(takeoffs);
        assert!(takeoffs >= 2 && on > kept - 0.1, "lost its run ({on} m/s of the {kept} its {takeoffs} hops leave it)");
    }

    /// Coming at a terrace's face at a slant, sliding along it, or round its corner, no part of
    /// the body's square gets over it, as walking straight at it doesn't.
    #[test]
    fn walking_at_a_terraces_face_at_a_slant_keeps_the_body_out_of_it() {
        use crate::map::{CLIMB, NAV_RADIUS};
        let yard = crate::map::MapId::Yard.map();
        // The upper village's south face is at y = 10, sheer, between its stairs; it turns north
        // at its west end, x = -22.
        for (from, to) in [(Vec2::new(-17.5, 7.5), Vec2::new(-12.5, 12.5)), (Vec2::new(-20.5, 9.0), Vec2::new(-13.5, 10.5)), (Vec2::new(-14.0, 7.5), Vec2::new(-20.0, 12.0))] {
            let walk = (to - from).normalize();
            for (tick, (at, motion)) in walk_yard(from, &[(walk, 3 * TICK_HZ as u32)]).into_iter().enumerate() {
                assert_eq!(motion.height, 0.0, "{from} -> {to}: got up the face");
                // All over the body's square, finer than the walk looks.
                for i in 0..=8 {
                    for j in 0..=8 {
                        let o = (Vec2::new(i as f32, j as f32) / 4.0 - Vec2::ONE) * NAV_RADIUS;
                        let over = yard.height_at(at + o) - motion.height;
                        assert!(over <= CLIMB * o.length() + 1e-3, "{from} -> {to}: on tick {tick} at {at}, the body's edge at {} is over the face, {over} m up", at + o);
                    }
                }
            }
        }
    }

    #[test]
    fn walking_into_a_terraces_face_stops_with_the_body_at_it_not_in_it() {
        // The upper village's south face is at y = 10, sheer.
        let (at, height) = climb(Vec2::new(-17.5, 7.5), &[Vec2::new(-17.5, 12.0)], false, 120);
        assert_eq!(height, 0.0, "got up the face");
        assert!(at.y < 10.0 - 0.25 && at.y > 10.0 - 0.4, "stopped at {at}, not with its edge at the face");
    }

    #[test]
    fn a_fence_stops_a_walk_and_a_jump_clears_it() {
        // The fence down the west house's west side, at x = -18.
        let (at, _) = climb(Vec2::new(-20.0, 5.0), &[Vec2::new(-17.5, 5.0)], false, 120);
        assert!(at.x < -18.3, "walked through the fence: {at}");
        let (at, _) = climb(Vec2::new(-20.0, 5.0), &[Vec2::new(-17.5, 5.0)], true, 120);
        assert!(at.x > -18.0, "didn't jump the fence: {at}");
    }

    #[test]
    fn a_fence_is_stood_on_and_eaves_are_walked_under() {
        let yard = crate::map::MapId::Yard.map();
        // Hopping up onto the fence down the west house's west side, and stopping on its rail.
        let (at, height) = climb(Vec2::new(-20.0, 5.0), &[Vec2::new(-18.0, 5.0)], true, 120);
        let under = yard.floor_at(at, height);
        assert!((under - crate::map::FENCE_TOP).abs() < 0.05, "not up on the fence: over {under} m at {at}");
        // Along the west house's south wall, under its eaves, never touching them.
        let (at, height) = climb(Vec2::new(-16.5, 2.75), &[Vec2::new(-12.5, 2.75)], false, 120);
        assert!(at.x > -13.0 && height == 0.0, "the eaves stopped it: {at}, {height} m up");
    }

    #[test]
    fn a_shot_over_the_top_of_a_wall_clears_it() {
        let wall = lone_ruin();
        let at = Map::center(wall);
        let top = map().height_at(at) + map().ruin_at(wall).unwrap().top();
        // From a few meters short of it: level, it's stopped there; aimed up enough to be over
        // its top by the time it's there, it isn't, and flies on past it.
        let short = 3.0;
        let over = (top + 0.1 - SHOT_HEIGHT - map().height_at(at - Vec2::X * short)) / (short - 0.5);
        for (climb, stopped) in [(0.0, true), (over, false)] {
            let proj = Projectile { owner: PeerId::Netcode(1), class: bolter(), origin: at - Vec2::X * short, dir: Vec2::X, spawn_tick: 5, ability: None, crit: false, extra: false, climb, lift: map().height_at(at - Vec2::X * short) };
            let past = (5..100).find(|&tick| projectile_pos(&proj, tick as TickTime).x > at.x + 1.0).unwrap();
            let expired = (5..=past).any(|tick| projectile_expired(map(), projectile_pos(&proj, tick as TickTime), &proj, tick));
            assert_eq!(expired, stopped, "climbing {climb} per meter");
        }
    }

    #[test]
    fn a_shot_flies_over_a_crate_and_into_a_roof() {
        let yard = crate::map::MapId::Yard.map();
        let shot = |origin: Vec2, dir: Vec2, lift: f32, climb: f32| Projectile { owner: PeerId::Netcode(1), class: bolter(), origin, dir, spawn_tick: 0, ability: None, crit: false, extra: false, climb, lift };
        let stopped_by = |proj: &Projectile, ticks: u32| (0..ticks).find(|&tick| projectile_expired(yard, projectile_pos(proj, tick as TickTime), proj, tick)).map(|tick| projectile_pos(proj, tick as TickTime));
        // North over the lowest crate from the ground: shots fly over a crate.
        let (t, _) = *yard.crates.iter().find(|&&(_, high)| high == 1).unwrap();
        let level = shot(Vec2::new(Map::center(t).x, -1.0), Vec2::Y, 0.0, 0.0);
        let past = (4.0 / (bolter().def().shot(None).unwrap().speed * TICK_DT)).ceil() as u32;
        assert_eq!(stopped_by(&level, past), None, "a level shot stopped over a crate");
        // From up on the crate's top, a shot leaves it (it isn't stopped in the crate under it).
        let off_the_top = shot(Map::center(t), Vec2::NEG_Y, crate::map::CRATE, 0.0);
        assert_eq!(stopped_by(&off_the_top, past), None, "a shot off the crate's top stopped in it");
        // Into a house's roof over its walls' top, it stops there, in the roof.
        let house = yard.houses[0];
        let g = yard.height_at(house.center());
        let side = if house.long_x() { Vec2::NEG_Y } else { Vec2::NEG_X };
        let from = house.center() + side * (house.size().min_element() / 2.0 + 3.0);
        let into = shot(from, -side, g + crate::map::House::WALLS + 0.3 - SHOT_HEIGHT, 0.0);
        let at = stopped_by(&into, 100).expect("flew through the roof");
        assert!((house.center() - at).abs().cmple(house.size() / 2.0 + Vec2::splat(0.6)).all(), "stopped at {at}, not at the roof");
    }

    #[test]
    fn a_players_shot_starts_on_the_crosshairs_line_and_a_throw_falls_away_past_its_range() {
        let (dir, climb, feet) = (Vec2::new(0.6, 0.8), -0.05, 0.0);
        let right = Vec2::new(dir.y, -dir.x);
        // Somewhere with room over the right shoulder.
        let pos = (-40..40)
            .flat_map(|x| (-40..40).map(move |y| Vec2::new(x as f32 + 0.5, y as f32 + 0.5)))
            .find(|&p| !map().get(Map::tile_of(p)).blocks_shots() && map().height_at(p) == feet && shoulder_room(map(), p, right, feet) == ACTION_SHOULDER)
            .unwrap();
        for aside in [ACTION_SHOULDER, 0.0] {
            // The crosshair's line: through the point the camera turns about, along the aim. How
            // far to its right a point is, and how far above the line it is there.
            let line = |p: Vec2, height: f32| ((p - pos).dot(right) - aside, height - (feet + ACTION_LOOK_HEIGHT + climb * (p - pos).dot(dir)));
            for class in [bolter(), thrower()] {
                let shot = class.def().shot(None).unwrap();
                let fired = Projectile { owner: PeerId::Netcode(1), class, origin: shot_spawn(pos, dir, shot.radius), dir, spawn_tick: 0, ability: None, crit: false, extra: false, climb, lift: feet };
                let fired = onto_sight(map(), fired, pos, aside, feet);
                let off = |tick: TickTime| line(projectile_pos(&fired, tick), projectile_height(&fired, tick));
                // On the line where it starts, and never off to the side of it.
                let (across, above) = off(-1.0);
                assert!(across.abs() < 1e-4 && above.abs() < 1e-4, "{class:?} starts {across} m to the right of the line, {above} m above it");
                // Its first few seconds (an uncapped one flies on as far as it's aimed).
                for tick in 0..TICK_HZ as u32 * 3 {
                    let flown = projectile_flown(&fired, tick as TickTime);
                    let (across, above) = off(tick as TickTime);
                    assert!(across.abs() < 1e-4, "{class:?} {across} m off to the side at {flown} m");
                    // Along it; a throw out to its range, then dropping away under it.
                    let expected = if shot.falls { -0.5 * GRAVITY * ((flown - shot.range).max(0.0) / shot.speed).powi(2) } else { 0.0 };
                    assert!((above - expected).abs() < 1e-3, "{class:?} {above} m over the line at {flown} m, not {expected} m");
                }
            }
        }
    }

    #[test]
    fn thrown_projectile_drops_past_its_range_and_lands() {
        // Thrown along a long clear run, so it comes down on the ground and not on a wall.
        let (origin, dir) = [Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y]
            .into_iter()
            .flat_map(|dir| (-80..80).flat_map(move |x| (-80..80).map(move |y| (Vec2::new(x as f32 + 0.5, y as f32 + 0.5), dir))))
            .find(|&(o, dir)| (0..50).all(|d| !map().get(Map::tile_of(o + dir * d as f32)).blocks_shots()))
            .expect("a long clear run");
        let thrown = |climb| Projectile { owner: PeerId::Netcode(1), class: thrower(), origin, dir, spawn_tick: 0, ability: None, crit: false, extra: false, climb, lift: 0.0 };
        let shot = thrower().def().shot(None).unwrap();
        let lands = |proj: &Projectile| {
            let down = (0..400).find(|&tick| projectile_expired(map(), projectile_pos(proj, tick as TickTime), proj, tick)).unwrap();
            let at = projectile_pos(proj, down as TickTime);
            assert!(!map().get(Map::tile_of(at)).blocks_shots(), "stopped by a wall at {at}, not the ground");
            assert!(projectile_height(proj, down as TickTime) < 0.0, "ended on the ground");
            (at - origin).dot(dir)
        };
        // Thrown level: level out to its range, then nosing down, down where a thing falling from
        // the hand's height at its speed past there lands (within the tick it lands in).
        let level = thrown(0.0);
        let past_range = (shot.range / shot.speed * TICK_HZ as f32).ceil() as TickTime;
        assert!(projectile_height(&level, past_range - 2.0) == SHOT_HEIGHT && projectile_pitch(&level, past_range + 1.0) < 0.0);
        let expected = shot.range + shot.speed * (2.0 * SHOT_HEIGHT / GRAVITY).sqrt();
        let landed = lands(&level);
        assert!(landed >= expected && landed < expected + shot.speed * TICK_DT, "landed at {landed} m, expected {expected} m");
        // Thrown upward it flies past its range before coming down, and isn't spent there.
        let lobbed = thrown(0.005);
        let range_tick = (shot.range / shot.speed * TICK_HZ as f32).ceil() as u32;
        assert!(!projectile_expired(map(), projectile_pos(&lobbed, range_tick as TickTime), &lobbed, range_tick));
        assert!(lands(&lobbed) > landed, "a lob carries farther");
    }

    /// The first ability slot, on key 1.
    const ONE: AbilitySlot = AbilitySlot(0);

    /// `class`'s first ability.
    fn first(class: ClassId) -> &'static AbilityDef {
        class.def().ability(ONE).unwrap()
    }

    /// The first class whose first ability is a prime / a dash.
    fn primer() -> ClassId {
        ClassId::playable().find(|c| matches!(first(*c).kind, AbilityKind::Prime(_))).unwrap()
    }
    fn dasher() -> ClassId {
        ClassId::all().find(|c| matches!(first(*c).kind, AbilityKind::Dash(_))).unwrap()
    }
    fn dash_def() -> DashDef {
        let AbilityKind::Dash(dash) = first(dasher()).kind else { unreachable!() };
        dash
    }

    /// The first ability pressed toward `aim`, the cursor far off along it (a dash goes its
    /// full distance).
    fn press_first(aim: Vec2) -> PlayerInput {
        press(ONE, aim * 100.0)
    }

    /// The ability in `slot` pressed, aimed `aim`.
    fn press(slot: AbilitySlot, aim: Vec2) -> PlayerInput {
        let mut input = PlayerInput::default();
        input.order_cast(slot, aim);
        input
    }

    /// A fighter's abilities: their cooldowns and its dash.
    #[derive(Clone, Copy, Default)]
    struct Kit {
        cooldowns: Cooldowns,
        dashing: Dashing,
    }

    /// One tick of `class`'s abilities at `pos` (`abilities::step`), on a copy of `kit`: the
    /// first thing cast, if anything was.
    fn step_kit(tick: u32, class: ClassId, pos: Vec2, input: &PlayerInput, chilled: &Chilled, mut kit: Kit) -> (Kit, Option<Cast>) {
        let cast = abilities::step(tick, PeerId::Netcode(1), class, pos, input, chilled, &mut kit.cooldowns, &mut kit.dashing);
        (kit, cast.into_iter().next())
    }

    #[test]
    fn a_dash_goes_until_the_body_reaches_the_cursor_within_its_least_and_most() {
        let class = dasher();
        let DashDef { distance, min_distance: Some(min), .. } = dash_def() else { panic!("the dash has no least distance") };
        let dash_to = |cursor: f32| {
            let input = press(ONE, Vec2::X * cursor);
            step_kit(10, class, Vec2::ZERO, &input, &default(), default()).0.dashing.0.unwrap().left
        };
        let between = (min + distance) / 2.0;
        assert!((dash_to(between + PLAYER_RADIUS) - between).abs() < 1e-4, "the body didn't stop at the cursor");
        assert!((dash_to(min * 0.2) - min).abs() < 1e-4, "shorter than its least");
        assert!((dash_to(distance * 3.0) - distance).abs() < 1e-4, "further than its most");
    }

    #[test]
    fn with_no_cooldown_an_ability_still_waits_for_the_global_cooldown() {
        let class = dasher();
        assert!(first(class).global_cooldown);
        let free = Kit { cooldowns: Cooldowns { free: true, ..default() }, ..default() };
        let (state, thrown) = step_kit(10, class, Vec2::ZERO, &press_first(Vec2::X), &default(), free);
        assert!(thrown.is_some());
        let again = |tick| step_kit(tick, class, Vec2::ZERO, &press_first(Vec2::X), &default(), state).1;
        let global = common().global_cooldown_ticks;
        assert!(again(10 + global - 1).is_none(), "used again during the global cooldown");
        assert!(again(10 + global).is_some(), "its own cooldown should be none");
    }

    #[test]
    fn an_empty_slot_or_a_missing_aim_casts_nothing() {
        let class = dasher();
        let empty = AbilitySlot(class.def().abilities.len() as u8);
        assert!(step_kit(10, class, Vec2::ZERO, &press(empty, Vec2::X), &default(), default()).1.is_none(), "cast from an empty slot");
        assert!(step_kit(10, class, Vec2::ZERO, &press_first(Vec2::ZERO), &default(), default()).1.is_none(), "cast without an aim");
    }

    #[test]
    fn abilities_pressed_together_are_all_tried_in_order() {
        let mut input = press(ONE, Vec2::X);
        input.order_cast(AbilitySlot(1), Vec2::Y);
        input.order_cast(ONE, -Vec2::X);
        let orders: Vec<_> = input.casts().collect();
        assert_eq!(orders, [CastOrder { slot: ONE, aim: -Vec2::X }, CastOrder { slot: AbilitySlot(1), aim: Vec2::Y }], "pressed again, the first ability kept its place and took the new aim");
        // A press the class has no ability for doesn't keep the one before it from going off.
        let class = primer();
        let mut both = press(AbilitySlot(class.def().abilities.len() as u8), Vec2::X);
        both.order_cast(ONE, Vec2::X);
        assert!(matches!(step_kit(10, class, Vec2::ZERO, &both, &default(), default()).1, Some(Cast::Prime { .. })), "the first ability lost to a later press");
    }

    #[test]
    fn a_prime_needs_no_aim_and_readies_one_quicker_attack() {
        let class = primer();
        let Some(Cast::Prime { slot, prime }) = step_kit(10, class, Vec2::ZERO, &press_first(Vec2::ZERO), &default(), default()).1 else {
            panic!("no prime the tick the ability is pressed")
        };
        let attack = &class.def().attack;
        let fire = aim(Vec2::X, true);
        let primed = AttackState { primed: Some((slot, prime.attack_speed)), ..default() };
        let plain = start_attack(20, class, &fire, AttackState::default()).swing.unwrap();
        let state = start_attack(20, class, &fire, primed);
        let swing = state.swing.unwrap();
        assert!(swing.primed && swing.windup_ticks(attack) < plain.windup_ticks(attack), "not quicker");
        // Lost to a knock-up, it stays ready; gone off, it's used up.
        assert_eq!(interrupt_attack(state).primed, primed.primed);
        let (gone, released) = release_attack(swing.releases_at(attack), PeerId::Netcode(1), class, Vec2::ZERO, false, state);
        assert!(released.is_some() && gone.primed.is_none(), "still primed after it went off");
    }

    /// A dash from `from` toward `dir` run to its end: where it ended, and how many ticks it moved.
    fn dash_run(from: Vec2, dir: Vec2, chilled: &Chilled, hasted: &Hasted) -> (Vec2, u32) {
        let (end, took, _) = dash_run_going(from, dir, chilled, hasted, Vec2::ZERO, Vec2::ZERO);
        (end, took)
    }

    /// `dash_run`, setting out already going `along` (m/s), the walking keys held toward `walk`
    /// all the while; and the motion it came out of it with.
    fn dash_run_going(from: Vec2, dir: Vec2, chilled: &Chilled, hasted: &Hasted, along: Vec2, walk: Vec2) -> (Vec2, u32, Motion) {
        let class = dasher();
        let (mut state, _) = step_kit(1, class, from, &press_first(dir), chilled, default());
        let (mut pos, mut tick) = (from, 1);
        let mut motion = Motion { along, height: map().height_at(from), ..default() };
        while state.dashing.0.is_some() {
            tick += 1;
            assert!(tick < 1000, "the dash never ended");
            pos = move_player(map(), pos, &PlayerInput { walk, ..default() }, class, &AttackState::default(), &mut state.dashing, &mut motion, (&mut default(), &mut default()), chilled, hasted, tick);
            assert!(map().walkable_at(pos), "dashed into a wall at {pos}");
            state = step_kit(tick, class, pos, &PlayerInput::default(), chilled, state).0;
        }
        (pos, tick - 1, motion)
    }

    #[test]
    fn a_dash_out_of_a_run_carries_the_run_on_and_comes_out_faster() {
        let distance = dash_def().distance;
        let going = 10.0;
        let (from, dir) = dash_starts()
            .find(|&(from, dir)| dash_run_going(from, dir, &default(), &default(), dir * going, Vec2::ZERO).0.distance(from) > distance + 0.5)
            .expect("no open dash carried its run on past its own distance");
        let (_, _, motion) = dash_run_going(from, dir, &default(), &default(), dir * going, Vec2::ZERO);
        assert!(motion.along.dot(dir) > going, "came out of it no faster than it went in ({})", motion.along);
        // Held forward through it, the keys don't slow it either.
        let (_, _, held) = dash_run_going(from, dir, &default(), &default(), dir * going, dir);
        assert!(held.along.dot(dir) > going, "holding forward slowed it ({})", held.along);
    }

    #[test]
    fn a_dash_strafes_off_its_line_with_a_key_held_sideways() {
        let distance = dash_def().distance;
        let (from, dir) = dash_starts()
            .find(|&(from, dir)| (dash_run(from, dir, &default(), &default()).0.distance(from) - distance).abs() < 1e-3 && {
                let (end, _, _) = dash_run_going(from, dir, &default(), &default(), Vec2::ZERO, dir.perp());
                (end - from).perp_dot(dir).abs() > 0.5
            })
            .expect("no open dash strafed off its line");
        let (end, _, motion) = dash_run_going(from, dir, &default(), &default(), Vec2::ZERO, dir.perp());
        assert!((end - from).dot(dir) > distance - 1e-3, "strafing cut the dash short");
        assert!(motion.along.dot(dir.perp()) > 0.0, "came out of it not going the way it strafed");
    }

    /// Every way out of every spawn point.
    fn dash_starts() -> impl Iterator<Item = (Vec2, Vec2)> {
        spawns().iter().copied().flat_map(|from| (0..8).map(move |i| (from, Vec2::from_angle(i as f32 * std::f32::consts::FRAC_PI_4))))
    }

    #[test]
    fn dashes_cover_their_distance_and_never_end_up_in_a_wall() {
        let distance = dash_def().distance;
        let mut longest: f32 = 0.0;
        for (from, dir) in dash_starts() {
            let (to, _) = dash_run(from, dir, &default(), &default());
            assert!(from.distance(to) <= distance + 1e-3, "dashed too far");
            longest = longest.max(from.distance(to));
        }
        assert!((longest - distance).abs() < 1e-3, "no open dash went its full distance ({longest})");
    }

    #[test]
    fn a_dash_whose_pace_changes_partway_still_ends_its_whole_length_on() {
        let def = dash_def();
        let (from, dir) = dash_starts().find(|&(from, dir)| (dash_run(from, dir, &default(), &default()).0.distance(from) - def.distance).abs() < 1e-3).unwrap();
        // Slowed setting out, the slow running out halfway (and the other way round: hasted).
        for (first, then) in [(0.5, 1.0), (1.5, 1.0), (1.0, 0.5)] {
            let mut dash = def.start(AbilitySlot(0), dir, dir * 100.0, 0);
            let (mut pos, mut ticks) = (from, 0);
            while !dash.over() {
                ticks += 1;
                assert!(ticks < 1000, "the dash never ended ({first} then {then})");
                let pace = def.pace() * if dash.left > dash.length / 2.0 { first } else { then };
                pos = dash.step(map(), pos, pace, map().height_at(from));
            }
            assert!((pos.distance(from) - def.distance).abs() < 1e-3, "went {} not its length", pos.distance(from));
        }
    }

    #[test]
    fn a_slow_or_a_haste_changes_how_fast_a_dash_goes_not_how_far() {
        let DashDef { distance, ticks, .. } = dash_def();
        let (from, dir) = dash_starts()
            .find(|&(from, dir)| (dash_run(from, dir, &default(), &default()).0.distance(from) - distance).abs() < 1e-3)
            .unwrap();
        let mut slowed = Chilled::default();
        slowed.apply(chiller().def().attack.chill, 0);
        let mut hasted = Hasted::default();
        hasted.start(0);
        let (end, took) = dash_run(from, dir, &default(), &default());
        assert_eq!(took, ticks);
        let (slowed_end, slowed_took) = dash_run(from, dir, &slowed, &default());
        let (hasted_end, hasted_took) = dash_run(from, dir, &default(), &hasted);
        assert!(slowed_end.distance(end) < 1e-3 && hasted_end.distance(end) < 1e-3, "went a different distance");
        assert!(slowed_took > ticks && hasted_took < ticks, "went at the same pace ({slowed_took}, {hasted_took})");
    }

    #[test]
    fn a_dash_mid_windup_moves_you_and_the_attack_still_goes_off() {
        let class = dasher();
        let from = spawns()[0];
        let (_, winding) = attack_ticks(class, &[10], 10, 10);
        let (kit, _) = step_kit(11, class, from, &press_first(Vec2::Y), &default(), default());
        assert!(kit.dashing.0.is_some(), "no dash mid-windup");
        let moved = move_player(map(), from, &PlayerInput::default(), class, &winding, &mut { kit.dashing }, &mut Motion::default(), (&mut default(), &mut default()), &default(), &default(), 11);
        assert_ne!(moved, from, "the dash didn't move you mid-windup");
        let (_, windup) = timers(class);
        let (released, _) = (11..=10 + windup).fold((None, winding), |(released, state), tick| {
            let (next, attack) = step_attack(tick, PeerId::Netcode(1), class, moved, &PlayerInput::default(), state);
            (released.or(attack.map(|_| tick)), next)
        });
        assert_eq!(released, Some(10 + windup), "the dash cancelled the attack");
    }

    /// The first class whose auto-attack chills / whose first ability is a nova.
    fn chiller() -> ClassId {
        ClassId::all().find(|c| !c.def().attack.chill.is_none()).unwrap()
    }
    fn novaer() -> ClassId {
        ClassId::all().find(|c| matches!(first(*c).kind, AbilityKind::Nova(_))).unwrap()
    }

    #[test]
    fn a_slow_starts_the_tick_after_the_hit_and_wears_off() {
        let chill = chiller().def().attack.chill;
        let mut chilled = Chilled::default();
        chilled.apply(chill, 100);
        assert_eq!(chilled.speed_factor(100), 1.0, "slowed on the tick of the hit");
        assert_eq!(chilled.speed_factor(101), 1.0 - chill.slow);
        assert_eq!(chilled.speed_factor(100 + chill.slow_ticks), 1.0 - chill.slow);
        assert_eq!(chilled.speed_factor(101 + chill.slow_ticks), 1.0, "still slowed after it wore off");

        // Slowed, a step covers that much less ground.
        let from = spawns()[0];
        let walk = walk_to(Map::tile_of(from) + IVec2::new(0, 3));
        let (attack, ability) = (AttackState::default(), Dashing::default());
        let step = |chilled: &Chilled| move_player(map(), from, &walk, chiller(), &attack, &mut { ability }, &mut Motion::default(), (&mut default(), &mut default()), chilled, &default(), 101).distance(from);
        assert!((step(&chilled) - step(&Chilled::default()) * (1.0 - chill.slow)).abs() < 1e-5);

        // A weaker slow that lasts longer is kept beside it: the stronger one is what slows
        // while both run, each for its own time, and the weaker is what's left after.
        let mut both = chilled;
        let weaker = Chill { slow: chill.slow / 2.0, slow_ticks: chill.slow_ticks + 1000, root_ticks: 0, lift_ticks: 0 };
        both.apply(weaker, 110);
        assert_eq!(both.speed_factor(111), 1.0 - chill.slow, "the stronger of the two");
        assert_eq!(both.speed_factor(101 + chill.slow_ticks), 1.0 - weaker.slow, "the weaker, once the stronger is up");
        assert_eq!(both.speed_factor(111 + weaker.slow_ticks), 1.0, "and then none");
        // A stronger one for a short while on top of a weaker long one lasts its own time, not theirs.
        let mut short = Chilled::default();
        short.apply(weaker, 100);
        short.apply(Chill { slow: chill.slow, slow_ticks: 10, root_ticks: 0, lift_ticks: 0 }, 100);
        assert_eq!((short.speed_factor(105), short.speed_factor(111)), (1.0 - chill.slow, 1.0 - weaker.slow));
        // The same one again renews it, in its own place.
        let mut again = chilled;
        again.apply(chill, 110);
        let renewed: Vec<_> = again.slows.iter().filter(|slow| slow.by > 0.0).collect();
        assert_eq!(renewed.len(), 1);
        assert_eq!(renewed[0].span, crate::protocol::Span { from: 111, until: 111 + chill.slow_ticks });
        // More at once than there are places for: the strongest are the ones kept.
        let mut many = Chilled::default();
        for n in 1..=crate::protocol::SLOWS as u32 + 2 {
            many.apply(Chill { slow: 0.1 * n as f32, slow_ticks: 100, root_ticks: 0, lift_ticks: 0 }, 100);
        }
        assert!((many.speed_factor(101) - (1.0 - 0.1 * (crate::protocol::SLOWS as f32 + 2.0))).abs() < 1e-6);
        // With no place left, one another outdoes (as strong and as long) goes before a weaker
        // one that outlasts them all, so that one still slows once the rest are up.
        let mut full = Chilled::default();
        full.apply(Chill { slow: 0.1, slow_ticks: 1000, root_ticks: 0, lift_ticks: 0 }, 100);
        for n in 2..=crate::protocol::SLOWS as u32 + 1 {
            full.apply(Chill { slow: 0.1 * n as f32, slow_ticks: 100, root_ticks: 0, lift_ticks: 0 }, 100);
        }
        assert!((full.speed_factor(500) - 0.9).abs() < 1e-6, "the lasting weak slow was dropped");
    }

    #[test]
    fn a_haste_doubles_walking_from_the_tick_after_and_wears_off() {
        let mut hasted = Hasted::default();
        hasted.start(100);
        let from = spawns()[0];
        let walk = walk_to(Map::tile_of(from) + IVec2::new(0, 3));
        let class = dasher();
        let (attack, idle, warm) = (AttackState::default(), Dashing::default(), Chilled::default());
        let step = |tick| move_player(map(), from, &walk, class, &attack, &mut { idle }, &mut Motion::default(), (&mut default(), &mut default()), &warm, &hasted, tick).distance(from);
        let normal = class.def().move_speed * TICK_DT;
        assert!((step(100) - normal).abs() < 1e-5, "hasted on the tick it was taken");
        assert!((step(101) - normal * HASTE_FACTOR).abs() < 1e-5);
        assert!((step(100 + HASTE_TICKS) - normal * HASTE_FACTOR).abs() < 1e-5);
        assert!((step(101 + HASTE_TICKS) - normal).abs() < 1e-5, "still hasted after it wore off");
        // Dashes are sped up just as much: over in as many fewer ticks.
        let mut early = Hasted::default();
        early.start(0);
        let (normal, quick) = (dash_run(from, Vec2::X, &warm, &default()).1, dash_run(from, Vec2::X, &warm, &early).1);
        assert_eq!(quick, (normal as f32 / HASTE_FACTOR).ceil() as u32, "a hasted dash of {normal} ticks took {quick}");
        assert!(touches_pickup(from, from + Vec2::X * PICKUP_RADIUS));
        assert!(!touches_pickup(from, from + Vec2::X * (PICKUP_RADIUS + 0.01)));
        // 15% of 95, rounded up.
        assert_eq!(heal_amount(95), 15);
    }

    #[test]
    fn rooted_means_no_walking_no_dashing_and_a_dash_stops() {
        let mut chilled = Chilled::default();
        chilled.apply(Chill { root_ticks: TICK_HZ as u32, ..default() }, 10);
        let from = spawns()[0];
        let walk = walk_to(Map::tile_of(from) + IVec2::new(0, 3));
        let class = dasher();
        let (attack, idle) = (AttackState::default(), Dashing::default());
        assert_eq!(move_player(map(), from, &walk, class, &attack, &mut { idle }, &mut Motion::default(), (&mut default(), &mut default()), &chilled, &default(), 11), from, "walked while rooted");
        assert_ne!(move_player(map(), from, &walk, class, &attack, &mut { idle }, &mut Motion::default(), (&mut default(), &mut default()), &chilled, &default(), 11 + TICK_HZ as u32), from, "still rooted after it wore off");

        let (state, _) = step_kit(11, class, from, &press_first(Vec2::X), &chilled, default());
        assert!(state.dashing.0.is_none() && state.cooldowns.used_at(ONE).is_none(), "dashed (or spent the cooldown) while rooted");

        // A dash in progress when the root lands goes no further, and ends.
        let (dashing, _) = step_kit(9, class, from, &press_first(Vec2::X), &default(), default());
        assert!(dashing.dashing.0.is_some());
        assert_eq!(move_player(map(), from, &walk, class, &attack, &mut { dashing.dashing }, &mut Motion::default(), (&mut default(), &mut default()), &chilled, &default(), 11), from, "dashed on while rooted");
        let (stopped, _) = step_kit(11, class, from, &PlayerInput::default(), &chilled, dashing);
        assert!(stopped.dashing.0.is_none(), "the dash should stop");
    }

    #[test]
    fn nova_bursts_at_once_around_the_caster_only() {
        let class = novaer();
        let AbilityKind::Nova(nova) = first(class).kind else { unreachable!() };
        let radius = nova.radius;
        let (state, cast) = step_kit(10, class, Vec2::ZERO, &press_first(Vec2::X), &default(), default());
        assert!(matches!(cast, Some(Cast::Nova { nova: cast, .. }) if cast == nova), "no nova the tick the ability is pressed");
        assert_eq!(state.cooldowns.cooldown_over_at(ONE), 10 + first(class).cooldown_ticks);
        let dirs = [Vec2::X, Vec2::Y, -Vec2::X, Vec2::new(0.6, -0.8)];
        // Open ground all around (walls stop novas too).
        let ground = |p: Vec2| (p, map().height_at(p));
        let body = |p: Vec2| (p, map().height_at(p), 1.0);
        let open = |p: Vec2| dirs.iter().all(|d| map().shot_clear(ground(p), ground(p + *d * (radius + 1.5))));
        let at = map().tiles().map(|(tile, _)| Map::center(tile)).find(|&p| open(p)).unwrap();
        for dir in dirs {
            assert!(nova.hits(map(), ground(at), body(at + dir * (radius + PLAYER_RADIUS - 0.05))), "inside, toward {dir}");
            assert!(!nova.hits(map(), ground(at), body(at + dir * (radius + PLAYER_RADIUS + 0.05))), "outside, toward {dir}");
        }
        // Not up out of its reach, over the caster's head.
        let (near, feet) = ground(at + Vec2::X);
        assert!(!nova.hits(map(), ground(at), (near, feet + radius + 0.1, 1.0)), "far over its head");
    }

    #[test]
    fn only_auto_attacks_chill() {
        let class = chiller();
        let shot = Projectile { owner: PeerId::Netcode(1), class, origin: Vec2::ZERO, dir: Vec2::X, spawn_tick: 1, ability: None, crit: false, extra: false, climb: 0.0, lift: 0.0 };
        assert_eq!(projectile_chill(&shot), class.def().attack.chill);
        assert!(projectile_chill(&Projectile { class: primer(), ability: Some(ONE), ..shot }).is_none());
    }

    #[test]
    fn melee_hits_its_lane_within_range_only() {
        let class = fighter();
        let at = spawns()[0];
        let reach = class.def().attack.kind.reach() - 0.05;
        assert!(melee_hits(map(), (at, 0.0), Vec2::Y, (false, 0.0), class, (at + Vec2::Y * reach, 0.0, 1.0)), "straight ahead, at the edge of reach");
        assert!(!melee_hits(map(), (at, 0.0), Vec2::Y, (false, 0.0), class, (at + Vec2::Y * (reach + 0.2), 0.0, 1.0)), "just out of reach");
        assert!(!melee_hits(map(), (at, 0.0), Vec2::Y, (false, 0.0), class, (at - Vec2::Y * 1.0, 0.0, 1.0)), "behind");
        let AttackKind::Melee { width, from, .. } = class.def().attack.kind else { unreachable!() };
        // Bodies overlapping connect when the lane starts at the attacker; one starting further
        // out misses what's closer than that.
        assert_eq!(melee_hits(map(), (at, 0.0), Vec2::Y, (false, 0.0), class, (at - Vec2::Y * 0.3, 0.0, 1.0)), from == 0.0, "bodies overlapping");
        if from > 0.0 {
            assert!(melee_hits(map(), (at, 0.0), Vec2::Y, (false, 0.0), class, (at + Vec2::Y * (from - PLAYER_RADIUS + 0.05), 0.0, 1.0)), "touching the lane's near end");
            assert!(!melee_hits(map(), (at, 0.0), Vec2::Y, (false, 0.0), class, (at + Vec2::Y * (from - PLAYER_RADIUS - 0.05), 0.0, 1.0)), "short of the lane");
        }
        let edge = width / 2.0 + PLAYER_RADIUS;
        let middle = from.max(1.0);
        assert!(melee_hits(map(), (at, 0.0), Vec2::Y, (false, 0.0), class, (at + Vec2::new(edge - 0.05, middle), 0.0, 1.0)), "a body overlapping the lane");
        assert!(!melee_hits(map(), (at, 0.0), Vec2::Y, (false, 0.0), class, (at + Vec2::new(edge + 0.05, middle), 0.0, 1.0)), "beside the lane");
        assert!(!melee_hits(map(), (at, 0.0), Vec2::Y, (false, 0.0), shooter(), (at + Vec2::Y, 0.0, 1.0)), "projectile classes don't swing");
    }

    #[test]
    fn a_swing_meets_bodies_from_over_its_strikers_head_to_below_its_feet() {
        let class = fighter();
        let at = spawns()[0];
        let ahead = at + Vec2::Y * (class.def().attack.kind.reach() - 0.3);
        let hits = |feet: f32| melee_hits(map(), (at, 0.0), Vec2::Y, (false, 0.0), class, (ahead, feet, 1.0));
        assert!(hits(0.0) && hits(1.0), "one on the ground or up on a crate isn't struck");
        assert!(!hits(BODY_HEIGHT + 0.1), "one up on a roof is struck");
        // Struck from up on something: one down below it is, as far down as the blade reaches.
        assert!(swing_reaches(2.5, 1.0, 1.0) && swing_reaches(2.5, 0.0, 1.0), "one down off a terrace isn't struck");
        assert!(!swing_reaches(0.0, -BODY_HEIGHT - REACH_DOWN - 0.1, 1.0), "one far below is struck");
    }

    #[test]
    fn a_rift_hastes_its_striker_in_it_until_it_closes() {
        let Some(class) = ClassId::all().find(|c| c.def().attack.rift.is_some()) else { return };
        let def = class.def().attack.rift.unwrap();
        let at = spawns()[0];
        let swing = LastSwing { tick: 10, dir: Vec2::Y, empowered: false, grown: 0.0, aside: 0.0 };
        let feet = map().height_at(at);
        let rift = Rift::torn(PeerId::Netcode(1), class, at, feet, &swing).unwrap();
        let (from, range, _) = class.def().attack.lane(false).unwrap();
        let inside = at + Vec2::Y * (from + range) / 2.0;
        let on = map().height_at(inside);
        assert!(rift.holds(map(), (inside, on, 1.0), 11) && rift.holds(map(), (inside, on, 1.0), 9 + def.ticks), "not in its own rift");
        assert!(!rift.holds(map(), (inside, on, 1.0), 10 + def.ticks), "still open after it closed");
        assert!(!rift.holds(map(), (at - Vec2::Y * 2.0, feet, 1.0), 11), "behind it");
        // Jumped up over it, it isn't in it; just off its ground, it still is.
        assert!(!rift.holds(map(), (inside, on + 1.0, 1.0), 11) && rift.holds(map(), (inside, on + 0.2, 1.0), 11), "in it however high over it");
        // Walking there is that much faster.
        let walk = PlayerInput { walk: Vec2::X, ..default() };
        let (idle, warm) = (Dashing::default(), Chilled::default());
        let plain = move_player(map(), at, &walk, class, &AttackState::default(), &mut { idle }, &mut Motion::default(), (&mut default(), &mut default()), &warm, &default(), 11).distance(at);
        let boosted = move_player_boosted(map(), at, &walk, class, &AttackState::default(), &mut { idle }, &mut Motion::default(), (&mut default(), &mut default()), &warm, &default(), 11, 1.0 + def.haste).distance(at);
        assert!((boosted - plain * (1.0 + def.haste)).abs() < 1e-4, "{boosted} vs {plain}");
    }

    #[test]
    fn an_empowered_swing_reaches_further_and_wider() {
        let Some(class) = ClassId::all().find(|c| c.def().attack.follow_up.is_some_and(|f| f.reach > 1.0)) else { return };
        let at = spawns()[0];
        let ((_, range, width), (near, far, wide)) = (class.def().attack.lane(false).unwrap(), class.def().attack.lane(true).unwrap());
        assert!(far > range && wide > width);
        let beyond = at + Vec2::Y * (range + PLAYER_RADIUS + 0.2);
        let aside = at + Vec2::new(width / 2.0 + PLAYER_RADIUS + (wide - width) / 4.0, (near + far) / 2.0);
        for target in [beyond, aside] {
            assert!(!melee_hits(map(), (at, 0.0), Vec2::Y, (false, 0.0), class, (target, 0.0, 1.0)), "a plain swing reached {target}");
            assert!(melee_hits(map(), (at, 0.0), Vec2::Y, (true, 0.0), class, (target, 0.0, 1.0)), "an empowered swing missed {target}");
        }
    }

    #[test]
    fn marsh_slows_walking_not_dashing() {
        use crate::map::{MARSH_SPEED, MapId, Tile};
        let wilds = MapId::Wilds.map();
        // A marsh tile with marsh all around, so a step stays in it.
        let bog = wilds
            .tiles()
            .find(|(t, _)| (-1..=1).all(|dy| (-1..=1).all(|dx| wilds.get(*t + IVec2::new(dx, dy)) == Tile::Marsh)))
            .expect("the wilds have a marsh")
            .0;
        let from = Map::center(bog);
        let east = PlayerInput { walk: Vec2::X, ..default() };
        let stepped = step_player(wilds, from, &east, SPEED).distance(from);
        assert!((stepped - SPEED * TICK_DT * MARSH_SPEED).abs() < 1e-5, "stepped {stepped}");
        let dry = wilds.spawn_points[0];
        assert!((step_player(wilds, dry, &east, SPEED).distance(dry) - SPEED * TICK_DT).abs() < 1e-5);
        // A dash goes at its own pace, marsh or not.
        let class = dasher();
        let DashDef { distance, ticks, .. } = dash_def();
        let mut dashing = Dashing(Some(dash_def().start(ONE, Vec2::X, Vec2::X * 100.0, 10)));
        let warm = Chilled::default();
        let moved = move_player(wilds, from, &PlayerInput::default(), class, &AttackState::default(), &mut dashing, &mut Motion::default(), (&mut default(), &mut default()), &warm, &default(), 11);
        // Its first tick, the longest of an eased-out dash.
        let first = distance * (1.0 - (1.0 - 1.0 / ticks as f32).powi(2));
        assert!((moved.distance(from) - first).abs() < 1e-4, "moved {} the first tick, not {first}", moved.distance(from));
    }

    #[test]
    fn a_gate_end_is_under_whoever_stands_on_it() {
        let gate = Waygate { ends: [Vec2::new(-5.5, 2.5), Vec2::new(5.5, -2.5)], back_at: Some(150) };
        assert_eq!(gate_end_at(&gate, Vec2::new(-5.5, 2.9)), Some(0));
        assert_eq!(gate_end_at(&gate, Vec2::new(5.0, -2.5)), Some(1));
        assert_eq!(gate_end_at(&gate, Vec2::new(-5.5, 3.5)), None, "beside it");
        assert!(!gate.open_at(149) && gate.open_at(150));
    }

    #[test]
    fn spawn_point_avoids_other_players() {
        // Empty arena: any spawn point is fine.
        assert!(spawns().contains(&pick_spawn_point(map(), [])));
        // Every new player gets a free spot until the spawn points run out.
        let mut taken = Vec::new();
        for _ in 0..spawns().len() {
            let p = pick_spawn_point(map(), taken.clone());
            assert!(!taken.contains(&p), "{p} handed out twice");
            taken.push(p);
        }
        // A player standing near a spawn point makes it the least attractive one.
        let near_first = spawns()[0] + Vec2::new(0.5, 0.0);
        assert_ne!(pick_spawn_point(map(), [near_first]), spawns()[0]);
    }

    /// Walks (or jumps, `jump`) toward `way` from `from` going `along` (m/s), the walking key
    /// held that way, for `ticks`: where it ends up, the lowest its feet went, and whether it fell
    /// into a chasm.
    fn run_toward(m: &Map, from: Vec2, way: IVec2, along: f32, jump: bool, ticks: u32) -> (Vec2, f32, bool) {
        let (mut pos, mut fell) = (from, false);
        let mut motion = Motion { along: way.as_vec2() * along, height: m.height_at(from), ..default() };
        let mut lowest = motion.height;
        for tick in 1..=ticks {
            let input = PlayerInput { walk: way.as_vec2(), jump: jump && tick == 1, ..default() };
            pos = move_player(m, pos, &input, fighter(), &AttackState::default(), &mut Dashing::default(), &mut motion, (&mut default(), &mut default()), &default(), &default(), tick);
            fell |= m.fell_in(pos, motion.height);
            lowest = lowest.min(motion.height);
        }
        (pos, lowest, fell)
    }

    #[test]
    fn every_maps_water_is_waded_into_off_the_bank() {
        use crate::map::{MapId, Tile, WADE_DEPTH};
        let mut waded = Vec::new();
        for id in MapId::ALL {
            let m = id.map();
            // A bank with water off it, two tiles out and three across.
            let open = |t: IVec2, way: IVec2| (1..=2).all(|k| (-1..=1).all(|j| m.get(t + way * k + way.perp() * j) == Tile::Water));
            let Some((bank, way)) = m.tiles().find_map(|(t, tile)| {
                let way = [IVec2::X, IVec2::NEG_X, IVec2::Y, IVec2::NEG_Y].into_iter().find(|&way| open(t, way))?;
                let from = Map::center(t);
                (matches!(tile, Tile::Grass | Tile::Path) && m.walkable(t) && m.line_walkable_at(from, Map::center(t + way), m.height_at(from))).then_some((t, way))
            }) else {
                continue;
            };
            assert!(m.wades, "{id:?}'s water isn't waded");
            let (to, feet, _) = run_toward(m, Map::center(bank), way, 0.0, false, TICK_HZ as u32 * 2);
            assert!((Map::tile_of(to) - bank).dot(way) > 0, "{id:?}: stopped at the bank at {to}");
            assert!(feet < m.height_at(Map::center(bank)) - WADE_DEPTH * 0.4, "{id:?}: never down in the water on the way to {to} (at most {feet} m)");
            waded.push(id);
        }
        assert!(waded.len() >= 4, "only waded {waded:?}");
    }

    #[test]
    fn fords_are_walked_dry() {
        use crate::map::{MapId, Tile};
        let mut maps = 0;
        for m in MapId::ALL.into_iter().map(MapId::map) {
            let mut fords = m.tiles().filter(|&(_, tile)| tile == Tile::Ford).peekable();
            maps += fords.peek().is_some() as u32;
            for (t, _) in fords {
                for p in [Map::center(t), Map::center(t) + Vec2::splat(0.45), Map::center(t) - Vec2::splat(0.45)] {
                    assert!(m.height_at(p) >= 0.0, "{:?}: the ford at {t} is sunk at {p} ({} m)", m.id, m.height_at(p));
                }
            }
        }
        assert!(maps >= 3, "fords on only {maps} maps");
    }

    #[test]
    fn the_gorges_crack_is_leapt_not_walked_and_falling_short_falls_in() {
        use crate::map::{MapId, Tile};
        let m = MapId::Gorge.map();
        // A row the crack runs across, banks either side.
        let (bank, across) = m
            .tiles()
            .filter(|&(t, tile)| tile == Tile::Grass && m.walkable(t) && m.get(t + IVec2::X) == Tile::Chasm)
            .find_map(|(t, _)| {
                let across = (2..=7).find(|&k| m.get(t + IVec2::X * k) != Tile::Chasm)?;
                (m.get(t + IVec2::X * across) == Tile::Grass && m.walkable(t + IVec2::X * across) && m.walkable(t + IVec2::X * (across + 1))).then_some((t, across))
            })
            .expect("no row across the crack");
        let from = Map::center(bank);
        // Walked into, it stops at the edge.
        let (to, _, fell) = run_toward(m, from, IVec2::X, 5.0, false, TICK_HZ as u32 * 2);
        assert!(!fell && m.get(Map::tile_of(to)) != Tile::Chasm, "walked off into the crack at {to}");
        // Leapt at a run, it lands on the far side.
        let (to, feet, fell) = run_toward(m, from, IVec2::X, 9.0, true, TICK_HZ as u32 * 2);
        assert!(!fell && Map::tile_of(to).x >= bank.x + across && feet > -0.1, "the leap came down at {to} (down to {feet} m), not across");
        // Leapt from a standstill, it falls short and falls in.
        let (to, _, fell) = run_toward(m, from, IVec2::X, 1.0, true, TICK_HZ as u32 * 3);
        assert!(fell, "a short leap didn't fall in (at {to})");
    }
}
