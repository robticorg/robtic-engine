//! Robtic Engine — AutoMod as its own service.
//!
//! It opens its **own** Discord gateway connection with the System bot's token, so protection keeps running while the
//! System bot restarts. It reads what the dashboard saved (MongoDB), keeps strikes in Redis, and hands warn / mute /
//! jail records to the System bot through a Redis queue.
//!
//! Starts in **dry-run** (logs what it would do) unless `ENGINE_DRY_RUN=0`; and AutoMod is off for every server
//! until the server turns it on.

mod api;
mod config;
mod counters;
mod planner;
mod plugins;
mod process;
mod secure_config;
mod store;

use anyhow::Result;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use twilight_cache_inmemory::{DefaultInMemoryCache, ResourceType};
use twilight_gateway::{create_recommended, CloseFrame, Config as GatewayConfig, Event, EventTypeFlags, Intents, Shard, StreamExt as _};
use twilight_http::Client;
use robtic_rules::When;

const EVENTS: EventTypeFlags = EventTypeFlags::READY
    .union(EventTypeFlags::GUILD_CREATE)
    .union(EventTypeFlags::GUILD_DELETE)
    .union(EventTypeFlags::GUILD_UPDATE)
    .union(EventTypeFlags::ROLE_CREATE)
    .union(EventTypeFlags::ROLE_UPDATE)
    .union(EventTypeFlags::ROLE_DELETE)
    .union(EventTypeFlags::CHANNEL_CREATE)
    .union(EventTypeFlags::CHANNEL_UPDATE)
    .union(EventTypeFlags::CHANNEL_DELETE)
    .union(EventTypeFlags::MESSAGE_CREATE)
    .union(EventTypeFlags::MESSAGE_UPDATE)
    .union(EventTypeFlags::MEMBER_ADD)
    .union(EventTypeFlags::MEMBER_UPDATE);

/// Also needed once plugins run.
const PLUGIN_EVENTS: EventTypeFlags = EventTypeFlags::MEMBER_REMOVE
    .union(EventTypeFlags::INTERACTION_CREATE)
    .union(EventTypeFlags::REACTION_ADD)
    .union(EventTypeFlags::REACTION_REMOVE)
    .union(EventTypeFlags::VOICE_STATE_UPDATE);

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,twilight_gateway=warn,twilight_http_ratelimiting=warn".into())).init();
    let mut cfg = config::Config::from_env()?;
    tracing::info!(dry_run = cfg.dry_run, "Robtic Engine {} starting", env!("CARGO_PKG_VERSION"));
    if let Some(store) = &cfg.config_store {
        match secure_config::read_env(&store.uri, &store.key, &store.collection, &store.bot, &store.token_key).await {
            Ok(Some(token)) => {
                cfg.discord_token = token;
                tracing::info!("using the token saved in the admin console ({}/{})", store.bot, store.token_key);
            }
            Ok(None) => tracing::info!("no token in the admin console's config store — using the environment"),
            Err(e) => tracing::warn!("reading the config store failed ({e}) — using the environment"),
        }
    }
    anyhow::ensure!(!cfg.discord_token.is_empty(), "no Discord token: set ENGINE_DISCORD_TOKEN, or ROBTIC_CONFIG_MONGO_URI + ROBTIC_CONFIG_KEY");

    let mongo = mongodb::Client::with_uri_str(&cfg.mongodb_uri).await?;
    let db = mongo.default_database().unwrap_or_else(|| mongo.database("robtic"));
    let redis = match &cfg.redis_url {
        Some(url) => match redis::Client::open(url.as_str())?.get_multiplexed_async_connection().await {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!("Redis unavailable — strikes and the moderation queue are off: {e}");
                None
            }
        },
        None => None,
    };

    let plugin_mode = plugins::Mode::from_env();
    tracing::info!(mode = ?plugin_mode, "Robtic Rules plugins");
    let plugins = plugins::Plugins::new(plugin_mode, db.clone(), redis.clone());

    let http = Arc::new(Client::new(cfg.discord_token.clone()));
    let cache = Arc::new(DefaultInMemoryCache::builder().resource_types(ResourceType::GUILD | ResourceType::ROLE | ResourceType::CHANNEL).build());
    let engine = Arc::new(process::Engine::new(http.clone(), cache.clone(), store::Store::new(db), counters::Counters::new(redis), plugins, cfg.dry_run));

    if plugin_mode != plugins::Mode::Off {
        // Who the engine is (its own messages never start plugins) and its application (commands, follow-ups).
        match http.current_user_application().await {
            Ok(r) => match r.model().await {
                Ok(app) => {
                    let _ = engine.plugins.app_id.set(app.id.get());
                }
                Err(e) => tracing::warn!("reading the application failed: {e}"),
            },
            Err(e) => tracing::warn!("reading the application failed: {e}"),
        }
        if let Ok(r) = http.current_user().await {
            if let Ok(me) = r.model().await {
                let _ = engine.plugins.bot_id.set(me.id.get());
            }
        }
        tokio::spawn(plugins::timer_loop(engine.clone()));
        tokio::spawn(plugins::command_sync_loop(engine.clone()));
        tokio::spawn(plugins::schedule_loop(engine.clone()));
        tokio::spawn(plugins::tag_sweep(engine.clone()));
    }

    // Discord's own AutoMod rules (spam, mention spam, word presets) for the templates that ask for them.
    tokio::spawn(planner::run(engine.clone()));

    // Internal API.
    let listener = tokio::net::TcpListener::bind(&cfg.http_addr).await?;
    tracing::info!("internal API on {}", cfg.http_addr);
    let app = api::router(api::ApiState { engine: engine.clone(), token: cfg.internal_token.clone() });
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("internal API stopped: {e}");
        }
    });

    // Gateway: as many shards as Discord recommends for this token.
    let mut intents = Intents::GUILDS | Intents::GUILD_MESSAGES | Intents::MESSAGE_CONTENT | Intents::GUILD_MEMBERS;
    let events = if plugin_mode == plugins::Mode::Off { EVENTS } else { EVENTS.union(PLUGIN_EVENTS) };
    if plugin_mode != plugins::Mode::Off {
        intents |= Intents::GUILD_MESSAGE_REACTIONS | Intents::GUILD_VOICE_STATES;
    }
    let shards: Vec<Shard> = create_recommended(&http, GatewayConfig::new(cfg.discord_token.clone(), intents), |_, b| b.build()).await?.collect();
    let mut tasks = Vec::new();
    let senders: Vec<_> = shards.iter().map(|s| s.sender()).collect();
    for shard in shards {
        tasks.push(tokio::spawn(run_shard(shard, engine.clone(), cache.clone(), events)));
    }

    tokio::signal::ctrl_c().await.ok();
    tracing::info!("shutting down");
    for s in senders {
        let _ = s.close(CloseFrame::NORMAL);
    }
    for t in tasks {
        let _ = t.await;
    }
    Ok(())
}

async fn run_shard(mut shard: Shard, engine: Arc<process::Engine>, cache: Arc<DefaultInMemoryCache>, events: EventTypeFlags) {
    let id = shard.id().number();
    let plugins_on = engine.plugins.mode != plugins::Mode::Off;
    while let Some(item) = shard.next_event(events).await {
        let event = match item {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(shard = id, "gateway: {e}");
                continue;
            }
        };
        cache.update(&event);
        match event {
            Event::Ready(r) => {
                engine.connected.store(true, Ordering::Relaxed);
                tracing::info!(shard = id, guilds = r.guilds.len(), "connected as {}", r.user.name);
            }
            Event::MessageCreate(m) => {
                let engine = engine.clone();
                tokio::spawn(async move {
                    engine.on_message(&m.0, When::Message).await;
                    if plugins_on {
                        plugins::on_message(&engine, &m.0, false).await;
                    }
                });
            }
            // An edit is checked like a new message (so a bad word can't be edited in), without counting as one.
            Event::MessageUpdate(m) => {
                let engine = engine.clone();
                tokio::spawn(async move {
                    engine.on_message(&m.0, When::MessageEdit).await;
                    if plugins_on {
                        plugins::on_message(&engine, &m.0, true).await;
                    }
                });
            }
            Event::MemberUpdate(m) => {
                let engine = engine.clone();
                tokio::spawn(async move {
                    engine.on_member_update(&m).await;
                    if plugins_on {
                        plugins::on_member_update(&engine, &m).await;
                    }
                });
            }
            Event::MemberAdd(m) => {
                let engine = engine.clone();
                tokio::spawn(async move {
                    engine.on_member_join(&m).await;
                    if plugins_on {
                        plugins::on_member_add(&engine, &m).await;
                    }
                });
            }
            Event::MemberRemove(m) if plugins_on => {
                let engine = engine.clone();
                tokio::spawn(async move { plugins::on_member_remove(&engine, &m).await });
            }
            Event::InteractionCreate(i) if plugins_on => {
                let engine = engine.clone();
                tokio::spawn(async move { plugins::on_interaction(&engine, &i.0).await });
            }
            Event::ReactionAdd(r) if plugins_on => {
                let engine = engine.clone();
                tokio::spawn(async move { plugins::on_reaction(&engine, &r.0, true).await });
            }
            Event::VoiceStateUpdate(v) if plugins_on => {
                let engine = engine.clone();
                tokio::spawn(async move { plugins::on_voice(&engine, &v.0).await });
            }
            Event::ReactionRemove(r) if plugins_on => {
                let engine = engine.clone();
                tokio::spawn(async move { plugins::on_reaction(&engine, &r.0, false).await });
            }
            Event::GatewayClose(frame) => {
                engine.connected.store(false, Ordering::Relaxed);
                tracing::warn!(shard = id, "gateway closed: {frame:?}");
            }
            _ => {}
        }
    }
}
