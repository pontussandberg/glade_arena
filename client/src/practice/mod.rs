//! The practice tools, LoL-style: a panel in the top right corner while practicing, under a
//! "Practice" header that folds them away or out (open to begin with). Each tool is a mechanic
//! of its own, the panel only switches it:
//!
//! - "Map" switches practice to the next map, everyone starting over on it.
//! - Switches (`Switch`), lit while on: "No cooldowns" (our ability's cooldown off: what the
//!   server says, via our `Cooldowns`), "Hitboxes" (`hitboxes`: what hits are judged by, drawn on
//!   the ground) and "3D hitboxes" (the same standing up, colored by height).
//! - "Fake ping" steps through extra latency on what we receive (`FakeLatency`), and back off, to
//!   feel how the game plays at a higher ping.
//! - "Target dummy" and "Moving dummy" place one; "3 slow zombies" and "50 slow zombies" place
//!   them in rows (`dummies`).
//!
//! Outside practice every tool is off (`tools_off`).

mod dummies;
pub mod hitboxes;
mod picker;

use arena_shared::protocol::{Cooldowns, RoomRequest, Takes};
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use lightyear::prelude::client::*;
use lightyear::prelude::*;

use crate::{FakeLatency, Me};
use crate::arena::palette;
use crate::render::{FoldUpright, HUD_FOLD_SIGN, HudButton, button, button_fill, clicked, corner_panel, fold_header, fold_sign, refusal_line, shown, turn_fold_sign, ui_text};
use crate::rooms::{CurrentRoom, KeptTake, Screen, request};
use dummies::Placing;
use hitboxes::{ShowHitboxes, ShowHitboxes3d};

pub struct PracticePlugin;

impl Plugin for PracticePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins((dummies::DummiesPlugin, hitboxes::HitboxesPlugin));
        app.init_resource::<Taking>();
        app.add_systems(Startup, picker::load_faces);
        app.add_systems(
            Update,
            (show_tools, fold_tools, use_switches, step_fake_ping, use_recorder, switch_map).chain().run_if(in_state(Screen::InGame)),
        );
        app.add_systems(Update, (picker::show_picker, picker::pick_class, picker::mark_current, picker::rest_faces));
        app.add_systems(Update, tools_off.run_if(not(in_state(Screen::InGame)).or_else(not(practicing))));
        app.add_systems(OnExit(Screen::InGame), close_tools);
    }
}

fn practicing(room: Res<CurrentRoom>) -> bool {
    room.0.as_ref().is_some_and(|r| r.practice)
}

/// The practice tools' panel, while practicing.
#[derive(Component)]
struct Tools;

/// A practice tool switched on and off from the panel.
#[derive(Component, Clone, Copy, PartialEq)]
enum Switch {
    NoCooldowns,
    Hitboxes,
    Hitboxes3d,
}

impl Switch {
    const ALL: [Switch; 3] = [Switch::NoCooldowns, Switch::Hitboxes, Switch::Hitboxes3d];

    fn label(self) -> &'static str {
        match self {
            Switch::NoCooldowns => "No cooldowns",
            Switch::Hitboxes => "Hitboxes",
            Switch::Hitboxes3d => "3D hitboxes",
        }
    }
}

/// A switch's ON / OFF text.
#[derive(Component)]
struct SwitchState(Switch);

/// What the switches switch.
#[derive(SystemParam)]
struct Switched<'w, 's> {
    me: Query<'w, 's, &'static Cooldowns, With<Me>>,
    hitboxes: ResMut<'w, ShowHitboxes>,
    hitboxes_3d: ResMut<'w, ShowHitboxes3d>,
    sender: Single<'w, 's, &'static mut MessageSender<RoomRequest>, With<Client>>,
}

impl Switched<'_, '_> {
    fn on(&self, switch: Switch) -> bool {
        match switch {
            Switch::NoCooldowns => self.me.iter().next().is_some_and(|cooldowns| cooldowns.free),
            Switch::Hitboxes => self.hitboxes.0,
            Switch::Hitboxes3d => self.hitboxes_3d.0,
        }
    }

    /// Switches it the other way round. No cooldowns is the server's to switch: asked for, it
    /// shows once it has.
    fn flip(&mut self, switch: Switch) {
        let on = self.on(switch);
        match switch {
            Switch::NoCooldowns => request(&mut self.sender, RoomRequest::NoCooldowns(!on)),
            Switch::Hitboxes => self.hitboxes.0 = !on,
            Switch::Hitboxes3d => self.hitboxes_3d.0 = !on,
        }
    }
}

/// Steps "Fake ping" to the next of `FAKE_PINGS`.
#[derive(Component)]
struct FakePingButton;

/// How much "Fake ping" adds, shown on its button.
#[derive(Component)]
struct FakePingState;

/// What "Fake ping" steps through, in ms: off first.
const FAKE_PINGS: [u64; 3] = [0, 50, 100];

/// Since when we're recording a take of our own play, as last asked (`RoomRequest::Record`: the
/// recording itself is the server's). A take stops by itself at its longest, so the REC light
/// turns itself off in step then.
#[derive(Resource, Default, PartialEq)]
struct Taking(Option<f32>);

/// Starts recording a take, and stops it (we're handed it then, and keep it for "Replay bot").
#[derive(Component)]
struct RecordButton;

/// REC / OFF / NO TAKE beside "Record a take".
#[derive(Component)]
struct RecordState;

/// Spawns a bot playing the kept take back, looping.
#[derive(Component)]
struct BotButton;

/// Switches practice to the next map: everything starts over on it.
#[derive(Component)]
struct MapButton;

/// The map practice is on, shown on its button.
#[derive(Component)]
struct MapName;

/// "Practice", over the tools: clicking it folds them away or out (`render::fold_header`).
#[derive(Component)]
struct ToolsHeader {
    sign: Entity,
    tools: Entity,
    open: bool,
}

/// A row of the panel: a control with its label on the left and `value` on the right.
fn row(tools: &mut ChildSpawnerCommands, control: impl Bundle, label: &str, value: impl Bundle) {
    let node = Node {
        padding: UiRect::axes(px(13.0 * 1.2), px(13.0 * 0.6)),
        border: UiRect::all(px(1.0)),
        justify_content: JustifyContent::SpaceBetween,
        column_gap: px(12.0),
        ..default()
    };
    tools.spawn((control, HudButton, button_fill(palette::ui::PANEL), node, BorderColor::all(palette::ui::MUTED.with_alpha(0.5)))).with_children(
        |row| {
            row.spawn(ui_text(label, 13.0, palette::ui::TEXT));
            row.spawn(value);
        },
    );
}

/// Shows the panel while we're practicing, and not otherwise.
fn show_tools(mut commands: Commands, room: Res<CurrentRoom>, tools: Query<Entity, With<Tools>>) {
    let practicing = room.0.as_ref().is_some_and(|r| r.practice);
    match (practicing, tools.single().ok()) {
        (true, None) => {
            let panel = commands.spawn((Tools, corner_panel(true, 0.0))).id();
            let sign = commands.spawn(fold_sign(true, HUD_FOLD_SIGN, palette::ui::MUTED)).id();
            let label = commands.spawn(ui_text("Practice", 12.0, palette::ui::MUTED)).id();
            let tools = commands
                .spawn(tools_node(true))
                .with_children(|tools| {
                    row(tools, MapButton, "Map", (MapName, ui_text("", 13.0, palette::ui::ACCENT)));
                    for switch in Switch::ALL {
                        // As wide for "ON" as for "OFF", so the panel keeps its width.
                        let state = (
                            Node { width: px(32.0), justify_content: JustifyContent::FlexEnd, ..default() },
                            children![(SwitchState(switch), ui_text("OFF", 13.0, palette::ui::MUTED))],
                        );
                        row(tools, switch, switch.label(), state);
                    }
                    // As wide as its widest value, so the panel keeps its width.
                    let state = (
                        Node { width: px(56.0), justify_content: JustifyContent::FlexEnd, ..default() },
                        children![(FakePingState, ui_text("OFF", 13.0, palette::ui::MUTED))],
                    );
                    row(tools, FakePingButton, "Fake ping", state);
                    dummies::spawn_buttons(tools);
                    // As wide as its widest value (NO TAKE), so the panel keeps its width.
                    let state = (
                        Node { width: px(56.0), justify_content: JustifyContent::FlexEnd, ..default() },
                        children![(RecordState, ui_text("OFF", 13.0, palette::ui::MUTED))],
                    );
                    row(tools, RecordButton, "Record a take", state);
                    let look = button("Replay bot".to_string(), 13.0, palette::ui::PANEL, palette::ui::TEXT, palette::ui::MUTED.with_alpha(0.5));
                    tools.spawn((BotButton, HudButton, look));
                })
                .id();
            let header = commands.spawn((ToolsHeader { sign, tools, open: true }, fold_header())).add_children(&[sign, label]).id();
            // Under the tools, and there when they're folded away too: why the server refused
            // what one of them asked for.
            let refused = commands.spawn(refusal_line(true, 13.0)).id();
            commands.entity(panel).add_children(&[header, tools, refused]);
        }
        (false, Some(tools)) => commands.entity(tools).despawn(),
        _ => {}
    }
}

fn close_tools(mut commands: Commands, tools: Query<Entity, With<Tools>>) {
    for tools in &tools {
        commands.entity(tools).despawn();
    }
}

/// Outside practice, every tool is off: none of them carries over into a real fight.
fn tools_off(
    mut hitboxes: ResMut<ShowHitboxes>,
    mut hitboxes_3d: ResMut<ShowHitboxes3d>,
    mut placing: ResMut<Placing>,
    mut fake_ping: ResMut<FakeLatency>,
    mut taking: ResMut<Taking>,
) {
    hitboxes.set_if_neq(ShowHitboxes(false));
    hitboxes_3d.set_if_neq(ShowHitboxes3d(false));
    fake_ping.set_if_neq(FakeLatency::default());
    placing.set_if_neq(Placing::default());
    taking.set_if_neq(Taking(None));
}

/// The tools under the header: folded away, they keep their width (so the panel stays the same
/// size) but take no height.
fn tools_node(open: bool) -> Node {
    Node {
        flex_direction: FlexDirection::Column,
        align_items: AlignItems::Stretch,
        row_gap: px(6.0),
        margin: UiRect::top(px(if open { 8.0 } else { 0.0 })),
        height: if open { Val::Auto } else { px(0.0) },
        overflow: Overflow::clip(),
        ..default()
    }
}

/// A click on "Practice" folds the tools away or out.
/// Folded, the tools are hidden too, so they can't be clicked where they'd be.
fn fold_tools(
    mut headers: Query<(Ref<Interaction>, &mut ToolsHeader)>,
    mut tools: Query<(&mut Node, &mut Visibility), Without<FoldUpright>>,
    mut uprights: Query<(&ChildOf, &mut Visibility), With<FoldUpright>>,
) {
    for (interaction, mut header) in &mut headers {
        if !clicked(interaction) {
            continue;
        }
        header.open = !header.open;
        if let Ok((mut node, mut visibility)) = tools.get_mut(header.tools) {
            *node = tools_node(header.open);
            *visibility = shown(header.open);
        }
        turn_fold_sign(header.sign, header.open, &mut uprights);
    }
}

/// A click on a switch flips it; each shows whether it's on.
fn use_switches(
    mut switched: Switched,
    mut buttons: Query<(Ref<Interaction>, &Switch, &mut BorderColor)>,
    mut states: Query<(&SwitchState, &mut Text, &mut TextColor)>,
) {
    for (interaction, switch, mut border) in &mut buttons {
        if clicked(interaction) {
            switched.flip(*switch);
        }
        let edge = if switched.on(*switch) { palette::ui::ACCENT } else { palette::ui::MUTED.with_alpha(0.5) };
        border.set_if_neq(BorderColor::all(edge));
    }
    for (state, mut text, mut color) in &mut states {
        let (label, tint) = if switched.on(state.0) { ("ON", palette::ui::ACCENT) } else { ("OFF", palette::ui::MUTED) };
        if text.0 != label {
            text.0 = label.to_string();
        }
        color.set_if_neq(TextColor(tint));
    }
}

/// A click on "Fake ping" steps it to the next of `FAKE_PINGS` (after the last, off again); it
/// shows how much it adds.
fn step_fake_ping(
    mut fake: ResMut<FakeLatency>,
    button: Single<(Ref<Interaction>, &mut BorderColor), With<FakePingButton>>,
    state: Single<(&mut Text, &mut TextColor), With<FakePingState>>,
) {
    let (interaction, mut border) = button.into_inner();
    if clicked(interaction) {
        let now = fake.0.as_millis() as u64;
        let next = FAKE_PINGS.iter().position(|&ms| ms == now).map_or(0, |i| (i + 1) % FAKE_PINGS.len());
        fake.0 = std::time::Duration::from_millis(FAKE_PINGS[next]);
    }
    let ms = fake.0.as_millis();
    let (label, edge, tint) =
        if ms > 0 { (format!("+{ms} ms"), palette::ui::ACCENT, palette::ui::ACCENT) } else { ("OFF".into(), palette::ui::MUTED.with_alpha(0.5), palette::ui::MUTED) };
    border.set_if_neq(BorderColor::all(edge));
    let (mut text, mut color) = state.into_inner();
    if text.0 != label {
        text.0 = label;
    }
    color.set_if_neq(TextColor(tint));
}

/// "Record a take" starts recording our play and stops it (the server hands us the take as it
/// stops, and we keep it: `KeptTake`); "Replay bot" spawns a bot playing the take we've kept
/// back, looping. REC shows what we last asked for, and NO TAKE that there's none kept to play.
fn use_recorder(
    time: Res<Time>,
    mut taking: ResMut<Taking>,
    kept: Res<KeptTake>,
    mut sender: Single<&mut MessageSender<RoomRequest>, With<Client>>,
    record: Single<(Ref<Interaction>, &mut BorderColor), With<RecordButton>>,
    bot: Single<Ref<Interaction>, With<BotButton>>,
    state: Single<(&mut Text, &mut TextColor), With<RecordState>>,
) {
    let now = time.elapsed_secs();
    if taking.0.is_some_and(|since| now - since >= arena_shared::config::LONGEST_TAKE_TICKS as f32 / arena_shared::config::TICK_HZ as f32) {
        taking.0 = None;
    }
    let (interaction, mut border) = record.into_inner();
    if clicked(interaction) {
        taking.0 = match taking.0 {
            None => Some(now),
            Some(_) => None,
        };
        request(&mut sender, RoomRequest::Record(taking.0.is_some()));
    }
    let (label, edge, tint) = if taking.0.is_some() {
        ("REC", palette::ui::ACCENT, palette::ui::ACCENT)
    } else if kept.0.is_none() {
        ("NO TAKE", palette::ui::MUTED.with_alpha(0.5), palette::ui::MUTED)
    } else {
        ("OFF", palette::ui::MUTED.with_alpha(0.5), palette::ui::MUTED)
    };
    border.set_if_neq(BorderColor::all(edge));
    let (mut text, mut color) = state.into_inner();
    if text.0 != label {
        text.0 = label.to_string();
    }
    color.set_if_neq(TextColor(tint));
    // On a channel of its own (`Takes`): a take is many packets, and our commands mustn't wait
    // behind it.
    if clicked(*bot)
        && let Some(take) = &kept.0
    {
        sender.send::<Takes>(RoomRequest::PlaceBot(take.clone()));
    }
}

/// The map button asks the server for the next map (dummies placed go with the old one, so
/// placing stops), and shows the one we're on.
fn switch_map(
    room: Res<CurrentRoom>,
    button: Single<Ref<Interaction>, With<MapButton>>,
    mut name: Single<&mut Text, With<MapName>>,
    mut placing: ResMut<Placing>,
    mut sender: Single<&mut MessageSender<RoomRequest>, With<Client>>,
) {
    let Some(map) = room.0.as_ref().map(|r| r.map) else { return };
    if clicked(*button) {
        request(&mut sender, RoomRequest::SetMap(map.next()));
        placing.set_if_neq(Placing::default());
    }
    if name.0 != map.label() {
        name.0 = map.label().to_string();
    }
}
