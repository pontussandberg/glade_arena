//! Wire protocol: replicated components, player commands and messages.

use bevy::math::Curve;
use bevy::prelude::*;
use lightyear::prelude::*;
use serde::{Deserialize, Serialize};

pub use crate::abilities::dash::{Dash, Dashing};
pub use crate::abilities::{AbilitySlot, CastOrder, Cooldowns, MAX_ABILITIES};
pub use crate::classes::ClassId;
use crate::classes::{AttackDef, Chill};
use crate::map::{MapId, ShotEnd};
use crate::rooms::{LeaveReason, Mode, NO_TEAM, RoomKey, RoomSummary, RoomView};

/// Marks a player entity and says which client controls it. Projectiles don't carry it (their
/// owner is `Projectile::owner`), so `With<PlayerId>` always means "a player".
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct PlayerId(pub PeerId);

/// Which side a player fights on: `rooms::TEAM_A` or `rooms::TEAM_B`, or `rooms::NO_TEAM` in
/// free-for-all; zombies are all `rooms::ZOMBIES`. Allies can't hurt each other.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, Reflect)]
pub struct Team(pub u8);

impl Team {
    pub fn allied(self, other: Team) -> bool {
        self.0 != NO_TEAM && self.0 == other.0
    }
}

/// Position on the 2D gameplay plane (the client renders it in 3D, see `render/`).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect, Deref, DerefMut)]
pub struct Pos(pub Vec2);

/// Which way a fighter's keys walked it on the server's last step (zero: none held), and the
/// tick the server got that order on (`PlayerCommand::Walk`). The client's prediction of its
/// own fighter (`render::glide`) orders each walk for a tick, and sees by this how early it got
/// there.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct Walking(pub Vec2, pub u32);

impl Ease for Pos {
    fn interpolating_curve_unbounded(start: Self, end: Self) -> impl Curve<Self> {
        FunctionCurve::new(Interval::UNIT, move |t| Pos(start.0.lerp(end.0, t)))
    }
}

/// Server-authoritative and replicated. The maximum is its `MaxHealth`.
/// Zero means dead and waiting to respawn: hidden, and can't move or attack.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Health(pub i32);

impl Health {
    /// The one rule for "in the fight" on the client: drawing and the bot use it.
    pub fn alive(&self) -> bool {
        self.0 > 0
    }
}

/// The most health a fighter has: its class's `max_hp`, or more for a monster grown with the
/// waves (or an elite). Server-authoritative and replicated.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct MaxHealth(pub i32);

/// The last few hits a player took, for the damage numbers over it. Server-authoritative and
/// replicated like `Health`. Every hit gets the next running number, so a client shows each one
/// once, even when updates arrive bunched or skip a state.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq, Default, Reflect)]
pub struct RecentHits(pub Vec<Hit>);

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Hit {
    pub seq: u32,
    /// Health lost (or, for a heal, gained).
    pub amount: i32,
    pub kind: HitKind,
    /// Who dealt it, so they hear it however far off it lands: `None` for a heal.
    pub by: Option<PeerId>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Reflect)]
pub enum HitKind {
    Damage,
    /// Damage, critical.
    Crit,
    /// Health gained (a heal pickup).
    Heal,
}

impl RecentHits {
    /// How many hits are kept: more than can land between two updates (every 50 ms).
    const KEEP: usize = 4;

    /// The running number of the latest hit (0 before the first).
    pub fn seq(&self) -> u32 {
        self.0.last().map_or(0, |hit| hit.seq)
    }

    pub fn push(&mut self, amount: i32, kind: HitKind, by: Option<PeerId>) {
        let seq = self.seq() + 1;
        if self.0.len() == Self::KEEP {
            self.0.remove(0);
        }
        self.0.push(Hit { seq, amount, kind, by });
    }
}

/// The auto-attack's state: the attack in progress (if any; from the click until the next may
/// start), when the last one went off, and the follow-up's window. Server-authoritative and
/// replicated: others' is shown on the same delayed timeline as their positions, so they see your
/// windup coming.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct AttackState {
    pub swing: Option<Swing>,
    /// The tick the last attack went off (`None`: never).
    pub released_at: Option<u32>,
    /// An attack started by this tick is quick (`FollowUp`; `None`: not armed). Used up when an
    /// attack goes off, not when one is lost (`sim::interrupt_attack`).
    pub quick_until: Option<u32>,
    /// The next attack is primed (`abilities::prime`) by the ability in this slot: sure to crit,
    /// and this much more attack speed. Used up when a primed attack goes off, not when one is
    /// lost (`sim::interrupt_attack`).
    pub primed: Option<(AbilitySlot, f32)>,
}

/// A tick with the part of the next that has gone by, for drawing in between: `now` on a clock
/// that runs on from tick to tick. Wide enough to hold any tick and its fraction: a narrower
/// float keeps less and less of the fraction as the count grows, and in the end not every tick.
/// What's worked out from one is how far it is from some tick, which is small and narrows safely.
pub type TickTime = f64;

/// How long ago `tick` was at `now`, in ticks (below nought: still to come).
pub fn ticks_since(now: TickTime, tick: u32) -> f32 {
    (now - tick as TickTime) as f32
}

/// How long till `tick` at `now`, in ticks (below nought: gone by).
pub fn ticks_until(now: TickTime, tick: u32) -> f32 {
    -ticks_since(now, tick)
}

impl AttackState {
    /// Would an attack started at `now` (a fractional tick) be quick?
    pub fn quick_at(&self, now: TickTime) -> bool {
        self.quick_until.is_some_and(|until| now <= until as TickTime)
    }

    /// Is the next attack (or the one under way) empowered by the `follow_up` at `now` (a
    /// fractional tick)?
    pub fn empowered_at(&self, now: TickTime) -> bool {
        self.quick_at(now) || self.swing.is_some_and(|swing| swing.quick)
    }

    /// Is the `follow_up` still to be used at `now` (a fractional tick): armed, or its empowered
    /// attack winding up? Not once that attack has gone off, hit or miss.
    pub fn armed_at(&self, now: TickTime) -> bool {
        self.quick_at(now) || self.winding_up().is_some_and(|swing| swing.quick)
    }

    /// Has the attack in progress gone off yet?
    pub fn released(&self) -> bool {
        self.swing.is_some_and(|swing| self.released_at.is_some_and(|at| at >= swing.started_at))
    }

    /// The attack in progress while it's still winding up (rooting its fighter).
    pub fn winding_up(&self) -> Option<Swing> {
        self.swing.filter(|_| !self.released())
    }
}

/// An attack, from the click until the next may start: aim locked toward `dir`, winding up for
/// `windup_ticks` until it goes off, then the backswing until `ready_at`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Swing {
    pub started_at: u32,
    pub dir: Vec2,
    /// Quickened by the attack's `follow_up`.
    pub quick: bool,
    /// Its hit armed the `follow_up`: the rest of its backswing runs at that attack speed too,
    /// so the empowered attack can come that much sooner.
    pub hastened: bool,
    /// Attack speed on top, as a share of the normal (0.1 = 10% more), from what the attacker
    /// had going when it started (a `Frenzy`, a prime), kept for the whole attack.
    pub haste: f32,
    /// Primed (`AttackState::primed`): sure to crit.
    pub primed: bool,
    /// Ticks its shot has been held drawn past its windup (`PlayerInput::draw`): it goes off that
    /// much later, and its backswing runs on from then.
    pub held: u32,
    /// How far to the attacker's right its lane runs (meters): on the camera's line of
    /// sight (`PlayerInput::aside`), so a blow comes down straight along the crosshair's line.
    pub aside: f32,
}

/// Where a melee lane toward `dir` starts across from a striker at `pos`: `aside` to its right.
pub fn lane_start(pos: Vec2, dir: Vec2, aside: f32) -> Vec2 {
    let dir = dir.normalize_or_zero();
    pos + Vec2::new(dir.y, -dir.x) * aside
}

impl Swing {
    /// Where its lane starts across from its striker at `pos` (`aside`).
    pub fn lane_from(&self, pos: Vec2) -> Vec2 {
        lane_start(pos, self.dir, self.aside)
    }

    // Its timing depends only on the attack (`AttackDef`), so any attack can be timed and
    // tested, not just the classes'.

    /// How many times the normal attack speed it has.
    pub fn speed(&self, attack: &AttackDef) -> f32 {
        attack.speed(self.quick) + self.haste
    }

    /// How long it winds up.
    pub fn windup_ticks(&self, attack: &AttackDef) -> u32 {
        attack.windup_ticks(self.speed(attack))
    }

    /// How long the whole attack is: its attack timer.
    pub fn ticks(&self, attack: &AttackDef) -> u32 {
        attack.period_ticks(self.speed(attack))
    }

    /// The tick the attack goes off: when its windup is over, or for a shot held drawn
    /// (`held`) the tick after the last it's been held, until it's let go.
    pub fn releases_at(&self, attack: &AttackDef) -> u32 {
        self.started_at + self.windup_ticks(attack) + self.held
    }

    /// How many times the normal attack speed its backswing has: hastened, or quick all through.
    pub fn backswing_speed(&self, attack: &AttackDef) -> f32 {
        attack.speed(self.quick || self.hastened) + self.haste
    }

    /// The tick the next attack may start: after its backswing, sped up if its hit armed the
    /// `follow_up` (a quick one's already is).
    pub fn ready_at(&self, attack: &AttackDef) -> u32 {
        let backswing = self.ticks(attack) - self.windup_ticks(attack);
        let backswing = if self.hastened && !self.quick {
            (backswing as f32 * self.speed(attack) / self.backswing_speed(attack)).round() as u32
        } else {
            backswing
        };
        self.releases_at(attack) + backswing.max(1)
    }

    /// How far it is from going off to the next attack being ready at `now` (a fractional
    /// tick), from 0 to 1: the cast bar, shown once it has gone off.
    pub fn cooldown_progress(&self, now: TickTime, attack: &AttackDef) -> f32 {
        let (from, to) = (self.releases_at(attack), self.ready_at(attack));
        (ticks_since(now, from) / (to - from) as f32).clamp(0.0, 1.0)
    }

    /// How far along the windup is at `now` (a fractional tick), from 0 to 1.
    pub fn windup_progress(&self, now: TickTime, attack: &AttackDef) -> f32 {
        (ticks_since(now, self.started_at) / self.windup_ticks(attack) as f32).clamp(0.0, 1.0)
    }
}

/// Interpolation for positions: a walk or a dash blends, but a jump (`JUMP`: a respawn, a
/// waygate) shows at once, rather than the fighter sliding across the map to where it came out.
fn lerp_or_jump(start: Pos, end: Pos, t: f32) -> Pos {
    if start.distance(end.0) > crate::config::JUMP { start } else { Pos(start.lerp(end.0, t)) }
}

/// Interpolation for state that jumps instead of blending: others' attack state and swings
/// change on the same delayed timeline as their positions, so a windup shows when their body
/// stops, not a round of interpolation delay earlier.
fn hold<C>(start: C, _end: C, _t: f32) -> C {
    start
}

/// Crowd control on a player: the slows on it and when, and when it's frozen in place (rooted).
/// Server-authoritative like `Health`. The spans are in ticks, so each fighter's are shown on
/// the timeline it's drawn on (a span that hadn't started yet doesn't apply before it).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct Chilled {
    /// Every slow on it, each with its own time: they don't add up, the strongest running is
    /// the one it's slowed by (`speed_factor`), and when that's up the next strongest still
    /// running is.
    pub slows: [Slow; SLOWS],
    pub rooted: Span,
    /// Knocked up: off its feet, no walking, dashing or attacking (an attack winding up is lost).
    pub lifted: Span,
}

/// How many slows are kept side by side on one fighter (`Chilled::slows`).
pub const SLOWS: usize = 4;

/// One slow: the fraction of speed it takes away, and while.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct Slow {
    pub by: f32,
    pub span: Span,
}

/// Ticks `from` (inclusive) to `until` (exclusive). The default covers none.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct Span {
    pub from: u32,
    pub until: u32,
}

impl Span {
    /// Whether the span covers `now` (a fractional tick for drawing in between).
    pub fn covers(&self, now: TickTime) -> bool {
        self.from as TickTime <= now && now < self.until as TickTime
    }

    /// `ticks` from the tick after `now`, or the rest of this span if it's still running and
    /// lasts longer.
    fn renewed(self, now: u32, ticks: u32) -> Span {
        let until = now + 1 + ticks;
        if self.covers(now as TickTime + 1.0) && self.until >= until { self } else { Span { from: now + 1, until } }
    }
}

impl Chilled {
    /// A hit at `now` applies `chill`, from the next tick. Its slow is kept beside the others
    /// running, for its own time: one as strong as it already there is renewed instead, and
    /// with no place left it takes the place of the one that would matter least (over already,
    /// else outdone by another that's as strong and lasts as long, else the weakest). A root
    /// extends a running one.
    pub fn apply(&mut self, chill: Chill, now: u32) {
        if chill.slow > 0.0 && chill.slow_ticks > 0 {
            let next = now as TickTime + 1.0;
            // Outdone: another running is at least as strong and lasts at least as long, so this
            // one is never the one that slows, and losing it loses nothing.
            let outdone = |i: usize| {
                let slow = self.slows[i];
                (0..SLOWS).any(|j| {
                    let other = self.slows[j];
                    j != i && other.span.covers(next) && other.by >= slow.by && other.span.until >= slow.span.until
                })
            };
            let place = match self.slows.iter().position(|slow| slow.by == chill.slow && slow.span.covers(next)) {
                Some(same) => same,
                None => {
                    // Over ones first (they count as no slow at all), then outdone ones, then the weakest.
                    let rank = |i: usize| {
                        let slow = self.slows[i];
                        if !slow.span.covers(next) { (0, 0.0) } else if outdone(i) { (1, slow.by) } else { (2, slow.by) }
                    };
                    (0..SLOWS).min_by(|a, b| {
                        let (a, b) = (rank(*a), rank(*b));
                        a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
                    }).unwrap_or(0)
                }
            };
            let kept = self.slows[place];
            let stronger_runs = kept.span.covers(next) && kept.by > chill.slow && !outdone(place);
            if !stronger_runs {
                let span = if kept.by == chill.slow { kept.span } else { Span::default() };
                self.slows[place] = Slow { by: chill.slow, span: span.renewed(now, chill.slow_ticks) };
            }
        }
        if chill.root_ticks > 0 {
            self.rooted = self.rooted.renewed(now, chill.root_ticks);
        }
        if chill.lift_ticks > 0 {
            self.lifted = self.lifted.renewed(now, chill.lift_ticks);
        }
    }

    /// Off its feet (knocked up) at `tick`.
    pub fn lifted_at(&self, tick: u32) -> bool {
        self.lifted.covers(tick as TickTime)
    }

    /// What's left of a player's speed at `tick` (1 unslowed): less the strongest slow running.
    pub fn speed_factor(&self, tick: u32) -> f32 {
        1.0 - self.slow_at(tick as TickTime)
    }

    /// How much it's slowed by at `now` (a fractional tick, for drawing in between): the
    /// strongest of the slows running then, 0 with none.
    pub fn slow_at(&self, now: TickTime) -> f32 {
        self.slows.iter().filter(|slow| slow.span.covers(now)).map(|slow| slow.by).fold(0.0, f32::max)
    }

    pub fn rooted_at(&self, tick: u32) -> bool {
        self.rooted.covers(tick as TickTime)
    }
}

/// Walking faster: `HASTE_FACTOR` times as fast during the span. From a haste pickup.
/// Server-authoritative like `Chilled` (in ticks for the same reason).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct Hasted(pub Span);

impl Hasted {
    /// Hasted from the tick after `now` for `HASTE_TICKS` (or the rest of a longer one running).
    pub fn start(&mut self, now: u32) {
        self.0 = self.0.renewed(now, crate::config::HASTE_TICKS);
    }

    /// How many times its walking speed a player has at `tick` (1 unhasted).
    pub fn speed_factor(&self, tick: u32) -> f32 {
        if self.0.covers(tick as TickTime) { crate::config::HASTE_FACTOR } else { 1.0 }
    }
}

/// A rush of speed: walking and attacking `strength` faster (0.1 = 10%) from `from` to `until`
/// (ticks). From killing zombies it's `steady`, whole till it's up and then gone: each kill
/// while it lasts adds to it and starts its time again, so only killing without a pause builds
/// it (`Frenzy::after_kill`), and a pause loses it all. One that isn't steady (a fury
/// stone's) fades linearly to nothing instead. Server-authoritative and replicated: an
/// attack's speed is fixed as it starts (`Swing::haste`), and the action bar shows it.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct Frenzy {
    pub from: u32,
    pub until: u32,
    pub strength: f32,
    pub steady: bool,
}

/// A fury stone's rush (`PickupKind::Fury`): attacking `FURY_HASTE` faster, fading to nothing
/// over `FURY_TICKS`, as a `Frenzy` that isn't steady does; but walking no faster.
/// Server-authoritative and replicated.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct Fury(pub Frenzy);

/// Practice only: attacking this much faster (0.25 = 25% more attack speed; below 0, slower), as
/// its player sets it in the shop (`RoomRequest::AttackSpeed`), in steps of `STEP` within
/// `RANGE`: kept through dying, till it's set again or they leave the room. Server-authoritative
/// and replicated: an attack's speed is fixed as it starts (`Swing::haste`, `attack_haste`).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct PracticeHaste(pub f32);

impl PracticeHaste {
    pub const STEP: f32 = 0.25;
    pub const RANGE: (f32, f32) = (-0.75, 3.0);
}

/// How much faster an attack started at `tick` goes (`sim::start_attack_hasted`): its fighter's
/// frenzy, a fury stone's rush and practice's set speed, added up. The server, our prediction and
/// the live stats all work it out here, so they agree.
pub fn attack_haste(tick: TickTime, (frenzy, fury, practice): (Option<&Frenzy>, Option<&Fury>, Option<&PracticeHaste>)) -> f32 {
    frenzy.map_or(0.0, |f| f.at(tick)) + fury.map_or(0.0, |f| f.0.at(tick)) + practice.map_or(0.0, |p| p.0)
}

impl Frenzy {
    /// What a zombie kill at `now` makes of this one: one kill more on top of it if it's a kill
    /// frenzy still running (up to `FRENZY_MOST`), a first kill's otherwise; lasting from now.
    pub fn after_kill(&self, now: u32) -> Frenzy {
        use crate::config::{FRENZY_BASE, FRENZY_MOST, FRENZY_PER_KILL, FRENZY_TICKS};
        let strength = if self.building(now as TickTime) { (self.strength + FRENZY_PER_KILL).min(FRENZY_MOST) } else { FRENZY_BASE };
        Frenzy { from: now, until: now + FRENZY_TICKS, strength, steady: true }
    }

    /// Whether it's a kill frenzy still running at `tick`, one the next kill builds on.
    pub fn building(&self, tick: TickTime) -> bool {
        self.steady && self.left(tick) > 0.0
    }

    /// How many kills a kill frenzy running at `tick` is built of (0: none is).
    pub fn kills(&self, tick: TickTime) -> u32 {
        use crate::config::{FRENZY_BASE, FRENZY_PER_KILL};
        if !self.building(tick) { 0 } else { 1 + ((self.strength - FRENZY_BASE) / FRENZY_PER_KILL).round() as u32 }
    }

    /// How much of its time is left at `tick`, from 1 as it starts to 0 as it ends.
    pub fn left(&self, tick: TickTime) -> f32 {
        let (from, until) = (self.from as TickTime, self.until as TickTime);
        if tick < from || tick >= until { 0.0 } else { (until - tick) as f32 / (until - from) as f32 }
    }

    /// How much faster it makes its fighter at `tick` (a fractional tick, for drawing in between):
    /// 0 once it's over.
    pub fn at(&self, tick: TickTime) -> f32 {
        let left = self.left(tick);
        if left == 0.0 {
            0.0
        } else if self.steady {
            self.strength
        } else {
            self.strength * left
        }
    }
}

/// What a pickup does to whoever takes it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Reflect)]
pub enum PickupKind {
    /// Restores `HEAL_FRACTION` of max health (taken even at full health).
    Heal,
    /// Walking `HASTE_FACTOR` times as fast for `HASTE_TICKS`.
    Haste,
    /// A treasure chest, in the waves mode: gold for everyone in the run. Lies out in the wilds
    /// during a wave, gone once taken or the wave's over.
    Chest,
    /// A fury stone: attacking faster for a while (`Fury`), walking no faster (that's a haste's).
    Fury,
}

/// A monster made stronger than its kind, in the waves mode: bigger, tougher, worth more, and
/// with a twist of its own. Server-authoritative and replicated (the client draws it bigger, in
/// its twist's color).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Reflect)]
pub struct Elite(pub Affix);

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Reflect)]
pub enum Affix {
    /// Always hasted.
    Swift,
    /// Heals by what it deals.
    Vampiric,
    /// Blows up where it dies, a moment later.
    Volatile,
    /// Its hits freeze for a moment.
    Frostbound,
    /// Splits into smaller monsters as it dies.
    Splitting,
}

impl Affix {
    pub const ALL: [Affix; 5] = [Affix::Swift, Affix::Vampiric, Affix::Volatile, Affix::Frostbound, Affix::Splitting];

    pub fn label(self) -> &'static str {
        match self {
            Affix::Swift => "Swift",
            Affix::Vampiric => "Vampiric",
            Affix::Volatile => "Volatile",
            Affix::Frostbound => "Frostbound",
            Affix::Splitting => "Splitting",
        }
    }
}

/// The shopkeeper, in the waves mode: a fighter no one can hurt, standing at the map's camp
/// (`Map::shop`). Near them, players buy and sell items. Replicated, so the client draws them as
/// the shop.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Shopkeeper;

/// How close to the shopkeeper a player has to be to trade.
pub const SHOP_RADIUS: f32 = 4.0;

/// A player down in a run against the waves (they have one life a wave), `rescue` of the way
/// (0 to 1) to being picked back up by an ally standing over them for `REVIVE_TICKS`. Stepping
/// off loses it. Server-authoritative and replicated: the client marks where they lie, and how
/// far along their rescue is. Gone once they're back up.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct Downed {
    pub rescue: f32,
}

/// A fighter killed and coming back after a while: in how many seconds (rounded up).
/// Server-authoritative and replicated, gone once it's back; not on one that waits on its allies
/// or the wave's end instead (`Downed`).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, Reflect)]
pub struct Respawning {
    pub secs: u32,
}

/// How close (center to center) an ally has to stand to pick a downed player up, and for how long.
pub const REVIVE_RADIUS: f32 = 1.6;
pub const REVIVE_TICKS: u32 = 3 * crate::config::TICK_HZ as u32;

/// What an effect looks like: its color and feel.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Reflect)]
pub enum FxColor {
    Fire,
    Spirit,
    Frost,
    Gold,
    Blood,
    Poison,
    Void,
    Storm,
    Thorn,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Reflect)]
pub enum FxKind {
    /// An arc of lightning from `at` to `to`.
    Arc,
    /// A burst out to `radius` around `at`, at once.
    Blast(FxColor),
    /// Ground marked out to `radius` around `at` until `until`: a frost patch, a blizzard, a
    /// vortex, a healing circle.
    Zone(FxColor),
    /// Something about to land at `at` (out to `radius`) at `until`: a keg's fuse, a strike from
    /// the sky, a bloater swelling. Drawn filling up until then.
    Warn(FxColor),
    /// Something thrown from `at` to `to`, landing at `until`: a keg (fire), a plague bomb (poison).
    Lob(FxColor),
    /// Monsters out to `radius` round `at` mended (a rot priest's prayer).
    Mend,
    /// Lightning down from the sky onto `at`.
    Bolt,
    /// Gold flying up from `at`.
    Coins,
    /// A monster clawing its way up out of the ground at `at`.
    Rise,
    /// Rime left on the ground out to `radius` round `at` until `until` (Hoarfrost Boots): a
    /// frost rune, ice shards bursting up and sinking again as it thaws, a cold mist.
    Rime,
    /// An Echo Stone's echo going off out to `radius` round `at`: the ability's hit, again.
    Echo,
    /// A meteor falling burning out of the sky onto `at`, landing at `until` (out to `radius`).
    Meteor,
    /// A monster vanishing at `at` and reappearing at `to` (a blink).
    Blink,
    /// A Doom Bell's mark on its victim, where it was struck, until the bell tolls at `until`.
    Doom,
}

/// A passing effect of an item or a monster, for the client to draw: what, where, and from when
/// to when (ticks). Server-authoritative, replicated; despawned once it's over. Gameplay never
/// reads it: what it shows has already happened on the server, or is about to.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Fx {
    pub kind: FxKind,
    pub at: Vec2,
    pub to: Vec2,
    pub radius: f32,
    pub from: u32,
    pub until: u32,
    /// How high (meters) it happens at `at`: on a roof, a crate, a step, or up a wall it struck.
    /// `None` on the ground there (`Map::height_at`).
    pub height: Option<f32>,
    /// Which way the side of what it struck faces (a wall, a terrace's face: unit, on the plane),
    /// for one that happens on that side, `height` up it, rather than on top of something.
    pub wall: Option<Vec2>,
    /// The player whose doing it is (their shot, spell or item), who hears it however far off it
    /// is: `None` for what no player caused (a monster's, the world's).
    pub by: Option<PeerId>,
}

impl Fx {
    /// An effect at one spot, out to `radius`, from `now` for `ticks`.
    pub fn at(kind: FxKind, at: Vec2, radius: f32, now: u32, ticks: u32) -> Fx {
        Fx { kind, at, to: at, radius, from: now, until: now + ticks, height: None, wall: None, by: None }
    }

    /// An effect from `at` to `to` (an arc, a lob), from `now` for `ticks`.
    pub fn between(kind: FxKind, at: Vec2, to: Vec2, radius: f32, now: u32, ticks: u32) -> Fx {
        Fx { kind, at, to, radius, from: now, until: now + ticks, height: None, wall: None, by: None }
    }

    /// `owner`'s, heard by them however far off it is (`by`).
    pub fn by(self, owner: PeerId) -> Fx {
        Fx { by: Some(owner), ..self }
    }

    /// Happening `height` up at `at`: on what's there that high (a roof, a body's feet).
    pub fn on(self, height: f32) -> Fx {
        Fx { height: Some(height), ..self }
    }

    /// Happening where a shot ended (`ShotEnd`): on top of what it came down on, or on the side
    /// of what it struck.
    pub fn ended(self, end: ShotEnd) -> Fx {
        Fx { at: end.at, to: end.at, height: Some(end.height), wall: end.wall, ..self }
    }
}

/// A pickup lying at `at` (one of its map's `pickups`), or, while `back_at` is set, taken (last
/// by `taken_by`) and gone until that tick. Server-authoritative: the server decides who takes
/// it, clients draw it, its timer, and its taker's burst.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Pickup {
    pub kind: PickupKind,
    pub at: Vec2,
    pub back_at: Option<u32>,
    pub taken_by: Option<PeerId>,
}

/// A pair of waygates (one of its map's `gates`): a fighter stepping onto either end is put on
/// the other, and both close until `back_at` (the tick they open again; `None`: open, never
/// used). Server-authoritative, like a pickup: the server decides who goes through; clients draw
/// the gates, whether they're open, and a flash on both ends when `back_at` changes.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Waygate {
    pub ends: [Vec2; 2],
    pub back_at: Option<u32>,
}

impl Waygate {
    /// How many ticks (fractional, for drawing between them) until it opens at `tick`: 0 while
    /// it's open.
    pub fn closed_for(&self, tick: TickTime) -> f32 {
        self.back_at.map_or(0.0, |back_at| ticks_until(tick, back_at).max(0.0))
    }

    pub fn open_at(&self, tick: u32) -> bool {
        self.closed_for(tick as TickTime) == 0.0
    }
}

/// The player's most recent melee swing, for drawing it: when, which way, and whether its
/// `follow_up` empowered it. Server-authoritative and replicated.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct LastSwing {
    pub tick: u32,
    pub dir: Vec2,
    pub empowered: bool,
    /// An empowered swing's lane grown bigger again (0.2: a fifth), by an item
    /// (`AttackDef::lane_grown`).
    pub grown: f32,
    /// How far to the striker's right its lane ran (`Swing::aside`, less by a wall beside).
    pub aside: f32,
}

impl LastSwing {
    /// Where its lane starts across from its striker at `pos` (`aside`).
    pub fn lane_from(&self, pos: Vec2) -> Vec2 {
        lane_start(pos, self.dir, self.aside)
    }
}

#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Projectile {
    pub owner: PeerId,
    /// The shooter's class: speed, size, range and damage come from its attack (or ability).
    pub class: ClassId,
    /// Where it was thrown from; with `dir` and `spawn_tick` that says where it is at any tick
    /// (`sim::projectile_pos`).
    pub origin: Vec2,
    pub dir: Vec2,
    pub spawn_tick: u32,
    /// Thrown with the ability in this slot, rather than the auto-attack (`None`).
    pub ability: Option<AbilitySlot>,
    /// A primed auto-attack's (`AttackState::primed`): sure to crit. Set by the server.
    pub crit: bool,
    /// Thrown by an item (a barrage's javelin, a bounce), not from the hand: drawn straight from
    /// where it starts, and nothing an auto-attack's throw sets off goes off again for it.
    pub extra: bool,
    /// How much it rises per meter flown (the tangent of its pitch) as it leaves, aimed up or
    /// down with the camera; 0 leaves level, as a monster's does. It falls into the ground or
    /// flies over bodies accordingly, and a thrown one drops from that line as it flies
    /// (`sim::projectile_height`).
    pub climb: f32,
    /// How far above the gameplay plane's usual the shooter's hand was as it left (how high they
    /// were: `Motion::height`), so it starts that much higher.
    pub lift: f32,
}

/// A fighter's motion: how it's moving (meters per second, `along` the gameplay plane and
/// `rise` up it), and how high it is over the plane (the ground it stands on, or the air it's
/// in: a jump, a fall off a ledge). Walking has momentum (`sim::move_player`): a run to get
/// going, a slide to a stop, little say in the air. Server-authoritative, replicated; our own
/// is predicted along with our position (`render::glide`).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct Motion {
    pub along: Vec2,
    pub rise: f32,
    pub height: f32,
    /// The tick it last came down onto the ground out of the air, or out of a roll (`None`:
    /// never): for a short while after, the ground leaves it the speed it has above a walk
    /// (`HOP_WINDOW_TICKS`).
    pub landed_at: Option<u32>,
}

impl Motion {
    /// Still, its feet `height` high, and there through this tick's fall (`sim::move_player`):
    /// held on the face of what it climbs, or put down somewhere.
    pub fn held(height: f32) -> Motion {
        Motion { along: Vec2::ZERO, rise: crate::config::RISE_GRAVITY * crate::config::TICK_DT, height, landed_at: None }
    }
}

/// What a fighter's movement runs on: one bar, spent by sprinting (`PlayerInput::sprint`) and by
/// each roll (`PlayerInput::roll`), and filling again once it has spent none for a while
/// (`STAMINA_REST_TICKS`). Stepped with its
/// movement (`sim::move_player`), each tick. Server-authoritative, replicated; our own is
/// predicted along with our position (`render::glide`). Attacks and abilities don't touch it.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Stamina {
    /// How much is left: from none (0) to a full bar (1).
    pub left: f32,
    /// The tick it last spent any.
    pub spent_at: u32,
    /// Whether it sprinted on its last step: a sprint under way runs the bar empty, one starting
    /// needs `SPRINT_RESERVE` of it.
    pub sprinting: bool,
}

impl Default for Stamina {
    /// A full bar.
    fn default() -> Self {
        Stamina { left: 1.0, spent_at: 0, sprinting: false }
    }
}

impl Stamina {
    /// One tick of it, at `tick`: whether its fighter sprints this tick, which it does if it's
    /// `asked` to (Shift held, and walking where a sprint counts: `sim::move_player_boosted`)
    /// and has it in it. Sprinting spends it; else it fills, once it has rested: from a sprint,
    /// and from a roll, which it rests from only once that's over (`rolling`).
    pub fn step(&mut self, asked: bool, rolling: bool, tick: u32) -> bool {
        use crate::config::{SPRINT_RESERVE, SPRINT_TICKS, STAMINA_REFILL_TICKS, STAMINA_REST_TICKS};
        let sprints = asked && !rolling && if self.sprinting { self.left > 0.0 } else { self.left >= SPRINT_RESERVE };
        if sprints {
            self.left = (self.left - 1.0 / SPRINT_TICKS as f32).max(0.0);
            self.spent_at = tick;
        } else if rolling {
            self.spent_at = tick;
        } else if self.left < 1.0 && tick.saturating_sub(self.spent_at) >= STAMINA_REST_TICKS {
            self.left = (self.left + 1.0 / STAMINA_REFILL_TICKS as f32).min(1.0);
        }
        self.sprinting = sprints;
        sprints
    }

    /// Pays for a roll starting at `tick` (`ROLL_COST`), if there's that much left: whether it
    /// could.
    pub fn roll(&mut self, tick: u32) -> bool {
        let pays = self.left >= crate::config::ROLL_COST;
        if pays {
            self.left -= crate::config::ROLL_COST;
            self.spent_at = tick;
        }
        pays
    }
}

/// A roll: thrown `dir` over the ground from `started_at` for `ROLL_TICKS`, at `ROLL_SPEED`
/// times its walking speed (`sim::move_player_boosted`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Roll {
    pub started_at: u32,
    pub dir: Vec2,
}

impl Roll {
    /// Whether it's still going at `tick`.
    pub fn under_way(&self, tick: u32) -> bool {
        (self.started_at..self.started_at + crate::config::ROLL_TICKS).contains(&tick)
    }

    /// How far through it is at `now` (a fractional tick, for drawing in between), from 0 to 1:
    /// `None` before it and once it's over.
    pub fn progress(&self, now: TickTime) -> Option<f32> {
        let through = ticks_since(now, self.started_at) / crate::config::ROLL_TICKS as f32;
        (0.0..1.0).contains(&through).then_some(through)
    }
}

/// A fighter's latest roll, under way or over (kept till its next: the next may start only a
/// while after it, `ROLL_LOCKOUT_TICKS`); none yet, or one cut short (held in place, dashing
/// off). Server-authoritative, replicated and shown like `Dashing`; our own is predicted along
/// with our position (`render::glide`).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default, Reflect)]
pub struct Rolling(pub Option<Roll>);

impl Rolling {
    /// The roll under way at `tick`, if one is.
    pub fn at(&self, tick: u32) -> Option<Roll> {
        self.0.filter(|roll| roll.under_way(tick))
    }

    /// Whether a new roll may start at `tick`: the last one over, and a while since.
    pub fn ready(&self, tick: u32) -> bool {
        use crate::config::{ROLL_LOCKOUT_TICKS, ROLL_TICKS};
        self.0.is_none_or(|roll| tick >= roll.started_at + ROLL_TICKS + ROLL_LOCKOUT_TICKS)
    }
}

/// Others' motion blends between updates like their position, but a height that leaps (a
/// respawn, a waygate) is taken at once.
fn lerp_motion(start: Motion, end: Motion, t: f32) -> Motion {
    if (start.height - end.height).abs() > crate::config::JUMP {
        return start;
    }
    Motion { along: start.along.lerp(end.along, t), rise: start.rise + (end.rise - start.rise) * t, height: start.height + (end.height - start.height) * t, landed_at: start.landed_at }
}

impl Projectile {
    /// Everything a newly fired projectile spawns with on the server.
    pub fn bundle(self) -> impl Bundle {
        (Name::from("Projectile"), Pos(self.origin), self)
    }
}

/// What a player wants to do: kept by the server on its fighter, changed by the `PlayerCommand`s
/// its client sends (the moment they arrive), and what the sim runs on each tick. Clients never
/// send positions, only intent.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Reflect)]
pub struct PlayerInput {
    /// Point the player right-clicked to walk to (`Map::walk_target` of the click). The sim
    /// pathfinds there; `None` stands still.
    pub move_to: Option<Vec2>,
    /// Keys held to walk (WASD, free camera): this way on the gameplay plane, overriding
    /// `move_to`. The sim normalizes it; zero means walk to `move_to` instead.
    pub walk: Vec2,
    /// Aim direction on the gameplay plane; the sim normalizes it.
    pub aim: Vec2,
    /// How much the aim rises per meter ahead (the tangent of its pitch), with the camera
    /// (`PlayerCommand::Aim`): what a shot's `climb` is. 0 is level, a monster's.
    pub climb: f32,
    /// How far to the fighter's right the camera's line of sight passes (`ACTION_SHOULDER`, less
    /// by a wall beside them; 0 in first person, and for a monster): the line a shot starts on
    /// (`sim::onto_sight`).
    pub aside: f32,
    /// Left click: auto-attack toward `aim`, if the last attack is done (else the click is
    /// dropped). Set by `PlayerCommand::Attack`, used up by the next tick.
    pub fire: bool,
    /// The attack button held down (`PlayerCommand::Draw`). For a class that shoots: its shot,
    /// once drawn (its windup over), is held so until it's let go (`sim::release_attack`).
    pub draw: bool,
    /// Space: jump, if standing on the ground (else it's dropped: `sim::move_player`): pressed
    /// since the last tick (`PlayerCommand::Jump`), used up by the next one, so a tap let go
    /// before it still jumps; or held (`jump_held`), jumping again each time it lands
    /// (`jumping`). The client's own is the key itself, held or not.
    pub jump: bool,
    /// Space held, as the client last said (`PlayerCommand::Jump`): the server's.
    pub jump_held: bool,
    /// Shift held (`PlayerCommand::Sprint`): sprint, while its keys walk it over the ground and
    /// its stamina lasts (`Stamina`), and no attack of its is winding up (`sim::walked_input`).
    #[serde(default)]
    pub sprint: bool,
    /// Q or E pressed since the last tick (`PlayerCommand::Roll`): roll this way, if it can
    /// (`sim::move_player_boosted`; else it's dropped). The sim normalizes it; zero is no roll.
    /// Used up by the next tick, as a jump's press is.
    #[serde(default)]
    pub roll: Vec2,
    /// Abilities' keys pressed since the last tick, in order (`order_cast`), each used toward its
    /// own aim. Set by `PlayerCommand::Cast`, used up by the next tick, whether or not they could
    /// be used (as in League).
    pub casts: [Option<CastOrder>; MAX_ABILITIES],
}

impl PlayerInput {
    /// Whether it's an input a client's commands could have made: every number in it a number,
    /// its aim no steeper nor further aside than a camera looks (`PlayerCommand::Aim`), and no
    /// ability ordered twice (`order_cast` keeps one order a slot). For input that didn't come
    /// by commands (a take's).
    pub fn sound(&self) -> bool {
        self.move_to.is_none_or(Vec2::is_finite)
            && self.walk.is_finite()
            && self.roll.is_finite()
            && self.aim.is_finite()
            && self.climb.abs() <= crate::config::MOST_CLIMB
            && (0.0..=crate::config::ACTION_SHOULDER).contains(&self.aside)
            && self.casts().enumerate().all(|(i, cast)| cast.aim.is_finite() && self.casts().skip(i + 1).all(|other| other.slot != cast.slot))
    }

    /// Orders the ability in `slot` used toward `aim`, after any ordered before it. Pressed again
    /// before it's used, it keeps its place in line and takes the new aim.
    pub fn order_cast(&mut self, slot: AbilitySlot, aim: Vec2) {
        let order = CastOrder { slot, aim };
        if let Some(same) = self.casts.iter_mut().flatten().find(|o| o.slot == slot) {
            *same = order;
        } else if let Some(free) = self.casts.iter_mut().find(|o| o.is_none()) {
            *free = Some(order);
        }
    }

    /// The abilities ordered used, in order.
    pub fn casts(&self) -> impl Iterator<Item = CastOrder> + '_ {
        self.casts.iter().flatten().copied()
    }

    /// Whether it jumps this tick, if it can: Space pressed since the last, or held.
    pub fn jumping(&self) -> bool {
        self.jump || self.jump_held
    }
}

/// What a client tells the server its player should do: sent when it happens. Walks, attacks,
/// jumps, sprints, rolls and draws carry the tick the client's prediction steps them from, and the server holds
/// each until that tick (`orders`), so the two agree; everything else is applied the moment it
/// arrives, and shows once the server's next update comes back.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum PlayerCommand {
    /// Walk to this point (a bot's order: players walk with `Walk`).
    MoveTo(Vec2),
    /// Stop walking.
    Stop,
    /// Keys held to walk (WASD), this way; zero when none are. Stepped from the
    /// tick given, the one the client's prediction steps it from (`render::glide`), so the two
    /// agree; a tick already past (or 0) means at once.
    Walk(Vec2, u32),
    /// Left click: auto-attack toward this aim, from the tick given, as a walk is (`Walk`), so the
    /// prediction knows when a shot starts winding up, slowing the walk (`sim::winding_speed`).
    /// Holding the button doesn't attack again: each attack is its own click, once the last one
    /// is done (the client sends one for each attack while the button is held).
    Attack(Vec2, u32),
    /// An ability's key (1, 2, 3, 4): use the ability in this slot toward this aim.
    Cast(AbilitySlot, Vec2),
    /// The aim as the camera turns (at most once a tick), its direction, its
    /// pitch (`PlayerInput::climb`) and how far right of the fighter its line passes
    /// (`PlayerInput::aside`), so an attack winding up goes off the way the player looks then,
    /// not the way they looked when it started.
    Aim(Vec2, f32, f32),
    /// Space pressed (true) or let go (false): jump, and while it's held again each time it
    /// lands (`PlayerInput::jump`). From the tick given, as a walk is (`Walk`), so the prediction
    /// jumps just when the server does. Sent as it changes.
    Jump(bool, u32),
    /// The attack button held down (true) or let go, from the tick given, as a walk is (`Walk`),
    /// so the prediction walks it as the server does: a shot is held drawn while it's down
    /// (`PlayerInput::draw`). Sent as it changes.
    Draw(bool, u32),
    /// Shift held down (true) or let go: sprint (`PlayerInput::sprint`), from the tick given, as
    /// a walk is (`Walk`), so the prediction sprints and spends its stamina just as the server
    /// does. Sent as it changes.
    Sprint(bool, u32),
    /// Q or E: roll this way (`PlayerInput::roll`: to the left or the right of where the camera
    /// looks), on the tick given, as a walk is (`Walk`), so the prediction rolls just when the
    /// server does. Each press is its own.
    Roll(Vec2, u32),
}

impl PlayerCommand {
    /// What the command does to a player's intent.
    pub fn apply(self, input: &mut PlayerInput) {
        match self {
            PlayerCommand::MoveTo(point) => {
                input.move_to = Some(point);
                input.walk = Vec2::ZERO;
                input.fire = false;
            }
            PlayerCommand::Stop => {
                input.move_to = None;
                input.fire = false;
            }
            PlayerCommand::Walk(dir, _) => {
                input.walk = dir;
                if dir != Vec2::ZERO {
                    input.move_to = None;
                }
            }
            PlayerCommand::Attack(aim, _) => {
                input.aim = aim;
                input.fire = true;
            }
            PlayerCommand::Cast(slot, aim) => input.order_cast(slot, aim),
            PlayerCommand::Aim(aim, climb, aside) => {
                input.aim = aim;
                // No steeper than the camera looks, no further aside than over the shoulder,
                // and level and straight behind for anything that isn't a number.
                input.climb = if climb.is_finite() { climb.clamp(-crate::config::MOST_CLIMB, crate::config::MOST_CLIMB) } else { 0.0 };
                input.aside = if aside.is_finite() { aside.clamp(0.0, crate::config::ACTION_SHOULDER) } else { 0.0 };
            }
            PlayerCommand::Jump(held, _) => {
                input.jump |= held;
                input.jump_held = held;
            }
            PlayerCommand::Draw(held, _) => input.draw = held,
            PlayerCommand::Sprint(held, _) => input.sprint = held,
            PlayerCommand::Roll(dir, _) => input.roll = if dir.is_finite() { dir } else { Vec2::ZERO },
        }
    }
}

/// The class picked in the room's lobby. Once the match has started, the server spawns our
/// fighter as this class when it arrives (or at the start, the last one picked before it).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct ChooseClass(pub ClassId);

/// First thing after connecting: who we were last time (kept by the browser), to be called that
/// again if the name is free, and the key we were given then (`LobbyEvent::Welcome`), to be let
/// back into a place held for us. The server answers `LobbyEvent::Welcome`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Hello {
    pub guest_name: Option<String>,
    pub rejoin: Option<u64>,
}

/// Asks about rooms, from the browser or a room's lobby. The server answers with
/// `LobbyEvent::Room`, or `LobbyEvent::Refused` saying why not.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum RoomRequest {
    /// Make a room on `map` and lead it: open to anyone, or only to those who give `password`.
    Create { name: String, mode: Mode, map: MapId, password: Option<String> },
    /// Join this room, with its password if it has one.
    Join(RoomKey, Option<String>),
    /// Join the room called this that a quick join made (never a lobby's), or make it and start
    /// it right away: for bots and tests.
    QuickJoin(String),
    /// A room of our own on this map, never listed, straight into its arena.
    Practice(MapId),
    /// A run against the waves of our own: never listed, straight into its arena.
    PlaySolo,
    Leave,
    /// Into the room's arena, once its match is on, as our picked class.
    EnterArena,
    /// Out of the arena, back to the room's lobby (still in the room).
    LeaveArena,
    /// Leader only, before the start.
    SetMode(Mode),
    /// Leader only, before the start; in practice, any time (everything starts over on it).
    SetMap(MapId),
    SetTeam(u8),
    /// Leader only.
    Start,
    /// Practice only: a target dummy at this point, the next class in turn: standing there, or
    /// (`walks`) walking back and forth along a line through it.
    PlaceDummy { at: Vec2, walks: bool },
    /// Practice only: this many slow zombies at this point, side by side in rows, coming for us.
    PlaceZombies { at: Vec2, count: u8 },
    /// Practice only: our abilities with no cooldowns of their own (ready again the moment
    /// they're used), or back to normal.
    NoCooldowns(bool),
    /// Practice only: our attacks this much faster (`PracticeHaste`), or slower below 0.
    AttackSpeed(f32),
    /// Practice only, while dead: back on our feet now instead of when `Respawning` says.
    RespawnNow,
    /// Practice only: start recording our fighter's inputs as a take (true), or stop (false),
    /// and we're handed it (`LobbyEvent::Take`). A take that runs long enough stops by itself.
    Record(bool),
    /// Practice only: a bot playing this take back, looping from where it began: its class,
    /// moves, throws and casts, to spar against. One we were handed, and kept.
    PlaceBot(Take),
    /// Waves only, near the shopkeeper: buy this item, or raise it a level.
    Buy(crate::items::Item),
    /// Waves only, near the shopkeeper: sell the item in this slot.
    Sell(u8),
    /// In a room's lobby, before the start: we're ready to (or not, again); the leader starts
    /// once everyone is. Waves only, between waves: we're ready for the next.
    Ready(bool),
    /// The name our entry on the leaderboards goes by (after `LobbyEvent::NameYourScore`).
    NameScore(String),
}

/// What the server tells a client about guests and rooms.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum LobbyEvent {
    /// Who we are, for as long as we're connected: with a key known only to us, which lets us
    /// back into our place if it's held for us after the connection drops (`Hello::rejoin`), and
    /// whether we're back in such a place now (if not, we're a new guest, in no room).
    Welcome { guest_id: u32, name: String, rejoin: u64, resumed: bool },
    /// Every room, while we're in the browser: on arrival and whenever it changes.
    RoomList(Vec<RoomSummary>),
    /// The room we're in, whenever anything in it changes.
    Room(RoomView),
    /// We're out of our room, back to the browser.
    Left(LeaveReason),
    /// A request that couldn't be done.
    Refused(String),
    /// The server won't have us just now, and why (too many connected from our network): the
    /// connection is closed right after, and trying again by ourselves would only get the same.
    TurnedAway(String),
    /// The leaderboards: the best runs against the waves for each party size
    /// (`LEADERBOARD_ROWS` of each at most), on arrival and whenever a run makes them.
    HighScores(Vec<crate::rooms::HighScore>),
    /// Our run ended, at `wave`, and is kept: `place` of all `of` runs by `size` fighters (1: the
    /// best; on the board if within `LEADERBOARD_ROWS`). We may name our entry
    /// (`RoomRequest::NameScore`); it goes by `name` until we do.
    NameYourScore { wave: u32, place: usize, of: usize, size: usize, name: String },
    /// The take we had recorded (`RoomRequest::Record`), ours to keep and hand back
    /// (`RoomRequest::PlaceBot`).
    Take(Take),
}

/// A take: a fighter's whole input over a stretch of practice, tick by tick, with the hero it
/// was played as, the map, and where it began. The server records it and hands it to whoever
/// played it; they keep it (their browser does, across reloads) and hand it back for a bot to
/// play. The server keeps none.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Take {
    pub map: crate::map::MapId,
    /// The hero's key in its class file, not its place among them: a take that's been kept a
    /// while still plays as the hero it was, or not at all if that one is gone.
    pub class: String,
    pub start: Vec2,
    pub ticks: Vec<PlayerInput>,
}

impl Take {
    /// As text, to be kept somewhere: by name throughout, so it reads back after the game has
    /// changed round it.
    pub fn to_text(&self) -> Option<String> {
        ron::to_string(self).ok()
    }

    pub fn from_text(text: &str) -> Option<Take> {
        ron::from_str(text).ok()
    }

    /// The hero it plays as, if it's a take a bot can play on `map`: recorded there, from a spot
    /// inside the playable area (anywhere a fighter can stand: in waded water or up on crates
    /// too, so not only open ground), as a hero there is, no longer than one may be, and every
    /// input in it one a client could have sent (`PlayerInput::sound`). Else why not: it comes
    /// from a client.
    pub fn playable_on(&self, map: crate::map::MapId) -> Result<ClassId, &'static str> {
        if self.map != map {
            return Err("The take was recorded on another map");
        }
        if self.ticks.is_empty() {
            return Err("The take is empty: record a new one");
        }
        if self.ticks.len() > crate::config::LONGEST_TAKE_TICKS {
            return Err("The take is too long");
        }
        if !self.start.is_finite() || map.map().edge_margin(self.start) < 0.0 || !self.ticks.iter().all(PlayerInput::sound) {
            return Err("The take couldn't be read: record a new one");
        }
        ClassId::by_key(&self.class).and_then(ClassId::pickable).ok_or("The take's hero is gone: record a new one")
    }
}

/// Reliable, ordered channel for the few messages we send.
pub struct Reliable;

/// Reliable channel of its own for a take going either way (`LobbyEvent::Take`,
/// `RoomRequest::PlaceBot`): one is many packets, and on `Reliable` every command and lobby
/// message after it would wait in line until the whole of it was through.
pub struct Takes;

pub struct ProtocolPlugin;

impl Plugin for ProtocolPlugin {
    fn build(&self, app: &mut App) {
        app.add_channel::<Reliable>(ChannelSettings {
            mode: ChannelMode::OrderedReliable(ReliableSettings::default()),
            ..default()
        })
        .add_direction(NetworkDirection::Bidirectional);
        app.add_channel::<Takes>(ChannelSettings {
            mode: ChannelMode::OrderedReliable(ReliableSettings::default()),
            ..default()
        })
        .add_direction(NetworkDirection::Bidirectional);
        app.register_message::<PlayerCommand>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<ChooseClass>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<Hello>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<RoomRequest>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<LobbyEvent>().add_direction(NetworkDirection::ServerToClient);

        app.component::<PlayerId>().replicate();
        app.component::<ClassId>().replicate();
        app.component::<Team>().replicate();
        app.component::<Health>().replicate();
        app.component::<Chilled>().replicate();
        app.component::<RecentHits>().replicate();
        app.component::<Hasted>().replicate();
        app.component::<Frenzy>().replicate();
        app.component::<Fury>().replicate();
        app.component::<PracticeHaste>().replicate();
        app.component::<Pickup>().replicate();
        app.component::<MaxHealth>().replicate();
        app.component::<crate::items::Satchel>().replicate();
        app.component::<Elite>().replicate();
        app.component::<Shopkeeper>().replicate();
        app.component::<Downed>().replicate();
        app.component::<Respawning>().replicate();
        app.component::<Fx>().replicate();
        app.component::<Waygate>().replicate();
        // Others' fighters are interpolated (smooth, a little in the past); our own isn't: the
        // render client predicts it ahead (`render::glide`), and a headless one shows it as the
        // server last said it was.
        app.component::<Pos>().replicate().add_interpolation_with(lerp_or_jump);
        app.component::<Walking>().replicate();
        app.component::<AttackState>().replicate().add_interpolation_with(hold);
        app.component::<LastSwing>().replicate().add_interpolation_with(hold);
        app.component::<Cooldowns>().replicate().add_interpolation_with(hold);
        app.component::<Dashing>().replicate().add_interpolation_with(hold);
        app.component::<Motion>().replicate().add_interpolation_with(lerp_motion);
        app.component::<Stamina>().replicate();
        app.component::<Rolling>().replicate().add_interpolation_with(hold);
        // Projectiles fly on rails: clients draw them from this alone (`sim::projectile_pos`).
        app.component::<Projectile>().replicate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{FRENZY_BASE, FRENZY_MOST, FRENZY_PER_KILL, FRENZY_TICKS};

    /// The attack button's hold sets whether it's held, and drops no click.
    #[test]
    fn the_attack_button_held_or_let_go_is_held_or_not() {
        let mut input = PlayerInput { move_to: Some(Vec2::X), ..default() };
        PlayerCommand::Attack(Vec2::Y, 0).apply(&mut input);
        PlayerCommand::Draw(true, 7).apply(&mut input);
        assert!(input.draw && input.fire && input.move_to.is_some());
        PlayerCommand::Draw(false, 9).apply(&mut input);
        assert!(!input.draw && input.fire, "let go, still held");
    }

    /// Space held jumps on every tick, let go it doesn't on the next, and a tap let go before a
    /// tick sees it still jumps on that one, once (the server uses up a press each tick).
    #[test]
    fn space_held_jumps_every_tick_and_a_tap_once() {
        let tick = |input: &mut PlayerInput| std::mem::take(&mut input.jump) || input.jump_held;
        let mut input = PlayerInput::default();
        PlayerCommand::Jump(true, 0).apply(&mut input);
        assert!(tick(&mut input) && tick(&mut input) && tick(&mut input), "held, but not jumping");
        PlayerCommand::Jump(false, 0).apply(&mut input);
        assert!(!tick(&mut input), "let go, still jumping");
        PlayerCommand::Jump(true, 0).apply(&mut input);
        PlayerCommand::Jump(false, 0).apply(&mut input);
        assert!(tick(&mut input) && !tick(&mut input), "a tap doesn't jump just once");
    }

    #[test]
    fn frenzy_builds_while_the_kills_keep_coming_and_is_lost_to_a_pause() {
        let first = Frenzy::default().after_kill(100);
        assert!((first.strength - FRENZY_BASE).abs() < 1e-6 && first.until - first.from == FRENZY_TICKS);
        // Whole till it's up, then gone.
        assert_eq!(first.at(first.until as TickTime - 0.5), first.strength);
        assert_eq!((first.at(99.0), first.at(first.until as TickTime)), (0.0, 0.0));
        // A kill while it lasts adds to it and starts its time again.
        let second = first.after_kill(first.until - 1);
        assert!((second.strength - FRENZY_BASE - FRENZY_PER_KILL).abs() < 1e-6 && second.until == first.until - 1 + FRENZY_TICKS);
        assert_eq!((first.kills(100.0), second.kills(second.from as TickTime), second.kills(second.until as TickTime)), (1, 2, 0));
        // One after it's run out is a first kill again.
        assert_eq!(second.after_kill(second.until).strength, FRENZY_BASE);
        // However long the kills keep coming, no more than the most.
        let long = (0..500).fold(Frenzy::default(), |frenzy, kill| frenzy.after_kill(100 + kill));
        assert_eq!(long.strength, FRENZY_MOST);
        // A stone's isn't built on, and fades as it did.
        let stone = Frenzy { from: 100, until: 200, strength: 0.4, steady: false };
        assert!((stone.at(150.0) - 0.2).abs() < 1e-6);
        assert_eq!(stone.after_kill(150).strength, FRENZY_BASE);
    }

    #[test]
    fn a_hasted_swing_is_quicker() {
        let attack = &crate::classes::ClassId(0).def().attack;
        let plain = Swing { started_at: 0, dir: Vec2::X, quick: false, hastened: false, haste: 0.0, primed: false, held: 0, aside: 0.0 };
        let hasted = Swing { haste: 0.3, ..plain };
        assert!(hasted.windup_ticks(attack) < plain.windup_ticks(attack));
        assert!(hasted.ready_at(attack) < plain.ready_at(attack));
    }
}
