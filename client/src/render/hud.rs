//! The game's HUD: the status corner (ping, key hints), the controls panel, and the shared UI
//! pieces other panels are built from (corner panels, fold headers, buttons, key chips).

use super::*;

use std::fmt::Write;

use crate::Me;
use crate::casting::key_label;
use crate::rooms::save_setting;
use crate::arena::palette;

/// Top left: the connection (ping, or connecting / disconnected) and whether you're dead, with
/// the keys under it (`KeyHints`).
#[derive(Component)]
pub(super) struct Status;

#[derive(Component)]
pub(super) struct KeyHints;

/// Whether the key hints are unfolded (folded away by default, so they're out of the way in a
/// fight). The browser keeps it, as "open" or "closed".
#[derive(Resource)]
pub(super) struct ControlsOpen(pub(super) bool);

pub(super) const CONTROLS_KEY: &str = "arena.controls";

/// "Controls", over the key hints: clicking it folds them away or out, its `fold_sign` saying
/// which.
#[derive(Component)]
pub(super) struct ControlsHeader {
    pub(super) sign: Entity,
}

/// A HUD control a left click is for: clicking it never attacks (`read_local_input`).
#[derive(Component)]
pub(crate) struct HudButton;

/// The in-game UI (HUD, minimap): hidden while the lobby is open.
#[derive(Component)]
pub(crate) struct GameUi;

/// A see-through HUD panel in a top corner (the right one, or the left), its contents in a
/// column `gap` pixels apart.
pub(crate) fn corner_panel(right: bool, gap: f32) -> impl Bundle {
    (
        GameUi,
        Node {
            position_type: PositionType::Absolute,
            top: px(8.0),
            left: if right { Val::Auto } else { px(8.0) },
            right: if right { px(8.0) } else { Val::Auto },
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::FlexStart,
            row_gap: px(gap),
            padding: UiRect::axes(px(10.0), px(8.0)),
            ..default()
        },
        BackgroundColor(palette::ui::PANEL),
    )
}

/// A disclosure's header (its `fold_sign`, then its label, as children): clicking it folds what's
/// under it away or out.
pub(crate) fn fold_header() -> impl Bundle {
    (HudButton, Interaction::default(), Node { column_gap: px(8.0), align_items: AlignItems::Center, ..default() })
}

/// Every disclosure's sign, the one way the UI says "there's more here": + while folded (a click
/// shows what's under it), - while open (a click folds it away). Two bars, not text, so it's crisp
/// and centered at any size.
#[derive(Component)]
pub(crate) struct FoldSign;

/// A fold sign's upright bar, shown only while folded: what makes the - a +.
#[derive(Component)]
pub(crate) struct FoldUpright;

/// A fold sign `size` pixels square, in `color`, showing `open` (`turn_fold_sign` changes it).
pub(crate) fn fold_sign(open: bool, size: f32, color: Color) -> impl Bundle {
    let thick = (size / 5.0).round().max(2.0);
    let middle = ((size - thick) / 2.0).round();
    let bar = |left: f32, top: f32, width: f32, height: f32| Node {
        position_type: PositionType::Absolute,
        left: px(left),
        top: px(top),
        width: px(width),
        height: px(height),
        ..default()
    };
    (
        FoldSign,
        Node { width: px(size), height: px(size), ..default() },
        children![
            (bar(0.0, middle, size, thick), BackgroundColor(color)),
            (FoldUpright, bar(middle, 0.0, thick, size), BackgroundColor(color), shown(!open)),
        ],
    )
}

/// Shows `open` on the fold sign `sign`.
pub(crate) fn turn_fold_sign(sign: Entity, open: bool, uprights: &mut Query<(&ChildOf, &mut Visibility), With<FoldUpright>>) {
    for (parent, mut visibility) in uprights {
        if parent.parent() == sign {
            visibility.set_if_neq(shown(!open));
        }
    }
}

/// How big a HUD disclosure's sign is.
pub(crate) const HUD_FOLD_SIGN: f32 = 8.0;

/// Text in the UI's font at `size` pixels.
pub(crate) fn ui_text(value: impl Into<String>, size: f32, color: Color) -> impl Bundle {
    (Text::new(value), TextFont { font_size: FontSize::Px(size), ..default() }, TextColor(color))
}

/// Sets a bar's fill to `fraction` (0..1) of its width, touching the node only if it changed.
pub(crate) fn set_fill(fill: &mut Node, fraction: f32) {
    let width = percent(fraction.clamp(0.0, 1.0) * 100.0);
    if fill.width != width {
        fill.width = width;
    }
}

/// A key (or a badge like it) in a thin box: `text` in `color`, boxed in `border`.
pub(crate) fn key_chip(text: impl Into<String>, size: f32, color: Color, border: Color) -> impl Bundle {
    (
        Node { padding: UiRect::axes(px(6.0), px(2.0)), border: UiRect::all(px(1.0)), ..default() },
        BorderColor::all(border),
        children![ui_text(text, size, color)],
    )
}

/// A button's color when nothing's on it; `light_buttons` brightens it under the mouse.
#[derive(Component, Clone, Copy)]
pub(crate) struct ButtonFill(pub Color);

/// A button reading `label` (in `text_color`) on `fill`, with a thin `border`.
pub(crate) fn button(label: impl Into<String>, size: f32, fill: Color, text_color: Color, border: Color) -> impl Bundle {
    (
        Button,
        ButtonFill(fill),
        Node {
            padding: UiRect::axes(px(size * 1.2), px(size * 0.6)),
            border: UiRect::all(px(1.0)),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            ..default()
        },
        BackgroundColor(fill),
        BorderColor::all(border),
        children![ui_text(label, size, text_color)],
    )
}

/// The Home button's icon, a house: `#` is a pixel, `.` is see-through.
pub(super) const HOUSE: &[&str] = &[
    "....#....",
    "...###.#.",
    "..#####..",
    ".#######.",
    "#########",
    ".##...##.",
    ".##...##.",
    ".##...##.",
];

/// A picture `width` by `height` of `texels` (sRGB, four bytes each, row by row from the top
/// left), only on the GPU, its pixels crisp, not blurred, however big it's drawn.
pub(crate) fn crisp_image(width: u32, height: u32, texels: Vec<u8>) -> Image {
    use bevy::asset::RenderAssetUsages;
    use bevy::image::ImageSampler;
    use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
    let size = Extent3d { width, height, depth_or_array_layers: 1 };
    let mut image = Image::new(size, TextureDimension::D2, texels, TextureFormat::Rgba8UnormSrgb, RenderAssetUsages::RENDER_WORLD);
    image.sampler = ImageSampler::nearest();
    image
}

/// Pixel art drawn from `rows` (`#` a pixel, anything else see-through), each pixel `pixel`
/// pixels square, in `color`: one picture, crisp at any size. (A node for each pixel made Bevy
/// go over hundreds of them every frame.)
pub(crate) fn pixel_art(parent: &mut ChildSpawnerCommands, rows: &[&str], pixel: f32, color: Color) {
    let width = rows.iter().map(|row| row.chars().count()).max().unwrap_or(0);
    if width == 0 {
        return;
    }
    let [r, g, b, a] = color.to_srgba().to_u8_array();
    let texels = rows
        .iter()
        .flat_map(|row| {
            let row: Vec<char> = row.chars().collect();
            (0..width).flat_map(move |x| if row.get(x) == Some(&'#') { [r, g, b, a] } else { [0; 4] })
        })
        .collect();
    let image = crisp_image(width as u32, rows.len() as u32, texels);
    let node = Node { width: px(width as f32 * pixel), height: px(rows.len() as f32 * pixel), ..default() };
    let art = parent.spawn(node).id();
    parent.commands().queue(move |world: &mut World| {
        let image = world.resource_mut::<Assets<Image>>().add(image);
        if let Ok(mut art) = world.get_entity_mut(art) {
            art.insert(ImageNode { image_mode: NodeImageMode::Stretch, ..ImageNode::new(image) });
        }
    });
}

/// What makes a node a button that lights up like `button`'s, on `fill`, for one laid out by hand.
pub(crate) fn button_fill(fill: Color) -> impl Bundle {
    (Button, ButtonFill(fill), BackgroundColor(fill))
}

/// Buttons brighten under the mouse, and more while pressed.
pub(super) fn light_buttons(mut buttons: Query<(&Interaction, &ButtonFill, &mut BackgroundColor), Changed<Interaction>>) {
    for (interaction, fill, mut background) in &mut buttons {
        let color = match interaction {
            Interaction::None => fill.0,
            Interaction::Hovered => fill.0.lighter(0.08),
            Interaction::Pressed => fill.0.lighter(0.16),
        };
        background.set_if_neq(BackgroundColor(color));
    }
}

/// Whether a button was clicked this frame.
pub(crate) fn clicked(interaction: Ref<Interaction>) -> bool {
    interaction.is_changed() && *interaction == Interaction::Pressed
}

/// Visible (if its parent is) or hidden.
pub(crate) fn shown(visible: bool) -> Visibility {
    if visible { Visibility::Inherited } else { Visibility::Hidden }
}

/// Frames counted toward the shown frame rate: the seconds and frames so far, and the rate shown,
/// recounted twice a second so the text doesn't churn every frame.
#[derive(Default)]
pub(super) struct FrameRate {
    pub(super) seconds: f32,
    pub(super) frames: u32,
    pub(super) shown: u32,
}

/// The ping and frame rate (and, for watching the netcode, the jitter and the prediction's
/// numbers), or that we're connecting, cut off or turned away.
pub(super) fn update_status(
    time: Res<Time<Real>>,
    mut frame_rate: Local<FrameRate>,
    mut status: Single<&mut Text, With<Status>>,
    client: Query<(&Link, Has<Connected>, Option<&Disconnected>), With<Client>>,
    turned_away: Res<crate::rooms::TurnedAway>,
    predicted: Query<(&PredictedWalk, &Pos, &arena_shared::protocol::Motion), With<crate::Me>>,
) {
    frame_rate.seconds += time.delta_secs();
    frame_rate.frames += 1;
    // Rewritten only as the frame rate is recounted: a text that changed every frame would have
    // the UI laid out again every frame.
    if frame_rate.seconds < 0.5 {
        return;
    }
    *frame_rate = FrameRate { shown: (frame_rate.frames as f32 / frame_rate.seconds).round() as u32, ..default() };
    let Ok((link, connected, disconnected)) = client.single() else { return };
    let mut text = String::new();
    if let Some(why) = &turned_away.0 {
        let _ = write!(text, "{}{why}.", if disconnected.is_some() { "DISCONNECTED. " } else { "TURNED AWAY. " });
    } else if let Some(disconnected) = disconnected {
        let _ = write!(text, "DISCONNECTED ({}). Trying again; reload the page if it doesn't come back.", disconnected.reason);
    } else if !connected {
        text.push_str("connecting...");
    } else {
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
        let _ = write!(text, "ping {:.0} ms   {} fps   jitter {:.0} ms", ms(link.stats.rtt), frame_rate.shown, ms(link.stats.jitter));
        // The prediction's numbers: how far ahead of the server it steps our keys, the glide it
        // still has to show away, and the last correction worth noticing.
        if let Ok((predicted, pos, motion)) = predicted.single() {
            let lead = predicted.lead().map_or("?".to_string(), |lead| format!("{lead:.1}"));
            let _ = write!(text, "   lead {lead} t   glide {:.2} m   fix {:.2} m", predicted.error(), predicted.last_fix());
            // Where we are: our position, and how high we're shown (and told we are).
            let _ = write!(text, "   at {:.1}, {:.1}   up {:.2} ({:.2}) m", pos.0.x, pos.0.y, predicted.height, motion.height);
        }
    }
    // Only touch the component when the text changed, so Bevy doesn't re-layout it every frame.
    if status.0 != text {
        status.0 = text;
    }
}

/// A line for what the server last refused us (`rooms::Refusal`), in the arena: one under the
/// status corner, and one in the practice tools' panel (`practice`), which is the one shown
/// while practicing. It takes no room while there's nothing to say.
#[derive(Component)]
pub(crate) struct RefusalLine {
    pub(crate) practice: bool,
}

/// A `RefusalLine`, at `size` pixels, a child of its panel. The practice panel has no gap
/// between its parts, so that one keeps off the tools above it by a margin of its own.
pub(crate) fn refusal_line(practice: bool, size: f32) -> impl Bundle {
    let margin = if practice { UiRect::top(px(8.0)) } else { UiRect::DEFAULT };
    (RefusalLine { practice }, ui_text("", size, palette::ui::ACCENT), Node { display: Display::None, margin, ..default() })
}

/// Shows a fresh refusal on the line for where we are (practice or not), and clears it once
/// it's old.
///
/// Coming into view, the line is given the width its panel has without it, so it wraps instead
/// of widening the panel. That width is set in pixels, from the panel's last layout: a line
/// sized off the panel in the layout itself (no width of its own, at least the panel's) has its
/// height taken while it's still no width at all, a word to a row, and keeps that height.
pub(super) fn show_refusal(
    time: Res<Time>,
    refusal: Res<crate::rooms::Refusal>,
    room: Res<crate::rooms::CurrentRoom>,
    mut lines: Query<(&RefusalLine, &ChildOf, &mut Text, &mut Node)>,
    panels: Query<&ComputedNode>,
) {
    let practicing = room.0.as_ref().is_some_and(|room| room.practice);
    let why = refusal.shown(time.elapsed_secs());
    for (line, child_of, mut text, mut node) in &mut lines {
        let why = if line.practice == practicing { why } else { "" };
        if text.0 != why {
            if text.0.is_empty() {
                let inner = panels.get(child_of.parent()).map_or(0.0, |panel| {
                    let inset = panel.content_inset();
                    (panel.unrounded_size.x - inset.min_inset.x - inset.max_inset.x) * panel.inverse_scale_factor()
                });
                node.width = if inner > 0.0 { px(inner) } else { Val::Auto };
            }
            text.0 = why.to_string();
            node.display = if why.is_empty() { Display::None } else { Display::Flex };
        }
    }
}

/// A click on "Controls" folds the key hints away or out (and the browser remembers it).
pub(super) fn fold_controls(
    header: Single<(Ref<Interaction>, &ControlsHeader)>,
    mut open: ResMut<ControlsOpen>,
    mut hints: Single<&mut Node, With<KeyHints>>,
    mut uprights: Query<(&ChildOf, &mut Visibility), With<FoldUpright>>,
) {
    let (interaction, header) = header.into_inner();
    if clicked(interaction) {
        open.0 = !open.0;
        save_setting(CONTROLS_KEY, if open.0 { "open" } else { "closed" });
    }
    if !open.is_changed() {
        return;
    }
    hints.display = if open.0 { Display::Grid } else { Display::None };
    turn_fold_sign(header.sign, open.0, &mut uprights);
}

/// The keys, one per row: the key in a chip, then what it does. Rebuilt when our class changes,
/// for its abilities' keys.
pub(super) fn update_key_hints(
    mut commands: Commands,
    me: Query<&ClassId, With<Me>>,
    hints: Single<Entity, With<KeyHints>>,
    mut built_for: Local<Option<Option<ClassId>>>,
) {
    let class = me.single().ok().copied();
    if *built_for == Some(class) {
        return;
    }
    *built_for = Some(class);
    // Our class's abilities' keys (none before our fighter is in).
    let abilities = class
        .iter()
        .flat_map(|class| class.def().abilities())
        .map(|(slot, _)| key_label(slot))
        .collect::<Vec<_>>();
    let abilities = (abilities.join(" "), if abilities.len() == 1 { "ability" } else { "abilities" });
    let keys: [(&str, &str); 14] = [
        ("Click", "capture the mouse"),
        ("Mouse", "look / aim"),
        ("WASD", "move"),
        ("Hold Shift", "sprint"),
        ("Q E", "roll left / right"),
        ("Hold left click", "attack"),
        (&abilities.0, abilities.1),
        ("Space", "jump"),
        ("F", "interact"),
        ("Wheel, + -", "zoom"),
        ("Hold Tab", "scoreboard"),
        ("Tab + Right click", "free the mouse"),
        ("F1", "watch next fighter"),
        ("Esc", "menu"),
    ];
    commands.entity(*hints).despawn_children().with_children(|grid| {
        for (key, action) in keys {
            grid.spawn(key_chip(key, 11.0, palette::ui::TEXT, palette::ui::MUTED.with_alpha(0.5)));
            grid.spawn(ui_text(action, 12.0, palette::ui::MUTED));
        }
    });
}
