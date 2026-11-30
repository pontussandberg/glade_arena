use core::time::Duration;

/// Fixed simulation rate, identical on server and client.
pub const TICK_HZ: u64 = 32;
pub const TICK_DURATION: Duration = Duration::from_nanos(1_000_000_000 / TICK_HZ);
/// Seconds per tick, for the sim's per-tick math.
pub const TICK_DT: f32 = 1.0 / TICK_HZ as f32;
/// How often the server sends replication updates: every tick, so a command's result comes back
/// as soon as it's there (corrections to our own prediction, everything else).
pub const SEND_INTERVAL: Duration = TICK_DURATION;

pub const SERVER_PORT: u16 = 5888;
/// The game's version (the workspace's): kept with every run on the leaderboards.
pub const GAME_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Includes the class file's hash: clients built with different class numbers can't connect.
pub const PROTOCOL_ID: u64 = 0xA4E7_0011 ^ crate::classes::classes_hash();
/// Netcode key shared by server and client. Fine for local dev; real auth will have the
/// account service mint connect tokens instead (see README).
pub const DEV_PRIVATE_KEY: [u8; 32] = [0; 32];

// Gameplay tuning that isn't per class, in world units (1 unit = 1 meter = 1 tile).
// Per-class numbers (and what every class shares) are in `assets/classes/`; the map is in
// `map.rs`.
/// Further than anything moves in a tick (a hasted dash goes about 1.8 m): a fighter that moved
/// further was put there (spawned, respawned, through a waygate), and is drawn there at once,
/// never sliding over.
pub const JUMP: f32 = 2.5;
/// Body radius used for hits (projectiles and melee reach).
pub const PLAYER_RADIUS: f32 = 0.5;
/// How tall a body is to a shot (meters): one flying higher passes over it.
pub const BODY_HEIGHT: f32 = 2.1;
/// A body stands its full width to hits up to this share of its height (its shoulders), then
/// narrows to this share of that width at the top of its head, as the figures taper.
pub const SHOULDERS: f32 = 0.7;
pub const HEAD_WIDTH: f32 = 0.5;

/// How wide a body `size` big (`ClassDef::hit_size`) stands to hits `over` meters above its
/// feet: its full width (`PLAYER_RADIUS` of it) up to its shoulders, its head's at the top
/// (`SHOULDERS`, `HEAD_WIDTH`).
pub fn body_radius(size: f32, over: f32) -> f32 {
    let (wide, tall) = (PLAYER_RADIUS * size, BODY_HEIGHT * size);
    let narrowed = ((over - tall * SHOULDERS) / (tall * (1.0 - SHOULDERS))).clamp(0.0, 1.0);
    wide * (1.0 - (1.0 - HEAD_WIDTH) * narrowed)
}
/// How high a shot leaves the hand (meters): where its climb or fall starts from.
pub const SHOT_HEIGHT: f32 = 1.0;
/// The third-person camera: how far to a fighter's right (meters, over the shoulder)
/// and how high over their feet the point it turns about is, so its line of sight (the
/// crosshair's) always passes through it; and how near that point comes to a wall beside them
/// (`sim::shoulder_room`).
pub const ACTION_SHOULDER: f32 = 0.6;
/// The steepest a shot is aimed up or down (rise per meter ahead, `PlayerInput::climb`): as
/// steep as the camera ever looks, through the fighter's own eyes.
pub const MOST_CLIMB: f32 = 3.6;
pub const ACTION_LOOK_HEIGHT: f32 = 2.0;
pub const SHOULDER_WALL_MARGIN: f32 = 0.45;
/// A player's thrower's raised hand lets go of the spear this far to their right and this
/// high over their feet (meters), near the line of sight its shot starts on (`sim::onto_sight`):
/// the contract the throw animation is tuned to (`rig/`, held there by its release test), and
/// where another player's spear in flight takes over from their hand (`render::fly_shots`; our
/// own appears on the path itself).
pub const RELEASE_ASIDE: f32 = 0.45;
pub const RELEASE_HEIGHT: f32 = 2.07;
/// The longest practice take (ticks): recording stops and saves by itself there, and the
/// client's REC light turns itself off in step (`practice` panel).
pub const LONGEST_TAKE_TICKS: usize = 60 * TICK_HZ as usize;
/// How fast a thrown shot falls (m/s², the real thing), one that falls at all (`Shot::falls`).
pub const GRAVITY: f32 = 9.81;
/// How high a jump goes at the top (meters), from flat ground (`sim::jump_speed`).
pub const JUMP_HEIGHT: f32 = 1.3;
/// How hard a jump is pulled back while it's still going up (m/s²): harder than anything falls
/// (`GRAVITY`), so it leaves the ground fast and eases into its top, then falls as anything does.
pub const RISE_GRAVITY: f32 = 18.0;
/// Walking has momentum (`sim::move_player`): how hard the ground accelerates a walker toward
/// the speed its keys ask for (per second, as a share of that speed); how hard it slows one
/// whose keys ask for nothing, or for another way (per second, as a share of its speed: high,
/// so it barely slides to a stop or round a turn; never more than the accel, or a walker never
/// reaches its speed); the speed under which it's slowed as if going that fast, so it comes to
/// rest instead of creeping; and in the air how hard the keys steer it and up to what speed
/// they can add, so it steers a little mid-jump (strafing), not as on the ground.
pub const GROUND_ACCEL: f32 = 20.0;
pub const GROUND_FRICTION: f32 = 14.0;
pub const STOP_SPEED: f32 = 0.8;
pub const AIR_ACCEL: f32 = 12.0;
pub const AIR_CONTROL_SPEED: f32 = 0.6;
/// How fast (a share of its walking speed) a fighter walks while its shot winds up, from the
/// click until it goes off, held drawn or not (`sim::winding_speed`): the speed its walking is
/// sped up toward, and how hard, not how fast it's going, so it slows to it on the ground in a
/// few steps and hardly at all in the air.
pub const DRAW_SPEED: f32 = 0.5;
// Stamina (`protocol::Stamina`): the one bar a fighter's movement spends, sprinting and rolling.
/// How many times as fast as it walks a fighter sprints, and how long a full bar lasts it.
pub const SPRINT_SPEED: f32 = 1.33;
pub const SPRINT_TICKS: u32 = 4 * TICK_HZ as u32;
/// How long after a fighter last spent any its bar waits before it starts to refill, and how
/// long an empty one then takes to fill.
pub const STAMINA_REST_TICKS: u32 = 3 * TICK_HZ as u32 / 4;
pub const STAMINA_REFILL_TICKS: u32 = 3 * TICK_HZ as u32;
/// How much of the bar (a share of it) a sprint needs to start: one that ran the bar empty
/// starts again only once this much has come back, not in fits with every drop that has.
pub const SPRINT_RESERVE: f32 = 0.2;
// A roll (`protocol::Rolling`): a quick burst over the ground, sideways of where the camera
// looks, on the same stamina. It dodges by getting out of the way: nothing it's hit by misses.
/// How many times as fast as it walks a fighter rolls, and for how long: together, how far.
pub const ROLL_SPEED: f32 = 2.0;
pub const ROLL_TICKS: u32 = 3 * TICK_HZ as u32 / 8;
/// How much of the bar (a share of it) a roll costs: with less left there's no roll.
pub const ROLL_COST: f32 = 0.25;
/// How long after a roll is over before the next may start.
pub const ROLL_LOCKOUT_TICKS: u32 = TICK_HZ as u32 / 4;
// Hops (`sim::move_player`): speed above a walk (a roll's burst, a sprint's) is the ground's to
// rub off, unless the fighter is off it again at once. Jumping costs no stamina.
/// Taking off, how much of its speed above its walking pace a fighter keeps (a share of that
/// extra), each jump; and the most it takes off with, as a multiple of its walking pace, which
/// the air's steering can't take it past either.
pub const HOP_KEEP: f32 = 0.95;
pub const HOP_MOST_SPEED: f32 = 2.0;
/// For how long after it comes down (or out of a roll) the ground leaves a fighter the speed it
/// has above a walk: a jump within that keeps it, and after it the ground rubs it off.
pub const HOP_WINDOW_TICKS: u32 = 4;
/// How far below a walker's feet the ground may fall away in a tick and still be walked down
/// (a slope); farther is a ledge, stepped off into the air.
pub const STEP_DOWN: f32 = 0.4;
/// How long a killed player is out of the fight before respawning (in practice, unless they ask
/// to be back sooner: `RoomRequest::RespawnNow`).
pub const RESPAWN_TICKS: u32 = 10 * TICK_HZ as u32;

// Pickups lying in the arena (spots in `map.rs`), used up the moment a fighter touches one.
/// How long a taken pickup is gone before it's back (15 s), a heal longer (20 s).
pub const PICKUP_RESPAWN_TICKS: u32 = 15 * TICK_HZ as u32;
pub const HEAL_RESPAWN_TICKS: u32 = 20 * TICK_HZ as u32;
/// How close (center to center) a fighter has to come to take one.
pub const PICKUP_RADIUS: f32 = 0.9;
/// A heal restores this share of the fighter's max health.
pub const HEAL_FRACTION: f32 = 0.15;
/// A haste makes its taker walk this many times as fast, for this long (2 s).
pub const HASTE_FACTOR: f32 = 1.5;
pub const HASTE_TICKS: u32 = 2 * TICK_HZ as u32;

// Frenzy (`protocol::Frenzy`): killing a zombie makes its killer walk and attack faster for a
// while, and each further kill before that while is up makes it more and starts the while again.
// Left to run out, it's gone whole, and the next kill is a first one.
/// The first kill's frenzy (a share of speed: 0.1 = 10%), how much each kill on top of it adds,
/// and the most it comes to.
pub const FRENZY_BASE: f32 = 0.10;
pub const FRENZY_PER_KILL: f32 = 0.02;
pub const FRENZY_MOST: f32 = 1.0;
/// How long it lasts after the latest kill.
pub const FRENZY_TICKS: u32 = 6 * TICK_HZ as u32;

// Waygates (in `map.rs`): stepping onto one end puts a fighter on the other.
/// How close (center to center) a fighter has to come to an end to go through.
pub const GATE_RADIUS: f32 = 0.6;
/// How long both ends stay closed after someone goes through (8 s).
pub const GATE_CLOSED_TICKS: u32 = 8 * TICK_HZ as u32;

// Fury stones and chests (`PickupKind`), in the waves mode's wilds.
/// A fury stone's rush (`Fury`): how much faster its taker attacks, fading over this long.
pub const FURY_HASTE: f32 = 0.35;
pub const FURY_TICKS: u32 = 8 * TICK_HZ as u32;
/// How long a used fury stone takes to come back.
pub const FURY_RESPAWN_TICKS: u32 = 45 * TICK_HZ as u32;
