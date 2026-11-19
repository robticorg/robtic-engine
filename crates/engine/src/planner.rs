//! The Discord AutoMod planner: templates that ask for one of Discord's own rules — **spam**, **mention spam** or
//! **word presets** (profanity, sexual content, slurs) — become real Discord AutoMod rules, because only Discord can
//! run them. Everything else (words, regex, checks, Robtic Rules, names) runs on the engine itself.
//!
//! - Rules are named `Robtic · <template>`; the planner only ever creates, replaces or deletes rules with that prefix,
//!   never one a server made by hand.
//! - Every minute it looks at each server with an AutoMod switch; when what a server needs changed (or on start), it
//!   replaces its Robtic rules. AutoMod turned off → its Robtic rules are removed.
//! - Discord allows one rule of each of these kinds per server: if the server already has its own, creating ours fails;
//!   that's logged and left alone (the template's engine checks, e.g. the mention limit, still run).
//! - Dry run: logs what it would do.

use crate::process::Engine;
use robtic_automod::model::{NativeRule, Punishment};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use twilight_model::guild::auto_moderation::{AutoModerationEventType, AutoModerationKeywordPresetType, AutoModerationTriggerType};
use twilight_model::id::marker::{ChannelMarker, GuildMarker, RoleMarker};
use twilight_model::id::Id;

pub const PREFIX: &str = "Robtic · ";
const EVERY: Duration = Duration::from_secs(60);

/// One Discord rule a server needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Want {
    pub kind: NativeRule,
    pub name: String,
    pub block: bool,
    pub explanation: String,
    pub alert_channel: Option<u64>,
    pub timeout_secs: Option<u32>,
    pub mention_limit: u8,
}

/// What a server needs, in a stable order, plus its exemptions (Discord's limits: 20 roles, 50 channels).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    pub wants: Vec<Want>,
    pub exempt_roles: Vec<u64>,
    pub exempt_channels: Vec<u64>,
}

fn trigger_of(kind: NativeRule) -> Option<AutoModerationTriggerType> {
    match kind {
        NativeRule::Spam => Some(AutoModerationTriggerType::Spam),
        NativeRule::MentionSpam => Some(AutoModerationTriggerType::MentionSpam),
        NativeRule::Preset => Some(AutoModerationTriggerType::KeywordPreset),
        NativeRule::Profile => None,
    }
}

pub async fn plan_for(engine: &Engine, guild: u64) -> anyhow::Result<Plan> {
    let state = engine.store.guild(guild).await?;
    if !state.enabled {
        return Ok(Plan::default());
    }
    let s = &state.settings;
    let mut wants: Vec<Want> = Vec::new();
    for (i, t) in &state.templates {
        let Some(kind) = t.native else { continue };
        if trigger_of(kind).is_none() || wants.iter().any(|w| w.kind == kind) {
            continue; // one Discord rule per kind
        }
        let a = &s.installed[*i].actions;
        wants.push(Want {
            kind,
            name: format!("{PREFIX}{}", t.name).chars().take(100).collect(),
            block: a.remove,
            explanation: a.reason.chars().take(150).collect(),
            alert_channel: if a.alert { s.log_channel_id.as_deref().and_then(|c| c.parse().ok()) } else { None },
            // Discord only times out from keyword and mention-spam rules.
            timeout_secs: (kind == NativeRule::MentionSpam && a.punish == Punishment::Timeout).then(|| (a.minutes.clamp(1, 40_320) * 60) as u32),
            mention_limit: t.mention_limit,
        });
    }
    wants.sort_by_key(|w| format!("{:?}", w.kind));
    Ok(Plan {
        wants,
        exempt_roles: s.ignored_role_ids.iter().filter_map(|r| r.parse().ok()).take(20).collect(),
        exempt_channels: s.ignored_channel_ids.iter().filter_map(|c| c.parse().ok()).take(50).collect(),
    })
}

/// Replaces this server's Robtic rules with the plan.
pub async fn apply(engine: &Engine, guild: u64, plan: &Plan) -> anyhow::Result<()> {
    let gid: Id<GuildMarker> = Id::new(guild);
    let http = &engine.http;
    let existing = http.auto_moderation_rules(gid).await?.model().await?;
    let ours: Vec<_> = existing.iter().filter(|r| r.name.starts_with(PREFIX)).collect();
    if engine.dry_run {
        tracing::info!(guild, remove = ours.len(), create = ?plan.wants.iter().map(|w| &w.name).collect::<Vec<_>>(), "DRY RUN — Discord AutoMod rules");
        return Ok(());
    }
    for r in &ours {
        if let Err(e) = http.delete_auto_moderation_rule(gid, r.id).await {
            tracing::warn!(guild, rule = %r.name, "deleting a Robtic AutoMod rule failed: {e}");
        }
    }
    let roles: Vec<Id<RoleMarker>> = plan.exempt_roles.iter().map(|r| Id::new(*r)).collect();
    let channels: Vec<Id<ChannelMarker>> = plan.exempt_channels.iter().map(|c| Id::new(*c)).collect();
    for w in &plan.wants {
        let Some(trigger) = trigger_of(w.kind) else { continue };
        // A server's own rule of the same kind takes Discord's only slot: leave it alone.
        if existing.iter().any(|r| !r.name.starts_with(PREFIX) && r.trigger_type == trigger) {
            tracing::info!(guild, rule = %w.name, "the server has its own {trigger:?} rule — not creating ours");
            continue;
        }
        let mut req = http.create_auto_moderation_rule(gid, &w.name, AutoModerationEventType::MessageSend).enabled(true).exempt_roles(&roles).exempt_channels(&channels);
        if w.block {
            req = if w.explanation.trim().is_empty() { req.action_block_message() } else { req.action_block_message_with_explanation(&w.explanation) };
        }
        if let Some(ch) = w.alert_channel {
            req = req.action_send_alert_message(Id::new(ch));
        }
        if let Some(secs) = w.timeout_secs {
            req = req.action_timeout(secs);
        }
        if !w.block && w.alert_channel.is_none() && w.timeout_secs.is_none() {
            req = req.action_block_message(); // Discord needs at least one action
        }
        let presets = [AutoModerationKeywordPresetType::Profanity, AutoModerationKeywordPresetType::SexualContent, AutoModerationKeywordPresetType::Slurs];
        let res = match w.kind {
            NativeRule::Spam => req.with_spam().await,
            NativeRule::MentionSpam => req.with_mention_spam(w.mention_limit).await,
            NativeRule::Preset => req.with_keyword_preset(&presets, &[]).await,
            NativeRule::Profile => continue,
        };
        match res {
            Ok(_) => tracing::info!(guild, rule = %w.name, "Discord AutoMod rule created"),
            Err(e) => tracing::warn!(guild, rule = %w.name, "creating the Discord AutoMod rule failed (missing Manage Server?): {e}"),
        }
    }
    Ok(())
}

/// Runs forever: re-plans every server with an AutoMod switch each minute and applies what changed.
pub async fn run(engine: Arc<Engine>) {
    let mut applied: HashMap<u64, Plan> = HashMap::new();
    loop {
        if engine.connected.load(std::sync::atomic::Ordering::Relaxed) {
            match engine.store.automod_guilds().await {
                Ok(guilds) => {
                    for guild in guilds {
                        let plan = match plan_for(&engine, guild).await {
                            Ok(p) => p,
                            Err(e) => {
                                tracing::warn!(guild, "planning Discord AutoMod rules failed: {e}");
                                continue;
                            }
                        };
                        // Nothing to do for a server that never had rules and needs none.
                        if applied.get(&guild) == Some(&plan) || (plan.wants.is_empty() && !applied.contains_key(&guild) && !had_rules(&engine, guild).await) {
                            applied.insert(guild, plan);
                            continue;
                        }
                        // Remembered even on failure (usually a missing permission): retried when the plan changes or the
                        // engine restarts, instead of every minute.
                        if let Err(e) = apply(&engine, guild, &plan).await {
                            tracing::warn!(guild, "syncing Discord AutoMod rules failed: {e}");
                        }
                        applied.insert(guild, plan);
                    }
                }
                Err(e) => tracing::warn!("listing AutoMod servers failed: {e}"),
            }
        }
        tokio::time::sleep(EVERY).await;
    }
}

/// Whether the server still has Robtic rules from before (only asked once per server per process).
async fn had_rules(engine: &Engine, guild: u64) -> bool {
    match engine.http.auto_moderation_rules(Id::new(guild)).await {
        Ok(r) => r.model().await.map(|rules| rules.iter().any(|x| x.name.starts_with(PREFIX))).unwrap_or(false),
        Err(_) => false,
    }
}
