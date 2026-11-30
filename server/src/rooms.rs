//! Guests and rooms. A connected client says `Hello` and becomes a guest with a name; from the
//! server browser it creates or joins a room. Each room is its own arena in this one world: its
//! fighters, projectiles and pickups carry `InRoom` (gameplay only ever pairs things in the same
//! room) and lightyear `Rooms` (only the room's members are sent them).
//!
//! The room's leader (its creator, then the longest-standing member) picks free-for-all or two
//! teams and starts the match, which takes everyone in; members pick their team and class, and
//! once it's on go in and out of the arena as they like (back to the room's lobby to pick another
//! class). Leaving the room takes a member's fighter out of the arena; the
//! room is gone when its last member leaves. A member idle for `AfkTimeout` is taken out as if
//! they'd left.
//!
//! A match started from the lobby is won by the first fighter (or team) to `KILLS_TO_WIN` kills,
//! zombies roaming the arena meanwhile (`zombies.rs`); the result shows until each leaves the
//! room. A quick-joined room's match never ends, and has no zombies. The leader starts a match
//! once everyone else in the room is ready. A room may have a password: only those who give it
//! join.
//!
//! A waves room (`Mode::Waves`) plays on the waves' maps instead (Ravenhold, or the wilds): its start opens a run (`waves.rs`),
//! everyone on one side against the monsters, buying items from its shopkeeper between waves,
//! until the party falls; the wave they reached shows until each leaves the room. Playing solo is
//! such a room of one's own, never listed.
//!
//! Practice is a room of one's own: never listed, no one else can join, started from the off.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use arena_shared::map::{Map, MapId};
use arena_shared::protocol::*;
use arena_shared::rooms::*;
use bevy::prelude::*;
use lightyear::prelude::server::*;
use lightyear::prelude::*;

use arena_shared::items::Satchel;

use crate::waves::{Run, RunPhase, START_GOLD, boss_of};
use crate::{Dead, NeedsSpawnPoint, Patrol, spawn_dummy, spawn_gates, spawn_pickups, spawn_player, spawn_shopkeeper};

/// Server-only: the room a fighter, projectile, pickup or waygate is in. The map it plays on is
/// the room's (`Lobby::map`).
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct InRoom {
    pub key: RoomKey,
    /// The lightyear room its members are in, which decides who's sent it.
    pub net: RoomId,
}

impl InRoom {
    /// What makes it replicate to this room's members only.
    pub fn rooms(self) -> Rooms {
        Rooms::single(self.net)
    }
}

/// How long a member may stay idle in a room (`AFK_TIMEOUT` unless a test sets it).
#[derive(Resource, Clone, Copy, Debug)]
pub struct AfkTimeout(pub Duration);

/// How often idle members are looked for.
const AFK_CHECK_EVERY: Duration = Duration::from_secs(5);
/// The server browser's list is sent at most this often.
const LIST_EVERY: Duration = Duration::from_millis(500);

/// The systems that handle guests' messages; `place_players` goes after them, so a fighter
/// spawned this frame is placed before its first replication.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct RoomSystems;

pub struct RoomsPlugin;

impl Plugin for RoomsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Lobby>();
        if !app.world().contains_resource::<AfkTimeout>() {
            app.insert_resource(AfkTimeout(AFK_TIMEOUT));
        }
        if !app.world().contains_resource::<AddressLimit>() {
            app.insert_resource(AddressLimit { most: MOST_FROM_AN_ADDRESS, own_too: false });
        }
        app.add_observer(forget_disconnected);
        app.add_systems(
            Update,
            // A class picked with a request (practice, the way in) is known when it's handled.
            // Held places are given up before anything is asked of their rooms.
            (turn_away, give_up_held_places, greet, handle_class_choices, handle_requests, take_out_idle, send_updates, end_lingering, drop_the_silent).chain().in_set(RoomSystems),
        );
        app.add_observer(keep_to_a_few_an_address);
        app.add_systems(FixedUpdate, note_activity);
    }
}

/// How long a player whose connection dropped in a match with others has to come back to it.
const HELD_FOR: Duration = Duration::from_secs(45);

/// A place held for a dropped player (`forget_disconnected`) is given up once their time is up:
/// they've left the room, as one who disconnected outside a match does at once. So is one whose
/// room is back in its lobby (`Lobby::back_to_the_lobby`), whatever time it had left: a place is
/// held in a match, and a lobby readies up and starts without waiting for one who's gone.
fn give_up_held_places(mut lobby: ResMut<Lobby>, mut ctx: Ctx) {
    let now = ctx.time.elapsed();
    let in_a_match = |guest: &Guest| guest.room.and_then(|key| lobby.rooms.get(&key)).is_some_and(|room| room.started);
    let up: Vec<Entity> = lobby.guests.iter().filter(|(_, guest)| guest.away_until.is_some_and(|until| now >= until || !in_a_match(guest))).map(|(place, _)| *place).collect();
    for place in up {
        leave(&mut lobby, &mut ctx, place);
        if let Some(guest) = lobby.guests.remove(&place) {
            info!(guest = guest.id, name = guest.name, "guest didn't come back: their place is given up");
        }
        ctx.commands.entity(place).try_despawn();
    }
}

/// The most connections taken from one address at once, how long a connection may go without
/// saying who it is (`Hello`) before it's dropped, and how many room requests and class picks a
/// guest may make: so many a second, and so many at once after a quiet spell. The server holds
/// only so many connections and one loop runs every room, so one machine isn't let take them all,
/// or keep the loop busy making and closing rooms or spawning fighters. (This machine's own
/// address may hold any number of connections: bots and tests come from it by the dozen. Its
/// guests' requests are limited like anyone's.) Enough for a household or a hall on one line.
const MOST_FROM_AN_ADDRESS: usize = 16;
const HELLO_WITHIN: Duration = Duration::from_secs(10);
const REQUESTS_A_SECOND: f32 = 20.0;
const REQUESTS_AT_ONCE: f32 = 40.0;

/// The most connections taken from one address at once (`MOST_FROM_AN_ADDRESS` unless a test sets
/// it), and whether this machine's own address is held to it too (a test's clients all come from
/// it).
#[derive(Resource, Clone, Copy, Debug)]
pub struct AddressLimit {
    pub most: usize,
    pub own_too: bool,
}

/// A connection the server won't keep, and why: its client is told (`LobbyEvent::TurnedAway`),
/// and it's closed `TOLD_FOR` after it was told (`told_at`, by `turn_away`). Never a guest
/// meanwhile, and it holds none of its address's places.
#[derive(Component)]
struct TurnedAway {
    why: &'static str,
    told_at: Option<Duration>,
}

/// How long a connection being turned away stays open after its client is told why: a closed
/// connection sends nothing more, so the word has to have got there (sent again if it was lost)
/// before it's closed.
const TOLD_FOR: Duration = Duration::from_millis(1500);

/// A connection from an address that already has as many as it may (`AddressLimit`) is turned
/// away, told why. One from an address that already has as many being turned away is closed at
/// once, untold: the ones kept open to be told mustn't become a way past the limit.
fn keep_to_a_few_an_address(
    trigger: On<Add, Connected>,
    limit: Res<AddressLimit>,
    links: Query<(Entity, &PeerAddr, Has<TurnedAway>), (With<ClientOf>, With<Connected>)>,
    mut commands: Commands,
) {
    let Ok((_, addr, _)) = links.get(trigger.entity) else { return };
    // An IPv4 client reaching a dual-stack socket shows up as an IPv4-mapped IPv6 address.
    let ip = addr.0.ip().to_canonical();
    if ip.is_loopback() && !limit.own_too {
        return;
    }
    let (mut others, mut being_turned_away) = (0, 0);
    for (link, other, away) in &links {
        if link != trigger.entity && other.0.ip().to_canonical() == ip {
            if away { being_turned_away += 1 } else { others += 1 }
        }
    }
    if others >= limit.most && being_turned_away >= limit.most {
        warn!(others, being_turned_away, "too many connections from one address: this one is closed");
        commands.entity(trigger.entity).try_insert(lightyear::connection::client::Disconnecting);
    } else if others >= limit.most {
        warn!(others, "too many connections from one address: this one is turned away");
        commands.entity(trigger.entity).try_insert(TurnedAway { why: "Too many players are connected from your network. Reload to try again once one of them has left", told_at: None });
    }
}

/// A connection being turned away is told why, then closed a moment later (`TOLD_FOR`).
fn turn_away(time: Res<Time<Real>>, mut links: Query<(Entity, &mut TurnedAway, &mut MessageSender<LobbyEvent>), With<Connected>>, mut commands: Commands) {
    let now = time.elapsed();
    for (link, mut away, mut sender) in &mut links {
        match away.told_at {
            None => {
                sender.send::<Reliable>(LobbyEvent::TurnedAway(away.why.into()));
                away.told_at = Some(now);
            }
            Some(at) if now.saturating_sub(at) >= TOLD_FOR => {
                commands.entity(link).try_insert(lightyear::connection::client::Disconnecting);
            }
            Some(_) => {}
        }
    }
}

/// A connection that hasn't said who it is within `HELLO_WITHIN` is closed: it holds a place a
/// player could have, and a client says hello at once.
fn drop_the_silent(
    time: Res<Time<Real>>,
    lobby: Res<Lobby>,
    links: Query<Entity, (With<ClientOf>, With<Connected>, Without<TurnedAway>)>,
    mut since: Local<HashMap<Entity, Duration>>,
    mut commands: Commands,
) {
    let now = time.elapsed();
    since.retain(|link, _| links.contains(*link) && !lobby.guests.contains_key(link));
    for link in &links {
        if lobby.guests.contains_key(&link) {
            continue;
        }
        let first_seen = *since.entry(link).or_insert(now);
        if now.saturating_sub(first_seen) > HELLO_WITHIN {
            warn!(?link, "a connection never said hello: closed");
            since.remove(&link);
            commands.entity(link).try_insert(lightyear::connection::client::Disconnecting);
        }
    }
}

/// A lightyear room (`net`) its client (`link`) has just left, still sent to them until `until`
/// (a tick): what's despawned of the room as they leave it (its fighters, dummies, monsters,
/// shots, all of it when they were the last in it) is still sent to them, so none of it stays on
/// their screen. Without a `link`, a closed room's, free to use again only then.
#[derive(Debug)]
struct Linger {
    link: Option<Entity>,
    net: RoomId,
    until: u32,
}

/// The fewest ticks between sending a run again only for the count of monsters left changing.
const RUN_COUNT_EVERY: u32 = 8;

/// How many ticks a client still gets a room's news after leaving it (`Linger`).
const LINGER_TICKS: u32 = 4;

/// The wave a run must have fought to go onto the leaderboards: one given up before that isn't a
/// run to rank, and would fill the file with them. (Lower in tests, which don't fight that far.)
pub struct LeaderboardFrom(pub u32);

impl Default for LeaderboardFrom {
    fn default() -> Self {
        LeaderboardFrom(3)
    }
}

/// Every guest and room.
#[derive(Resource, Default)]
pub struct Lobby {
    pub leaderboard_from: LeaderboardFrom,
    /// By their client's link.
    guests: HashMap<Entity, Guest>,
    rooms: BTreeMap<RoomKey, Room>,
    next_guest: u32,
    next_room: u32,
    /// The last number a fighter no client controls (a target dummy, a zombie) was given: its
    /// `PeerId::Local`.
    next_local: u64,
    /// Lightyear rooms no longer used, to use again (there are only `u16::MAX` of them).
    free_net: Vec<RoomId>,
    /// Lightyear rooms a client has just left, still sent to them a moment (`Linger`).
    lingering: Vec<Linger>,
    /// The browser's list changed since it was last sent.
    list_changed: bool,
    /// Every run against the waves that ended (`highscores`), and whether one has since everyone
    /// was last sent the leaderboards.
    pub(crate) scores: crate::highscores::HighScores,
    scores_changed: bool,
    /// Asked to (`LobbyEvent::NameYourScore`), by guest id, to send.
    prompts: Vec<(u32, LobbyEvent)>,
}

struct Guest {
    id: u32,
    name: String,
    peer: PeerId,
    room: Option<RoomKey>,
    team: u8,
    class: Option<ClassId>,
    /// Wants to be in the arena: their fighter is there, or will be once the match is on and
    /// they've picked a class.
    playing: bool,
    /// When they last did anything (`Time<Real>`), for the AFK timeout.
    active_at: Duration,
    /// Their latest input, to notice when it changes.
    last_input: PlayerInput,
    /// Players they killed in their room's match (or its last one), and zombies.
    kills: u32,
    zombie_kills: u32,
    /// Their gold and items in their room's run (the waves mode).
    satchel: Satchel,
    /// Ready for their room's leader to start (in its lobby, before the start).
    ready: bool,
    /// Their fighter, while it's in the arena. Kept here, not asked of the world: spawning and
    /// removing one are commands, done after the system asking, and a second message handled in
    /// the same run would see the world as it was before the first.
    fighter: Option<Entity>,
    /// Their connection dropped with a match on, and their place in it is kept till then
    /// (`HELD_FOR`), or till the match is over and the room back in its lobby: they're back in it,
    /// their fighter theirs again as it stands, if they connect again by then. Whether they were
    /// in the arena playing when it dropped.
    away_until: Option<Duration>,
    was_playing: bool,
    /// The key they were welcomed with, known only to them: a client claims its own id, and
    /// others in a room see it, so the id alone doesn't let anyone into a held place.
    rejoin: u64,
    /// How many room requests and class picks they may still make just now, and when that was
    /// last added to (`REQUESTS_A_SECOND`).
    requests_left: f32,
    requests_at: Duration,
    /// The entry on the leaderboards they may still name: which run (its index there) and which
    /// of its fighters they are.
    naming: Option<(usize, usize)>,
}

impl Guest {
    /// Whether they may make one more request (a room request or a class pick) now, counting it
    /// if so.
    fn take_request(&mut self, now: Duration) -> bool {
        self.requests_left = (self.requests_left + now.saturating_sub(self.requests_at).as_secs_f32() * REQUESTS_A_SECOND).min(REQUESTS_AT_ONCE);
        self.requests_at = now;
        if self.requests_left < 1.0 {
            return false;
        }
        self.requests_left -= 1.0;
        true
    }
}

struct Room {
    name: String,
    mode: Mode,
    map: MapId,
    net: RoomId,
    /// A link in `members`.
    leader: Entity,
    started: bool,
    /// Never listed, no one joins.
    practice: bool,
    /// Where its members start, instead of a spawn point ("Practice Ravenhold at 10 -4"): for
    /// looking a map over from anywhere on it.
    start: Option<Vec2>,
    /// A run against the waves of one's own: never listed, no one joins.
    solo: bool,
    /// Made in the browser as a lobby its members ready up in before its leader starts it: where
    /// they're back, to go again, once a run of theirs is lost (`Lobby::back_to_the_lobby`).
    lobbied: bool,
    /// Only those who give it join.
    password: Option<String>,
    /// Links, in the order they joined.
    members: Vec<Entity>,
    /// What lies on its map: its pickups and waygates.
    things: Vec<Entity>,
    /// Target dummies, in the order they were placed (practice only).
    dummies: Vec<Entity>,
    /// Zombies asked for this frame (when, how many): spawned by commands, they're not in the
    /// world to be counted against `MAX_ROOM_MONSTERS` till the next frame. By the frame, not the
    /// tick: requests are handled every frame, several to a tick.
    placing: (Duration, usize),
    /// When its map last changed (`switch_map`), by the frame as `placing` is: the fighters in
    /// it are put on the new map once that frame's requests are handled (`place_players`), and
    /// stand where they stood on the old one till then.
    moved_at: Option<Duration>,
    /// Kills that win its match; `None`: it never ends (practice, quick join).
    goal: Option<u32>,
    /// Each team's kills (`TEAMS` order), in teams.
    team_kills: [u32; 2],
    /// Who won the match (or the last one).
    winner: Option<Winner>,
    /// Members need to see it again.
    changed: bool,
    /// Its run against the waves (or the last one), in the waves mode, and what its members were
    /// last sent of it.
    run: Option<Run>,
    shown_run: Option<RunView>,
    /// When its run was last sent (a tick), for the count of monsters left (`RUN_COUNT_EVERY`).
    run_sent_at: u32,
    /// The furthest wave it's reached.
    best: u32,
}

impl Room {
    /// Its run came to an end (lost, or everyone left it): onto the leaderboards, if it was run
    /// from the first wave and fought as far as wave `from` (`LeaderboardFrom`). Once. Its index
    /// there, and who fought it (guest ids).
    fn score_run(&mut self, scores: &mut crate::highscores::HighScores, from: u32) -> Option<(usize, Vec<u32>)> {
        let run = self.run.as_mut().filter(|run| !run.scored && run.fought && run.from == 1 && !run.party.is_empty())?;
        run.scored = true;
        // Shopping for the next: the last one fought is as far as it got.
        let wave = if matches!(run.phase, RunPhase::Shop { .. }) { run.wave - 1 } else { run.wave };
        if wave < from {
            return None;
        }
        let party = run.party.iter().map(|(_, name, class)| (name.clone(), *class)).collect();
        // Under the map's base: a run that opened the bastion's courts is still the bastion's.
        let score = HighScore { wave, map: self.map, party, date: crate::highscores::today(), version: arena_shared::config::GAME_VERSION.to_string() };
        Some((scores.record(score), run.party.iter().map(|(id, ..)| *id).collect()))
    }
}

impl Lobby {
    /// The map `room` plays on (the default one if it's gone).
    pub fn map(&self, room: &InRoom) -> &'static Map {
        self.map_id(room).map()
    }

    /// Which map `room` plays on.
    pub(crate) fn map_id(&self, room: &InRoom) -> MapId {
        self.rooms.get(&room.key).map_or(MapId::default(), |r| r.map)
    }

    /// The guest known by `old` is known by `new` from here on, in their room too: a link that
    /// dropped is stood in for while their place is held, and the link they come back on stands
    /// in for that.
    fn rekey(&mut self, old: Entity, new: Entity) {
        let Some(guest) = self.guests.remove(&old) else { return };
        if let Some(room) = guest.room.and_then(|key| self.rooms.get_mut(&key)) {
            for member in room.members.iter_mut().filter(|member| **member == old) {
                *member = new;
            }
            if room.leader == old {
                room.leader = new;
            }
            room.changed = true;
        }
        self.guests.insert(new, guest);
    }

    /// Whether no guest is in a room, so no game would be cut off. Those out in the server
    /// browser don't count: nothing takes them out for idling, so one tab left open would
    /// otherwise never let it come true.
    pub(crate) fn no_one_in_a_room(&self) -> bool {
        self.guests.values().all(|guest| guest.room.is_none())
    }

    /// Whether `link` is in the arena playing (not out in their room's lobby, their fighter
    /// perhaps left standing).
    pub(crate) fn playing(&self, link: Entity) -> bool {
        self.guests.get(&link).is_some_and(|guest| guest.playing)
    }

    /// `link`'s fighter, if it's in the arena.
    fn fighter(&self, link: Entity) -> Option<Entity> {
        self.guests.get(&link).and_then(|guest| guest.fighter)
    }

    /// Whether `room` is someone's practice.
    pub(crate) fn practicing(&self, room: &InRoom) -> bool {
        self.rooms.get(&room.key).is_some_and(|r| r.practice)
    }

    /// Where a player in `room` starts, away from `others` there: its spawn point farthest from
    /// them, or where it was asked to start (`Room::start`).
    pub fn spawn_point(&self, room: &InRoom, others: impl IntoIterator<Item = Vec2> + Clone) -> Vec2 {
        self.rooms.get(&room.key).and_then(|r| r.start).unwrap_or_else(|| arena_shared::sim::pick_spawn_point(self.map(room), others))
    }

    /// Who's in `room`, and how many on each team.
    fn on_team(&self, room: &Room, team: u8) -> usize {
        room.members.iter().filter(|link| self.guests.get(link).is_some_and(|g| g.team == team)).count()
    }

    /// The team with fewer members (the first when even).
    fn smaller_team(&self, room: &Room) -> u8 {
        TEAMS.into_iter().min_by_key(|&team| self.on_team(room, team)).expect("two teams")
    }

    fn summary(&self, key: RoomKey, room: &Room) -> RoomSummary {
        RoomSummary {
            key,
            name: room.name.clone(),
            mode: room.mode,
            map: room.map,
            players: room.members.len() as u8,
            started: room.started,
            locked: room.password.is_some(),
        }
    }

    fn view(&self, key: RoomKey, room: &Room) -> RoomView {
        let members = room
            .members
            .iter()
            .filter_map(|link| self.guests.get(link))
            .map(|g| Member {
                guest_id: g.id,
                name: g.name.clone(),
                peer: g.peer,
                team: g.team,
                class: g.class,
                in_arena: g.playing && room.started,
                kills: g.kills,
                zombie_kills: g.zombie_kills,
                ready: g.ready,
            })
            .collect();
        // The run as `refresh_run` last found it.
        let run = room.shown_run.clone();
        let leader = self.guests.get(&room.leader).map_or(0, |g| g.id);
        RoomView {
            key,
            name: room.name.clone(),
            mode: room.mode,
            map: room.map,
            started: room.started,
            practice: room.practice,
            solo: room.solo,
            leader,
            members,
            goal: room.goal,
            team_kills: room.team_kills,
            winner: room.winner.clone(),
            run,
        }
    }

    /// What `room`'s members see of its run at `now`.
    fn run_view(room: &Room, now: u32) -> Option<RunView> {
        room.run.as_ref().map(|run| RunView {
            wave: run.wave,
            phase: run.phase_view(now),
            enemies_left: run.enemies_left(),
            ready: run.ready.clone(),
            waiting: run.waiting.clone(),
            best: room.best,
            boss: boss_of(run.wave).map(|boss| boss.def().name.clone()),
            omen: run.omen,
        })
    }

    /// Room `key`'s members see its run again if what they'd see of it changed (the countdown, a
    /// kill, a life spent, someone ready): checked every tick, sent only then.
    pub(crate) fn refresh_run(&mut self, key: RoomKey, now: u32) {
        let Some(room) = self.rooms.get_mut(&key) else { return };
        let view = Lobby::run_view(room, now);
        if room.shown_run == view {
            return;
        }
        // Only the count of monsters left (kill after kill, in a big wave): not every tick.
        let only_count = matches!((&room.shown_run, &view), (Some(was), Some(is)) if RunView { enemies_left: is.enemies_left, ..was.clone() } == *is);
        if only_count && now < room.run_sent_at + RUN_COUNT_EVERY {
            return;
        }
        room.shown_run = view;
        room.run_sent_at = now;
        room.changed = true;
    }

    fn list(&self) -> Vec<RoomSummary> {
        self.rooms.iter().filter(|(_, room)| !room.practice && !room.solo).map(|(key, room)| self.summary(*key, room)).collect()
    }

    /// A number for a new fighter no client controls (a target dummy, a zombie).
    pub(crate) fn next_local(&mut self) -> PeerId {
        self.next_local += 1;
        PeerId::Local(self.next_local)
    }

    /// The rooms whose match is on and not yet won, zombies roaming them.
    pub(crate) fn hunting(&self) -> impl Iterator<Item = InRoom> + '_ {
        self.rooms.iter().filter(|(_, room)| room.hunting()).map(|(key, room)| room.in_room(*key))
    }

    /// Whether monsters belong in room `key` now: zombies on the hunt, or a run on.
    pub(crate) fn keeps_monsters(&self, key: RoomKey) -> bool {
        self.rooms.get(&key).is_some_and(|room| room.hunting() || room.live_run().is_some() || room.practice)
    }

    /// The rooms with a run on, or a lost one still shown (a lobby's is cleared away after a while:
    /// `back_to_the_lobby`).
    pub(crate) fn runs(&self) -> Vec<(RoomKey, InRoom)> {
        self.rooms.iter().filter(|(_, room)| room.started && room.run.is_some()).map(|(key, room)| (*key, room.in_room(*key))).collect()
    }

    /// Room `key`'s run (or its last), whether it's on or not.
    pub(crate) fn run(&self, key: RoomKey) -> Option<&Run> {
        self.rooms.get(&key)?.run.as_ref()
    }

    /// Whether room `key` is against the waves.
    pub(crate) fn pve(&self, key: RoomKey) -> bool {
        self.rooms.get(&key).is_some_and(|room| room.mode.pve())
    }

    /// How many of room `key`'s members are in its arena (or on their way in).
    pub(crate) fn fighting(&self, key: RoomKey) -> usize {
        let Some(room) = self.rooms.get(&key) else { return 0 };
        room.members.iter().filter(|link| self.guests.get(link).is_some_and(|g| g.playing && g.class.is_some())).count()
    }

    /// Whether room `key` has a run on.
    pub(crate) fn run_on(&self, key: RoomKey) -> bool {
        self.rooms.get(&key).is_some_and(|room| room.live_run().is_some())
    }

    /// Room `key`'s run, to change (its members see it again once `refresh_run` finds they'd see
    /// something new).
    pub(crate) fn run_mut(&mut self, key: RoomKey) -> Option<&mut Run> {
        self.rooms.get_mut(&key)?.run.as_mut()
    }

    /// Room `key`'s members: their links and guest ids.
    pub(crate) fn party(&self, key: RoomKey) -> Vec<(Entity, u32)> {
        let Some(room) = self.rooms.get(&key) else { return Vec::new() };
        room.members.iter().filter_map(|link| self.guests.get(link).map(|g| (*link, g.id))).collect()
    }

    /// `peer` earned `amount` gold in room `key`: against the waves, the whole party gets it; in a
    /// PvP match, they alone do.
    pub(crate) fn reward(&mut self, key: RoomKey, peer: PeerId, amount: u32) {
        if self.pve(key) {
            self.give_gold(key, amount);
        } else if let Some(guest) = self.guests.values_mut().find(|g| g.room == Some(key) && g.peer == peer) {
            guest.satchel.gold += amount;
        }
    }

    /// Everyone in room `key` gets `amount` more gold.
    pub(crate) fn give_gold(&mut self, key: RoomKey, amount: u32) {
        let Some(room) = self.rooms.get(&key) else { return };
        for link in &room.members {
            if let Some(guest) = self.guests.get_mut(link) {
                guest.satchel.gold += amount;
            }
        }
    }

    /// Room `key` has been as far as `wave`.
    pub(crate) fn note_best(&mut self, key: RoomKey, wave: u32) {
        if let Some(room) = self.rooms.get_mut(&key) {
            room.best = room.best.max(wave);
        }
    }

    /// Whether room `key` is still open.
    pub(crate) fn has_room(&self, key: RoomKey) -> bool {
        self.rooms.contains_key(&key)
    }

    /// A run is under way: the lobby list is sent again, showing it closed.
    pub(crate) fn close_run(&mut self) {
        self.list_changed = true;
    }

    /// Room `key`'s lost run has been shown long enough: if it's a lobby's, the match is over and
    /// everyone is back in the lobby as before its start, to ready up and go again, and whether
    /// it was (the caller clears the match's fighters and shots away). A solo run's or a
    /// quick-joined room's end shows until each leaves, as it did.
    pub(crate) fn back_to_the_lobby(&mut self, key: RoomKey) -> bool {
        let Some(room) = self.rooms.get_mut(&key).filter(|room| room.lobbied && room.started) else { return false };
        room.started = false;
        room.run = None;
        room.shown_run = None;
        room.changed = true;
        self.list_changed = true;
        info!(room = key.0, "the run is over: back in the lobby");
        for member in &room.members {
            if let Some(guest) = self.guests.get_mut(member) {
                guest.playing = false;
                // (One whose place was held has it given up before this frame's requests are
                // handled: `give_up_held_places`.)
                guest.ready = false;
                guest.fighter = None;
            }
        }
        true
    }

    /// Room `key`'s run is lost: onto the leaderboards; its end shows a while, then a lobby's
    /// members are back in it (`back_to_the_lobby`), and anyone else's shows until they leave.
    pub(crate) fn lose_run(&mut self, key: RoomKey) {
        if let Some(room) = self.rooms.get_mut(&key) {
            if let Some(run) = &room.run {
                room.best = room.best.max(run.wave);
            }
            let scored = room.score_run(&mut self.scores, self.leaderboard_from.0);
            room.changed = true;
            self.scored(scored);
        }
    }

    /// The satchel the guest on `link` has, if they're one.
    pub(crate) fn satchel(&self, link: Entity) -> Option<Satchel> {
        self.guests.get(&link).map(|g| g.satchel)
    }

    /// The guest id of whoever's on `link`.
    pub(crate) fn guest_id(&self, link: Entity) -> Option<u32> {
        self.guests.get(&link).map(|g| g.id)
    }



    /// Everyone's kills in room `key` back to none, and no winner.
    fn clear_score(&mut self, key: RoomKey) {
        let Some(room) = self.rooms.get_mut(&key) else { return };
        room.team_kills = [0; 2];
        room.winner = None;
        room.changed = true;
        for member in &room.members {
            if let Some(guest) = self.guests.get_mut(member) {
                guest.kills = 0;
                guest.zombie_kills = 0;
            }
        }
    }

    /// `killer` killed a zombie in room `key`: counted if they're a member (`None` if not).
    pub(crate) fn count_zombie_kill(&mut self, key: RoomKey, killer: PeerId) -> Option<()> {
        let room = self.rooms.get_mut(&key)?;
        let link = room.members.iter().copied().find(|link| self.guests.get(link).is_some_and(|g| g.peer == killer))?;
        let pvp = !room.mode.pve();
        // Against the waves the kill rides along on the next run refresh (the count of monsters
        // left changed too, throttled by `RUN_COUNT_EVERY`): sending the whole room for every
        // kill of a big wave would flood its members.
        if pvp {
            room.changed = true;
        }
        let guest = self.guests.get_mut(&link).expect("a member");
        guest.zombie_kills += 1;
        if pvp {
            guest.satchel.gold += arena_shared::items::PVP_ZOMBIE_GOLD;
        }
        Some(())
    }

    /// `killer` killed `victim` in room `key`, at `now`: it counts toward the match if both are
    /// members (not zombies), not the same, and it isn't won yet. Reaching the goal wins it.
    fn count_kill(&mut self, key: RoomKey, killer: PeerId, victim: PeerId) {
        let Some(room) = self.rooms.get(&key) else { return };
        let Some(goal) = room.goal.filter(|_| room.winner.is_none()) else { return };
        let member = |peer: PeerId| room.members.iter().copied().find(|link| self.guests.get(link).is_some_and(|g| g.peer == peer));
        let (Some(link), Some(_)) = (member(killer), member(victim)) else { return };
        if killer == victim {
            return;
        }
        let guest = self.guests.get_mut(&link).expect("a member");
        guest.kills += 1;
        guest.satchel.gold += arena_shared::items::PVP_KILL_GOLD;
        let (id, team, kills) = (guest.id, guest.team, guest.kills);
        let room = self.rooms.get_mut(&key).expect("checked");
        room.changed = true;
        let side = TEAMS.iter().position(|&t| t == team).filter(|_| room.mode == Mode::Teams);
        let score = match side {
            Some(side) => {
                room.team_kills[side] += 1;
                room.team_kills[side]
            }
            None => kills,
        };
        debug!(room = key.0, guest = id, kills, score, "kill counted");
        if score >= goal {
            // Won by a team: whoever is on its side now wins with it.
            let winner = match side {
                Some(_) => {
                    let side_of = |on: bool| -> Vec<u32> {
                        let room = &self.rooms[&key];
                        room.members.iter().filter_map(|link| self.guests.get(link)).filter(|g| (g.team == team) == on).map(|g| g.id).collect()
                    };
                    Winner::Team { winners: side_of(true), losers: side_of(false) }
                }
                None => Winner::Guest(id),
            };
            let room = self.rooms.get_mut(&key).expect("checked");
            info!(room = key.0, ?winner, "match won");
            room.winner = Some(winner);
        }
    }
}

/// What handling a request needs besides the lobby.
#[derive(bevy::ecs::system::SystemParam)]
struct Ctx<'w, 's> {
    commands: Commands<'w, 's>,
    time: Res<'w, Time<Real>>,
    timeline: Res<'w, LocalTimeline>,
    players: Query<'w, 's, (Entity, &'static ControlledBy, &'static Pos, &'static ClassId, Has<crate::Dead>), With<PlayerId>>,
    /// Fighters not yet put on their map.
    unplaced: Query<'w, 's, (), With<NeedsSpawnPoint>>,
    projectiles: Query<'w, 's, (Entity, &'static InRoom), With<Projectile>>,
    /// Everything in a room: its fighters, monsters, decoys, shots, effects, pickups, gates.
    in_rooms: Query<'w, 's, (Entity, &'static InRoom)>,
    zombies: Query<'w, 's, (Entity, &'static InRoom, Has<crate::Dead>), With<crate::Zombie>>,
    /// Where every fighter is (players, dummies, monsters), and which room it's in.
    fighters: Query<'w, 's, (&'static InRoom, &'static Pos), With<PlayerId>>,
    senders: Query<'w, 's, &'static mut MessageSender<LobbyEvent>>,
}

impl Ctx<'_, '_> {
    fn send(&mut self, link: Entity, event: LobbyEvent) {
        if let Ok(mut sender) = self.senders.get_mut(link) {
            sender.send::<Reliable>(event);
        }
    }

    /// Where a fighter is, and what it fights as (one spawned by a command not yet done isn't
    /// anywhere yet).
    fn fighter_of(&self, fighter: Option<Entity>) -> Option<(Vec2, ClassId)> {
        self.players.get(fighter?).ok().map(|(_, _, pos, class, _)| (pos.0, *class))
    }

    /// Whether a fighter is down or dead (lying where it fell till it's back up).
    fn fallen(&self, fighter: Option<Entity>) -> bool {
        fighter.and_then(|fighter| self.players.get(fighter).ok()).is_some_and(|(.., fallen)| fallen)
    }

    /// The server's tick.
    fn now(&self) -> u32 {
        self.timeline.tick().0
    }
}

/// `Hello`: becomes a guest, called what they were last time if that's a guest's name no one
/// else has, or else a new one. Answered with who they are and the rooms there are.
fn greet(
    mut links: Query<(Entity, &RemoteId, &mut MessageReceiver<Hello>, Has<TurnedAway>), With<ClientOf>>,
    mut lobby: ResMut<Lobby>,
    mut ctx: Ctx,
) {
    for (link, remote, mut receiver, turned_away) in &mut links {
        for Hello { guest_name: stored, rejoin } in receiver.receive() {
            // Read and dropped from one being turned away: it's told why and closed, never a guest.
            if turned_away || lobby.guests.contains_key(&link) {
                continue;
            }
            // Back within the time their place in a match was held: who they were, in the room
            // they were in, their fighter theirs again as it stands.
            let held = |guest: &Guest| guest.away_until.is_some() && guest.peer == remote.0 && rejoin == Some(guest.rejoin);
            if let Some(place) = lobby.guests.iter().find(|(_, guest)| held(guest)).map(|(place, _)| *place) {
                lobby.rekey(place, link);
                ctx.commands.entity(place).try_despawn();
                let now = ctx.time.elapsed();
                let guest = lobby.guests.get_mut(&link).expect("just put there");
                guest.away_until = None;
                guest.playing = guest.was_playing;
                guest.active_at = now;
                let (id, name, fighter, playing, rejoin) = (guest.id, guest.name.clone(), guest.fighter, guest.playing, guest.rejoin);
                if let Some(fighter) = fighter {
                    let mut fighter = ctx.commands.entity(fighter);
                    fighter.try_insert(ControlledBy { owner: link, lifetime: Lifetime::Persistent });
                    if playing {
                        fighter.try_remove::<crate::orders::Unmanned>();
                    }
                }
                let nets = lobby.nets_of(link, None);
                ctx.commands.entity(link).try_insert(nets);
                info!(client = ?remote.0, guest = id, name, "guest back in their held place");
                ctx.send(link, LobbyEvent::Welcome { guest_id: id, name, rejoin, resumed: true });
                ctx.send(link, LobbyEvent::RoomList(lobby.list()));
                ctx.send(link, LobbyEvent::HighScores(lobby.scores.boards()));
                continue;
            }
            let taken = |name: &str| lobby.guests.values().any(|g| g.name == name);
            let name = match stored {
                Some(name) if is_guest_name(&name) && !taken(&name) => name,
                // A free pair, or once they're nearly all taken, one with a number.
                _ => (0..)
                    .map(|tries| {
                        let name = guest_name(fastrand::u32(..GUEST_NAMES));
                        if tries < 64 { name } else { format!("{name} {}", fastrand::u16(2..10_000)) }
                    })
                    .find(|name| !taken(name))
                    .expect("a free name"),
            };
            lobby.next_guest += 1;
            let id = lobby.next_guest;
            info!(client = ?remote.0, guest = id, name, "guest arrived");
            let rejoin = fastrand::u64(..);
            lobby.guests.insert(link, Guest {
                id,
                name: name.clone(),
                peer: remote.0,
                room: None,
                team: NO_TEAM,
                class: None,
                playing: false,
                active_at: ctx.time.elapsed(),
                last_input: PlayerInput::default(),
                kills: 0,
                zombie_kills: 0,
                satchel: Satchel::default(),
                ready: false,
                fighter: None,
                away_until: None,
                was_playing: false,
                rejoin,
                requests_left: REQUESTS_AT_ONCE,
                requests_at: ctx.time.elapsed(),
                naming: None,
            });
            ctx.send(link, LobbyEvent::Welcome { guest_id: id, name, rejoin, resumed: false });
            let list = lobby.list();
            ctx.send(link, LobbyEvent::RoomList(list));
            ctx.send(link, LobbyEvent::HighScores(lobby.scores.boards()));
        }
    }
}

/// Room requests from guests, in the order they came.
fn handle_requests(
    mut links: Query<(Entity, &mut MessageReceiver<RoomRequest>), With<ClientOf>>,
    mut lobby: ResMut<Lobby>,
    mut allocator: ResMut<RoomAllocator>,
    mut ctx: Ctx,
) {
    for (link, mut receiver) in &mut links {
        for request in receiver.receive() {
            let now = ctx.time.elapsed();
            let Some(guest) = lobby.guests.get_mut(&link) else { continue };
            guest.active_at = now;
            // No more than so many a second: one past that is dropped, unanswered.
            if !guest.take_request(now) {
                continue;
            }
            if let Err(why) = handle(&mut lobby, &mut allocator, &mut ctx, link, request) {
                ctx.send(link, LobbyEvent::Refused(why.into()));
            }
        }
    }
}

fn handle(lobby: &mut Lobby, allocator: &mut RoomAllocator, ctx: &mut Ctx, link: Entity, request: RoomRequest) -> Result<(), &'static str> {
    let room_key = lobby.guests[&link].room;
    match request {
        RoomRequest::Create { name, mode, map, password } => {
            let name = clean_room_name(&name).ok_or("Give the room a name")?;
            room_to_spare(lobby, link)?;
            leave(lobby, ctx, link);
            // Each mode on its own maps (`Mode::maps`).
            let map = mode.fit_map(map);
            let key = create(lobby, allocator, ctx, link, name, mode, map);
            let room = lobby.rooms.get_mut(&key).expect("just made");
            room.password = password.as_deref().and_then(clean_password);
            room.lobbied = true;
            // A lobby's match is won by kills (a quick-joined room's never ends); the waves'
            // goes on until the party falls.
            if !mode.pve() {
                lobby.rooms.get_mut(&key).expect("just made").goal = Some(KILLS_TO_WIN);
            }
            join(lobby, ctx, link, key)?;
        }
        RoomRequest::Join(key, password) => {
            if room_key == Some(key) {
                return Ok(());
            }
            let room = lobby.rooms.get(&key).filter(|room| !room.practice && !room.solo).ok_or("That room is gone")?;
            if room.password.is_some() && password.as_deref().and_then(clean_password) != room.password {
                return Err("Wrong password");
            }
            if room.members.len() >= room.mode.capacity() {
                return Err("That room is full");
            }
            if room.started {
                return Err("That match has started: join one that's waiting");
            }
            leave(lobby, ctx, link);
            join(lobby, ctx, link, key)?;
        }
        RoomRequest::QuickJoin(name) => {
            // Nothing unseen first, so a hidden mark can't slip "Practice ..." past its check.
            let name: String = name.chars().filter(|c| room_name_char(*c)).collect();
            // "Practice <map>" (its label, e.g. "Practice Ravenhold"): a practice room of one's
            // own on that map, to walk it in peace; "Practice Ravenhold at 10 -4" starts there
            // (read before the name is cut to length: the room is only ever called "Practice").
            if let Some(wanted) = name.to_lowercase().strip_prefix("practice ") {
                let (wanted, at) = wanted.split_once(" at ").unwrap_or((wanted, ""));
                if let Some(map) = MapId::ALL.into_iter().find(|map| map.label().to_lowercase() == wanted.trim()) {
                    let at: Vec<f32> = at.split_whitespace().filter_map(|n| n.parse().ok()).collect();
                    handle(lobby, allocator, ctx, link, RoomRequest::Practice(map))?;
                    let key = lobby.guests[&link].room.expect("just joined");
                    // Somewhere on the map, or it's not taken up: a number can also read "nan" or "1e30".
                    let start = at.get(..2).map(|xy| Vec2::new(xy[0], xy[1])).filter(|p| p.is_finite() && p.abs().cmple(map.map().half_extents()).all());
                    lobby.rooms.get_mut(&key).expect("just made").start = start;
                    return Ok(());
                }
            }
            let name = clean_room_name(&name).ok_or("Give the room a name")?;
            let lower = name.to_lowercase();
            let found = lobby
                .rooms
                .iter()
                // A started one: a quick-joined room's match is on from the off. Never a lobby's
                // (`lobbied`): once that has started it takes no one new, by any name.
                .find(|(_, room)| !room.practice && !room.solo && !room.lobbied && room.password.is_none() && room.started && room.joinable() && room.name == name && room.members.len() < room.mode.capacity())
                .map(|(key, _)| *key);
            if room_key.is_some() && room_key == found {
                return Ok(());
            }
            if found.is_none() {
                room_to_spare(lobby, link)?;
            }
            leave(lobby, ctx, link);
            let key = match found {
                Some(key) => key,
                None => {
                    // One called "Waves..." is a run against the waves, on from the off; "Waves 10"
                    // starts at wave 10 (for trying later waves out). "Ravenhold..." likewise, on
                    // the hold.
                    let hold = lower.starts_with("ravenhold");
                    let mode = if lower.starts_with("waves") || hold { Mode::Waves } else { Mode::Ffa };
                    let from_wave = name.split_whitespace().nth(1).and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=200).contains(n));
                    // The default map, if it's one of the mode's; else the mode's first.
                    let map = if hold {
                        MapId::Hold
                    } else {
                        mode.maps().iter().copied().find(|&map| map == MapId::default()).unwrap_or(mode.maps()[0])
                    };
                    let key = create(lobby, allocator, ctx, link, name, mode, map);
                    let now = ctx.now();
                    let room = lobby.rooms.get_mut(&key).expect("just made");
                    room.started = true;
                    if mode.pve() {
                        room.run = Some(Run::new(now, from_wave.unwrap_or(1)));
                    }
                    key
                }
            };
            lobby.guests.get_mut(&link).expect("a guest").playing = true;
            join(lobby, ctx, link, key)?;
        }
        RoomRequest::Practice(map) => {
            room_to_spare(lobby, link)?;
            leave(lobby, ctx, link);
            let key = create(lobby, allocator, ctx, link, "Practice".into(), Mode::Ffa, map);
            let room = lobby.rooms.get_mut(&key).expect("just made");
            room.started = true;
            room.practice = true;
            lobby.guests.get_mut(&link).expect("a guest").playing = true;
            stand_dummies(lobby, ctx, key);
            join(lobby, ctx, link, key)?;
        }
        RoomRequest::PlaySolo => {
            room_to_spare(lobby, link)?;
            leave(lobby, ctx, link);
            let first = first_name(&lobby.guests[&link].name).to_string();
            let key = create(lobby, allocator, ctx, link, format!("{first}'s run"), Mode::Waves, Mode::Waves.maps()[0]);
            let now = ctx.now();
            let room = lobby.rooms.get_mut(&key).expect("just made");
            room.started = true;
            room.solo = true;
            room.run = Some(Run::new(now, 1));
            lobby.guests.get_mut(&link).expect("a guest").playing = true;
            join(lobby, ctx, link, key)?;
        }
        RoomRequest::EnterArena => {
            let key = room_key.ok_or("You're not in a room")?;
            if !lobby.rooms[&key].started {
                return Err("The match hasn't started");
            }
            if lobby.rooms[&key].run.as_ref().is_some_and(|run| matches!(run.phase, RunPhase::Over { .. })) {
                return Err("The run is over");
            }
            // The fighter they left standing there, taken up again as it is (down, if it went
            // down meanwhile).
            if let Some(fighter) = lobby.fighter(link) {
                ctx.commands.entity(fighter).try_remove::<crate::orders::Unmanned>();
            } else {
                // Down in a wave stays down (one life a wave): back once it's cleared.
                let guest = lobby.guests[&link].id;
                if lobby.rooms[&key].live_run().is_some_and(|run| run.phase == RunPhase::Fight && run.waiting.contains(&guest)) {
                    return Err("You're down: back once the wave is cleared");
                }
            }
            // In now, or once the class arrives.
            lobby.guests.get_mut(&link).expect("checked").playing = true;
            lobby.rooms.get_mut(&key).expect("in it").changed = true;
            enter_arena(lobby, ctx, link);
        }
        RoomRequest::LeaveArena => {
            let key = room_key.ok_or("You're not in a room")?;
            // A run of one's own has no lobby, and no one to hold the field meanwhile: it's
            // fought or left, not stepped out of.
            if lobby.rooms[&key].solo {
                return Err("A run of your own is fought or left");
            }
            let id = lobby.guests[&link].id;
            lobby.guests.get_mut(&link).expect("checked").playing = false;
            let room = lobby.rooms.get_mut(&key).expect("in it");
            room.changed = true;
            // Their ready goes with them: not counted out in the lobby, nor brought back in to
            // bring the wave on as they come back.
            if let Some(run) = room.run.as_mut() {
                run.ready.retain(|g| *g != id);
            }
            // With the match on, the fighter stays in it: standing where it was, taking no
            // orders, struck and killed like any other, and theirs again as it is when they come
            // back in. Stepping out is no way out of a fight (nor back in whole). Leaving the
            // room is the way to be done with it. (Practice has no lobby to step out to.)
            if room.started && !room.practice {
                if let Some(fighter) = lobby.fighter(link) {
                    ctx.commands.entity(fighter).try_insert((crate::orders::Unmanned, PlayerInput::default(), crate::orders::WalkOrders::default()));
                    info!(room = key.0, guest = lobby.guests[&link].id, "out to the lobby, their fighter left standing");
                }
            } else if send_off(lobby, ctx, link) {
                info!(room = key.0, guest = lobby.guests[&link].id, "back to the lobby");
            }
        }
        RoomRequest::Leave => {
            if leave(lobby, ctx, link) {
                ctx.send(link, LobbyEvent::Left(LeaveReason::Left));
                ctx.send(link, LobbyEvent::RoomList(lobby.list()));
            }
        }
        RoomRequest::SetMode(mode) => {
            let key = room_key.ok_or("You're not in a room")?;
            let room = &lobby.rooms[&key];
            if room.leader != link {
                return Err("Only the leader can change the mode");
            }
            if room.started {
                return Err("The match has started");
            }
            if room.mode == mode {
                return Ok(());
            }
            if room.members.len() > mode.capacity() {
                return Err("Too many in the room for that");
            }
            // Everyone on a team, taking turns; or no teams; or all on one, against the waves.
            let members = room.members.clone();
            for (n, member) in members.iter().enumerate() {
                if let Some(guest) = lobby.guests.get_mut(member) {
                    guest.team = mode_team(mode, n);
                }
            }
            lobby.clear_score(key);
            let room = lobby.rooms.get_mut(&key).expect("checked");
            room.mode = mode;
            room.goal = (!mode.pve()).then_some(KILLS_TO_WIN);
            // The last run was against the waves: gone with them.
            if !mode.pve() {
                room.run = None;
                room.shown_run = None;
            }
            room.changed = true;
            lobby.list_changed = true;
            // Onto a map the mode plays on.
            let fit = mode.fit_map(room.map);
            if fit != room.map {
                switch_map(lobby, ctx, key, fit);
            }
        }
        RoomRequest::SetMap(map) => {
            let key = room_key.ok_or("You're not in a room")?;
            let room = lobby.rooms.get_mut(&key).expect("in it");
            if room.leader != link {
                return Err("Only the leader can change the map");
            }
            if room.started && !room.practice {
                return Err("The match has started");
            }
            if room.map == map {
                return Ok(());
            }
            if !room.practice && !room.mode.maps().contains(&map) {
                return Err("That map isn't for this mode");
            }
            switch_map(lobby, ctx, key, map);
        }
        RoomRequest::SetTeam(team) => {
            let key = room_key.ok_or("You're not in a room")?;
            let room = &lobby.rooms[&key];
            if room.mode != Mode::Teams || !TEAMS.contains(&team) {
                return Err("There are no teams in this room");
            }
            if lobby.guests[&link].team == team {
                return Ok(());
            }
            if lobby.on_team(room, team) >= MAX_PER_TEAM {
                return Err("That team is full");
            }
            lobby.guests.get_mut(&link).expect("checked").team = team;
            lobby.rooms.get_mut(&key).expect("checked").changed = true;
            // Mid-match: switch sides at once.
            if let Some(player) = lobby.fighter(link) {
                ctx.commands.entity(player).try_insert(Team(team));
            }
        }
        RoomRequest::PlaceDummy { at, walks } => {
            let key = room_key.ok_or("You're not in a room")?;
            let room = lobby.rooms.get_mut(&key).expect("in it");
            if !room.practice {
                return Err("Target dummies are for practice");
            }
            if room.dummies.len() >= MAX_DUMMIES {
                return Err("That's enough dummies");
            }
            if !at.is_finite() || !room.map.map().walkable_at(at) {
                return Err("A dummy can't stand there");
            }
            let patrol = if walks { Some(Patrol::through(room.map.map(), at).ok_or("No room for a dummy to walk there")?) } else { None };
            let class = dummy_class(room.dummies.len());
            let (in_room, map) = (room.in_room(key), room.map.map());
            let dummy = spawn_dummy(&mut ctx.commands, map, lobby.next_local(), class, in_room, at);
            let room = lobby.rooms.get_mut(&key).expect("in it");
            if let Some(patrol) = patrol {
                ctx.commands.entity(dummy).insert(patrol);
            }
            room.dummies.push(dummy);
            info!(room = key.0, class = class.def().name, walks, "target dummy placed");
        }
        RoomRequest::PlaceZombies { at, count } => {
            let key = room_key.ok_or("You're not in a room")?;
            let room = lobby.rooms.get(&key).expect("in it");
            if !room.practice {
                return Err("Zombies to order are for practice");
            }
            if count == 0 {
                return Err("No zombies to place");
            }
            let map = room.map.map();
            if !at.is_finite() || !map.walkable_at(at) {
                return Err("Zombies can't stand there");
            }
            let in_room = room.in_room(key);
            // Side by side across the way to us, the spot's first, then the places nearest it with
            // room for one, reached from it (wider than deep: in rows), each `ZOMBIE_SPACING` from
            // the next and as far from anyone there already (us, dummies, a horde placed before);
            // on the spot itself where there are none.
            let toward = ctx.fighter_of(lobby.fighter(link)).and_then(|(pos, _)| (pos - at).try_normalize()).unwrap_or(Vec2::Y);
            let (side, back) = (toward.perp() * ZOMBIE_SPACING, -toward * ZOMBIE_SPACING);
            let there: Vec<Vec2> = ctx.fighters.iter().filter(|(r, _)| r.key == key).map(|(_, pos)| pos.0).collect();
            let mut places: Vec<IVec2> = (-ZOMBIE_REACH..=ZOMBIE_REACH).flat_map(|j| (-ZOMBIE_REACH..=ZOMBIE_REACH).map(move |i| IVec2::new(i, j))).collect();
            places.sort_by_key(|k| k.x * k.x + 4 * k.y * k.y);
            let open = places.into_iter().map(|k| at + side * k.x as f32 + back * k.y as f32).filter(|spot| {
                map.walkable_at(*spot) && map.line_walkable(at, *spot) && there.iter().all(|other| other.distance(*spot) >= ZOMBIE_SPACING)
            });
            // No more than a room holds, counting those asked for earlier this frame (not the
            // dead, lying a moment before they're gone).
            let standing = ctx.zombies.iter().filter(|(_, r, dead)| r.key == key && !dead).count();
            let now = ctx.time.elapsed();
            let room = lobby.rooms.get_mut(&key).expect("in it");
            if room.placing.0 != now {
                room.placing = (now, 0);
            }
            let count = (count as usize).min(MAX_ROOM_MONSTERS.saturating_sub(standing + room.placing.1));
            if count == 0 {
                return Err("That's as many as a room holds");
            }
            room.placing.1 += count;
            let tick = ctx.now();
            for spot in open.chain(std::iter::repeat(at)).take(count) {
                let zombie = crate::zombies::spawn_zombie(&mut ctx.commands, lobby.next_local(), in_room, spot, tick);
                // Sent to clients from the start: placed already, they skip `place_players`, where
                // others start being sent.
                ctx.commands.entity(zombie).insert((crate::zombies::Sluggish(crate::zombies::PRACTICE_ZOMBIE_SPEED), crate::replicated_npc()));
            }
            info!(room = key.0, count, "practice zombies placed");
        }
        RoomRequest::Record(on) => {
            let key = room_key.ok_or("You're not in a room")?;
            if !lobby.rooms[&key].practice {
                return Err("Recording a take is for practice");
            }
            let player = lobby.fighter(link).ok_or("You're not in the arena")?;
            match on {
                true => {
                    ctx.commands.entity(player).try_remove::<crate::replays::StopRecording>().try_insert(crate::replays::Recording::default());
                    info!(room = key.0, "recording a take");
                }
                false => {
                    ctx.commands.entity(player).try_insert(crate::replays::StopRecording);
                }
            }
        }
        RoomRequest::PlaceBot(take) => {
            let key = room_key.ok_or("You're not in a room")?;
            let room = lobby.rooms.get(&key).expect("in it");
            if !room.practice {
                return Err("Replay bots are for practice");
            }
            if room.dummies.len() >= MAX_DUMMIES {
                return Err("That's enough dummies");
            }
            let class = take.playable_on(room.map)?;
            let in_room = room.in_room(key);
            let bot = crate::replays::spawn_replay(&mut ctx.commands, lobby.next_local(), in_room, class, take);
            lobby.rooms.get_mut(&key).expect("in it").dummies.push(bot);
            info!(room = key.0, "replay bot placed");
        }
        RoomRequest::AttackSpeed(haste) => {
            let key = room_key.ok_or("You're not in a room")?;
            if !lobby.rooms[&key].practice {
                return Err("Setting attack speed is for practice");
            }
            if !haste.is_finite() {
                return Err("That's no attack speed");
            }
            let player = lobby.fighter(link).ok_or("You're not in the arena")?;
            let (least, most) = PracticeHaste::RANGE;
            ctx.commands.entity(player).try_insert(PracticeHaste(haste.clamp(least, most)));
        }
        RoomRequest::NoCooldowns(on) => {
            let key = room_key.ok_or("You're not in a room")?;
            if !lobby.rooms[&key].practice {
                return Err("No cooldowns is for practice");
            }
            let player = lobby.fighter(link).ok_or("You're not in the arena")?;
            // (No `try_` form of `entry`: quietly nothing if the fighter's gone by then, as the rest here.)
            ctx.commands.entity(player).queue_silenced(move |mut fighter: EntityWorldMut| {
                if let Some(mut cooldowns) = fighter.get_mut::<Cooldowns>() {
                    cooldowns.free = on;
                }
            });
        }
        RoomRequest::RespawnNow => {
            let key = room_key.ok_or("You're not in a room")?;
            if !lobby.rooms[&key].practice {
                return Err("Respawning at once is for practice");
            }
            let player = lobby.fighter(link).ok_or("You're not in the arena")?;
            ctx.commands.entity(player).try_insert(crate::spawning::RespawnNow);
        }
        RoomRequest::Buy(item) => {
            let key = room_key.ok_or("You're not in a room")?;
            // For the fighter they are, whatever they've picked to be next.
            let class = near_the_shop(lobby, ctx, link, key)?;
            let free = lobby.rooms[&key].practice;
            lobby.guests.get_mut(&link).expect("checked").satchel.buy(item, class, free)?;
            info!(room = key.0, guest = lobby.guests[&link].id, item = item.name(), level = lobby.guests[&link].satchel.level(item), "bought");
        }
        RoomRequest::Sell(slot) => {
            let key = room_key.ok_or("You're not in a room")?;
            near_the_shop(lobby, ctx, link, key)?;
            lobby.guests.get_mut(&link).expect("checked").satchel.sell(slot as usize).ok_or("Nothing there to sell")?;
        }
        RoomRequest::NameScore(name) => {
            let id = lobby.guests[&link].id;
            let name = clean_score_name(&name).ok_or("Give it a name")?;
            let (index, member) = lobby.guests.get_mut(&link).expect("checked").naming.take().ok_or("No score of yours to name")?;
            info!(guest = id, name, "a score named");
            lobby.scores.rename(index, member, name);
            lobby.scores_changed = true;
        }
        // Before the start: ready for the leader to start.
        RoomRequest::Ready(ready) if room_key.is_some_and(|key| !lobby.rooms[&key].started) => {
            let key = room_key.expect("checked");
            lobby.guests.get_mut(&link).expect("a guest").ready = ready;
            lobby.rooms.get_mut(&key).expect("in it").changed = true;
        }
        // In a run: ready for the next wave, which cuts the shop's time short. Only from one in
        // the arena playing their fighter: said while still picking who to play (or out in the
        // lobby), it would bring the wave on as they got in, their shop's time gone. Not ready
        // any more is taken from anyone: it brings nothing on.
        RoomRequest::Ready(ready) => {
            let key = room_key.ok_or("You're not in a room")?;
            if ready && (lobby.fighter(link).is_none() || !lobby.playing(link)) {
                return Err("You're not in the arena");
            }
            let id = lobby.guests[&link].id;
            let run = lobby.run_mut(key).filter(|run| matches!(run.phase, RunPhase::Shop { .. })).ok_or("No wave to be ready for")?;
            run.ready.retain(|r| *r != id);
            if ready {
                run.ready.push(id);
            }
        }
        RoomRequest::Start => {
            let key = room_key.ok_or("You're not in a room")?;
            let now = ctx.now();
            let room = lobby.rooms.get_mut(&key).expect("in it");
            if room.leader != link {
                return Err("Only the leader can start the match");
            }
            if room.started {
                return Ok(());
            }
            let leader = room.leader;
            if room.members.iter().any(|m| *m != leader && lobby.guests.get(m).is_some_and(|g| !g.ready)) {
                return Err("Not everyone is ready");
            }
            let room = lobby.rooms.get_mut(&key).expect("in it");
            room.started = true;
            lobby.list_changed = true;
            info!(room = key.0, name = room.name, mode = ?room.mode, players = room.members.len(), "match started");
            let members = room.members.clone();
            // Every match starts with empty hands: against the waves, with some gold.
            let gold = if room.mode.pve() { START_GOLD } else { 0 };
            if room.mode.pve() {
                room.run = Some(Run::new(now, 1));
            }
            for member in &members {
                if let Some(guest) = lobby.guests.get_mut(member) {
                    guest.satchel = Satchel { gold, ..default() };
                }
            }
            lobby.clear_score(key);
            for member in members {
                if let Some(guest) = lobby.guests.get_mut(&member) {
                    guest.playing = true;
                }
                enter_arena(lobby, ctx, member);
            }
        }
    }
    Ok(())
}

/// The most target dummies a practice room may have.
const MAX_DUMMIES: usize = 12;
/// The most rooms there are at once, and the most monsters in one. Every room is run by the one
/// loop, so what one holds is taken from all of them: these keep any one player's asking (a
/// room each from many connections, a horde in practice) from slowing everyone's game.
const MAX_ROOMS: usize = 20;
const MAX_ROOM_MONSTERS: usize = 200;

/// Whether there's a room to spare for `link` to make one: fewer than `MAX_ROOMS`, or they're
/// alone in theirs (it closes as they leave it for the new one).
fn room_to_spare(lobby: &Lobby, link: Entity) -> Result<(), &'static str> {
    let alone_in_theirs = lobby.guests.get(&link).and_then(|guest| guest.room).and_then(|key| lobby.rooms.get(&key)).is_some_and(|room| room.members.len() == 1);
    if lobby.rooms.len() < MAX_ROOMS || alone_in_theirs { Ok(()) } else { Err("The server has no room to spare: join one, or try again soon") }
}

/// What a room's `n`th dummy fights as: each class in turn.
fn dummy_class(n: usize) -> ClassId {
    ClassId::playable().nth(n % ClassId::playable().count()).expect("a class")
}

/// The target dummies a practice room's map comes with (`Map::dummies`) stand on it, as if
/// placed first. Nothing happens for any other room.
fn stand_dummies(lobby: &mut Lobby, ctx: &mut Ctx, key: RoomKey) {
    let room = &lobby.rooms[&key];
    if !room.practice {
        return;
    }
    let in_room = room.in_room(key);
    let map = room.map.map();
    for &at in &map.dummies {
        let class = dummy_class(lobby.rooms[&key].dummies.len());
        let dummy = spawn_dummy(&mut ctx.commands, map, lobby.next_local(), class, in_room, at);
        lobby.rooms.get_mut(&key).expect("in it").dummies.push(dummy);
    }
}
/// How far apart (meters) practice's zombies are placed, and how many places out from the spot
/// (each way, across and along) there are for them.
const ZOMBIE_SPACING: f32 = 1.1;
const ZOMBIE_REACH: i32 = 15;

/// A new room on `map`, led by `leader` (who still has to `join` it).
#[allow(clippy::too_many_arguments)]
fn create(lobby: &mut Lobby, allocator: &mut RoomAllocator, ctx: &mut Ctx, leader: Entity, name: String, mode: Mode, map: MapId) -> RoomKey {
    lobby.next_room += 1;
    let key = RoomKey(lobby.next_room);
    let net = lobby.free_net.pop().unwrap_or_else(|| allocator.allocate());
    let things = spawn_room_things(&mut ctx.commands, InRoom { key, net }, map);
    info!(room = key.0, name, ?mode, leader = lobby.guests[&leader].id, "room created");
    lobby.rooms.insert(key, Room {
        name,
        mode,
        map,
        net,
        leader,
        started: false,
        practice: false,
        start: None,
        solo: false,
        lobbied: false,
        password: None,
        members: Vec::new(),
        things,
        dummies: Vec::new(),
        placing: (Duration::ZERO, 0),
        moved_at: None,
        goal: None,
        team_kills: [0; 2],
        winner: None,
        changed: true,
        run: None,
        shown_run: None,
        run_sent_at: 0,
        best: 0,
    });
    key
}

/// What lies on `map` in `room`: its pickups and waygates, and its shopkeeper if it has a shop.
fn spawn_room_things(commands: &mut Commands, room: InRoom, map: MapId) -> Vec<Entity> {
    let mut things = spawn_pickups(commands, room, map.map());
    things.extend(spawn_gates(commands, room, map.map()));
    if let Some(at) = map.map().shop {
        things.push(spawn_shopkeeper(commands, room, at));
    }
    things
}

/// Room `key` onto `map`: what lay on the old map goes, and the new one's comes. Practice may
/// change it with everyone in: they start over on the new map (from a spawn point), and shots in
/// the air are gone with the old one.
fn switch_map(lobby: &mut Lobby, ctx: &mut Ctx, key: RoomKey, map: MapId) {
    let Some(room) = lobby.rooms.get_mut(&key) else { return };
    info!(room = key.0, from = ?room.map, to = ?map, "map changed");
    room.map = map;
    room.moved_at = Some(ctx.time.elapsed());
    room.changed = true;
    lobby.list_changed = true;
    room.clear_things(&mut ctx.commands);
    let in_room = room.in_room(key);
    room.things = spawn_room_things(&mut ctx.commands, in_room, map);
    for (projectile, _) in ctx.projectiles.iter().filter(|(_, r)| **r == in_room) {
        ctx.commands.entity(projectile).try_despawn();
    }
    // Zombies (practice's) stood on the old map: gone with it.
    for (zombie, ..) in ctx.zombies.iter().filter(|(_, r, _)| **r == in_room) {
        ctx.commands.entity(zombie).try_despawn();
    }
    for &member in &room.members {
        if let Some(player) = lobby.guests.get(&member).and_then(|guest| guest.fighter) {
            ctx.commands.entity(player).try_insert(NeedsSpawnPoint);
        }
    }
    stand_dummies(lobby, ctx, key);
}

/// The team a mode puts its `n`th member on.
fn mode_team(mode: Mode, n: usize) -> u8 {
    match mode {
        Mode::Ffa => NO_TEAM,
        Mode::Teams => TEAMS[n % 2],
        Mode::Waves => TEAM_A,
    }
}

/// Whether `link` may trade now: in a run, in the arena, their fighter on its feet by the
/// shopkeeper, and put on the map it's on (not where it stood on the last one, which may happen
/// to be by this one's). What it fights as.
fn near_the_shop(lobby: &Lobby, ctx: &Ctx, link: Entity, key: RoomKey) -> Result<ClassId, &'static str> {
    let room = &lobby.rooms[&key];
    if !room.practice && !(room.started && if room.mode.pve() { room.live_run().is_some() } else { room.hunting() }) {
        return Err("The shop is open while a match is on");
    }
    let shop = room.map.map().shop.ok_or("There's no shop here")?;
    let fighter = lobby.fighter(link);
    // Not from the lobby, with their fighter left standing by the merchant.
    let (pos, class) = ctx.fighter_of(fighter).filter(|_| lobby.playing(link)).ok_or("You're not in the arena")?;
    if ctx.fallen(fighter) {
        return Err("You can't trade while you're out of the fight");
    }
    // Not placed yet: spawned earlier this frame (a class picked), it stands where it was
    // spawned. Or the map changed in this very frame, and the world doesn't show its fighters
    // waiting yet (that's a command, done after the requests).
    if room.moved_at == Some(ctx.time.elapsed()) || fighter.is_some_and(|fighter| ctx.unplaced.contains(fighter)) {
        return Err("You've only just got here");
    }
    if pos.distance(shop) > SHOP_RADIUS + 0.5 {
        return Err("Walk up to the merchant to trade");
    }
    Ok(class)
}

impl Room {
    /// Despawns what lies on its map, and its dummies.
    fn clear_things(&mut self, commands: &mut Commands) {
        for thing in self.things.drain(..).chain(self.dummies.drain(..)) {
            commands.entity(thing).try_despawn();
        }
    }

    fn in_room(&self, key: RoomKey) -> InRoom {
        InRoom { key, net: self.net }
    }

    /// Its run, while it's on.
    fn live_run(&self) -> Option<&Run> {
        self.run.as_ref().filter(|run| self.started && run.on())
    }

    /// Whether anyone may join it now: anything but a run against the waves under way (once its
    /// first wave has come, or it's lost).
    fn joinable(&self) -> bool {
        !self.started || !self.mode.pve() || self.run.as_ref().is_some_and(|run| run.on() && !run.fought)
    }

    /// Its match is on and not yet won.
    fn hunting(&self) -> bool {
        self.started && self.goal.is_some() && self.winner.is_none()
    }
}

/// Into room `key`, which has room for one more; on the smaller team if there are teams. In a
/// started match they enter the arena once they've picked a class.
fn join(lobby: &mut Lobby, ctx: &mut Ctx, link: Entity, key: RoomKey) -> Result<(), &'static str> {
    let room = lobby.rooms.get(&key).ok_or("That room is gone")?;
    let team = match room.mode {
        Mode::Teams => lobby.smaller_team(room),
        mode => mode_team(mode, 0),
    };
    // Into a run (before its first wave: `joinable`): with its starting gold, more for one that
    // starts later on.
    let gold = room.live_run().map(Run::starting_gold);
    let net = room.net;
    let room = lobby.rooms.get_mut(&key).expect("checked");
    room.members.push(link);
    room.changed = true;
    lobby.list_changed = true;
    let guest = lobby.guests.get_mut(&link).expect("a guest");
    guest.room = Some(key);
    guest.team = team;
    guest.kills = 0;
    guest.zombie_kills = 0;
    guest.ready = false;
    guest.satchel = Satchel { gold: gold.unwrap_or_default(), ..default() };
    info!(room = key.0, guest = guest.id, "joined a room");
    ctx.commands.entity(link).try_insert(lobby.nets_of(link, Some(net)));
    enter_arena(lobby, ctx, link);
    Ok(())
}

/// Spawns `link`'s fighter if their room has started, they want in, have picked a class and
/// aren't in yet. Items carried that the class can't (they were another class) are given back.
fn enter_arena(lobby: &mut Lobby, ctx: &mut Ctx, link: Entity) {
    let Some(guest) = lobby.guests.get_mut(&link) else { return };
    let (Some(key), Some(class)) = (guest.room, guest.class) else { return };
    if !guest.playing {
        return;
    }
    let room = &lobby.rooms[&key];
    if !room.started || guest.fighter.is_some() {
        return;
    }
    guest.satchel.refund_unfit(class);
    info!(room = key.0, guest = guest.id, class = class.def().name, "entered the arena");
    let in_room = room.in_room(key);
    guest.fighter = Some(spawn_player(&mut ctx.commands, link, guest.peer, class, in_room, Team(guest.team)));
}

/// `link`'s fighter, if it has one, goes. Whether it had one.
fn send_off(lobby: &mut Lobby, ctx: &mut Ctx, link: Entity) -> bool {
    let Some(fighter) = lobby.guests.get_mut(&link).and_then(|guest| guest.fighter.take()) else { return false };
    ctx.commands.entity(fighter).try_despawn();
    true
}

/// Out of their room, if they're in one: their fighter goes, and so does the room if it's
/// empty now; if they led it, the next member leads. Whether they were in one.
fn leave(lobby: &mut Lobby, ctx: &mut Ctx, link: Entity) -> bool {
    let Some(guest) = lobby.guests.get_mut(&link) else { return false };
    let Some(key) = guest.room.take() else { return false };
    guest.team = NO_TEAM;
    guest.playing = false;
    guest.satchel = Satchel::default();
    let id = guest.id;
    send_off(lobby, ctx, link);
    // Still sent the room's news a moment: what goes as they leave goes from their screen too.
    let until = ctx.now() + LINGER_TICKS;
    lobby.list_changed = true;
    let Some(room) = lobby.rooms.get_mut(&key) else { return true };
    lobby.lingering.push(Linger { link: Some(link), net: room.net, until });
    let room = lobby.rooms.get_mut(&key).expect("there");
    room.members.retain(|m| *m != link);
    // Their marks on the run go with them: not counted down (the wave's banner), nor ready
    // (the shop's count), once they're gone.
    if let Some(run) = room.run.as_mut() {
        run.ready.retain(|g| *g != id);
        run.waiting.retain(|g| *g != id);
    }
    room.changed = true;
    info!(room = key.0, guest = id, "left a room");
    match room.members.first() {
        None => {
            let mut room = lobby.rooms.remove(&key).expect("there");
            // A run left under way ends here.
            let scored = room.score_run(&mut lobby.scores, lobby.leaderboard_from.0);
            lobby.scored(scored);
            room.clear_things(&mut ctx.commands);
            // And whatever else was in it: monsters, decoys, shots still flying, effects.
            for (thing, _) in ctx.in_rooms.iter().filter(|(_, r)| r.key == key) {
                ctx.commands.entity(thing).try_despawn();
            }
            if let Some(run) = room.run.as_mut() {
                run.clear_chests(&mut ctx.commands);
            }
            // Free again once no one's sent its news any more.
            lobby.lingering.push(Linger { link: None, net: room.net, until: until + 1 });
            info!(room = key.0, "room closed");
        }
        Some(next) if room.leader == link => room.leader = *next,
        Some(_) => {}
    }
    true
}

/// `ChooseClass`: the class they'll enter the arena as (now, if the match is on and they want
/// in: a class given straight away, as when quick-joining or practicing).
fn handle_class_choices(
    mut links: Query<(Entity, &mut MessageReceiver<ChooseClass>), With<ClientOf>>,
    mut lobby: ResMut<Lobby>,
    mut ctx: Ctx,
) {
    for (link, mut receiver) in &mut links {
        for ChooseClass(class) in receiver.receive() {
            let now = ctx.time.elapsed();
            let Some(class) = class.pickable() else { continue };
            let Some(guest) = lobby.guests.get_mut(&link) else { continue };
            guest.active_at = now;
            // Counted with their room requests: a pick can spawn a fighter.
            if !guest.take_request(now) {
                continue;
            }
            let again = guest.class == Some(class);
            guest.class = Some(class);
            let (id, team, key, fielded) = (guest.peer, guest.team, guest.room, guest.fighter.is_some());
            if let Some(key) = key
                && let Some(room) = lobby.rooms.get_mut(&key)
            {
                room.changed = true;
                // Practicing, a class is tried on on the spot: the old fighter goes and a fresh
                // one spawns as the pick (`enter_arena` only dresses the empty-handed). Only a
                // new pick: the client repeats its choice after every respawn, and respawning
                // for the repeat would respawn forever.
                if room.practice && room.started && !again && fielded {
                    let in_room = room.in_room(key);
                    lobby.guests.get_mut(&link).expect("there").satchel.refund_unfit(class);
                    send_off(&mut lobby, &mut ctx, link);
                    let fighter = spawn_player(&mut ctx.commands, link, id, class, in_room, Team(team));
                    lobby.guests.get_mut(&link).expect("there").fighter = Some(fighter);
                    info!(room = key.0, class = class.def().name, "practice re-pick");
                    continue;
                }
            }
            enter_arena(&mut lobby, &mut ctx, link);
        }
    }
}

/// A fighter whose intent changes (by its player's commands) isn't idle.
fn note_activity(
    time: Res<Time<Real>>,
    mut lobby: ResMut<Lobby>,
    players: Query<(&ControlledBy, &PlayerInput), With<PlayerId>>,
) {
    for (controlled_by, input) in &players {
        if let Some(guest) = lobby.guests.get_mut(&controlled_by.owner)
            && guest.last_input != *input
        {
            guest.last_input = *input;
            guest.active_at = time.elapsed();
        }
    }
}

/// A fighter killed by another player counts toward their room's match (`Lobby::count_kill`): in
/// the tick it happens, before the victim (or the killer) can leave.
pub(crate) fn count_kills(mut lobby: ResMut<Lobby>, killed: Query<(&PlayerId, &InRoom, &Dead), Added<Dead>>) {
    for (victim, room, dead) in &killed {
        lobby.count_kill(room.key, dead.killer, victim.0);
    }
}

/// Members idle for `AfkTimeout` are taken out of their room.
fn take_out_idle(mut lobby: ResMut<Lobby>, timeout: Res<AfkTimeout>, mut next: Local<Duration>, mut ctx: Ctx) {
    let now = ctx.time.elapsed();
    if now < *next {
        return;
    }
    *next = now + AFK_CHECK_EVERY.min(timeout.0);
    let idle: Vec<Entity> = lobby
        .guests
        .iter()
        // A held place isn't idle: it's given up in its own time (`give_up_held_places`).
        .filter(|(_, g)| g.room.is_some() && g.away_until.is_none() && now.saturating_sub(g.active_at) > timeout.0)
        .map(|(link, _)| *link)
        .collect();
    for link in idle {
        info!(guest = lobby.guests[&link].id, "idle too long, taken out of the room");
        leave(&mut lobby, &mut ctx, link);
        ctx.send(link, LobbyEvent::Left(LeaveReason::Afk));
        ctx.send(link, LobbyEvent::RoomList(lobby.list()));
    }
}

/// Members see their room again when it changed; every guest sees the list again when
/// it changed (at most every `LIST_EVERY`).
fn send_updates(mut lobby: ResMut<Lobby>, mut list_sent_at: Local<Option<Duration>>, mut ctx: Ctx) {
    let changed: Vec<RoomKey> = lobby.rooms.iter().filter(|(_, room)| room.changed).map(|(key, _)| *key).collect();
    for key in changed {
        let room = &lobby.rooms[&key];
        let view = lobby.view(key, room);
        for member in room.members.clone() {
            ctx.send(member, LobbyEvent::Room(view.clone()));
        }
        lobby.rooms.get_mut(&key).expect("there").changed = false;
    }
    // A run made the leaderboards: everyone sees them again, and those who fought it are asked
    // to name their entry.
    if std::mem::take(&mut lobby.scores_changed) {
        let boards = lobby.scores.boards();
        for link in lobby.guests.keys().copied().collect::<Vec<_>>() {
            ctx.send(link, LobbyEvent::HighScores(boards.clone()));
        }
    }
    for (id, prompt) in std::mem::take(&mut lobby.prompts) {
        if let Some(link) = lobby.guests.iter().find(|(_, g)| g.id == id).map(|(link, _)| *link) {
            ctx.send(link, prompt);
        }
    }
    let now = ctx.time.elapsed();
    if lobby.list_changed && list_sent_at.is_none_or(|at| now >= at + LIST_EVERY) {
        lobby.list_changed = false;
        *list_sent_at = Some(now);
        let list = lobby.list();
        // Everyone: at home to pick one, in a room to see the others.
        let everyone: Vec<Entity> = lobby.guests.keys().copied().collect();
        for link in everyone {
            ctx.send(link, LobbyEvent::RoomList(list.clone()));
        }
    }
}

impl Lobby {
    /// Who in room `key` is fighting: their guest ids, names and classes. One with a fighter in
    /// the field counts as what that fighter is (`fielded`, by link), not a class picked since;
    /// so does one out in the lobby with their fighter left standing, which fights the wave all
    /// the same.
    pub(crate) fn roster(&self, key: RoomKey, fielded: impl Fn(Entity) -> Option<ClassId>) -> Vec<(u32, String, ClassId)> {
        let Some(room) = self.rooms.get(&key) else { return Vec::new() };
        room.members
            .iter()
            .filter_map(|link| Some((*link, self.guests.get(link)?)))
            .filter_map(|(link, g)| Some((g.id, g.name.clone(), fielded(link).or(g.class.filter(|_| g.playing))?)))
            .collect()
    }

    /// A run went onto the leaderboards (`Room::score_run`): everyone sees them again, and each
    /// who fought it is asked what their entry goes by (whether or not it made its board).
    fn scored(&mut self, scored: Option<(usize, Vec<u32>)>) {
        let Some((index, fought)) = scored else { return };
        self.scores_changed = true;
        let Some(((place, of), score)) = self.scores.standing(index).zip(self.scores.get(index).cloned()) else { return };
        for (member, id) in fought.into_iter().enumerate() {
            // One who fought it and has since left the server is asked nothing.
            let Some(guest) = self.guests.values_mut().find(|guest| guest.id == id) else { continue };
            guest.naming = Some((index, member));
            let name = score.party[member].0.clone();
            self.prompts.push((id, LobbyEvent::NameYourScore { wave: score.wave, place, of, size: score.party.len(), name }));
        }
    }

    /// The lightyear rooms `link` is sent: the room they're in (`now`, if it's just been decided)
    /// and any they've just left (`Linger`).
    fn nets_of(&self, link: Entity, now: Option<RoomId>) -> Rooms {
        let current = now.or_else(|| self.guests.get(&link).and_then(|g| g.room).and_then(|key| self.rooms.get(&key)).map(|room| room.net));
        Rooms::from(current.into_iter().chain(self.lingering.iter().filter(|l| l.link == Some(link)).map(|l| l.net)))
    }
}

/// The rooms clients left a moment ago stop being sent to them, and closed ones are free to use
/// again (`Linger`).
fn end_lingering(mut commands: Commands, timeline: Res<LocalTimeline>, mut lobby: ResMut<Lobby>) {
    let now = timeline.tick().0;
    if lobby.lingering.iter().all(|l| now < l.until) {
        return;
    }
    let (done, still): (Vec<Linger>, Vec<Linger>) = std::mem::take(&mut lobby.lingering).into_iter().partition(|l| now >= l.until);
    lobby.lingering = still;
    for linger in done {
        match linger.link {
            Some(link) => {
                let nets = lobby.nets_of(link, None);
                if nets.rooms().next().is_some() {
                    commands.entity(link).try_insert(nets);
                } else {
                    commands.entity(link).try_remove::<Rooms>();
                }
            }
            None => lobby.free_net.push(linger.net),
        }
    }
}

/// A disconnected client leaves their room (their fighter with them) and stops being a guest,
/// unless their place in a match is held for them.
fn forget_disconnected(trigger: On<Add, Disconnected>, mut lobby: ResMut<Lobby>, mut ctx: Ctx) {
    let link = trigger.entity;
    // In a match with others, their place is held a while (`HELD_FOR`) under a stand-in for the
    // link that's gone: still a member, their fighter left standing where it was, taking no
    // orders, struck and killed like any other (`Unmanned`), till they're back, the time is up or
    // the room is back in its lobby (`give_up_held_places`). A run of one's own, or practice,
    // ends with the connection.
    let held = lobby.guests.get(&link).and_then(|guest| guest.room).filter(|key| lobby.rooms.get(key).is_some_and(|room| room.started && !room.solo && !room.practice && room.members.len() > 1));
    if let Some(key) = held {
        let place = ctx.commands.spawn(Name::from("A dropped player's place")).id();
        let now = ctx.time.elapsed();
        let guest = lobby.guests.get_mut(&link).expect("just found");
        guest.away_until = Some(now + HELD_FOR);
        guest.was_playing = std::mem::replace(&mut guest.playing, false);
        if let Some(fighter) = guest.fighter {
            ctx.commands.entity(fighter).try_insert((
                ControlledBy { owner: place, lifetime: Lifetime::Persistent },
                crate::orders::Unmanned,
                PlayerInput::default(),
                crate::orders::WalkOrders::default(),
            ));
        }
        info!(guest = guest.id, name = guest.name, "connection dropped in a match: their place is held");
        let id = guest.id;
        lobby.rekey(link, place);
        let Lobby { rooms, guests, .. } = &mut *lobby;
        // Their ready goes with them, as when stepping out: gone, they can't take it back.
        if let Some(run) = rooms.get_mut(&key).and_then(|room| room.run.as_mut()) {
            run.ready.retain(|g| *g != id);
        }
        // One who's gone can't lead (start the next match, change the map): the next member
        // still here does, if there is one.
        if let Some(room) = rooms.get_mut(&key)
            && room.leader == place
            && let Some(next) = room.members.iter().copied().find(|member| guests.get(member).is_some_and(|guest| guest.away_until.is_none()))
        {
            room.leader = next;
        }
        return;
    }
    leave(&mut lobby, &mut ctx, link);
    if let Some(guest) = lobby.guests.remove(&link) {
        info!(guest = guest.id, name = guest.name, "guest left");
    }
}
