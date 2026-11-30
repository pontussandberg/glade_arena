//! The arena maps, on a 1 m tile grid, shared by server and client. Each room plays on one
//! (`MapId`), picked by its leader:
//!
//! - `crossing`: a forest clearing split by a river, crossed by a stone bridge and two fords.
//! - `gorge`: highlands split by a chasm that shots fly over and the bold leap, crossed by a stone
//!   arch and two rope bridges, and by waygates that jump a fighter to the far side.
//! - `wilds`: the waves mode's other map, far bigger: a camp in the middle and places to explore
//!   all round it, monsters coming out of lairs out there.
//! - `hold`: the waves' first map, and a PvP one too (`Mode::maps`): a village by a river under a fortress on its crag,
//!   walls and towers to climb, bridges to cross and gaps to leap.
//! - `yard`: practice's: a village in open meadow, on several levels, target dummies standing
//!   about it from the start.
//!
//! Every mirrored layout (`MapId::PVP`) is point-symmetric, (x, y) -> (-x, -y), so both halves are
//! equally good; the maps outside it (the waves', practice's) aren't. Tile
//! `t` covers [t, t + 1) in meters: the grid of a map of `size` tiles runs from `-size / 2` to
//! `size / 2`, centered on (0, 0), and where a point is on it doesn't depend on the map.
//!
//! Everything here must give identical results on every platform (native server, wasm client),
//! so both agree on it (the client predicts its own fighter's walk with the same code, a bot
//! picks the point it walks to, `walk_target`, and shots are drawn by `sim`). So the shapes use only +, -, *, / and sqrt,
//! which IEEE floats compute identically everywhere; no sin/atan2 from the platform's libm.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use bevy::math::{IVec2, Vec2};
use serde::{Deserialize, Serialize};

use crate::protocol::PickupKind;

pub use colliders::{COUNTER_TOP, Collider, ROCK_LIFT, ROCK_RADIUS, Roof, Ruin, STALL_BACK, STALL_EAVES, STALL_ROOF, ShotEnd, Stall, TREAD, WELL_HEIGHT, WELL_RING, WELL_ROOF, boulder, ruin};

mod colliders;
mod crossing;
mod gorge;
mod hold;
mod wilds;
mod yard;

/// Player clearance used when checking straight-line movement against walls. Smaller than the
/// drawn pawn (0.48 m), so a fighter can brush a wall corner slightly; it must stay below 0.5 so
/// that from any tile center the next path step is always in a clear line.
pub(crate) const NAV_RADIUS: f32 = 0.3;

/// How fast a fighter walks through marsh, as a share of its speed.
pub const MARSH_SPEED: f32 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tile {
    Grass,
    /// Dirt road: walkable, visual only.
    Path,
    /// Shallow crossing through water.
    Ford,
    Bridge,
    /// A rope bridge of planks over a chasm.
    Planks,
    /// Boggy ground: walkable, but walking through it is slow (`MARSH_SPEED`).
    Marsh,
    Water,
    /// A drop no one walks, but shots fly over, like water.
    Chasm,
    Wall,
    Rock,
    Tree,
    /// Dense forest outside the clearing.
    Forest,
}

impl Tile {
    /// Water or a chasm: what bridges cross, and banks or cliffs drop into.
    pub fn is_gap(self) -> bool {
        matches!(self, Tile::Water | Tile::Ford | Tile::Chasm)
    }

    pub fn walkable(self) -> bool {
        matches!(self, Tile::Grass | Tile::Path | Tile::Ford | Tile::Bridge | Tile::Planks | Tile::Marsh)
    }

    /// Whether what stands on it blocks bodies as its own collider(s) (`colliders::build`) —
    /// a ruined wall's blocks, a boulder, a tree's trunk — rather than the whole tile at any
    /// height (`Map::line_walkable_at`).
    pub(crate) fn stands_as_colliders(self) -> bool {
        matches!(self, Tile::Wall | Tile::Rock | Tile::Tree)
    }

    /// Projectiles fly over water and chasms but not through walls, rocks or trees (at the
    /// height a shot flies level; a shot high enough clears what it's over: `blocks_shots_at`).
    pub fn blocks_shots(self) -> bool {
        matches!(self, Tile::Wall | Tile::Rock | Tile::Tree | Tile::Forest)
    }

    /// How high (meters) what blocks shots on it reaches: a ruined wall's blocks, a boulder, a
    /// tree's crown; the forest has no top to clear. As the scene draws them, give or take.
    pub fn top(self) -> f32 {
        match self {
            Tile::Wall => 2.8,
            Tile::Rock => 2.2,
            Tile::Tree => 6.0,
            Tile::Forest => f32::INFINITY,
            _ => 0.0,
        }
    }

    /// Whether a shot whose underside is `height` above the ground is stopped on it: by
    /// something that blocks shots, unless the shot is over its top (a lob over a wall).
    pub fn blocks_shots_at(self, height: f32) -> bool {
        self.blocks_shots() && height < self.top()
    }

    /// How fast walking on it is, as a share of a fighter's speed.
    pub fn speed_factor(self) -> f32 {
        if self == Tile::Marsh { MARSH_SPEED } else { 1.0 }
    }
}

/// Which map a room plays on.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum MapId {
    /// The default: a quick-joined fight's map.
    #[default]
    Crossing,
    Gorge,
    /// The waves mode's second map.
    Wilds,
    /// The waves' first map, and a PvP one too: a fortress on its crag over a village, built in levels.
    Hold,
    /// Practice's own: open ground with target dummies on it from the start.
    Yard,
}

impl MapId {
    /// Every pickable map.
    pub const ALL: [MapId; 5] = [MapId::Crossing, MapId::Gorge, MapId::Wilds, MapId::Hold, MapId::Yard];
    /// The mirrored maps for fighting each other, of a size for it (Ravenhold is fought on too:
    /// `Mode::maps`).
    pub const PVP: [MapId; 2] = [MapId::Crossing, MapId::Gorge];

    pub fn map(self) -> &'static Map {
        static CROSSING: LazyLock<Map> = LazyLock::new(|| crossing::build().finished());
        static GORGE: LazyLock<Map> = LazyLock::new(|| gorge::build().finished());
        static WILDS: LazyLock<Map> = LazyLock::new(|| wilds::build().finished());
        static HOLD: LazyLock<Map> = LazyLock::new(|| hold::build().finished());
        static YARD: LazyLock<Map> = LazyLock::new(|| yard::build().finished());
        match self {
            MapId::Crossing => &CROSSING,
            MapId::Gorge => &GORGE,
            MapId::Wilds => &WILDS,
            MapId::Hold => &HOLD,
            MapId::Yard => &YARD,
        }
    }

    /// The one after it in `ALL`, round to the first.
    pub fn next(self) -> MapId {
        let at = MapId::ALL.iter().position(|m| *m == self).expect("every map is in ALL");
        MapId::ALL[(at + 1) % MapId::ALL.len()]
    }

    pub fn label(self) -> &'static str {
        match self {
            MapId::Crossing => "River Crossing",
            MapId::Gorge => "Riven Gorge",
            MapId::Wilds => "Hollow Wilds",
            MapId::Hold => "Ravenhold",
            MapId::Yard => "Practice Yard",
        }
    }

    /// One line on what's special about it.
    pub fn blurb(self) -> &'static str {
        match self {
            MapId::Crossing => "A river, a bridge and two fords",
            MapId::Gorge => "A chasm to shoot across, or leap; waygates",
            MapId::Wilds => "A camp in the wilds; monsters all round",
            MapId::Hold => "A fortress over a village; walls to climb, gaps to leap",
            MapId::Yard => "Open ground; target dummies to hit",
        }
    }
}

pub struct Map {
    pub id: MapId,
    /// Tiles across and down. Even, so the grid is point-symmetric around (0, 0).
    pub size: IVec2,
    tiles: Vec<Tile>,
    /// Where fighters (re)spawn, mirrored.
    pub spawn_points: Vec<Vec2>,
    /// Where the pickups lie (tile centers), mirrored.
    pub pickups: Vec<(Vec2, PickupKind)>,
    /// Waygates: walking onto one end (a tile center) puts a fighter on the other. Each pair is
    /// its own mirror.
    pub gates: Vec<[Vec2; 2]>,
    /// Torch positions, each on a post (`Map::torch_post`).
    pub torches: Vec<Vec2>,
    /// Where monsters come out, in the waves mode (tile centers).
    pub lairs: Vec<Vec2>,
    /// Where chests may turn up during a wave (tile centers).
    pub chests: Vec<Vec2>,
    /// Where target dummies stand from the start, in practice (tile centers).
    pub dummies: Vec<Vec2>,
    /// Where the shopkeeper stands, if the map has a shop.
    pub shop: Option<Vec2>,
    /// Which way the shopkeeper faces: toward whoever comes to trade.
    pub shop_faces: Vec2,
    /// The tiles of the shopkeeper's counter, behind them (walls), drawn as their stall.
    pub counter: Vec<IVec2>,
    /// Houses: wall tiles under each, drawn as a house (`House`).
    pub houses: Vec<House>,
    /// Stone towers: wall tiles under each, standing in the way as high as they stand
    /// (`Tower`).
    pub towers: Vec<Tower>,
    /// Fences (from, to): rails in the way up to their tops (`FENCE_TOP`).
    pub fences: Vec<(Vec2, Vec2)>,
    /// A village well (a rock tile, drawn as the well).
    pub well: Option<Vec2>,
    /// Flower beds (tile centers): decoration.
    pub gardens: Vec<Vec2>,
    /// Where a drop is left open to leap from (boxes, meters): no parapet along a tile's side
    /// whose middle lies in one (`Map::parapet`).
    pub leaps: Vec<(Vec2, Vec2)>,
    /// Loose stones lying about (where, how big across): fallen masonry, decoration only;
    /// nothing stands on them or is stopped by them.
    pub rubble: Vec<(Vec2, f32)>,
    /// Stacks of crates (tile, how many high): wall tiles under each, stood on (`CRATE`).
    pub crates: Vec<(IVec2, u8)>,
    /// A waterfall out in the wilds, scenery (`Falls`).
    pub falls: Option<Falls>,
    /// Its water is shallow: a body walks (or jumps) into it off the bank and wades
    /// (`MARSH_SPEED`) wherever it likes in it and out. Its ground dips under the water (the
    /// map's relief, or its `riverbeds`), so a body in it stands in it.
    pub wades: bool,
    /// The ground under its water dips from its banks (`WADE_DEPTH` down, over `WADE_SHELF`),
    /// from its tiles: for a map whose relief lays no bed of its own (`shallow`). Its fords stay
    /// up at the banks' height, their stepping stones walked across dry.
    pub riverbeds: bool,
    /// Its chasms are deep (`CHASM_DEPTH`): no one walks off into one, but a body in the air goes
    /// out over it, and one that comes down in it falls in (`Map::fell_in`).
    pub deep_chasms: bool,
    /// Everything that stands in the way, as boxes (`colliders`, worked out in `finished`), the
    /// ones near each tile (by tile index), and where on each tile a body stands, if anywhere
    /// (`stand`).
    colliders: Vec<Collider>,
    near: Vec<Vec<u16>>,
    stands: Vec<Option<Vec2>>,
    /// Which way the stairs on each tile go up, if it has any (by tile index; `stairs_up`).
    stairs: Vec<Option<Vec2>>,
    /// Which steps a walker can take from each tile (by tile index; `work_out_steps`).
    open_steps: Vec<u8>,
    /// Meters inside the playable area's edge (negative outside). Continuous, for terrain and
    /// decoration.
    edge: fn(Vec2) -> f32,
    /// How high the ground is (meters) at a gameplay position: the lie of the land, hills and
    /// ledges, continuous (`height_at`). Flat (0) on most maps. A rise steeper than `CLIMB` is a
    /// cliff: not walked up, only down off.
    relief: fn(Vec2) -> f32,
    /// What the land is beyond the playable area, for the scene: forest, unless water or a chasm
    /// runs on out there.
    beyond: fn(Vec2) -> Tile,
}

/// Flat ground: most maps' `relief`.
pub fn flat(_: Vec2) -> f32 {
    0.0
}

/// A waterfall out in the wilds past the playable area's edge, scenery: the river comes over a
/// cliff whose edge runs north and south at `lip` (x), the land west of it high (the map's relief
/// raises it), and falls east into the river below between the rows `river` (y). `lookout` is a
/// bare spot on the cliff top by the falls, with the whole map below it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Falls {
    pub lip: f32,
    pub river: (f32, f32),
    pub lookout: Vec2,
}

/// A house: its footprint of tiles (`lo` inclusive to `hi` exclusive), walls to the sim, which
/// way its door faces (a unit direction on the grid), and how many storeys it stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct House {
    pub lo: IVec2,
    pub hi: IVec2,
    pub door: IVec2,
    pub storeys: u8,
}

impl House {
    pub fn covers(&self, t: IVec2) -> bool {
        t.x >= self.lo.x && t.y >= self.lo.y && t.x < self.hi.x && t.y < self.hi.y
    }

    /// Its middle, and its size (meters), on the gameplay plane.
    pub fn center(&self) -> Vec2 {
        (self.lo + self.hi).as_vec2() / 2.0
    }

    pub fn size(&self) -> Vec2 {
        (self.hi - self.lo).as_vec2()
    }

    /// How high a house of one storey's walls stand, to the eaves (meters over its ground), and
    /// how much higher each storey over that one takes them.
    pub const WALLS: f32 = 2.7;
    pub const STOREY: f32 = 2.3;
    /// How steeply its roof rises from the eaves to the ridge (meters up for each meter in).
    pub const SLOPE: f32 = 0.716;
    /// How thick the roof lies over its slope.
    pub const ROOF_THICK: f32 = 0.12;
    /// How wide its chimney is, and how far its top stands over the ridge (meters).
    pub const CHIMNEY: f32 = 0.55;
    pub const CHIMNEY_TOP: f32 = 0.45;
    /// How far the roof reaches out past its walls: down its sloping sides, and past its
    /// gable ends.
    pub const EAVES: f32 = 0.5;
    pub const GABLE_EAVES: f32 = 0.4;
    /// How far its upper storeys jut out over its gable ends, and how far under their floor
    /// the joists holding them hang.
    pub const JETTY: f32 = 0.3;
    pub const JOISTS: f32 = 0.15;
    /// The hood of tiles over its door: how wide, how far out from the wall, and how high its
    /// underside (at its outer edge, leaning out and down) and its top are over the ground.
    pub const HOOD: (f32, f32, f32, f32) = (1.6, 0.76, 2.19, 2.55);

    /// The middle of the side its door is in, at the foot of the wall.
    pub fn door_face(&self) -> Vec2 {
        let door = self.door.as_vec2();
        self.center() + door * self.size().dot(door.abs()) / 2.0
    }

    /// Where its chimney stands, on the roof near one gable end.
    pub fn chimney(&self) -> Vec2 {
        let (size, c) = (self.size(), self.center());
        let (along, across, length) = if self.long_x() { (Vec2::X, Vec2::Y, size.x) } else { (Vec2::Y, Vec2::X, size.y) };
        c + along * (length / 2.0 - 0.7) + across * 0.3
    }

    /// How high its ridge is over the walls.
    pub fn rise(&self) -> f32 {
        let size = self.size();
        size.x.min(size.y) / 2.0 * Self::SLOPE
    }

    /// How high the top of its roof's ridge is (meters over the house's ground).
    pub fn ridge(&self) -> f32 {
        self.walls() + Self::ROOF_THICK + self.rise()
    }

    /// How high its walls stand, to the eaves (meters over its ground).
    pub fn walls(&self) -> f32 {
        Self::WALLS + Self::STOREY * (self.storeys.max(1) - 1) as f32
    }

    /// Whether its ridge runs along x: along its long side.
    pub fn long_x(&self) -> bool {
        let size = self.size();
        size.x >= size.y
    }

}

/// A stone tower: its footprint of tiles (`lo` inclusive to `hi` exclusive), walls to the sim
/// all the way up from its foot (`base`, meters: as low as the ground round it goes, or lower,
/// down a chasm) to its top (`top`), and whether a pointed roof stands on it (else a battlement
/// round its top). Never stood on: its top is out of anyone's reach.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tower {
    pub lo: IVec2,
    pub hi: IVec2,
    pub base: f32,
    pub top: f32,
    pub roof: bool,
}

impl Tower {
    pub fn covers(&self, t: IVec2) -> bool {
        t.x >= self.lo.x && t.y >= self.lo.y && t.x < self.hi.x && t.y < self.hi.y
    }

    /// Its middle, and its size (meters), on the gameplay plane.
    pub fn center(&self) -> Vec2 {
        (self.lo + self.hi).as_vec2() / 2.0
    }

    pub fn size(&self) -> Vec2 {
        (self.hi - self.lo).as_vec2()
    }

    /// Its footing's steps, battered out round its foot, the lower first: how far each juts out
    /// past its walls, and how high its top is over the lowest ground round it
    /// (`Map::tower_ground`).
    pub const FOOTING: [(f32, f32); 2] = [(0.2, 0.65), (0.1, 1.1)];
}

/// How high a fence's top rail is, a parapet over the drop it runs along, and a standing
/// torch's post (meters); how thick a parapet is, how far in from a tile's edge its middle,
/// and the least drop that has one.
pub const FENCE_TOP: f32 = 0.92;
pub const PARAPET_HEIGHT: f32 = 0.5;
pub const PARAPET_THICK: f32 = 0.36;
pub const PARAPET_IN: f32 = 0.15;
pub const PARAPET_DROP: f32 = 0.9;
pub const TORCH_POST: f32 = 2.2;
/// How tall a torch's stake is on top of a ruin (`Map::torch_post`).
pub const TORCH_STAKE: f32 = 0.6;

/// How high a tree stands in a body's way, and how far that reaches from its tile's middle: the
/// trunk, up to where the boughs take over. A body higher than that (leapt from somewhere high)
/// goes through the canopy, or lands on the trunk's top; shots are stopped by the whole tree
/// (`Tile::top`).
pub const TREE_TRUNK: f32 = 2.4;
pub const TREE_TRUNK_HALF: f32 = 0.35;

/// The four sides of a tile, as the steps to the tiles past them.
pub const SIDES: [IVec2; 4] = [IVec2::X, IVec2::NEG_X, IVec2::Y, IVec2::NEG_Y];

/// The eight steps a walker can take from a tile to the next (`Map::steps`): straight, then
/// diagonal.
const STEPS: [IVec2; 8] = [IVec2::X, IVec2::NEG_X, IVec2::Y, IVec2::NEG_Y, IVec2::new(1, 1), IVec2::new(1, -1), IVec2::new(-1, 1), IVec2::new(-1, -1)];

/// How tall one crate is (meters): a stack of them (`Map::crates`) is a step up to a roof.
pub const CRATE: f32 = 0.9;

/// How far above a body's feet the top of something solid may be for it to count as under the
/// body, not in its way (`Map::line_walkable_at`): enough for a body's edge reaching onto a
/// roof's rising slope, short of a crate.
pub const STEP_UP: f32 = 0.45;

/// How much the ground may rise per meter walked (a tangent): steeper is a cliff, walked down
/// off but not up (`Map::line_walkable`, `Map::steps`).
pub const CLIMB: f32 = 1.0;

/// How deep a waded river's bed lies under its banks (`Map::riverbeds`): a body's feet on the
/// bed, the water about its shins; and how far in from the bank it slopes down to that.
pub const WADE_DEPTH: f32 = 0.6;
pub const WADE_SHELF: f32 = 1.0;

/// How deep a deep chasm goes (`Map::deep_chasms`) under the ground it splits, sheer.
pub const CHASM_DEPTH: f32 = 6.0;

/// How far over a deep chasm's lip a body's feet must be to go out over it: off the ground, so
/// no one walks off into it.
const CHASM_LIP: f32 = 0.05;

/// A rounded square's "radius" through `p`: the same along its sides, smaller across its corners.
fn squircle(p: Vec2) -> f32 {
    let (x2, y2) = (p.x * p.x, p.y * p.y);
    (x2 * x2 + y2 * y2).sqrt().sqrt()
}

/// Smooth periodic wave in [-1, 1] with period 4 (a sine look-alike from a cubic), using only
/// basic arithmetic so it is bit-identical on every platform.
fn wave(t: f32) -> f32 {
    let u = t - 4.0 * (t * 0.25).floor(); // [0, 4)
    let (sign, v) = if u < 2.0 { (1.0, u) } else { (-1.0, u - 2.0) }; // half period in [0, 2)
    let s = v - 1.0; // [-1, 1)
    sign * (1.0 - s * s) * (1.0 + 0.5 * (1.0 - s * s)) / 1.5
}

impl Map {
    // Building a layout: it lists one half, and each thing in it is mirrored onto the other.

    /// A map of `size` tiles: grass inside the edge, forest outside.
    fn blank(id: MapId, size: IVec2, edge: fn(Vec2) -> f32, beyond: fn(Vec2) -> Tile) -> Map {
        let mut map = Map {
            id,
            size,
            tiles: Vec::with_capacity((size.x * size.y) as usize),
            spawn_points: Vec::new(),
            pickups: Vec::new(),
            gates: Vec::new(),
            torches: Vec::new(),
            lairs: Vec::new(),
            chests: Vec::new(),
            dummies: Vec::new(),
            shop: None,
            shop_faces: Vec2::NEG_Y,
            counter: Vec::new(),
            houses: Vec::new(),
            towers: Vec::new(),
            fences: Vec::new(),
            well: None,
            gardens: Vec::new(),
            leaps: Vec::new(),
            rubble: Vec::new(),
            falls: None,
            crates: Vec::new(),
            wades: false,
            riverbeds: false,
            deep_chasms: false,
            colliders: Vec::new(),
            near: Vec::new(),
            stands: Vec::new(),
            stairs: Vec::new(),
            open_steps: Vec::new(),
            edge,
            relief: flat,
            beyond,
        };
        for i in 0..(size.x * size.y) as usize {
            let c = Map::center(map.tile_at(i));
            map.tiles.push(if edge(c) < 0.0 { Tile::Forest } else { Tile::Grass });
        }
        map
    }

    /// Repaints every tile inside the edge: `f` gets its center and what it is now.
    fn paint(&mut self, f: impl Fn(Vec2, Tile) -> Tile) {
        for i in 0..self.tiles.len() {
            let c = Map::center(self.tile_at(i));
            if (self.edge)(c) >= 0.0 {
                self.tiles[i] = f(c, self.tiles[i]);
            }
        }
    }

    /// Sets the tile `p` is on and its mirror. (`p`'s tile center is what's mirrored: a point on
    /// a tile's edge, mirrored as it is, could land on the wrong one.)
    fn set_mirrored(&mut self, p: Vec2, tile: Tile) {
        let p = Map::center(Map::tile_of(p));
        debug_assert!((self.edge)(p) >= 0.0, "{:?}: {p} is out in the forest", self.id);
        for q in [p, -p] {
            if let Some(i) = self.index(Map::tile_of(q)) {
                self.tiles[i] = tile;
            }
        }
    }

    /// Sets the tile `p` is on (no mirror: for layouts that aren't mirrored).
    fn set(&mut self, p: Vec2, tile: Tile) {
        if let Some(i) = self.index(Map::tile_of(p)) {
            self.tiles[i] = tile;
        }
    }

    /// A house with its lower-left tile at `lo`, `size` tiles, its door facing `door`, `storeys`
    /// high: walls under it (no mirror).
    fn house(&mut self, lo: IVec2, size: IVec2, door: IVec2, storeys: u8) {
        let house = House { lo, hi: lo + size, door, storeys };
        for y in lo.y..house.hi.y {
            for x in lo.x..house.hi.x {
                if let Some(i) = self.index(IVec2::new(x, y)) {
                    self.tiles[i] = Tile::Wall;
                }
            }
        }
        self.houses.push(house);
    }

    /// A tower with its lower-left tile at `lo`, `size` tiles, from `base` up to `top` (meters):
    /// walls under it (no mirror).
    fn tower(&mut self, lo: IVec2, size: IVec2, base: f32, top: f32, roof: bool) {
        let tower = Tower { lo, hi: lo + size, base, top, roof };
        for y in lo.y..tower.hi.y {
            for x in lo.x..tower.hi.x {
                if let Some(i) = self.index(IVec2::new(x, y)) {
                    self.tiles[i] = Tile::Wall;
                }
            }
        }
        self.towers.push(tower);
    }

    /// The map with its colliders worked out from what's on it (`colliders::build`): its walls,
    /// rocks, houses and roofs, towers, crates, fences, a parapet along every drop of
    /// `PARAPET_DROP` or more, torch posts and chimneys.
    fn finished(mut self) -> Map {
        self.colliders = colliders::build(&self);
        self.index_colliders();
        self.stairs = (0..self.tiles.len()).map(|i| self.find_stairs_up(self.tile_at(i))).collect();
        self.work_out_steps();
        self
    }

    /// A stack of `high` crates on tile `t`: a wall tile, stood on (its collider).
    fn crates(&mut self, t: IVec2, high: u8) {
        if let Some(i) = self.index(t) {
            self.tiles[i] = Tile::Wall;
        }
        self.crates.push((t, high));
    }

    /// Every tile in the rectangle from `lo` to `hi` (tile centers, both inclusive), no mirror.
    fn fill(&mut self, lo: Vec2, hi: Vec2, tile: Tile) {
        let (a, b) = (Map::tile_of(lo), Map::tile_of(hi));
        for y in a.y.min(b.y)..=a.y.max(b.y) {
            for x in a.x.min(b.x)..=a.x.max(b.x) {
                if let Some(i) = self.index(IVec2::new(x, y)) {
                    self.tiles[i] = tile;
                }
            }
        }
    }

    /// Every tile from `a` to `b` (tile centers, in a straight or diagonal line), no mirror.
    fn line(&mut self, a: Vec2, b: Vec2, tile: Tile) {
        for p in line_points(a, b) {
            self.set(p, tile);
        }
    }

    /// Every tile from `a` to `b` (tile centers, in a straight or diagonal line), mirrored.
    fn line_mirrored(&mut self, a: Vec2, b: Vec2, tile: Tile) {
        for p in line_points(a, b) {
            self.set_mirrored(p, tile);
        }
    }

    /// Where a walker on tile `here` can step next, and what the step costs (10 straight, 14
    /// diagonal, more into water it wades, by how much that slows it): the eight tiles round it
    /// a route runs over, never cutting a blocked corner. `wading`, through water where it's
    /// waded too (`routable`: a monster's route); else over dry ground only (`walkable`: where
    /// a click sends a walker).
    fn steps(&self, here: IVec2, wading: bool) -> impl Iterator<Item = (IVec2, u32)> + '_ {
        let open = self.index(here).and_then(|i| self.open_steps.get(i)).copied().unwrap_or(0);
        let over = move |t: IVec2| self.passable(t, wading);
        STEPS.into_iter().enumerate().filter_map(move |(k, d)| {
            let next = here + d;
            let diagonal = d.x != 0 && d.y != 0;
            let clear = open & (1 << k) != 0 && over(next) && (!diagonal || (over(here + IVec2::new(d.x, 0)) && over(here + IVec2::new(0, d.y))));
            let cost = if diagonal { 14 } else { 10 };
            // Only routable where it's waded, which is that much slower.
            clear.then_some((next, if self.get(next) == Tile::Water { (cost as f32 / MARSH_SPEED) as u32 } else { cost }))
        })
    }

    /// Which of the steps from each tile (`STEPS`) the ground and what stands on it let a walker
    /// take, from where it stands on the one to where it stands on the next (`stand`,
    /// `line_walkable`), a bit each: the same every time, so worked out once (`finished`).
    /// Whether a walker can go from `a` to `b` the way the sim walks it: a step at a time, each
    /// checked as `line_walkable_at`, so a steep rise between two level stands counts (the
    /// endpoints alone don't show it).
    fn walks_between(&self, a: Vec2, b: Vec2, step: f32) -> bool {
        let n = ((b - a).length() / step).ceil().max(1.0) as i32;
        let mut prev = a;
        (1..=n).all(|k| {
            let next = a.lerp(b, k as f32 / n as f32);
            let ok = self.line_walkable_at(prev, next, self.height_at(prev));
            prev = next;
            ok
        })
    }

    fn work_out_steps(&mut self) {
        self.open_steps = (0..self.tiles.len())
            .map(|i| {
                let t = self.tile_at(i);
                let here = self.stand(t);
                // As the sim walks a step (`line_walkable_at`, its edge too: a body's corners off a
                // rise), so the route never leads over an edge the walker can't take.
                STEPS.iter().enumerate().filter(|(_, d)| self.walks_between(here, self.stand(t + **d), 0.1)).fold(0, |open, (k, _)| open | 1 << k)
            })
            .collect();
    }

    /// Walls (from, to, a torch on the `from` end), rocks and trees on one half, mirrored. Returns
    /// the torches (one half's).
    fn place_half(&mut self, walls: &[(Vec2, Vec2, bool)], rocks: &[Vec2], trees: &[Vec2]) -> Vec<Vec2> {
        for &(a, b, _) in walls {
            self.line_mirrored(a, b, Tile::Wall);
        }
        for &p in rocks {
            self.set_mirrored(p, Tile::Rock);
        }
        for &p in trees {
            self.set_mirrored(p, Tile::Tree);
        }
        walls.iter().filter(|(.., torch)| *torch).map(|(a, ..)| *a).collect()
    }

    /// Spawn points, pickups and torches listed for one half, with their mirrors.
    fn mirror_spots(&mut self, spawns: &[Vec2], pickups: &[(Vec2, PickupKind)], torches: &[Vec2]) {
        self.spawn_points.extend(spawns.iter().copied().chain(spawns.iter().map(|p| -*p)));
        self.pickups.extend(pickups.iter().copied().chain(pickups.iter().map(|(p, k)| (-*p, *k))));
        self.torches.extend(torches.iter().copied().chain(torches.iter().map(|p| -*p)));
    }

    pub fn half_extents(&self) -> Vec2 {
        self.size.as_vec2() / 2.0
    }

    fn index(&self, t: IVec2) -> Option<usize> {
        // Saturating: a tile as far off as a number goes (`tile_of` a huge point) is off the grid, not an overflow.
        let u = t.saturating_add(self.size / 2);
        (u.x >= 0 && u.y >= 0 && u.x < self.size.x && u.y < self.size.y).then(|| (u.y * self.size.x + u.x) as usize)
    }

    /// Inverse of `index`.
    fn tile_at(&self, i: usize) -> IVec2 {
        IVec2::new(i as i32 % self.size.x, i as i32 / self.size.x) - self.size / 2
    }

    /// The tile containing a gameplay position.
    pub fn tile_of(p: Vec2) -> IVec2 {
        p.floor().as_ivec2()
    }

    pub fn center(t: IVec2) -> Vec2 {
        t.as_vec2() + Vec2::splat(0.5)
    }

    /// Outside the grid counts as forest.
    pub fn get(&self, t: IVec2) -> Tile {
        self.index(t).map_or(Tile::Forest, |i| self.tiles[i])
    }

    /// Whether a walker can stand on tile `t`: open ground, with room for a body somewhere on it
    /// beside whatever stands there (a post, a parapet, a fence's rail: `stand`).
    pub fn walkable(&self, t: IVec2) -> bool {
        self.routable(t) && self.get(t).walkable()
    }

    /// Whether a route on foot can run over ground of this kind: open ground, and water where
    /// it's waded (`wades`). No one is put down in water, or sent to it, so it isn't `walkable`.
    fn routes_over(&self, tile: Tile) -> bool {
        tile.walkable() || (self.wades && tile == Tile::Water)
    }

    /// Whether a route on foot can run over tile `t` (`routes_over`), with room for a body
    /// somewhere on it (`stand`): what the routes are searched over (`steps`).
    pub fn routable(&self, t: IVec2) -> bool {
        self.index(t).is_some_and(|i| self.routes_over(self.tiles[i]) && self.stands.get(i).is_none_or(Option::is_some))
    }

    /// `wading`, whether a monster's route runs over tile `t` (`routable`); else whether a click
    /// can send a walker there (`walkable`).
    fn passable(&self, t: IVec2, wading: bool) -> bool {
        if wading { self.routable(t) } else { self.walkable(t) }
    }

    /// Where on tile `t` a walker stands: its middle, or the spot nearest it that's clear of
    /// what stands there (`index_colliders`). Paths go from one tile's to the next's.
    pub fn stand(&self, t: IVec2) -> Vec2 {
        self.index(t).and_then(|i| self.stands.get(i).copied().flatten()).unwrap_or_else(|| Map::center(t))
    }

    pub fn walkable_at(&self, p: Vec2) -> bool {
        self.walkable(Map::tile_of(p))
    }

    /// How fast walking at `p` is, as a share of a fighter's speed: wading too (`wades`).
    pub fn speed_factor_at(&self, p: Vec2) -> f32 {
        match self.get(Map::tile_of(p)) {
            Tile::Water if self.wades => MARSH_SPEED,
            tile => tile.speed_factor(),
        }
    }

    /// Every tile on the grid, row by row from the bottom.
    pub fn tiles(&self) -> impl Iterator<Item = (IVec2, Tile)> + '_ {
        (0..self.tiles.len()).map(move |i| (self.tile_at(i), self.tiles[i]))
    }

    /// Meters inside the playable area's edge (negative outside), for the scene.
    pub fn edge_margin(&self, p: Vec2) -> f32 {
        (self.edge)(p)
    }

    /// How high the ground is at `p` (meters): where whatever stands there stands. The map's
    /// relief, down under its water (`riverbeds`) and down its chasms (`deep_chasms`).
    pub fn height_at(&self, p: Vec2) -> f32 {
        (self.relief)(p) + self.dip(p)
    }

    /// How far the ground at `p` dips under the map's relief: a riverbed sloping down from the
    /// nearest bank, a deep chasm's floor.
    fn dip(&self, p: Vec2) -> f32 {
        if !(self.riverbeds || self.deep_chasms) {
            return 0.0;
        }
        let t = Map::tile_of(p);
        match self.get(t) {
            Tile::Chasm if self.deep_chasms => -CHASM_DEPTH,
            Tile::Water if self.riverbeds => {
                // The nearest bank (or ford) is on a tile round this one (the shelf is no wider
                // than one).
                let bank = (-1..=1)
                    .flat_map(|dy| (-1..=1).map(move |dx| t + IVec2::new(dx, dy)))
                    .filter(|&n| self.get(n) != Tile::Water)
                    .map(|n| ((p - Map::center(n)).abs() - Vec2::splat(0.5)).max(Vec2::ZERO).length())
                    .fold(WADE_SHELF, f32::min);
                -WADE_DEPTH * bank / WADE_SHELF
            }
            _ => 0.0,
        }
    }

    /// Whether a body at `p` with its feet `feet` high has fallen into a deep chasm
    /// (`deep_chasms`): down it, more than a body's height under its lip, past climbing out.
    pub fn fell_in(&self, p: Vec2, feet: f32) -> bool {
        self.deep_chasms && self.get(Map::tile_of(p)) == Tile::Chasm && feet < (self.relief)(p) - crate::config::BODY_HEIGHT
    }

    /// Its water waded (`wades`), its bed sloping down under it from the banks (`riverbeds`).
    pub(super) fn shallow(&mut self) {
        self.wades = true;
        self.riverbeds = true;
    }

    /// The lie of the land itself (`height_at`), for the scene to stand its props on.
    pub fn relief(&self) -> fn(Vec2) -> f32 {
        self.relief
    }

    /// Whether a walker on the ground can go from `a` to `b` as far as the lie of the land and
    /// what stands on it go: up a slope no steeper than `CLIMB` (or down anything), and nothing
    /// in its way (`colliders_block`).
    fn climbable(&self, a: Vec2, b: Vec2) -> bool {
        self.height_at(b) - self.height_at(a) <= CLIMB * (b - a).length() + 1e-4 && !self.colliders_block(a, b, self.height_at(a))
    }

    /// What the land at tile `t` looks like, on the grid or off it: the tile itself in the
    /// playable area, and out in the forest whatever runs on there (water, a chasm) or forest.
    pub fn scene_tile(&self, t: IVec2) -> Tile {
        match self.get(t) {
            // Water and chasms run on out of the clearing; anything else is forest out there.
            Tile::Forest => match (self.beyond)(Map::center(t)) {
                land @ (Tile::Water | Tile::Chasm) => land,
                _ => Tile::Forest,
            },
            tile => tile,
        }
    }

    /// Whether tile `t` is ground nothing stands on at any height: neither open ground, nor
    /// something stood on as its own colliders (a wall, a boulder, a tree), nor water that's
    /// waded (`wades`). Water, a chasm, the forest.
    pub fn unstandable(&self, t: IVec2) -> bool {
        let tile = self.get(t);
        !tile.walkable() && !tile.stands_as_colliders() && !(self.wades && tile == Tile::Water)
    }

    /// Whether a body going straight from `a` to `b`, however high its feet, comes over ground
    /// nothing stands on (`unstandable`): a climb that way could come down in it.
    pub fn crosses_unstandable(&self, a: Vec2, b: Vec2) -> bool {
        let half = Vec2::splat(0.5 + NAV_RADIUS);
        self.line_blocker_by(a, b, |t| self.unstandable(t) && segment_hits_box(a, b, Map::center(t) - half, Map::center(t) + half)).is_some()
    }

    /// `line_walkable` for a body with its feet `feet` high, on the ground or up in the air:
    /// water (unless the map's is waded, `wades`), chasms (but a deep one only a body on the
    /// ground, `deep_chasms`) and the forest block it at any height; anything else is a
    /// collider (a tree its trunk),
    /// in its way only below its top (`colliders_block`), and stood on over it. Where it ends up
    /// may be no higher over its feet than `CLIMB` lets it step, and the edge of its square
    /// comes over no ground rising more steeply than that either: come at a terrace's face
    /// straight, at a slant or round its corner, the body stops at it, not in it. A body already
    /// reaching into a blocked tile may move out of it, never further in.
    pub fn line_walkable_at(&self, a: Vec2, b: Vec2, feet: f32) -> bool {
        let blocks = |t: IVec2| {
            let tile = self.get(t);
            // Shallow water is walked into and waded: only what stands in it is in the way.
            if self.wades && tile == Tile::Water {
                return self.colliders_on(t).any(|collider| collider.blocks(a, b, feet));
            }
            // What blocks at any height: its tile as a box as tall as there is. A deep chasm only
            // a body on the ground: one in the air goes out over it.
            let void = self.unstandable(t) && {
                let c = Map::center(t);
                let top = if self.deep_chasms && tile == Tile::Chasm { (self.relief)(c) + CHASM_LIP + STEP_UP } else { f32::INFINITY };
                Collider::block(c - Vec2::splat(0.5), c + Vec2::splat(0.5), f32::NEG_INFINITY, top).blocks(a, b, feet)
            };
            void || self.colliders_on(t).any(|collider| collider.blocks(a, b, feet))
        };
        let length = (b - a).length();
        // Whether the point `o` off the body's middle at `p`, `length` along, is over ground too
        // steep to have climbed to: checked round the edge of its square, its corners and the
        // middles of its sides, for any newly there.
        let sheer = |p: Vec2, o: Vec2, length: f32| self.height_at(p + o) - feet > CLIMB * (length + o.length()) + 1e-4;
        self.line_blocker_by(a, b, blocks).is_none()
            && self.floor_at(b, feet) - feet <= CLIMB * length + 1e-4
            && !STEPS.iter().map(|d| d.as_vec2() * NAV_RADIUS).any(|o| sheer(b, o, length) && !sheer(a, o, 0.0))
    }

    /// `line_walkable_at` for a body moved by something other than its own walking (a shove, a
    /// pull, a nudge apart): never onto ground nothing stands on (`unstandable`), which one up on
    /// something, climbing or in the air would otherwise be moved out over, to come down in.
    pub fn shove_walkable_at(&self, a: Vec2, b: Vec2, feet: f32) -> bool {
        !self.unstandable(Map::tile_of(b)) && self.line_walkable_at(a, b, feet)
    }

    /// True if a body of radius `NAV_RADIUS` can move in a straight line from `a` to `b`: nothing
    /// blocked in the way, and the ground not rising too steeply (`climbable`).
    ///
    /// Exact (segment against blocked tiles grown by the radius), not sampled, so every piece
    /// of a walkable line is walkable too: following a line never turns it unwalkable halfway.
    pub fn line_walkable(&self, a: Vec2, b: Vec2) -> bool {
        self.line_blocker(a, b).is_none() && self.climbable(a, b)
    }

    /// A blocked tile that keeps a body from moving straight from `a` to `b` (`None`: nothing
    /// does). Looks from `a`'s end, so it finds an obstacle near `a` first: where a walker is,
    /// and usually what hides the rest of its path too.
    fn line_blocker(&self, a: Vec2, b: Vec2) -> Option<IVec2> {
        self.line_blocker_by(a, b, |t| self.blocks_line(t, a, b))
    }

    /// `line_blocker`, with what keeps a tile in the way: `blocks`.
    fn line_blocker_by(&self, a: Vec2, b: Vec2, blocks: impl Fn(IVec2) -> bool) -> Option<IVec2> {
        let half = Vec2::splat(0.5 + NAV_RADIUS);
        // Only visit tiles the grown segment can reach: per row, the x-span of the part of the
        // segment inside that row's band (padded a hair so rounding never skips a real hit).
        let band = half.y + 0.01;
        let d = b - a;
        let rows = Map::tile_of(a.min(b) - half).y..=Map::tile_of(a.max(b) + half).y;
        let (mut up, mut down) = (rows.clone(), rows.rev());
        let rows: &mut dyn Iterator<Item = i32> = if d.y >= 0.0 { &mut up } else { &mut down };
        for j in rows {
            let row_y = Map::center(IVec2::new(0, j)).y;
            let (t0, t1) = if d.y == 0.0 {
                if (a.y - row_y).abs() > band {
                    continue;
                }
                (0.0, 1.0)
            } else {
                let (u0, u1) = ((row_y - band - a.y) / d.y, (row_y + band - a.y) / d.y);
                (u0.min(u1).max(0.0), u0.max(u1).min(1.0))
            };
            if t0 > t1 {
                continue;
            }
            let (x0, x1) = (a.x + d.x * t0, a.x + d.x * t1);
            let first = Map::tile_of(Vec2::new(x0.min(x1) - band, 0.0)).x;
            let last = Map::tile_of(Vec2::new(x0.max(x1) + band, 0.0)).x;
            let (mut right, mut left) = ((first..=last), (first..=last).rev());
            let columns: &mut dyn Iterator<Item = i32> = if d.x >= 0.0 { &mut right } else { &mut left };
            for i in columns {
                if blocks(IVec2::new(i, j)) {
                    return Some(IVec2::new(i, j));
                }
            }
        }
        None
    }

    /// Does tile `t`, if it's blocked, keep a body from moving straight from `a` to `b`?
    fn blocks_line(&self, t: IVec2, a: Vec2, b: Vec2) -> bool {
        let half = Vec2::splat(0.5 + NAV_RADIUS);
        !self.walkable(t) && segment_hits_box(a, b, Map::center(t) - half, Map::center(t) + half)
    }

    /// Whether a shot could fly straight from a body at `a` to one at `b`, each with how high
    /// its feet are, at the height shots fly over them (`SHOT_HEIGHT`): nothing that stops shots
    /// lies between (`shot_meets`: a wall, a roof, a rock, a tree, a hillside; not a crate or a
    /// fence it flies over; water and chasms don't). For melee hits and novas on the server, and
    /// the bot's and monsters' eyes.
    pub fn shot_clear(&self, (a, from): (Vec2, f32), (b, to): (Vec2, f32)) -> bool {
        !self.shot_meets((a, from + crate::config::SHOT_HEIGHT), (b, to + crate::config::SHOT_HEIGHT))
    }

    /// The walkable tile closest to `t` (searching outward up to `max_radius` tiles).
    pub fn nearest_walkable(&self, t: IVec2, max_radius: i32) -> Option<IVec2> {
        (0..=max_radius).find_map(|r| {
            let mut best: Option<(i32, IVec2)> = None;
            for dy in -r..=r {
                for dx in -r..=r {
                    if dx.abs().max(dy.abs()) != r {
                        continue;
                    }
                    // Saturating, as `index` is: round a tile as far off as a number goes there's still no overflow.
                    let c = t.saturating_add(IVec2::new(dx, dy));
                    let d = dx * dx + dy * dy;
                    if self.walkable(c) && best.is_none_or(|(bd, _)| d < bd) {
                        best = Some((d, c));
                    }
                }
            }
            best.map(|(_, c)| c)
        })
    }

    /// A* over tiles, 8 directions, no cutting corners past blocked tiles, over dry ground.
    /// Includes both ends.
    pub fn find_path(&self, from: IVec2, to: IVec2) -> Option<Vec<IVec2>> {
        self.find_route(from, to, false)
    }

    /// `find_path`; `wading`, through water where it's waded too (`steps`).
    fn find_route(&self, from: IVec2, to: IVec2, wading: bool) -> Option<Vec<IVec2>> {
        let (start, goal) = (self.index(from)?, self.index(to)?);
        if !self.passable(from, wading) || !self.passable(to, wading) {
            return None;
        }
        let n = self.tiles.len();
        let mut cost = vec![u32::MAX; n];
        let mut came_from = vec![usize::MAX; n];
        let mut open = BinaryHeap::new();
        let heuristic = |t: IVec2| {
            let d = (t - to).abs();
            10 * d.max_element() as u32 + 4 * d.min_element() as u32
        };
        cost[start] = 0;
        open.push(Reverse((heuristic(from), start)));
        while let Some(Reverse((_, i))) = open.pop() {
            if i == goal {
                let mut path = vec![to];
                let mut at = goal;
                while at != start {
                    at = came_from[at];
                    path.push(self.tile_at(at));
                }
                path.reverse();
                return Some(path);
            }
            let here = self.tile_at(i);
            for (next, step) in self.steps(here, wading) {
                let j = self.index(next).unwrap();
                let c = cost[i] + step;
                if c < cost[j] {
                    cost[j] = c;
                    came_from[j] = i;
                    open.push(Reverse((c + heuristic(next), j)));
                }
            }
        }
        None
    }

    /// Where an order to walk to `p` (a bot's) sends a walker: `p` itself if a body fits there; pulled toward where
    /// a body stands on its tile (`stand`) if it's too close to something blocked to stand on;
    /// or, if `p` isn't on walkable ground, where one stands on the nearest walkable tile (up to
    /// `max_radius` tiles out). `next_waypoint` reaches whatever this returns.
    pub fn walk_target(&self, p: Vec2, max_radius: i32) -> Option<Vec2> {
        if !p.is_finite() {
            return None;
        }
        let tile = self.nearest_walkable(Map::tile_of(p), max_radius)?;
        Some(if tile == Map::tile_of(p) { self.standing_point(p) } else { self.stand(tile) })
    }

    /// `p` (on a walkable tile) if a body fits there, else the farthest point toward it from
    /// where one stands on its tile (`stand`) that one does. From there it's always in a straight
    /// line.
    pub(crate) fn standing_point(&self, p: Vec2) -> Vec2 {
        let stand = self.stand(Map::tile_of(p));
        if self.line_walkable(stand, p) {
            return p;
        }
        let (mut reachable, mut blocked) = (0.0, 1.0);
        for _ in 0..12 {
            let mid = (reachable + blocked) / 2.0;
            if self.line_walkable(stand, stand.lerp(p, mid)) {
                reachable = mid;
            } else {
                blocked = mid;
            }
        }
        stand.lerp(p, reachable)
    }

    /// Where to head next on the way from `pos` to `target`: the farthest point on the A* path
    /// reachable in a straight line, so movement looks direct (LoL-style) instead of zig-zagging
    /// along tiles. A target too close to a wall to stand on is pulled in first, the same way
    /// `walk_target` does, so whatever sends the target, the walk ends exactly on a point
    /// `sim::arrived` recognizes. `None` if the target can't be reached.
    pub fn next_waypoint(&self, pos: Vec2, target: Vec2) -> Option<Vec2> {
        let target_tile = Map::tile_of(target);
        if !target.is_finite() || !self.walkable(target_tile) {
            return None;
        }
        let goal = self.standing_point(target);
        if self.line_walkable(pos, goal) {
            return Some(goal);
        }
        let mut blocker = self.line_blocker(pos, goal);
        let start = Map::tile_of(pos);
        let path = self.cached_path(start, target_tile, false)?;
        // The goal is out of sight (or up too steep a rise): find the farthest tile on the path
        // whose stand isn't, the target tile's first. Tiles next to each other on the path are
        // mostly hidden by the same obstacle, so the one that hid the last tile is tried first.
        // Exactly what checking every line in full would find, only cheaper.
        let farthest_visible = path.get(1..).unwrap_or_default().iter().rev().map(|t| self.stand(*t)).find(|&p| {
            if blocker.is_some_and(|blocker| self.blocks_line(blocker, pos, p)) {
                return false;
            }
            match self.line_blocker(pos, p) {
                Some(t) => {
                    blocker = Some(t);
                    false
                }
                None => self.climbable(pos, p),
            }
        });
        // Nothing visible (we're hugging a wall, e.g. after a server teleport): go to where one
        // stands on our own tile first. That stays inside one walkable tile, and from any tile's
        // stand the next path step is always visible.
        Some(farthest_visible.unwrap_or(self.stand(start)))
    }
}

/// The tile centers from `a` to `b` (tile centers, in a straight or diagonal line).
fn line_points(a: Vec2, b: Vec2) -> impl Iterator<Item = Vec2> {
    let steps = (b - a).abs().max_element() as i32;
    (0..=steps).map(move |s| a + (b - a) * if steps == 0 { 0.0 } else { s as f32 / steps as f32 })
}

/// A remembered path (`None`: there's no way).
type Path = Option<Rc<[IVec2]>>;

impl Map {
    /// `find_route`, remembered. Movement asks for the same (tile, target) pair every tick until
    /// the player changes tile; the answer only depends on the map and
    /// those two tiles, so a cache returns exactly what a fresh search would.
    fn cached_path(&self, from: IVec2, to: IVec2, wading: bool) -> Path {
        thread_local! {
            static PATHS: RefCell<HashMap<(MapId, IVec2, IVec2, bool), Path>> = RefCell::default();
        }
        PATHS.with_borrow_mut(|paths| {
            if paths.len() > 512 {
                paths.clear();
            }
            paths.entry((self.id, from, to, wading)).or_insert_with(|| self.find_route(from, to, wading).map(Rc::from)).clone()
        })
    }
}

/// How far every tile a route runs over is from the nearest of some sources, walking (what each
/// step costs: `Map::steps`): for many walkers all headed for the nearest of a few points, one
/// search instead of one each (`downhill`). Only the server uses it, for monsters.
pub struct FlowField {
    dist: Vec<u32>,
}

impl Map {
    /// The field toward `sources` (points on the map; ones no route runs to are skipped).
    pub fn flow_field(&self, sources: impl IntoIterator<Item = Vec2>) -> FlowField {
        let mut dist = vec![u32::MAX; self.tiles.len()];
        let mut open = BinaryHeap::new();
        for p in sources {
            let t = Map::tile_of(p);
            if let Some(i) = self.index(t).filter(|_| self.routable(t)) {
                dist[i] = 0;
                open.push(Reverse((0, i)));
            }
        }
        while let Some(Reverse((d, i))) = open.pop() {
            if d > dist[i] {
                continue;
            }
            // Walkers step *toward* the sources, so the search goes backwards along each step:
            // a tile's distance is its best step onward, which a one-way step (up a slope that's
            // too steep to climb back down, say) doesn't give the tile it's taken from.
            let here = self.tile_at(i);
            for step in STEPS {
                let prev = here - step;
                let Some(j) = self.index(prev).filter(|_| self.routable(prev)) else { continue };
                let Some((_, cost)) = self.steps(prev, true).find(|(next, _)| *next == here) else { continue };
                let nd = d + cost;
                if nd < dist[j] {
                    dist[j] = nd;
                    open.push(Reverse((nd, j)));
                }
            }
        }
        FlowField { dist }
    }

    /// How far `p` is from the field's nearest source, walking (`None`: it can't get there).
    #[cfg(test)]
    pub fn flow_distance(&self, field: &FlowField, p: Vec2) -> Option<u32> {
        self.index(Map::tile_of(p)).map(|i| field.dist[i]).filter(|d| *d != u32::MAX)
    }

    /// Whether a walker at `pos` has a route on foot to the field's sources (no jumping).
    pub fn routed(&self, field: &FlowField, pos: Vec2) -> bool {
        // Its tile or one beside it: a body pushed a little into a wall's tile (out of the field) still has one.
        let here = Map::tile_of(pos);
        (-1..=1).any(|dy| (-1..=1).any(|dx| self.index(here + IVec2::new(dx, dy)).is_some_and(|i| field.dist[i] != u32::MAX)))
    }

    /// Whether nothing blocks a straight line from `a` to `b` on the tiles, however steep the ground
    /// rises (a climb's steps: `line_walkable` is for walking, which won't go up a steep rise).
    pub fn line_open(&self, a: Vec2, b: Vec2) -> bool {
        self.line_blocker(a, b).is_none()
    }

    /// Pure pursuit along the route: the walk's direction toward a point `PURSUIT_LOOKAHEAD` meters
    /// ahead of where the walker is on the A* path to `goal` (its tiles' stands; a monster's
    /// path, through water where it's waded). The point moves
    /// smoothly with the walker, so the direction never flips between two targets. `None` if there's
    /// no path.
    pub fn pursue_dir(&self, pos: Vec2, goal: Vec2, hint: &mut (IVec2, usize)) -> Option<Vec2> {
        let start = self.walk_start(pos)?;
        let path = self.cached_path(start, Map::tile_of(goal), true)?;
        let pts: Vec<Vec2> = path.iter().map(|t| self.stand(*t)).collect();
        if pts.len() < 2 {
            return Some((goal - pos).normalize_or_zero());
        }
        // The closest point on the path, and how far along it that is. Near the segment it was on
        // last time first: where two segments meet at a corner, both can be about as close, and
        // taking whichever is nearer each tick would flip the aim between them.
        let closest = |range: std::ops::Range<usize>| {
            range.fold((f32::MAX, 0usize, 0.0f32), |best, i| {
                let (a, b) = (pts[i], pts[i + 1]);
                let ab = b - a;
                let t = ((pos - a).dot(ab) / ab.length_squared().max(1e-9)).clamp(0.0, 1.0);
                let d = (a + ab * t).distance_squared(pos);
                if d < best.0 { (d, i, t) } else { best }
            })
        };
        if hint.0 != start {
            *hint = (start, 0);
        }
        let near = (hint.1.saturating_sub(2))..(hint.1 + 4).min(pts.len() - 1);
        let nearest = closest(near);
        let (_, best_seg, best_t) = if nearest.0 > PURSUIT_LOST * PURSUIT_LOST { closest(0..pts.len() - 1) } else { nearest };
        hint.1 = best_seg;
        // The point `left` meters on along the path from the closest point.
        let ahead = |left: f32| {
            let (mut left, mut seg, mut t) = (left, best_seg, best_t);
            while seg < pts.len() - 1 {
                let (a, b) = (pts[seg], pts[seg + 1]);
                let start = a.lerp(b, t);
                let remaining = start.distance(b);
                if left <= remaining {
                    return start.lerp(b, left / remaining.max(1e-6));
                }
                left -= remaining;
                seg += 1;
                t = 0.0;
            }
            *pts.last().unwrap_or(&pos)
        };
        // As far ahead as the straight line there is clear (a corner shortens the aim, never walks
        // the walker into it), else toward the next stand.
        for left in [PURSUIT_LOOKAHEAD, PURSUIT_LOOKAHEAD / 2.0, PURSUIT_LOOKAHEAD / 4.0] {
            let target = ahead(left);
            let dir = (target - pos).normalize_or_zero();
            if self.walks_between(pos, target, 0.05) && self.step_taken(pos, dir, PURSUIT_STEP) >= 0.25 * PURSUIT_STEP {
                return Some(dir);
            }
        }
        // Blocked that way (against a wall, a corner): the nearest way round it that's clear.
        let base = (pts.get(best_seg + 1).copied().unwrap_or(goal) - pos).normalize_or_zero();
        // The one of those that gets furthest (a sliver along a wall gets a body nowhere).
        let furthest = (0..8)
            .flat_map(|k| [k, -k])
            .map(|k| Vec2::from_angle(k as f32 * std::f32::consts::FRAC_PI_8).rotate(base))
            .map(|d| (self.step_taken(pos, d, PURSUIT_STEP), d))
            .filter(|(progress, _)| *progress > 1e-9)
            .max_by(|a, b| a.0.total_cmp(&b.0));
        Some(furthest.map_or(base, |(_, d)| d))
    }

    /// Whether a walker at `pos` moving along `dir` for `step` meters gets anywhere: straight, or
    /// sliding along one axis (`sim::walk_step`, as the sim takes it).
    pub fn step_clear(&self, pos: Vec2, dir: Vec2, step: f32) -> bool {
        self.step_taken(pos, dir, step) > 1e-9
    }

    /// How far a walker moving along `dir` for `step` gets: the first of the straight step and its
    /// axis slides that's clear, as `sim::walk_step` takes it (0 if none is).
    pub fn step_taken(&self, pos: Vec2, dir: Vec2, step: f32) -> f32 {
        let walk = dir * step;
        let feet = self.height_at(pos);
        [walk, walk.with_y(0.0), walk.with_x(0.0)].into_iter().find(|s| s.length_squared() > 1e-9 && self.line_walkable_at(pos, pos + *s, feet)).map_or(0.0, |s| s.length())
    }

    /// The tile a walker at `pos` walks from: its own, or the nearest one beside it a route runs
    /// over when it's pushed into a tile it can't stand on (a wall's corner it slid into), or is
    /// up on something (a roof it climbed) a few tiles across.
    fn walk_start(&self, pos: Vec2) -> Option<IVec2> {
        let here = Map::tile_of(pos);
        if self.routable(here) {
            return Some(here);
        }
        (1..=8)
            .flat_map(|r| (-r..=r).flat_map(move |dy| (-r..=r).map(move |dx| here + IVec2::new(dx, dy))))
            .filter(|t| self.routable(*t))
            .min_by(|a, b| Map::center(*a).distance_squared(pos).total_cmp(&Map::center(*b).distance_squared(pos)))
    }

    /// The walkable spot nearest `prey` that a walker at `from` can get to on foot: where it walks to
    /// when there's no route to the prey itself (a roof, a walled-off yard), and climbs from. One
    /// with nothing over it, if there's any: under the roof its prey stands on there's no way up,
    /// and the wall outside is climbed. Of those, one whose straight line to the prey, the way
    /// the climb goes, comes over no ground nothing stands on (`crosses_unstandable`: a chasm,
    /// deep water, the forest), if there's any, though another be nearer: it walks round to
    /// climb from there. `None` if it can't get anywhere.
    pub fn closest_on_foot(&self, from: Vec2, prey: Vec2) -> Option<Vec2> {
        let start = self.walk_start(from)?;
        let start_i = self.index(start)?;
        let mut seen = vec![false; self.tiles.len()];
        seen[start_i] = true;
        let mut queue = std::collections::VecDeque::from([start]);
        // Everywhere it can get to, in the order it's reached, and how far each is from the prey.
        let mut reached = Vec::new();
        while let Some(at) = queue.pop_front() {
            reached.push((Map::center(at).distance_squared(prey), at));
            for (next, _) in self.steps(at, true) {
                if let Some(j) = self.index(next).filter(|&j| !seen[j]) {
                    seen[j] = true;
                    queue.push_back(next);
                }
            }
        }
        // Nearest first; of those as near, the one reached first (a stable sort).
        reached.sort_by(|(a, _), (b, _)| a.total_cmp(b));
        let open_above = |t: IVec2| self.on_foot(self.stand(t), self.surface_at(self.stand(t), f32::INFINITY));
        // A prey over such ground itself has no spot whose line keeps off it.
        let clear_any = !self.unstandable(Map::tile_of(prey));
        let mut best_open = None;
        for &(_, at) in &reached {
            if !open_above(at) {
                continue;
            }
            best_open.get_or_insert(at);
            if !clear_any || !self.crosses_unstandable(self.stand(at), prey) {
                // The nearest open spot with a clear line; or, with none to be had, the nearest open one.
                return Some(self.stand(at));
            }
        }
        best_open.or(reached.first().map(|&(_, t)| t)).map(|t| self.stand(t))
    }

    /// How a walker steers toward `goal` on its way (a monster's `brain::steer`): straight at it on a
    /// clear line (`move_to`), else one route step at a time down `field` (the walk's direction:
    /// `walk`), or to the next route tile itself (`move_to`) where a step toward it would be
    /// blocked on both axes.
    pub fn steer(&self, field: Option<&FlowField>, pos: Vec2, goal: Vec2) -> (Option<Vec2>, Vec2) {
        // Straight at it when the whole way is walkable (checked as the sim walks it). Walking is the
        // only way a monster moves, so the route and the walk never disagree about where it is.
        if self.walks_between(pos, goal, 0.5) {
            return (None, (goal - pos).normalize_or_zero());
        }
        if let Some(dir) = self.pursue_dir(pos, goal, &mut (IVec2::ZERO, 0)) {
            return (None, dir);
        }
        let Some(field) = field else { return (None, Vec2::ZERO) };
        let here_tile = Map::tile_of(pos);
        let Some(here_dist) = self.index(here_tile).map(|i| field.dist[i]).filter(|d| *d != u32::MAX) else {
            // Off the route (pushed into a tile the field doesn't cover): back onto the nearest tile that has one.
            let back = STEPS
                .iter()
                .filter_map(|d| self.index(here_tile + *d).map(|i| (field.dist[i], here_tile + *d)))
                .filter(|(nd, _)| *nd != u32::MAX)
                .min_by_key(|(nd, _)| *nd);
            return match back {
                Some((_, t)) => (None, (self.stand(t) - pos).normalize_or_zero()),
                None => (None, Vec2::ZERO),
            };
        };
        // Down the route, always: the neighbouring tile nearest the prey that it can walk to from
        // here. Each step is to a strictly nearer tile, so it can't walk back and forth between two.
        // The route from this tile (the field's steps, nothing of where in it the walker is), a few
        // tiles on: the farthest of its stands the walker can walk straight to is the target. The
        // route is the same from each tile whatever the walker's spot, so it can't flip back and forth.
        let next = STEPS
            .iter()
            .filter_map(|d| {
                let t = here_tile + *d;
                let nd = self.index(t).map(|i| field.dist[i])?;
                let p = self.stand(t);
                (nd < here_dist && self.walks_between(pos, p, 0.1)).then_some(((nd, pos.distance_squared(p).to_bits()), p))
            })
            .min_by_key(|(key, _)| *key)
            .map(|(_, p)| p);
        // Nothing nearer it can walk to yet (off the centre of its tile, a wall just beside): to the
        // centre of its own tile first.
        let target = next.unwrap_or_else(|| self.stand(here_tile));
        let dir = (target - pos).normalize_or_zero();
        // A slide along one axis only counts if it actually moves (a zero step is always "clear").
        // Walked as the sim walks it (`sim::move_player`: `line_walkable_at` with the feet's height), so
        // a body already inside something's nav radius can still step out of it.
        let probe = dir * 0.1;
        let feet = self.height_at(pos);
        if next.is_some() || [probe, probe.with_y(0.0), probe.with_x(0.0)].into_iter().any(|s| s.length_squared() > 1e-6 && self.line_walkable_at(pos, pos + s, feet)) {
            return (None, dir);
        }
        // Wedged (inside something's nav radius, every way toward the route shut): a way out, the
        // clear step (of 16 directions) that ends nearest the route, walked in that direction.
        let escape = (0..16)
            .map(|k| Vec2::from_angle(std::f32::consts::TAU * k as f32 / 16.0))
            .filter(|d| self.line_walkable_at(pos, pos + *d * 0.1, feet))
            .min_by(|a, b| (pos + *a * 0.1).distance_squared(target).total_cmp(&(pos + *b * 0.1).distance_squared(target)));
        match escape {
            Some(d) => (None, d),
            None => (None, Vec2::ZERO),
        }
    }

    /// The stand of the next tile down the field from `pos`: the one step a walker takes next on
    /// its route, however the walls bend round it. `None` if there's no way.
    pub fn next_step(&self, field: &FlowField, pos: Vec2) -> Option<Vec2> {
        let at = Map::tile_of(pos);
        let here = self.index(at).map(|i| field.dist[i])?;
        if here == u32::MAX {
            return None;
        }
        if here == 0 {
            return Some(self.stand(at));
        }
        self.steps(at, true)
            .filter_map(|(t, _)| self.index(t).map(|i| (field.dist[i], t)))
            .min_by_key(|(d, _)| *d)
            .filter(|(d, _)| *d < here)
            .map(|(_, t)| self.stand(t))
    }

    /// Where a walker at `pos` heads to get nearer the field's sources: the farthest tile's stand
    /// it can see in a straight line, of the next few tiles downhill. `None` if there's no way.
    pub fn downhill(&self, field: &FlowField, pos: Vec2) -> Option<Vec2> {
        let mut at = Map::tile_of(pos);
        let mut best = None;
        for _ in 0..8 {
            let here = self.index(at).map(|i| field.dist[i])?;
            if here == 0 || here == u32::MAX {
                break;
            }
            let next = self.steps(at, true).filter_map(|(t, _)| self.index(t).map(|i| (field.dist[i], t))).min_by_key(|(d, _)| *d)?;
            if next.0 >= here {
                break;
            }
            at = next.1;
            if self.walks_between(pos, self.stand(at), 0.1) {
                best = Some(self.stand(at));
            } else if best.is_some() {
                break;
            }
        }
        best.or_else(|| Some(self.stand(Map::tile_of(pos))))
    }
}

/// How long a monster climbing can keep at it, how fast it climbs (meters a second), and how close
/// it must come to the prey to stop.
pub const CLIMB_GIVE_UP_TICKS: u32 = 10 * crate::config::TICK_HZ as u32;
pub const CLIMB_SPEED: f32 = 2.2;
const PURSUIT_REACH: f32 = 1.0;
/// How far ahead on its route a walker aims (meters).
const PURSUIT_LOOKAHEAD: f32 = 0.8;
/// A walker's step (`SPEED * TICK_DT` for a monster): what its aim must be able to take.
const PURSUIT_STEP: f32 = 0.1;
/// How far (meters) off the route a walker can be and still be on it (`pursue`).
const PURSUIT_LOST: f32 = 1.0;
/// How near the spot it climbs from a monster starts its climb.
const APPROACH_REACH: f32 = 0.6;

/// What a monster does this tick to get at a prey it may not be able to walk to (see `Pursuit::act`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    /// Walk this way (a unit direction).
    Walk(Vec2),
    /// A step of a climb: to this point, its feet this high (up the side of something, over
    /// it, down it).
    Climb(Vec2, f32),
    Idle,
}

/// Where the monsters with no route on foot to a prey walk to, to climb from there: the spot
/// nearest the prey they can walk to (`Map::closest_on_foot`), and the field toward it.
pub struct Approach {
    spot: Vec2,
    field: FlowField,
}

impl Map {
    /// The approach to `prey` for a walker at `from`. One worked out already for the prey's
    /// tile, if the tile `from` walks from has a route to its spot (as everything on the same
    /// ground has; not merely one beside it, which may be across a fence): a pack after the
    /// same prey shares it. Walkers on ground with no route between keep one each, so they
    /// don't work out each other's again in turn.
    fn approach(&self, from: Vec2, prey: Vec2) -> Option<Arc<Approach>> {
        thread_local! {
            static APPROACHES: RefCell<HashMap<(MapId, IVec2), Vec<Arc<Approach>>>> = RefCell::default();
        }
        let key = (self.id, Map::tile_of(prey));
        let start = self.walk_start(from).and_then(|t| self.index(t))?;
        APPROACHES.with_borrow_mut(|approaches| {
            if let Some(shared) = approaches.get(&key).and_then(|all| all.iter().find(|approach| approach.field.dist[start] != u32::MAX)) {
                return Some(shared.clone());
            }
            if approaches.len() > 64 {
                approaches.clear();
            }
            let spot = self.closest_on_foot(from, prey)?;
            // The prey's tiles next to each other mostly have the same spot: its field is that one's.
            let same = approaches.iter().filter(|((map, _), _)| *map == self.id).flat_map(|(_, all)| all).find(|approach| approach.spot == spot).cloned();
            let approach = same.unwrap_or_else(|| Arc::new(Approach { spot, field: self.flow_field([spot]) }));
            approaches.entry(key).or_default().push(approach.clone());
            Some(approach)
        })
    }

    /// Whether something keeps a climber with its feet `feet` high from going straight from `a`
    /// to `b`: what stands there (a wall, a roof, a crate) not yet under its feet, or the
    /// ground itself higher than it steps. It goes up the face of it till nothing does.
    fn climb_blocked(&self, a: Vec2, b: Vec2, feet: f32) -> bool {
        self.height_at(b) > feet + STEP_UP || self.colliders_block(a, b, feet)
    }

    /// Whether a body at `pos` with its feet `feet` high stands on something (the ground, a
    /// roof), not in the air or on the face of what it's climbing.
    fn stood_on(&self, pos: Vec2, feet: f32) -> bool {
        feet <= self.floor_at(pos, feet) + 1e-3
    }

    /// Whether a body at `p` with its feet `feet` high is on the ground the routes run over
    /// there (or in the air over it: a jump), not up on something (a roof, a stack of crates).
    pub fn on_foot(&self, p: Vec2, feet: f32) -> bool {
        self.floor_at(p, feet) <= self.floor_at(p, self.height_at(p)) + STEP_UP
    }
}

/// A monster's pursuit of its prey: it walks the route when there is one (`Route`). When there is
/// none on foot (the prey is up on a roof, a stack of crates), it walks to the closest spot it
/// can reach on foot (`Map::approach`) and climbs from there straight at the prey: up the face
/// of whatever is in its way, over it, and down again, till it stands by its prey or gives up.
#[derive(Default)]
pub struct Pursuit {
    /// Where it's walking to when there's no route, and the prey's tile that's for: worked out
    /// again when the prey has moved off it.
    approach: Option<(IVec2, Arc<Approach>)>,
    /// A climb under way: when it gives up on it.
    climbing: Option<u32>,
    /// Which segment of its route it was on last (`Map::pursue_dir`).
    hint: (IVec2, usize),
    /// It fell off a climb it gave up, and hasn't got anywhere since (`fell`).
    fell: bool,
}

impl Pursuit {
    /// Whether it fell off a climb it gave up, and has had no route on foot nor stood by its prey
    /// since: walking back and climbing again haven't got it anywhere yet.
    pub fn fell(&self) -> bool {
        self.fell
    }

    /// What it does this tick, from where it is (and how high its feet are) after a prey where
    /// it is (and its feet): `field` is its room's flow field toward its prey.
    pub fn act(&mut self, map: &Map, field: Option<&FlowField>, (pos, feet): (Vec2, f32), (prey, prey_feet): (Vec2, f32), now: u32) -> Act {
        // Up on something, it's on no route, whatever runs under it; nor is there one to a prey
        // that is.
        let aloft = feet > map.floor_at(pos, map.height_at(pos)) + STEP_UP;
        if !aloft && map.on_foot(prey, prey_feet) && field.is_some_and(|field| map.routed(field, pos)) {
            self.approach = None;
            self.climbing = None;
            self.fell = false;
            return match map.pursue_dir(pos, prey, &mut self.hint).or_else(|| field.and_then(|f| map.steer(Some(f), pos, prey).1.try_normalize())) {
                Some(dir) => Act::Walk(dir),
                None => Act::Idle,
            };
        }
        let stands = map.stood_on(pos, feet);
        // By its prey, standing about as high as what the prey stands on: there. Not up on a
        // roof over a prey on the ground below it, which it comes down to.
        let prey_floor = map.floor_at(prey, prey_feet);
        let level = prey_floor - STEP_UP;
        if stands && pos.distance(prey) <= PURSUIT_REACH && feet >= level && feet <= prey_floor + STEP_UP {
            self.climbing = None;
            self.fell = false;
            return Act::Idle;
        }
        let climb = || {
            let step = CLIMB_SPEED * crate::config::TICK_DT;
            let to = prey - pos;
            let dist = to.length();
            let next = pos + to / dist.max(1e-6) * step.min(dist);
            // In its way with its feet `feet` high: what `climb_blocked` finds, or something ahead
            // that reaches up between its feet and where its prey stands (the roof the prey is on,
            // come at from where its edge stands open: under it there's no way up).
            let blocked = |feet: f32| map.surface_at(next, prey_floor + STEP_UP) > feet + STEP_UP || map.climb_blocked(pos, next, feet);
            // Up the face of what's in its way till its feet clear it; or, as near its prey as it
            // gets and still below it, straight up (bodies keep each other apart whatever their
            // heights, so it never comes right under one).
            if (dist <= PURSUIT_REACH && feet < level) || blocked(feet) {
                return Act::Climb(pos, feet + step);
            }
            // Never on out over ground nothing stands on (`Map::unstandable`: a chasm, deep water,
            // the forest) while higher than where its prey stands, as it would then come down,
            // into it; lower, on its way up, it keeps its height on across. After a prey leaping
            // a chasm, or one gone on across it, it holds where it is, stood on something or on
            // the face of what it climbs, till its prey is somewhere it gets to without.
            if feet > level && map.unstandable(Map::tile_of(next)) && !map.unstandable(Map::tile_of(pos)) {
                return if stands { Act::Idle } else { Act::Climb(pos, feet) };
            }
            // Over it, and down again no sooner than it's past it; and never down while it's
            // still below where its prey stands (what it has climbed, it keeps: shoved off the
            // face it's on, it would otherwise lose a step for each it gained).
            let floor = map.floor_at(next, feet);
            let down = if feet <= level { feet.max(floor) } else { floor.max(feet - step) };
            Act::Climb(next, if blocked(down) { feet } else { down })
        };
        if let Some(until) = self.climbing {
            if now < until {
                return climb();
            }
            // Given up: it lets go, and comes at it afresh from where it lands. Off the face of
            // what it was climbing, not stood on anything, it falls.
            self.climbing = None;
            self.approach = None;
            self.fell |= !stands;
            return Act::Idle;
        }
        if !stands {
            return Act::Idle;
        }
        // Up where a climb took it, with the prey gone on: after it from here, not back down to
        // where it climbed from.
        if aloft {
            self.climbing = Some(now + CLIMB_GIVE_UP_TICKS);
            return climb();
        }
        let prey_tile = Map::tile_of(prey);
        if self.approach.as_ref().is_none_or(|(tile, _)| *tile != prey_tile) {
            self.approach = map.approach(pos, prey).map(|approach| (prey_tile, approach));
        }
        let Some((_, approach)) = &self.approach else { return Act::Idle };
        if pos.distance(approach.spot) <= APPROACH_REACH {
            self.climbing = Some(now + CLIMB_GIVE_UP_TICKS);
            return climb();
        }
        // There as it walks any route: along it, where it was on it last (`hint`).
        match map.pursue_dir(pos, approach.spot, &mut self.hint).or_else(|| map.steer(Some(&approach.field), pos, approach.spot).1.try_normalize()) {
            Some(dir) => Act::Walk(dir),
            None => Act::Idle,
        }
    }
}

/// Segment `a`-`b` against an axis-aligned box (slab test). Touching the boundary doesn't count.
fn segment_hits_box(a: Vec2, b: Vec2, min: Vec2, max: Vec2) -> bool {
    let d = b - a;
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    for axis in 0..2 {
        let (o, dir, lo, hi) = (a[axis], d[axis], min[axis], max[axis]);
        if dir == 0.0 {
            if o <= lo || o >= hi {
                return false;
            }
        } else {
            let (mut near, mut far) = ((lo - o) / dir, (hi - o) / dir);
            if near > far {
                std::mem::swap(&mut near, &mut far);
            }
            t0 = t0.max(near);
            t1 = t1.min(far);
            if t0 >= t1 {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn maps() -> impl Iterator<Item = &'static Map> {
        MapId::ALL.into_iter().map(MapId::map)
    }

    /// The mirrored ones, for fighting each other.
    fn pvp_maps() -> impl Iterator<Item = &'static Map> {
        MapId::PVP.into_iter().map(MapId::map)
    }

    #[test]
    fn layouts_are_point_symmetric() {
        for m in pvp_maps() {
            for (t, tile) in m.tiles() {
                let mirror = -t - IVec2::ONE;
                assert_eq!(tile, m.get(mirror), "{:?}: {t} vs {mirror}", m.id);
            }
            for p in &m.spawn_points {
                assert!(m.spawn_points.contains(&-*p), "{:?}: spawn point {p} has no mirror", m.id);
            }
            for p in &m.torches {
                assert!(m.torches.contains(&-*p), "{:?}: torch {p} has no mirror", m.id);
            }
        }
    }

    #[test]
    fn spawn_points_are_walkable_and_apart() {
        for m in maps() {
            assert!(m.spawn_points.len() >= 8, "{:?} has too few spawn points", m.id);
            for p in &m.spawn_points {
                assert!(m.walkable_at(*p) && m.standing_point(*p) == *p, "{:?}: spawn point {p} is not walkable", m.id);
                assert_eq!(m.speed_factor_at(*p), 1.0, "{:?}: spawn point {p} is in a marsh", m.id);
                let near = m.spawn_points.iter().filter(|q| q.distance(*p) < 3.0).count();
                assert_eq!(near, 1, "{:?}: spawn point {p} is crowded", m.id);
            }
        }
    }

    /// No walkable pocket anyone could be cut off in (or that a click could aim at in vain):
    /// every walkable tile is reachable from every spawn point.
    #[test]
    fn every_walkable_tile_is_reachable() {
        for m in maps() {
            let start = Map::tile_of(m.spawn_points[0]);
            let mut seen = std::collections::HashSet::from([start]);
            let mut todo = vec![start];
            while let Some(t) = todo.pop() {
                for d in [IVec2::X, -IVec2::X, IVec2::Y, -IVec2::Y] {
                    if m.walkable(t + d) && seen.insert(t + d) {
                        todo.push(t + d);
                    }
                }
            }
            for (t, tile) in m.tiles() {
                assert!(!m.walkable(t) || seen.contains(&t), "{:?}: {t} ({tile:?}) can't be reached", m.id);
            }
        }
    }

    #[test]
    fn pickups_lie_mirrored_on_open_ground_away_from_spawns() {
        for m in pvp_maps() {
            assert!(!m.pickups.is_empty());
            for &(at, kind) in &m.pickups {
                assert_eq!(at, Map::center(Map::tile_of(at)), "{:?}: {at} isn't a tile center", m.id);
                assert!(m.walkable_at(at), "{:?}: pickup at {at} isn't walkable", m.id);
                assert!(m.pickups.contains(&(-at, kind)), "{:?}: pickup at {at} has no mirror", m.id);
                assert!(m.spawn_points.iter().all(|s| s.distance(at) >= 4.0), "{:?}: pickup at {at} is on a spawn", m.id);
                // Not where a waygate would whisk its taker away before it's taken.
                assert!(m.gates.iter().flatten().all(|g| g.distance(at) >= 3.0), "{:?}: pickup at {at} is on a gate", m.id);
            }
        }
    }

    #[test]
    fn waygates_stand_free_mirrored_and_apart() {
        for m in pvp_maps() {
            for &[a, b] in &m.gates {
                assert_eq!(a, -b, "{:?}: gate {a} - {b} isn't its own mirror", m.id);
                for end in [a, b] {
                    assert_eq!(end, Map::center(Map::tile_of(end)), "{:?}: gate {end} isn't a tile center", m.id);
                    // Room to step on and off it from every side.
                    for d in [IVec2::ZERO, IVec2::X, -IVec2::X, IVec2::Y, -IVec2::Y] {
                        let t = Map::tile_of(end) + d;
                        assert!(m.walkable(t), "{:?}: gate {end} is hemmed in at {t}", m.id);
                    }
                    assert!(m.spawn_points.iter().all(|s| s.distance(end) >= 4.0), "{:?}: gate {end} is on a spawn", m.id);
                }
                let others = m.gates.iter().flatten().filter(|g| **g != a && **g != b);
                assert!(others.clone().all(|g| g.distance(a) >= 4.0 && g.distance(b) >= 4.0), "{:?}: gates too close", m.id);
            }
        }
    }

    #[test]
    fn halves_connect() {
        for m in pvp_maps() {
            let (west, east) = (m.spawn_points[0], -m.spawn_points[0]);
            assert!(m.find_path(Map::tile_of(west), Map::tile_of(east)).is_some(), "{:?}: halves must be connected", m.id);
        }
        let m = MapId::Crossing.map();
        let path = m.find_path(Map::tile_of(m.spawn_points[0]), Map::tile_of(-m.spawn_points[0])).unwrap();
        assert!(path.iter().any(|t| m.get(*t) == Tile::Bridge), "the short way crosses the bridge");
        assert!(m.tiles().any(|(_, t)| t == Tile::Ford));
        assert!(m.tiles().filter(|(_, t)| *t == Tile::Water).count() > 100);
    }

    #[test]
    fn each_map_has_its_features() {
        let count = |id: MapId, tile: Tile| id.map().tiles().filter(|(_, t)| *t == tile).count();
        assert!(count(MapId::Gorge, Tile::Chasm) > 150, "the gorge has its chasm");
        assert!(count(MapId::Gorge, Tile::Planks) > 0, "the gorge has rope bridges");
        assert!(!MapId::Gorge.map().gates.is_empty(), "the gorge has waygates");
    }

    #[test]
    fn maps_fit_twice_the_first_at_most() {
        let area = |id: MapId| id.map().size.x * id.map().size.y;
        for id in MapId::PVP {
            let m = id.map();
            assert!(m.size.x % 2 == 0 && m.size.y % 2 == 0);
            assert!(area(id) <= 2 * area(MapId::Crossing), "{id:?} is too big");
            // The edge of the playable area stays on the grid.
            for (t, tile) in m.tiles() {
                let on_rim = t.x == -m.size.x / 2 || t.y == -m.size.y / 2 || t.x == m.size.x / 2 - 1 || t.y == m.size.y / 2 - 1;
                assert!(!on_rim || tile == Tile::Forest, "{id:?}: {t} on the grid's rim isn't forest");
            }
        }
    }

    #[test]
    fn path_never_enters_blocked_tiles_or_cuts_corners() {
        for m in maps() {
            let path = m.find_path(Map::tile_of(m.spawn_points[1]), Map::tile_of(m.spawn_points[5])).unwrap();
            for w in path.windows(2) {
                assert!(m.walkable(w[1]));
                let d = w[1] - w[0];
                assert!(d.abs().max_element() == 1);
                if d.x != 0 && d.y != 0 {
                    assert!(m.walkable(w[0] + IVec2::new(d.x, 0)) && m.walkable(w[0] + IVec2::new(0, d.y)));
                }
            }
        }
    }

    #[test]
    fn unreachable_targets_have_no_path() {
        for m in maps() {
            let from = Map::tile_of(m.spawn_points[0]);
            // Water or a chasm, or a wall on a map without any (the yard's).
            let blocked = m.tiles().find(|(_, t)| matches!(t, Tile::Water | Tile::Chasm)).or_else(|| m.tiles().find(|(_, t)| *t == Tile::Wall)).unwrap().0;
            assert!(m.find_path(from, blocked).is_none());
            assert!(m.find_path(from, IVec2::new(-500, 3)).is_none());
            assert!(m.nearest_walkable(blocked, 6).is_some_and(|t| m.walkable(t)));
        }
    }

    /// Paths are remembered per map: the same two tiles on another map aren't the same path.
    #[test]
    fn remembered_paths_are_per_map() {
        for m in maps() {
            let from = m.spawn_points[0];
            for (t, _) in m.tiles().filter(|(t, _)| m.walkable(*t)).step_by(97) {
                // Through each map in turn, so another map's paths are remembered first.
                for other in maps() {
                    let _ = other.next_waypoint(from, Map::center(t));
                }
                let path = m.cached_path(Map::tile_of(from), t, false).map(|p| p.to_vec());
                assert_eq!(path, m.find_path(Map::tile_of(from), t), "{:?}: {t}", m.id);
            }
        }
    }

    /// The pruned scan in `line_walkable` must agree with checking every blocked tile.
    #[test]
    fn line_walkable_matches_brute_force() {
        for m in maps() {
            let half = Vec2::splat(0.5 + NAV_RADIUS);
            let brute = |a: Vec2, b: Vec2| {
                m.tiles().all(|(t, _)| m.walkable(t) || !segment_hits_box(a, b, Map::center(t) - half, Map::center(t) + half))
            };
            let mut seed = 12345u64;
            let mut rand = |range: f32| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 2.0 * range
            };
            let extent = m.half_extents() - Vec2::splat(4.0);
            for _ in 0..3000 {
                let a = Vec2::new(rand(extent.x), rand(extent.y));
                // Include axis-aligned segments too.
                let b = match (rand(2.0).abs() * 2.0) as i32 {
                    0 => Vec2::new(a.x + rand(12.0), a.y),
                    1 => Vec2::new(a.x, a.y + rand(12.0)),
                    _ => a + Vec2::new(rand(12.0), rand(12.0)),
                };
                // The obstacles' part of it: the ground's rise is its own rule (`climbable`).
                assert_eq!(m.line_blocker(a, b).is_none(), brute(a, b), "{:?}: {a} -> {b}", m.id);
            }
        }
    }

    #[test]
    fn the_yards_high_ground_is_climbed_by_its_ramp_not_its_sides() {
        let m = MapId::Yard.map();
        let (middle, radius, top) = (Vec2::new(-9.5, 23.5), 3.5, 6.0);
        assert!((m.height_at(middle) - top).abs() < 1e-5, "the plateau's top");
        // Up its sheer east side is no way; down it is, hopping its parapet.
        let (foot, brink) = (middle + Vec2::X * (radius + 0.7), middle + Vec2::X * (radius - 0.9));
        assert!(!m.line_walkable(foot, brink), "walked up a cliff");
        assert!(!m.line_walkable(brink, foot), "walked through the parapet");
        assert!(m.line_walkable_at(brink, foot, top + 0.3), "couldn't hop down off it");
        // Up the stairs from the square onto the terrace, and on up the ramp onto the plateau, a
        // walker's step at a time.
        let mut p = Vec2::new(-9.5, 5.0);
        while p.y < 12.0 {
            let next = p + Vec2::Y * 0.12;
            assert!(m.line_walkable(p, next), "the stairs aren't walkable at {p}");
            p = next;
        }
        assert!((m.height_at(p) - 2.5).abs() < 1e-5, "the stairs didn't come out on the terrace");
        // Nor up the stairs' sides, where they're drawn: a stair's side is a tile edge, sheer
        // from just past it to the stair.
        for y in [7.5, 8.5, 9.5] {
            let (beside, on) = (Vec2::new(-7.9, y), Vec2::new(-8.1, y));
            assert!(m.height_at(beside) < 1e-5, "the ground beside the stair is raised at {beside}");
            assert!(m.height_at(on) > 0.5, "the stair doesn't reach its drawn side at {on}");
            assert!(!m.line_walkable(beside, on), "walked up the stair's side at {on}");
        }
        let mut p = Vec2::new(middle.x, 12.0);
        while p.y < middle.y {
            let next = p + Vec2::Y * 0.12;
            assert!(m.line_walkable(p, next), "the ramp isn't walkable at {p}");
            p = next;
        }
        assert!((m.height_at(p) - top).abs() < 1e-5, "the ramp didn't come out on top");
        // Up the tower's switchback onto its top: east along its south side, north along its
        // east side, and west onto it.
        let mut p = Vec2::new(-16.0, -13.5);
        while p.x < -7.5 {
            let next = p + Vec2::X * 0.12;
            assert!(m.line_walkable(p, next), "the tower's first leg isn't walkable at {p}");
            p = next;
        }
        while p.y < -7.5 {
            let next = p + Vec2::Y * 0.12;
            assert!(m.line_walkable(p, next), "the tower's second leg isn't walkable at {p}");
            p = next;
        }
        while p.x > -10.5 {
            let next = p - Vec2::X * 0.12;
            assert!(m.line_walkable(p, next), "couldn't step onto the tower at {p}");
            p = next;
        }
        assert!((m.height_at(p) - 6.0).abs() < 1e-5, "the tower's ramp didn't come out on top: {} at {p}", m.height_at(p));
        // Up the south stair onto the inn's terrace.
        let mut p = Vec2::new(4.5, -5.0);
        while p.y > -10.0 {
            let next = p - Vec2::Y * 0.12;
            assert!(m.line_walkable(p, next), "the south stair isn't walkable at {p}");
            p = next;
        }
        assert!((m.height_at(p) - 1.5).abs() < 1e-5, "the south stair didn't come out on the inn's terrace");
    }

    /// `next_waypoint`'s shortcuts (the remembered path, trying the last obstacle first) must
    /// give exactly what a plain search gives: client and server must agree to the bit.
    #[test]
    fn next_waypoint_matches_a_plain_search() {
        for m in maps() {
            let plain = |pos: Vec2, target: Vec2| {
                let tile = Map::tile_of(target);
                if !m.walkable(tile) {
                    return None;
                }
                let goal = m.standing_point(target);
                if m.line_walkable(pos, goal) {
                    return Some(goal);
                }
                let start = Map::tile_of(pos);
                let path = m.find_path(start, tile)?;
                let farthest = path[1..].iter().rev().map(|t| m.stand(*t)).find(|p| m.line_walkable(pos, *p));
                Some(farthest.unwrap_or(m.stand(start)))
            };
            let all: Vec<IVec2> = m.tiles().map(|(t, _)| t).collect();
            let walkable: Vec<IVec2> = all.iter().copied().filter(|t| m.walkable(*t)).collect();
            let mut seed = 777u64;
            let mut pick = |n: usize| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) as usize % n
            };
            for _ in 0..1000 {
                // Anywhere inside a walkable tile, to any tile: mostly walkable ones, sometimes
                // water, walls or off the map.
                let offsets = [0, 1, 2, 3].map(|_| pick(1000) as f32 / 1000.0 - 0.5);
                let pos = Map::center(walkable[pick(walkable.len())]) + Vec2::new(offsets[0], offsets[1]);
                let to = Vec2::new(offsets[2], offsets[3]);
                let target = match pick(10) {
                    0 => Map::center(all[pick(all.len())]) + to,
                    1 => Vec2::new(-500.0, 3.0),
                    _ => Map::center(walkable[pick(walkable.len())]) + to,
                };
                assert_eq!(m.next_waypoint(pos, target), plain(pos, target), "{:?}: {pos} -> {target}", m.id);
            }
        }
    }

    #[test]
    fn every_map_has_a_merchant_on_open_ground() {
        for id in MapId::ALL {
            let m = id.map();
            assert!(m.shop.is_some_and(|shop| m.walkable_at(shop)), "{id:?}");
        }
    }

    #[test]
    fn the_wilds_have_a_camp_lairs_and_chests_on_open_ground() {
        let m = MapId::Wilds.map();
        let shop = m.shop.expect("the wilds have a shop");
        assert!(m.walkable_at(shop));
        assert!(m.lairs.len() >= 6 && m.chests.len() >= 8);
        for &p in m.lairs.iter().chain(&m.chests).chain(m.pickups.iter().map(|(p, _)| p)) {
            assert!(m.walkable_at(p), "{p} isn't on open ground");
            assert_eq!(p, Map::center(Map::tile_of(p)), "{p} isn't a tile center");
        }
        for &lair in &m.lairs {
            assert!(m.spawn_points.iter().all(|s| s.distance(lair) > 25.0), "a lair at {lair} is too near the camp");
            assert!(m.find_path(Map::tile_of(lair), Map::tile_of(m.spawn_points[0])).is_some(), "a lair at {lair} is cut off");
        }
        for &[a, b] in &m.gates {
            for end in [a, b] {
                for d in [IVec2::ZERO, IVec2::X, -IVec2::X, IVec2::Y, -IVec2::Y] {
                    assert!(m.walkable(Map::tile_of(end) + d), "gate {end} is hemmed in");
                }
            }
        }
        // Everyone spawns where they can reach the shop.
        for &s in &m.spawn_points {
            assert!(s.distance(shop) < crate::config::JUMP * 4.0);
        }
        let count = |tile: Tile| m.tiles().filter(|(_, t)| *t == tile).count();
        assert!(count(Tile::Water) > 100 && count(Tile::Chasm) > 50 && count(Tile::Marsh) > 100 && count(Tile::Planks) > 0);
    }

    /// The hold is all levels: every walkable tile on it, however high, can be walked up to from
    /// where the party starts (the steps a walker takes, up ramps, never a jump), so a monster
    /// can always come for whoever is up there; its lairs and chests lie on open ground.
    #[test]
    fn the_hold_is_walked_up_to_everywhere() {
        let m = MapId::Hold.map();
        assert!(m.lairs.len() >= 6 && m.chests.len() >= 8);
        for &p in m.lairs.iter().chain(&m.chests).chain(m.pickups.iter().map(|(p, _)| p)) {
            assert!(m.walkable_at(p), "{p} isn't on open ground");
            assert_eq!(p, Map::center(Map::tile_of(p)), "{p} isn't a tile center");
        }
        for &lair in &m.lairs {
            assert!(m.spawn_points.iter().all(|s| s.distance(lair) > 25.0), "a lair at {lair} is too near the square");
        }
        let start = Map::tile_of(m.spawn_points[0]);
        let mut seen = std::collections::HashSet::from([start]);
        let mut todo = vec![start];
        while let Some(t) = todo.pop() {
            for (next, _) in m.steps(t, true) {
                if seen.insert(next) {
                    todo.push(next);
                }
            }
        }
        for (t, tile) in m.tiles() {
            assert!(!m.walkable(t) || seen.contains(&t), "{t} ({tile:?}, {} m up) can't be walked to", m.height_at(Map::center(t)));
        }
        // Its broken ends are open to leap from: the bridge's either side of its gap, the walk's
        // either side of the breach.
        for (p, d) in [(Vec2::new(24.5, -10.5), IVec2::Y), (Vec2::new(24.5, -6.5), IVec2::NEG_Y), (Vec2::new(-24.5, 7.5), IVec2::X), (Vec2::new(-20.5, 7.5), IVec2::NEG_X)] {
            assert!(m.parapet(Map::tile_of(p), d).is_none(), "a parapet stands across the leap from {p}");
        }
        // Its high places are as high as they're meant to be: the inner ward, the walks, the
        // barbican.
        for (p, high) in [(Vec2::new(0.5, 38.5), 9.0), (Vec2::new(-34.5, 30.5), 6.5), (Vec2::new(-54.5, 20.5), 6.5)] {
            assert!((m.height_at(p) - high).abs() < 1e-5, "{p} is {} m up", m.height_at(p));
        }
    }

    #[test]
    fn a_flow_field_leads_downhill_to_its_sources() {
        let m = MapId::Wilds.map();
        let goal = m.spawn_points[0];
        let field = m.flow_field([goal]);
        for &lair in &m.lairs {
            let mut p = lair;
            let start = m.flow_distance(&field, p).expect("every lair reaches the camp");
            // Walked as the sim walks it: through the water it wades, too.
            let walks = |a: Vec2, b: Vec2| m.walks_between(a, b, 0.1);
            for _ in 0..4000 {
                if walks(p, goal) {
                    break;
                }
                let next = m.downhill(&field, p).expect("a way on");
                assert!(walks(p, next), "{p} -> {next} goes through something");
                p = p.move_towards(next, 0.25);
            }
            assert!(walks(p, goal), "from {lair} ({start}) stuck at {p}");
        }
    }

    #[test]
    fn wave_is_odd_and_bounded() {
        for i in -200..200 {
            let t = i as f32 * 0.137;
            assert!((wave(t) + wave(-t)).abs() < 1e-5);
            assert!(wave(t).abs() <= 1.0 + 1e-6);
        }
    }

    #[test]
    fn walk_target_keeps_open_points_and_pulls_wall_huggers_in() {
        let m = MapId::Crossing.map();
        let wall = m.tiles().find(|(t, tile)| *tile == Tile::Wall && m.walkable(*t + IVec2::X)).unwrap().0;
        let beside = wall + IVec2::X;
        // Open ground: the very point clicked.
        let open = Map::center(Map::tile_of(m.spawn_points[0])) + Vec2::new(0.2, -0.3);
        assert_eq!(m.walk_target(open, 4), Some(open));
        // Right against the wall: pulled in to where a body fits, still in that tile.
        let hugging = Map::center(beside) - Vec2::new(0.45, 0.0);
        let fixed = m.walk_target(hugging, 4).unwrap();
        assert_eq!(Map::tile_of(fixed), beside);
        assert!(m.line_walkable(Map::center(beside), fixed) && fixed.x > hugging.x);
        // In the wall: the nearest walkable tile's center.
        assert!(m.walk_target(Map::center(wall), 4).is_some_and(|p| m.walkable_at(p) && p == Map::center(Map::tile_of(p))));
        assert_eq!(m.walk_target(Vec2::NAN, 4), None);
    }

    /// Draws every map in text, to look at: `cargo test -p arena-shared draw_maps -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore]
    fn draw_maps() {
        for m in maps() {
            println!("{:?} ({} x {})", m.id, m.size.x, m.size.y);
            for j in (-m.size.y / 2..m.size.y / 2).rev() {
                let row: String = (-m.size.x / 2..m.size.x / 2)
                    .map(|i| {
                        let t = IVec2::new(i, j);
                        let c = Map::center(t);
                        if m.spawn_points.iter().any(|p| Map::tile_of(*p) == t) {
                            return 'S';
                        }
                        if let Some((_, kind)) = m.pickups.iter().find(|(p, _)| Map::tile_of(*p) == t) {
                            return if *kind == PickupKind::Heal { 'H' } else { 'F' };
                        }
                        if m.gates.iter().flatten().any(|g| Map::tile_of(*g) == t) {
                            return 'O';
                        }
                        if m.torches.iter().any(|p| p.distance(c) < 0.6) {
                            return 'i';
                        }
                        match m.get(t) {
                            Tile::Grass => '.',
                            Tile::Path => ':',
                            Tile::Ford => '=',
                            Tile::Bridge => '#',
                            Tile::Planks => '%',
                            Tile::Marsh => ',',
                            Tile::Water => '~',
                            Tile::Chasm => ' ',
                            Tile::Wall => 'W',
                            Tile::Rock => 'o',
                            Tile::Tree => 'T',
                            Tile::Forest => '^',
                        }
                    })
                    .collect();
                println!("{row}");
            }
            println!();
        }
    }
}

/// The mob walk audit: every walk against the rule the monsters are held to (see the file).
#[cfg(test)]
mod mob_audit;
