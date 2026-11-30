//! Guests and rooms, client side, without rendering (bots and tests use it too): says `Hello`,
//! keeps what the server tells us about rooms, and moves between the screens:
//!
//! - `Connecting` until the server welcomes us
//! - `Home`: picking a fighter, then practice (a room of our own) or a lobby to create or join
//! - `Room`: in a room's lobby, picking a team and a class (and, as its leader, starting it)
//! - `InGame`: our fighter is in the room's arena; when it's taken out (back to the lobby), back
//!   to `Room`, or `Home` from practice or once out of the room
//!
//! With `QuickJoin` set (bots, tests, a class on the command line), it joins that room as soon as
//! it's welcomed, and the class it was given takes it straight into the arena.

use arena_shared::map::{Map, MapId};
use arena_shared::protocol::*;
use arena_shared::rooms::*;
use bevy::prelude::*;
use lightyear::prelude::client::*;
use lightyear::prelude::*;

use crate::ChosenClass;

#[derive(States, Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Screen {
    #[default]
    Connecting,
    Home,
    Room,
    InGame,
}

/// Picking a fighter, at home or in a room's lobby: the character select is up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Picking;

impl ComputedStates for Picking {
    type SourceStates = Screen;

    fn compute(screen: Screen) -> Option<Self> {
        matches!(screen, Screen::Home | Screen::Room).then_some(Picking)
    }
}

/// Who the server says we are.
#[derive(Resource, Clone, Debug)]
pub struct Me {
    pub guest_id: u32,
    pub name: String,
    /// What lets us back into our place if the connection drops (`Hello::rejoin`).
    pub rejoin: u64,
}

/// The rooms there are, as the server last listed them.
#[derive(Resource, Default, Debug, PartialEq)]
pub struct RoomList(pub Vec<RoomSummary>);


/// A question put to us in a box over everything, once we're out of the arena (`prompt` draws
/// it): what it's about, and the answer as typed so far. Asked by the server (name a score that
/// made a leaderboard) or by us (a lobby's password, to join it or to make one with).
#[derive(Resource, Default)]
pub struct TextPrompt(pub Option<Asking>);

pub struct Asking {
    /// What it's about: a small label, a heading, a line under it.
    pub kicker: String,
    pub title: String,
    pub body: String,
    /// Over the box: what to type.
    pub field: String,
    pub text: String,
    /// Characters at most, and whether they're shown as stars.
    pub max: usize,
    pub secret: bool,
    /// The buttons: the answer's (Enter), and the one that lets it be (Esc).
    pub confirm: &'static str,
    pub dismiss: &'static str,
    pub answer: Answer,
}

/// What an answer is for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Answer {
    /// The name our entry on the leaderboards goes by.
    ScoreName,
    /// The password into this lobby.
    JoinRoom(RoomKey),
    /// The password the lobby we make will have (none if left empty).
    RoomPassword,
}

impl TextPrompt {
    /// The server's `LobbyEvent::NameYourScore`.
    pub(crate) fn asked(&mut self, event: &LobbyEvent) {
        if let LobbyEvent::NameYourScore { wave, place, of, size, name } = event {
            // On the board (its top few), or where it stands among them all.
            let board = arena_shared::rooms::party_label(*size);
            let (kicker, title) = if *place <= arena_shared::rooms::LEADERBOARD_ROWS {
                ("New high score".to_string(), format!("#{place} on the {board} board"))
            } else {
                ("Run over".to_string(), format!("#{place} of {of}, {board}"))
            };
            self.0 = Some(Asking {
                kicker,
                title,
                body: format!("You reached wave {wave}."),
                field: "Your name for the leaderboards".into(),
                text: name.clone(),
                max: arena_shared::rooms::SCORE_NAME_MAX,
                secret: false,
                confirm: "SAVE",
                dismiss: "Skip",
                answer: Answer::ScoreName,
            });
        }
    }

    /// Whether the box is up (keys go into it).
    pub fn open(&self, screen: &Screen) -> bool {
        self.0.is_some() && shown_on(screen)
    }
}

/// Out of the arena and connected: where the box comes up.
fn shown_on(screen: &Screen) -> bool {
    matches!(screen, Screen::Home | Screen::Room)
}

/// The leaderboards, as the server last sent them: each party size's best runs, best first.
#[derive(Resource, Default, PartialEq)]
pub struct Leaderboards(pub Vec<arena_shared::rooms::HighScore>);

/// The room we're in, if any.
#[derive(Resource, Default, Debug, PartialEq)]
pub struct CurrentRoom(pub Option<RoomView>);

impl CurrentRoom {
    /// Our room's run, while its match is on (a run on, or just lost): only against the waves.
    pub fn run(&self) -> Option<&RunView> {
        self.0.as_ref().filter(|view| view.started && view.mode.pve()).and_then(|view| view.run.as_ref())
    }

    /// We're practicing (where items are free).
    pub fn practice(&self) -> bool {
        self.0.as_ref().is_some_and(|view| view.practice)
    }

    /// The merchant trades now: in practice, while a PvP match is on (not yet won), or in a run
    /// not yet lost.
    pub fn shopping(&self) -> bool {
        let Some(view) = &self.0 else { return false };
        view.practice || (view.started && !view.mode.pve() && view.goal.is_some() && view.winner.is_none()) || self.run().is_some_and(|run| !matches!(run.phase, arena_shared::rooms::Phase::Over { .. }))
    }
}

/// The map shown and played: our room's; at home, the one picked for a new lobby (`browser.rs`),
/// Ravenhold until one is. Changes only when it does, so what's built from it is rebuilt only
/// then.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentMap(pub MapId);

impl Default for CurrentMap {
    fn default() -> Self {
        CurrentMap(HOME_MAP)
    }
}

/// The map shown at home.
pub const HOME_MAP: MapId = MapId::Hold;
/// The map practice starts on (its tools switch to the others).
pub const PRACTICE_MAP: MapId = MapId::Hold;

impl CurrentMap {
    pub fn map(&self) -> &'static Map {
        self.0.map()
    }
}

/// When the map last changed (seconds since start), for what clears away with it: a shot removed
/// around then was cleared by the change, not spent on anything, and mustn't strike the new
/// ground (`render::resolve_strikes` -- which runs after the frame's lobby news is in
/// (`LobbyNews`), so a removal riding the very packet that changes the map is judged against the
/// fresh mark, not last frame's).
#[derive(Resource)]
pub struct MapChangedAt(pub f32);

impl Default for MapChangedAt {
    fn default() -> Self {
        MapChangedAt(f32::NEG_INFINITY)
    }
}

/// Where each frame's word from the lobby lands (the room, the map, the change mark): what reads
/// them fresh runs after this.
#[derive(SystemSet, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LobbyNews;

fn note_map_change(time: Res<Time>, map: Res<CurrentMap>, mut changed: ResMut<MapChangedAt>) {
    if map.is_changed() {
        changed.0 = time.elapsed_secs();
    }
}

/// Something to tell the player: why a request was refused, or why we were taken out of a room.
#[derive(Resource, Default, Debug)]
pub struct Notice(pub Option<String>);

/// How long a refusal is shown in the arena (seconds).
const REFUSAL_SECONDS: f32 = 4.0;

/// Why the server last refused a request of ours, and when (`Time::elapsed_secs`): for the
/// arena, where the lobby's `Notice` isn't drawn. Shown a short while (`REFUSAL_SECONDS`), and
/// one from before we went in isn't shown there at all.
#[derive(Resource, Default, Debug)]
pub struct Refusal(Option<(String, f32)>);

impl Refusal {
    /// What to show at `now`: the refusal while it's fresh, else nothing.
    pub fn shown(&self, now: f32) -> &str {
        match &self.0 {
            Some((why, at)) if now - at < REFUSAL_SECONDS => why,
            _ => "",
        }
    }
}

fn forget_refusal(mut refusal: ResMut<Refusal>) {
    refusal.0 = None;
}

/// The server turned us away (`LobbyEvent::TurnedAway`), and why: shown instead of the
/// connection's trouble, and it isn't tried again by itself (`connect_again`).
#[derive(Resource, Default, Debug)]
pub struct TurnedAway(pub Option<String>);

/// The room to join (or make and start) as soon as we're welcomed, skipping the browser.
#[derive(Resource, Default, Clone, Debug)]
pub struct QuickJoin(pub Option<String>);

/// We asked to leave our room: once our fighter's gone, home rather than the room's lobby.
#[derive(Resource, Default, Debug)]
pub struct Leaving(pub bool);

/// The guest name we had last time, to ask for again.
#[derive(Resource, Default, Clone, Debug)]
struct StoredName(Option<String>);

pub struct RoomsNetPlugin {
    pub quick_join: Option<String>,
    pub guest_name: Option<String>,
}

impl Plugin for RoomsNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_state::<Screen>().add_computed_state::<Picking>();
        app.init_resource::<RoomList>().init_resource::<Leaderboards>().init_resource::<TextPrompt>().init_resource::<CurrentRoom>().init_resource::<CurrentMap>();
        app.init_resource::<Notice>().init_resource::<TurnedAway>().init_resource::<Leaving>().init_resource::<MapChangedAt>();
        app.init_resource::<Refusal>().add_systems(OnEnter(Screen::InGame), forget_refusal);
        app.insert_resource(KeptTake::kept());
        app.insert_resource(QuickJoin(self.quick_join.clone()));
        app.insert_resource(StoredName(self.guest_name.clone()));
        app.add_systems(Update, (say_hello, read_lobby_events, send_class_choice, enter_game, note_map_change).chain().in_set(LobbyNews));
    }
}

/// Asks the server for something about rooms.
pub fn request(sender: &mut MessageSender<RoomRequest>, request: RoomRequest) {
    sender.send::<Reliable>(request);
}

/// Out of our room, home.
pub fn leave_room(sender: &mut MessageSender<RoomRequest>, leaving: &mut Leaving) {
    leaving.0 = true;
    request(sender, RoomRequest::Leave);
}

/// Once connected (again after a reconnect): who we were last time, and the key to our place if
/// it's held for us.
fn say_hello(stored: Res<StoredName>, me: Option<Res<Me>>, client: Single<(&mut MessageSender<Hello>, Ref<Connected>), With<Client>>) {
    let (mut sender, connected) = client.into_inner();
    if connected.is_added() {
        sender.send::<Reliable>(Hello { guest_name: stored.0.clone(), rejoin: me.map(|me| me.rejoin) });
    }
}

#[allow(clippy::too_many_arguments)]
fn read_lobby_events(
    mut commands: Commands,
    mut client: Query<(&mut MessageReceiver<LobbyEvent>, &mut MessageSender<RoomRequest>), With<Client>>,
    quick_join: Res<QuickJoin>,
    (mut list, mut boards, mut prompt): (ResMut<RoomList>, ResMut<Leaderboards>, ResMut<TextPrompt>),
    mut room: ResMut<CurrentRoom>,
    mut current_map: ResMut<CurrentMap>,
    (mut notice, mut kept, mut turned_away): (ResMut<Notice>, ResMut<KeptTake>, ResMut<TurnedAway>),
    (time, mut refusal): (Res<Time>, ResMut<Refusal>),
    mut leaving: ResMut<Leaving>,
    screen: Res<State<Screen>>,
    mut next: ResMut<NextState<Screen>>,
) {
    let Ok((mut receiver, mut sender)) = client.single_mut() else { return };
    for event in receiver.receive() {
        match event {
            LobbyEvent::Welcome { guest_id, name, rejoin, resumed } => {
                info!(guest_id, name, resumed, "welcome");
                save_guest_name(&name);
                commands.insert_resource(Me { guest_id, name, rejoin });
                turned_away.0 = None;
                // Back in a held place, we're where we were. Otherwise we're new to the server
                // (our place wasn't held, or it's another run of it): in no room, whatever we
                // were in before the connection dropped.
                if !resumed {
                    if room.0.take().is_some() {
                        leaving.0 = false;
                        next.set(Screen::Home);
                    }
                    if let Some(name) = &quick_join.0 {
                        request(&mut sender, RoomRequest::QuickJoin(name.clone()));
                    }
                }
                if *screen.get() == Screen::Connecting {
                    next.set(Screen::Home);
                }
            }
            // Only news counts as a change, here and for the room below: the lobby's panel is
            // built anew, scrolled back to its top, each time one of these changes.
            LobbyEvent::RoomList(rooms) => {
                list.set_if_neq(RoomList(rooms));
            }
            LobbyEvent::HighScores(scores) => {
                boards.set_if_neq(Leaderboards(scores));
            }
            LobbyEvent::NameYourScore { .. } => prompt.asked(&event),
            LobbyEvent::Take(take) => kept.keep(take),
            LobbyEvent::Room(view) => {
                // Practice goes straight in: home until our fighter's there.
                if room.0.is_none() {
                    notice.0 = None;
                    if !view.practice && !view.solo {
                        next.set(Screen::Room);
                    }
                }
                current_map.set_if_neq(CurrentMap(view.map));
                room.set_if_neq(CurrentRoom(Some(view)));
            }
            LobbyEvent::Left(reason) => {
                room.0 = None;
                leaving.0 = false;
                notice.0 = match reason {
                    LeaveReason::Left => None,
                    LeaveReason::Afk => Some("You were idle too long and left the room".into()),
                };
                if *screen.get() != Screen::InGame {
                    next.set(Screen::Home);
                }
            }
            LobbyEvent::Refused(why) => {
                refusal.0 = Some((why.clone(), time.elapsed_secs()));
                notice.0 = Some(why);
            }
            LobbyEvent::TurnedAway(why) => {
                warn!(why, "turned away by the server");
                turned_away.0 = Some(why);
            }
        }
    }
}

/// Our class, to the server, which keeps it for whatever room we go into: when it's picked (at
/// home too, so practice and quick join go in as it), and once we're welcomed (again after a
/// reconnect). Not before: the server doesn't know us yet.
fn send_class_choice(
    chosen: Res<ChosenClass>,
    me: Option<Res<Me>>,
    mut sender: Single<&mut MessageSender<ChooseClass>, With<Client>>,
) {
    let Some(me) = me else { return };
    if let Some(class) = chosen.0
        && (chosen.is_changed() || me.is_changed())
    {
        sender.send::<Reliable>(ChooseClass(class));
    }
}

/// Into the arena once our fighter is there and we're playing it; out when it's gone, or when
/// we've stepped out to the room's lobby and left it standing (it stays in the match, and is
/// ours again when we go back in): to the room's lobby, or home from practice or once we've
/// left the room.
fn enter_game(
    screen: Res<State<Screen>>,
    mut next: ResMut<NextState<Screen>>,
    room: Res<CurrentRoom>,
    guest: Option<Res<Me>>,
    leaving: Res<Leaving>,
    me: Query<(), (With<PlayerId>, With<crate::Me>)>,
) {
    // As the room says: a fighter of ours alone doesn't tell the two apart.
    let playing = room.0.as_ref().zip(guest).is_some_and(|(room, guest)| room.member(guest.guest_id).is_some_and(|member| member.in_arena));
    match (screen.get(), me.is_empty() || !playing) {
        (Screen::Home | Screen::Room, false) => next.set(Screen::InGame),
        (Screen::InGame, true) => {
            let in_lobby = room.0.as_ref().is_some_and(|r| !r.practice) && !leaving.0;
            next.set(if in_lobby { Screen::Room } else { Screen::Home });
        }
        _ => {}
    }
}

/// The take of our practice play we were last handed (`LobbyEvent::Take`), for a bot to play back
/// (`RoomRequest::PlaceBot`). Ours alone: the browser keeps it (`localStorage`) across reloads.
#[derive(Resource, Default)]
pub struct KeptTake(pub Option<arena_shared::protocol::Take>);

const TAKE_KEY: &str = "arena.take";

impl KeptTake {
    /// The one the browser has kept, if it still reads.
    fn kept() -> KeptTake {
        KeptTake(load_setting(TAKE_KEY).and_then(|text| arena_shared::protocol::Take::from_text(&text)))
    }

    fn keep(&mut self, take: arena_shared::protocol::Take) {
        if let Some(text) = take.to_text() {
            save_setting(TAKE_KEY, &text);
        }
        self.0 = Some(take);
    }
}

/// The browser keeps our guest name (`localStorage`), to be called the same after a reload.
const GUEST_NAME_KEY: &str = "arena.guest";

pub fn load_guest_name() -> Option<String> {
    load_setting(GUEST_NAME_KEY)
}

fn save_guest_name(name: &str) {
    save_setting(GUEST_NAME_KEY, name);
}

/// Something the browser keeps for us (`localStorage`) across reloads. Nothing outside a browser.
pub fn load_setting(key: &str) -> Option<String> {
    #[cfg(target_family = "wasm")]
    {
        let storage = web_sys::window()?.local_storage().ok()??;
        storage.get_item(key).ok()?
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let _ = key;
        None
    }
}

pub fn save_setting(key: &str, value: &str) {
    #[cfg(target_family = "wasm")]
    if let Some(Ok(Some(storage))) = web_sys::window().map(|w| w.local_storage()) {
        let _ = storage.set_item(key, value);
    }
    #[cfg(not(target_family = "wasm"))]
    let _ = (key, value);
}
