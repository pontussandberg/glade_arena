//! Authoritative match server.
//!
//! Guests meet in rooms (`rooms.rs`); each room is its own arena, all in this one world. In a
//! started room, clients pick a class, then only send commands (`PlayerCommand`: walk, attack,
//! cast), each tick-stamped and held until its tick (`orders`). The server runs the shared sim,
//! decides hits, damage and crowd control against where everyone is now, and replicates the
//! result every tick. A client predicts only its own fighter's movement and attack timing
//! (`render::glide`); on everything else it takes the server's word.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use arena_shared::config::*;
use arena_shared::protocol::*;
use bevy::prelude::*;
use lightyear::netcode::NetcodeServer;
use lightyear::prelude::server::*;
use lightyear::prelude::*;

mod certs;
mod spawning;
use spawning::*;
mod orders;
use orders::*;
mod combat;
use combat::*;
mod casting;
use casting::*;
mod projectiles;
use projectiles::*;
mod pickups;
use pickups::*;
mod gates;
use gates::*;
mod dummies;
use dummies::*;
mod zombies;
use zombies::*;
mod brain;
use brain::*;
mod fx;
use fx::*;
mod items;
use items::*;
mod waves;
use waves::*;
mod replays;
use replays::*;
mod highscores;

pub mod logging;
pub mod rooms;

pub struct ServerSettings {
    pub port: u16,
    pub certificate: Certificate,
    /// The CSV file the leaderboards are kept in (`highscores`); none: only in memory.
    pub high_scores: Option<PathBuf>,
}

/// The TLS certificate WebTransport runs on.
pub enum Certificate {
    /// Made up at start, for local dev: valid 14 days, for localhost only. Browsers trust it by
    /// its SHA-256 digest, written to `digest_out` for the dev web page to fetch.
    SelfSigned { digest_out: Option<PathBuf> },
    /// A real certificate (deployed: the one Caddy gets from Let's Encrypt), as PEM files. Waited
    /// for if they're not there yet (Caddy may still be getting it), and when the certificate
    /// file changes (renewed), the server exits to be restarted with the new one once no one is in
    /// a room (or after a while regardless): a running WebTransport server can't swap
    /// certificates.
    Pem { cert: PathBuf, key: PathBuf },
}

/// A headless server app, ready to `run()` or to be stepped manually with `update()` in tests.
pub fn build_server_app(settings: ServerSettings) -> App {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins.set(bevy::app::ScheduleRunnerPlugin::run_loop(Duration::from_millis(2))),
        logging::log_plugin(),
        bevy::state::app::StatesPlugin,
    ));
    app.add_plugins(ServerPlugins { tick_duration: TICK_DURATION });
    app.add_plugins(ServerGamePlugin);
    app.world_mut().resource_mut::<rooms::Lobby>().scores = highscores::HighScores::load(settings.high_scores.clone());
    spawn_server_entity(&mut app, settings);
    app
}

fn spawn_server_entity(app: &mut App, settings: ServerSettings) {
    let identity = certs::identity(app, settings.certificate);

    let addr = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), settings.port);
    info!(
        port = settings.port,
        tick_hz = TICK_HZ,
        protocol = format!("{PROTOCOL_ID:#018x}"),
        version = env!("CARGO_PKG_VERSION"),
        "server starting"
    );
    app.world_mut().spawn((
        Name::from("Server"),
        Server::new(None),
        NetcodeServer::new(NetcodeConfig {
            protocol_id: PROTOCOL_ID,
            private_key: DEV_PRIVATE_KEY,
            ..default()
        }),
        LocalAddr(addr),
        WebTransportServerIo { certificate: identity },
    ));
    app.add_systems(Startup, |mut commands: Commands, server: Single<Entity, With<Server>>| {
        commands.trigger(Start { entity: server.into_inner() });
    });
}

pub struct ServerGamePlugin;

impl Plugin for ServerGamePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins((ProtocolPlugin, RoomPlugin, logging::LoggingPlugin, rooms::RoomsPlugin));
        app.insert_resource(ReplicationMetadata::new(SEND_INTERVAL));
        app.add_observer(on_new_link);
        app.init_resource::<Rifts>();
        app.init_resource::<HitLog>().init_resource::<Barrages>().init_resource::<Pending>().init_resource::<Zones>();
        app.init_resource::<Fields>().init_resource::<Deeds>();
        // As soon as they're received, before this frame's ticks run.
        app.add_systems(PreUpdate, apply_commands.after(MessageSystems::Receive));
        app.add_systems(
            FixedUpdate,
            (
                (enlist, think, do_deeds, take_due_orders, record_inputs, drive_replays, move_players, fall_into_chasms, shove, press_apart, spread_out, walk_dummies, stand_unwalked, take_pickups, use_gates).chain(),
                (attack, use_abilities, move_projectiles, resolve_projectile_hits, burn_rifts, tick_items, react).chain(),
                (rooms::count_kills, feed_frenzy, fall, revive, pay_bounties, restore_dummies, respawn, count_down_respawns, bury_zombies, raise_zombies).chain(),
                (run_waves, shelter, sync_satchels, place_players, use_up_clicks, close_rifts, end_fx).chain(),
            )
                .chain(),
        );
        // Also every frame, so players who join between fixed ticks are placed before their
        // first replication.
        app.add_systems(Update, place_players.after(rooms::RoomSystems));
    }
}
