//! A fighter's stat frame: health, move speed, crit chance (hover it for what a crit does), and
//! the auto-attack's damage and speed, in one panel.
//! The lobby shows it for the selected fighter; in the arena it sits in the bottom-left corner
//! for your own, its health live, with your stamina as a thin bar under it.
//!
//! Also the words for a class's passive and abilities, which the lobby lists and the action bar
//! shows as tooltips.

use arena_shared::classes::{AbilityDef, ClassDef, seconds};
use arena_shared::config::TICK_HZ;
use arena_shared::protocol::*;
use bevy::prelude::*;

use crate::Me;
use crate::arena::palette;
use crate::arena::palette::ui::ACCENT;
use crate::lobby;
use crate::render::{GameUi, set_fill, ui_text};
use crate::tooltip::{Side, hover_shows, tip, tip_text};

pub struct StatFramePlugin;

impl Plugin for StatFramePlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, spawn_corner);
        app.add_systems(Update, (spawn_my_frame, update_health, update_stamina, update_live_stats).chain());
    }
}

/// The frame's width (pixels).
const WIDTH: f32 = 260.0;

/// How thick the stamina bar under the health is (pixels).
const STAMINA_HEIGHT: f32 = 8.0;

/// The bottom-left corner your stat frame sits in.
#[derive(Component)]
struct Corner;

/// Your stat frame in the arena, and the parts its health shows in.
#[derive(Component)]
struct MyFrame(HealthParts);

fn spawn_corner(mut commands: Commands) {
    commands.spawn((
        Corner,
        GameUi,
        Node {
            position_type: PositionType::Absolute,
            left: px(8.0),
            bottom: px(8.0),
            ..default()
        },
    ));
}

/// A frame, and its parts that show health.
pub struct HealthParts {
    pub frame: Entity,
    pub text: Entity,
    /// The stamina bar's fill (`update_stamina`): the arena's frame has one, the lobby's none.
    pub stamina: Entity,
    /// And behind it, what was just spent, a moment more.
    pub stamina_trail: Entity,
    /// The values live in the arena (`update_live_stats`): crit chance and attack speed.
    pub crit: Entity,
    pub speed: Entity,
    /// And move speed, with every slow and haste on it.
    pub move_speed: Entity,
}

/// Where a stat frame is shown, which sets its look.
#[derive(Clone, Copy, PartialEq)]
pub enum FrameStyle {
    /// In the arena's corner: a bordered panel of its own, the fighter's name and role on top.
    Hud,
    /// In the lobby's details pane: one of its cards, unnamed (the pane's header names it).
    Card,
}

/// A stat frame for `class`, under `parent`, in `style`, its health full.
pub fn spawn_frame(parent: &mut ChildSpawnerCommands, class: ClassId, style: FrameStyle) -> HealthParts {
    let def = class.def();
    let (width, padding, border, fill) = match style {
        FrameStyle::Hud => (px(WIDTH), 12.0, 1.0, palette::ui::PANEL),
        FrameStyle::Card => (auto(), lobby::CARD_PADDING, 0.0, lobby::card_fill()),
    };
    let placeholder = Entity::PLACEHOLDER;
    let mut parts = HealthParts { frame: placeholder, text: placeholder, stamina: placeholder, stamina_trail: placeholder, crit: placeholder, speed: placeholder, move_speed: placeholder };
    parts.frame = parent
        .spawn((
            Node {
                width,
                flex_direction: FlexDirection::Column,
                row_gap: px(6.0),
                padding: UiRect::all(px(padding)),
                border: UiRect::all(px(border)),
                ..default()
            },
            BackgroundColor(fill),
            BorderColor::all(palette::ui::MUTED.with_alpha(0.3)),
        ))
        .with_children(|frame| {
            if style == FrameStyle::Hud {
                frame
                    .spawn(Node { justify_content: JustifyContent::SpaceBetween, align_items: AlignItems::Baseline, ..default() })
                    .with_children(|row| {
                        row.spawn(ui_text(def.name.clone(), 16.0, palette::ui::TEXT));
                        row.spawn(ui_text(def.role.to_uppercase(), 11.0, ACCENT));
                    });
            }
            frame.spawn(Node { justify_content: JustifyContent::SpaceBetween, ..default() }).with_children(|row| {
                row.spawn(ui_text("HEALTH", 11.0, palette::ui::MUTED));
                parts.text = row.spawn(ui_text(def.max_hp.to_string(), 11.0, palette::ui::TEXT)).id();
            });
            if style == FrameStyle::Hud {
                // Named, so it reads as a bar of something and not a rule across the frame.
                // With what it is and what spends it, on hover, as a stat's row has it.
                let mut row = frame.spawn(Node { column_gap: px(5.0), align_items: AlignItems::Center, ..default() });
                row.with_child(ui_text("STAMINA", 11.0, palette::ui::MUTED)).with_child(info_badge());
                let tip = row.commands().spawn((tip(Side::Above, -4.0, WIDTH - 16.0), Children::spawn(SpawnIter(stamina_lines(def).into_iter().map(tip_text))))).id();
                row.add_child(tip).insert(hover_shows(tip));
                frame.spawn((Node { height: px(STAMINA_HEIGHT), ..default() }, BackgroundColor(palette::ui::MUTED.with_alpha(0.3)))).with_children(|track| {
                    // What was just spent, behind what's left (`feedback::StaminaTrail`).
                    parts.stamina_trail = track
                        .spawn((Node { position_type: PositionType::Absolute, left: px(0.0), top: px(0.0), width: percent(100.0), height: percent(100.0), ..default() }, BackgroundColor(Color::WHITE)))
                        .id();
                    parts.stamina = track.spawn((Node { width: percent(100.0), height: percent(100.0), ..default() }, BackgroundColor(ACCENT))).id();
                });
            }
            for (label, value, tip) in stats(def) {
                let name = frame
                    .spawn(Node { column_gap: px(5.0), align_items: AlignItems::Center, ..default() })
                    .with_child(ui_text(label, 11.0, palette::ui::MUTED))
                    .id();
                let shown = frame.commands().spawn(ui_text(value, 11.0, palette::ui::TEXT)).id();
                match label {
                    CRIT_LABEL => parts.crit = shown,
                    SPEED_LABEL => parts.speed = shown,
                    MOVE_LABEL => parts.move_speed = shown,
                    _ => {}
                }
                let mut row = frame.spawn(Node { justify_content: JustifyContent::SpaceBetween, ..default() });
                row.add_child(name).add_child(shown);
                if let Some(text) = tip {
                    let tip = row.commands().spawn(tooltip(text)).id();
                    row.commands().entity(name).with_child(info_badge());
                    row.add_child(tip).insert(hover_shows(tip));
                }
            }
        })
        .id();
    parts
}

/// A small circled "i" after a stat's label: hover the row for more.
fn info_badge() -> impl Bundle {
    (
        Node {
            width: px(12.0),
            height: px(12.0),
            border: UiRect::all(px(1.0)),
            border_radius: BorderRadius::MAX,
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            ..default()
        },
        BorderColor::all(palette::ui::MUTED.with_alpha(0.7)),
        children![ui_text("i", 9.0, palette::ui::MUTED)],
    )
}

/// A stat's tooltip, above its row.
fn tooltip(text: String) -> impl Bundle {
    (tip(Side::Above, -4.0, WIDTH - 16.0), children![tip_text(text)])
}

/// The frame's rows under health, what players compare: a label, a value, and for some what it
/// means, shown on hover.
fn stats(def: &ClassDef) -> [(&'static str, String, Option<String>); 4] {
    let crit_tip = def.describe("The chance your auto-attacks land a critical strike, dealing {crit_multiplier} of normal damage.");
    [
        (MOVE_LABEL, move_text(def.move_speed), None),
        (CRIT_LABEL, crit_text(def, false, false), Some(crit_tip)),
        ("ATTACK DAMAGE", def.attack.damage.to_string(), None),
        (SPEED_LABEL, speed_text(def, false, 0.0), None),
    ]
}

/// What a fighter's movement runs on, as the stamina's tooltip tells it: the numbers behind its
/// sprint, its roll, its bar filling again and its hops (`arena_shared::config`'s, of the same
/// names).
struct StaminaRules {
    sprint_speed: f32,
    sprint_ticks: u32,
    sprint_reserve: f32,
    roll_speed: f32,
    roll_ticks: u32,
    roll_cost: f32,
    rest_ticks: u32,
    refill_ticks: u32,
    hop_most_speed: f32,
}

/// `def`'s: every fighter's are the same, for now.
fn stamina_rules(_def: &ClassDef) -> StaminaRules {
    use arena_shared::config::*;
    StaminaRules {
        sprint_speed: SPRINT_SPEED,
        sprint_ticks: SPRINT_TICKS,
        sprint_reserve: SPRINT_RESERVE,
        roll_speed: ROLL_SPEED,
        roll_ticks: ROLL_TICKS,
        roll_cost: ROLL_COST,
        rest_ticks: STAMINA_REST_TICKS,
        refill_ticks: STAMINA_REFILL_TICKS,
        hop_most_speed: HOP_MOST_SPEED,
    }
}

/// How much stamina a full bar is, as players read it.
const FULL_STAMINA: f32 = 100.0;

/// A number as a tooltip has it: whole if it is one, else to a decimal or two.
fn plain(number: f32) -> String {
    let text = format!("{number:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The stamina's tooltip for `def`, line by line: how much there is, what a sprint and a roll
/// spend of it and give for it, how it comes back, and how a hop keeps the speed.
fn stamina_lines(def: &ClassDef) -> Vec<String> {
    let rules = stamina_rules(def);
    let secs = |ticks: u32| ticks as f32 / TICK_HZ as f32;
    let of_bar = |share: f32| plain((share * FULL_STAMINA).round());
    let per_second = |ticks: u32| plain((FULL_STAMINA / secs(ticks)).round());
    let roll_length = def.move_speed * rules.roll_speed * secs(rules.roll_ticks);
    vec![
        format!("You have {} stamina. Only sprinting and rolling spend it: attacks and abilities don't.", plain(FULL_STAMINA)),
        format!(
            "Sprint (hold Shift): {}% faster, for {} stamina a second. Run the bar empty and the next sprint starts at {} or more.",
            plain(((rules.sprint_speed - 1.0) * 100.0).round()),
            per_second(rules.sprint_ticks),
            of_bar(rules.sprint_reserve),
        ),
        format!(
            "Roll (Q left, E right): {} stamina. It throws you {} m sideways at {}x your walking speed.",
            of_bar(rules.roll_cost),
            plain((roll_length * 10.0).round() / 10.0),
            plain(rules.roll_speed),
        ),
        format!("It starts to refill {} s after you last spent any, at {} a second.", plain(secs(rules.rest_ticks)), per_second(rules.refill_ticks)),
        format!(
            "Jump out of a roll, or right as you land, and you keep your speed, up to {}x walking. Jumps cost no stamina.",
            plain(rules.hop_most_speed),
        ),
    ]
}

const MOVE_LABEL: &str = "MOVE SPEED";

/// A walking speed, as the frame shows it.
fn move_text(speed: f32) -> String {
    format!("{} m/s", (speed * 10.0).round() / 10.0)
}
const CRIT_LABEL: &str = "CRIT CHANCE";
const SPEED_LABEL: &str = "ATTACK SPEED";

/// The crit chance stat: the base odds (a better chance vs frozen targets is the passive's to
/// tell), and while the `follow_up` empowers the next attack, its odds then.
/// A primed attack (`AttackState::primed`) is sure to.
fn crit_text(def: &ClassDef, empowered: bool, primed: bool) -> String {
    let chance = if primed { 1.0 } else { def.crit.chance_against(false, empowered) };
    format!("{:.0}%", chance * 100.0)
}

/// The attack speed stat: attacks a second, as many as the `follow_up` makes it while it
/// empowers the next, with `haste` more on top (a prime's, a frenzy's: `Swing::haste`).
fn speed_text(def: &ClassDef, empowered: bool, haste: f32) -> String {
    let per_second = TICK_HZ as f32 / def.attack.period_ticks(def.attack.speed(empowered) + haste) as f32;
    format!("{per_second:.1} hits/s")
}

/// What a passive or an ability says about itself: its name, its key and cooldown (an
/// ability's; a passive has neither), and what it does.
pub struct Blurb {
    pub name: String,
    pub key: Option<&'static str>,
    pub cooldown: Option<String>,
    pub description: String,
}

pub fn passive_blurb(def: &ClassDef) -> Option<Blurb> {
    let passive = def.passive.as_ref()?;
    Some(Blurb { name: passive.name.clone(), key: None, cooldown: None, description: def.describe(&passive.description) })
}

/// What `def`'s ability in `slot` says about itself.
pub fn ability_blurb(def: &ClassDef, slot: AbilitySlot, ability: &AbilityDef) -> Blurb {
    Blurb {
        name: ability.name.clone(),
        key: Some(crate::casting::key_label(slot)),
        cooldown: Some(format!("{} cooldown", seconds(ability.cooldown_ticks))),
        description: def.describe_ability(ability),
    }
}

/// Builds your frame in the corner once your own player exists.
fn spawn_my_frame(
    mut commands: Commands,
    me: Query<&ClassId, Added<Me>>,
    frames: Query<Entity, With<MyFrame>>,
    corner: Single<Entity, With<Corner>>,
) {
    let Ok(class) = me.single() else { return };
    for frame in &frames {
        commands.entity(frame).despawn();
    }
    commands.entity(*corner).with_children(|corner| {
        let parts = spawn_frame(corner, *class, FrameStyle::Hud);
        corner.commands().entity(parts.frame).insert(MyFrame(parts));
    });
}

/// Your crit chance and attack speed, as your next attack will have them:
/// highlighted, each that's changed, while your `follow_up` empowers it, a prime readies it or a
/// frenzy speeds it up. And how fast you walk now, just as the server moves you: slowed (red),
/// hasted, in a frenzy, in your own rift (highlighted), in a marsh; or how fast you're going,
/// while that's faster (highlighted): speed built up strafing through jumps keeps on past it.
#[allow(clippy::type_complexity)]
fn update_live_stats(
    clock: crate::feedback::AttackClock,
    map: Res<crate::rooms::CurrentMap>,
    me: Query<(&ClassId, &AttackState, (Option<&Frenzy>, Option<&Fury>, Option<&PracticeHaste>), (&Pos, Option<&Chilled>, Option<&Hasted>, Option<&crate::swish::TornRifts>), (Option<&Motion>, Option<&crate::render::PredictedWalk>)), (With<Me>, With<PlayerId>)>,
    frame: Option<Single<&MyFrame>>,
    mut texts: Query<(&mut Text, &mut TextColor)>,
) {
    let (Some(frame), Ok((class, attack, (frenzy, fury, practice), (pos, chilled, hasted, rifts), (motion, predicted)))) = (frame, me.single()) else { return };
    let def = class.def();
    let now = clock.now(true);
    let empowered = attack.armed_at(now) && def.attack.follow_up.is_some();
    let haste = attack.primed.map_or(0.0, |(_, speed)| speed) + attack_haste(now, (frenzy, fury, practice));
    let shown = [
        (frame.0.crit, crit_text(def, empowered, attack.primed.is_some()), crit_text(def, false, false)),
        (frame.0.speed, speed_text(def, empowered, haste), speed_text(def, false, 0.0)),
    ];
    for (entity, label, base) in shown {
        let Ok((mut text, mut color)) = texts.get_mut(entity) else { continue };
        color.set_if_neq(TextColor(if label != base { ACCENT } else { palette::ui::TEXT }));
        if text.0 != label {
            text.0 = label;
        }
    }
    // Walking: every slow and haste on it, as `sim::move_player_boosted` has them.
    let tick = now as u32;
    // Hasted in our own rift (the most hasting, if we stand in several), as `move_players` has it.
    let feet = crate::render::shown_height(map.map(), motion, predicted, pos.0);
    let rift = rifts.map_or(0.0, |rifts| rifts.0.iter().filter(|rift| rift.holds(map.map(), (pos.0, feet, def.hit_size(false)), tick)).fold(0.0f32, |most, rift| most.max(rift.haste)));
    let factor = chilled.map_or(1.0, |c| c.speed_factor(tick))
        * hasted.map_or(1.0, |h| h.speed_factor(tick))
        * (1.0 + frenzy.map_or(0.0, |f| f.at(now)))
        * (1.0 + rift)
        * map.map().speed_factor_at(pos.0);
    // Faster than the walk by momentum (`Motion::along`), that.
    let going = motion.map_or(0.0, |motion| motion.along.length());
    let speed = (def.move_speed * factor).max(going);
    if let Ok((mut text, mut color)) = texts.get_mut(frame.0.move_speed) {
        let label = move_text(speed);
        let tint = if label == move_text(def.move_speed) {
            palette::ui::TEXT
        } else if speed < def.move_speed {
            palette::ENEMY
        } else {
            ACCENT
        };
        color.set_if_neq(TextColor(tint));
        if text.0 != label {
            text.0 = label;
        }
    }
}

/// Your stamina: as much of its bar filled as your fighter is predicted to have left
/// (`PredictedWalk`: spent as your keys spend it, not a round trip later), or as the server last
/// said without a prediction. Behind it, what you just spent, held a moment and then draining
/// down to it, as the bar over your fighter shows it (`feedback::StaminaTrail`).
fn update_stamina(
    time: Res<Time>,
    me: Query<(Option<&Stamina>, Option<&crate::render::PredictedWalk>, Option<&crate::feedback::StaminaTrail>), (With<Me>, With<PlayerId>)>,
    frame: Option<Single<&MyFrame>>,
    mut bars: Query<(&mut Node, &mut BackgroundColor)>,
) {
    let (Some(frame), Ok((stamina, predicted, trail))) = (frame, me.single()) else { return };
    let left = predicted.map(|predicted| predicted.stamina).or(stamina.map(|stamina| stamina.left)).unwrap_or(1.0);
    if let Ok((mut bar, _)) = bars.get_mut(frame.0.stamina) {
        set_fill(&mut bar, left);
    }
    let (trailing, ink) = trail.map_or((left, Color::WHITE), |trail| trail.shown(time.elapsed_secs()));
    if let Ok((mut bar, mut color)) = bars.get_mut(frame.0.stamina_trail) {
        set_fill(&mut bar, trailing.max(left));
        color.set_if_neq(BackgroundColor(ink));
    }
}

/// Your health, as it is.
fn update_health(
    me: Query<(&ClassId, Option<&Health>, Option<&MaxHealth>), (With<Me>, With<PlayerId>)>,
    frame: Option<Single<&MyFrame>>,
    mut texts: Query<&mut Text>,
) {
    let (Some(frame), Ok((class, health, max))) = (frame, me.single()) else { return };
    let max = max.map_or(class.def().max_hp, |m| m.0);
    let hp = health.map_or(max, |h| h.0);
    let label = format!("{hp} / {max}");
    if let Ok(mut text) = texts.get_mut(frame.0.text)
        && text.0 != label
    {
        text.0 = label;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arena_shared::config::*;

    #[test]
    fn the_stamina_tooltip_tells_the_rules_as_they_are() {
        let def = ClassId(0).def();
        let lines = stamina_lines(def);
        let secs = |ticks: u32| ticks as f32 / TICK_HZ as f32;
        let told = |line: usize, what: String| assert!(lines[line].contains(&what), "{:?} is not in {:?}", what, lines[line]);
        told(0, "100 stamina".to_string());
        told(1, format!("{}% faster", ((SPRINT_SPEED - 1.0) * 100.0).round()));
        told(1, format!("for {} stamina a second", (100.0 / secs(SPRINT_TICKS)).round()));
        told(1, format!("starts at {} or more", (SPRINT_RESERVE * 100.0).round()));
        told(2, format!("{} stamina", (ROLL_COST * 100.0).round()));
        told(2, format!("{} m sideways", plain((def.move_speed * ROLL_SPEED * secs(ROLL_TICKS) * 10.0).round() / 10.0)));
        told(3, format!("refill {} s after", plain(secs(STAMINA_REST_TICKS))));
        told(3, format!("at {} a second", (100.0 / secs(STAMINA_REFILL_TICKS)).round()));
        // Whole numbers have no decimals, and others no more than they need.
        assert_eq!([plain(25.0), plain(0.75), plain(2.5), plain(100.0)], ["25", "0.75", "2.5", "100"]);
    }
}
