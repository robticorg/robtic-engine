//! One event → facts → verdicts from every installed template → one merged plan → actions (or a dry-run log).

use crate::counters::Counters;
use crate::store::Store;
use robtic_automod::{normalize::normalize, words::WordMatcher, compile_regex, MessageFacts, Planned, Verdict};
use robtic_rules::{Facts, When};
use serde_json::json;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use twilight_cache_inmemory::DefaultInMemoryCache;
use twilight_http::Client;
use twilight_model::channel::message::AllowedMentions;
use twilight_model::channel::Message;
use twilight_model::gateway::payload::incoming::{MemberAdd, MemberUpdate};
use twilight_http::request::channel::reaction::RequestReactionType;
use twilight_model::id::marker::{ChannelMarker, EmojiMarker, GuildMarker, MessageMarker, UserMarker};
use twilight_model::id::Id;
use twilight_model::util::Timestamp;

/// A rule may punish at most this many members per minute before it pauses itself — one bad rule can't mute a server.
const PUNISH_PER_MINUTE: usize = 10;

pub struct Engine {
    pub http: Arc<Client>,
    pub cache: Arc<DefaultInMemoryCache>,
    pub store: Store,
    pub counters: Counters,
    pub plugins: crate::plugins::Plugins,
    pub dry_run: bool,
    pub connected: AtomicBool,
    pub events: AtomicU64,
    pub actions: AtomicU64,
    punished: Mutex<HashMap<String, Vec<f64>>>,
    /// The name text last checked per member, so a role change (also a member update) doesn't punish twice.
    names_seen: Mutex<HashMap<(u64, u64), u64>>,
}

fn hash(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    normalize(text).hash(&mut h);
    h.finish()
}

/// Discord snowflake → account age in seconds.
fn account_age(user_id: u64) -> f64 {
    let created_ms = (user_id >> 22) + 1_420_070_400_000;
    (crate::counters::now() - created_ms as f64 / 1000.0).max(0.0)
}

struct MsgFacts<'a> {
    engine: &'a Engine,
    guild: u64,
    user: u64,
    channel: u64,
    channel_s: String,
    content: String,
    text_hash: u64,
    attachments: u32,
    has_image: bool,
    is_reply: bool,
    joined: f64,
    roles: Vec<u64>,
    name: String,
    strikes: HashMap<String, Vec<f64>>,
}

impl Facts for MsgFacts<'_> {
    fn message_content(&self) -> &str { &self.content }
    fn attachments(&self) -> u32 { self.attachments }
    fn has_image(&self) -> bool { self.has_image }
    fn is_reply(&self) -> bool { self.is_reply }
    fn account_age_secs(&self) -> f64 { account_age(self.user) }
    fn joined_secs(&self) -> f64 { self.joined }
    fn has_role(&self, role: &str) -> bool {
        if let Ok(id) = role.trim().parse::<u64>() {
            return self.roles.contains(&id);
        }
        let want = role.trim().to_lowercase();
        self.roles.iter().any(|r| self.engine.cache.role(Id::new(*r)).is_some_and(|x| x.name.to_lowercase() == want))
    }
    fn member_name(&self) -> &str { &self.name }
    fn member_messages(&self, w: f64) -> f64 { self.engine.counters.member_messages(self.guild, self.user, w) }
    fn same_message(&self, w: f64) -> f64 { self.engine.counters.same_message(self.guild, self.user, self.text_hash, w) }
    fn strikes(&self, name: &str, w: f64) -> f64 {
        let t = crate::counters::now();
        self.strikes.get(name).map(|v| v.iter().filter(|x| t - **x <= w).count() as f64).unwrap_or(0.0)
    }
    fn in_channel(&self, channel: &str) -> bool {
        if let Ok(id) = channel.trim().trim_start_matches("<#").trim_end_matches('>').parse::<u64>() {
            return id == self.channel;
        }
        let want = channel.trim().trim_start_matches('#').to_lowercase();
        self.engine.cache.channel(Id::new(self.channel)).and_then(|c| c.name.clone()).is_some_and(|n| n.to_lowercase() == want)
    }
    fn channel_messages(&self, w: f64) -> f64 { self.engine.counters.channel_messages(self.channel, w) }
    fn server_joins(&self, w: f64) -> f64 { self.engine.counters.joins(self.guild, w) }
    fn any_word(&self, words: &[String]) -> bool { WordMatcher::new(words, &[]).find(&self.content).is_some() }
    fn matches(&self, p: &str) -> bool { compile_regex(p).map(|r| r.is_match(&self.content)).unwrap_or(false) }
}

impl MessageFacts for MsgFacts<'_> {
    fn channel_id(&self) -> &str { &self.channel_s }
}

/// Several templates may fire on one message: delete once, one punishment (the strongest), every strike, one alert.
fn merge(verdicts: &[Verdict]) -> Vec<Planned> {
    let mut out: Vec<Planned> = Vec::new();
    let mut punish: Option<Planned> = None;
    let rank = |p: &Planned| match p {
        Planned::Jail { .. } => 4_000_000_000u64,
        Planned::Mute { seconds, .. } | Planned::Timeout { seconds, .. } => 1_000_000 + seconds,
        Planned::Warn { .. } => 1,
        _ => 0,
    };
    for v in verdicts {
        for a in &v.actions {
            match a {
                Planned::Warn { .. } | Planned::Mute { .. } | Planned::Timeout { .. } | Planned::Jail { .. } => {
                    if punish.as_ref().map_or(true, |p| rank(a) > rank(p)) {
                        punish = Some(a.clone());
                    }
                }
                Planned::Alert { .. } => {
                    if !out.iter().any(|x| matches!(x, Planned::Alert { .. })) {
                        out.push(a.clone());
                    }
                }
                other => {
                    if !out.contains(other) {
                        out.push(other.clone());
                    }
                }
            }
        }
    }
    if let Some(p) = punish {
        out.push(p);
    }
    out
}

impl Engine {
    pub fn new(http: Arc<Client>, cache: Arc<DefaultInMemoryCache>, store: Store, counters: Counters, plugins: crate::plugins::Plugins, dry_run: bool) -> Self {
        Self { http, cache, store, counters, plugins, dry_run, connected: AtomicBool::new(false), events: AtomicU64::new(0), actions: AtomicU64::new(0), punished: Mutex::new(HashMap::new()), names_seen: Mutex::new(HashMap::new()) }
    }

    /// False when this template already punished too many members this minute (and remembers this one otherwise).
    fn may_punish(&self, guild: u64, template: &str) -> bool {
        let t = crate::counters::now();
        let mut p = self.punished.lock().unwrap();
        let q = p.entry(format!("{guild}:{template}")).or_default();
        q.retain(|x| t - x < 60.0);
        if q.len() >= PUNISH_PER_MINUTE {
            return false;
        }
        q.push(t);
        true
    }

    pub async fn on_message(self: &Arc<Self>, m: &Message, when: When) {
        let Some(guild_id) = m.guild_id else { return };
        if m.author.bot || m.webhook_id.is_some() || m.content.is_empty() && m.attachments.is_empty() {
            return;
        }
        // Updates that aren't an edit of the text (embeds loading, pins) are ignored.
        if when == When::MessageEdit && m.edited_timestamp.is_none() {
            return;
        }
        self.events.fetch_add(1, Ordering::Relaxed);
        let (guild, user, channel) = (guild_id.get(), m.author.id.get(), m.channel_id.get());
        let text_hash = hash(&m.content);
        if when == When::Message {
            self.counters.message(guild, user, channel, text_hash);
        }

        let state = match self.store.guild(guild).await {
            Ok(s) => s,
            Err(e) => return tracing::warn!(guild, "loading AutoMod settings failed: {e}"),
        };
        if !state.enabled {
            return;
        }
        let s = &state.settings;
        let roles: Vec<u64> = m.member.as_ref().map(|mm| mm.roles.iter().map(|r| r.get()).collect()).unwrap_or_default();
        let parent = self.cache.channel(m.channel_id).and_then(|c| c.parent_id).map(|p| p.get().to_string());
        let ignored_channel = |ids: &[String]| ids.iter().any(|id| *id == channel.to_string() || Some(id) == parent.as_ref());
        if ignored_channel(&s.ignored_channel_ids) || roles.iter().any(|r| s.ignored_role_ids.contains(&r.to_string())) {
            return;
        }

        let mut verdicts: Vec<Verdict> = Vec::new();
        // Channel modes (server settings, not templates).
        let has_image = m.attachments.iter().any(|a| a.content_type.as_deref().is_some_and(|t| t.starts_with("image/")));
        if ignored_channel(&s.images_only_channel_ids) && !has_image {
            verdicts.push(Verdict { template_id: "channel".into(), template: "Images only".into(), reason: "images-only channel".into(), actions: vec![Planned::Delete] });
        }
        if ignored_channel(&s.youtube_only_channel_ids) && !regex_youtube().is_match(&m.content) {
            verdicts.push(Verdict { template_id: "channel".into(), template: "YouTube only".into(), reason: "YouTube-only channel".into(), actions: vec![Planned::Delete] });
        }

        let names: Vec<String> = state.templates.iter().flat_map(|(_, t)| t.strike_names()).collect();
        let strikes = if names.is_empty() { HashMap::new() } else { self.counters.strikes(guild, user, &names).await };
        let facts = MsgFacts {
            engine: self,
            guild,
            user,
            channel,
            channel_s: channel.to_string(),
            content: m.content.clone(),
            text_hash,
            attachments: m.attachments.len() as u32,
            has_image,
            is_reply: m.referenced_message.is_some(),
            joined: m.member.as_ref().map(|mm| (crate::counters::now() - mm.joined_at.map(|j| j.as_secs() as f64).unwrap_or(crate::counters::now())).max(0.0)).unwrap_or(0.0),
            roles,
            name: m.member.as_ref().and_then(|mm| mm.nick.clone()).unwrap_or_else(|| m.author.global_name.clone().unwrap_or_else(|| m.author.name.clone())),
            strikes,
        };
        for (i, t) in &state.templates {
            let it = &s.installed[*i];
            verdicts.extend(t.check(when, &facts, &it.actions, &it.inputs));
        }
        if verdicts.is_empty() {
            return;
        }
        self.carry_out(guild_id, m.channel_id, Some(m.id), m.author.id, &verdicts, s.log_channel_id.as_deref(), &m.content).await;
    }

    /// Names and profiles against "profile" templates (Discord's member-profile rule isn't in the API library, so the
    /// engine checks them itself). Each distinct name text is checked once per member.
    async fn check_names(self: &Arc<Self>, guild_id: Id<GuildMarker>, user_id: Id<UserMarker>, texts: &[&str]) {
        let (guild, user) = (guild_id.get(), user_id.get());
        let h = hash(&texts.join(" | "));
        {
            let mut seen = self.names_seen.lock().unwrap();
            if seen.get(&(guild, user)) == Some(&h) {
                return;
            }
            if seen.len() > 100_000 {
                seen.clear();
            }
            seen.insert((guild, user), h);
        }
        let Ok(state) = self.store.guild(guild).await else { return };
        if !state.enabled {
            return;
        }
        let s = &state.settings;
        let verdicts: Vec<Verdict> = state.templates.iter().filter_map(|(i, t)| t.check_profile(texts, &s.installed[*i].actions)).collect();
        if !verdicts.is_empty() {
            self.carry_out(guild_id, Id::new(1), None, user_id, &verdicts, s.log_channel_id.as_deref(), &format!("name: {}", texts.join(" / "))).await;
        }
    }

    pub async fn on_member_update(self: &Arc<Self>, e: &MemberUpdate) {
        if e.user.bot {
            return;
        }
        let mut texts: Vec<&str> = vec![e.user.name.as_str()];
        if let Some(g) = e.user.global_name.as_deref() {
            texts.push(g);
        }
        if let Some(n) = e.nick.as_deref() {
            texts.push(n);
        }
        self.check_names(e.guild_id, e.user.id, &texts).await;
    }

    pub async fn on_member_join(self: &Arc<Self>, e: &MemberAdd) {
        let guild = e.guild_id.get();
        self.counters.join(guild);
        if !e.user.bot {
            let mut texts: Vec<&str> = vec![e.user.name.as_str()];
            if let Some(g) = e.user.global_name.as_deref() {
                texts.push(g);
            }
            self.check_names(e.guild_id, e.user.id, &texts).await;
        }
        let Ok(state) = self.store.guild(guild).await else { return };
        if !state.enabled || !state.templates.iter().any(|(_, t)| t.has_rules_for(When::MemberJoin)) {
            return;
        }
        let user = e.user.id.get();
        let names: Vec<String> = state.templates.iter().flat_map(|(_, t)| t.strike_names()).collect();
        let strikes = if names.is_empty() { HashMap::new() } else { self.counters.strikes(guild, user, &names).await };
        let facts = MsgFacts {
            engine: self, guild, user, channel: 0, channel_s: String::new(), content: String::new(), text_hash: 0, attachments: 0, has_image: false, is_reply: false,
            joined: 0.0, roles: e.roles.iter().map(|r| r.get()).collect(), name: e.user.name.clone(), strikes,
        };
        let s = &state.settings;
        let mut verdicts = Vec::new();
        for (i, t) in &state.templates {
            let it = &s.installed[*i];
            verdicts.extend(t.check(When::MemberJoin, &facts, &it.actions, &it.inputs));
        }
        if !verdicts.is_empty() {
            self.carry_out(e.guild_id, Id::new(1), None, e.user.id, &verdicts, s.log_channel_id.as_deref(), "").await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn carry_out(&self, guild: Id<GuildMarker>, channel: Id<ChannelMarker>, message: Option<Id<MessageMarker>>, user: Id<UserMarker>, verdicts: &[Verdict], log_channel: Option<&str>, content: &str) {
        let plan = merge(verdicts);
        let why = verdicts.iter().map(|v| format!("{} ({})", v.template, v.reason)).collect::<Vec<_>>().join(", ");
        let template = verdicts.first().map(|v| v.template_id.clone()).unwrap_or_default();
        if self.dry_run {
            tracing::info!(guild = guild.get(), user = user.get(), plan = ?plan, "DRY RUN — would act: {why}");
            return;
        }
        self.actions.fetch_add(1, Ordering::Relaxed);
        for step in &plan {
            match step {
                Planned::Delete => {
                    if let Some(id) = message {
                        let _ = self.http.delete_message(channel, id).await;
                    }
                }
                Planned::Strike { name } => self.counters.add_strike(guild.get(), user.get(), name).await,
                Planned::React { emoji } => {
                    if let Some(id) = message {
                        let custom = regex::Regex::new(r"^<a?:(\w+):(\d+)>$").unwrap();
                        let parsed: Option<(u64, String)> = custom.captures(emoji).map(|c| (c[2].parse().unwrap_or(1), c[1].to_string()));
                        let r = match &parsed {
                            Some((eid, name)) => RequestReactionType::Custom { id: Id::<EmojiMarker>::new((*eid).max(1)), name: Some(name.as_str()) },
                            None => RequestReactionType::Unicode { name: emoji },
                        };
                        let _ = self.http.create_reaction(channel, id, &r).await;
                    }
                }
                Planned::Reply { text, delete_after } => {
                    let mentions = AllowedMentions { users: vec![user], ..Default::default() };
                    let mut req = self.http.create_message(channel).content(text).allowed_mentions(Some(&mentions));
                    if let Some(id) = message {
                        req = req.reply(id);
                    }
                    if let Ok(resp) = req.await {
                        if let (Some(secs), Ok(sent)) = (delete_after, resp.model().await) {
                            let http = self.http.clone();
                            let secs = (*secs).min(3600);
                            tokio::spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
                                let _ = http.delete_message(sent.channel_id, sent.id).await;
                            });
                        }
                    }
                }
                Planned::Timeout { seconds, reason } | Planned::Mute { seconds, reason } => {
                    if !self.may_punish(guild.get(), &template) {
                        tracing::warn!(guild = guild.get(), template, "punishment limit reached — paused for this minute");
                        continue;
                    }
                    if matches!(step, Planned::Timeout { .. }) {
                        let until = Timestamp::from_secs(crate::counters::now() as i64 + (*seconds).min(2_419_200) as i64).ok();
                        let _ = self.http.update_guild_member(guild, user).communication_disabled_until(until).await;
                    }
                    self.queue(guild, user, step, reason, &why).await;
                }
                Planned::Warn { reason } | Planned::Jail { reason } => {
                    if !self.may_punish(guild.get(), &template) {
                        continue;
                    }
                    self.queue(guild, user, step, reason, &why).await;
                }
                Planned::Slowmode { delay, seconds } => {
                    let _ = self.http.update_channel(channel).rate_limit_per_user(*delay as u16).await;
                    let http = self.http.clone();
                    let secs = (*seconds).clamp(10, 86_400);
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
                        let _ = http.update_channel(channel).rate_limit_per_user(0).await;
                    });
                }
                Planned::Lock { .. } | Planned::RaidMode { .. } => {
                    tracing::info!(guild = guild.get(), "lock / raid mode requested — not supported yet, logged only");
                }
                Planned::Alert { .. } | Planned::LogOnly => {}
            }
        }
        if plan.iter().any(|p| matches!(p, Planned::Alert { .. })) {
            if let Some(log) = log_channel.and_then(|c| c.parse::<u64>().ok()) {
                let preview: String = content.chars().take(300).collect();
                let text = format!("🛡️ **AutoMod** — <@{}> · {why}\n> {}", user.get(), preview.replace('\n', "\n> "));
                let _ = self.http.create_message(Id::new(log)).content(&text).allowed_mentions(Some(&AllowedMentions::default())).await;
            }
        }
    }

    async fn queue(&self, guild: Id<GuildMarker>, user: Id<UserMarker>, step: &Planned, reason: &str, why: &str) {
        let (kind, seconds) = match step {
            Planned::Warn { .. } => ("warn", 0),
            Planned::Mute { seconds, .. } => ("mute", *seconds),
            Planned::Timeout { seconds, .. } => ("timeout", *seconds),
            Planned::Jail { .. } => ("jail", 0),
            _ => return,
        };
        let record = json!({ "guildId": guild.get().to_string(), "userId": user.get().to_string(), "type": kind, "seconds": seconds, "reason": reason, "source": "automod", "why": why, "at": crate::counters::now() });
        if !self.counters.queue_moderation(&record).await {
            tracing::warn!(guild = guild.get(), "moderation queue unavailable (no Redis) — {kind} not recorded");
        }
    }
}

fn regex_youtube() -> &'static regex::Regex {
    static R: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)https?://(www\.|m\.)?(youtube\.com|youtu\.be)/").unwrap());
    &R
}
