//! Where a downed fighter lies: healing light pooled on the ground round them, a cross of it under
//! them, faint, filling out bright from the middle as an ally picks them up (as far as the rescue
//! has got), and wisps of it rising off them, so they're found from afar.

use super::*;

use crate::swish::noise;

/// A downed fighter's mark: its bright cross (`fill`, scaled to the rescue) and when it last let a
/// wisp rise.
#[derive(Component)]
pub(super) struct DownMark {
    of: Entity,
    fill: Entity,
    wisp_at: f32,
}

/// How far the cross reaches, as a share of the rescue's reach; and how see-through its faint
/// outline is (a share of the way to clear).
const CROSS_REACH: f32 = 0.8;
const CROSS_FAINT: f32 = 0.7;

/// How often a wisp rises off the downed (seconds).
const WISP_EVERY: f32 = 0.12;

/// Marks every downed fighter where they lie, the veins growing with their rescue; the mark goes
/// when they're back up.
pub(super) fn mark_downed(
    mut commands: Commands,
    time: Res<Time>,
    art: Res<FxArt>,
    map: Res<crate::rooms::CurrentMap>,
    downed: Query<(Entity, &Pos, &Downed, Option<&arena_shared::protocol::Motion>, Option<&crate::render::PredictedWalk>)>,
    mut marks: Query<(Entity, &mut DownMark, &mut Transform)>,
    mut fills: Query<&mut Transform, Without<DownMark>>,
) {
    let now = time.elapsed_secs();
    // On what they lie on (a terrace, a roof, a riverbed), not the plane it all stands on.
    let lies_at = |pos: &Pos, motion, predicted| arena::to_world(pos.0, crate::render::ground_under(map.map(), motion, predicted, pos.0));
    for (mark, mut down, mut transform) in &mut marks {
        let Ok((_, pos, downed, motion, predicted)) = downed.get(down.of) else {
            commands.entity(mark).despawn();
            continue;
        };
        let at = lies_at(pos, motion, predicted);
        transform.translation = at;
        if let Ok(mut fill) = fills.get_mut(down.fill) {
            let r = REVIVE_RADIUS * CROSS_REACH * downed.rescue;
            fill.scale = Vec3::new(r, 1.0, r);
        }
        if now >= down.wisp_at {
            down.wisp_at = now + WISP_EVERY;
            let k = (now * 1000.0) as u32;
            let (angle, out) = (noise(k, 1) * std::f32::consts::TAU, 0.5 * noise(k, 2));
            let from = at + Vec3::new(angle.cos() * out, 0.2, angle.sin() * out);
            let rise = Motion::Thrown { velocity: Vec3::Y * (1.2 + noise(k, 3)), gravity: -0.3, tumble: Vec3::ZERO };
            put(&mut commands, &art.mote, Part::new(now, [0.15, 0.9, 1.6], Ink::Heal, from).size(0.06 + 0.05 * noise(k, 4)).motion(rise).flicker(0.3).shrink(0.2));
        }
    }
    for (fighter, pos, _, motion, predicted) in &downed {
        if marks.iter().any(|(_, mark, _)| mark.of == fighter) {
            continue;
        }
        let pool = Transform::from_xyz(0.0, 0.03, 0.0).with_scale(Vec3::new(REVIVE_RADIUS, 1.0, REVIVE_RADIUS));
        let pool = commands.spawn((Mesh3d(art.splotch[0].clone()), MeshMaterial3d(art.ink(Ink::HealMist, 0.0).clone()), pool, NotShadowCaster, NotShadowReceiver)).id();
        let reach = REVIVE_RADIUS * CROSS_REACH;
        let outline = Transform::from_xyz(0.0, 0.04, 0.0).with_scale(Vec3::new(reach, 1.0, reach));
        let outline = commands.spawn((Mesh3d(art.cross.clone()), MeshMaterial3d(art.ink(Ink::Heal, CROSS_FAINT).clone()), outline, NotShadowCaster, NotShadowReceiver)).id();
        let fill = Transform::from_xyz(0.0, 0.05, 0.0).with_scale(Vec3::new(0.0, 1.0, 0.0));
        let fill = commands.spawn((Mesh3d(art.cross.clone()), MeshMaterial3d(art.ink(Ink::Heal, 0.0).clone()), fill, NotShadowCaster, NotShadowReceiver)).id();
        commands
            .spawn((DownMark { of: fighter, fill, wisp_at: 0.0 }, Transform::from_translation(lies_at(pos, motion, predicted)), Visibility::Inherited))
            .add_children(&[pool, outline, fill]);
    }
}
