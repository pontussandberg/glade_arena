//! Combat feedback: a health bar over every other fighter (with a cast bar under it from when an attack
//! goes off until the next is ready, while `CAST_BAR_SHOWN`), the health lost lingering on the bar a moment before it drains (gold, longer, and
//! with the bar popping on a crit), our own health bar low on the screen instead, our stamina
//! along its top with what it just spent lingering the same way, a
//! damage number when one takes damage (as big as the blow,
//! thrown up and falling; a crit's bigger and golden; what we take ourselves is a number in our
//! own bar instead, where the health went, its frame flashing on a crit), a green number when
//! one is healed, and dead fighters disappearing until they respawn.

use arena_shared::config::TICK_HZ;
use arena_shared::protocol::*;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use lightyear::core::time::TickInstant;
use lightyear::interpolation::timeline::InterpolationTimeline;
use lightyear::prelude::client::RemoteTimeline;
use lightyear::prelude::*;

use crate::Me;

use crate::camera::CameraPlaced;
use crate::arena::{palette, to_gameplay};
use crate::render::{Relation, shown, ui_text};
use crate::rects::Rects;
use crate::render::GameUi;
use crate::rooms::Screen;

pub struct FeedbackPlugin;

impl Plugin for FeedbackPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(crate::rects::RectsPlugin);
        app.init_resource::<BarHits>();
        app.add_systems(Startup, spawn_world_ui);
        app.add_systems(
            Update,
            (
                add_bars,
                draw_bars.in_set(CameraPlaced).run_if(in_state(Screen::InGame)),
                react_to_hits,
                hide_the_dead,
                spawn_damage_numbers,
                float_damage_numbers.in_set(CameraPlaced).after(draw_bars).run_if(in_state(Screen::InGame)),
                show_bar_hits.after(spawn_damage_numbers).after(draw_bars).run_if(in_state(Screen::InGame)),
            ),
        );
    }
}

/// A player's bar size in pixels.
const BAR_SIZE: Vec2 = Vec2::new(96.0, 14.0);
/// A monster's (a zombie's): shorter and thinner, so it never reads as a player's.
const MONSTER_BAR_SIZE: Vec2 = Vec2::new(38.0, 5.0);

/// The size of `class`'s health bar: a player's, or a monster's (a class no one picks).
fn bar_size(class: ClassId, elite: bool) -> Vec2 {
    let def = class.def();
    match () {
        _ if def.playable => BAR_SIZE,
        _ if def.is_boss() => MONSTER_BAR_SIZE * Vec2::new(2.2, 1.4),
        _ if elite => MONSTER_BAR_SIZE * Vec2::new(1.4, 1.2),
        _ => MONSTER_BAR_SIZE,
    }
}
/// The cast bar hangs right under the health bar, as wide and a bit thinner.
const CAST_BAR_HEIGHT: f32 = 6.0;
/// Whether the cast bar is drawn at all, under anyone's health bar: off for now.
const CAST_BAR_SHOWN: bool = false;
/// Our own stamina lies along the top of our health bar, as wide: its fill this share as thick
/// as the health bar's fill (what's seen of each, inside its frame).
const STAMINA_BAR_SHARE: f32 = 0.25;
/// Our own bars are on the screen, in every view, and nothing hangs over our own fighter's
/// head: the health bar's size (about as thick as the item bar it stands over; the stamina bar
/// lies along its top), in pixels, and how far up from the bottom of the screen its foot is
/// (clear of the item bar).
const HUD_BAR_SIZE: Vec2 = Vec2::new(340.0, 36.0);
const HUD_BAR_BOTTOM: f32 = 166.0;
/// Stamina spent at once, this much of the bar or more, is a chunk its trail holds for
/// (`update_trail`): a roll's cost is, a sprint's step-by-step drain isn't.
const STAMINA_CHUNK: f32 = arena_shared::config::ROLL_COST / 2.0;
/// A mark across the health bar every this much health, for scale.
const HP_PER_TICK: i32 = 25;
/// About the most marks a bar has, and how close together (pixels) they may be.
const MOST_TICKS: i32 = 12;
const TICK_GAP: f32 = 5.0;
/// Health just lost stays on the bar as a pale chunk: white at the hit, paling to `SUN` over
/// `TRAIL_HOLD` seconds (each new hit starts it over, so a combo adds up), then draining to the
/// health left, closing `TRAIL_DRAIN` of the gap a second (eased: fast, then settling).
const TRAIL_HOLD: f32 = 0.225;
const TRAIL_DRAIN: f32 = 10.0;
/// A crit's trail starts flame-gold (like its number) and holds `CRIT_TRAIL_HOLD` instead, and
/// the bar pops `CRIT_BAR_POP` bigger, settling over `CRIT_BAR_POP_SECONDS`.
const CRIT_TRAIL_HOLD: f32 = 0.6;
const CRIT_BAR_POP: f32 = 0.15;
const CRIT_BAR_POP_SECONDS: f32 = 0.15;
/// What we take ourselves shows as a number in our own health bar (`BarHits`): its text size in
/// pixels (plain, and a crit's), how far it keeps from the fill's end and from the bar's own
/// (pixels), and how long it takes to fade out once the trail under it lets go. A crit on us
/// flashes our bar's frame flame-gold for `CRIT_FLASH_SECONDS`, a rim that much wider (pixels)
/// flashing around it; its number stands on a dark plate that much wider than it (pixels), to
/// read over its own flame-gold trail.
const BAR_NUMBER_SIZE: (f32, f32) = (20.0, 27.0);
const BAR_NUMBER_GAP: f32 = 5.0;
const BAR_NUMBER_FADE: f32 = 0.45;
const CRIT_FLASH_SECONDS: f32 = 0.4;
const CRIT_FLASH_RIM: f32 = 2.0;
const CRIT_NUMBER_PLATE: f32 = 4.0;
/// Damage under this doesn't flinch the body (`rig::HitSquash`) or spark: a damage-over-time
/// pulse counts, but only a real blow rocks the figure.
const SQUASH_DAMAGE: i32 = 4;

/// Damage numbers: text size in pixels, from the smallest blow's up to the size of one of
/// `NUMBER_FULL_DAMAGE` or more (`number_scale`; a crit's bigger again by `CRIT_NUMBER_GROWTH`, and popping in
/// bigger still by `CRIT_POP`, settling over the first `CRIT_POP_PART` of its life), how long
/// one shows (fading out over the last `NUMBER_FADE_PART`), and how far apart numbers landing
/// together spread sideways. Each is thrown up off the health bar (`NUMBER_THROW`, pixels a
/// second) a little to one side of straight up (up to `NUMBER_TILT` radians), slows, and falls
/// back under `NUMBER_GRAVITY` (pixels a second, a second).
const NUMBER_SIZE: (f32, f32) = (15.0, 40.0);
const NUMBER_FULL_DAMAGE: f32 = 80.0;
const CRIT_NUMBER_GROWTH: f32 = 1.3;
const CRIT_POP: f32 = 0.6;
const CRIT_POP_PART: f32 = 0.15;
const NUMBER_SECONDS: f32 = 0.9;
/// Plain damage to one fighter landing this soon (seconds) after its last number adds to that
/// number instead of floating up a new one, so a flurry (arcs, bursts, a barrage) reads as one.
const NUMBER_MERGE_SECONDS: f32 = 0.25;
const CRIT_NUMBER_SECONDS: f32 = 1.2;
const NUMBER_FADE_PART: f32 = 0.4;
const NUMBER_SPREAD: f32 = 14.0;
const NUMBER_THROW: f32 = 290.0;
const NUMBER_TILT: (f32, f32) = (0.05, 0.1);
const NUMBER_GRAVITY: f32 = 800.0;

/// How big a number for `amount` is, as a share of the biggest (`NUMBER_SIZE`): its text is laid
/// out at that size and scaled down, so there are only ever a couple of font sizes (each one
/// costs a font atlas of its own).
fn number_scale(amount: i32) -> f32 {
    let heft = (amount as f32 / NUMBER_FULL_DAMAGE).clamp(0.0, 1.0).powf(0.7);
    (NUMBER_SIZE.0 + (NUMBER_SIZE.1 - NUMBER_SIZE.0) * heft) / NUMBER_SIZE.1
}

/// How the number for the hit `seq` is thrown (pixels a second, right and up): a little to one
/// side of straight up (`NUMBER_TILT`), which and how far picked from the hit.
fn number_throw(seq: u32) -> Vec2 {
    let r = |k: u32| crate::swish::noise(seq, k);
    let tilt = (NUMBER_TILT.0 + (NUMBER_TILT.1 - NUMBER_TILT.0) * r(1)) * if r(2) < 0.5 { -1.0 } else { 1.0 };
    Vec2::new(tilt.sin(), tilt.cos()) * NUMBER_THROW
}

/// How far (pixels, right and up) a number thrown at `throw` has flown `age` seconds on: up and
/// a little aside, slowing, then falling (`NUMBER_GRAVITY`).
fn number_flown(throw: Vec2, age: f32) -> Vec2 {
    throw * age - Vec2::Y * NUMBER_GRAVITY * age * age / 2.0
}

/// A bar's trail (`update_trail`): how much the trail still shows, as a fraction of a full bar;
/// how full the bar was last frame, to tell a new drop; when the last drop it holds for landed;
/// and (a health bar's) when the last crit we saw (`CritAt`) landed, and whether the trail still
/// shows one (until it has drained).
#[derive(Clone, Copy)]
struct Trail {
    fraction: f32,
    last: f32,
    hit_at: f32,
    crit_at: f32,
    crit: bool,
}

impl Trail {
    /// Of a full bar, nothing lost.
    const FULL: Trail = Trail { fraction: 1.0, last: 1.0, hit_at: 0.0, crit_at: 0.0, crit: false };

    /// The trail's color at `now`: white at the drop (flame-gold at a crit), paling to `SUN`
    /// over its hold.
    fn color(&self, now: f32) -> Color {
        let (start, hold) = if self.crit { (palette::TORCH_FLAME, CRIT_TRAIL_HOLD) } else { (Color::WHITE, TRAIL_HOLD) };
        start.mix(&palette::SUN, ((now - self.hit_at) / hold).min(1.0))
    }
}

/// On a fighter with bars (`draw_bars`): its health bar's trail.
#[derive(Component)]
struct HealthTrail(Trail);

/// On a fighter with bars: its stamina bar's trail, kept up for our own (`draw_bars`), whose
/// stamina alone is shown.
#[derive(Component)]
pub(crate) struct StaminaTrail(Trail);

impl StaminaTrail {
    /// How much of the bar the trail shows, and in what color, at `now` (`Time::elapsed_secs`):
    /// for the bar in the corner frame (`stat_frame`).
    pub(crate) fn shown(&self, now: f32) -> (f32, Color) {
        (self.0.fraction, self.0.color(now))
    }
}

/// On a fighter with bars: whether a wall, a roof or a hill hides them from the camera
/// (`Map::sight_meets`), as last looked (`None` before the first look). Looked again only every
/// `SIGHT_FRAMES` frames, each fighter on frames of its own, as a crowd's every bar is looked at.
#[derive(Component, Default)]
struct BarSight(Option<bool>);
const SIGHT_FRAMES: u32 = 4;

/// On a fighter with bars: how high over its feet its body is carried, evened out over a few
/// steps (`BAR_STEADY_SECONDS`). Its bar hangs over that, not over the body itself, which a walk
/// bobs up and down with every step (and the bar with it, before).
#[derive(Component, Default)]
struct BarLift(Option<f32>);
const BAR_STEADY_SECONDS: f32 = 0.6;

/// On a fighter with bars: where in the world its health bar's middle hangs, as `draw_bars`
/// last worked it out (`None` before it has): what's thrown up off the bar starts from there
/// (`float_damage_numbers`). Our own has none: our bars are on the screen.
#[derive(Component, Default)]
struct BarAt(Option<Vec3>);

/// When this fighter last took a crit we showed a number for.
#[derive(Component)]
struct CritAt(f32);

/// The last health we showed for this fighter, to tell a hit from a heal or a respawn.
#[derive(Component)]
struct ShownHealth(i32);

/// The running number (`RecentHits::seq`) of the last hit on this fighter we showed a number for.
#[derive(Component)]
struct ShownHits(u32);

/// What we just took, shown as one number in our own health bar (`show_bar_hits`): how much it
/// adds up to, whether a crit is in it, and when the last of it landed.
#[derive(Resource, Default)]
struct BarHits {
    amount: i32,
    crit: bool,
    at: f32,
}

impl BarHits {
    /// How long the trail under the number holds (`update_trail`): what lands on us meanwhile
    /// adds to the number, and then it fades.
    fn hold(&self) -> f32 {
        if self.crit { CRIT_TRAIL_HOLD } else { TRAIL_HOLD }
    }

    /// A hit on us at `now`: added to the number while it holds, so a flurry reads as one (a
    /// crit among it making it a crit's), or a number of its own once the last is fading.
    fn take(&mut self, amount: i32, crit: bool, now: f32) {
        if now - self.at >= self.hold() {
            (self.amount, self.crit) = (0, false);
        }
        self.amount += amount;
        self.crit |= crit;
        self.at = now;
    }

    /// How solid the number is at `now`: whole while it holds, then fading out (`BAR_NUMBER_FADE`).
    fn alpha(&self, now: f32) -> f32 {
        if self.amount == 0 {
            return 0.0;
        }
        (1.0 - (now - self.at - self.hold()) / BAR_NUMBER_FADE).clamp(0.0, 1.0)
    }
}

/// How far from a health bar's left end (pixels) a number `text` wide starts in a bar `width`
/// wide that is `health` full: just right of the fill's end, where the health it tells of
/// went, but never off the bar's own end.
fn bar_number_left(health: f32, text: f32, width: f32) -> f32 {
    (width * health.clamp(0.0, 1.0) + BAR_NUMBER_GAP).min(width - text - BAR_NUMBER_GAP).max(BAR_NUMBER_GAP)
}

/// The number in our own health bar (`BarHits`): one text, there from the start.
#[derive(Component)]
struct BarHitNumber;

/// A damage number thrown up from over `player`'s health bar, from `born` for `lasts` seconds.
#[derive(Component)]
struct DamageNumber {
    player: Entity,
    born: f32,
    lasts: f32,
    crit: bool,
    /// Sideways from the bar's center, in pixels.
    dx: f32,
    /// How fast it's thrown (pixels a second, right and up), a little off straight up.
    throw: Vec2,
    /// How big it's drawn, as a share of its text's size (`number_scale`).
    scale: f32,
    /// For plain damage, how much it shows, for more landing on it (`NUMBER_MERGE_SECONDS`).
    merges: Option<i32>,
}

/// What floats over the fighters: their damage numbers under one screen-filling `GameUi` root,
/// and their bars drawn just over it (`draw_bars`), so it's all hidden outside the arena, where
/// others can still be fighting.
#[derive(Component)]
struct WorldUi;

fn spawn_world_ui(mut commands: Commands) {
    commands
        .spawn((
            WorldUi,
            GameUi,
            Node { position_type: PositionType::Absolute, width: percent(100.0), height: percent(100.0), ..default() },
        ))
        .with_child((
            BarHitNumber,
            ui_text("", BAR_NUMBER_SIZE.0, palette::ENEMY),
            TextShadow { offset: Vec2::splat(1.5), color: palette::ui::PANEL },
            Node { position_type: PositionType::Absolute, ..default() },
            Visibility::Hidden,
        ));
}

/// Each fighter gets its bars once it has a body. The shopkeeper has none: no one can hurt them.
fn add_bars(mut commands: Commands, new: Query<Entity, (With<PlayerId>, Added<Mesh3d>, Without<Shopkeeper>)>) {
    for fighter in &new {
        commands.entity(fighter).insert((HealthTrail(Trail::FULL), StaminaTrail(Trail::FULL), BarSight::default(), BarLift::default(), BarAt::default()));
    }
}

/// How much health a bar's marks are apart: every `HP_PER_TICK`, or for a tough one (or on a
/// small bar) every so many of them, so the marks don't run together: about `MOST_TICKS` of
/// them at most, and none closer than `TICK_GAP` pixels on a bar `width` wide.
fn tick_every(max_hp: i32, width: f32) -> i32 {
    let tough = max_hp / (HP_PER_TICK * MOST_TICKS);
    let close = (TICK_GAP * max_hp as f32 / (width * HP_PER_TICK as f32)).ceil() as i32;
    HP_PER_TICK * tough.max(close).max(1)
}

/// How far over the top of a fighter's head its health bar's middle is (meters).
const BAR_OVER_HEAD: f32 = 0.3;

/// Where a fighter of `class`, drawn `size` big and put down at `at`, has its health bar: a set
/// way over the top of its head, as tall as its figure stands (`rig::figure_top`).
fn bar_over(at: Vec3, class: ClassId, size: f32) -> Vec3 {
    at + Vec3::Y * (crate::rig::figure_top(class.def().figure()) * size + BAR_OVER_HEAD)
}

/// How far behind the latest state from the server our own fighter's timeline runs, in ticks:
/// enough that the next update is (almost) always in by the time it's needed, however unevenly
/// they arrive. The prediction steps on ahead from it (`render::predict_me`); the attack clock
/// stays on it.
pub(crate) const ME_BEHIND_TICKS: f32 = 1.0;

/// The server tick our latest news from it is from, advancing smoothly with real time between
/// packets (`advance_latest_clock`): a packet from tick T arrives about when this reads T.
#[derive(Resource, Default)]
pub(crate) struct LatestClock {
    tick: Option<TickTime>,
    /// The tick of the latest packet from the server.
    pub(crate) latest: Option<u32>,
}

/// How hard each new packet pulls the clock toward its tick (a little: arrivals are uneven), and
/// how far off it may be before it's set straight there instead (after a stall, at the start).
const CLOCK_PULL: TickTime = 0.1;
const CLOCK_SNAP_TICKS: TickTime = 4.0;

pub(crate) fn advance_latest_clock(time: Res<Time<Real>>, remote: Query<&RemoteTimeline, With<Client>>, mut clock: ResMut<LatestClock>) {
    let Some(latest) = remote.single().ok().and_then(|r| r.last_received_tick()).map(|t| t.0) else { return };
    let mut tick = clock.tick.map_or(latest as TickTime, |t| t + time.delta_secs_f64() * TICK_HZ as TickTime);
    if clock.latest != Some(latest) {
        let off = latest as TickTime - tick;
        tick = if off.abs() > CLOCK_SNAP_TICKS { latest as TickTime } else { tick + off * CLOCK_PULL };
    }
    (clock.tick, clock.latest) = (Some(tick), Some(latest));
}

/// "Now" in fractional ticks, on the timeline a fighter is shown on, to compare with its
/// `AttackState`. Ours: `LatestClock` less `ME_BEHIND_TICKS`. Others' are interpolated (their
/// windup plays out in step with their delayed position). Projectiles go by ours, so a shot
/// coming at us is drawn where it is relative to us.
#[derive(SystemParam)]
pub(crate) struct AttackClock<'w> {
    latest: Option<Res<'w, LatestClock>>,
    interpolation: Option<Res<'w, InterpolationTimeline>>,
}

impl AttackClock<'_> {
    pub(crate) fn now(&self, me: bool) -> TickTime {
        let ticks = |t: TickInstant| t.tick().0 as TickTime + t.overstep().to_f32() as TickTime;
        let mine = self.latest.as_ref().and_then(|c| c.tick).map(|t| t - ME_BEHIND_TICKS as TickTime);
        match (&self.interpolation, mine) {
            (Some(timeline), _) if !me => ticks(timeline.now),
            (_, Some(mine)) => mine,
            (Some(timeline), None) => ticks(timeline.now),
            (None, None) => 0.0,
        }
    }

    /// The tick of the latest packet from the server: what a state that just arrived is from.
    pub(crate) fn latest_tick(&self) -> Option<u32> {
        self.latest.as_ref().and_then(|c| c.latest)
    }
}

/// A fighter's bars as `draw_bars` draws them: where the health bar's middle is on screen and how
/// big it is (pixels), how much bigger it pops for a crit, how full it is and its trail, in what
/// colors, its marks (every `per_tick` of `max_hp`), how full the cast bar under it is while
/// the attack recovers, and (ours) the stamina bar along its top.
struct Bar {
    middle: Vec2,
    size: Vec2,
    pop: f32,
    health: f32,
    trail: f32,
    fill_color: LinearRgba,
    trail_color: LinearRgba,
    /// How much of a crit's flash is on its frame (ours alone flashes).
    flash: f32,
    per_tick: i32,
    max_hp: i32,
    cast: Option<f32>,
    /// Our stamina: our own bar alone has it.
    stamina: Option<StaminaBar>,
}

/// The stamina bar lying along a health bar's top: how full it is and its trail, in what color,
/// and how thick the bar is (pixels).
struct StaminaBar {
    left: f32,
    trail: f32,
    trail_color: LinearRgba,
    height: f32,
}

/// Where the middle of our own health bar is on a screen of `view` (pixels): in the middle, its
/// foot clear of the item bar (`HUD_BAR_BOTTOM`).
fn hud_bar_middle(view: Vec2) -> Vec2 {
    Vec2::new(view.x / 2.0, view.y - HUD_BAR_BOTTOM - HUD_BAR_SIZE.y / 2.0)
}

/// Every fighter's bars drawn over it, the nearest over the rest, just over `WorldUi` (so under
/// the damage numbers) as flat rectangles (`Rects`), not UI nodes: a crowd's bars as nodes made
/// Bevy go over every one of them every frame. None while a wall, a roof or a hill is between
/// the camera and them (`Map::sight_meets`), nor while they're dead, nor outside the arena
/// (`WorldUi` hidden). The cast bar goes by `AttackClock`. Our own aren't over our head: they're
/// drawn low on the screen instead (`hud_bar_middle`), in every view, bigger, and over the rest;
/// a crit on us flashes their frame where another's bar pops.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn draw_bars(
    time: Res<Time>,
    frame: Res<bevy::diagnostic::FrameCount>,
    clock: AttackClock,
    map: Option<Res<crate::rooms::CurrentMap>>,
    camera: Single<(&Camera, &GlobalTransform), With<crate::camera::CameraRig>>,
    world_ui: Single<(Entity, &InheritedVisibility), With<WorldUi>>,
    mut fighters: Query<(
        Entity,
        &Transform,
        &ClassId,
        Option<&Health>,
        Option<&CritAt>,
        &AttackState,
        Has<Me>,
        (Option<&MaxHealth>, Has<Elite>, Option<&Relation>),
        (&mut HealthTrail, &mut StaminaTrail, &mut BarSight, &mut BarLift, &mut BarAt, Option<&Motion>, Option<&Chilled>),
        (Option<&arena_shared::protocol::Stamina>, Option<&crate::render::PredictedWalk>),
    )>,
    mut rects: ResMut<Rects>,
    mut shown: Local<Vec<(f32, Bar)>>,
) {
    let (camera, camera_transform) = *camera;
    let (world_ui, world_ui_shown) = *world_ui;
    rects.over(world_ui);
    let now = time.elapsed_secs();
    let eye = camera_transform.translation();
    shown.clear();
    for (fighter, body, class, health, crit_at, attack, is_me, (max, elite, relation), (mut trail, mut stamina_trail, mut sight, mut lift, mut bar_at, motion, chilled), (stamina, predicted)) in &mut fighters {
        let trail = &mut trail.0;
        let max_hp = max.map_or(class.def().max_hp, |m| m.0);
        let health_fraction = health.map_or(1.0, |h| h.0 as f32 / max_hp as f32);
        update_trail(trail, health_fraction, crit_at.map(|c| c.0), now, time.delta_secs(), 0.0);
        // As our fighter is predicted to have it, like the bar in the corner frame; its trail
        // holds for a roll's chunk and only follows a sprint's drain.
        let stamina = is_me.then(|| predicted.map(|predicted| predicted.stamina).or(stamina.map(|stamina| stamina.left))).flatten();
        if let Some(left) = stamina {
            update_trail(&mut stamina_trail.0, left, None, now, time.delta_secs(), STAMINA_CHUNK);
        }
        // Nothing to draw: and once there is again, its bar is in its place at once, looked
        // at afresh.
        if !health.is_none_or(Health::alive) || !world_ui_shown.get() {
            (lift.0, sight.0) = (None, None);
            continue;
        }
        let bar = |middle: Vec2, size: Vec2, pop: f32, flash: f32| Bar {
            middle,
            size,
            pop,
            flash,
            health: health_fraction,
            trail: trail.fraction,
            // Ours in a color of its own, whoever else's goes by who they are to us.
            fill_color: if is_me { HEALTH_INK.into() } else { relation.copied().unwrap_or(Relation::of(false, false)).color().into() },
            trail_color: trail.color(now).into(),
            per_tick: tick_every(max_hp, size.x),
            max_hp,
            // The attack timer, once the attack has gone off (the windup only shows in the
            // fighter, and a cancelled one shows nothing): full as it goes off, draining from
            // the right until the next attack may start.
            cast: attack.swing.filter(|_| CAST_BAR_SHOWN && attack.released()).map(|swing| 1.0 - swing.cooldown_progress(clock.now(is_me), &class.def().attack)),
            stamina: stamina.map(|left| StaminaBar { left, trail: stamina_trail.0.fraction, trail_color: stamina_trail.0.color(now).into(), height: stamina_bar_height(size) }),
        };
        // Ours on the screen, over the item bar, drawn last, over every other.
        if is_me {
            if let Some(middle) = camera.logical_viewport_size().map(hud_bar_middle) {
                let flash = if trail.crit_at > 0.0 { (1.0 - (now - trail.crit_at) / CRIT_FLASH_SECONDS).max(0.0) } else { 0.0 };
                shown.push((0.0, bar(middle, HUD_BAR_SIZE, 1.0, flash)));
            }
            continue;
        }
        let height = crate::rig::drawn_size(*class, elite);
        // Over where its feet are, as high as its body is carried on the whole: a jump or a
        // fall takes the bar along at once, a step's bob doesn't.
        // (A knock-up takes it along at once too: it's part of where the feet are.)
        let knocked_up = chilled.map_or(0.0, |chilled| crate::render::knocked_up(chilled, clock.now(is_me)));
        let feet = map.as_ref().map(|map| crate::render::shown_height(map.map(), motion, predicted, to_gameplay(body.translation)) + knocked_up);
        let steady = match feet {
            Some(feet) => {
                let carried = body.translation.y - feet;
                let evened = lift.0.map_or(carried, |was| was + (carried - was) * (time.delta_secs() / BAR_STEADY_SECONDS).min(1.0));
                lift.0 = Some(evened);
                body.translation.with_y(feet + evened)
            }
            None => body.translation,
        };
        let over = bar_over(steady, *class, height);
        bar_at.0 = Some(over);
        let hidden = map.as_ref().is_some_and(|map| {
            if sight.0.is_none() || frame.0.wrapping_add(fighter.index_u32()) % SIGHT_FRAMES == 0 {
                sight.0 = Some(map.map().sight_meets((to_gameplay(eye), eye.y), (to_gameplay(over), over.y)));
            }
            sight.0 == Some(true)
        });
        if !hidden && let Ok(middle) = camera.world_to_viewport(camera_transform, over) {
            let pop = 1.0 + CRIT_BAR_POP * (1.0 - (now - trail.crit_at) / CRIT_BAR_POP_SECONDS).max(0.0).powi(2);
            shown.push((eye.distance(over), bar(middle, bar_size(*class, elite), pop, 0.0)));
        }
    }
    shown.sort_by(|a, b| b.0.total_cmp(&a.0));
    let scale = camera.target_scaling_factor().unwrap_or(1.0);
    let inks = BarInks::new();
    for (_, bar) in shown.iter() {
        draw_bar(&mut rects, bar, &inks, scale);
    }
}

/// Our own health bar's fill, and our stamina bar's: green and yellow, told apart at a glance
/// from each other and from everyone else's bars.
const HEALTH_INK: Color = Color::srgb(0.36, 0.78, 0.42);
const STAMINA_INK: Color = Color::srgb(0.96, 0.80, 0.22);

/// How thick the stamina bar along the top of a health bar of `size` is, frame and all: its fill a share
/// (`STAMINA_BAR_SHARE`) of the health bar's fill, each a frame's two edges thinner than its bar.
fn stamina_bar_height(size: Vec2) -> f32 {
    ((size.y - 2.0) * STAMINA_BAR_SHARE).round() + 2.0
}

/// The colors every bar is drawn in, made linear once for all of them.
struct BarInks {
    border: LinearRgba,
    inside: LinearRgba,
    mark: LinearRgba,
    cast: LinearRgba,
    stamina: LinearRgba,
    crit: LinearRgba,
}

impl BarInks {
    fn new() -> Self {
        BarInks {
            border: palette::ui::PANEL.into(),
            inside: palette::ui::PANEL.with_alpha(0.8).into(),
            mark: palette::ui::PANEL.with_alpha(0.85).into(),
            cast: palette::SUN.into(),
            stamina: STAMINA_INK.into(),
            crit: palette::TORCH_FLAME.into(),
        }
    }
}

/// `bar`'s rectangles, laid out as the UI would lay out a node of that size with a border, its
/// fills, marks and cast bar in it: from its top left (`(0, 0)`, in pixels before `scale`) on a
/// whole pixel, growing from its middle as it pops.
fn draw_bar(rects: &mut Rects, bar: &Bar, inks: &BarInks, scale: f32) {
    let corner = ((bar.middle - bar.size / 2.0) * scale).round();
    let middle = corner + bar.size / 2.0 * scale;
    let at = |p: Vec2| middle + (p - bar.size / 2.0) * bar.pop * scale;
    let mut rect = |from: Vec2, to: Vec2, color: LinearRgba| {
        let (from, to) = (at(from), at(to));
        rects.push((from.x, from.y), (to.x, to.y), color);
    };
    // A crit's flash: a rim around the bars, stamina's and all, fading, and their frames in its
    // color, going back to their own.
    let border = if bar.flash > 0.0 {
        let (from, to) = (Vec2::new(0.0, bar.stamina.as_ref().map_or(0.0, |stamina| 1.0 - stamina.height)), bar.size);
        let (out, rim) = (Vec2::splat(CRIT_FLASH_RIM), inks.crit.with_alpha(bar.flash));
        rect(from - out, Vec2::new(to.x + out.x, from.y), rim);
        rect(Vec2::new(from.x - out.x, to.y), to + out, rim);
        rect(Vec2::new(from.x - out.x, from.y), Vec2::new(from.x, to.y), rim);
        rect(Vec2::new(to.x, from.y), Vec2::new(to.x + out.x, to.y), rim);
        inks.border.mix(&inks.crit, bar.flash)
    } else {
        inks.border
    };
    // A frame: see-through inside, its border solid.
    let frame = |rect: &mut dyn FnMut(Vec2, Vec2, LinearRgba), from: Vec2, to: Vec2| {
        rect(from + 1.0, to - 1.0, inks.inside);
        rect(from, Vec2::new(to.x, from.y + 1.0), border);
        rect(Vec2::new(from.x, to.y - 1.0), to, border);
        rect(Vec2::new(from.x, from.y + 1.0), Vec2::new(from.x + 1.0, to.y - 1.0), border);
        rect(Vec2::new(to.x - 1.0, from.y + 1.0), Vec2::new(to.x, to.y - 1.0), border);
    };
    frame(&mut rect, Vec2::ZERO, bar.size);
    let inside = bar.size - 2.0;
    let filled = |fraction: f32| Vec2::ONE + Vec2::new(inside.x * fraction.clamp(0.0, 1.0), inside.y);
    // The health just lost behind the health, then the marks over it, a pixel wide each.
    rect(Vec2::ONE, filled(bar.trail), bar.trail_color);
    rect(Vec2::ONE, filled(bar.health), bar.fill_color);
    let width = inside.x.round();
    for hp in (1..).map(|n| n * bar.per_tick).take_while(|&hp| hp < bar.max_hp) {
        let x = 1.0 + (width * hp as f32 / bar.max_hp as f32).round();
        rect(Vec2::new(x, 1.0), Vec2::new(x + 1.0, 1.0 + inside.y), inks.mark);
    }
    // Our stamina along its top, as wide, sharing an edge of its frame: always there, so what's
    // left is seen at a glance.
    if let Some(stamina) = &bar.stamina {
        let top = Vec2::new(0.0, 1.0 - stamina.height);
        frame(&mut rect, top, top + Vec2::new(bar.size.x, stamina.height));
        let filled = |fraction: f32| top + Vec2::new(1.0 + (bar.size.x - 2.0) * fraction.clamp(0.0, 1.0), stamina.height - 1.0);
        // What was just spent behind what's left, as the health bar has what was just lost.
        rect(top + 1.0, filled(stamina.trail), stamina.trail_color);
        rect(top + 1.0, filled(stamina.left), inks.stamina);
    }
    // Hanging right under the health bar, as wide; pale, so it never reads as a (colored)
    // health bar.
    if let Some(cast) = bar.cast {
        let top = Vec2::new(0.0, bar.size.y);
        frame(&mut rect, top, top + Vec2::new(bar.size.x, CAST_BAR_HEIGHT));
        rect(top + 1.0, top + Vec2::new(1.0 + (bar.size.x - 2.0) * cast.clamp(0.0, 1.0), CAST_BAR_HEIGHT - 1.0), inks.cast);
    }
}

/// Move a bar's trail along: up with the health at once (a heal or respawn), held where it was
/// for `TRAIL_HOLD` after each hit (`CRIT_TRAIL_HOLD` while it shows a crit), then draining
/// down to the health. A crit can be seen a frame apart from its health drop (they're separate
/// components), so it starts the hold over too. Only a drop of more than `chunk` since last
/// frame is a hit to hold for (none for health: any drop is): a smaller one, a bar draining
/// step by step, the trail only follows down, a thin edge behind the fill, without the hold
/// starting over with every step.
fn update_trail(trail: &mut Trail, health: f32, crit_at: Option<f32>, now: f32, dt: f32, chunk: f32) {
    if health < trail.last && trail.last - health >= chunk {
        trail.hit_at = now;
    }
    trail.last = health;
    if let Some(crit_at) = crit_at.filter(|&at| at > trail.crit_at) {
        trail.crit_at = crit_at;
        trail.crit = true;
        trail.hit_at = now;
    }
    let hold = if trail.crit { CRIT_TRAIL_HOLD } else { TRAIL_HOLD };
    if health >= trail.fraction {
        trail.fraction = health;
    } else if now - trail.hit_at >= hold {
        let gap = (trail.fraction - health) * (-TRAIL_DRAIN * dt).exp();
        // Snapped shut once too thin to see, so a still bar stops changing.
        trail.fraction = if gap < 0.002 { health } else { health + gap };
    }
    // Not while the crit is fresh: its health drop may be yet to come.
    if trail.fraction <= health && now - trail.crit_at >= hold {
        trail.crit = false;
    }
}

/// A hit when health drops: the camera stirred and a thud for a blow we take, the body
/// flinching (the slap of a blow landing on someone else is `spawn_damage_numbers`', which knows
/// who dealt it). `Health` is server-authoritative, so this shows
/// confirmed hits only, about one round trip after the swing or shot. A fighter's health is only
/// noted when it's first seen, so the first hit isn't spent on noting it.
fn react_to_hits(
    mut commands: Commands,
    time: Res<Time>,
    mut shake: ResMut<crate::camera::Shake>,
    mut sounds: ResMut<crate::audio::SoundQueue>,
    mut players: Query<
        (Entity, &Health, Option<&mut ShownHealth>, Has<Me>),
        Changed<Health>,
    >,
    // When a Hurt last sounded.
    mut heard: Local<f32>,
) {
    let now = time.elapsed_secs();
    for (player, health, shown, is_me) in &mut players {
        let Some(mut shown) = shown else {
            commands.entity(player).insert(ShownHealth(health.0));
            continue;
        };
        let lost = shown.0 - health.0;
        let was_hit = lost > 0;
        shown.0 = health.0;
        if !was_hit {
            continue;
        }
        // A blow we take stirs the camera and thuds, rate-limited.
        if is_me {
            shake.add((lost as f32 / 120.0).clamp(0.08, 0.3));
            if now - *heard > 0.15 {
                *heard = now;
                sounds.push(crate::audio::Sfx::Hurt, (0.5 + lost as f32 / 60.0).min(1.0));
            }
        }
        // Chip damage (a burn's pulse) doesn't flinch the body or spark: a blow does.
        if lost >= SQUASH_DAMAGE {
            commands.entity(player).insert(crate::rig::HitSquash { at: now });
        }
    }
}

/// Dead fighters (waiting to respawn) aren't drawn, nor your own while you see through its eyes
/// (`CameraMode::through_my_eyes`: its weapon in hand is, `rig::view`).
fn hide_the_dead(
    mode: Res<crate::camera::CameraMode>,
    mut players: Query<(&Health, &mut Visibility, Has<crate::Me>), (With<PlayerId>, With<Mesh3d>)>,
) {
    let eyes = mode.through_my_eyes();
    for (health, mut visibility, me) in &mut players {
        visibility.set_if_neq(shown(health.alive() && !(me && eyes)));
    }
}

/// A number for each new hit in a fighter's `RecentHits` (server-confirmed). The hits already
/// there when we first see a fighter are only noted. Each is as big as the blow
/// (`number_scale`), thrown off a little to a side picked at random (`number_throw`). A crit is
/// bigger, flame-gold, and ends in "!". A heal is a green "+". Damage to us isn't thrown up: it's
/// the number in our own bar (`BarHits`).
fn spawn_damage_numbers(
    mut commands: Commands,
    time: Res<Time>,
    world_ui: Single<Entity, With<WorldUi>>,
    mut sounds: ResMut<crate::audio::SoundQueue>,
    mut shake: ResMut<crate::camera::Shake>,
    me: Query<(&Pos, &PlayerId), With<Me>>,
    mut players: Query<(Entity, &RecentHits, &Pos, Option<&mut ShownHits>, Has<Me>), Changed<RecentHits>>,
    mut numbers: Query<(&mut DamageNumber, &mut Text)>,
    mut bar_hits: ResMut<BarHits>,
    // When a heal last chimed, and a blow last slapped.
    mut chimed: Local<f32>,
    mut slapped: Local<f32>,
) {
    use crate::audio::{Reach, Sfx};
    let my_id = me.single().ok().map(|(_, id)| id.0);
    let now = time.elapsed_secs();
    for (player, recent, pos, shown, is_me) in &mut players {
        let Some(mut shown) = shown else {
            commands.entity(player).insert(ShownHits(recent.seq()));
            continue;
        };
        let last = std::mem::replace(&mut shown.0, recent.seq());
        // Plain damage first adds to a number just shown, or comes as one number for all of it.
        let new: Vec<_> = recent.0.iter().filter(|hit| hit.seq > last).copied().collect();
        // A blow landing on someone else slaps where it lands, lighter for chip damage: heard
        // near it, or however far off if we dealt it. Rate-limited, or burning ground pulsing
        // through a pack would be a wall of slaps.
        let lost: i32 = new.iter().filter(|hit| hit.kind != HitKind::Heal).map(|hit| hit.amount).sum();
        if !is_me && lost > 0 && now - *slapped > 0.09 {
            *slapped = now;
            let ours = my_id.filter(|&id| new.iter().any(|hit| hit.by == Some(id)));
            let heft = (0.4 + lost as f32 / 50.0).min(1.0);
            sounds.add(Sfx::Hit, heft).from(pos.0, Reach::Combat).by(ours);
        }
        let plain: i32 = new.iter().filter(|hit| hit.kind == HitKind::Damage).map(|hit| hit.amount).sum();
        let merged = plain > 0
            && numbers.iter_mut().filter(|(n, _)| n.player == player && n.merges.is_some() && now - n.born < NUMBER_MERGE_SECONDS).last().is_some_and(|(mut number, mut text)| {
                let total = number.merges.unwrap_or(0) + plain;
                number.merges = Some(total);
                // Kept up a moment longer, growing with what it adds up to.
                number.lasts += now - number.born;
                text.0 = total.to_string();
                number.scale = number_scale(total);
                true
            });
        let mut plain_shown = merged;
        for (i, hit) in new.iter().enumerate() {
            let mut hit = *hit;
            if is_me && hit.kind != HitKind::Heal {
                // In our own bar, and its trail a crit's (`CritAt`); a crit on us already
                // shakes through react_to_hits.
                bar_hits.take(hit.amount, hit.kind == HitKind::Crit, now);
                if hit.kind == HitKind::Crit {
                    commands.entity(player).insert(CritAt(now));
                }
                continue;
            }
            if hit.kind == HitKind::Damage {
                if std::mem::replace(&mut plain_shown, true) {
                    continue;
                }
                hit.amount = plain;
            }
            let crit = hit.kind == HitKind::Crit;
            if crit {
                commands.entity(player).insert(CritAt(time.elapsed_secs()));
                let near = me.single().map_or(1.0, |(me, _)| crate::audio::heard(pos.0.distance(me.0), Reach::Combat));
                // Only a crit of ours rings: someone else's is no news of ours.
                if hit.by.is_some() && hit.by == my_id {
                    sounds.push(Sfx::Crit, 0.4 + 0.5 * near);
                }
                // A nudge of shake for a crit landing on someone else (ours, nearly always,
                // when it's this close); a crit on us already shakes through react_to_hits.
                if !is_me {
                    shake.add(0.045 + 0.055 * near);
                }
            }
            // One soft chime, however the healing comes in: a regen or a full between-waves
            // restore lands as a pulse of heal hits, and a chime per pulse rang like an alarm.
            if hit.kind == HitKind::Heal && is_me && now - *chimed > 1.2 {
                *chimed = now;
                sounds.push(Sfx::Heal, 0.5);
            }
            let (text, color) = match hit.kind {
                HitKind::Heal => (format!("+{}", hit.amount), palette::HEAL),
                HitKind::Crit => (format!("{}!", hit.amount), palette::TORCH_FLAME),
                HitKind::Damage => (hit.amount.to_string(), palette::SUN),
            };
            let throw = number_throw(hit.seq);
            // Alternate sides from the second on, so numbers landing together don't overlap.
            let side = if i % 2 == 0 { 1.0 } else { -1.0 };
            let lasts = if crit { CRIT_NUMBER_SECONDS } else { NUMBER_SECONDS };
            commands.spawn((
                DamageNumber { player, born: now, lasts, crit, dx: side * NUMBER_SPREAD * i.div_ceil(2) as f32, throw, scale: number_scale(hit.amount), merges: (hit.kind == HitKind::Damage).then_some(hit.amount) },
                ChildOf(*world_ui),
                ui_text(text, NUMBER_SIZE.1 * if crit { CRIT_NUMBER_GROWTH } else { 1.0 }, color),
                TextShadow { offset: Vec2::splat(2.0), color: palette::ui::PANEL },
                Node { position_type: PositionType::Absolute, ..default() },
                GlobalZIndex(5),
                Visibility::Hidden,
            ));
        }
    }
}

/// What we just took (`BarHits`) as a number in our own health bar, over the trail of the
/// health it tells of (`bar_number_left`): in our enemies' red, a crit's bigger, flame-gold and
/// ending in "!", on a dark plate (drawn over our bar, `draw_bars`' rectangles, and under the
/// text). Fading out once the trail lets go, and gone with our bar while we're down, for good:
/// it isn't back on the bar we get up with. The text is only written when what it says
/// changes; where it is and how solid are its `UiTransform` and color, which don't make Bevy
/// lay out the UI again.
#[allow(clippy::type_complexity)]
fn show_bar_hits(
    time: Res<Time>,
    mut hits: ResMut<BarHits>,
    camera: Single<&Camera, With<crate::camera::CameraRig>>,
    world_ui: Single<Entity, With<WorldUi>>,
    mut rects: ResMut<Rects>,
    me: Query<(&Health, Option<&MaxHealth>, &ClassId), With<Me>>,
    number: Single<(&mut Text, &mut TextFont, &mut TextColor, &ComputedNode, &mut UiTransform, &mut Visibility), With<BarHitNumber>>,
) {
    let (mut text, mut font, mut color, computed, mut transform, mut visibility) = number.into_inner();
    // What a fighter of ours took before it went down, or before it was ours, isn't told of
    // on the next one's bar.
    let up = me.single().ok().filter(|(health, ..)| health.alive());
    if up.is_none() && hits.amount != 0 {
        *hits = BarHits::default();
    }
    let alpha = hits.alpha(time.elapsed_secs());
    let ours = up.filter(|_| alpha > 0.0).zip(camera.logical_viewport_size());
    let Some(((health, max, class), view)) = ours else {
        visibility.set_if_neq(Visibility::Hidden);
        return;
    };
    let says = if hits.crit { format!("-{}!", hits.amount) } else { format!("-{}", hits.amount) };
    let size = FontSize::Px(if hits.crit { BAR_NUMBER_SIZE.1 } else { BAR_NUMBER_SIZE.0 });
    // Said anew, it's laid out after this, and placed by its new size from the next frame: out
    // of sight till then, or it would show a frame where the old text's size put it.
    let anew = text.0 != says || font.font_size != size;
    if anew {
        text.0 = says;
        font.font_size = size;
    }
    visibility.set_if_neq(shown(!anew));
    if anew {
        return;
    }
    let ink = if hits.crit { palette::TORCH_FLAME } else { palette::ENEMY }.with_alpha(alpha);
    if color.0 != ink {
        color.0 = ink;
    }
    let size = computed.size() * computed.inverse_scale_factor();
    let inside = HUD_BAR_SIZE - 2.0;
    let fraction = health.0 as f32 / max.map_or(class.def().max_hp, |max| max.0) as f32;
    let middle = hud_bar_middle(view);
    let left = middle.x - inside.x / 2.0 + bar_number_left(fraction, size.x, inside.x);
    let at = Vec2::new(left.round(), (middle.y - size.y / 2.0).round());
    transform.set_if_neq(UiTransform { translation: Val2::px(at.x, at.y), ..default() });
    if hits.crit {
        let scale = camera.target_scaling_factor().unwrap_or(1.0);
        let from = Vec2::new(at.x - CRIT_NUMBER_PLATE, middle.y - inside.y / 2.0 + 2.0) * scale;
        let to = Vec2::new(at.x + size.x + CRIT_NUMBER_PLATE, middle.y + inside.y / 2.0 - 2.0) * scale;
        rects.over(*world_ui);
        rects.round((from.x, from.y), (to.x, to.y), 3.0 * scale, palette::ui::PANEL.with_alpha(0.85 * alpha));
    }
}

/// Damage numbers follow their fighter's health bar (where `draw_bars` hangs it, `BarAt`: over
/// the top of its figure at its size, steady through a walk), thrown up off it a little to one
/// side, slowing and falling back as they fade out; a crit pops in big and settles. Our own (a
/// heal's: what we take is in our bar, `show_bar_hits`) go up off our own bar, on the screen
/// (`hud_bar_middle`), clear of the stamina bar along its top. Where it is, the throw, the size
/// and the pop are its `UiTransform`, which doesn't make Bevy lay out the UI again, and only
/// what changed is written.
fn float_damage_numbers(
    mut commands: Commands,
    time: Res<Time>,
    camera: Single<(&Camera, &GlobalTransform), With<crate::camera::CameraRig>>,
    players: Query<(&BarAt, Has<Me>), With<PlayerId>>,
    mut numbers: Query<(Entity, &DamageNumber, &ComputedNode, &mut UiTransform, &mut TextColor, &mut Visibility)>,
) {
    let (camera, camera_transform) = *camera;
    for (number, info, computed, mut transform, mut color, mut visibility) in &mut numbers {
        let age = time.elapsed_secs() - info.born;
        let t = age / info.lasts;
        let (Ok((bar, is_me)), true) = (players.get(info.player), t < 1.0) else {
            commands.entity(number).despawn();
            continue;
        };
        // The bar's middle on the screen, and how far over it the bar is clear.
        let (screen, clear) = if is_me {
            (camera.logical_viewport_size().map(hud_bar_middle), HUD_BAR_SIZE.y / 2.0 + stamina_bar_height(HUD_BAR_SIZE))
        } else {
            (bar.0.and_then(|over| camera.world_to_viewport(camera_transform, over).ok()), BAR_SIZE.y)
        };
        visibility.set_if_neq(shown(screen.is_some()));
        let Some(screen) = screen else { continue };
        let size = computed.size() * computed.inverse_scale_factor();
        // Its bottom on the bar, as big as it's drawn (scaled about its middle), and thrown off it.
        let at = Vec2::new(screen.x + info.dx - size.x / 2.0, screen.y - clear - size.y * (1.0 + info.scale) / 2.0);
        let flown = number_flown(info.throw, age);
        let pop = if info.crit { 1.0 + CRIT_POP * (1.0 - t / CRIT_POP_PART).max(0.0).powi(2) } else { 1.0 };
        let next = UiTransform { translation: Val2::px(at.x + flown.x, at.y - flown.y), scale: Vec2::splat(info.scale * pop), ..default() };
        transform.set_if_neq(next);
        let alpha = ((1.0 - t) / NUMBER_FADE_PART).min(1.0);
        if color.0.alpha() != alpha {
            color.0.set_alpha(alpha);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_grows_with_the_damage_up_to_full_size_at_full_damage() {
        let scales: Vec<f32> = (0..=200).map(number_scale).collect();
        assert!((scales[0] - NUMBER_SIZE.0 / NUMBER_SIZE.1).abs() < 1e-6, "nothing's number isn't the smallest");
        for amount in 1..=NUMBER_FULL_DAMAGE as usize {
            assert!(scales[amount] > scales[amount - 1], "{amount} damage's number is no bigger than {}'s", amount - 1);
        }
        for amount in NUMBER_FULL_DAMAGE as usize..=200 {
            assert_eq!(scales[amount], 1.0, "{amount} damage's number isn't full size");
        }
        // Small blows still read: a tenth of full damage is well over the smallest.
        assert!(scales[8] - scales[0] > (1.0 - scales[0]) * 0.15);
    }

    #[test]
    fn numbers_are_thrown_a_little_off_straight_up_to_either_side() {
        let throws: Vec<Vec2> = (0..2000).map(number_throw).collect();
        for (seq, throw) in throws.iter().enumerate() {
            assert!((throw.length() - NUMBER_THROW).abs() < 1e-3, "hit {seq}: thrown at {} px/s", throw.length());
            let tilt = throw.x.atan2(throw.y).abs();
            assert!(tilt >= NUMBER_TILT.0 - 1e-5 && tilt <= NUMBER_TILT.1 + 1e-5, "hit {seq}: thrown {} degrees off straight up", tilt.to_degrees());
        }
        // Either side about as often, and not the same side hit after hit.
        let right = throws.iter().filter(|throw| throw.x > 0.0).count();
        assert!((800..=1200).contains(&right), "{right} of 2000 thrown right");
        let swaps = throws.windows(2).filter(|w| (w[0].x > 0.0) != (w[1].x > 0.0)).count();
        assert!(swaps > 700, "only {swaps} changes of side in 2000 hits");
        // How far off straight up differs from hit to hit.
        let (least, most) = throws.iter().map(|throw| throw.x.abs()).fold((f32::INFINITY, 0.0f32), |(lo, hi), x| (lo.min(x), hi.max(x)));
        assert!(most - least > (NUMBER_TILT.1 - NUMBER_TILT.0).sin() * NUMBER_THROW * 0.8);
    }

    /// A bar's trail and the bar itself, frame by frame at 60 a second, as the bar is `left` full
    /// at each time (seconds): `(time, left, trail)`.
    fn trailed(seconds: f32, chunk: f32, left: impl Fn(f32) -> f32) -> Vec<(f32, f32, f32)> {
        let (mut trail, dt) = (Trail::FULL, 1.0 / 60.0);
        // Long after anything before it, as a fight is.
        let start = 100.0;
        (0..(seconds / dt) as u32)
            .map(|frame| {
                let at = frame as f32 * dt;
                update_trail(&mut trail, left(at), None, start + at, dt, chunk);
                (at, left(at), trail.fraction)
            })
            .collect()
    }

    #[test]
    fn a_chunk_spent_holds_on_the_trail_and_then_drains_to_what_is_left() {
        use arena_shared::config::ROLL_COST;
        // A roll's cost, half a second in.
        let run = trailed(2.0, STAMINA_CHUNK, |at| if at < 0.5 { 1.0 } else { 1.0 - ROLL_COST });
        for &(at, left, trail) in &run {
            assert!(trail >= left, "the trail is under the bar at {at}");
            if (0.5..0.5 + TRAIL_HOLD - 0.02).contains(&at) {
                assert_eq!(trail, 1.0, "the chunk isn't held at {at}");
            }
        }
        let after = |seconds: f32| run.iter().find(|(at, ..)| *at >= 0.5 + TRAIL_HOLD + seconds).unwrap().2;
        assert!(after(0.1) < 1.0 && after(0.1) > 1.0 - ROLL_COST, "not draining after the hold");
        assert_eq!(run.last().unwrap().2, 1.0 - ROLL_COST, "the trail never closed");
    }

    #[test]
    fn a_steady_drain_is_followed_by_a_thin_edge_and_a_refill_by_none() {
        use arena_shared::config::{SPRINT_TICKS, STAMINA_REFILL_TICKS};
        // A sprint from a full bar till it's empty, tick by tick as the bar is stepped, then
        // filling again.
        let (per_tick, hz) = (1.0 / SPRINT_TICKS as f32, TICK_HZ as f32);
        let emptied = SPRINT_TICKS as f32 / hz;
        let run = trailed(emptied + 1.0, STAMINA_CHUNK, |at| {
            if at < emptied { 1.0 - (at * hz).floor() * per_tick } else { ((at - emptied) * hz).floor() / STAMINA_REFILL_TICKS as f32 }
        });
        // The edge it settles to: what's spent in the time the trail takes to close.
        let edge = hz * per_tick / TRAIL_DRAIN;
        for &(at, left, trail) in &run {
            assert!(trail >= left, "the trail is under the bar at {at}");
            if at < emptied {
                assert!(trail - left < edge * 2.0, "a trail {} of the bar wide behind a sprint at {at}", trail - left);
            } else if at > emptied + 0.5 {
                assert_eq!(trail, left, "a trail behind a bar filling at {at}");
            }
        }
        assert!(run.iter().any(|(at, left, trail)| *at < emptied && trail - left > edge / 2.0), "no edge behind a sprint");
        // The edge never stands still while the bar goes on down: no hold started over.
        assert!(run.windows(2).filter(|w| w[1].0 > 0.2 && w[1].0 < emptied).all(|w| w[1].2 < w[0].2), "the trail stood still behind a sprint");
    }

    #[test]
    fn any_health_lost_holds_on_the_trail_however_little() {
        // A burn: a little health every frame for a second.
        let run = trailed(1.0, 0.0, |at| 1.0 - at * 0.1);
        assert!(run.iter().all(|&(_, _, trail)| trail == 1.0), "the trail drained between hits");
        // And once it stops, it holds and then closes.
        let run = trailed(2.0, 0.0, |at| 1.0 - at.min(0.5) * 0.1);
        assert_eq!(run.iter().find(|(at, ..)| *at >= 0.5 + TRAIL_HOLD - 0.03).unwrap().2, 1.0);
        assert_eq!(run.last().unwrap().2, 0.95);
    }

    #[test]
    fn hits_close_together_add_up_into_one_number_in_our_bar() {
        let mut hits = BarHits::default();
        assert_eq!(hits.alpha(5.0), 0.0, "a number with nothing taken");
        hits.take(12, false, 10.0);
        hits.take(7, false, 10.0 + TRAIL_HOLD * 0.5);
        assert_eq!((hits.amount, hits.crit), (19, false));
        // A crit among them makes the number a crit's, and holds it as long as its trail.
        let last = 10.0 + TRAIL_HOLD * 0.9;
        hits.take(30, true, last);
        assert_eq!((hits.amount, hits.crit), (49, true));
        assert_eq!(hits.alpha(last + CRIT_TRAIL_HOLD * 0.9), 1.0);
        let fading = hits.alpha(last + CRIT_TRAIL_HOLD + BAR_NUMBER_FADE / 2.0);
        assert!((fading - 0.5).abs() < 1e-3, "half faded: {fading}");
        assert_eq!(hits.alpha(last + CRIT_TRAIL_HOLD + BAR_NUMBER_FADE), 0.0);
        // Once it's fading, the next hit is a number of its own.
        hits.take(5, false, last + CRIT_TRAIL_HOLD + 0.01);
        assert_eq!((hits.amount, hits.crit), (5, false));
        assert_eq!(hits.alpha(last + CRIT_TRAIL_HOLD + 0.02), 1.0);
    }

    #[test]
    fn the_number_in_our_bar_starts_at_the_fills_end_and_stays_on_the_bar() {
        let (width, text) = (300.0, 40.0);
        // Just right of the fill's end, where the health went.
        assert_eq!(bar_number_left(0.5, text, width), 150.0 + BAR_NUMBER_GAP);
        assert!(bar_number_left(0.2, text, width) < bar_number_left(0.4, text, width));
        // A first hit's, near the bar's end, is held on the bar.
        assert_eq!(bar_number_left(0.95, text, width) + text, width - BAR_NUMBER_GAP);
        assert_eq!(bar_number_left(1.0, text, width) + text, width - BAR_NUMBER_GAP);
        // A last one's is at the empty bar's start.
        assert_eq!(bar_number_left(0.0, text, width), BAR_NUMBER_GAP);
    }

    #[test]
    fn a_number_flies_up_slows_and_falls_back_before_it_is_gone() {
        for seq in 0..50 {
            let throw = number_throw(seq);
            let path: Vec<Vec2> = (0..=90).map(|i| number_flown(throw, NUMBER_SECONDS * i as f32 / 90.0)).collect();
            let top = path.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
            // Up well clear of the bar, then back down to it while it still shows.
            assert!(top > NUMBER_SIZE.1, "hit {seq}: thrown only {top} px up");
            let peak = path.iter().position(|p| p.y == top).unwrap();
            assert!(path[..=peak].windows(2).all(|w| w[1].y >= w[0].y) && path[peak..].windows(2).all(|w| w[1].y <= w[0].y), "hit {seq}: doesn't rise and then fall");
            assert!(path.last().unwrap().y < 0.0, "hit {seq}: never falls back past the bar");
            // Drifting to its side all the way, never back across.
            assert!(path[1..].iter().all(|p| p.x.signum() == throw.x.signum()));
        }
    }
}
