//! Auto-attacks: started, winding up, going off (a swing or a shot) or lost to a knock-up, and
//! whether a swing reaches a target. Only a roll of its player's cancels one (`rolls_through`):
//! else, once started, it goes off.

use super::*;

use lightyear::prelude::PeerId;

use crate::classes::{AttackKind, ClassId};
use crate::config::BODY_HEIGHT;
use crate::map::{CLIMB, Map};
use crate::protocol::{AttackState, LastSwing, PlayerInput, Projectile, Rolling, Swing};

/// What an auto-attack produces.
pub enum Attack {
    /// Spawn this projectile.
    Projectile(Projectile),
    /// A swing; the server resolves who it hits (`melee_hits`).
    Melee(LastSwing),
}

/// One tick of the auto-attack. A click (`input.fire`) with no attack in progress, or once the
/// last one is done (`Swing::ready_at`), starts one: the aim locks. Any other click is dropped,
/// not queued. When its windup is over the attack goes off (returned here) from wherever the
/// player stands then (walking carries on through it, and a dash mid-windup moves it too), or a shot
/// with its button still held (`input.draw`) once that's let go; after that it may walk away
/// while the attack timer runs out. An attack started while `quick_until` is armed is quick
/// (`follow_up`), and uses it up as it goes off: lost to a knock-up first, the next is.
pub fn step_attack(
    tick: u32,
    owner: PeerId,
    class: ClassId,
    pos: Vec2,
    input: &PlayerInput,
    state: AttackState,
) -> (AttackState, Option<Attack>) {
    let (state, released) = release_attack(tick, owner, class, pos, input.draw, state);
    (start_attack(tick, class, input, state), released)
}

/// `step_attack`'s first half: the windup going off, if it's over, and the attack done, if its
/// timer has run out. A shot drawn is held so while its button is (`held`: `PlayerInput::draw`)
/// and goes off the tick it's let go, its backswing from then (`Swing::held`); a swing isn't.
/// The server resolves the swing (and arms `quick_until` if it landed) before the second half,
/// `start_attack`, so an attack started on the same tick is quickened by it.
pub fn release_attack(tick: u32, owner: PeerId, class: ClassId, pos: Vec2, held: bool, mut state: AttackState) -> (AttackState, Option<Attack>) {
    let mut released = None;
    let drawn = state.winding_up().is_some_and(|swing| tick >= swing.releases_at(&class.def().attack));
    if drawn
        && held
        && shoots(class)
        && let Some(swing) = state.swing.as_mut()
    {
        swing.held += 1;
    }
    if let Some(Swing { dir, quick, aside, .. }) = state.winding_up().filter(|swing| tick >= swing.releases_at(&class.def().attack)) {
        state.released_at = Some(tick);
        // An attack going off uses up the `follow_up` (one lost to a knock-up first doesn't), and a
        // primed one the prime.
        state.quick_until = None;
        if state.swing.is_some_and(|swing| swing.primed) {
            state.primed = None;
        }
        released = Some(match class.def().attack.kind {
            AttackKind::Projectile { radius, .. } => {
                let origin = shot_spawn(pos, dir, radius);
                Attack::Projectile(Projectile { owner, class, origin, dir, spawn_tick: tick, ability: None, crit: false, extra: false, climb: 0.0, lift: 0.0 })
            }
            AttackKind::Melee { .. } => Attack::Melee(LastSwing { tick, dir, empowered: quick, grown: 0.0, aside }),
        });
    }
    if state.released() && state.swing.is_some_and(|swing| tick >= swing.ready_at(&class.def().attack)) {
        state.swing = None;
    }
    (state, released)
}

/// `step_attack`'s second half: a new attack starting, if clicked for and none is in progress.
pub fn start_attack(tick: u32, class: ClassId, input: &PlayerInput, state: AttackState) -> AttackState {
    start_attack_hasted(tick, class, input, state, 0.0)
}

/// `start_attack`, a new attack `haste` faster (0.1 = 10% more attack speed) all through, and
/// faster still if it's primed.
pub fn start_attack_hasted(tick: u32, class: ClassId, input: &PlayerInput, mut state: AttackState, haste: f32) -> AttackState {
    let ready = state.swing.is_none_or(|swing| tick >= swing.ready_at(&class.def().attack));
    if ready
        && input.fire
        && let Some(dir) = input.aim.try_normalize()
    {
        let primed = state.primed.is_some();
        let haste = haste + state.primed.map_or(0.0, |(_, speed)| speed);
        state.swing = Some(Swing { started_at: tick, dir, quick: state.quick_at(tick as crate::protocol::TickTime), hastened: false, haste, primed, held: 0, aside: input.aside });
    }
    state
}

/// Whether `class`'s auto-attack is a shot (`AttackKind::Projectile`): one held drawn while its
/// button is (`release_attack`), walking slower while it winds up (`winding_speed`).
pub fn shoots(class: ClassId) -> bool {
    matches!(class.def().attack.kind, AttackKind::Projectile { .. })
}

/// How fast (a share of its walking speed) `class` walks with its attack as `attack` has it:
/// slower while its shot winds up, from the click until it goes off, held drawn or not
/// (`DRAW_SPEED`); else as fast as it walks. A walking boost (`move_player_boosted`): the speed
/// asked for, not the speed it has.
pub fn winding_speed(class: ClassId, attack: &AttackState) -> f32 {
    if shoots(class) && attack.winding_up().is_some() { crate::config::DRAW_SPEED } else { 1.0 }
}

/// What a player's fighter is walked on this tick (`move_player_boosted`), its attack as `attack`
/// has it: what its player holds, but no sprinting while an attack winds up. It walks through
/// the swing, and sprints on after it if Shift is still held.
pub fn walked_input(input: &PlayerInput, attack: &AttackState) -> PlayerInput {
    PlayerInput { sprint: input.sprint && attack.winding_up().is_none(), ..*input }
}

/// Whether a fighter is rolling at `tick`, and so not attacking (`Rolling::at`): the roll loses
/// an attack that was winding up (`interrupt_attack`), and none starts till it's over. The
/// server and our prediction both ask here.
pub fn rolls_through(rolling: &Rolling, tick: u32) -> bool {
    rolling.at(tick).is_some()
}

/// Knocked up (or rolling: `rolls_through`), an attack still winding up is lost: it never goes
/// off, and the next may start at once. One that has gone off is left be (its timer runs on).
/// Nothing else interrupts one.
pub fn interrupt_attack(mut state: AttackState) -> AttackState {
    if state.winding_up().is_some() {
        state.swing = None;
    }
    state
}

/// How far below a striker's feet (meters) its blade still reaches coming down (down a slope,
/// over a drop: past that it cuts the air, and its marks fall on down onto whatever's below),
/// and how far above them it meets something (onto a step: higher stops it short, though a slope
/// it follows on up).
pub const REACH_DOWN: f32 = 0.6;
pub const REACH_UP: f32 = 1.2;

/// How far apart (meters) the surfaces are looked at going out from a striker
/// (`struck_surface`).
pub const STRUCK_STEP: f32 = 0.04;

/// What's just under `p`, `step` on from where the surface was `before` on the way out from a
/// striker with its feet `feet` high: the highest surface there as high up as its blade comes
/// from (`REACH_UP`), or as the surface before rises on up to it no steeper than a climb (a
/// slope, a roof, followed on up however high it goes); however far down that is.
pub fn surface_on(map: &Map, p: Vec2, feet: f32, before: f32, step: f32) -> f32 {
    map.surface_under(p, (feet + REACH_UP).max(before + CLIMB * step + 1e-3))
}

/// What a blade coming down at `p` meets, for a striker at `from` with its feet `feet` high: the
/// surface under it, followed out to it from the striker's feet (`surface_on`). Where a strike's
/// marks lie, and its rift.
pub fn struck_surface(map: &Map, from: Vec2, p: Vec2, feet: f32) -> f32 {
    let steps = (from.distance(p) / STRUCK_STEP).ceil().max(1.0);
    let step = from.distance(p) / steps;
    (0..=steps as u32).fold(f32::NEG_INFINITY, |before, k| surface_on(map, from.lerp(p, k as f32 / steps), feet, before, step))
}

/// Whether a swing from a striker with its feet `from` high comes through a body with its feet
/// `feet` high, `size` big: the blade sweeps from over the striker's head down to as far below
/// its feet as
/// it reaches (`REACH_DOWN`), so it meets one on a step or a crate, or down a drop, but not one
/// up on a roof, nor one far below.
pub fn swing_reaches(from: f32, feet: f32, size: f32) -> bool {
    feet < from + BODY_HEIGHT && feet + BODY_HEIGHT * size > from - REACH_DOWN
}

/// Does a swing whose lane starts across from its striker at `attacker` (`LastSwing::lane_from`)
/// toward `dir` (`empowered` by its `follow_up` or not) reach `target`, each with how high its
/// feet are, the target `size` big (`ClassDef::hit_size`)? Its lane (`AttackDef::lane`) reaches
/// the target's
/// body, as high or low as the swing sweeps (`swing_reaches`), and not through a wall. Only the
/// server decides this.
pub fn melee_hits(map: &Map, (attacker, attacker_feet): (Vec2, f32), dir: Vec2, (empowered, grown): (bool, f32), class: ClassId, (target, feet, size): (Vec2, f32, f32)) -> bool {
    let attack = &class.def().attack;
    let body = PLAYER_RADIUS * size;
    let (Some((from, _, width)), Some((nearest, farthest))) = (attack.lane_grown(empowered, grown), attack.hit_span_grown(empowered, grown, body)) else { return false };
    let to_target = target - attacker;
    let dir = dir.normalize_or_zero();
    let (along, across) = (to_target.dot(dir), to_target.perp_dot(dir).abs());
    // A lane from the attacker: overlapping bodies always connect. One further out: a body
    // touching its near end does.
    let overlapping = from <= 0.0 && to_target.length() <= body;
    let in_lane = overlapping || ((nearest..=farthest).contains(&along) && across <= width / 2.0 + body);
    in_lane && swing_reaches(attacker_feet, feet, size) && map.shot_clear((attacker, attacker_feet), (target, feet))
}
