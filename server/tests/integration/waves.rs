//! The waves mode end to end: a party's run opening at the shop, buying from the merchant, a wave
//! coming once everyone's ready, the bot fighting it off, and the next one coming with the shop
//! open in between. And a long run (ignored: `cargo test -p arena-server --test integration
//! long_run -- --ignored --nocapture`) that plays wave after wave with a bot that shops, printing
//! how each goes, for tuning.

use std::time::{Duration, Instant};

use arena_client::ChosenClass;
use arena_client::bot::BotPlugin;
use arena_client::rooms::{CurrentRoom, Me as Guest};
use arena_shared::items::{Item, Satchel};
use arena_shared::map::MapId;
use arena_shared::protocol::*;
use arena_shared::rooms::*;
use bevy::prelude::*;
use lightyear::prelude::*;

use crate::common::*;

/// A server and one guest, stepped together.
struct Party {
    server: App,
    client: App,
}

impl Party {
    fn new(port: u16, class: &str, bot: bool) -> Party {
        let server = start_server(port, |_| {});
        let client = start_guest_with(1, port, class, |client| {
            if bot {
                client.add_plugins(BotPlugin { stand: false });
            }
        });
        let mut party = Party { server, client };
        party.until(Duration::from_secs(15), "welcomed", |p| p.client.world().get_resource::<Guest>().is_some());
        party
    }

    fn update(&mut self) {
        self.server.update();
        self.client.update();
        std::thread::sleep(Duration::from_millis(2));
    }

    fn until(&mut self, timeout: Duration, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let end = Instant::now() + timeout;
        while !done(self) {
            assert!(Instant::now() < end, "timed out waiting for: {what}");
            self.update();
        }
    }

    fn ask(&mut self, request: RoomRequest) {
        let world = self.client.world_mut();
        let mut sender = world.query_filtered::<&mut MessageSender<RoomRequest>, With<Client>>();
        sender.single_mut(world).expect("a client").send::<Reliable>(request);
    }

    fn room(&self) -> Option<RoomView> {
        self.client.world().resource::<CurrentRoom>().0.clone()
    }

    fn run(&self) -> Option<RunView> {
        self.room().and_then(|room| room.run)
    }

    fn satchel(&mut self) -> Option<Satchel> {
        player::<Satchel>(&mut self.client, 1)
    }

    /// Monsters the client sees, alive.
    fn monsters(&mut self) -> usize {
        let world = self.client.world_mut();
        let mut q = world.query::<(&Team, &Health)>();
        q.iter(world).filter(|(team, health)| team.0 == ZOMBIES && health.alive()).count()
    }

    /// Into a fresh waves room, started, in the arena.
    fn start_run(&mut self) {
        self.ask(RoomRequest::Create { name: "Waves".into(), mode: Mode::Waves, map: MapId::Crossing, password: None });
        self.until(Duration::from_secs(5), "in the room", |p| p.room().is_some());
        let room = self.room().unwrap();
        assert_eq!((room.mode, room.map), (Mode::Waves, Mode::Waves.maps()[0]), "a map that isn't one of the waves' gives way to their first");
        self.ask(RoomRequest::Start);
        self.until(Duration::from_secs(10), "in the arena with gold", |p| p.satchel().is_some_and(|s| s.gold > 0));
    }

    /// Our fighter, by the merchant, on the side they face (their counter's behind them).
    fn to_the_shop(&mut self) {
        let map = self.room().unwrap().map.map();
        let spot = map.shop.unwrap() + map.shop_faces * 1.5;
        for _ in 0..5 {
            place(&mut self.server, 1, spot);
            self.update();
        }
    }
}

#[test]
fn a_run_opens_at_the_shop_and_waves_come_and_go() {
    // The bot stands still with no monsters about, and fights them once they come.
    let mut p = Party::new(5860, "javelinist", true);
    p.start_run();
    let run = p.run().expect("a run");
    assert_eq!(run.wave, 1);
    assert!(matches!(run.phase, Phase::Shop { .. }), "it opens with the shop: {:?}", run.phase);
    // Shopping: only by the merchant.
    p.ask(RoomRequest::Buy(Item::StormCoil));
    p.until(Duration::from_secs(3), "refused away from the merchant", |p| {
        p.client.world().resource::<arena_client::rooms::Notice>().0.as_deref() == Some("Walk up to the merchant to trade")
    });
    p.to_the_shop();
    let gold = p.satchel().unwrap().gold;
    p.ask(RoomRequest::Buy(Item::StormCoil));
    p.until(Duration::from_secs(3), "bought", |p| p.satchel().is_some_and(|s| s.level(Item::StormCoil) == 1));
    assert_eq!(p.satchel().unwrap().gold, gold - Item::StormCoil.cost(0));
    // Another class's item, never.
    p.ask(RoomRequest::Buy(Item::GravecallerRift));
    p.until(Duration::from_secs(3), "refused another class's", |p| {
        p.client.world().resource::<arena_client::rooms::Notice>().0.as_deref() == Some("Not for your class")
    });
    // Ready: the wave comes, and monsters with it.
    p.ask(RoomRequest::Ready(true));
    p.until(Duration::from_secs(8), "the wave comes", |p| p.run().is_some_and(|r| r.phase == Phase::Fight));
    p.until(Duration::from_secs(15), "monsters come out", |p| p.monsters() > 0);
    // The bot fights it off (and the shop opens again, the next wave coming).
    p.until(Duration::from_secs(120), "the first wave cleared", |p| p.run().is_some_and(|r| r.wave == 2 && matches!(r.phase, Phase::Shop { .. })));
    assert!(p.satchel().unwrap().gold > gold - Item::StormCoil.cost(0), "clearing a wave pays");
}

/// A bot plays on and on, buying what it can between waves, until the party falls (or wave 30):
/// how long each wave takes, the bot's health and gold after it, and what it carries.
#[test]
#[ignore]
fn long_run() {
    let class = std::env::var("ARENA_CLASS").unwrap_or("revenant".into());
    // `ARENA_PORT` to run several at once.
    let port = std::env::var("ARENA_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5861);
    let mut p = Party::new(port, &class, true);
    // `ARENA_FROM_WAVE` starts the run at a later wave.
    match std::env::var("ARENA_FROM_WAVE").ok().and_then(|w| w.parse::<u32>().ok()) {
        Some(wave) => {
            p.ask(RoomRequest::QuickJoin(format!("Waves {wave}")));
            p.until(Duration::from_secs(10), "in the run", |p| p.satchel().is_some_and(|s| s.gold > 0));
        }
        None => p.start_run(),
    }
    let mut reported = Instant::now();
    let wishlist = [Item::StormCoil, Item::EmberHeart, Item::Bloodfang, Item::WispLantern, Item::ThunderCrown, Item::BrambleMantle];
    let mut wave_started = Instant::now();
    let mut last_wave = 0;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(60 * 30) {
        p.update();
        let Some(run) = p.run() else { continue };
        if let Phase::Over { reached } = run.phase {
            println!("fell on wave {reached} after {:.0}s", started.elapsed().as_secs_f32());
            return;
        }
        if run.wave >= 30 {
            println!("reached wave 30 after {:.0}s", started.elapsed().as_secs_f32());
            return;
        }
        // A wave dragging on: who's left, and where.
        if run.phase == Phase::Fight && wave_started.elapsed() > Duration::from_secs(60) && reported.elapsed() > Duration::from_secs(30) {
            reported = Instant::now();
            let me = server_player(&mut p.server, 1).0;
            let world = p.server.world_mut();
            let mut q = world.query::<(&ClassId, &Team, &Pos, &Health)>();
            let left: Vec<String> = q
                .iter(world)
                .filter(|(_, team, _, health)| team.0 == ZOMBIES && health.alive())
                .map(|(class, _, pos, health)| format!("{} at {:.0},{:.0} ({})", class.def().name, pos.x, pos.y, health.0))
                .collect();
            println!("wave {} dragging ({:.0}s), me at {:.0},{:.0}: {left:?}", run.wave, wave_started.elapsed().as_secs_f32(), me.x, me.y);
        }
        if run.wave != last_wave && matches!(run.phase, Phase::Shop { .. }) {
            let health = player::<Health>(&mut p.client, 1).map_or(0, |h| h.0);
            let satchel = p.satchel().unwrap_or_default();
            println!(
                "wave {:2} cleared in {:5.1}s, health {health}, gold {}, items {:?}",
                last_wave,
                wave_started.elapsed().as_secs_f32(),
                satchel.gold,
                satchel.items().collect::<Vec<_>>()
            );
            last_wave = run.wave;
            // Shop: whatever's affordable on the wishlist, raising what's carried.
            p.to_the_shop();
            for _ in 0..3 {
                for item in wishlist {
                    p.ask(RoomRequest::Buy(item));
                }
                for _ in 0..20 {
                    p.update();
                }
            }
            p.ask(RoomRequest::Ready(true));
            p.until(Duration::from_secs(10), "the wave", |p| p.run().is_some_and(|r| r.phase == Phase::Fight || matches!(r.phase, Phase::Over { .. })));
            wave_started = Instant::now();
        }
    }
}

/// Two bots in one run, late enough that someone goes down: the other picks them up (stands over
/// them), and they're back in the same wave. Ignored: it plays real waves until that happens.
#[test]
#[ignore]
fn coop_picks_the_fallen_up() {
    let port = 5864;
    let mut server = start_server(port, |_| {});
    let mut clients: Vec<App> = (1..=2).map(|id| start_guest_with(id, port, "revenant", |c| { c.add_plugins(BotPlugin { stand: false }); })).collect();
    let step = |server: &mut App, clients: &mut Vec<App>| {
        server.update();
        for c in clients.iter_mut() {
            c.update();
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let end = Instant::now() + Duration::from_secs(30);
    while clients.iter().any(|c| c.world().get_resource::<Guest>().is_none()) {
        assert!(Instant::now() < end, "welcomed");
        step(&mut server, &mut clients);
    }
    let join = |clients: &mut Vec<App>| {
        for c in clients.iter_mut() {
            let world = c.world_mut();
            let mut sender = world.query_filtered::<&mut MessageSender<RoomRequest>, With<Client>>();
            sender.single_mut(world).unwrap().send::<Reliable>(RoomRequest::QuickJoin("Waves 8".into()));
        }
    };
    join(&mut clients);
    // Someone goes down, and is back up while the same wave's on (a lost run is played again).
    let mut downed: Vec<(Entity, u32)> = Vec::new();
    let end = Instant::now() + Duration::from_secs(900);
    loop {
        assert!(Instant::now() < end, "no one was picked up");
        step(&mut server, &mut clients);
        let run = clients[0].world().resource::<CurrentRoom>().0.as_ref().and_then(|r| r.run.clone().filter(|_| r.started));
        let Some(run) = run else { continue };
        // A lost run's room stays until each leaves: into a new one.
        if matches!(run.phase, Phase::Over { .. }) {
            join(&mut clients);
            continue;
        }
        if run.phase != Phase::Fight {
            continue;
        }
        let world = server.world_mut();
        let now_down: Vec<Entity> = world.query_filtered::<Entity, With<Downed>>().iter(world).collect();
        for entity in &now_down {
            if !downed.iter().any(|(e, _)| e == entity) {
                downed.push((*entity, run.wave));
            }
        }
        let mut alive = world.query::<&Health>();
        let picked_up = downed.iter().any(|&(e, wave)| wave == run.wave && !now_down.contains(&e) && alive.get(world, e).is_ok_and(|h| h.alive()));
        if picked_up {
            break;
        }
        downed.retain(|&(_, wave)| wave == run.wave);
    }
}

/// A Jav's javelin ends in the first monster it hits (the one behind goes untouched), and the
/// hit knocks it back; with an Impaler bought, it runs on through the line, hitting both.
#[test]
fn javelins_stick_in_the_first_monster_until_an_impaler_sends_them_through() {
    let mut p = Party::new(5865, "javelinist", false);
    p.ask(RoomRequest::QuickJoin("Waves 3".into()));
    p.until(Duration::from_secs(10), "in the run", |p| p.satchel().is_some_and(|s| s.gold > 0));
    p.ask(RoomRequest::Ready(true));
    p.until(Duration::from_secs(40), "two monsters about", |p| {
        let world = p.server.world_mut();
        world.query::<(&Team, &Health)>().iter(world).filter(|(t, h)| t.0 == ZOMBIES && h.alive()).count() >= 2
    });
    // Out in the open east of the camp, two monsters in a row ahead of us, held still, the
    // rest of the wave held far off, out of the javelin's way.
    let me = Vec2::new(10.5, 0.5);
    let world = p.server.world_mut();
    let monsters: Vec<Entity> = world.query::<(Entity, &Team, &Health)>().iter(world).filter(|(_, t, h)| t.0 == ZOMBIES && h.alive()).map(|(e, ..)| e).take(2).collect();
    let spots = [me + Vec2::new(3.0, 0.0), me + Vec2::new(5.0, 0.0)];
    let hold = |p: &mut Party| {
        let world = p.server.world_mut();
        let others: Vec<Entity> = world.query::<(Entity, &Team, &Health)>().iter(world).filter(|(e, t, h)| t.0 == ZOMBIES && h.alive() && !monsters.contains(e)).map(|(e, ..)| e).collect();
        for other in others {
            world.entity_mut(other).get_mut::<Pos>().unwrap().0 = Vec2::new(-52.0, 35.0);
        }
        for (monster, spot) in monsters.iter().zip(spots) {
            let mut m = world.entity_mut(*monster);
            m.get_mut::<Pos>().unwrap().0 = spot;
            // Frozen to the spot: they don't walk, but a knockback still moves them.
            m.get_mut::<Chilled>().unwrap().rooted = Span { from: 0, until: u32::MAX };
        }
        place(&mut p.server, 1, me);
    };
    // Kept on the ground while javelins fly: a pouncer leaping in place would let them pass
    // under its feet.
    let pin = |p: &mut Party| {
        let world = p.server.world_mut();
        for monster in &monsters {
            if let Ok(mut m) = world.get_entity_mut(*monster)
                && let Some(mut motion) = m.get_mut::<Motion>()
            {
                *motion = Motion::default();
            }
        }
    };
    for _ in 0..30 {
        hold(&mut p);
        p.update();
    }
    let health = |p: &mut Party| [monsters[0], monsters[1]].map(|m| p.server.world().get::<Health>(m).map_or(0, |h| h.0));
    // Without the item, the javelin ends in the first: the one right behind it goes untouched.
    let before = health(&mut p);
    p.until(Duration::from_secs(5), "the first hit", |p| {
        pin(p);
        // Fire is a click the server uses up: keep clicking until the throw goes off.
        set_input(&mut p.client, PlayerInput { aim: Vec2::X, fire: true, ..default() });
        health(p)[0] < before[0]
    });
    set_input(&mut p.client, PlayerInput::default());
    // The knockback takes a few ticks to slide out (and any javelin still in the air lands).
    for _ in 0..20 {
        pin(&mut p);
        p.update();
    }
    assert_eq!(health(&mut p)[1], before[1], "the second was hit through the first");
    let pushed = p.server.world().get::<Pos>(monsters[0]).unwrap().0;
    assert!(pushed.x > spots[0].x + 0.1, "the first wasn't knocked back: {pushed}");
    // With an Impaler (the shop trades mid-fight, up close), one javelin runs through both.
    let shop = p.room().expect("in a room").map.map().shop.expect("the waves map has a shop");
    for _ in 0..5 {
        place(&mut p.server, 1, shop + Vec2::new(0.0, -1.5));
        p.update();
    }
    p.ask(RoomRequest::Buy(Item::Impaler));
    p.until(Duration::from_secs(3), "the Impaler bought", |p| p.satchel().is_some_and(|s| s.level(Item::Impaler) == 1));
    for _ in 0..30 {
        hold(&mut p);
        p.update();
    }
    let before = health(&mut p);
    // Both hit by ONE javelin: each drop's tick is noted, and they must fall together -- two
    // javelins landing one after the other would be ticks apart.
    let (mut first_at, mut second_at): (Option<u32>, Option<u32>) = (None, None);
    p.until(Duration::from_secs(5), "both hit by one javelin", |p| {
        pin(p);
        set_input(&mut p.client, PlayerInput { aim: Vec2::X, fire: true, ..default() });
        let tick = p.server.world().resource::<LocalTimeline>().tick().0;
        let now = health(p);
        if first_at.is_none() && now[0] < before[0] {
            first_at = Some(tick);
        }
        if second_at.is_none() && now[1] < before[1] {
            second_at = Some(tick);
        }
        first_at.is_some() && second_at.is_some()
    });
    let (a, b) = (first_at.unwrap(), second_at.unwrap());
    assert!(a.abs_diff(b) <= 1, "the two were hit {} ticks apart: by different javelins, not pierced by one", a.abs_diff(b));
}

/// A Frost Mage's frostbolt shatters on the monster it hits: the one beside it is hit too.
#[test]
fn frostbolts_shatter_over_those_round_their_mark() {
    let mut p = Party::new(5866, "frost_mage", false);
    p.ask(RoomRequest::QuickJoin("Waves 3".into()));
    p.until(Duration::from_secs(10), "in the run", |p| p.satchel().is_some_and(|s| s.gold > 0));
    p.ask(RoomRequest::Ready(true));
    p.until(Duration::from_secs(40), "two monsters about", |p| {
        let world = p.server.world_mut();
        world.query::<(&Team, &Health)>().iter(world).filter(|(t, h)| t.0 == ZOMBIES && h.alive()).count() >= 2
    });
    // Out in the open east of the camp: one monster straight ahead, one beside it, out of the
    // bolt's way; both held still and on the ground (a pouncer leaping in place would let the
    // bolt pass under its feet), the rest of the wave held far off, out of the bolt's way.
    let me = Vec2::new(10.5, 0.5);
    let world = p.server.world_mut();
    let monsters: Vec<Entity> = world.query::<(Entity, &Team, &Health)>().iter(world).filter(|(_, t, h)| t.0 == ZOMBIES && h.alive()).map(|(e, ..)| e).take(2).collect();
    let spots = [me + Vec2::new(4.0, 0.0), me + Vec2::new(4.3, 1.3)];
    let hold = |p: &mut Party| {
        let world = p.server.world_mut();
        let others: Vec<Entity> = world.query::<(Entity, &Team, &Health)>().iter(world).filter(|(e, t, h)| t.0 == ZOMBIES && h.alive() && !monsters.contains(e)).map(|(e, ..)| e).collect();
        for other in others {
            world.entity_mut(other).get_mut::<Pos>().unwrap().0 = Vec2::new(-52.0, 35.0);
        }
        for (monster, spot) in monsters.iter().zip(spots) {
            let mut m = world.entity_mut(*monster);
            m.get_mut::<Pos>().unwrap().0 = spot;
            m.get_mut::<Chilled>().unwrap().rooted = Span { from: 0, until: u32::MAX };
            *m.get_mut::<Motion>().unwrap() = Motion::default();
        }
        place(&mut p.server, 1, me);
    };
    for _ in 0..30 {
        hold(&mut p);
        p.update();
    }
    let health = |p: &mut Party| [monsters[0], monsters[1]].map(|m| p.server.world().get::<Health>(m).map_or(0, |h| h.0));
    let before = health(&mut p);
    p.until(Duration::from_secs(5), "both hit by one frostbolt", |p| {
        hold(p);
        // Fire is a click the server uses up: keep clicking until a bolt goes off.
        set_input(&mut p.client, PlayerInput { aim: Vec2::X, fire: true, ..default() });
        let now = health(p);
        now[0] < before[0] && now[1] < before[1]
    });
}

/// Practice records a take of our play and a bot plays it back: walk a stretch while recording,
/// stop, and the placed bot retraces it from where the take began, looping back there when it
/// runs out.
#[test]
fn a_recorded_take_plays_back_as_a_looping_bot() {
    let mut p = Party::new(5855, "javelinist", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && sees(&mut p.client, 1).is_some());
    let start = open_near(MapId::Crossing, Vec2::ZERO);
    for _ in 0..5 {
        place(&mut p.server, 1, start);
        p.update();
    }
    p.ask(RoomRequest::Record(true));
    // The request and the walk travel separately: let the recording begin before the walk does.
    for _ in 0..50 {
        p.update();
    }
    set_input(&mut p.client, PlayerInput { walk: Vec2::X, ..default() });
    p.until(Duration::from_secs(5), "walked while recording", |p| player::<Pos>(&mut p.server, 1).is_some_and(|pos| pos.0.x > start.x + 1.5));
    p.ask(RoomRequest::Record(false));
    set_input(&mut p.client, PlayerInput::default());
    p.until(Duration::from_secs(3), "handed the take", |p| p.client.world().resource::<arena_client::rooms::KeptTake>().0.is_some());
    let take = p.client.world().resource::<arena_client::rooms::KeptTake>().0.clone().unwrap();
    assert_eq!((take.map, take.class.as_str(), take.start), (MapId::Crossing, "javelinist", start));
    assert_eq!(Take::from_text(&take.to_text().unwrap()), Some(take.clone()), "the take doesn't read back as it was kept");
    // One that isn't a take a client could have recorded is turned down.
    assert!(take.playable_on(MapId::Crossing).is_ok() && take.playable_on(MapId::Gorge).is_err());
    let breaks: [fn(&mut Take); 5] = [
        |t| t.ticks[0].walk = Vec2::NAN,
        // The same ability ordered twice in a tick: commands keep one order a slot.
        |t| t.ticks[0].casts[..2].fill(Some(arena_shared::abilities::CastOrder { slot: arena_shared::abilities::AbilitySlot(0), aim: Vec2::X })),
        |t| t.start = Vec2::splat(1e6),
        |t| t.class = "no such hero".into(),
        |t| t.ticks.resize(arena_shared::config::LONGEST_TAKE_TICKS + 1, PlayerInput::default()),
    ];
    for (n, break_it) in breaks.into_iter().enumerate() {
        let mut broken = take.clone();
        break_it(&mut broken);
        assert!(broken.playable_on(MapId::Crossing).is_err(), "broken take {n} was taken");
    }
    // Out of the way, so the bot walks its stretch alone.
    let away = open_near(MapId::Crossing, start + Vec2::new(0.0, 6.0));
    for _ in 0..5 {
        place(&mut p.server, 1, away);
        p.update();
    }
    p.ask(RoomRequest::PlaceBot(take));
    let bot = |p: &mut Party| {
        let world = p.server.world_mut();
        world
            .query_filtered::<(&PlayerId, &Pos), Without<Shopkeeper>>()
            .iter(world)
            .find(|(id, _)| matches!(id.0, PeerId::Local(_)))
            .map(|(_, pos)| pos.0)
    };
    p.until(Duration::from_secs(3), "the bot up where the take began", |p| bot(p).is_some_and(|at| at.distance(start) < 0.75));
    p.until(Duration::from_secs(8), "the bot retraced the walk", |p| bot(p).is_some_and(|at| at.x > start.x + 1.2));
    p.until(Duration::from_secs(10), "the take looped back to its start", |p| bot(p).is_some_and(|at| at.distance(start) < 0.75));
}

/// Open ground near `p` on `map`.
fn open_near(map: MapId, p: Vec2) -> Vec2 {
    let map = map.map();
    map.nearest_walkable(arena_shared::map::Map::tile_of(p), 3).map(arena_shared::map::Map::center).expect("open ground")
}

/// How many effects of `kind` the server has up now.
fn effects(server: &mut App, kind: FxKind) -> usize {
    let world = server.world_mut();
    world.query::<&Fx>().iter(world).filter(|fx| fx.kind == kind).count()
}

/// Whether the server has the merchant out.
fn merchant_out(server: &mut App) -> bool {
    let world = server.world_mut();
    world.query_filtered::<(), With<Shopkeeper>>().iter(world).count() == 1
}

/// The notice the client was last shown.
fn notice(p: &Party) -> Option<String> {
    p.client.world().resource::<arena_client::rooms::Notice>().0.clone()
}

/// Practice on a PvP map: the merchant is there, giving items away. And Deadeye's primed javelin
/// counts as the ability dealing damage: it sets off an Echo Stone, where a plain javelin doesn't.
#[test]
fn practice_shops_free_and_deadeye_sets_off_ability_items() {
    let mut p = Party::new(5867, "javelinist", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && p.satchel().is_some());
    p.until(Duration::from_secs(5), "the merchant out", |p| merchant_out(&mut p.server));
    let shop = MapId::Crossing.map().shop.expect("the crossing has a merchant");
    let me = open_near(MapId::Crossing, shop + Vec2::new(-1.0, 0.0));
    for _ in 0..5 {
        place(&mut p.server, 1, me);
        p.update();
    }
    p.ask(RoomRequest::Buy(Item::EchoStone));
    p.until(Duration::from_secs(3), "given the echo stone", |p| p.satchel().is_some_and(|s| s.level(Item::EchoStone) == 1));
    assert_eq!(p.satchel().unwrap().gold, 0, "it wasn't free");

    // A dummy straight ahead.
    let target = open_near(MapId::Crossing, me + Vec2::new(4.0, 0.0));
    let keep = MapId::Crossing.map();
    assert!(keep.shot_clear((me, keep.height_at(me)), (target, keep.height_at(target))), "no clear shot at the dummy");
    p.ask(RoomRequest::PlaceDummy { at: target, walks: false });
    let dummy = |p: &mut Party| {
        let world = p.server.world_mut();
        world.query_filtered::<(Entity, &Pos, &Health), Without<Shopkeeper>>().iter(world).find(|(_, pos, _)| pos.0.distance(target) < 0.5).map(|(e, _, h)| (e, h.0))
    };
    p.until(Duration::from_secs(3), "the dummy up", |p| dummy(p).is_some());
    let aim = target - me;

    // A plain javelin: a hit, no echo.
    let full = dummy(&mut p).unwrap().1;
    set_input(&mut p.client, PlayerInput { aim, fire: true, ..default() });
    let mut echoed = false;
    p.until(Duration::from_secs(3), "a plain javelin hits", |p| {
        place(&mut p.server, 1, me);
        echoed |= effects(&mut p.server, FxKind::Warn(FxColor::Spirit)) > 0;
        dummy(p).is_some_and(|(_, h)| h < full)
    });
    set_input(&mut p.client, PlayerInput { aim, ..default() });
    for _ in 0..40 {
        place(&mut p.server, 1, me);
        echoed |= effects(&mut p.server, FxKind::Warn(FxColor::Spirit)) > 0;
        p.update();
    }
    assert!(!echoed, "a plain javelin set off the echo stone");

    // Deadeye, then the javelin it primes: an echo where it hit.
    edit_input(&mut p.client, |i| i.order_cast(arena_shared::abilities::AbilitySlot(0), aim));
    p.until(Duration::from_secs(2), "primed", |p| attack_state(&mut p.server, 1).primed.is_some());
    // Clicked until it goes (a click while the last throw recovers is dropped).
    p.until(Duration::from_secs(4), "the primed javelin echoes", |p| {
        edit_input(&mut p.client, |i| (i.aim, i.fire) = (aim, true));
        place(&mut p.server, 1, me);
        effects(&mut p.server, FxKind::Warn(FxColor::Spirit)) > 0
    });
}

/// A PvP match has the merchant too, but no gold to start with: only kills earn it, each its
/// killer's own.
#[test]
fn pvp_has_a_merchant_and_kills_pay_their_killer() {
    let mut p = Party::new(5868, "revenant", false);
    p.ask(RoomRequest::Create { name: "Brawl".into(), mode: Mode::Ffa, map: MapId::Crossing, password: None });
    p.until(Duration::from_secs(5), "in the room", |p| p.room().is_some());
    p.ask(RoomRequest::Start);
    p.until(Duration::from_secs(10), "fighting", |p| player::<Health>(&mut p.server, 1).is_some() && p.satchel().is_some());
    assert_eq!(p.satchel().unwrap().gold, 0, "a PvP match started with gold");
    p.until(Duration::from_secs(5), "the merchant out", |p| merchant_out(&mut p.server));

    // The shop's open, but there's nothing to pay with.
    let shop = MapId::Crossing.map().shop.unwrap();
    let me = open_near(MapId::Crossing, shop + Vec2::new(-1.0, 0.0));
    for _ in 0..5 {
        place(&mut p.server, 1, me);
        p.update();
    }
    p.ask(RoomRequest::Buy(Item::Bloodfang));
    p.until(Duration::from_secs(3), "turned away for want of gold", |p| notice(p).as_deref() == Some("Not enough gold"));

    // A zombie, brought next to us on its last legs, killed: its gold is ours.
    p.until(Duration::from_secs(60), "a zombie about", |p| {
        let world = p.server.world_mut();
        world.query::<(&Team, &Health)>().iter(world).any(|(t, h)| t.0 == ZOMBIES && h.alive())
    });
    let world = p.server.world_mut();
    let zombie = world.query::<(Entity, &Team, &Health)>().iter(world).find(|(_, t, h)| t.0 == ZOMBIES && h.alive()).map(|(e, ..)| e).unwrap();
    // Out where the glaive's lane comes down (it starts a way ahead of the revenant).
    let map = MapId::Crossing.map();
    let spot = [Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y]
        .map(|dir| me + dir * 2.4)
        .into_iter()
        .find(|&spot| map.walkable_at(spot) && map.line_walkable(me, spot))
        .expect("open ground round us for the zombie");
    let hold = |p: &mut Party| {
        let world = p.server.world_mut();
        let mut z = world.entity_mut(zombie);
        z.get_mut::<Pos>().unwrap().0 = spot;
        z.get_mut::<Chilled>().unwrap().rooted = Span { from: 0, until: u32::MAX };
        if let Some(mut health) = z.get_mut::<Health>() {
            health.0 = health.0.min(1);
        }
        place(&mut p.server, 1, me);
    };
    for _ in 0..10 {
        hold(&mut p);
        p.update();
    }
    p.until(Duration::from_secs(5), "paid for the zombie", |p| {
        edit_input(&mut p.client, |i| (i.aim, i.fire) = (spot - me, true));
        hold(p);
        p.satchel().is_some_and(|s| s.gold == arena_shared::items::PVP_ZOMBIE_GOLD)
    });
}

/// Only an auto-attack's own hits set off on-hit items: a Ricochet Charm's bounce doesn't count
/// toward the Thunder Crown's every-so-many hits.
#[test]
fn bounces_dont_set_off_on_hit_items() {
    let mut p = Party::new(5869, "javelinist", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && p.satchel().is_some());
    let shop = MapId::Crossing.map().shop.unwrap();
    let me = open_near(MapId::Crossing, shop + Vec2::new(-1.0, 0.0));
    for _ in 0..5 {
        place(&mut p.server, 1, me);
        p.update();
    }
    for item in [Item::RicochetCharm, Item::ThunderCrown] {
        p.ask(RoomRequest::Buy(item));
        p.until(Duration::from_secs(3), "given the item", |p| p.satchel().is_some_and(|s| s.level(item) == 1));
    }
    let (every, ..) = arena_shared::items::thunder_crown(1);

    // A dummy straight ahead, and another off to its side for the javelin to bounce on to.
    let map = MapId::Crossing.map();
    let first = open_near(MapId::Crossing, me + Vec2::new(4.0, 0.0));
    let second = [Vec2::Y, Vec2::NEG_Y].map(|side| first + side * 2.5).into_iter().find(|&at| map.walkable_at(at)).expect("room for a second dummy");
    for at in [first, second] {
        p.ask(RoomRequest::PlaceDummy { at, walks: false });
    }
    let hits = |p: &mut Party, at: Vec2| {
        let world = p.server.world_mut();
        world.query_filtered::<(&Pos, &RecentHits), Without<Shopkeeper>>().iter(world).find(|(pos, _)| pos.0.distance(at) < 0.5).map(|(_, hits)| hits.seq())
    };
    p.until(Duration::from_secs(3), "both dummies up", |p| hits(p, first).is_some() && hits(p, second).is_some());
    let (first_from, second_from) = (hits(&mut p, first).unwrap(), hits(&mut p, second).unwrap());

    // Javelins until the second dummy's taken more bounces than the crown needs hits.
    let mut bolts = std::collections::HashSet::new();
    let watch = |p: &mut Party, bolts: &mut std::collections::HashSet<Entity>| {
        place(&mut p.server, 1, me);
        let world = p.server.world_mut();
        bolts.extend(world.query::<(Entity, &Fx)>().iter(world).filter(|(_, fx)| fx.kind == FxKind::Bolt).map(|(e, _)| e));
    };
    p.until(Duration::from_secs(20), "bounces enough", |p| {
        edit_input(&mut p.client, |i| (i.aim, i.fire) = (first - me, true));
        watch(p, &mut bolts);
        hits(p, second).unwrap() - second_from > every
    });
    // What's still flying lands.
    for _ in 0..90 {
        watch(&mut p, &mut bolts);
        p.update();
    }
    let bounces = hits(&mut p, second).unwrap() - second_from;
    // The first dummy's hits: the javelins, and the bolts that came down on it.
    let javelins = hits(&mut p, first).unwrap() - first_from - bolts.len() as u32;
    assert!(bounces > every, "the javelins didn't bounce: {bounces}");
    assert_eq!(bolts.len() as u32, javelins / every, "{javelins} javelins and {bounces} bounces called down {} bolts", bolts.len());
}

/// Practice's slow zombies: three side by side where asked, coming for us (not for a target
/// dummy nearer them) at half a zombie's pace.
#[test]
fn practice_places_three_slow_zombies() {
    let mut p = Party::new(5877, "revenant", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && player::<Health>(&mut p.server, 1).is_some());
    let shop = MapId::Crossing.map().shop.unwrap();
    let me = open_near(MapId::Crossing, shop + Vec2::new(-1.0, 0.0));
    let at = open_near(MapId::Crossing, me + Vec2::new(0.0, -6.0));
    let dummy = open_near(MapId::Crossing, at + Vec2::new(0.0, -2.0));
    for _ in 0..5 {
        place(&mut p.server, 1, me);
        p.update();
    }
    p.ask(RoomRequest::PlaceDummy { at: dummy, walks: false });
    p.ask(RoomRequest::PlaceZombies { at, count: 3 });
    let zombies = |p: &mut Party| {
        let world = p.server.world_mut();
        world.query::<(&Team, &Pos)>().iter(world).filter(|(t, _)| t.0 == ZOMBIES).map(|(_, pos)| pos.0).collect::<Vec<_>>()
    };
    p.until(Duration::from_secs(3), "three zombies", |p| zombies(p).len() == 3);
    // And we see them.
    p.until(Duration::from_secs(3), "three zombies in sight", |p| {
        let world = p.client.world_mut();
        world.query::<&Team>().iter(world).filter(|t| t.0 == ZOMBIES).count() == 3
    });
    let placed = zombies(&mut p);
    assert!(placed.iter().all(|z| z.distance(at) < 2.5), "not where asked: {placed:?}");
    let apart = placed.iter().enumerate().flat_map(|(i, a)| placed[i + 1..].iter().map(move |b| a.distance(*b))).fold(f32::MAX, f32::min);
    assert!(apart > 0.5, "on top of each other: {placed:?}");

    // A second and a half's walk: toward us, at half a zombie's speed.
    let start = Instant::now();
    p.until(Duration::from_secs(3), "a while gone by", |p| {
        place(&mut p.server, 1, me);
        start.elapsed() >= Duration::from_millis(1500)
    });
    let moved = zombies(&mut p);
    let walked = placed.iter().zip(&moved).map(|(a, b)| a.distance(*b)).fold(0.0f32, f32::max) / start.elapsed().as_secs_f32();
    let speed = class_id("zombie").def().move_speed;
    assert!(walked > speed * 0.25, "they didn't walk: {walked} m/s");
    assert!(walked < speed * 0.7, "not slow: {walked} m/s, a zombie walks {speed} m/s");
    let nearer = |zs: &[Vec2]| zs.iter().map(|z| z.distance(me)).sum::<f32>();
    assert!(nearer(&moved) < nearer(&placed), "they didn't come for us: {placed:?} -> {moved:?}");
}

/// A monster whose prey is up on something with no way up on foot climbs to it: up the face of
/// it, its feet rising, till it stands up there by its prey.
#[test]
fn a_monster_climbs_to_prey_up_on_a_roof() {
    use arena_shared::map::Map;
    let mut p = Party::new(5908, "revenant", false);
    p.ask(RoomRequest::QuickJoin("Waves 3".into()));
    p.until(Duration::from_secs(10), "in the run", |p| p.satchel().is_some_and(|s| s.gold > 0));
    let map = p.room().expect("in a room").map.map();
    // Somewhere to be up on, out of a monster's reach from the ground, with open ground by it
    // for the monster.
    let (perch, top, ground) = map
        .tiles()
        .filter_map(|(t, _)| {
            let perch = Map::center(t);
            let top = map.surface_at(perch, f32::INFINITY);
            let high = top.is_finite() && top > map.height_at(perch) + 3.0 && !map.on_foot(perch, top);
            let ground = map.nearest_walkable(t, 3).map(Map::center)?;
            high.then_some((perch, top, ground))
        })
        .next()
        .expect("something to be up on");
    p.ask(RoomRequest::Ready(true));
    let monsters = |p: &mut Party| {
        let world = p.server.world_mut();
        world.query::<(Entity, &Team, &Health)>().iter(world).filter(|(_, t, h)| t.0 == ZOMBIES && h.alive()).map(|(e, ..)| e).collect::<Vec<_>>()
    };
    // One that strikes: one that shoots hangs on the way up for as long as it has a shot, and
    // which kinds a wave brings is down to chance.
    let striker = |p: &mut Party| monsters(p).into_iter().find(|m| p.server.world().get::<ClassId>(*m).is_some_and(|class| class.def().attack.kind.shot().is_none()));
    p.until(Duration::from_secs(40), "a monster that strikes about", |p| striker(p).is_some());
    let monster = striker(&mut p).unwrap();
    p.server.world_mut().entity_mut(monster).get_mut::<Pos>().unwrap().0 = ground;
    // Us up there, out of harm's way; the rest of the wave held where it is.
    let hold = |p: &mut Party| {
        for other in monsters(p).into_iter().filter(|other| *other != monster) {
            p.server.world_mut().entity_mut(other).get_mut::<Chilled>().unwrap().rooted = Span { from: 0, until: u32::MAX };
        }
        let world = p.server.world_mut();
        for (id, mut pos, mut motion, mut health, max) in world.query::<(&PlayerId, &mut Pos, &mut Motion, &mut Health, &MaxHealth)>().iter_mut(world) {
            if id.0 == peer(1) {
                (pos.0, *motion, health.0) = (perch, Motion { height: top, ..default() }, max.0);
            }
        }
    };
    let mut on_the_face = false;
    p.until(Duration::from_secs(30), "the monster up there with us", |p| {
        hold(p);
        let world = p.server.world();
        let (Some(at), Some(motion)) = (world.get::<Pos>(monster), world.get::<Motion>(monster)) else { panic!("the monster gone") };
        on_the_face |= motion.height > map.height_at(at.0) + 0.5 && motion.height < top - 0.5;
        at.0.distance(perch) <= 1.2 && motion.height >= top - 0.45
    });
    assert!(on_the_face, "it got up there without climbing the face of it");
}

/// Practice's zombies think as the waves' monsters do: one whose prey is up on a roof climbs
/// to it.
#[test]
fn a_practice_zombie_climbs_to_us_up_on_a_roof() {
    use arena_shared::map::Map;
    let map = MapId::Crossing.map();
    let (perch, top, ground) = map
        .tiles()
        .filter_map(|(t, _)| {
            let perch = Map::center(t);
            let top = map.surface_at(perch, f32::INFINITY);
            let high = top.is_finite() && top > map.height_at(perch) + 3.0 && !map.on_foot(perch, top);
            let ground = map.nearest_walkable(t, 3).map(Map::center)?;
            high.then_some((perch, top, ground))
        })
        .next()
        .expect("something to be up on");
    let mut p = Party::new(5909, "revenant", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && player::<Health>(&mut p.server, 1).is_some());
    let up_there = |p: &mut Party| {
        let world = p.server.world_mut();
        for (id, mut pos, mut motion) in world.query::<(&PlayerId, &mut Pos, &mut Motion)>().iter_mut(world) {
            if id.0 == peer(1) {
                (pos.0, *motion) = (perch, Motion { height: top, ..default() });
            }
        }
    };
    for _ in 0..5 {
        up_there(&mut p);
        p.update();
    }
    p.ask(RoomRequest::PlaceZombies { at: ground, count: 1 });
    p.until(Duration::from_secs(30), "the zombie up there with us", |p| {
        up_there(p);
        let world = p.server.world_mut();
        world.query::<(&Team, &Pos, &Motion)>().iter(world).any(|(t, at, motion)| t.0 == ZOMBIES && at.0.distance(perch) <= 1.2 && motion.height >= top - 0.45)
    });
}

/// Practice's horde: fifty slow zombies at once, in rows where asked, none on top of another nor
/// of us; another asked for there goes round the first.
#[test]
fn practice_places_a_horde_of_slow_zombies() {
    let mut p = Party::new(5850, "revenant", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && player::<Health>(&mut p.server, 1).is_some());
    let shop = MapId::Crossing.map().shop.unwrap();
    let me = open_near(MapId::Crossing, shop + Vec2::new(-1.0, 0.0));
    let at = open_near(MapId::Crossing, me + Vec2::new(0.0, -8.0));
    place(&mut p.server, 1, me);
    let zombies = |p: &mut Party| {
        let world = p.server.world_mut();
        world.query::<(&Team, &Pos)>().iter(world).filter(|(t, _)| t.0 == ZOMBIES).map(|(_, pos)| pos.0).collect::<Vec<_>>()
    };
    p.ask(RoomRequest::PlaceZombies { at, count: 50 });
    p.until(Duration::from_secs(3), "fifty zombies", |p| zombies(p).len() == 50);
    let placed = zombies(&mut p);
    let apart = placed.iter().enumerate().flat_map(|(i, a)| placed[i + 1..].iter().map(move |b| a.distance(*b))).fold(f32::MAX, f32::min);
    assert!(apart > 0.5, "on top of each other: {apart} m apart");
    assert!(placed.iter().all(|z| z.distance(at) < 12.0), "not where asked: {placed:?}");
    // Another horde on the same spot, round the first.
    p.ask(RoomRequest::PlaceZombies { at, count: 50 });
    p.until(Duration::from_secs(3), "a hundred zombies", |p| zombies(p).len() == 100);
    let placed = zombies(&mut p);
    let apart = placed.iter().enumerate().flat_map(|(i, a)| placed[i + 1..].iter().map(move |b| a.distance(*b))).fold(f32::MAX, f32::min);
    assert!(apart > 0.5, "the second horde on the first: {apart} m apart");
    assert!(placed.iter().all(|z| z.distance(me) > 0.5), "one on top of us: {placed:?}");
}

/// Practice places no more zombies than a room holds: two hordes asked for one after the other
/// come to the most there may be, the second cut short, and none come of a third.
#[test]
fn practice_places_no_more_zombies_than_a_room_holds() {
    let mut p = Party::new(5852, "revenant", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && player::<Health>(&mut p.server, 1).is_some());
    let shop = MapId::Crossing.map().shop.unwrap();
    let me = open_near(MapId::Crossing, shop + Vec2::new(-1.0, 0.0));
    let at = open_near(MapId::Crossing, me + Vec2::new(0.0, -12.0));
    place(&mut p.server, 1, me);
    let zombies = |p: &mut Party| {
        let world = p.server.world_mut();
        world.query::<&Team>().iter(world).filter(|t| t.0 == ZOMBIES).count()
    };
    p.ask(RoomRequest::PlaceZombies { at, count: 120 });
    p.ask(RoomRequest::PlaceZombies { at, count: 120 });
    p.until(Duration::from_secs(5), "a room's worth of zombies", |p| zombies(p) == 200);
    p.ask(RoomRequest::PlaceZombies { at, count: 10 });
    let end = Instant::now() + Duration::from_millis(500);
    p.until(Duration::from_secs(2), "a while gone by", |_| Instant::now() >= end);
    assert_eq!(zombies(&mut p), 200, "more than a room holds");
}

/// In practice the shop sets our attack speed: an attack started after starts that much faster
/// (`Swing::haste`), within its bounds.
#[test]
fn practice_sets_attack_speed() {
    let mut p = Party::new(5851, "revenant", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && player::<Health>(&mut p.server, 1).is_some());
    p.ask(RoomRequest::AttackSpeed(1.0));
    p.until(Duration::from_secs(3), "faster", |p| player::<PracticeHaste>(&mut p.client, 1) == Some(PracticeHaste(1.0)));
    edit_input(&mut p.client, |i| (i.aim, i.fire) = (Vec2::X, true));
    p.until(Duration::from_secs(3), "a hasted swing", |p| attack_state(&mut p.server, 1).swing.is_some_and(|s| (s.haste - 1.0).abs() < 1e-4));
    edit_input(&mut p.client, |i| i.fire = false);
    let (least, most) = PracticeHaste::RANGE;
    p.ask(RoomRequest::AttackSpeed(-50.0));
    p.until(Duration::from_secs(3), "as slow as it goes", |p| player::<PracticeHaste>(&mut p.server, 1) == Some(PracticeHaste(least)));
    p.ask(RoomRequest::AttackSpeed(50.0));
    p.until(Duration::from_secs(3), "as fast as it goes", |p| player::<PracticeHaste>(&mut p.server, 1) == Some(PracticeHaste(most)));
}

/// A Void Acolyte blinks away from whoever comes close: gone from beside them, back well away.
#[test]
fn acolytes_blink_away_when_closed_in_on() {
    let mut p = Party::new(5878, "revenant", false);
    p.ask(RoomRequest::QuickJoin("Waves 13".into()));
    p.until(Duration::from_secs(10), "in the run", |p| p.satchel().is_some_and(|s| s.gold > 0));
    p.ask(RoomRequest::Ready(true));
    let acolyte = class_id("void_acolyte");
    let find = |p: &mut Party| {
        let world = p.server.world_mut();
        world.query::<(Entity, &ClassId, &Pos, &Health)>().iter(world).find(|(_, c, _, h)| **c == acolyte && h.alive()).map(|(e, _, pos, _)| (e, pos.0))
    };
    p.until(Duration::from_secs(60), "an acolyte about", |p| find(p).is_some());
    let (entity, _) = find(&mut p).unwrap();
    let pos = |p: &mut Party| p.server.world().get::<Pos>(entity).map(|pos| pos.0);
    // Up close (and kept from harm), until it's gone from there: a jump from where it was last
    // seen, whichever frame it comes in.
    let mut jumped = None;
    let mut last: Option<Vec2> = None;
    p.until(Duration::from_secs(8), "the acolyte blinks", |p| {
        let Some(now) = pos(p) else { return false };
        if let Some(was) = last.filter(|was| was.distance(now) > 4.0) {
            jumped = Some((was, now));
            return true;
        }
        last = Some(now);
        let map = p.room().unwrap().map.map();
        let beside = [Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y].map(|d| now + d * 1.5).into_iter().find(|s| map.walkable_at(*s)).unwrap_or(now);
        place(&mut p.server, 1, beside);
        if let Some(mut health) = p.server.world_mut().query::<(&PlayerId, &mut Health)>().iter_mut(p.server.world_mut()).find(|(id, _)| id.0 == peer(1)).map(|(_, h)| h) {
            health.0 = health.0.max(100);
        }
        false
    });
    let (before, after) = jumped.unwrap();
    assert!(after.distance(before) > 4.0, "blinked only {}", after.distance(before));
    assert!(effects(&mut p.server, FxKind::Blink) > 0, "no blink to be seen");
}

/// Leaving practice leaves nothing of it behind: no dummies, zombies, shots or effects of the
/// old room, and practising again starts afresh.
#[test]
fn leaving_practice_leaves_nothing_behind() {
    let mut p = Party::new(5879, "javelinist", false);
    let leftovers = |p: &mut Party, key: RoomKey| {
        let world = p.server.world_mut();
        world.query::<(Entity, &arena_server::rooms::InRoom, Option<&Name>)>().iter(world).filter(|(_, r, _)| r.key == key).map(|(e, _, n)| format!("{e} {n:?}")).collect::<Vec<_>>()
    };
    for round in 0..2 {
        p.ask(RoomRequest::Practice(MapId::Crossing));
        p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && player::<Health>(&mut p.server, 1).is_some());
        let key = p.room().unwrap().key;
        let shop = MapId::Crossing.map().shop.unwrap();
        let me = open_near(MapId::Crossing, shop + Vec2::new(-1.0, 0.0));
        let near = open_near(MapId::Crossing, me + Vec2::new(0.0, -5.0));
        place(&mut p.server, 1, me);
        p.ask(RoomRequest::PlaceDummy { at: open_near(MapId::Crossing, me + Vec2::new(4.0, 0.0)), walks: true });
        p.ask(RoomRequest::PlaceZombies { at: near, count: 3 });
        p.until(Duration::from_secs(3), "zombies out", |p| {
            let world = p.server.world_mut();
            world.query::<&Team>().iter(world).filter(|t| t.0 == ZOMBIES).count() == 3
        });
        // Mid-fight: a javelin in the air.
        for _ in 0..40 {
            edit_input(&mut p.client, |i| (i.aim, i.fire) = (near - me, true));
            p.update();
        }
        p.ask(RoomRequest::Leave);
        p.until(Duration::from_secs(5), "out of practice", |p| p.room().is_none());
        for _ in 0..10 {
            p.update();
        }
        let left = leftovers(&mut p, key);
        assert!(left.is_empty(), "round {round}: left behind in the old room: {left:?}");
        // Nor does the client go on seeing any of it: no fighters, shots, pickups or effects out of
        // a room.
        let seen = |p: &mut Party| {
            let world = p.client.world_mut();
            world
                .query_filtered::<(Entity, Option<&Name>), Or<(With<PlayerId>, With<Projectile>, With<Pickup>, With<Fx>)>>()
                .iter(world)
                .map(|(e, name)| format!("{e} {name:?}"))
                .collect::<Vec<_>>()
        };
        let end = Instant::now() + Duration::from_secs(2);
        while !seen(&mut p).is_empty() && Instant::now() < end {
            p.update();
        }
        let seen = seen(&mut p);
        assert!(seen.is_empty(), "round {round}: the client still sees the old room's things: {seen:?}");
    }
}

/// A fury stone quickens attacks, never walking: its rush (`Fury`) and no haste, no frenzy.
#[test]
fn a_fury_stone_quickens_attacks_only() {
    let mut p = Party::new(5884, "revenant", false);
    p.ask(RoomRequest::QuickJoin("Waves".into()));
    p.until(Duration::from_secs(10), "in the run", |p| p.room().is_some() && player::<Health>(&mut p.server, 1).is_some());
    let stone = p.room().unwrap().map.map().pickups.iter().find(|(_, kind)| *kind == PickupKind::Fury).map(|(at, _)| *at).expect("a fury stone on the waves' map");
    p.until(Duration::from_secs(3), "the rush", |p| {
        place(&mut p.server, 1, stone);
        player::<Fury>(&mut p.server, 1).is_some_and(|f| f.0.strength > 0.0)
    });
    let now = p.server.world().resource::<lightyear::prelude::LocalTimeline>().tick().0;
    let fury = player::<Fury>(&mut p.server, 1).unwrap();
    assert!(fury.0.at(now as TickTime) > 0.2, "barely any rush: {fury:?}");
    assert_eq!(player::<Hasted>(&mut p.server, 1).unwrap().speed_factor(now), 1.0, "it hasted walking");
    assert_eq!(player::<Frenzy>(&mut p.server, 1).unwrap().at(now as TickTime), 0.0, "it frenzied");
}

/// Everyone ready brings the wave on soon; someone no longer ready gives the shop its time back.
#[test]
fn unreadying_gives_the_shop_its_time_back() {
    let mut p = Party::new(5886, "revenant", false);
    p.ask(RoomRequest::QuickJoin("Waves".into()));
    p.until(Duration::from_secs(10), "in the run", |p| p.run().is_some_and(|r| matches!(r.phase, Phase::Shop { .. })));
    let secs = |p: &Party| match p.run().map(|r| r.phase) {
        Some(Phase::Shop { secs_left }) => Some(secs_left),
        _ => None,
    };
    let open = secs(&p).unwrap();
    assert!(open > 10, "the shop's barely open: {open}s");
    p.ask(RoomRequest::Ready(true));
    p.until(Duration::from_secs(3), "soon", |p| secs(p).is_some_and(|s| s <= 3));
    p.ask(RoomRequest::Ready(false));
    p.until(Duration::from_secs(3), "the shop's time back", |p| secs(p).is_some_and(|s| s > 5));
    // And it stays open past when the wave would have come.
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        p.update();
    }
    assert!(secs(&p).is_some(), "the wave came anyway");
}

/// A run of one's own is made before its player has picked who to play: the first shop's time
/// waits for them, and runs from when they're in. Whole: saying ready while still picking doesn't
/// count, so the wave doesn't come right as they get in.
#[test]
fn the_first_shop_waits_for_a_fighter() {
    let server = start_server(5911, |_| {});
    let client = start_guest_with(1, 5911, "revenant", |client| {
        client.insert_resource(ChosenClass(None));
    });
    let mut p = Party { server, client };
    p.until(Duration::from_secs(15), "welcomed", |p| p.client.world().get_resource::<Guest>().is_some());
    p.ask(RoomRequest::PlaySolo);
    p.until(Duration::from_secs(5), "in the run", |p| p.run().is_some());
    let secs = |p: &Party| match p.run().map(|r| r.phase) {
        Some(Phase::Shop { secs_left }) => Some(secs_left),
        _ => None,
    };
    let open = secs(&p).expect("it opens with the shop");
    // Still picking: the shop's time stands, and ready isn't taken from one not in the arena.
    p.ask(RoomRequest::Ready(true));
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        p.update();
    }
    assert!(player::<Health>(&mut p.server, 1).is_none(), "a fighter with no class picked");
    assert_eq!(secs(&p), Some(open), "the shop's time ran with no one in");
    assert_eq!(notice(&p).as_deref(), Some("You're not in the arena"));
    assert!(p.run().unwrap().ready.is_empty(), "ready with no fighter in the arena");
    // Picked and in: it runs from there.
    p.client.world_mut().resource_mut::<ChosenClass>().0 = Some(class_id("revenant"));
    p.until(Duration::from_secs(10), "in the arena", |p| player::<Health>(&mut p.server, 1).is_some());
    p.until(Duration::from_secs(5), "the shop's time running", |p| secs(p).is_some_and(|s| s < open));
    let left = secs(&p).unwrap();
    assert!(left + 2 >= open, "the shop's time didn't run from the fighter coming in: {left}s of {open}s");
    // In the arena, ready counts: the wave comes soon.
    p.ask(RoomRequest::Ready(true));
    p.until(Duration::from_secs(3), "soon", |p| secs(p).is_some_and(|s| s <= 3));
}

/// With no team (practice), your own decoy is still yours: your kegs go for the dummy, never it.
#[test]
fn your_decoy_is_never_your_foe() {
    let mut p = Party::new(5863, "frost_mage", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && p.satchel().is_some());
    let shop = MapId::Crossing.map().shop.unwrap();
    let me = open_near(MapId::Crossing, shop + Vec2::new(-1.0, 0.0));
    for _ in 0..5 {
        place(&mut p.server, 1, me);
        p.update();
    }
    for item in [Item::MirrorShard, Item::PowderKeg] {
        p.ask(RoomRequest::Buy(item));
        p.until(Duration::from_secs(3), "given it", |p| p.satchel().is_some_and(|s| s.level(item) == 1));
    }
    // A dummy beside us, for Frost Nova to hit (its damage leaves the decoy) and the kegs to go for.
    let map = MapId::Crossing.map();
    let target = [Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y].map(|d| me + d * 2.0).into_iter().find(|s| map.walkable_at(*s)).unwrap();
    p.ask(RoomRequest::PlaceDummy { at: target, walks: false });
    p.until(Duration::from_secs(3), "the dummy", |p| {
        let world = p.server.world_mut();
        world.query_filtered::<&Pos, Without<Shopkeeper>>().iter(world).any(|pos| pos.0.distance(target) < 0.5)
    });
    let decoy = |p: &mut Party| {
        let world = p.server.world_mut();
        world.query::<(&Name, &Health)>().iter(world).find(|(n, _)| n.as_str() == "Decoy").map(|(_, h)| h.0)
    };
    p.until(Duration::from_secs(3), "the decoy left", |p| {
        place(&mut p.server, 1, me);
        edit_input(&mut p.client, |i| i.order_cast(arena_shared::abilities::AbilitySlot(0), target - me));
        decoy(p).is_some()
    });
    let full = decoy(&mut p).unwrap();
    // A keg goes (every few seconds): at the dummy, never the decoy standing right by us.
    let mut lobbed = false;
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end && decoy(&mut p).is_some() {
        place(&mut p.server, 1, me);
        let world = p.server.world_mut();
        lobbed |= world.query::<&Fx>().iter(world).any(|fx| matches!(fx.kind, FxKind::Lob(_)));
        p.update();
        if let Some(now) = decoy(&mut p) {
            assert_eq!(now, full, "our own decoy was hurt");
        }
    }
    assert!(lobbed, "no keg was lobbed at all");
}

/// A run left under way ends on the leaderboards, on the solo board, and everyone's sent them.
#[test]
fn a_run_left_under_way_makes_the_leaderboards() {
    let mut p = Party::new(5900, "revenant", false);
    let boards = |p: &Party| p.client.world().resource::<arena_client::rooms::Leaderboards>().0.clone();
    assert!(boards(&p).is_empty(), "a fresh server has no runs on record");
    // Left in its first wave, the run is one given up too soon to rank (`LeaderboardFrom`): nothing.
    p.ask(RoomRequest::QuickJoin("Waves".into()));
    p.until(Duration::from_secs(10), "in the run", |p| p.run().is_some());
    p.ask(RoomRequest::Ready(true));
    p.until(Duration::from_secs(10), "the wave comes", |p| p.run().is_some_and(|r| r.phase == Phase::Fight));
    p.ask(RoomRequest::Leave);
    p.until(Duration::from_secs(5), "out of the run", |p| p.run().is_none());
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        p.update();
    }
    assert!(boards(&p).is_empty(), "a run left in its first wave is on the boards");
    // The rest with the boards open from the first wave (this doesn't fight to the third).
    p.server.world_mut().resource_mut::<arena_server::rooms::Lobby>().leaderboard_from.0 = 1;
    p.ask(RoomRequest::QuickJoin("Waves".into()));
    p.until(Duration::from_secs(10), "in the run", |p| p.run().is_some());
    p.ask(RoomRequest::Ready(true));
    p.until(Duration::from_secs(10), "the wave comes", |p| p.run().is_some_and(|r| r.phase == Phase::Fight));
    p.ask(RoomRequest::Leave);
    p.until(Duration::from_secs(5), "on the leaderboards", |p| !boards(p).is_empty());
    let board = boards(&p);
    assert_eq!(board.len(), 1);
    assert_eq!((board[0].wave, board[0].party.len(), board[0].map), (1, 1, Mode::Waves.maps()[0]));
    assert_eq!(board[0].party[0].1, class_id("revenant"));
    assert_eq!(board[0].version, arena_shared::config::GAME_VERSION);

    // It made the (empty) solo board: we're asked to name it, and the board shows the name.
    p.until(Duration::from_secs(5), "asked to name it", |p| p.client.world().resource::<arena_client::rooms::TextPrompt>().0.is_some());
    p.ask(RoomRequest::NameScore("  Tester  ".into()));
    p.until(Duration::from_secs(5), "named", |p| boards(p).first().is_some_and(|s| s.party[0].0 == "Tester"));
    // Once only.
    p.ask(RoomRequest::NameScore("Again".into()));
    let end = Instant::now() + Duration::from_millis(300);
    while Instant::now() < end {
        p.update();
    }
    assert_eq!(boards(&p)[0].party[0].0, "Tester");
}

/// A lobby's lost run shows its end a while, then everyone is back in the lobby: the room not
/// started, no run, no one ready, the fighters and monsters gone (the merchant stays). The
/// leader starts again, into a fresh run with a fresh satchel.
#[test]
fn a_lobbys_lost_run_ends_back_in_the_lobby() {
    let mut p = Party::new(5853, "javelinist", false);
    p.ask(RoomRequest::Create { name: "Waves".into(), mode: Mode::Waves, map: MapId::Hold, password: None });
    p.until(Duration::from_secs(5), "in the room", |p| p.room().is_some());
    p.ask(RoomRequest::Ready(true));
    p.until(Duration::from_secs(5), "ready in the lobby", |p| p.room().is_some_and(|r| r.members[0].ready));
    p.ask(RoomRequest::Start);
    p.until(Duration::from_secs(10), "in the arena with gold", |p| p.satchel().is_some_and(|s| s.gold > 0));
    let fresh = p.satchel().unwrap();
    p.to_the_shop();
    p.ask(RoomRequest::Buy(Item::StormCoil));
    p.until(Duration::from_secs(3), "bought", |p| p.satchel().is_some_and(|s| s.level(Item::StormCoil) == 1));
    p.ask(RoomRequest::Ready(true));
    p.until(Duration::from_secs(8), "the wave comes", |p| p.run().is_some_and(|r| r.phase == Phase::Fight));
    // On its last breath, put by the first monster out: the first blow brings it down, and the
    // run with it.
    let mut met = false;
    p.until(Duration::from_secs(90), "the run lost", |p| {
        let world = p.server.world_mut();
        let monster = world.query::<(&Team, &Pos)>().iter(world).find(|(team, _)| team.0 == ZOMBIES).map(|(_, pos)| pos.0);
        for (id, mut health, mut pos) in world.query::<(&PlayerId, &mut Health, &mut Pos)>().iter_mut(world) {
            if id.0 == peer(1) && health.0 > 1 {
                health.0 = 1;
            }
            if id.0 == peer(1)
                && !met
                && let Some(monster) = monster
            {
                pos.0 = open_near(MapId::Hold, monster);
                met = true;
            }
        }
        p.run().is_some_and(|r| matches!(r.phase, Phase::Over { .. }))
    });
    assert!(p.room().unwrap().started, "the end is shown before the lobby");
    p.until(Duration::from_secs(15), "back in the lobby", |p| p.room().is_some_and(|r| !r.started));
    let room = p.room().unwrap();
    assert!(room.run.is_none(), "the lost run is still the room's: {:?}", room.run);
    assert!(!room.members[0].ready && !room.members[0].in_arena, "still ready or in the arena: {:?}", room.members[0]);
    assert!(player::<Health>(&mut p.server, 1).is_none(), "our fighter is still in the arena");
    let world = p.server.world_mut();
    let fighters = world.query_filtered::<(), (With<PlayerId>, Without<Shopkeeper>)>().iter(world).count();
    let shots = world.query_filtered::<(), With<Projectile>>().iter(world).count();
    assert_eq!((fighters, shots), (0, 0), "fighters or shots left in the arena");
    assert!(merchant_out(&mut p.server), "the merchant went with the match");
    // Again: a new run from the first wave, with what a run starts with and nothing bought before.
    p.ask(RoomRequest::Start);
    p.until(Duration::from_secs(10), "in the arena again, with a fresh satchel", |p| p.room().is_some_and(|r| r.started) && p.satchel() == Some(fresh));
    let run = p.run().expect("a run");
    assert_eq!(run.wave, 1);
    assert!(matches!(run.phase, Phase::Shop { .. }), "it opens with the shop: {:?}", run.phase);
}

/// A map changed with a fighter in (practice): until it's placed on the new one it stands where
/// it stood on the old, and that being by the new map's merchant gets it no trade. A trade asked
/// for along with the change is turned down.
#[test]
fn no_trading_from_where_we_stood_on_the_last_map() {
    let mut p = Party::new(5914, "javelinist", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && p.satchel().is_some());
    // Where the hold's merchant will be, while still on the crossing.
    let hold = MapId::Hold.map();
    let spot = hold.shop.expect("the hold has a merchant") + hold.shop_faces * 1.5;
    for _ in 0..5 {
        place(&mut p.server, 1, spot);
        p.update();
    }
    p.ask(RoomRequest::SetMap(MapId::Hold));
    p.ask(RoomRequest::Buy(Item::EchoStone));
    p.until(Duration::from_secs(5), "on the hold, the trade answered", |p| {
        if p.room().is_some_and(|r| r.map == MapId::Crossing) {
            place(&mut p.server, 1, spot);
        }
        p.room().is_some_and(|r| r.map == MapId::Hold) && (notice(p).is_some() || p.satchel().is_some_and(|s| s.level(Item::EchoStone) > 0))
    });
    let end = Instant::now() + Duration::from_millis(300);
    while Instant::now() < end {
        p.update();
    }
    assert_eq!(p.satchel().unwrap().level(Item::EchoStone), 0, "traded from where we stood on the last map");
    assert_eq!(notice(&p).as_deref(), Some("You've only just got here"));
    // Placed, and walked up to the merchant: trading as ever.
    p.to_the_shop();
    p.ask(RoomRequest::Buy(Item::EchoStone));
    p.until(Duration::from_secs(3), "given the echo stone", |p| p.satchel().is_some_and(|s| s.level(Item::EchoStone) == 1));
}

/// Monsters standing in waded water are moved as on open ground: two put on one spot in it are
/// nudged apart, and a javelin's hit knocks one back, neither out of the water.
#[test]
fn monsters_in_waded_water_spread_out_and_are_knocked_back() {
    use arena_shared::map::{Map, Tile};
    let map = MapId::Crossing.map();
    assert!(map.wades, "the Crossing's water isn't waded");
    // Water with water all round it (whoever is moved a little there is still in it), and a
    // spot a throw away to hit it from, as deep in the water (a level throw from the bank
    // would fly over one standing down in it), nothing between.
    let water = |t: IVec2| map.get(t) == Tile::Water && map.routable(t);
    let ways = [Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y];
    let (pool, me, way) = map
        .tiles()
        .filter(|&(t, _)| (-1..=1).all(|dy| (-1..=1).all(|dx| water(t + IVec2::new(dx, dy)))))
        .find_map(|(t, _)| {
            let pool = Map::center(t);
            ways.into_iter().find_map(|way| {
                let me = pool - way * 3.0;
                let level = water(Map::tile_of(me)) && (map.height_at(me) - map.height_at(pool)).abs() < 0.1;
                (level && map.shot_clear((me, map.height_at(me)), (pool, map.height_at(pool)))).then_some((pool, me, way))
            })
        })
        .expect("water to stand monsters in, and somewhere to hit them from");
    let mut p = Party::new(5915, "javelinist", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && player::<Health>(&mut p.server, 1).is_some());
    // Two zombies, placed well away from the throw's line, then stood in the water on one spot.
    let aside = map
        .tiles()
        .map(|(t, _)| Map::center(t))
        .find(|at| map.walkable_at(*at) && (*at - me).dot(way).abs() > 12.0 && (*at - me).perp_dot(way).abs() > 6.0)
        .expect("open ground off the throw's line");
    p.ask(RoomRequest::PlaceZombies { at: aside, count: 2 });
    let zombies = |p: &mut Party| {
        let world = p.server.world_mut();
        world.query::<(Entity, &Team)>().iter(world).filter(|(_, t)| t.0 == ZOMBIES).map(|(e, _)| e).collect::<Vec<_>>()
    };
    p.until(Duration::from_secs(3), "two zombies", |p| zombies(p).len() == 2);
    let zombies = zombies(&mut p);
    // Frozen to the spot (they don't walk, but what moves them still does), and kept whole.
    let stand = |p: &mut Party, put: &[(Entity, Vec2)]| {
        let world = p.server.world_mut();
        for zombie in &zombies {
            let mut z = world.entity_mut(*zombie);
            z.get_mut::<Chilled>().unwrap().rooted = Span { from: 0, until: u32::MAX };
            let max = z.get::<MaxHealth>().unwrap().0;
            z.get_mut::<Health>().unwrap().0 = max;
        }
        for (zombie, at) in put {
            world.entity_mut(*zombie).get_mut::<Pos>().unwrap().0 = *at;
        }
        place(&mut p.server, 1, me);
    };
    let at = |p: &mut Party, zombie: Entity| p.server.world().get::<Pos>(zombie).unwrap().0;
    for _ in 0..10 {
        stand(&mut p, &[(zombies[0], pool), (zombies[1], pool)]);
        p.update();
    }
    p.until(Duration::from_secs(5), "the two nudged apart", |p| {
        stand(p, &[]);
        at(p, zombies[0]).distance(at(p, zombies[1])) > 0.4
    });
    for zombie in &zombies {
        assert!(water(Map::tile_of(at(&mut p, *zombie))), "nudged out of the water: {}", at(&mut p, *zombie));
    }
    // One alone in the water, the other back out of the way: our javelin knocks it back along
    // its flight.
    for _ in 0..30 {
        stand(&mut p, &[(zombies[0], pool), (zombies[1], aside)]);
        p.update();
    }
    p.until(Duration::from_secs(8), "the one in the water knocked back", |p| {
        stand(p, &[]);
        // Fire is a click the server uses up: keep clicking until the throw goes off.
        set_input(&mut p.client, PlayerInput { aim: way, fire: true, ..default() });
        (at(p, zombies[0]) - pool).dot(way) > 0.2
    });
    set_input(&mut p.client, PlayerInput::default());
    let pushed = at(&mut p, zombies[0]);
    assert!(water(Map::tile_of(pushed)), "knocked out of the water: {pushed}");
}

/// A fighter spawned in the frame a trade is asked for (a class tried on in practice) stands
/// where it's spawned till it's placed, which on the crossing is by the merchant: no trade from
/// there.
#[test]
fn no_trading_before_a_fresh_fighter_is_placed() {
    let mut p = Party::new(5916, "javelinist", false);
    p.ask(RoomRequest::Practice(MapId::Crossing));
    p.until(Duration::from_secs(10), "practicing", |p| p.room().is_some_and(|r| r.practice) && p.satchel().is_some());
    p.client.world_mut().resource_mut::<ChosenClass>().0 = Some(class_id("revenant"));
    p.ask(RoomRequest::Buy(Item::EchoStone));
    p.until(Duration::from_secs(5), "the trade answered", |p| notice(p).is_some() || p.satchel().is_some_and(|s| s.level(Item::EchoStone) > 0));
    assert_eq!(notice(&p).as_deref(), Some("You've only just got here"));
    p.until(Duration::from_secs(5), "the revenant in", |p| player::<ClassId>(&mut p.server, 1) == Some(class_id("revenant")));
    assert_eq!(p.satchel().map_or(0, |s| s.level(Item::EchoStone)), 0, "traded before being placed");
}
