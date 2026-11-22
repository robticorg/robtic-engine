//! Robtic Rules plugins on the engine (Documents/plugins.md §5, robtic_rules.md §21).
//!
//! ```text
//! gateway event ─► EventData ─► each installed plugin with a rule for it ─► rrl::eval::run ─► Outcome
//!                                 (its settings, its stored values)            │
//!                     storage (pluginstore) ◄─ writes ──────────────────────────┤
//!                     Discord / timers / queues ◄─ effects, in order ───────────┘
//! ```
//!
//! `ENGINE_PLUGINS` = `off` (default: nothing runs), `dry` (runs and logs what it would do, changes nothing) or `on`.
//! Interactions are answered here directly: the engine shares the System bot's token, and the bot ignores commands it
//! doesn't know and components without a handler. Only guild commands of installed plugins and components whose id
//! starts with `rrl:` are taken.

pub mod data;
pub mod discord;
pub mod timers;

use crate::counters::{now, Counters};
use crate::process::Engine;
use data::{GuildPlugins, Installed};
use discord::{message_json, EPHEMERAL};
use redis::aio::MultiplexedConnection;
use redis::AsyncCommands;
use rrl::ast::{Expr, ExprKind, Message as RrlMessage, Plugin, Stmt, TextPart};
use rrl::eval::{self, ChannelInfo, Counter, Effect, EventData, MemberInfo, MessageInfo, ServerInfo, Value, World};
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use timers::{Due, Timers};
use twilight_cache_inmemory::DefaultInMemoryCache;
use twilight_http::request::channel::reaction::RequestReactionType;
use twilight_model::application::interaction::application_command::CommandOptionValue;
use twilight_model::application::interaction::{Interaction, InteractionData};
use twilight_model::channel::message::component::ComponentType;
use twilight_model::channel::message::EmojiReactionType;
use twilight_model::channel::Message;
use twilight_model::gateway::payload::incoming::{MemberAdd, MemberRemove, MemberUpdate};
use twilight_model::gateway::GatewayReaction;
use twilight_model::guild::Permissions;
use twilight_model::id::marker::RoleMarker;
use twilight_model::id::Id;
use twilight_model::user::User;
use twilight_model::util::Timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Dry,
    On,
}

impl Mode {
    pub fn from_env() -> Mode {
        match std::env::var("ENGINE_PLUGINS").unwrap_or_default().trim().to_lowercase().as_str() {
            "on" | "1" | "true" => Mode::On,
            "dry" | "dry-run" => Mode::Dry,
            _ => Mode::Off,
        }
    }
}

static POINTS_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Per-minute limits per plugin and server (robtic_rules.md §24).
const LIMITS: [(&str, usize); 3] = [("send", 20), ("dm", 5), ("role", 30)];

#[derive(Clone)]
struct Seen {
    booster: bool,
    timed_out: bool,
    /// The server whose tag they wear ("" none); `None` until Discord was asked.
    tag: Option<String>,
}

pub struct Plugins {
    pub mode: Mode,
    pub data: data::Data,
    pub timers: Timers,
    redis: Option<MultiplexedConnection>,
    pub app_id: OnceLock<u64>,
    pub bot_id: OnceLock<u64>,
    /// Last boost / timeout state per member, so member updates can tell `boost` and `was_timed_out`.
    seen: Mutex<HashMap<(u64, u64), Seen>>,
    used: Mutex<HashMap<String, Vec<f64>>>,
    /// Who is in which voice channel since when, for `voice_leave`'s `minutes`.
    voice: Mutex<HashMap<(u64, u64), (u64, f64)>>,
}

impl Plugins {
    pub fn new(mode: Mode, db: mongodb::Database, redis: Option<MultiplexedConnection>) -> Self {
        Self { mode, data: data::Data::new(db), timers: Timers::new(redis.clone()), redis, app_id: OnceLock::new(), bot_id: OnceLock::new(), seen: Mutex::new(HashMap::new()), used: Mutex::new(HashMap::new()), voice: Mutex::new(HashMap::new()) }
    }

    fn within_limit(&self, guild: u64, plugin: &str, kind: &str) -> bool {
        let Some((_, max)) = LIMITS.iter().find(|(k, _)| *k == kind) else { return true };
        let t = now();
        let mut used = self.used.lock().unwrap();
        if used.len() > 50_000 {
            used.retain(|_, q| q.last().is_some_and(|x| t - x < 60.0));
        }
        let q = used.entry(format!("{guild}:{plugin}:{kind}")).or_default();
        q.retain(|x| t - x < 60.0);
        if q.len() >= *max {
            return false;
        }
        q.push(t);
        true
    }

    /// The tag a member wore when the engine last looked (kept in Redis, so a restart remembers it).
    async fn saved_tag(&self, guild: u64, user: u64) -> Option<String> {
        let mut r = self.redis.clone()?;
        r.hget(format!("robtic:plugins:tags:{guild}"), user).await.ok().flatten()
    }

    async fn has_saved_tags(&self, guild: u64) -> bool {
        let Some(mut r) = self.redis.clone() else { return false };
        r.exists(format!("robtic:plugins:tags:{guild}")).await.unwrap_or(false)
    }

    async fn save_tags(&self, guild: u64, tags: &[(u64, String)]) {
        if self.mode != Mode::On || tags.is_empty() {
            return;
        }
        let Some(mut r) = self.redis.clone() else { return };
        let key = format!("robtic:plugins:tags:{guild}");
        let _: Result<(), _> = r.hset_multiple(&key, tags).await;
    }

    async fn run_log(&self, guild: u64, plugin: &str, entry: Json) {
        let Some(mut r) = self.redis.clone() else { return };
        let key = format!("robtic:plugins:log:{guild}:{plugin}");
        let _: Result<(), _> = r.lpush(&key, entry.to_string()).await;
        let _: Result<(), _> = r.ltrim(&key, 0, 199).await;
        let _: Result<(), _> = r.expire(&key, 30 * 86_400).await;
    }
}

// ── members ───────────────────────────────────────────────────────────────────────────────────────

fn secs(t: Option<Timestamp>) -> Option<f64> {
    t.map(|t| t.as_secs() as f64)
}

fn created_at(user: u64) -> f64 {
    ((user >> 22) + 1_420_070_400_000) as f64 / 1000.0
}

struct Raw<'a> {
    user: &'a User,
    nick: Option<&'a str>,
    roles: &'a [Id<RoleMarker>],
    joined: Option<Timestamp>,
    premium: Option<Timestamp>,
    timeout: Option<Timestamp>,
    perms: Option<Permissions>,
}

/// A user's picture on Discord's CDN (their default one when they have none).
fn avatar_url(user: &User) -> String {
    match &user.avatar {
        Some(h) => format!("https://cdn.discordapp.com/avatars/{}/{h}.png?size=256", user.id.get()),
        None => format!("https://cdn.discordapp.com/embed/avatars/{}.png", (user.id.get() >> 22) % 6),
    }
}

fn member_info(cache: &DefaultInMemoryCache, guild: u64, m: Raw<'_>) -> MemberInfo {
    let owner = cache.guild(Id::new(guild)).is_some_and(|g| g.owner_id() == m.user.id);
    let admin_role = m.roles.iter().any(|r| cache.role(*r).is_some_and(|x| x.permissions.contains(Permissions::ADMINISTRATOR)));
    let t = now();
    MemberInfo {
        id: m.user.id.get().to_string(),
        name: m.nick.map(str::to_string).or_else(|| m.user.global_name.clone()).unwrap_or_else(|| m.user.name.clone()),
        avatar: avatar_url(m.user),
        is_bot: m.user.bot,
        is_admin: owner || admin_role || m.perms.is_some_and(|p| p.contains(Permissions::ADMINISTRATOR)),
        is_booster: m.premium.is_some(),
        timed_out: secs(m.timeout).is_some_and(|u| u > t),
        was_timed_out: false,
        tag: String::new(),
        tag_before: String::new(),
        created_at: created_at(m.user.id.get()),
        joined_at: secs(m.joined).unwrap_or(t),
        roles: m.roles.iter().map(|r| r.get().to_string()).collect(),
        level: 0.0,
        warnings: 0.0,
    }
}

fn bare_member(user: &User) -> MemberInfo {
    MemberInfo { id: user.id.get().to_string(), name: user.global_name.clone().unwrap_or_else(|| user.name.clone()), avatar: avatar_url(user), is_bot: user.bot, created_at: created_at(user.id.get()), joined_at: now(), ..Default::default() }
}

async fn fetch_member(e: &Engine, guild: u64, user: u64) -> Option<MemberInfo> {
    let m = e.http.guild_member(Id::new(guild), Id::new(user)).await.ok()?.model().await.ok()?;
    Some(member_info(&e.cache, guild, Raw { user: &m.user, nick: m.nick.as_deref(), roles: &m.roles, joined: m.joined_at, premium: m.premium_since, timeout: m.communication_disabled_until, perms: None }))
}

// ── the world a run reads ─────────────────────────────────────────────────────────────────────────

struct EngineWorld<'a> {
    now: f64,
    guild: u64,
    server: ServerInfo,
    members: &'a HashMap<String, MemberInfo>,
    cache: &'a DefaultInMemoryCache,
    counters: &'a Counters,
    stores: HashMap<String, BTreeMap<String, Json>>,
    server_store: BTreeMap<String, Json>,
    tops: HashMap<String, Vec<(String, f64)>>,
    /// The event member's strikes by name (times), read before the run.
    strikes: HashMap<String, Vec<f64>>,
    /// The event row's `store row.…` values.
    row_store: BTreeMap<String, Json>,
}

fn id(s: &str) -> Option<u64> {
    s.parse().ok().filter(|v| *v > 0)
}

impl World for EngineWorld<'_> {
    fn now(&self) -> f64 {
        self.now
    }
    fn server(&self) -> ServerInfo {
        self.server.clone()
    }
    fn member(&self, id: &str) -> Option<MemberInfo> {
        self.members.get(id).cloned()
    }
    fn channel(&self, cid: &str) -> Option<ChannelInfo> {
        let c = self.cache.channel(Id::new(id(cid)?))?;
        Some(ChannelInfo { id: cid.to_string(), name: c.name.clone().unwrap_or_default(), is_nsfw: c.nsfw.unwrap_or(false) })
    }
    fn member_store(&self, id: &str) -> BTreeMap<String, Json> {
        self.stores.get(id).cloned().unwrap_or_default()
    }
    fn server_store(&self) -> BTreeMap<String, Json> {
        self.server_store.clone()
    }
    fn row_store(&self, _row: &str) -> BTreeMap<String, Json> {
        self.row_store.clone()
    }
    fn top(&self, key: &str, n: usize) -> Vec<(String, f64)> {
        self.tops.get(key).map(|t| t.iter().take(n).cloned().collect()).unwrap_or_default()
    }
    fn count(&self, c: Counter<'_>) -> f64 {
        match c {
            Counter::MemberMessages { member, secs } => id(member).map(|m| self.counters.member_messages(self.guild, m, secs)).unwrap_or(0.0),
            Counter::ChannelMessages { channel, secs } => id(channel).map(|c| self.counters.channel_messages(c, secs)).unwrap_or(0.0),
            Counter::ServerJoins { secs } => self.counters.joins(self.guild, secs),
            // Read before the run for the event's member (the same strikes AutoMod keeps).
            Counter::Strikes { name, secs, .. } => self.strikes.get(name).map(|v| v.iter().filter(|t| self.now - **t <= secs).count() as f64).unwrap_or(0.0),
        }
    }
}

fn server_info(cache: &DefaultInMemoryCache, guild: u64, language: &str) -> ServerInfo {
    let mut s = ServerInfo { id: guild.to_string(), language: language.to_string(), ..Default::default() };
    if let Some(g) = cache.guild(Id::new(guild)) {
        s.name = g.name().to_string();
        s.member_count = g.member_count().unwrap_or(0) as f64;
        s.boosts = g.premium_subscription_count().unwrap_or(0) as f64;
        s.boost_level = u8::from(g.premium_tier()) as f64;
    }
    s
}

/// What the rules this event runs read that costs a lookup: `top(…)` rankings, `member.level`,
/// `member.warnings` and `strikes("name", …)`.
#[derive(Default, Debug, PartialEq)]
struct Needs {
    tops: Vec<String>,
    level: bool,
    warnings: bool,
    strikes: Vec<String>,
}

fn needs(p: &Plugin, ev: &EventData) -> Needs {
    let mut n = Needs::default();
    let mut look = |e: &Expr| match &e.kind {
        ExprKind::Top { field, .. } => {
            if let ExprKind::Field { name, .. } = &field.kind {
                if !n.tops.contains(name) {
                    n.tops.push(name.clone());
                }
            }
        }
        ExprKind::Field { name, .. } if name == "level" => n.level = true,
        ExprKind::Field { name, .. } if name == "warnings" => n.warnings = true,
        ExprKind::Call { func, args } => {
            if let (ExprKind::Field { name, .. }, Some(Expr { kind: ExprKind::Text { parts }, .. })) = (&func.kind, args.first()) {
                if name == "strikes" {
                    if let [TextPart::Lit { v }] = parts.as_slice() {
                        if !n.strikes.contains(v) {
                            n.strikes.push(v.clone());
                        }
                    }
                }
            }
        }
        _ => {}
    };
    for r in p.rules.iter().filter(|r| rule_matches(r, ev)) {
        if let Some(c) = &r.conditions {
            walk(c, &mut look);
        }
        walk_stmts(&r.then, &mut look);
    }
    // Checks are named conditions any rule may use.
    for c in &p.checks {
        walk(&c.expr, &mut look);
    }
    n
}

fn rule_matches(r: &rrl::ast::Rule, ev: &EventData) -> bool {
    r.when.kind == ev.kind && (r.when.arg.is_none() || r.when.arg == ev.name)
}

fn walk_stmts(list: &[Stmt], f: &mut dyn FnMut(&Expr)) {
    for s in list {
        match s {
            Stmt::Let { value, .. } => walk(value, f),
            Stmt::Set { target, value, .. } => {
                walk(target, f);
                walk(value, f);
            }
            Stmt::Clear { target, .. } => walk(target, f),
            Stmt::If { cond, then, otherwise, .. } => {
                walk(cond, f);
                walk_stmts(then, f);
                walk_stmts(otherwise, f);
            }
            Stmt::Action(a) => {
                for e in [&a.value, &a.extra, &a.target, &a.duration].into_iter().flatten() {
                    walk(e, f);
                }
                match &a.message {
                    Some(RrlMessage::Text { text }) => walk(text, f),
                    Some(RrlMessage::Embed { fields }) | Some(RrlMessage::Components { fields }) => fields.iter().for_each(|x| walk(&x.value, f)),
                    None => {}
                }
            }
        }
    }
}

fn walk(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    match &e.kind {
        ExprKind::Text { parts } => parts.iter().for_each(|p| {
            if let TextPart::Expr { e } = p {
                walk(e, f)
            }
        }),
        ExprKind::Bilingual { en, ar } => {
            walk(en, f);
            walk(ar, f);
        }
        ExprKind::Field { base, .. } => walk(base, f),
        ExprKind::Call { func, args } => {
            walk(func, f);
            args.iter().for_each(|a| walk(a, f));
        }
        ExprKind::List { items } => items.iter().for_each(|a| walk(a, f)),
        ExprKind::Neg { expr } | ExprKind::Not { expr } | ExprKind::Group { expr } => walk(expr, f),
        ExprKind::Binary { left, right, .. } => {
            walk(left, f);
            walk(right, f);
        }
        ExprKind::IfElse { cond, then, otherwise } => {
            walk(cond, f);
            walk(then, f);
            walk(otherwise, f);
        }
        _ => {}
    }
}

// ── running ───────────────────────────────────────────────────────────────────────────────────────

/// Where the event came from: what `reply`, `react` and `delete` act on.
#[derive(Clone)]
pub enum Origin {
    None,
    Message { channel: u64, message: u64 },
    Interaction { id: u64, token: String, component: bool },
}

#[derive(Default)]
struct Responder {
    answered: bool,
}

/// Runs every installed plugin (or only `only`) that has a rule for this event.
pub async fn dispatch(e: &Arc<Engine>, guild: u64, ev: EventData, members: HashMap<String, MemberInfo>, origin: Origin, only: Option<String>) {
    let p = &e.plugins;
    if p.mode == Mode::Off {
        return;
    }
    let gp = match p.data.guild(guild).await {
        Ok(g) => g,
        Err(err) => return tracing::warn!(guild, "loading plugins failed: {err}"),
    };
    let mut responder = Responder::default();
    for inst in gp.list.iter().filter(|i| only.as_deref().is_none_or(|o| o == i.plugin_id)) {
        if !inst.plugin.rules.iter().any(|r| rule_matches(r, &ev)) {
            continue;
        }
        if let Err(err) = run_one(e, guild, &gp, inst, &ev, &members, &origin, &mut responder).await {
            tracing::warn!(guild, plugin = %inst.plugin_id, event = %ev.kind, "plugin run failed: {err}");
        }
    }
    // Discord needs an answer to every interaction.
    if let (Origin::Interaction { id, token, component }, false, Mode::On) = (&origin, responder.answered, p.mode) {
        let body = if *component { json!({ "type": 6 }) } else { json!({ "type": 4, "data": { "content": "✅", "flags": EPHEMERAL } }) };
        let _ = discord::interaction_callback(&e.http, *id, token, &body).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_one(e: &Arc<Engine>, guild: u64, gp: &GuildPlugins, inst: &Installed, ev: &EventData, members: &HashMap<String, MemberInfo>, origin: &Origin, responder: &mut Responder) -> anyhow::Result<()> {
    let p = &e.plugins;
    let ids: Vec<String> = members.keys().cloned().chain(ev.member.clone()).collect();
    let stores = p.data.member_stores(guild, &inst.plugin_id, &ids).await?;
    let server_store = p.data.server_store(guild, &inst.plugin_id).await?;
    let need = needs(&inst.plugin, ev);
    let mut tops = HashMap::new();
    let mut members = members.clone();
    let mut strikes = HashMap::new();
    if let Some(m) = ev.member.as_deref().and_then(id) {
        if let Some(info) = members.get_mut(&m.to_string()) {
            if need.level {
                info.level = p.data.level(guild, m).await;
            }
            if need.warnings {
                info.warnings = p.data.warnings(guild, m).await;
            }
        }
        if !need.strikes.is_empty() {
            strikes = e.counters.strikes(guild, m, &need.strikes).await;
        }
    }
    for key in need.tops {
        let rows = p.data.top(guild, &inst.plugin_id, &key, 25).await?;
        for (m, _) in &rows {
            // A name for the line without asking Discord 25 times: a mention shows as their name.
            members.entry(m.clone()).or_insert_with(|| MemberInfo { id: m.clone(), name: format!("<@{m}>"), ..Default::default() });
        }
        tops.insert(key, rows);
    }
    let row_store = match ev.row.get(eval::ROW_ID) {
        Some(Value::Text(r)) if !r.is_empty() => p.data.row_store(guild, &inst.plugin_id, r).await?,
        _ => BTreeMap::new(),
    };
    let world = EngineWorld { now: now(), guild, server: server_info(&e.cache, guild, &gp.language), members: &members, cache: &e.cache, counters: &e.counters, stores, server_store, tops, strikes, row_store };
    let out = eval::run(&inst.plugin, &inst.settings, &world, ev);
    let entry = json!({
        "at": now(),
        "version": inst.version,
        "event": ev.kind,
        "name": ev.name,
        "member": ev.member,
        "dryRun": p.mode == Mode::Dry,
        "log": out.log,
        "effects": out.effects.iter().map(|x| x.test_word()).collect::<Vec<_>>(),
        "steps": out.steps,
    });
    if p.mode == Mode::Dry {
        tracing::info!(guild, plugin = %inst.plugin_id, event = %ev.kind, effects = ?out.effects, writes = ?(&out.member_writes, &out.server_writes), "DRY RUN — plugin would act");
        p.run_log(guild, &inst.plugin_id, entry).await;
        return Ok(());
    }
    p.data.write(guild, &inst.plugin_id, &out).await?;
    let mut errors = vec![];
    for fx in &out.effects {
        if let Err(err) = perform(e, guild, &inst.plugin_id, origin, responder, fx).await {
            errors.push(format!("{}: {err}", fx.test_word()));
        }
    }
    let mut entry = entry;
    if !errors.is_empty() {
        entry["errors"] = json!(errors);
    }
    p.run_log(guild, &inst.plugin_id, entry).await;
    if !out.effects.is_empty() {
        e.actions.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(())
}

/// Roles a plugin may give or take: known, not managed by an integration, not @everyone, no Administrator.
fn safe_role(e: &Engine, guild: u64, role: u64) -> bool {
    role != guild && e.cache.role(Id::new(role)).is_some_and(|r| !r.managed && !r.permissions.contains(Permissions::ADMINISTRATOR))
}

async fn perform(e: &Arc<Engine>, guild: u64, plugin: &str, origin: &Origin, responder: &mut Responder, fx: &Effect) -> anyhow::Result<()> {
    let p = &e.plugins;
    let http = &e.http;
    let limited = |kind: &str| -> anyhow::Result<()> {
        if p.within_limit(guild, plugin, kind) {
            Ok(())
        } else {
            anyhow::bail!("over the per-minute limit, skipped")
        }
    };
    match fx {
        Effect::Reply { message, private, delete_after } => match origin {
            Origin::Interaction { id, token, .. } => {
                let body = message_json(plugin, message, if *private { EPHEMERAL } else { 0 });
                if responder.answered {
                    let app = *p.app_id.get().ok_or_else(|| anyhow::anyhow!("application id not known yet"))?;
                    discord::followup(http, app, token, &body).await?;
                } else {
                    discord::interaction_callback(http, *id, token, &json!({ "type": 4, "data": body })).await?;
                    responder.answered = true;
                }
            }
            Origin::Message { channel, message: mid } => {
                limited("send")?;
                let mut body = message_json(plugin, message, 0);
                body["message_reference"] = json!({ "message_id": mid.to_string(), "fail_if_not_exists": false });
                let sent = discord::create_message(http, *channel, &body).await?;
                if let (Some(s), Some(sid)) = (delete_after, sent["id"].as_str().and_then(|x| x.parse::<u64>().ok())) {
                    let http = e.http.clone();
                    let (channel, s) = (*channel, s.clamp(1.0, 3600.0) as u64);
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(s)).await;
                        let _ = http.delete_message(Id::new(channel), Id::new(sid)).await;
                    });
                }
            }
            Origin::None => {}
        },
        Effect::Send { channel, message, keep } => {
            let c = id(channel).ok_or_else(|| anyhow::anyhow!("not a channel"))?;
            let body = message_json(plugin, message, 0);
            // `send … as row.post`: edit the message kept there; if it's gone, post again and keep the new one.
            if let Some(k) = keep {
                if let Some((kc, km)) = k.existing.as_deref().and_then(|r| r.split_once('/')).and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))) {
                    if discord::edit_message(http, kc, km, &body).await.is_ok() {
                        return Ok(());
                    }
                }
                limited("send")?;
                let sent = discord::create_message(http, c, &body).await?;
                if let Some(mid) = sent["id"].as_str() {
                    p.data.keep(guild, plugin, &k.scope, &k.owner, &k.key, &format!("{c}/{mid}")).await?;
                }
                return Ok(());
            }
            limited("send")?;
            discord::create_message(http, c, &body).await?;
        }
        Effect::Update { message } => {
            if let (Origin::Interaction { id, token, component: true }, false) = (origin, responder.answered) {
                discord::interaction_callback(http, *id, token, &json!({ "type": 7, "data": message_json(plugin, message, 0) })).await?;
                responder.answered = true;
            }
        }
        Effect::DeleteMessage { reference } => {
            if let Some((kc, km)) = reference.split_once('/').and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))) {
                // Already deleted by hand is fine.
                let _ = http.delete_message(Id::new(kc), Id::new(km)).await;
            }
        }
        Effect::Dm { member, message } => {
            limited("dm")?;
            let u = id(member).ok_or_else(|| anyhow::anyhow!("not a member"))?;
            // Closed DMs are normal: skipped, as the language says.
            let _ = discord::dm(http, u, &message_json(plugin, message, 0)).await;
        }
        Effect::React { emoji } => {
            if let Origin::Message { channel, message } = origin {
                let r = RequestReactionType::Unicode { name: emoji };
                http.create_reaction(Id::new(*channel), Id::new(*message), &r).await?;
            }
        }
        Effect::GiveRole { member, role, for_secs } => {
            let (u, r) = (id(member).ok_or_else(|| anyhow::anyhow!("not a member"))?, id(role).ok_or_else(|| anyhow::anyhow!("not a role"))?);
            anyhow::ensure!(safe_role(e, guild, r), "the role {r} can't be given by a plugin");
            limited("role")?;
            http.add_guild_member_role(Id::new(guild), Id::new(u), Id::new(r)).await?;
            if let Some(s) = for_secs {
                p.timers.start(&Due::Role { guild, member: u, role: r }, now() + s).await;
            }
        }
        Effect::TakeRole { member, role } => {
            let (u, r) = (id(member).ok_or_else(|| anyhow::anyhow!("not a member"))?, id(role).ok_or_else(|| anyhow::anyhow!("not a role"))?);
            anyhow::ensure!(safe_role(e, guild, r), "the role {r} can't be taken by a plugin");
            limited("role")?;
            http.remove_guild_member_role(Id::new(guild), Id::new(u), Id::new(r)).await?;
        }
        Effect::GivePoints { member, amount, reason } => {
            // The System bot gives them (its daily caps apply) when it drains this queue.
            // A unique id: the bot pays each record once even if it's read twice.
            let rid = format!("{guild}:{plugin}:{member}:{}:{}", (now() * 1e6) as u64, POINTS_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
            let record = json!({ "id": rid, "guildId": guild.to_string(), "userId": member, "amount": amount, "reason": reason, "pluginId": plugin, "at": now() });
            if let Some(mut r) = p.redis.clone() {
                r.lpush::<_, _, ()>("robtic:plugins:points", record.to_string()).await?;
            }
        }
        Effect::StartTimer { name, member, after } => {
            let u = if member == eval::SERVER_TIMER { 0 } else { id(member).ok_or_else(|| anyhow::anyhow!("not a member"))? };
            anyhow::ensure!(p.timers.available(), "timers need Redis");
            p.timers.start(&Due::Timer { guild, plugin: plugin.to_string(), member: u, name: name.clone() }, now() + after).await;
        }
        Effect::StopTimer { name, member } => {
            let u = if member == eval::SERVER_TIMER { 0 } else { id(member).ok_or_else(|| anyhow::anyhow!("not a member"))? };
            p.timers.stop(&Due::Timer { guild, plugin: plugin.to_string(), member: u, name: name.clone() }).await;
        }
        Effect::ShowForm { id: form, title, fields } => {
            if let (Origin::Interaction { id, token, .. }, false) = (origin, responder.answered) {
                discord::interaction_callback(http, *id, token, &discord::modal_json(plugin, form, title, fields)).await?;
                responder.answered = true;
            }
        }
        Effect::Delete => {
            if let Origin::Message { channel, message } = origin {
                http.delete_message(Id::new(*channel), Id::new(*message)).await?;
            }
        }
        Effect::Warn { member, reason } | Effect::Jail { member, reason } => {
            let kind = if matches!(fx, Effect::Warn { .. }) { "warn" } else { "jail" };
            queue_moderation(e, guild, plugin, member, kind, 0.0, reason.as_deref()).await;
        }
        Effect::Mute { member, secs, reason } => queue_moderation(e, guild, plugin, member, "mute", *secs, reason.as_deref()).await,
        Effect::Timeout { member, secs, reason } => {
            let u = id(member).ok_or_else(|| anyhow::anyhow!("not a member"))?;
            let until = Timestamp::from_secs(now() as i64 + secs.min(2_419_200.0) as i64).ok();
            http.update_guild_member(Id::new(guild), Id::new(u)).communication_disabled_until(until).await?;
            queue_moderation(e, guild, plugin, member, "timeout", *secs, reason.as_deref()).await;
        }
        Effect::Strike { member, name } => {
            if let Some(u) = id(member) {
                e.counters.add_strike(guild, u, name).await;
            }
        }
        Effect::Slowmode { channel, delay, for_secs } => {
            let c = id(channel).ok_or_else(|| anyhow::anyhow!("not a channel"))?;
            http.update_channel(Id::new(c)).rate_limit_per_user(*delay as u16).await?;
            let http = e.http.clone();
            let s = for_secs.clamp(10.0, 86_400.0) as u64;
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(s)).await;
                let _ = http.update_channel(Id::new(c)).rate_limit_per_user(0).await;
            });
        }
        // Shown in the run log; locking channels and staff alerts from plugins come later.
        Effect::Lock { .. } | Effect::Alert { .. } => {}
    }
    Ok(())
}

async fn queue_moderation(e: &Engine, guild: u64, plugin: &str, member: &str, kind: &str, secs: f64, reason: Option<&str>) {
    let record = json!({ "guildId": guild.to_string(), "userId": member, "type": kind, "seconds": secs as u64, "reason": reason.unwrap_or(""), "source": "plugin", "why": plugin, "at": now() });
    if !e.counters.queue_moderation(&record).await {
        tracing::warn!(guild, plugin, "moderation queue unavailable (no Redis) — {kind} not recorded");
    }
}

// ── gateway events → plugin events ────────────────────────────────────────────────────────────────

fn one(info: MemberInfo) -> HashMap<String, MemberInfo> {
    HashMap::from([(info.id.clone(), info)])
}

fn is_self(e: &Engine, user: u64) -> bool {
    e.plugins.bot_id.get() == Some(&user)
}

pub async fn on_message(e: &Arc<Engine>, m: &Message, edit: bool) {
    let Some(guild) = m.guild_id.map(|g| g.get()) else { return };
    if m.webhook_id.is_some() || is_self(e, m.author.id.get()) || (edit && m.edited_timestamp.is_none()) {
        return;
    }
    let info = match &m.member {
        Some(pm) => member_info(&e.cache, guild, Raw { user: &m.author, nick: pm.nick.as_deref(), roles: &pm.roles, joined: pm.joined_at, premium: pm.premium_since, timeout: pm.communication_disabled_until, perms: None }),
        None => bare_member(&m.author),
    };
    let ev = EventData {
        kind: if edit { "message_edit" } else { "message" }.into(),
        member: Some(info.id.clone()),
        channel: Some(m.channel_id.get().to_string()),
        message: Some(MessageInfo {
            id: m.id.get().to_string(),
            content: m.content.clone(),
            has_image: m.attachments.iter().any(|a| a.content_type.as_deref().is_some_and(|t| t.starts_with("image/"))),
            is_reply: m.referenced_message.is_some(),
            is_forwarded: false,
            attachments: m.attachments.len() as u32,
            mentions: m.mentions.len() as u32,
            role_mentions: m.mention_roles.len() as u32,
        }),
        ..Default::default()
    };
    dispatch(e, guild, ev, one(info), Origin::Message { channel: m.channel_id.get(), message: m.id.get() }, None).await;
}

/// Whether a plugin reads server tags: `tag_change` rules or `member.tag` / `member.tag_before` anywhere.
pub fn reads_tags(p: &Plugin) -> bool {
    let mut yes = p.rules.iter().any(|r| r.when.kind == "tag_change");
    let mut look = |e: &Expr| {
        if matches!(&e.kind, ExprKind::Field { name, .. } if name == "tag" || name == "tag_before") {
            yes = true;
        }
    };
    for r in &p.rules {
        if let Some(c) = &r.conditions {
            walk(c, &mut look);
        }
        walk_stmts(&r.then, &mut look);
    }
    for c in &p.checks {
        walk(&c.expr, &mut look);
    }
    yes
}

/// The server whose tag a user wears, from Discord's API (`user.primary_guild`): its id, or "" for none. twilight
/// 0.16 doesn't read this field, so the member is fetched as plain JSON.
async fn fetch_tag(e: &Engine, guild: u64, user: u64) -> Option<String> {
    let req = twilight_http::request::Request::builder(&twilight_http::routing::Route::GetMember { guild_id: guild, user_id: user }).build().ok()?;
    let m: Json = e.http.request::<Json>(req).await.ok()?.model().await.ok()?;
    let pg = &m["user"]["primary_guild"];
    Some(match (pg["identity_enabled"].as_bool(), pg["identity_guild_id"].as_str()) {
        (Some(true), Some(id)) => id.to_string(),
        _ => String::new(),
    })
}

async fn wants_tags(e: &Engine, guild: u64) -> bool {
    e.plugins.mode != Mode::Off && e.plugins.data.guild(guild).await.is_ok_and(|g| g.list.iter().any(|i| i.reads_tags))
}

pub async fn on_member_add(e: &Arc<Engine>, m: &MemberAdd) {
    let guild = m.guild_id.get();
    let mut info = member_info(&e.cache, guild, Raw { user: &m.user, nick: m.nick.as_deref(), roles: &m.roles, joined: m.joined_at, premium: m.premium_since, timeout: m.communication_disabled_until, perms: None });
    let tag = if wants_tags(e, guild).await { fetch_tag(e, guild, m.user.id.get()).await } else { None };
    if let Some(t) = &tag {
        info.tag = t.clone();
        info.tag_before = t.clone();
        e.plugins.save_tags(guild, &[(m.user.id.get(), t.clone())]).await;
    }
    e.plugins.seen.lock().unwrap().insert((guild, m.user.id.get()), Seen { booster: info.is_booster, timed_out: info.timed_out, tag });
    let ev = EventData { kind: "member_join".into(), member: Some(info.id.clone()), ..Default::default() };
    dispatch(e, guild, ev, one(info), Origin::None, None).await;
}

pub async fn on_member_remove(e: &Arc<Engine>, m: &MemberRemove) {
    let guild = m.guild_id.get();
    e.plugins.seen.lock().unwrap().remove(&(guild, m.user.id.get()));
    let info = bare_member(&m.user);
    let ev = EventData { kind: "member_leave".into(), member: Some(info.id.clone()), ..Default::default() };
    dispatch(e, guild, ev, one(info), Origin::None, None).await;
}

/// A member update is `member_update`, and also `boost` / `boost_end` when their boost started or stopped.
pub async fn on_member_update(e: &Arc<Engine>, m: &MemberUpdate) {
    let guild = m.guild_id.get();
    let mut info = member_info(&e.cache, guild, Raw { user: &m.user, nick: m.nick.as_deref(), roles: &m.roles, joined: m.joined_at, premium: m.premium_since, timeout: m.communication_disabled_until, perms: None });
    // Discord sends a member update when someone puts a server tag on or takes it off; ask which tag, only on
    // servers where a plugin cares.
    let tag = if wants_tags(e, guild).await { fetch_tag(e, guild, m.user.id.get()).await } else { None };
    let before = {
        let mut seen = e.plugins.seen.lock().unwrap();
        if seen.len() > 300_000 {
            seen.clear();
        }
        let prev = seen.get(&(guild, m.user.id.get())).cloned();
        let keep_tag = tag.clone().or_else(|| prev.as_ref().and_then(|p| p.tag.clone()));
        seen.insert((guild, m.user.id.get()), Seen { booster: info.is_booster, timed_out: info.timed_out, tag: keep_tag });
        prev
    };
    // Not seen before: assume nothing changed rather than guess a timeout, a boost or a new tag.
    info.was_timed_out = before.as_ref().map(|b| b.timed_out).unwrap_or(info.timed_out);
    let mut tag_before = before.as_ref().and_then(|b| b.tag.clone());
    if tag.is_some() && tag_before.is_none() {
        tag_before = e.plugins.saved_tag(guild, m.user.id.get()).await;
    }
    if let Some(t) = &tag {
        e.plugins.save_tags(guild, &[(m.user.id.get(), t.clone())]).await;
    }
    if let Some(t) = &tag {
        info.tag = t.clone();
        info.tag_before = tag_before.clone().unwrap_or_else(|| t.clone());
    }
    let id = info.id.clone();
    let members = one(info.clone());
    dispatch(e, guild, EventData { kind: "member_update".into(), member: Some(id.clone()), ..Default::default() }, members.clone(), Origin::None, None).await;
    if let (Some(now_tag), Some(was)) = (&tag, &tag_before) {
        if now_tag != was {
            dispatch(e, guild, EventData { kind: "tag_change".into(), member: Some(id.clone()), ..Default::default() }, members.clone(), Origin::None, None).await;
        }
    }
    // A member not seen before (say, after a restart) whose boost began in the last two minutes has just boosted:
    // Discord sets `premium_since` to that moment.
    let fresh_boost = secs(m.premium_since).is_some_and(|t| now() - t < 120.0);
    let started = match &before {
        Some(b) => !b.booster && info.is_booster,
        None => fresh_boost,
    };
    if started {
        dispatch(e, guild, EventData { kind: "boost".into(), member: Some(id), ..Default::default() }, members, Origin::None, None).await;
    } else if before.as_ref().is_some_and(|b| b.booster && !info.is_booster) {
        dispatch(e, guild, EventData { kind: "boost_end".into(), member: Some(id), ..Default::default() }, members, Origin::None, None).await;
    }
}

pub async fn on_reaction(e: &Arc<Engine>, r: &GatewayReaction, add: bool) {
    let Some(guild) = r.guild_id.map(|g| g.get()) else { return };
    if is_self(e, r.user_id.get()) {
        return;
    }
    let info = match &r.member {
        Some(m) => member_info(&e.cache, guild, Raw { user: &m.user, nick: m.nick.as_deref(), roles: &m.roles, joined: m.joined_at, premium: m.premium_since, timeout: m.communication_disabled_until, perms: None }),
        None => match fetch_member(e, guild, r.user_id.get()).await {
            Some(i) => i,
            None => return,
        },
    };
    let emoji = match &r.emoji {
        EmojiReactionType::Unicode { name } => name.clone(),
        EmojiReactionType::Custom { name, .. } => name.clone().unwrap_or_default(),
    };
    let ev = EventData {
        kind: if add { "reaction_add" } else { "reaction_remove" }.into(),
        member: Some(info.id.clone()),
        channel: Some(r.channel_id.get().to_string()),
        message: Some(MessageInfo { id: r.message_id.get().to_string(), ..Default::default() }),
        emoji: Some(emoji),
        ..Default::default()
    };
    dispatch(e, guild, ev, one(info), Origin::Message { channel: r.channel_id.get(), message: r.message_id.get() }, None).await;
}

/// Joining, leaving or moving between voice channels (a move is a leave, then a join). Muting and the like are
/// ignored. A leave right after a restart has no join to measure from and is skipped.
pub async fn on_voice(e: &Arc<Engine>, v: &twilight_model::voice::VoiceState) {
    let Some(guild) = v.guild_id.map(|g| g.get()) else { return };
    let user = v.user_id.get();
    if is_self(e, user) {
        return;
    }
    let now_ch = v.channel_id.map(|c| c.get());
    let t = now();
    let prev = {
        let mut map = e.plugins.voice.lock().unwrap();
        let prev = map.get(&(guild, user)).copied();
        if prev.map(|p| p.0) == now_ch {
            return;
        }
        match now_ch {
            Some(c) => {
                map.insert((guild, user), (c, t));
            }
            None => {
                map.remove(&(guild, user));
            }
        }
        prev
    };
    let info = match &v.member {
        Some(m) => member_info(&e.cache, guild, Raw { user: &m.user, nick: m.nick.as_deref(), roles: &m.roles, joined: m.joined_at, premium: m.premium_since, timeout: m.communication_disabled_until, perms: None }),
        None => match fetch_member(e, guild, user).await {
            Some(i) => i,
            None => return,
        },
    };
    if let Some((left, since)) = prev {
        let ev = EventData { kind: "voice_leave".into(), member: Some(info.id.clone()), channel: Some(left.to_string()), minutes: Some(((t - since) / 60.0).floor()), ..Default::default() };
        dispatch(e, guild, ev, one(info.clone()), Origin::None, None).await;
    }
    if let Some(c) = now_ch {
        let ev = EventData { kind: "voice_join".into(), member: Some(info.id.clone()), channel: Some(c.to_string()), ..Default::default() };
        dispatch(e, guild, ev, one(info), Origin::None, None).await;
    }
}

/// Which run of `schedule every <every> [at "HH:MM"]` the clock is in (UTC). Runs start at the `at` time.
pub fn schedule_slot(now: f64, every: f64, at: Option<&str>) -> i64 {
    let anchor = at
        .and_then(|a| a.split_once(':'))
        .and_then(|(h, m)| Some(h.parse::<f64>().ok()? * 3600.0 + m.parse::<f64>().ok()? * 60.0))
        .unwrap_or(0.0);
    ((now - anchor) / every.max(600.0)).floor() as i64
}

/// Runs `schedule` rules on the clock. The first look at a plugin only notes the time, so installing one never
/// fires it straight away; after that, each new slot fires once.
pub async fn schedule_loop(e: Arc<Engine>) {
    let Some(redis) = e.plugins.redis.clone() else { return };
    if e.plugins.mode == Mode::Off {
        return;
    }
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
    loop {
        tick.tick().await;
        let Ok(guilds) = e.plugins.data.installed_guilds().await else { continue };
        for guild in guilds.into_keys() {
            let Ok(gp) = e.plugins.data.guild(guild).await else { continue };
            for inst in &gp.list {
                let Some(rule) = inst.plugin.rules.iter().find(|r| r.when.kind == "schedule") else { continue };
                let slot = schedule_slot(now(), rule.when.every.unwrap_or(86_400.0), rule.when.at.as_deref());
                let key = format!("robtic:plugins:schedule:{guild}:{}", inst.plugin_id);
                let mut r = redis.clone();
                let last: Option<i64> = r.get(&key).await.unwrap_or(None);
                let _: Result<(), _> = r.set_ex(&key, slot, 40 * 86_400).await;
                if last.is_some_and(|l| l < slot) {
                    let ev = EventData { kind: "schedule".into(), ..Default::default() };
                    dispatch(&e, guild, ev, HashMap::new(), Origin::None, Some(inst.plugin_id.clone())).await;
                }
            }
        }
    }
}

/// "10m", "2h", "1d", "1w", "30s" (or a number of minutes).
fn parse_duration(s: &str) -> Option<f64> {
    let s = s.trim().to_lowercase();
    if let Ok(n) = s.parse::<f64>() {
        return Some(n * 60.0);
    }
    let (num, unit) = s.split_at(s.find(|c: char| c.is_alphabetic())?);
    let n: f64 = num.trim().parse().ok()?;
    let mult = match unit.trim() {
        "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
        "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
        "h" | "hr" | "hour" | "hours" => 3600.0,
        "d" | "day" | "days" => 86_400.0,
        "w" | "week" | "weeks" => 604_800.0,
        _ => return None,
    };
    Some(n * mult)
}

/// `rrl:<plugin>:b:<button>` / `rrl:<plugin>:f:<form>`.
fn plugin_custom_id(custom: &str) -> Option<(&str, &str, &str)> {
    let rest = custom.strip_prefix("rrl:")?;
    let (plugin, rest) = rest.split_once(':')?;
    let (kind, id) = rest.split_once(':')?;
    Some((plugin, kind, id))
}

pub async fn on_interaction(e: &Arc<Engine>, i: &Interaction) {
    if e.plugins.mode == Mode::Off {
        return;
    }
    let (Some(guild), Some(pm)) = (i.guild_id.map(|g| g.get()), i.member.as_ref()) else { return };
    let Some(user) = pm.user.as_ref() else { return };
    let info = member_info(&e.cache, guild, Raw { user, nick: pm.nick.as_deref(), roles: &pm.roles, joined: pm.joined_at, premium: pm.premium_since, timeout: pm.communication_disabled_until, perms: pm.permissions });
    let mut members = one(info.clone());
    let channel = i.channel.as_ref().map(|c| c.id.get().to_string());
    let mut ev = EventData { member: Some(info.id.clone()), channel, ..Default::default() };
    let (plugin_id, component) = match &i.data {
        // Only guild commands: the plugins' own, registered where they're installed.
        Some(InteractionData::ApplicationCommand(cmd)) if cmd.guild_id.is_some() => {
            let Ok(gp) = e.plugins.data.guild(guild).await else { return };
            let Some(inst) = gp.list.iter().find(|x| x.plugin.commands.iter().any(|c| c.name == cmd.name)) else { return };
            let decl = inst.plugin.commands.iter().find(|c| c.name == cmd.name).expect("found above");
            for o in &cmd.options {
                let ty = decl.options.iter().find(|d| d.name == o.name).map(|d| d.ty.as_str()).unwrap_or("text");
                let v = match (&o.value, ty) {
                    (CommandOptionValue::String(s), "duration") => parse_duration(s).map(Value::Duration).unwrap_or(Value::Empty),
                    (CommandOptionValue::String(s), _) => Value::Text(s.clone()),
                    (CommandOptionValue::Integer(n), _) => Value::Number(*n as f64),
                    (CommandOptionValue::Number(n), _) => Value::Number(*n),
                    (CommandOptionValue::Boolean(b), _) => Value::Bool(*b),
                    (CommandOptionValue::Role(r), _) => Value::Role(r.get().to_string()),
                    (CommandOptionValue::Channel(c), _) => Value::Channel(c.get().to_string()),
                    (CommandOptionValue::User(u), _) => {
                        let resolved = cmd.resolved.as_ref();
                        let user = resolved.and_then(|r| r.users.get(u));
                        let im = resolved.and_then(|r| r.members.get(u));
                        if let Some(user) = user {
                            let mi = match im {
                                Some(m) => member_info(&e.cache, guild, Raw { user, nick: m.nick.as_deref(), roles: &m.roles, joined: m.joined_at, premium: m.premium_since, timeout: m.communication_disabled_until, perms: Some(m.permissions) }),
                                None => bare_member(user),
                            };
                            members.insert(mi.id.clone(), mi);
                        }
                        Value::Member(u.get().to_string())
                    }
                    _ => Value::Empty,
                };
                ev.options.insert(o.name.clone(), v);
            }
            ev.kind = "command".into();
            ev.name = Some(cmd.name.clone());
            (inst.plugin_id.clone(), false)
        }
        Some(InteractionData::MessageComponent(c)) => {
            let Some((plugin, "b", full)) = plugin_custom_id(&c.custom_id) else { return };
            // `info|<row id>`: a button posted for a table row brings that row, as the settings hold it now.
            let (button, row_id) = match full.split_once('|') {
                Some((b, r)) => (b, Some(r.to_string())),
                None => (full, None),
            };
            if let Some(rid) = row_id {
                let Ok(gp) = e.plugins.data.guild(guild).await else { return };
                let found = gp.list.iter().filter(|x| x.plugin_id == plugin).flat_map(|x| x.settings.values()).find_map(|v| match v {
                    Value::Table(rows) => rows.iter().find(|r| matches!(r.get(eval::ROW_ID), Some(Value::Text(x)) if *x == rid)).cloned(),
                    _ => None,
                });
                let mut row = found.unwrap_or_default();
                row.insert(eval::ROW_ID.into(), Value::Text(rid));
                // The row's members, with their names (a representative may have left: then just their id).
                for v in row.values() {
                    if let Some(u) = match v { Value::Member(m) => id(m), _ => None } {
                        if let Some(mi) = fetch_member(e, guild, u).await {
                            members.insert(u.to_string(), mi);
                        }
                    }
                }
                ev.row = row;
            }
            ev.kind = if c.component_type == ComponentType::Button { "button" } else { "select" }.into();
            ev.name = Some(button.to_string());
            ev.value = c.values.first().cloned().or_else(|| Some(button.to_string()));
            if let Some(m) = &i.message {
                ev.message = Some(MessageInfo { id: m.id.get().to_string(), content: m.content.clone(), ..Default::default() });
            }
            (plugin.to_string(), true)
        }
        Some(InteractionData::ModalSubmit(mdl)) => {
            let Some((plugin, "f", id)) = plugin_custom_id(&mdl.custom_id) else { return };
            let Ok(gp) = e.plugins.data.guild(guild).await else { return };
            let form = gp.list.iter().find(|x| x.plugin_id == plugin).and_then(|x| x.plugin.forms.iter().find(|f| f.id == id).cloned());
            for row in &mdl.components {
                for c in &row.components {
                    let raw = c.value.clone().unwrap_or_default();
                    let ty = form.as_ref().and_then(|f| f.fields.iter().find(|x| x.name == c.custom_id)).map(|x| x.ty.clone()).unwrap_or_default();
                    let v = if ty == "number" { raw.trim().parse().map(Value::Number).unwrap_or(Value::Empty) } else if raw.is_empty() { Value::Empty } else { Value::Text(raw) };
                    ev.answers.insert(c.custom_id.clone(), v);
                }
            }
            ev.kind = "form".into();
            ev.name = Some(id.to_string());
            (plugin.to_string(), false)
        }
        _ => return,
    };
    let origin = Origin::Interaction { id: i.id.get(), token: i.token.clone(), component };
    dispatch(e, guild, ev, members, origin, Some(plugin_id)).await;
}

// ── loops ─────────────────────────────────────────────────────────────────────────────────────────

/// Fires due timers every second (and takes back roles given `for` a while).
pub async fn timer_loop(e: Arc<Engine>) {
    if e.plugins.mode != Mode::On || !e.plugins.timers.available() {
        return;
    }
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    loop {
        tick.tick().await;
        for due in e.plugins.timers.take_due(now()).await {
            let e = e.clone();
            tokio::spawn(async move {
                match due {
                    // A server timer (member 0) runs its rule with no member.
                    Due::Timer { guild, plugin, member: 0, name } => {
                        let ev = EventData { kind: "timer".into(), name: Some(name), ..Default::default() };
                        dispatch(&e, guild, ev, HashMap::new(), Origin::None, Some(plugin)).await;
                    }
                    Due::Timer { guild, plugin, member, name } => {
                        let Some(info) = fetch_member(&e, guild, member).await else { return };
                        let ev = EventData { kind: "timer".into(), name: Some(name), member: Some(info.id.clone()), ..Default::default() };
                        dispatch(&e, guild, ev, one(info), Origin::None, Some(plugin)).await;
                    }
                    Due::Role { guild, member, role } => {
                        if safe_role(&e, guild, role) {
                            let _ = e.http.remove_guild_member_role(Id::new(guild), Id::new(member), Id::new(role)).await;
                        }
                    }
                }
            });
        }
    }
}

/// Catches up server tags put on or taken off while the engine was away (the built-in feature's start-up sync): for
/// each server with a plugin that has `tag_change` rules, every member's tag is compared with the one saved in Redis,
/// and each difference becomes a `tag_change`. A member never seen before counts as having worn no tag. Paced at one
/// event every two seconds, under the role limit.
pub async fn tag_sweep(e: Arc<Engine>) {
    if e.plugins.mode == Mode::Off || e.plugins.redis.is_none() {
        return;
    }
    // Let the gateway settle first.
    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    let Ok(guilds) = e.plugins.data.installed_guilds().await else { return };
    for guild in guilds.into_keys() {
        let Ok(gp) = e.plugins.data.guild(guild).await else { continue };
        let plugins: Vec<String> = gp.list.iter().filter(|i| i.plugin.rules.iter().any(|r| r.when.kind == "tag_change")).map(|i| i.plugin_id.clone()).collect();
        if plugins.is_empty() {
            continue;
        }
        // The first look at a server only records who wears what: a plugin moved from the built-in feature finds the
        // roles already given, and shouldn't log every wearer as new.
        let first_look = !e.plugins.has_saved_tags(guild).await;
        let mut after = 0u64;
        let mut changed = 0usize;
        loop {
            let req = match twilight_http::request::Request::builder(&twilight_http::routing::Route::GetGuildMembers { after: Some(after), guild_id: guild, limit: Some(1000) }).build() {
                Ok(r) => r,
                Err(_) => break,
            };
            let page: Vec<Json> = match e.http.request::<Json>(req).await {
                Ok(r) => r.model().await.ok().and_then(|j| j.as_array().cloned()).unwrap_or_default(),
                Err(err) => {
                    tracing::warn!(guild, "listing members for the tag catch-up failed: {err}");
                    break;
                }
            };
            if page.is_empty() {
                break;
            }
            let mut seen_now = vec![];
            for raw in &page {
                let Some(user) = raw["user"]["id"].as_str().and_then(|s| s.parse::<u64>().ok()) else { continue };
                after = after.max(user);
                if raw["user"]["bot"].as_bool() == Some(true) {
                    continue;
                }
                let pg = &raw["user"]["primary_guild"];
                let tag = match (pg["identity_enabled"].as_bool(), pg["identity_guild_id"].as_str()) {
                    (Some(true), Some(id)) => id.to_string(),
                    _ => String::new(),
                };
                let before = e.plugins.saved_tag(guild, user).await.unwrap_or_default();
                seen_now.push((user, tag.clone()));
                if before == tag || first_look {
                    continue;
                }
                let Ok(member) = serde_json::from_value::<twilight_model::guild::Member>(raw.clone()) else { continue };
                let mut info = member_info(&e.cache, guild, Raw { user: &member.user, nick: member.nick.as_deref(), roles: &member.roles, joined: member.joined_at, premium: member.premium_since, timeout: member.communication_disabled_until, perms: None });
                info.tag = tag;
                info.tag_before = before;
                for p in &plugins {
                    let ev = EventData { kind: "tag_change".into(), member: Some(info.id.clone()), ..Default::default() };
                    dispatch(&e, guild, ev, one(info.clone()), Origin::None, Some(p.clone())).await;
                }
                changed += 1;
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            e.plugins.save_tags(guild, &seen_now).await;
            if page.len() < 1000 {
                break;
            }
        }
        tracing::info!(guild, changed, first_look, "server tag catch-up done");
    }
}

/// Plain text of a description (`"…"` or `en "…" ar "…"`), for command definitions.
fn static_text(e: &Expr, ar: bool) -> String {
    match &e.kind {
        ExprKind::Text { parts } => parts.iter().map(|p| if let TextPart::Lit { v } = p { v.as_str() } else { "" }).collect(),
        ExprKind::Bilingual { en, ar: a } => static_text(if ar { a } else { en }, ar),
        _ => String::new(),
    }
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Discord's definition of each of a plugin's commands.
pub fn command_defs(p: &Plugin) -> Vec<(String, Json)> {
    p.commands
        .iter()
        .map(|c| {
            let options: Vec<Json> = c
                .options
                .iter()
                .map(|o| {
                    let kind = match o.ty.as_str() {
                        "number" => 10,
                        "bool" => 5,
                        "member" => 6,
                        "channel" => 7,
                        "role" => 8,
                        _ => 3,
                    };
                    let mut d = json!({ "type": kind, "name": o.name, "description": clip(&static_text(&o.label, false), 100), "required": o.required });
                    let ar = static_text(&o.label, true);
                    if !ar.is_empty() && ar != static_text(&o.label, false) {
                        d["description_localizations"] = json!({ "ar": clip(&ar, 100) });
                    }
                    d
                })
                .collect();
            let en = static_text(&c.description, false);
            let mut d = json!({ "name": c.name, "type": 1, "description": clip(if en.is_empty() { &c.name } else { &en }, 100), "options": options });
            let ar = static_text(&c.description, true);
            if !ar.is_empty() && ar != en {
                d["description_localizations"] = json!({ "ar": clip(&ar, 100) });
            }
            (c.name.clone(), d)
        })
        .collect()
}

/// Keeps every server's guild commands matching its installed plugins: adds, updates and removes only the commands
/// the engine itself registered (`plugincommands`), never the bot's own.
pub async fn command_sync_loop(e: Arc<Engine>) {
    if e.plugins.mode == Mode::Off {
        return;
    }
    let mut synced: HashMap<u64, i64> = HashMap::new();
    // Every 15 s: a partner added on the settings page is announced within seconds.
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
    loop {
        tick.tick().await;
        let Some(&app) = e.plugins.app_id.get() else { continue };
        let guilds = match e.plugins.data.installed_guilds().await {
            Ok(g) => g,
            Err(err) => {
                tracing::warn!("reading plugin installs failed: {err}");
                continue;
            }
        };
        for (guild, changed) in guilds {
            if synced.get(&guild) == Some(&changed) {
                continue;
            }
            e.plugins.data.forget(guild).await;
            match sync_guild(&e, app, guild).await {
                Ok(()) => {
                    synced.insert(guild, changed);
                }
                Err(err) => tracing::warn!(guild, "syncing plugin commands failed: {err}"),
            }
            sync_rows(&e, guild).await;
            seed_timers(&e, guild).await;
        }
    }
}

/// Starts the timers a move from the bot's built-in code left for the engine (a streak's `lost` and `remind`).
async fn seed_timers(e: &Arc<Engine>, guild: u64) {
    if e.plugins.mode != Mode::On || !e.plugins.timers.available() {
        return;
    }
    match e.plugins.data.take_timer_seeds(guild).await {
        Ok(seeds) if !seeds.is_empty() => {
            for (plugin, name, member, at) in &seeds {
                e.plugins.timers.start(&Due::Timer { guild, plugin: plugin.clone(), member: *member, name: name.clone() }, *at).await;
            }
            tracing::info!(guild, timers = seeds.len(), "started the timers a move left");
        }
        Ok(_) => {}
        Err(err) => tracing::warn!(guild, "reading timer seeds failed: {err}"),
    }
}

/// A row as stored and compared: its cells, without its id.
fn row_json(row: &BTreeMap<String, Value>) -> Json {
    Json::Object(row.iter().filter(|(k, _)| k.as_str() != eval::ROW_ID).map(|(k, v)| (k.clone(), v.to_json())).collect())
}

fn row_id(row: &BTreeMap<String, Value>) -> String {
    match row.get(eval::ROW_ID) {
        Some(Value::Text(id)) if !id.is_empty() => id.clone(),
        // A row saved without an id: its content is its id (an edit then reads as a removal and an addition).
        _ => format!("c:{}", row_json(row)),
    }
}

/// What changed in a table since the engine last looked: added, edited, removed (the removed ones as they were).
pub fn diff_rows(seen: &BTreeMap<String, Json>, now: &BTreeMap<String, Json>) -> Vec<(&'static str, String, Json)> {
    let mut out = vec![];
    for (id, row) in now {
        match seen.get(id) {
            None => out.push(("row_added", id.clone(), row.clone())),
            Some(before) if before != row => out.push(("row_edited", id.clone(), row.clone())),
            _ => {}
        }
    }
    for (id, row) in seen {
        if !now.contains_key(id) {
            out.push(("row_removed", id.clone(), row.clone()));
        }
    }
    out
}

/// Turns rows the server added, edited or removed on a plugin's settings page into `row_added` / `row_edited` /
/// `row_removed` events, for every table a plugin has row rules for. The first look only notes the rows, so
/// installing a plugin (or moving to it) never re-announces what's already there.
async fn sync_rows(e: &Arc<Engine>, guild: u64) {
    let Ok(gp) = e.plugins.data.guild(guild).await else { return };
    for inst in &gp.list {
        for input in inst.plugin.inputs.iter().filter(|i| i.ty == "table") {
            if !inst.plugin.rules.iter().any(|r| r.when.kind.starts_with("row_") && r.when.arg.as_deref() == Some(input.name.as_str())) {
                continue;
            }
            let rows = match inst.settings.get(&input.name) {
                Some(Value::Table(r)) => r.clone(),
                _ => vec![],
            };
            let now_rows: BTreeMap<String, Json> = rows.iter().map(|r| (row_id(r), row_json(r))).collect();
            let seen = match e.plugins.data.seen_rows(guild, &inst.plugin_id, &input.name).await {
                Ok(s) => s,
                Err(err) => {
                    tracing::warn!(guild, plugin = %inst.plugin_id, "reading seen rows failed: {err}");
                    continue;
                }
            };
            if e.plugins.mode == Mode::On {
                if let Err(err) = e.plugins.data.save_rows(guild, &inst.plugin_id, &input.name, &now_rows).await {
                    tracing::warn!(guild, plugin = %inst.plugin_id, "saving seen rows failed: {err}");
                    continue;
                }
            }
            let Some(seen) = seen else { continue };
            for (kind, rid, row) in diff_rows(&seen, &now_rows) {
                let mut values = BTreeMap::from([(eval::ROW_ID.to_string(), Value::Text(rid))]);
                let mut members = HashMap::new();
                for c in &input.columns {
                    let v = Value::from_json(&row[&c.name], &c.ty);
                    // Their name and roles, when they're in the server (a representative may not be yet).
                    if let Some(u) = match &v { Value::Member(m) => id(m), _ => None } {
                        if let Some(info) = fetch_member(e, guild, u).await {
                            members.insert(u.to_string(), info);
                        }
                    }
                    values.insert(c.name.clone(), v);
                }
                let ev = EventData { kind: kind.into(), name: Some(input.name.clone()), row: values, ..Default::default() };
                dispatch(e, guild, ev, members, Origin::None, Some(inst.plugin_id.clone())).await;
            }
        }
    }
}

async fn sync_guild(e: &Engine, app: u64, guild: u64) -> anyhow::Result<()> {
    let gp = e.plugins.data.guild(guild).await?;
    let mut want: HashMap<String, Json> = HashMap::new();
    for inst in &gp.list {
        for (name, def) in command_defs(&inst.plugin) {
            // Two plugins can't share a command name: the first installed keeps it.
            want.entry(name).or_insert(def);
        }
    }
    let mut have = e.plugins.data.registered(guild).await?;
    let dry = e.plugins.mode == Mode::Dry;
    for (name, def) in &want {
        let hash = def.to_string();
        match have.get(name) {
            Some((_, h)) if *h == hash => {}
            Some((cid, _)) => {
                if dry {
                    tracing::info!(guild, command = %name, "DRY RUN — would update the command");
                    continue;
                }
                discord::update_guild_command(&e.http, app, guild, *cid, def).await?;
                have.insert(name.clone(), (*cid, hash));
            }
            None => {
                if dry {
                    tracing::info!(guild, command = %name, "DRY RUN — would add the command");
                    continue;
                }
                let cid = discord::create_guild_command(&e.http, app, guild, def).await?;
                have.insert(name.clone(), (cid, hash));
            }
        }
    }
    let gone: Vec<(String, u64)> = have.iter().filter(|(n, _)| !want.contains_key(*n)).map(|(n, (id, _))| (n.clone(), *id)).collect();
    for (name, cid) in gone {
        if dry {
            tracing::info!(guild, command = %name, "DRY RUN — would remove the command");
            continue;
        }
        // Already deleted by hand is fine.
        let _ = discord::delete_guild_command(&e.http, app, guild, cid).await;
        have.remove(&name);
    }
    if !dry {
        e.plugins.data.save_registered(guild, &have).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_custom_ids() {
        assert_eq!(parse_duration("10m"), Some(600.0));
        assert_eq!(parse_duration("2 h"), Some(7200.0));
        assert_eq!(parse_duration("1d"), Some(86_400.0));
        assert_eq!(parse_duration("15"), Some(900.0));
        assert_eq!(parse_duration("soon"), None);
        assert_eq!(plugin_custom_id("rrl:streaks:b:yes"), Some(("streaks", "b", "yes")));
        assert_eq!(plugin_custom_id("ticket:open"), None);
    }

    #[test]
    fn rows_added_edited_removed() {
        let j = |v: &str| serde_json::from_str::<Json>(v).unwrap();
        let seen = BTreeMap::from([("a".to_string(), j(r#"{"name":"A"}"#)), ("b".to_string(), j(r#"{"name":"B"}"#))]);
        let now = BTreeMap::from([("a".to_string(), j(r#"{"name":"A2"}"#)), ("c".to_string(), j(r#"{"name":"C"}"#))]);
        let kinds: Vec<(&str, String)> = diff_rows(&seen, &now).into_iter().map(|(k, _, r)| (k, r["name"].as_str().unwrap().to_string())).collect();
        assert_eq!(kinds, vec![("row_edited", "A2".into()), ("row_added", "C".into()), ("row_removed", "B".into())]);
        assert!(diff_rows(&now, &now).is_empty());
    }

    #[test]
    fn schedules_start_at_their_time() {
        let day = 86_400.0;
        // Daily at 06:00: 05:59 and 06:01 on the same day are different runs.
        let d = 20_000.0 * day;
        assert_eq!(schedule_slot(d + 6.0 * 3600.0 + 60.0, day, Some("06:00")), schedule_slot(d + 6.0 * 3600.0 - 60.0, day, Some("06:00")) + 1);
        assert_eq!(schedule_slot(d + 3600.0, 3600.0, None) - schedule_slot(d, 3600.0, None), 1);
    }

    #[test]
    fn only_what_the_rules_read_is_looked_up() {
        let src = "plugin \"T\" for system\nversion 1\nstore member.n: number = 0\ncheck bad = member.strikes(\"spam\", 1h) > 2\nrule \"a\"\nwhen message\nif member.level > 3 and bad\nthen reply top(member.n, 5) as \"{rank}\"\nrule \"b\"\nwhen boost\nif member.warnings > 0\nthen log \"x\"\n";
        let (p, r) = rrl::check_source(src);
        assert!(r.ok(), "{:?}", r.diagnostics);
        let p = p.unwrap();
        let n = needs(&p, &EventData { kind: "message".into(), ..Default::default() });
        assert_eq!(n, Needs { tops: vec!["n".into()], level: true, warnings: false, strikes: vec!["spam".into()] });
    }

    #[test]
    fn command_definitions_come_from_the_plugin() {
        let src = include_str!("../../../rrl/examples/streaks.rrl");
        let p = rrl::check_source(src).0.unwrap();
        let defs = command_defs(&p);
        let (name, d) = &defs[2];
        assert_eq!(name, "streak-return");
        assert_eq!(d["description"], "Give back a streak that was just lost");
        assert_eq!(d["description_localizations"]["ar"], "إرجاع سلسلة انتهت للتو");
        assert_eq!(d["options"][0], json!({ "type": 6, "name": "user", "description": "Whose streak", "required": true }));
    }
}
