//! What stands in the way on a map, as boxes: every wall, rock, crate, house and roof, fence,
//! parapet, post, tree trunk and chimney is one or a few (`Collider`), worked out once from the map
//! (`build`) and listed by the tiles they're near, so a move only looks at what's around it.
//! A box stops a body from the side up to its top, holds it up from above, and lets it under if
//! the body fits beneath (`Map::colliders_block`, `Map::floor_at`, `Map::ceiling_at`); it stops a
//! shot that flies into it, and one over its top clears it (`Map::shot_meets`). The scene
//! draws each from the same numbers (`Map::ruin_at`, `boulder`, `Map::parapet`,
//! `Map::torch_post`, `Map::stall`, `Map::tower_ground`, the `House`, `Tower` and well
//! constants), so what's drawn is what's hit: anything that looks solid is (only clutter, the
//! grass and pebbles and rubble underfoot, is walked through).

use bevy::math::{IVec2, Vec2, Vec3};

use super::{CLIMB, CRATE, FENCE_TOP, House, Map, NAV_RADIUS, Tower, PARAPET_DROP, PARAPET_HEIGHT, PARAPET_IN, PARAPET_THICK, SIDES, STEP_UP, STEPS, TORCH_POST, TORCH_STAKE, TREE_TRUNK, TREE_TRUNK_HALF, Tile};
use crate::config::BODY_HEIGHT;

/// A box standing in the way (on the gameplay plane, `lo` to `hi`; heights in meters), or a
/// roof: its top sloping down either side of a ridge (`Roof`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Collider {
    pub lo: Vec2,
    pub hi: Vec2,
    pub bottom: f32,
    /// Its top; a roof's along its ridge.
    pub top: f32,
    pub roof: Option<Roof>,
    /// Whether it cuts what flies through it, a shot or a line of sight (`cut_by`): a tree's
    /// trunk doesn't — the tree's tile stops shots, crown and all (`Tile::blocks_shots_at`),
    /// and sight is kept clear past trees so what's behind one shows.
    pub cuts: bool,
}

/// A roof's slope: its ridge runs along x (else along y) at `ridge` across it, and its top falls
/// `slope` meters for every meter out from the ridge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Roof {
    pub along_x: bool,
    pub ridge: f32,
    pub slope: f32,
}

impl Collider {
    /// A plain box, from `lo` to `hi` (each the lesser and greater corner).
    pub(super) fn block(lo: Vec2, hi: Vec2, bottom: f32, top: f32) -> Collider {
        Collider { lo, hi, bottom, top, roof: None, cuts: true }
    }

    /// How high its top is over `p`.
    pub fn top_at(&self, p: Vec2) -> f32 {
        match self.roof {
            None => self.top,
            Some(roof) => self.top - roof.slope * if roof.along_x { (p.y - roof.ridge).abs() } else { (p.x - roof.ridge).abs() },
        }
    }

    /// How far `p` is from it, on the plane (nothing inside it).
    fn reach(&self, p: Vec2) -> f32 {
        p.distance(p.clamp(self.lo, self.hi))
    }

    /// How far `p` is from it along whichever axis it's farther off along: within `NAV_RADIUS`
    /// of it this way is within the box it's grown by a body's reach, square-cornered, as a
    /// move is judged against (`blocks`).
    fn reach_square(&self, p: Vec2) -> f32 {
        (p - p.clamp(self.lo, self.hi)).abs().max_element()
    }

    /// Whether it stands in the way of a body with its feet `feet` high near `p`: it isn't under
    /// the body (its top no more than `STEP_UP` over the feet) nor over its head (its bottom no
    /// lower than `BODY_HEIGHT` over them).
    fn in_the_way(&self, p: Vec2, feet: f32) -> bool {
        self.bottom < feet + BODY_HEIGHT && self.top_at(p.clamp(self.lo, self.hi)) > feet + STEP_UP
    }

    /// Whether it keeps a body with its feet `feet` high from moving straight from `a` to `b`:
    /// it's in the way there (`in_the_way`), the move comes within the body's reach of it, and
    /// the body isn't already reaching into it and getting no closer (it came down beside it:
    /// it may always move off).
    pub(super) fn blocks(&self, a: Vec2, b: Vec2, feet: f32) -> bool {
        let grown = Vec2::splat(NAV_RADIUS);
        if !self.in_the_way(b, feet) {
            return false;
        }
        if !super::segment_hits_box(a, b, self.lo - grown, self.hi + grown) {
            return false;
        }
        // Reaching into it as the grown box is (so a body off a corner of it, in the grown box
        // but more than its reach from the box itself, may move off too), and getting no closer
        // either way it's measured (round a corner, it may come closer along one axis).
        let off = |reach: &dyn Fn(Vec2) -> f32| reach(b) >= reach(a);
        !(self.reach_square(a) < NAV_RADIUS && (off(&|p| self.reach(p)) || off(&|p| self.reach_square(p))))
    }

    /// Whether something going straight from `a`, `from` high, to `b`, `to` high, meets it on
    /// the way: is ever within it (between its bottom and its top, a roof's sloping one) — unless
    /// it cuts nothing that flies (`cuts`).
    fn cut_by(&self, (a, from): (Vec2, f32), (b, to): (Vec2, f32)) -> bool {
        if !self.cuts {
            return false;
        }
        // How much of the way (0 at `a`, 1 at `b`) is within it across the plane and between
        // its bottom and its highest top, each way at once.
        let mut span = (0.0f32, 1.0f32);
        for (start, end, low, high) in [(a.x, b.x, self.lo.x, self.hi.x), (a.y, b.y, self.lo.y, self.hi.y), (from, to, self.bottom, self.top)] {
            let d = end - start;
            if d.abs() < 1e-9 {
                if start < low || start > high {
                    return false;
                }
                continue;
            }
            let (t0, t1) = ((low - start) / d, (high - start) / d);
            span = (span.0.max(t0.min(t1)), span.1.min(t0.max(t1)));
            if span.0 > span.1 {
                return false;
            }
        }
        let Some(roof) = self.roof else { return true };
        // Under a roof's slope somewhere in there: the roof falls away from its ridge either way,
        // so if anywhere, at either end of that stretch or where it crosses the ridge.
        let (across_a, across_b) = if roof.along_x { (a.y, b.y) } else { (a.x, b.x) };
        let ridge = if (across_b - across_a).abs() < 1e-9 { span.0 } else { ((roof.ridge - across_a) / (across_b - across_a)).clamp(span.0, span.1) };
        [span.0, span.1, ridge].into_iter().any(|t| from + (to - from) * t < self.top_at(a.lerp(b, t).clamp(self.lo, self.hi)))
    }
}

/// How far past its edge a box still holds a body up: a body stands on a fence's rail or a
/// parapet's top while its middle is over it or a little beyond.
const SUPPORT: f32 = 0.15;

/// A number in [0, 1) for tile `t`, the same everywhere (client and server, every run): a
/// different one for each `salt`.
fn jitter(t: IVec2, salt: u32) -> f32 {
    let mut x = (t.x as u32).wrapping_mul(0x9E37_79B1) ^ (t.y as u32).wrapping_mul(0x85EB_CA77) ^ salt.wrapping_mul(0xC2B2_AE3D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    x = x.wrapping_mul(0x297A_2D39);
    x ^= x >> 15;
    (x >> 8) as f32 / (1u32 << 24) as f32
}

/// A ruined wall on a tile: how high its blocks stand, and the smaller block on top of some
/// (its size, and how far off the tile's middle).
#[derive(Clone, Copy, Debug)]
pub struct Ruin {
    pub height: f32,
    pub cap: Option<(f32, Vec2)>,
}

impl Ruin {
    /// Its top, the cap's if it has one.
    pub fn top(&self) -> f32 {
        self.height + self.cap.map_or(0.0, |(size, _)| size)
    }
}

/// The ruined wall on tile `t`: head height and over, a ruin you can't see across.
pub fn ruin(t: IVec2) -> Ruin {
    let height = 1.9 + 0.9 * jitter(t, 1);
    let cap = (jitter(t, 2) < 0.45).then(|| (0.5 + 0.3 * jitter(t, 3), Vec2::new(jitter(t, 4) - 0.5, jitter(t, 5) - 0.5) * 0.4));
    Ruin { height, cap }
}

/// How big a boulder's rock is drawn (a scale on the rock mesh, `ROCK_RADIUS`), and which way
/// it's turned (radians about the up axis): taller than a fighter, its bulk going up, not out
/// over the tiles beside it.
pub fn boulder(t: IVec2) -> (Vec3, f32) {
    let size = Vec3::new(1.1 + 0.2 * jitter(t, 6), 1.8 + 0.5 * jitter(t, 7), 1.1 + 0.2 * jitter(t, 8));
    (size, jitter(t, 9) * 3.0)
}

/// The rock mesh's radius (meters, before its scale), and how high its middle is set over the
/// ground for its height (its scale's height).
pub const ROCK_RADIUS: f32 = 0.6;
pub const ROCK_LIFT: f32 = 0.3;

/// The village well's stone ring (its reach from the middle, its height), and its little roof
/// (half its size each way, how high its underside and top are).
pub const WELL_RING: f32 = 0.77;
pub const WELL_HEIGHT: f32 = 0.9;
pub const WELL_ROOF: (Vec2, f32, f32) = (Vec2::new(1.0, 0.75), 2.2, 2.7);

/// The merchant's stall round the counter (`Map::stall`): how far behind the counter's middle
/// its tall back posts stand, how high its awning is at them and at its front edge, and how far
/// in front of the counter's middle that edge reaches.
pub const STALL_BACK: f32 = 1.3;
pub const STALL_ROOF: (f32, f32) = (2.95, 2.25);
pub const STALL_EAVES: f32 = 0.95;

/// Where the merchant's stall stands (`Map::stall`): the middle of its counter, which way its
/// front faces (where the merchant does), the way along the counter, and half its length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stall {
    pub middle: Vec2,
    pub front: Vec2,
    pub side: Vec2,
    pub half: f32,
}

impl Stall {
    /// Where its barrels stand, one at each side, out past the torch at each end of the counter.
    pub fn barrels(&self) -> [Vec2; 2] {
        [(-1.0, 0.1), (1.0, -0.4)].map(|(s, out)| self.middle + self.side * s * (self.half + 1.2) + self.front * out)
    }

    /// Where its stack of crates stands, at one side near the back.
    pub fn crates(&self) -> Vec2 {
        self.middle - self.side * (self.half + 0.6) + self.front * (0.4 - STALL_BACK)
    }
}

/// How deep a stair's tread is (`Map::stairs_up`).
pub const TREAD: f32 = 0.5;

/// How high the merchant's counter's top is.
pub const COUNTER_TOP: f32 = 1.08;

/// Every collider on `map`.
pub(super) fn build(map: &Map) -> Vec<Collider> {
    let mut out = Vec::new();
    let ground = |p: Vec2| map.height_at(p);
    let tile_box = |t: IVec2, bottom: f32, top: f32| {
        let c = Map::center(t);
        Collider::block(c - Vec2::splat(0.5), c + Vec2::splat(0.5), bottom, top)
    };
    for house in &map.houses {
        let g = ground(house.center());
        let (lo, hi) = (house.lo.as_vec2(), house.hi.as_vec2());
        out.push(Collider::block(lo, hi, g, g + house.walls()));
        let reach = if house.long_x() { Vec2::new(House::GABLE_EAVES, House::EAVES) } else { Vec2::new(House::EAVES, House::GABLE_EAVES) };
        let ridge = if house.long_x() { house.center().y } else { house.center().x };
        out.push(Collider {
            roof: Some(Roof { along_x: house.long_x(), ridge, slope: House::SLOPE }),
            ..Collider::block(lo - reach, hi + reach, g + house.walls() - House::EAVES * House::SLOPE - 0.05, g + house.ridge())
        });
        let chimney = house.chimney();
        let half = Vec2::splat(House::CHIMNEY / 2.0);
        out.push(Collider::block(chimney - half, chimney + half, g + house.walls(), g + house.walls() + house.rise() + House::CHIMNEY_TOP));
    }
    for house in map.houses.iter().filter(|house| house.storeys > 1) {
        // Its upper storey jutting out over the gable ends, the joists under it.
        let g = ground(house.center());
        let jut = if house.long_x() { Vec2::X } else { Vec2::Y } * House::JETTY;
        out.push(Collider::block(house.lo.as_vec2() - jut, house.hi.as_vec2() + jut, g + House::WALLS - House::JOISTS, g + house.walls()));
    }
    for house in &map.houses {
        // The hood over its door, leaning out from the wall over anyone's head.
        let (face, d) = (house.door_face(), house.door.as_vec2());
        let (width, out_to, under, top) = House::HOOD;
        let g = ground(face + d * out_to / 2.0);
        let (a, b) = (face + d.perp() * width / 2.0, face + d * out_to - d.perp() * width / 2.0);
        out.push(Collider::block(a.min(b), a.max(b), g + under, g + top));
    }
    for tower in &map.towers {
        let (lo, hi) = (tower.lo.as_vec2(), tower.hi.as_vec2());
        out.push(Collider::block(lo, hi, tower.base, tower.top));
        let ground = map.tower_ground(tower);
        for (out_by, top) in Tower::FOOTING {
            out.push(Collider::block(lo - Vec2::splat(out_by), hi + Vec2::splat(out_by), tower.base, ground + top));
        }
    }
    for &(t, high) in &map.crates {
        let g = ground(Map::center(t));
        out.push(tile_box(t, g, g + CRATE * high as f32));
    }
    for &t in &map.counter {
        let g = ground(Map::center(t));
        out.push(tile_box(t, g, g + COUNTER_TOP));
    }
    if let Some(stall) = map.stall() {
        // The rest of the merchant's stall round the counter, as `Props::stall` draws it: its
        // back wall of shelves between the tall posts, the awning over the counter (low enough
        // at its scalloped front that nobody stands on the counter under it), the barrels and
        // crates at its sides, the sign out on its post.
        let g = ground(stall.middle);
        let span = |across: (f32, f32), from: f32, to: f32| {
            let (a, b) = (stall.middle + stall.side * across.0 + stall.front * from, stall.middle + stall.side * across.1 + stall.front * to);
            (a.min(b), a.max(b))
        };
        let wide = |by: f32| (-stall.half - by, stall.half + by);
        let (lo, hi) = span(wide(0.12), -STALL_BACK - 0.1, -0.5);
        out.push(Collider::block(lo, hi, g, g + STALL_ROOF.0));
        let (lo, hi) = span(wide(0.25), -0.5, STALL_EAVES + 0.05);
        out.push(Collider::block(lo, hi, g + STALL_ROOF.1 - 0.13, g + STALL_ROOF.0));
        for p in stall.barrels() {
            out.push(Collider::block(p - Vec2::splat(0.31), p + Vec2::splat(0.31), ground(p), ground(p) + 0.8));
        }
        let p = stall.crates();
        out.push(Collider::block(p - Vec2::splat(0.25), p + Vec2::splat(0.25), ground(p), ground(p) + 0.8));
        let post = stall.half + 0.05;
        let (lo, hi) = span((post, post + 0.72), 0.45, 0.55);
        out.push(Collider::block(lo, hi, g + 1.65, g + 2.2));
    }
    for (t, tile) in map.tiles() {
        if tile != Tile::Bridge {
            continue;
        }
        // A bridge's sides going down into the water (or a chasm), and a pillar at each end of
        // them, as `Props::bridges` draws them: in the way of anyone wading by under it.
        let c = Map::center(t);
        for d in SIDES.into_iter().filter(|&d| map.scene_tile(t + d).is_gap()) {
            let (out_dir, along) = (d.as_vec2(), d.perp().as_vec2());
            let side = c + out_dir * 0.68;
            let (a, b) = (side - out_dir * 0.18 - along * 0.51, side + out_dir * 0.18 + along * 0.51);
            out.push(Collider::block(a.min(b), a.max(b), ground(side) - 0.1, ground(side) + 0.6));
            for s in [d.perp(), -d.perp()] {
                if map.get(t + s) == Tile::Bridge && map.scene_tile(t + s + d).is_gap() {
                    continue;
                }
                let at = side + s.as_vec2() * 0.5;
                out.push(Collider::block(at - Vec2::splat(0.25), at + Vec2::splat(0.25), ground(at) - 0.1, ground(at) + 1.0));
            }
        }
    }
    if let Some(well) = map.well {
        let g = ground(well);
        out.push(Collider::block(well - Vec2::splat(WELL_RING), well + Vec2::splat(WELL_RING), g, g + WELL_HEIGHT));
        let (half, under, top) = WELL_ROOF;
        out.push(Collider::block(well - half, well + half, g + under, g + top));
    }
    for (t, tile) in map.tiles() {
        let c = Map::center(t);
        let g = ground(c);
        if let Some(ruin) = map.ruin_at(t) {
            out.push(tile_box(t, g, g + ruin.height));
            if let Some((size, off)) = ruin.cap {
                out.push(Collider::block(c + off - Vec2::splat(size / 2.0), c + off + Vec2::splat(size / 2.0), g + ruin.height, g + ruin.height + size));
            }
        }
        match tile {
            // The well's stones are its own.
            Tile::Rock if map.well.is_some_and(|well| Map::tile_of(well) == t) => {}
            Tile::Rock => {
                let (size, _) = boulder(t);
                let half = Vec2::new(size.x, size.z) * ROCK_RADIUS * 0.85;
                out.push(Collider::block(c - half, c + half, g, g + (ROCK_LIFT + ROCK_RADIUS * 0.85) * size.y));
            }
            Tile::Tree => {
                let half = Vec2::splat(TREE_TRUNK_HALF);
                out.push(Collider { cuts: false, ..Collider::block(c - half, c + half, g, g + TREE_TRUNK) });
            }
            _ => {}
        }
    }
    for &(a, b) in &map.fences {
        let top = ground(a).max(ground(b)) + FENCE_TOP;
        let run = b - a;
        // Along x or y, one box; slanting, a box for each short length of it.
        let pieces = if run.x == 0.0 || run.y == 0.0 { 1 } else { (run.length() / 0.4).ceil() as usize };
        for i in 0..pieces {
            let (p, q) = (a + run * (i as f32 / pieces as f32), a + run * ((i + 1) as f32 / pieces as f32));
            out.push(Collider::block(p.min(q) - Vec2::splat(0.08), p.max(q) + Vec2::splat(0.08), ground(p).min(ground(q)), top));
        }
    }
    for (t, _) in map.tiles() {
        out.extend(SIDES.into_iter().filter_map(|d| map.parapet(t, d)));
    }
    for &p in &map.torches {
        let (base, post) = map.torch_post(p);
        let g = ground(p) + base;
        out.push(Collider::block(p - Vec2::splat(0.07), p + Vec2::splat(0.07), g, g + post));
    }
    out
}

impl Map {
    /// The merchant's stall, if there's a counter.
    pub fn stall(&self) -> Option<Stall> {
        if self.counter.is_empty() {
            return None;
        }
        let tiles: Vec<Vec2> = self.counter.iter().map(|t| Map::center(*t)).collect();
        let middle = tiles.iter().sum::<Vec2>() / tiles.len() as f32;
        let front = self.shop_faces.normalize_or(Vec2::NEG_Y);
        let side = front.perp();
        let half = tiles.iter().map(|t| (*t - middle).dot(side).abs()).fold(0.0f32, f32::max) + 0.5;
        Some(Stall { middle, front, side, half })
    }

    /// The ground round `tower`'s foot at its lowest (no lower than the tower's own foot): where
    /// its footing's steps are measured from (`Tower::FOOTING`).
    pub fn tower_ground(&self, tower: &Tower) -> f32 {
        let (c, lo, hi) = (tower.center(), tower.lo.as_vec2(), tower.hi.as_vec2());
        let corners = [lo, Vec2::new(hi.x, lo.y), hi, Vec2::new(lo.x, hi.y)];
        (0..32)
            .map(|k| {
                let u = (k % 8) as f32 / 8.0;
                let edge = corners[k / 8].lerp(corners[(k / 8 + 1) % 4], u);
                self.height_at(edge + (edge - c).normalize_or_zero() * 0.3)
            })
            .fold(f32::INFINITY, f32::min)
            .max(tower.base)
    }

    /// The ruined wall on tile `t`, if there is one (`ruin`): a wall tile that isn't a house's, a
    /// tower's, a stack of crates or the merchant's counter.
    pub fn ruin_at(&self, t: IVec2) -> Option<Ruin> {
        let taken = self.houses.iter().any(|house| house.covers(t))
            || self.towers.iter().any(|tower| tower.covers(t))
            || self.crates.iter().any(|(at, _)| *at == t)
            || self.counter.contains(&t);
        (self.get(t) == Tile::Wall && !taken).then(|| ruin(t))
    }

    /// Which way the stairs on tile `t` go up, if it has any: a paved ramp (a path's or a
    /// bridge's tile, `Map::height_at` sloping across it) going up one way only, not where it
    /// meets level ground or another ramp at its side. The scene lays them in treads `TREAD`
    /// deep, each as high as the slope's top under it (`Map::tread_top`).
    pub fn stairs_up(&self, t: IVec2) -> Option<Vec2> {
        match self.index(t).and_then(|i| self.stairs.get(i)) {
            Some(&up) => up,
            None => self.find_stairs_up(t),
        }
    }

    /// `stairs_up`, worked out from the lie of the land (`finished` keeps it for every tile).
    pub(super) fn find_stairs_up(&self, t: IVec2) -> Option<Vec2> {
        if !matches!(self.get(t), Tile::Path | Tile::Bridge) {
            return None;
        }
        let c = Map::center(t);
        let rise = |d: Vec2| self.height_at(c + d * 0.45) - self.height_at(c - d * 0.45);
        let (x, y) = (rise(Vec2::X), rise(Vec2::Y));
        if x.abs() > 0.1 && y.abs() < 0.02 {
            Some(Vec2::X * x.signum())
        } else if y.abs() > 0.1 && x.abs() < 0.02 {
            Some(Vec2::Y * y.signum())
        } else {
            None
        }
    }

    /// How high the top of the stair tread under `p` is, if it's on stairs (`Map::stairs_up`):
    /// over the slope the sim walks, as the scene draws it, so what lies on the stairs lies on
    /// their treads.
    pub fn tread_top(&self, p: Vec2) -> Option<f32> {
        let t = Map::tile_of(p);
        let up = self.stairs_up(t)?;
        let c = Map::center(t);
        let k = (((p - c).dot(up) + 0.5) / TREAD).floor().clamp(0.0, 1.0 / TREAD - 1.0);
        Some(self.height_at(c + up * (TREAD * (k + 1.0) - 0.5) - up * 0.002))
    }

    /// How high over the ground at `p` a torch there stands its post, and how tall the post is:
    /// a short stake on top of a ruin, a brazier's post taller than anyone on the ground.
    pub fn torch_post(&self, p: Vec2) -> (f32, f32) {
        self.ruin_at(Map::tile_of(p)).map_or((0.0, TORCH_POST), |ruin| (ruin.top(), TORCH_STAKE))
    }

    /// The parapet along side `d` (`SIDES`) of tile `t`, if the ground drops `PARAPET_DROP` or more
    /// past it (but not into the forest), runs level along it and isn't left open to leap from
    /// (`Map::leaps`): the side's length, on the high tile's edge. Not along a ramp's side: its top is level, so it would stand in the way of
    /// the walker coming up the ramp beside it. Nor along a chasm's lip: a chasm is leapt from.
    pub fn parapet(&self, t: IVec2, d: IVec2) -> Option<Collider> {
        let c = Map::center(t);
        let here = self.height_at(c);
        let past = self.scene_tile(t + d);
        if self.get(t) == Tile::Forest || here - self.height_at(Map::center(t + d)) < PARAPET_DROP || matches!(past, Tile::Forest | Tile::Chasm) || !self.level_along(t, d) || self.leap_from(t, d) {
            return None;
        }
        let mid = c + d.as_vec2() * (0.5 - PARAPET_IN);
        let half = d.as_vec2().abs() * (PARAPET_THICK / 2.0) + d.as_vec2().perp().abs() * 0.5;
        Some(Collider::block(mid - half, mid + half, here, here + PARAPET_HEIGHT))
    }

    /// Whether side `d` (`SIDES`) of tile `t` is left open to leap from (`Map::leaps`).
    pub(crate) fn leap_from(&self, t: IVec2, d: IVec2) -> bool {
        let mid = Map::center(t) + d.as_vec2() * 0.5;
        self.leaps.iter().any(|&(lo, hi)| mid.cmpge(lo).all() && mid.cmple(hi).all())
    }

    /// Whether the ground on tile `t` is as high at both ends of its side `d` (`SIDES`) as in its
    /// middle: not sloping along it, up a ramp.
    pub(crate) fn level_along(&self, t: IVec2, d: IVec2) -> bool {
        let c = Map::center(t);
        let here = self.height_at(c);
        let along = d.as_vec2().perp() * 0.45;
        [along, -along].iter().all(|&s| (self.height_at(c + d.as_vec2() * 0.45 + s) - here).abs() < 0.05)
    }

    /// The colliders near tile `t`: those reaching within a body's reach of it (`index_colliders`).
    pub(super) fn colliders_on(&self, t: IVec2) -> impl Iterator<Item = &Collider> + '_ {
        self.index(t).and_then(|i| self.near.get(i)).into_iter().flatten().map(|&i| &self.colliders[i as usize])
    }

    /// Lists each collider on the tiles it reaches onto, grown by a body's reach, and finds where
    /// on each walkable tile a body stands (`stand_on`).
    pub(super) fn index_colliders(&mut self) {
        let mut near = vec![Vec::new(); self.tiles.len()];
        let grown = Vec2::splat(NAV_RADIUS + 0.01);
        for (i, collider) in self.colliders.iter().enumerate() {
            let (a, b) = (Map::tile_of(collider.lo - grown), Map::tile_of(collider.hi + grown));
            for y in a.y..=b.y {
                for x in a.x..=b.x {
                    let Some(k) = self.index(IVec2::new(x, y)) else { continue };
                    near[k].push(i as u16);
                }
            }
        }
        self.near = near;
        self.stands = (0..self.tiles.len()).map(|i| self.stand_on(self.tile_at(i))).collect();
    }

    /// Whether a body on the ground fits at `p` on tile `t`: clear of whatever on the ground
    /// there is in its way, and of the tiles round it that aren't ground like its own (on dry
    /// ground, clear of the water too; in water it wades, of what no route runs over).
    pub(super) fn fits_on(&self, t: IVec2, p: Vec2) -> bool {
        let dry = self.get(t).walkable();
        let open = |n: IVec2| if dry { self.get(n).walkable() } else { self.routes_over(self.get(n)) };
        // Clear of a box as a walk's line is (`line_walkable`): out of it grown square by a
        // body's reach.
        let apart = |p: Vec2, lo: Vec2, hi: Vec2| (p.clamp(lo, hi) - p).abs().max_element() >= NAV_RADIUS;
        self.colliders_on(t).all(|collider| apart(p, collider.lo, collider.hi) || !collider.in_the_way(p, self.height_at(p)))
            && STEPS.iter().map(|&d| t + d).all(|n| open(n) || apart(p, Map::center(n) - Vec2::splat(0.5), Map::center(n) + Vec2::splat(0.5)))
    }

    /// Where on tile `t` a body stands, if anywhere (`Map::stand`): its middle, or if something
    /// on the ground there is in the way (a post, a parapet, a fence's rail) the spot nearest it
    /// that's clear of that, and of the tiles round it no one walks on. None on a tile no route
    /// runs over (`routes_over`), or that has no room left on it.
    fn stand_on(&self, t: IVec2) -> Option<Vec2> {
        if !self.routes_over(self.get(t)) {
            return None;
        }
        let fits = |p: Vec2| self.fits_on(t, p);
        let c = Map::center(t);
        if fits(c) {
            return Some(c);
        }
        // The nearest of a grid over the tile finer than anything that stands in the way.
        let mut spots: Vec<Vec2> = (-9..=9).flat_map(|y| (-9..=9).map(move |x| c + Vec2::new(x as f32, y as f32) * 0.05)).collect();
        spots.sort_by(|a, b| a.distance_squared(c).total_cmp(&b.distance_squared(c)));
        spots.into_iter().find(|&p| fits(p))
    }

    /// Whether a collider keeps a body with its feet `feet` high from moving straight from `a`
    /// to `b` (`Collider::blocks`): any one near a tile along the way.
    pub fn colliders_block(&self, a: Vec2, b: Vec2, feet: f32) -> bool {
        self.line_blocker_by(a, b, |t| self.colliders_on(t).any(|collider| collider.blocks(a, b, feet))).is_some()
    }

    /// What a body with its feet `feet` high stands on at `p`: what's there up to `STEP_UP`
    /// over its feet (`surface_at`).
    pub fn floor_at(&self, p: Vec2, feet: f32) -> f32 {
        self.surface_at(p, feet + STEP_UP)
    }

    /// The highest of what's at `p` no higher than `up_to`: the ground, or the top of a collider
    /// (`p` over it or `SUPPORT` beyond).
    pub fn surface_at(&self, p: Vec2, up_to: f32) -> f32 {
        self.surface_within(p, up_to, SUPPORT)
    }

    /// `surface_at` just under `p`, nothing past the edge of what it's over: where something
    /// drawn on the surfaces lies (a mark, a scuff), so none of it hangs out in the air.
    pub fn surface_under(&self, p: Vec2, up_to: f32) -> f32 {
        self.surface_within(p, up_to, 0.0)
    }

    /// The highest of what's at `p` no higher than `up_to`: the ground, or the top of a collider
    /// `p` is over or within `beyond` of.
    fn surface_within(&self, p: Vec2, up_to: f32, beyond: f32) -> f32 {
        // Every collider within `SUPPORT` of `p` is near its tile: nearer than a body's reach.
        self.colliders_on(Map::tile_of(p))
            .filter(|collider| collider.reach(p) <= beyond)
            .map(|collider| collider.top_at(p.clamp(collider.lo, collider.hi)))
            .filter(|&top| top <= up_to)
            .fold(self.height_at(p), f32::max)
    }

    /// How high a body with its feet `feet` high at `p` may rise before its head meets the
    /// underside of something over it (`f32::INFINITY`: nothing is).
    pub fn ceiling_at(&self, p: Vec2, feet: f32) -> f32 {
        self.colliders_on(Map::tile_of(p))
            .filter(|collider| collider.reach(p) < NAV_RADIUS && collider.bottom >= feet + BODY_HEIGHT - 1e-3)
            .map(|collider| collider.bottom - BODY_HEIGHT)
            .fold(f32::INFINITY, f32::min)
    }

    /// Whether something flying straight from `a`, `from` high, to `b`, `to` high (a shot's
    /// middle, the line it would fly along) meets what stops shots on the way: a collider (a
    /// wall, a roof, a rock, a crate, a fence: `Collider::cut_by`), a tree or the forest (none of
    /// their own: `Tile::blocks_shots_at`, over the ground there), or the ground (a hillside, a
    /// cliff). One over the top of each clears it.
    pub fn shot_meets(&self, a: (Vec2, f32), b: (Vec2, f32)) -> bool {
        self.line_meets(a, b, 0.25, true)
    }

    /// Where a shot flying straight from `a` to `b` (each with how high it is) ends, if it meets
    /// something on the way (`shot_meets`): on top of what it came down on (the ground, a slope,
    /// a roof, a crate, a step), or against the side of what it flew into (a wall, a terrace's
    /// face, a tree), just short of it.
    pub fn shot_end(&self, a: (Vec2, f32), b: (Vec2, f32)) -> Option<ShotEnd> {
        if !self.shot_meets(a, b) {
            return None;
        }
        let along = |k: f32| (a.0.lerp(b.0, k), a.1 + (b.1 - a.1) * k);
        // The first short stretch of the way that meets it, narrowed down to where it does.
        let steps = (a.0.distance(b.0).max((b.1 - a.1).abs()) / SHOT_END_STEP).ceil().max(1.0) as i32;
        let (mut last, mut next) = (a, b);
        for s in 1..=steps {
            next = along(s as f32 / steps as f32);
            if self.shot_meets(last, next) {
                break;
            }
            last = next;
        }
        for _ in 0..SHOT_END_NARROWING {
            let mid = (last.0.lerp(next.0, 0.5), (last.1 + next.1) / 2.0);
            if self.shot_meets(last, mid) { next = mid } else { last = mid }
        }
        // Came down onto it if its top there is between where the shot was and where it is
        // (or as far over that as a slope climbs): else it flew into its side.
        let top = self.surface_under(next.0, last.1 + 1e-3);
        if top >= next.1 - 1e-3 && top <= last.1 + CLIMB * last.0.distance(next.0) + 1e-3 {
            return Some(ShotEnd { at: next.0, height: top, wall: None });
        }
        Some(ShotEnd { at: last.0, height: last.1, wall: Some(self.struck_side(last, next)) })
    }

    /// Which way the side a shot struck flying from `last` into `next` faces (unit, on the
    /// plane): the side of the box it went into, or the face of the ground it went into (a
    /// terrace's, a cliff's); back the way it came from a tree.
    fn struck_side(&self, last: (Vec2, f32), next: (Vec2, f32)) -> Vec2 {
        let back = (last.0 - next.0).normalize_or(Vec2::X);
        let boxed = [last.0, next.0].into_iter().flat_map(|p| self.colliders_on(Map::tile_of(p))).find(|collider| collider.cut_by(last, next));
        if let Some(collider) = boxed {
            let off = last.0 - last.0.clamp(collider.lo, collider.hi);
            return if off.length_squared() < 1e-8 {
                back
            } else if off.x.abs() >= off.y.abs() {
                Vec2::X * off.x.signum()
            } else {
                Vec2::Y * off.y.signum()
            };
        }
        let d = next.0 - last.0;
        if self.height_at(next.0) <= next.1 {
            back
        } else if self.height_at(Vec2::new(next.0.x, last.0.y)) > next.1 {
            Vec2::new(-d.x.signum(), 0.0)
        } else if self.height_at(Vec2::new(last.0.x, next.0.y)) > next.1 {
            Vec2::new(0.0, -d.y.signum())
        } else {
            back
        }
    }

    /// Whether the line from an eye at `a`, `from` high, to `b`, `to` high is hidden by something
    /// solid on the way: a collider (a wall, a roof, a rock: `Collider::cut_by`) or the ground (a
    /// hillside). Not by a tree or the forest, seen between. For what's drawn over the scene, as
    /// a health bar is.
    pub fn sight_meets(&self, a: (Vec2, f32), b: (Vec2, f32)) -> bool {
        self.line_meets(a, b, 1.0, false)
    }

    /// `shot_meets` and `sight_meets`: a collider on the way, or the ground (looked at every
    /// `step` meters), or (`trees`) a tree or the forest there.
    fn line_meets(&self, (a, from): (Vec2, f32), (b, to): (Vec2, f32), step: f32, trees: bool) -> bool {
        if self.line_blocker_by(a, b, |t| self.colliders_on(t).any(|collider| collider.cut_by((a, from), (b, to)))).is_some() {
            return true;
        }
        let steps = (a.distance(b) / step).ceil().max(1.0) as i32;
        (0..=steps).any(|s| {
            let k = s as f32 / steps as f32;
            let (p, height) = (a.lerp(b, k), from + (to - from) * k);
            let tile = self.get(Map::tile_of(p));
            let over = height - self.height_at(p);
            over < 0.0 || (trees && matches!(tile, Tile::Tree | Tile::Forest) && tile.blocks_shots_at(over))
        })
    }

    /// Every collider (for showing them: the "3D hitboxes" switch).
    pub fn colliders(&self) -> &[Collider] {
        &self.colliders
    }
}

/// Where a shot ended (`Map::shot_end`): where on the plane and how high; and against the side of
/// something, which way that side faces (unit, on the plane), `None` on top of something.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShotEnd {
    pub at: Vec2,
    pub height: f32,
    pub wall: Option<Vec2>,
}

/// How long (meters) the stretches are that `Map::shot_end` looks along a shot's way in for the
/// first to meet something, and how many times it halves that one to narrow down where.
const SHOT_END_STEP: f32 = 0.1;
const SHOT_END_NARROWING: usize = 6;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::MapId;

    /// A shot ends on top of what it comes down on (the ground, a crate), and on the side of what
    /// it flies into (a crate's, a terrace's face), facing back out of it.
    #[test]
    fn a_shot_ends_on_what_it_comes_down_on_or_against_what_it_flies_into() {
        let yard = MapId::Yard.map();
        // Down onto level ground.
        let p = Vec2::new(-34.5, -0.5);
        let end = yard.shot_end((p, 1.0), (p + Vec2::X * 0.3, -0.2)).expect("it meets the ground");
        assert!(end.wall.is_none() && end.height.abs() < 1e-3, "{end:?}");
        // Down onto a crate's top, and into its side.
        let (t, _) = *yard.crates.iter().find(|&&(_, high)| high == 1).unwrap();
        let c = Map::center(t);
        let end = yard.shot_end((c, CRATE + 1.0), (c + Vec2::X * 0.1, CRATE - 0.5)).expect("it meets the crate's top");
        assert!(end.wall.is_none() && (end.height - CRATE).abs() < 1e-3, "{end:?}");
        let end = yard.shot_end((c - Vec2::X * 1.5, CRATE / 2.0), (c, CRATE / 2.0)).expect("it meets the crate's side");
        assert_eq!(end.wall, Some(Vec2::NEG_X), "{end:?}");
        assert!(end.at.x < c.x && (end.height - CRATE / 2.0).abs() < 1e-3, "{end:?}");
        // North into the south terrace's face (y = -9), under its parapet.
        let end = yard.shot_end((Vec2::new(2.5, -7.0), 1.0), (Vec2::new(2.5, -10.0), 1.0)).expect("it meets the terrace");
        assert_eq!(end.wall, Some(Vec2::Y), "{end:?}");
        assert!(end.at.y > -9.0 && end.at.y < -8.95, "{end:?}");
        // Over open ground, it meets nothing.
        assert!(yard.shot_end((p, 1.0), (p + Vec2::Y * 0.5, 1.0)).is_none());
    }

    fn maps() -> impl Iterator<Item = &'static Map> {
        MapId::ALL.into_iter().map(MapId::map)
    }

    /// A body that's come down off a corner of a post (in the box grown by its reach, not within
    /// its reach of the post itself) walks off it every way that doesn't take it closer.
    #[test]
    fn a_body_off_a_posts_corner_walks_off_it() {
        let post = Collider::block(Vec2::splat(-0.07), Vec2::splat(0.07), 0.0, 2.5);
        for corner in [Vec2::new(-1.0, -1.0), Vec2::new(1.0, -1.0), Vec2::new(-1.0, 1.0), Vec2::new(1.0, 1.0)] {
            let at = corner * (0.07 + NAV_RADIUS * 0.85);
            for away in [corner, corner.with_y(0.0), corner.with_x(0.0)] {
                assert!(!post.blocks(at, at + away * 0.1, 0.0), "off the corner at {at}, stepping {away}");
            }
            assert!(post.blocks(at, at - corner * 0.05, 0.0), "off the corner at {at}, stepping in");
        }
        // Round the corner: further from it, though closer along one axis.
        let at = Vec2::new(0.07 + 0.1, 0.07 + 0.25);
        assert!(!post.blocks(at, Vec2::new(0.07 + 0.2, 0.07 + 0.2), 0.0), "rounding the corner at {at}");
    }

    /// To a body a tree is its trunk: in the way on the ground, passed over and stood on by one
    /// high enough (leapt from somewhere high). To a shot it's still the whole tree.
    #[test]
    fn a_tree_is_its_trunk_to_a_body_and_a_whole_tree_to_a_shot() {
        let yard = MapId::Yard.map();
        let level_open = |m: &Map, t: IVec2, g: f32| [t - IVec2::X, t + IVec2::X].iter().all(|&n| m.walkable(n) && m.height_at(Map::center(n)) == g);
        let t = yard.tiles().map(|(t, _)| t).find(|&t| yard.get(t) == Tile::Tree && level_open(yard, t, yard.height_at(Map::center(t)))).expect("a tree in the open");
        let (c, g) = (Map::center(t), yard.height_at(Map::center(t)));
        let (a, b) = (Map::center(t - IVec2::X), Map::center(t + IVec2::X));
        assert!(!yard.line_walkable_at(a, b, g), "walked through the tree");
        assert!(yard.line_walkable_at(a, b, g + TREE_TRUNK), "stopped over the trunk");
        assert_eq!(yard.floor_at(c, g + TREE_TRUNK + 0.1), g + TREE_TRUNK, "nothing to stand on atop the trunk");
        assert!(yard.shot_meets((a, g + 1.0), (b, g + 1.0)), "a shot through the trunk");
        assert!(yard.shot_meets((a, g + TREE_TRUNK + 0.5), (b, g + TREE_TRUNK + 0.5)), "a shot through the crown");
        assert!(!yard.shot_meets((a, g + 7.0), (b, g + 7.0)), "a shot over the tree");
    }

    /// Sight (`sight_meets`) is hidden by a house between, and by the ground, but not by a tree
    /// it's seen past, though that stops a shot.
    #[test]
    fn a_house_hides_what_is_behind_it_and_a_tree_does_not() {
        let yard = MapId::Yard.map();
        let at = |p: Vec2, up: f32| (p, yard.height_at(p) + up);
        for house in &yard.houses {
            let (c, across) = (house.center(), (house.hi - house.lo).x as f32 / 2.0 + 1.5);
            let (a, b) = (at(c - Vec2::X * across, 1.5), at(c + Vec2::X * across, 1.5));
            assert!(yard.sight_meets(a, b) && yard.sight_meets(b, a), "seen through the house at {c}");
            // From high over it, looking down past its eaves, what's beside it shows.
            assert!(!yard.sight_meets(at(c, 30.0), b), "the house hides what's beside it from above");
        }
        let lone_tree = yard.tiles().map(|(t, _)| t).find(|&t| yard.get(t) == Tile::Tree && [t - IVec2::X, t + IVec2::X].iter().all(|&n| yard.walkable(n))).expect("a tree in the open");
        let (a, b) = (at(Map::center(lone_tree - IVec2::X), 1.5), at(Map::center(lone_tree + IVec2::X), 1.5));
        assert!(yard.shot_meets(a, b) && !yard.sight_meets(a, b), "a tree hides what's behind it, or doesn't stop a shot");
        let (low, beyond) = (at(Map::center(lone_tree - IVec2::X), -0.5), at(Map::center(lone_tree + IVec2::X), -0.5));
        assert!(yard.sight_meets(low, beyond), "seen through the ground");
    }

    /// The same numbers every run, each in -`range`..`range`.
    fn numbers(seed: u64) -> impl FnMut(f32) -> f32 {
        let mut seed = seed;
        move |range: f32| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 2.0 * range
        }
    }

    #[test]
    fn every_collider_is_a_box_the_right_way_up() {
        for m in maps() {
            for c in m.colliders() {
                assert!(c.lo.x < c.hi.x && c.lo.y < c.hi.y, "{:?}: {c:?} is inside out", m.id);
                assert!(c.bottom < c.top, "{:?}: {c:?} is upside down", m.id);
                // A roof's top stays over its underside out to its eaves.
                for p in [c.lo, c.hi, Vec2::new(c.lo.x, c.hi.y), Vec2::new(c.hi.x, c.lo.y)] {
                    assert!(c.top_at(p) > c.bottom, "{:?}: {c:?} is thinner than nothing at {p}", m.id);
                }
            }
        }
    }

    /// What the tile index finds (`colliders_block`, `surface_at`, `ceiling_at`) is just what looking
    /// through every collider there is finds, for steps a tick long and long lines alike, from
    /// the ground and up in the air.
    #[test]
    fn colliders_found_by_tile_are_all_the_colliders_there_are() {
        for m in maps() {
            let mut rand = numbers(777);
            let extent = m.half_extents() - Vec2::splat(2.0);
            for i in 0..4000 {
                let a = Vec2::new(rand(extent.x), rand(extent.y));
                let reach = if i % 2 == 0 { 0.4 } else { 10.0 };
                let b = a + Vec2::new(rand(reach), rand(reach));
                let feet = m.height_at(a) + rand(2.5).abs() + if i % 3 == 0 { 0.0 } else { rand(0.5) };
                let brute = m.colliders().iter().any(|c| c.blocks(a, b, feet));
                assert_eq!(m.colliders_block(a, b, feet), brute, "{:?}: {a} -> {b}, feet {feet}", m.id);
                let surface = m.colliders().iter().filter(|c| c.reach(a) <= SUPPORT).map(|c| c.top_at(a.clamp(c.lo, c.hi))).filter(|&top| top <= feet).fold(m.height_at(a), f32::max);
                assert_eq!(m.surface_at(a, feet), surface, "{:?}: the surface at {a} up to {feet}", m.id);
                let under = m.colliders().iter().filter(|c| c.reach(a) == 0.0).map(|c| c.top_at(a)).filter(|&top| top <= feet).fold(m.height_at(a), f32::max);
                assert_eq!(m.surface_under(a, feet), under, "{:?}: the surface just under {a} up to {feet}", m.id);
                let ceiling = m.colliders().iter().filter(|c| c.reach(a) < NAV_RADIUS && c.bottom >= feet + BODY_HEIGHT - 1e-3).map(|c| c.bottom - BODY_HEIGHT).fold(f32::INFINITY, f32::min);
                assert_eq!(m.ceiling_at(a, feet), ceiling, "{:?}: the ceiling at {a} over {feet}", m.id);
            }
        }
    }

    /// Where a body stands on a tile (`Map::stand`) is clear of everything that stands in the way
    /// on the ground there and of the tiles no one walks on, worked out from every collider and
    /// tile there is: its middle where that's clear, else no further from it than it has to be;
    /// and a parapet along a terrace's edge, or a post in a tile's middle, leaves open ground
    /// walkable.
    #[test]
    fn a_body_stands_on_a_tile_clear_of_what_stands_there_as_near_its_middle_as_it_can() {
        let apart = |p: Vec2, lo: Vec2, hi: Vec2| (p.clamp(lo, hi) - p).abs().max_element() >= NAV_RADIUS;
        let clear = |m: &Map, p: Vec2| {
            m.colliders().iter().all(|collider| apart(p, collider.lo, collider.hi) || !collider.in_the_way(p, m.height_at(p)))
                && m.tiles().all(|(n, tile)| tile.walkable() || apart(p, Map::center(n) - Vec2::splat(0.5), Map::center(n) + Vec2::splat(0.5)))
        };
        for m in maps() {
            for (t, tile) in m.tiles() {
                if !m.walkable(t) {
                    assert!(!tile.walkable() || !(-9..=9).any(|x| (-9..=9).any(|y| clear(m, Map::center(t) + Vec2::new(x as f32, y as f32) * 0.05))), "{:?}: no stand on {t}, yet room", m.id);
                    continue;
                }
                let (c, stand) = (Map::center(t), m.stand(t));
                assert!(clear(m, stand), "{:?}: the stand on {t} at {stand} is in something", m.id);
                assert!(Map::tile_of(stand) == t && (clear(m, c) == (stand == c)), "{:?}: the stand on {t} is {stand}", m.id);
            }
        }
        // The yard's terraces' edges and torch posts.
        let yard = crate::map::MapId::Yard.map();
        let along_parapets: Vec<IVec2> = yard.tiles().filter(|&(t, tile)| tile.walkable() && SIDES.iter().any(|&d| yard.parapet(t, d).is_some())).map(|(t, _)| t).collect();
        let off: Vec<IVec2> = along_parapets.iter().copied().filter(|&t| !yard.walkable(t)).collect();
        assert!(along_parapets.len() > 20 && off.is_empty(), "of the {} open tiles along parapets these aren't walkable: {off:?}", along_parapets.len());
        for &p in &yard.torches {
            let t = Map::tile_of(p);
            assert!(!yard.get(t).walkable() || (yard.walkable(t) && yard.stand(t) != Map::center(t)), "the torch at {p} leaves its tile {t} unwalkable or is walked into");
        }
    }

    /// The steps worked out once per map (`work_out_steps`) are the ones the ground and what
    /// stands on it allow, worked out afresh.
    #[test]
    fn the_steps_worked_out_once_are_the_ones_there_are() {
        for m in maps() {
            for (t, _) in m.tiles().filter(|&(t, _)| m.routable(t)) {
                let fresh: Vec<_> = crate::map::STEPS
                    .iter()
                    .map(|&d| t + d)
                    .filter(|&next| {
                        let d = next - t;
                        let diagonal = d.x != 0 && d.y != 0;
                        m.routable(next) && (!diagonal || (m.routable(t + IVec2::new(d.x, 0)) && m.routable(t + IVec2::new(0, d.y)))) && m.walks_between(m.stand(t), m.stand(next), 0.1)
                    })
                    .collect();
                let worked_out: Vec<_> = m.steps(t, true).map(|(next, _)| next).collect();
                assert_eq!(worked_out, fresh, "{:?}: the steps from {t}", m.id);
            }
        }
    }

    #[test]
    fn a_house_is_its_walls_under_a_roof_with_a_chimney_on_it() {
        for m in maps() {
            for house in &m.houses {
                let g = m.height_at(house.center());
                let (lo, hi) = (house.lo.as_vec2(), house.hi.as_vec2());
                assert!(m.colliders().iter().any(|c| c.lo == lo && c.hi == hi && c.bottom == g && c.top == g + house.walls() && c.roof.is_none()), "{:?}: no walls for {house:?}", m.id);
                let roof = m.colliders().iter().find(|c| c.roof.is_some() && c.lo.cmple(lo).all() && c.hi.cmpge(hi).all()).expect("a roof");
                let ridge = roof.roof.unwrap();
                // Its ridge down its middle, along its long side, as high as the house says.
                assert_eq!(ridge.along_x, house.long_x());
                assert_eq!(roof.top, g + house.ridge());
                assert_eq!(roof.top_at(house.center()), g + house.ridge());
                // Down at the eaves: as far below the ridge as the slope falls from it.
                let half = house.size().x.min(house.size().y) / 2.0;
                let edge = if house.long_x() { Vec2::new(house.center().x, lo.y - House::EAVES) } else { Vec2::new(lo.x - House::EAVES, house.center().y) };
                assert!((roof.top_at(edge) - (roof.top - House::SLOPE * (half + House::EAVES))).abs() < 1e-4);
                // The eaves' underside is over the walls' tops' edge, under the roof's top there.
                assert!(roof.bottom < g + house.walls() && roof.bottom < roof.top_at(edge));
                let chimney = house.chimney();
                assert!(m.colliders().iter().any(|c| (c.lo + c.hi) / 2.0 == chimney && c.top > roof.top), "{:?}: no chimney over the ridge of {house:?}", m.id);
                // No ruin stands in a house's walls.
                for y in house.lo.y..house.hi.y {
                    for x in house.lo.x..house.hi.x {
                        assert!(m.ruin_at(IVec2::new(x, y)).is_none(), "{:?}: a ruin in {house:?}", m.id);
                    }
                }
            }
        }
    }

    #[test]
    fn ruins_crates_and_torches_stand_as_high_as_they_are_drawn() {
        for m in maps() {
            for (t, tile) in m.tiles() {
                let c = Map::center(t);
                let g = m.height_at(c);
                if let Some(ruin) = m.ruin_at(t) {
                    assert_eq!(tile, Tile::Wall);
                    // Stood on at its top, its cap's if it has one (always over its middle).
                    let top = g + ruin.top();
                    assert!((m.surface_at(c, top + 0.01) - top).abs() < 1e-4, "{:?}: the ruin at {t} is stood on at {}, drawn to {top}", m.id, m.surface_at(c, top + 0.01));
                }
            }
            for &(t, high) in &m.crates {
                let c = Map::center(t);
                let top = m.height_at(c) + CRATE * high as f32;
                assert_eq!(m.surface_at(c, top + 0.01), top, "{:?}: the crates at {t}", m.id);
                assert!(m.ruin_at(t).is_none());
            }
            for &p in &m.torches {
                let (base, post) = m.torch_post(p);
                let top = m.height_at(p) + base + post;
                assert!(m.colliders().iter().any(|c| (c.lo + c.hi) / 2.0 == p && c.top == top), "{:?}: no post for the torch at {p}", m.id);
                assert_eq!(base > 0.0, m.ruin_at(Map::tile_of(p)).is_some(), "{:?}: the torch at {p} stands on a ruin, or doesn't", m.id);
            }
        }
    }

    #[test]
    fn a_parapet_runs_along_every_sheer_drop_off_level_ground_and_nowhere_else() {
        for m in maps() {
            let mut parapets = 0;
            for (t, tile) in m.tiles() {
                for d in SIDES {
                    let drop = m.height_at(Map::center(t)) - m.height_at(Map::center(t + d));
                    let expected = tile != Tile::Forest && drop >= PARAPET_DROP && !matches!(m.scene_tile(t + d), Tile::Forest | Tile::Chasm) && m.level_along(t, d) && !m.leap_from(t, d);
                    let parapet = m.parapet(t, d);
                    assert_eq!(parapet.is_some(), expected, "{:?}: the side {d} of {t}, a drop of {drop}", m.id);
                    if let Some(parapet) = parapet {
                        parapets += 1;
                        assert!(m.colliders().contains(&parapet), "{:?}: the parapet on {t}'s side {d} stops nothing", m.id);
                        // On the high tile, at its edge.
                        assert_eq!(Map::tile_of((parapet.lo + parapet.hi) / 2.0), t);
                        assert_eq!(parapet.top, m.height_at(Map::center(t)) + PARAPET_HEIGHT);
                    }
                }
            }
            if m.id == MapId::Yard {
                assert!(parapets > 0, "the yard's terraces have no parapets");
            }
        }
    }

    /// A ruin on some map with two tiles of open level ground off one of its sides: something
    /// solid to walk at, from that side (the map, the ruin, and the way off it).
    fn a_ruin() -> (&'static Map, IVec2, IVec2) {
        maps()
            .flat_map(|m| m.tiles().flat_map(move |(t, _)| SIDES.map(|d| (m, t, d))))
            .find(|&(m, t, d)| {
                let g = m.height_at(Map::center(t));
                m.ruin_at(t).is_some() && [1, 2].iter().all(|&k| m.walkable(t + d * k) && m.height_at(Map::center(t + d * k)) == g && m.colliders_on(t + d * k).all(|c| c.reach(Map::center(t + d * k)) > 1.0 || c.lo == Map::center(t) - Vec2::splat(0.5)))
            })
            .expect("a ruin with open ground off a side")
    }

    #[test]
    fn a_box_stops_a_body_from_the_side_holds_it_up_from_above_and_lets_it_off() {
        let (m, t, side) = a_ruin();
        let (c, out) = (Map::center(t), side.as_vec2());
        let g = m.height_at(c);
        let top = m.surface_at(c, g + m.ruin_at(t).unwrap().top() + 0.01);
        let off = c + out * 1.5;
        // At it from the side, on the ground: stopped short of it.
        assert!(m.colliders_block(off, c + out * 0.6, g));
        assert!(!m.colliders_block(off, c + out * (0.5 + NAV_RADIUS + 0.05), g));
        // Over it (and the wall it's part of, as high as that stands round it): walked across,
        // and stood on.
        let wall = m.colliders_on(t).map(|c| c.top).fold(top, f32::max);
        assert!(!m.colliders_block(off, c, wall + 0.01));
        assert!((m.floor_at(c, top) - top).abs() < 1e-4);
        // Come down beside it, reaching into it: free to move off, not on in.
        let beside = c + out * (0.5 + NAV_RADIUS - 0.1);
        assert!(!m.colliders_block(beside, beside + out * 0.1, g));
        assert!(m.colliders_block(beside, beside - out * 0.05, g));
    }

    #[test]
    fn under_the_eaves_a_head_meets_the_roof_and_out_in_the_open_nothing() {
        let m = MapId::Yard.map();
        let house = &m.houses[0];
        let roof = m.colliders().iter().find(|c| c.roof.is_some() && c.lo.cmple(house.lo.as_vec2()).all()).unwrap();
        let g = m.height_at(house.center());
        // Under the eaves of the side without the door (whose hood hangs lower).
        let across = if house.long_x() { Vec2::Y } else { Vec2::X };
        let out = if house.door.as_vec2().dot(across) > 0.0 { -across } else { across };
        let eaves = house.center() + out * (house.size().dot(across) / 2.0 + House::EAVES / 2.0);
        assert_eq!(m.ceiling_at(eaves, g), roof.bottom - BODY_HEIGHT);
        let away = eaves + out * 3.0;
        assert_eq!(m.ceiling_at(away, m.height_at(away)), f32::INFINITY);
    }
}
