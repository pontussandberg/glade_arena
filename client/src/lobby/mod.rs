//! The character select: home (once connected, and back from practice or a lobby) and a room's
//! lobby. Pick a fighter, see it up close, and go. Laid out like a classic character select:
//!
//! - the fighter stands on a stage filling the screen (drag to turn it)
//! - who we are in a badge over the fighter's head, at one height for every fighter
//! - what it is and does on the left, a pane that folds open and shut like the lobbies: its
//!   header (role and name) always; open, cards under it with its stat frame (as in the arena),
//!   and its passive and ability
//! - the fighters to pick from in a row of tiles at the bottom (click, or press the number)
//! - on the right, the side panel: at home, the lobbies to join or create and the leaderboards
//!   (`browser.rs`: "Play with friends" and "Leaderboards"); in a room, its name, mode and map,
//!   who's in it (by team), the
//!   team buttons, and for the leader the mode and map switches
//! - the way in at the bottom right: at home, play solo and practice; in a room, the
//!   leader's start, or once the match is on, into the arena
//! - the settings at the bottom left: a button, and over it the pane of sliders (`settings`),
//!   while it's open
//!
//! In a room, the picked fighter goes to the server as it's picked: the others see it, and the
//! start (or the way in) takes us in as it.
//!
//! The tiles are built from the class file, so a new class shows up without code changes. The
//! stage is a crag at the edge of the forest, high over the arena: behind the fighter lies the
//! map we'll fight on (our room's, built and lit as in the fight, and built again when the
//! leader switches it), hazy in the distance. While the lobby is open the camera stays on the
//! stage instead of over the arena. The fighter on it is posed by the same rig as in the fight
//! (`rig/`), so it looks exactly as it will.

use arena_shared::protocol::{ClassId, RoomRequest};
use bevy::light::CascadeShadowConfig;
use bevy::pbr::DistanceFog;
use bevy::prelude::*;
use lightyear::prelude::client::*;
use lightyear::prelude::*;

use crate::ChosenClass;
use crate::camera::{CameraControl, CameraMoves, Orbit};
use crate::arena::palette::ui::ACCENT;
use crate::arena::{self, palette};
use crate::plain::PlainMaterial;
use crate::render::{ButtonFill, GameUi, button, clicked, shown, ui_text};
use crate::rooms::{CurrentMap, Me, Picking, Screen};

mod stage;
use stage::*;
mod picker;
use picker::*;
mod cards;
pub(crate) use cards::*;
mod room;
use room::*;

pub struct LobbyPlugin;

impl Plugin for LobbyPlugin {
    fn build(&self, app: &mut App) {
        // Fighting and the arena's camera only in the arena. No fighting input while picking: an
        // ability pressed here would otherwise be kept until it's sent, and go off the moment we spawn.
        app.configure_sets(Update, CameraControl.run_if(in_state(Screen::InGame)));
        app.configure_sets(Update, crate::PlayerControls.run_if(in_state(Screen::InGame)));
        app.insert_resource(DetailsOpen(true));
        app.init_resource::<room::RoomOpen>();
        app.add_systems(OnEnter(Picking), open_lobby);
        app.add_systems(OnExit(Picking), close_lobby);
        app.add_systems(
            Update,
            (
                (move_stage, pick_fighter, fold_details, show_fighter, show_details, (fold_room, show_room, room_buttons).chain().run_if(in_state(Screen::Room)), enter_arena, scroll_panel).chain(),
                show_status,
                toggle_settings,
                (turn_stage_camera, place_name_tag).chain().in_set(CameraMoves),
                liven_stage,
                raise_crag,
            )
                .run_if(in_state(Picking)),
        );
        app.add_systems(Update, hide_game_ui.run_if(not(in_state(Screen::InGame))));
        app.add_systems(OnEnter(Screen::InGame), show_game_ui);
    }
}

/// Spacing steps (pixels).
pub(crate) const GAP: f32 = 8.0;
pub(crate) const MARGIN: f32 = 40.0;
/// The side panel's width.
const SIDE_WIDTH: f32 = 456.0;
/// How tall the row of buttons at the bottom is (with the status line over it), which the side
/// panel stops above.
const BOTTOM_ROW: f32 = 84.0;

/// What the lobby shows, while it's open.
#[derive(Resource)]
struct Lobby {
    selected: ClassId,
    /// The fighter on the stage, and which class it is.
    shown: Option<(Entity, ClassId)>,
    /// What lifts the fighter up onto the stage and turns it there: it stands at its `Pos` on the
    /// ground facing +x, as in the fight (the rig keeps its feet there and sets its facing), so
    /// it goes under this.
    lift: Entity,
    /// Where the stage stands, for the map shown (`Stage::of`).
    stage: Stage,
    view: Orbit,
    /// Which way the camera looks from, before its sway; dragging turns it.
    facing: f32,
}

/// Everything the lobby spawned: despawned when it closes.
#[derive(Component)]
struct LobbyPart;

#[derive(Component)]
struct FighterTile(ClassId);

/// Our name badge, over the fighter.
#[derive(Component)]
struct NameTag;

/// The big button: at home it opens the lobbies; in a room it's the way into the match.
#[derive(Component)]
struct EnterButton;

/// The small button over it, at home only: practice.
#[derive(Component)]
struct PracticeButton;

/// The way in's text, and the hint under it.
#[derive(Component)]
struct EnterLabel;

/// The left column's content, rebuilt for the selected fighter.
#[derive(Component)]
struct Details;

/// Whether the details pane is open; it stays as it was left, whichever fighter is picked.
#[derive(Resource)]
struct DetailsOpen(bool);

/// The details pane's header: a click opens or folds it.
#[derive(Component)]
struct DetailsHeader;

/// The column on the right: home's lobbies (`browser.rs`), or the room we're in, rebuilt when it
/// changes.
#[derive(Component)]
pub struct SidePanel;

/// What a button in the room column asks the server for.
#[derive(Component, Clone)]
struct RoomButton(RoomRequest);

#[derive(Component)]
struct Status;

/// Opens (and closes) the settings pane in the corner over it.
#[derive(Component)]
struct SettingsButton;

/// The settings pane, shown while it's open.
#[derive(Component)]
struct SettingsPane;

fn open_lobby(
    mut commands: Commands,
    current: Res<CurrentMap>,
    chosen: Res<ChosenClass>,
    me: Option<Res<Me>>,
    settings: Res<crate::settings::Settings>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<PlainMaterial>>,
    mut shadows: Single<&mut CascadeShadowConfig, With<DirectionalLight>>,
    mut lens: Single<&mut Projection, With<crate::camera::CameraRig>>,
) {
    **shadows = arena::sun_shadows(VISTA_SHADOWS);
    // The stage is framed for this lens (the arena takes its own on the way in: `camera::wide_lens`).
    **lens = Projection::Perspective(PerspectiveProjection::default());
    // The fighter we last went in as.
    let selected = chosen.0.unwrap_or_else(|| ClassId::playable().next().expect("at least one class"));
    let stage = Stage::of(current.0);
    let front = FRONT + stage_turn(&stage);
    let view = stage.view(front);
    let lift = commands.spawn((LobbyPart, lift_at(&stage), Visibility::default())).id();
    commands.insert_resource(Lobby { selected, shown: None, lift, stage, view, facing: front });
    spawn_stage(&mut commands, &mut meshes, &mut materials, &stage);
    spawn_screen(&mut commands, me.as_ref().map_or("", |me| &me.name), &settings);
}

fn close_lobby(
    mut commands: Commands,
    parts: Query<Entity, With<LobbyPart>>,
    mut haze: Single<&mut DistanceFog, With<crate::camera::CameraRig>>,
    mut shadows: Single<&mut CascadeShadowConfig, With<DirectionalLight>>,
) {
    haze.falloff = arena::haze().falloff;
    **shadows = arena::sun_shadows(arena::SUN_SHADOWS);
    commands.remove_resource::<Lobby>();
    for part in &parts {
        commands.entity(part).despawn();
    }
}

/// The screen over the stage: our `name` over the fighter (`place_name_tag`), the selected fighter's details on the
/// left, the side panel on the right, and along the bottom the controls hint, the fighter tiles
/// and the way in.
fn spawn_screen(commands: &mut Commands, name: &str, settings: &crate::settings::Settings) {
    commands
        .spawn((
            LobbyPart,
            Node {
                position_type: PositionType::Absolute,
                width: percent(100.0),
                height: percent(100.0),
                flex_direction: FlexDirection::Column,
                justify_content: JustifyContent::SpaceBetween,
                padding: UiRect::all(px(MARGIN)),
                ..default()
            },
            GlobalZIndex(10),
        ))
        .with_children(|screen| {
            // The bottom row in three columns: the outer two share what the middle leaves, so the
            // middle is centered.
            let side = |justify: JustifyContent| Node { flex_grow: 1.0, flex_basis: px(0.0), justify_content: justify, ..default() };
            // Who we are, centered over the fighter's head (its height set as the camera moves).
            screen
                .spawn((
                    NameTag,
                    Node {
                        position_type: PositionType::Absolute,
                        left: px(0.0),
                        right: px(0.0),
                        justify_content: JustifyContent::Center,
                        ..default()
                    },
                ))
                .with_children(|bar| {
                    bar.spawn((
                        Node {
                            column_gap: px(GAP * 1.5),
                            align_items: AlignItems::Center,
                            padding: UiRect::axes(px(12.0), px(4.0)),
                            border: UiRect::bottom(px(2.0)),
                            ..default()
                        },
                        BackgroundColor(palette::ui::PANEL),
                        BorderColor::all(ACCENT),
                    ))
                    .with_children(|badge| {
                        badge.spawn(label("Guest"));
                        badge.spawn(ui_text(name, 16.0, ACCENT));
                    });
                });
            screen.spawn((
                SidePanel,
                Visibility::Hidden,
                Scrolls,
                ScrollPosition::default(),
                bevy::ui::RelativeCursorPosition::default(),
                // Down to just above the buttons at the bottom, never over them: what doesn't fit
                // scrolls (the mouse wheel over it).
                Node {
                    position_type: PositionType::Absolute,
                    top: px(MARGIN),
                    bottom: px(MARGIN + BOTTOM_ROW),
                    right: px(MARGIN),
                    width: px(SIDE_WIDTH),
                    flex_direction: FlexDirection::Column,
                    row_gap: px(GAP * 1.5),
                    overflow: Overflow::scroll_y(),
                    ..default()
                },
            ));
            screen.spawn((
                Details,
                // Fills the height above the bottom row, its content from the top (level with
                // the side panel's): the name stays put whichever fighter is picked, however long
                // its details.
                Node {
                    flex_direction: FlexDirection::Column,
                    flex_grow: 1.0,
                    row_gap: px(GAP * 1.5),
                    width: px(340.0),
                    margin: UiRect::bottom(px(GAP * 3.0)),
                    ..default()
                },
            ));
            screen.spawn(Node { align_items: AlignItems::FlexEnd, ..default() }).with_children(|bottom| {
                bottom.spawn(side(JustifyContent::FlexStart)).with_children(|left| {
                    left.spawn((SettingsButton, button("SETTINGS", 14.0, palette::ui::PANEL, palette::ui::TEXT, palette::ui::MUTED.with_alpha(0.5))));
                });
                bottom.spawn(Node { column_gap: px(GAP * 1.5), ..default() }).with_children(|tiles| {
                    for id in ClassId::playable() {
                        spawn_tile(tiles, id);
                    }
                });
                bottom.spawn(side(JustifyContent::FlexEnd)).with_children(|right| {
                    right
                        .spawn(Node { flex_direction: FlexDirection::Column, align_items: AlignItems::Stretch, row_gap: px(GAP), ..default() })
                        .with_children(|column| {
                            column.spawn((Status, ui_text("", 12.0, palette::ui::MUTED), Node { align_self: AlignSelf::FlexEnd, ..default() }));
                            // Practice beside the big button, not over it: one row.
                            column.spawn(Node { column_gap: px(GAP), align_items: AlignItems::Stretch, ..default() }).with_children(|row| {
                                row.spawn((
                                    PracticeButton,
                                    Button,
                                    ButtonFill(palette::ui::PANEL),
                                    Node {
                                        padding: UiRect::axes(px(20.0), px(16.0)),
                                        justify_content: JustifyContent::Center,
                                        align_items: AlignItems::Center,
                                        border: UiRect::all(px(1.0)),
                                        ..default()
                                    },
                                    BorderColor::all(palette::ui::MUTED.with_alpha(0.5)),
                                    BackgroundColor(palette::ui::PANEL),
                                ))
                                .with_child(ui_text("PRACTICE", 14.0, palette::ui::TEXT));
                                row.spawn((
                                    EnterButton,
                                    Button,
                                    Node { padding: UiRect::axes(px(36.0), px(16.0)), justify_content: JustifyContent::Center, ..default() },
                                    BackgroundColor(ACCENT),
                                ))
                                .with_child((EnterLabel, ui_text("PLAY SOLO", 18.0, palette::ui::PANEL)));
                            });
                        });
                });
            });
            // The settings pane, over the corner by its button.
            screen
                .spawn((
                    SettingsPane,
                    Visibility::Hidden,
                    Node { position_type: PositionType::Absolute, left: px(MARGIN), bottom: px(MARGIN + BOTTOM_ROW), ..default() },
                ))
                .with_children(|corner| {
                    crate::settings::spawn_pane(corner, settings);
                });
        });
}

/// The Settings button opens the pane, and shuts it again.
fn toggle_settings(button: Query<Ref<Interaction>, With<SettingsButton>>, mut panes: Query<&mut Visibility, With<SettingsPane>>) {
    if !button.iter().any(clicked) {
        return;
    }
    for mut pane in &mut panes {
        *pane = shown(*pane == Visibility::Hidden);
    }
}

/// The in-game HUD and minimap stay hidden until we're in the arena.
fn hide_game_ui(mut game_ui: Query<&mut Visibility, With<GameUi>>) {
    for mut visibility in &mut game_ui {
        visibility.set_if_neq(Visibility::Hidden);
    }
}

fn show_game_ui(mut game_ui: Query<&mut Visibility, With<GameUi>>) {
    for mut visibility in &mut game_ui {
        visibility.set_if_neq(Visibility::Inherited);
    }
}

/// How far (pixels) a notch of the mouse wheel scrolls the side panel.
const WHEEL_STEP: f32 = 48.0;

/// The mouse wheel scrolls what's under it (the side panel, a pane's body), never past its ends.
pub(super) fn scroll_panel(
    mut wheel: MessageReader<bevy::input::mouse::MouseWheel>,
    mut scrolling: Query<(&mut ScrollPosition, &bevy::ui::RelativeCursorPosition, &ComputedNode), With<Scrolls>>,
) {
    let mut by = 0.0;
    for event in wheel.read() {
        by -= match event.unit {
            bevy::input::mouse::MouseScrollUnit::Line => event.y * WHEEL_STEP,
            bevy::input::mouse::MouseScrollUnit::Pixel => event.y,
        };
    }
    if by == 0.0 {
        return;
    }
    for (mut scroll, cursor, node) in &mut scrolling {
        if !cursor.cursor_over() {
            continue;
        }
        let most = ((node.content_size.y - node.size.y) * node.inverse_scale_factor).max(0.0);
        let y = (scroll.y + by).clamp(0.0, most);
        if scroll.y != y {
            scroll.y = y;
        }
    }
}
