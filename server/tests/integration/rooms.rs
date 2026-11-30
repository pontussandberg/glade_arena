//! Rooms end to end: guests creating, joining and leaving rooms, teams, rooms kept apart, and
//! idle members taken out.

use std::time::{Duration, Instant};

use arena_client::rooms::{CurrentRoom, Me, Notice, RoomList, TurnedAway};
use arena_server::rooms::{AddressLimit, AfkTimeout};
use arena_shared::map::MapId;
use arena_shared::protocol::*;
use arena_shared::rooms::*;
use bevy::prelude::*;
use lightyear::prelude::*;

use crate::common::*;

/// A server and some clients, stepped together.
struct Group {
    server: App,
    clients: Vec<App>,
}

impl Group {
    fn update(&mut self) {
        self.server.update();
        for client in &mut self.clients {
            client.update();
        }
        std::thread::sleep(Duration::from_millis(3));
    }

    fn until(&mut self, timeout: Duration, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let end = Instant::now() + timeout;
        while !done(self) {
            assert!(Instant::now() < end, "timed out waiting for: {what}");
            self.update();
        }
    }

    fn run(&mut self, duration: Duration) {
        let end = Instant::now() + duration;
        while Instant::now() < end {
            self.update();
        }
    }

    fn ask(&mut self, client: usize, request: RoomRequest) {
        let world = self.clients[client].world_mut();
        let mut sender = world.query_filtered::<&mut MessageSender<RoomRequest>, With<Client>>();
        sender.single_mut(world).expect("a client").send::<Reliable>(request);
    }

    fn room(&self, client: usize) -> Option<RoomView> {
        self.clients[client].world().resource::<CurrentRoom>().0.clone()
    }

    fn me(&self, client: usize) -> Option<Me> {
        self.clients[client].world().get_resource::<Me>().cloned()
    }

    fn rooms_listed(&self, client: usize) -> Vec<RoomSummary> {
        self.clients[client].world().resource::<RoomList>().0.clone()
    }
}

/// Guests that stay in the browser until told otherwise; ids 1, 2, ...
fn guests(port: u16, classes: &[&str], setup: impl FnOnce(&mut App)) -> Group {
    let server = start_server(port, setup);
    let clients = classes.iter().enumerate().map(|(n, class)| start_guest(n as u64 + 1, port, class)).collect();
    let mut g = Group { server, clients };
    g.until(Duration::from_secs(15), "everyone welcomed", |g| (0..g.clients.len()).all(|c| g.me(c).is_some()));
    g
}

fn pickups_on_server(server: &mut App) -> usize {
    server.world_mut().query::<&Pickup>().iter(server.world()).count()
}

#[test]
fn rooms_are_listed_joined_and_closed_with_the_leader_passed_on() {
    let mut g = guests(5870, &["revenant", "javelinist"], |_| {});
    g.ask(0, RoomRequest::Create { name: "  Friends \n".into(), mode: Mode::Ffa, map: MapId::default(), password: None });
    g.until(Duration::from_secs(5), "B sees the room listed", |g| g.rooms_listed(1).len() == 1);
    let listed = g.rooms_listed(1)[0].clone();
    assert_eq!(listed.name, "Friends");
    assert!(!listed.started);
    assert_eq!(pickups_on_server(&mut g.server), map().pickups.len());

    g.ask(1, RoomRequest::Join(listed.key, None));
    g.until(Duration::from_secs(5), "both in the room", |g| g.room(0).is_some_and(|r| r.members.len() == 2));
    let a = g.me(0).unwrap().guest_id;
    let b = g.me(1).unwrap().guest_id;
    assert_eq!(g.room(1).unwrap().leader, a);

    // Only the leader starts it.
    g.ask(1, RoomRequest::Start);
    g.until(Duration::from_secs(5), "B told it can't start", |g| g.clients[1].world().resource::<Notice>().0.is_some());
    assert!(!g.room(0).unwrap().started);

    // The leader leaves: B leads, A is back in the browser.
    g.ask(0, RoomRequest::Leave);
    // (Each hears it in its own time.)
    g.until(Duration::from_secs(5), "B leads, A out", |g| {
        g.room(1).is_some_and(|r| r.leader == b && r.members.len() == 1) && g.room(0).is_none()
    });

    // The last one leaves: the room is gone, its pickups too.
    g.ask(1, RoomRequest::Leave);
    g.until(Duration::from_secs(5), "the room is gone", |g| g.rooms_listed(0).is_empty() && g.room(1).is_none());
    g.run(Duration::from_millis(100));
    assert_eq!(pickups_on_server(&mut g.server), 0);
}

#[test]
fn rooms_are_kept_apart() {
    let mut g = guests(5871, &["revenant", "javelinist"], |_| {});
    g.ask(0, RoomRequest::QuickJoin("One".into()));
    g.ask(1, RoomRequest::QuickJoin("Two".into()));
    g.until(Duration::from_secs(10), "both fighting on the server", |g| {
        player::<Health>(&mut g.server, A).is_some() && player::<Health>(&mut g.server, B).is_some()
    });
    g.run(Duration::from_millis(1500));
    assert!(sees(&mut g.clients[0], A).is_some(), "A should see itself");
    assert!(sees(&mut g.clients[0], B).is_none(), "A sees B, in another room");
    assert!(sees(&mut g.clients[1], A).is_none(), "B sees A, in another room");
    let pickups_seen = |client: &mut App| client.world_mut().query::<&Pickup>().iter(client.world()).count();
    assert_eq!(pickups_seen(&mut g.clients[0]), map().pickups.len(), "A sees only its room's pickups");

    // Even standing in reach (a revenant's glaive lands out ahead of it), they can't hit each other.
    let spot = Vec2::new(-22.5, -6.5);
    place(&mut g.server, A, spot);
    place(&mut g.server, B, spot + Vec2::X * 2.3);
    g.run(Duration::from_millis(300));
    let full = server_player(&mut g.server, B).1;
    edit_input(&mut g.clients[0], |i| {
        i.aim = Vec2::X;
        i.fire = true;
    });
    g.run(Duration::from_millis(1500));
    assert_eq!(server_player(&mut g.server, B).1, full, "a swing hit someone in another room");
}

#[test]
fn allies_cant_hurt_each_other() {
    let mut g = guests(5872, &["revenant", "javelinist"], |_| {});
    g.ask(0, RoomRequest::Create { name: "Teams".into(), mode: Mode::Teams, map: MapId::default(), password: None });
    g.until(Duration::from_secs(5), "listed", |g| g.rooms_listed(1).len() == 1);
    let key = g.rooms_listed(1)[0].key;
    g.ask(1, RoomRequest::Join(key, None));
    g.until(Duration::from_secs(5), "B on the other team", |g| {
        g.room(0).is_some_and(|r| r.members.len() == 2 && r.on_team(TEAM_A) == 1 && r.on_team(TEAM_B) == 1)
    });
    // B joins A's team, and the leader starts.
    g.ask(1, RoomRequest::SetTeam(TEAM_A));
    g.until(Duration::from_secs(5), "both on team A", |g| g.room(0).is_some_and(|r| r.on_team(TEAM_A) == 2));
    // Not until B is ready.
    g.ask(0, RoomRequest::Start);
    g.until(Duration::from_secs(5), "A told B isn't ready", |g| g.clients[0].world().resource::<Notice>().0.as_deref() == Some("Not everyone is ready"));
    g.ask(1, RoomRequest::Ready(true));
    g.until(Duration::from_secs(5), "B ready", |g| g.room(0).is_some_and(|r| r.members.iter().all(|m| m.ready || m.guest_id == r.leader)));
    g.ask(0, RoomRequest::Start);
    g.until(Duration::from_secs(10), "both fighting", |g| {
        player::<Health>(&mut g.server, A).is_some() && player::<Health>(&mut g.server, B).is_some()
    });
    g.run(Duration::from_millis(1500));
    assert_eq!(player::<Team>(&mut g.clients[0], B), Some(Team(TEAM_A)), "A sees B on its team");

    let spot = Vec2::new(-22.5, -6.5);
    place(&mut g.server, A, spot);
    place(&mut g.server, B, spot + Vec2::X * 2.3);
    g.run(Duration::from_millis(300));
    let full = server_player(&mut g.server, B).1;
    edit_input(&mut g.clients[0], |i| {
        i.aim = Vec2::X;
        i.fire = true;
    });
    g.run(Duration::from_millis(1500));
    assert_eq!(server_player(&mut g.server, B).1, full, "an ally's swing hurt");

    // On the other side, the same swings land (clicking all along: clicks are dropped until the
    // last attack is done).
    g.ask(1, RoomRequest::SetTeam(TEAM_B));
    g.until(Duration::from_secs(3), "B hit once on the other team", |g| {
        edit_input(&mut g.clients[0], |i| (i.aim, i.fire) = (Vec2::X, true));
        server_player(&mut g.server, B).1 < full
    });
}

#[test]
fn idle_members_are_taken_out() {
    let mut g = guests(5873, &["javelinist"], |server| {
        server.insert_resource(AfkTimeout(Duration::from_secs(2)));
    });
    g.ask(0, RoomRequest::QuickJoin("Idle".into()));
    g.until(Duration::from_secs(10), "in the arena", |g| player::<Health>(&mut g.server, A).is_some() && g.room(0).is_some());
    g.until(Duration::from_secs(10), "taken out for idling", |g| g.room(0).is_none());
    assert!(player::<Health>(&mut g.server, A).is_none(), "the idle fighter is still in the arena");
    assert!(g.clients[0].world().resource::<Notice>().0.is_some(), "no word on why");
    g.run(Duration::from_millis(100));
    assert!(g.rooms_listed(0).is_empty(), "the empty room is still listed");
}

#[test]
fn practice_is_unlisted_and_fighters_step_out_to_the_lobby() {
    let mut g = guests(5874, &["revenant", "javelinist"], |_| {});
    g.ask(0, RoomRequest::Practice(MapId::default()));
    // (Its room reaches A's client a moment after its fighter is up on the server.)
    g.until(Duration::from_secs(10), "A practicing", |g| player::<Health>(&mut g.server, A).is_some() && g.room(0).is_some());
    assert!(g.room(0).unwrap().practice);
    g.run(Duration::from_millis(700));
    assert!(g.rooms_listed(1).is_empty(), "practice is listed");

    // B makes a lobby; A leaves practice and joins it, readies, and B starts: both in.
    g.ask(1, RoomRequest::Create { name: "Lobby".into(), mode: Mode::Ffa, map: MapId::default(), password: None });
    g.until(Duration::from_secs(5), "B in its lobby", |g| g.room(1).is_some());
    g.ask(0, RoomRequest::Leave);
    g.until(Duration::from_secs(5), "A home, the lobby listed", |g| g.room(0).is_none() && g.rooms_listed(0).len() == 1);
    assert!(player::<Health>(&mut g.server, A).is_none(), "A still practicing");
    let key = g.rooms_listed(0)[0].key;
    g.ask(0, RoomRequest::Join(key, None));
    g.until(Duration::from_secs(5), "A in the lobby", |g| g.room(1).is_some_and(|r| r.members.len() == 2));
    g.ask(0, RoomRequest::Ready(true));
    g.until(Duration::from_secs(5), "A ready", |g| g.room(1).is_some_and(|r| r.all_ready()));
    g.ask(1, RoomRequest::Start);
    g.until(Duration::from_secs(10), "both fighting", |g| player::<Health>(&mut g.server, A).is_some() && player::<Health>(&mut g.server, B).is_some());

    // Back to the lobby with the match on: still in the room, and the fighter left standing in
    // the arena, where it was, taking no orders.
    let fighter_of_a = |g: &mut Group| {
        let mut q = g.server.world_mut().query::<(Entity, &PlayerId)>();
        q.iter(g.server.world()).filter(|(_, id)| id.0 == peer(A)).map(|(fighter, _)| fighter).collect::<Vec<_>>()
    };
    let fighter = fighter_of_a(&mut g);
    g.ask(0, RoomRequest::LeaveArena);
    g.until(Duration::from_secs(5), "B sees A in the lobby", |g| {
        g.room(1).is_some_and(|r| r.members.len() == 2 && r.members.iter().filter(|m| m.in_arena).count() == 1)
    });
    assert!(g.room(0).is_some(), "A left the room");
    assert_eq!(fighter_of_a(&mut g), fighter, "A's fighter isn't standing where A left it");
    let stood = player::<Pos>(&mut g.server, A).unwrap();
    // Out, the client sends nothing (`send_commands`): one sent anyway is the server's to drop.
    let world = g.clients[0].world_mut();
    let mut sender = world.query_filtered::<&mut MessageSender<PlayerCommand>, With<Client>>();
    sender.single_mut(world).expect("a client").send::<Reliable>(PlayerCommand::Walk(Vec2::X, 0));
    let end = Instant::now() + Duration::from_millis(600);
    while Instant::now() < end {
        edit_input(&mut g.clients[0], |input| input.walk = Vec2::X);
        g.update();
    }
    assert!(player::<Pos>(&mut g.server, A).unwrap().0.distance(stood.0) < 0.05, "a fighter left standing took an order");

    // Back in: the same fighter, as it is, and theirs to walk again.
    g.ask(0, RoomRequest::EnterArena);
    g.until(Duration::from_secs(5), "A back in the arena", |g| g.room(1).is_some_and(|r| r.members.iter().filter(|m| m.in_arena).count() == 2));
    assert_eq!(fighter_of_a(&mut g), fighter, "A came back as another fighter");
    g.until(Duration::from_secs(5), "A's fighter walking again", |g| {
        edit_input(&mut g.clients[0], |input| input.walk = Vec2::X);
        player::<Pos>(&mut g.server, A).is_some_and(|pos| pos.0.distance(stood.0) > 0.5)
    });
}

/// A player cut off in a match with others keeps their place a while: their fighter stands where
/// it was, and is theirs again, as it is, when their client gets through again (it tries by
/// itself).
#[test]
fn a_player_cut_off_in_a_match_comes_back_to_their_place() {
    let mut g = guests(5905, &["revenant", "javelinist"], |_| {});
    g.ask(1, RoomRequest::Create { name: "Lobby".into(), mode: Mode::Ffa, map: MapId::default(), password: None });
    g.until(Duration::from_secs(5), "B in its lobby, listed", |g| g.room(1).is_some() && g.rooms_listed(0).len() == 1);
    let key = g.rooms_listed(0)[0].key;
    g.ask(0, RoomRequest::Join(key, None));
    g.until(Duration::from_secs(5), "A in the lobby", |g| g.room(1).is_some_and(|r| r.members.len() == 2));
    g.ask(0, RoomRequest::Ready(true));
    g.until(Duration::from_secs(5), "A ready", |g| g.room(1).is_some_and(|r| r.all_ready()));
    g.ask(1, RoomRequest::Start);
    g.until(Duration::from_secs(10), "both fighting", |g| player::<Health>(&mut g.server, A).is_some() && player::<Health>(&mut g.server, B).is_some());
    let fighters_of_a = |g: &mut Group| {
        let mut q = g.server.world_mut().query::<(Entity, &PlayerId)>();
        q.iter(g.server.world()).filter(|(_, id)| id.0 == peer(A)).map(|(fighter, _)| fighter).collect::<Vec<_>>()
    };
    let fighter = fighters_of_a(&mut g);
    assert_eq!(fighter.len(), 1);

    // A's connection goes.
    let client = {
        let world = g.clients[0].world_mut();
        world.query_filtered::<Entity, With<Client>>().single(world).expect("A's client")
    };
    g.clients[0].world_mut().trigger(Disconnect { entity: client });
    g.until(Duration::from_secs(5), "B sees A out of the arena, still a member", |g| {
        g.room(1).is_some_and(|r| r.members.len() == 2 && r.members.iter().filter(|m| m.in_arena).count() == 1)
    });
    assert_eq!(fighters_of_a(&mut g), fighter, "A's fighter isn't left standing");
    let stood = player::<Pos>(&mut g.server, A).unwrap();

    // And comes back by itself: the same fighter, theirs to walk again.
    g.until(Duration::from_secs(15), "A back in the arena", |g| g.room(1).is_some_and(|r| r.members.iter().filter(|m| m.in_arena).count() == 2));
    assert_eq!(fighters_of_a(&mut g), fighter, "A came back as another fighter");
    g.until(Duration::from_secs(10), "A's fighter walking again", |g| {
        edit_input(&mut g.clients[0], |input| input.walk = Vec2::X);
        player::<Pos>(&mut g.server, A).is_some_and(|pos| pos.0.distance(stood.0) > 0.5)
    });
}

/// A zombie of a match between players comes for one of them, as the waves' monsters do, and
/// claws at them.
#[test]
fn a_zombie_in_a_match_comes_for_us() {
    let mut g = guests(5857, &["revenant", "javelinist"], |_| {});
    g.ask(1, RoomRequest::Create { name: "Lobby".into(), mode: Mode::Ffa, map: MapId::default(), password: None });
    g.until(Duration::from_secs(5), "B in its lobby, listed", |g| g.room(1).is_some() && g.rooms_listed(0).len() == 1);
    let key = g.rooms_listed(0)[0].key;
    g.ask(0, RoomRequest::Join(key, None));
    g.until(Duration::from_secs(5), "A in the lobby", |g| g.room(1).is_some_and(|r| r.members.len() == 2));
    g.ask(0, RoomRequest::Ready(true));
    g.until(Duration::from_secs(5), "A ready", |g| g.room(1).is_some_and(|r| r.all_ready()));
    g.ask(1, RoomRequest::Start);
    g.until(Duration::from_secs(10), "both fighting", |g| player::<Health>(&mut g.server, A).is_some() && player::<Health>(&mut g.server, B).is_some());
    let map = g.room(0).expect("in the room").map.map();
    let zombie = |g: &mut Group| {
        let world = g.server.world_mut();
        world.query::<(&Team, &Pos)>().iter(world).find(|(t, _)| t.0 == ZOMBIES).map(|(_, pos)| pos.0)
    };
    // The first rises a while into the match, at a start away from everyone.
    g.until(Duration::from_secs(20), "a zombie risen", |g| zombie(g).is_some());
    g.run(Duration::from_millis(500));
    let risen = zombie(&mut g).expect("the zombie gone");
    // A in the open a few steps from it, so it needn't cross the map.
    let near = (0..16)
        .map(|n| risen + Vec2::from_angle(n as f32 * std::f32::consts::TAU / 16.0) * 6.0)
        .find(|spot| map.walkable_at(*spot) && map.line_walkable(risen, *spot))
        .expect("open ground by the zombie");
    let health = |g: &mut Group| (server_player(&mut g.server, A).1, server_player(&mut g.server, B).1);
    let full = health(&mut g);
    g.until(Duration::from_secs(15), "the zombie clawing one of us", |g| {
        place(&mut g.server, A, near);
        let now = health(g);
        now.0 < full.0 || now.1 < full.1
    });
}

/// A lobby's match, once started, takes no one new: not from the list, and not by quick-joining
/// its name either, which makes a room of one's own instead.
#[test]
fn a_started_lobbys_match_isnt_quick_joined() {
    let mut g = guests(5910, &["revenant", "javelinist", "revenant"], |_| {});
    g.ask(1, RoomRequest::Create { name: "Brawl".into(), mode: Mode::Ffa, map: MapId::default(), password: None });
    g.until(Duration::from_secs(5), "B in its lobby, listed", |g| g.room(1).is_some() && g.rooms_listed(0).len() == 1);
    let key = g.rooms_listed(0)[0].key;
    g.ask(0, RoomRequest::Join(key, None));
    g.until(Duration::from_secs(5), "A in the lobby", |g| g.room(1).is_some_and(|r| r.members.len() == 2));
    g.ask(0, RoomRequest::Ready(true));
    g.until(Duration::from_secs(5), "A ready", |g| g.room(1).is_some_and(|r| r.all_ready()));
    g.ask(1, RoomRequest::Start);
    g.until(Duration::from_secs(10), "the match on", |g| g.room(1).is_some_and(|r| r.started));
    g.ask(2, RoomRequest::QuickJoin("Brawl".into()));
    g.until(Duration::from_secs(5), "C in a room", |g| g.room(2).is_some());
    assert_eq!(g.room(2).unwrap().members.len(), 1, "C was let into the started match");
    assert_eq!(g.room(1).unwrap().members.len(), 2);
}

/// A quick-joined run, started from the off, can't be joined from the list: it shows in progress
/// and a join is turned down. Quick-joining it by name works until its first wave comes; after
/// that it makes a fresh one.
#[test]
fn a_run_under_way_cant_be_joined() {
    let mut g = guests(5885, &["revenant", "javelinist"], |_| {});
    g.ask(0, RoomRequest::QuickJoin("Waves".into()));
    g.until(Duration::from_secs(10), "A in the run", |g| g.room(0).is_some_and(|r| r.run.is_some()));
    let key = g.room(0).unwrap().key;
    g.until(Duration::from_secs(5), "B sees it in progress", |g| g.rooms_listed(1).iter().any(|r| r.key == key && r.started));
    g.ask(1, RoomRequest::Join(key, None));
    g.until(Duration::from_secs(3), "B turned away", |g| {
        g.clients[1].world().resource::<Notice>().0.as_deref().is_some_and(|n| n.contains("has started"))
    });
    assert!(g.room(1).is_none(), "B got into a started run");
    g.ask(0, RoomRequest::Ready(true));
    g.until(Duration::from_secs(10), "the first wave", |g| g.room(0).and_then(|r| r.run).is_some_and(|run| run.phase == Phase::Fight));
    g.ask(1, RoomRequest::QuickJoin("Waves".into()));
    g.until(Duration::from_secs(5), "B in a run of their own", |g| g.room(1).is_some_and(|r| r.key != key));
}

/// A lobby with a password: no way in without it, in with it; never quick-joined.
#[test]
fn a_password_keeps_a_lobby_to_those_who_know_it() {
    let mut g = guests(5901, &["revenant", "javelinist"], |_| {});
    g.ask(0, RoomRequest::Create { name: "Secret".into(), mode: Mode::Ffa, map: MapId::default(), password: Some(" hush ".into()) });
    g.until(Duration::from_secs(5), "B sees it listed, locked", |g| g.rooms_listed(1).first().is_some_and(|r| r.locked));
    let key = g.rooms_listed(1)[0].key;
    g.ask(1, RoomRequest::Join(key, None));
    g.until(Duration::from_secs(5), "B refused", |g| g.clients[1].world().resource::<Notice>().0.as_deref() == Some("Wrong password"));
    g.ask(1, RoomRequest::Join(key, Some("wrong".into())));
    g.run(Duration::from_millis(300));
    assert!(g.room(1).is_none(), "in with the wrong password");
    g.ask(1, RoomRequest::Join(key, Some("hush".into())));
    g.until(Duration::from_secs(5), "B in", |g| g.room(0).is_some_and(|r| r.members.len() == 2));
}

/// A request sent twice at once still leaves one fighter, in the room its player is in: the
/// second is handled before the first's fighter is in the world.
#[test]
fn a_request_sent_twice_at_once_fields_one_fighter() {
    let mut g = guests(5903, &["revenant", "javelinist"], |_| {});
    g.ask(0, RoomRequest::PlaySolo);
    g.ask(0, RoomRequest::PlaySolo);
    g.until(Duration::from_secs(10), "A in the arena", |g| player::<Health>(&mut g.server, A).is_some() && g.room(0).is_some_and(|r| r.run.is_some()));
    g.run(Duration::from_millis(500));
    let fighters = |g: &mut Group| {
        let mut q = g.server.world_mut().query::<(&PlayerId, &arena_server::rooms::InRoom)>();
        q.iter(g.server.world()).filter(|(id, _)| id.0 == peer(A)).map(|(_, room)| room.key).collect::<Vec<_>>()
    };
    let theirs = fighters(&mut g);
    assert_eq!(theirs.len(), 1, "one fighter for A: {theirs:?}");
    // And it's the one its player walks: an order reaches it.
    let before = player::<Pos>(&mut g.server, A).unwrap();
    g.until(Duration::from_secs(5), "A's fighter walking", |g| {
        edit_input(&mut g.clients[0], |input| input.walk = Vec2::X);
        player::<Pos>(&mut g.server, A).is_some_and(|pos| pos.0.distance(before.0) > 0.5)
    });

    // The same in practice, entering the arena twice.
    g.ask(0, RoomRequest::Practice(MapId::default()));
    g.ask(0, RoomRequest::Practice(MapId::default()));
    g.until(Duration::from_secs(10), "A practicing", |g| g.room(0).is_some_and(|r| r.practice) && player::<Health>(&mut g.server, A).is_some());
    g.run(Duration::from_millis(500));
    let theirs = fighters(&mut g);
    assert_eq!(theirs.len(), 1, "one fighter for A in practice: {theirs:?}");
}

/// Playing solo: a run against the waves of one's own, straight into its arena, never listed.
#[test]
fn playing_solo_is_a_run_of_ones_own() {
    let mut g = guests(5902, &["revenant", "javelinist"], |_| {});
    g.ask(0, RoomRequest::PlaySolo);
    g.until(Duration::from_secs(10), "A in the arena", |g| player::<Health>(&mut g.server, A).is_some() && g.room(0).is_some_and(|r| r.run.is_some()));
    let view = g.room(0).unwrap();
    assert!(view.solo && view.started && view.mode == Mode::Waves && view.run.is_some());
    g.run(Duration::from_millis(700));
    assert!(g.rooms_listed(1).is_empty(), "a solo run is listed");
}

/// One connection more than an address may have is turned away: its client is told why, and
/// doesn't keep trying by itself; those already there stay.
#[test]
fn one_too_many_from_an_address_is_told_why() {
    let mut g = guests(5912, &["revenant"], |server| {
        server.insert_resource(AddressLimit { most: 1, own_too: true });
    });
    g.clients.push(start_guest(2, 5912, "javelinist"));
    g.until(Duration::from_secs(15), "B told why it's turned away", |g| g.clients[1].world().resource::<TurnedAway>().0.is_some());
    assert!(g.clients[1].world().resource::<TurnedAway>().0.as_deref().unwrap().contains("your network"));
    assert!(g.me(1).is_none(), "one turned away was welcomed");
    let cut_off = |g: &mut Group| {
        let world = g.clients[1].world_mut();
        world.query_filtered::<(Has<Disconnected>, Has<Connecting>), With<Client>>().single(world).expect("B's client")
    };
    g.until(Duration::from_secs(10), "B's connection closed", |g| cut_off(g).0);
    // Longer than a client cut off waits before trying again: this one doesn't.
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        g.update();
        assert_eq!(cut_off(&mut g), (true, false), "one turned away tried again");
    }
    let world = g.server.world_mut();
    assert_eq!(world.query_filtered::<(), (With<lightyear::prelude::server::ClientOf>, With<Connected>)>().iter(world).count(), 1, "A's connection didn't stay, alone");
    // And A is a guest as before: a room of its own is made for the asking.
    g.ask(0, RoomRequest::PlaySolo);
    g.until(Duration::from_secs(10), "A in a run", |g| g.room(0).is_some());
}

/// A place held for a dropped player lasts no longer than the match: once the lost run has the
/// room back in its lobby the place is given up, and whoever's left starts again without them.
#[test]
fn a_held_place_is_given_up_back_in_the_lobby() {
    let mut g = guests(5913, &["revenant", "javelinist"], |_| {});
    g.ask(0, RoomRequest::Create { name: "Waves".into(), mode: Mode::Waves, map: MapId::Hold, password: None });
    g.until(Duration::from_secs(5), "A in its lobby, listed", |g| g.room(0).is_some() && g.rooms_listed(1).len() == 1);
    let key = g.rooms_listed(1)[0].key;
    g.ask(1, RoomRequest::Join(key, None));
    g.until(Duration::from_secs(5), "B in the lobby", |g| g.room(0).is_some_and(|r| r.members.len() == 2));
    g.ask(1, RoomRequest::Ready(true));
    g.until(Duration::from_secs(5), "B ready", |g| g.room(0).is_some_and(|r| r.all_ready()));
    g.ask(0, RoomRequest::Start);
    g.until(Duration::from_secs(10), "both fighting", |g| player::<Health>(&mut g.server, A).is_some() && player::<Health>(&mut g.server, B).is_some());

    // B's connection goes quiet, for good: the server finds it gone and holds B's place.
    let _gone = g.clients.pop();
    g.until(Duration::from_secs(15), "A sees B out of the arena, still a member", |g| {
        g.room(0).is_some_and(|r| r.members.len() == 2 && r.members.iter().filter(|m| m.in_arena).count() == 1)
    });

    // The wave comes for A alone, and both fighters fall to the first monsters out: the run is lost.
    g.ask(0, RoomRequest::Ready(true));
    let mut met = false;
    g.until(Duration::from_secs(90), "the run lost", |g| {
        let world = g.server.world_mut();
        let monster = world.query::<(&Team, &Pos)>().iter(world).find(|(team, _)| team.0 == ZOMBIES).map(|(_, pos)| pos.0);
        for (id, mut health, mut pos) in world.query::<(&PlayerId, &mut Health, &mut Pos)>().iter_mut(world) {
            if id.0 != peer(A) && id.0 != peer(B) {
                continue;
            }
            if health.0 > 1 {
                health.0 = 1;
            }
            if let Some(monster) = monster.filter(|_| !met) {
                pos.0 = monster;
            }
        }
        met |= monster.is_some();
        g.room(0).and_then(|r| r.run).is_some_and(|run| matches!(run.phase, Phase::Over { .. }))
    });
    assert_eq!(g.room(0).unwrap().members.len(), 2, "B's place wasn't held through the match");

    // Back in the lobby: B's place is gone with the match, and A starts again alone.
    g.until(Duration::from_secs(15), "back in the lobby", |g| g.room(0).is_some_and(|r| !r.started));
    assert_eq!(g.room(0).unwrap().members.len(), 1, "a place is still held in the lobby");
    g.ask(0, RoomRequest::Start);
    g.until(Duration::from_secs(10), "A in a new run", |g| g.room(0).is_some_and(|r| r.started && r.run.is_some()));
    assert!(g.clients[0].world().resource::<Notice>().0.is_none(), "the start was turned down: {:?}", g.clients[0].world().resource::<Notice>().0);
}

/// Ready for a wave goes with its player out of the arena, stepped out to the lobby or dropped:
/// not shown where they can't take it back, nor brought back in to bring the wave on.
#[test]
fn a_ready_goes_with_its_player_out_of_the_arena() {
    let mut g = guests(5917, &["revenant", "javelinist"], |_| {});
    g.ask(0, RoomRequest::Create { name: "Waves".into(), mode: Mode::Waves, map: MapId::Hold, password: None });
    g.until(Duration::from_secs(5), "A in its lobby, listed", |g| g.room(0).is_some() && g.rooms_listed(1).len() == 1);
    let key = g.rooms_listed(1)[0].key;
    g.ask(1, RoomRequest::Join(key, None));
    g.until(Duration::from_secs(5), "B in the lobby", |g| g.room(0).is_some_and(|r| r.members.len() == 2));
    g.ask(1, RoomRequest::Ready(true));
    g.until(Duration::from_secs(5), "B ready", |g| g.room(0).is_some_and(|r| r.all_ready()));
    g.ask(0, RoomRequest::Start);
    g.until(Duration::from_secs(10), "both fighting", |g| player::<Health>(&mut g.server, A).is_some() && player::<Health>(&mut g.server, B).is_some());
    let ready = |g: &Group| g.room(0).and_then(|r| r.run).map(|run| run.ready.len());
    let in_arena = |g: &Group| g.room(0).map_or(0, |r| r.members.iter().filter(|m| m.in_arena).count());

    // Out to the lobby and back: the ready said before is gone.
    g.ask(1, RoomRequest::Ready(true));
    g.until(Duration::from_secs(5), "A sees B ready", |g| ready(g) == Some(1));
    g.ask(1, RoomRequest::LeaveArena);
    g.until(Duration::from_secs(5), "B out, its ready gone", |g| in_arena(g) == 1 && ready(g) == Some(0));
    g.ask(1, RoomRequest::EnterArena);
    g.until(Duration::from_secs(5), "B back in", |g| in_arena(g) == 2);
    assert_eq!(ready(&g), Some(0), "B's ready came back in with it");

    // Dropped, its place held: the ready goes too, still in the shop.
    g.ask(1, RoomRequest::Ready(true));
    g.until(Duration::from_secs(5), "A sees B ready again", |g| ready(g) == Some(1));
    let _gone = g.clients.pop();
    g.until(Duration::from_secs(15), "B dropped, its ready gone", |g| in_arena(g) == 1 && ready(g) == Some(0));
    assert_eq!(g.room(0).unwrap().members.len(), 2, "B's place wasn't held");
    assert!(g.room(0).and_then(|r| r.run).is_some_and(|run| matches!(run.phase, Phase::Shop { .. })), "the shop closed before B dropped");
}
