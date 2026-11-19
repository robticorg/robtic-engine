//! Reading what the dashboard saved, cached per guild for 30 s (the dashboard promises "within a minute").
//!
//! - `guildfeatures` `{ guildId, key: "automod", enabled }` — AutoMod is **off unless a server turned it on**
//! - `automodsettings` `{ guildId, installed, allowList, ignored…, logChannelId, … }`
//! - `automodtemplateversions` `{ templateId, version, name, contents }` (falls back to `automodtemplates`)

use anyhow::Result;
use mongodb::bson::{doc, from_document, Document};
use mongodb::{Collection, Database};
use robtic_automod::model::{Settings, TemplateVersion};
use robtic_automod::CompiledTemplate;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

const TTL: Duration = Duration::from_secs(30);

pub struct GuildState {
    pub enabled: bool,
    pub settings: Settings,
    /// Installed + enabled templates, compiled, in install order (with their index in `settings.installed`).
    pub templates: Vec<(usize, Arc<CompiledTemplate>)>,
}

pub struct Store {
    db: Database,
    guilds: RwLock<HashMap<u64, (Instant, Arc<GuildState>)>>,
    compiled: RwLock<HashMap<String, Arc<CompiledTemplate>>>,
}

impl Store {
    pub fn new(db: Database) -> Self {
        Self { db, guilds: RwLock::new(HashMap::new()), compiled: RwLock::new(HashMap::new()) }
    }

    fn col(&self, name: &str) -> Collection<Document> {
        self.db.collection(name)
    }

    /// Every server with an AutoMod switch (on or off): the planner keeps their Discord rules in line.
    pub async fn automod_guilds(&self) -> Result<Vec<u64>> {
        use futures_util::TryStreamExt;
        let mut cur = self.col("guildfeatures").find(doc! { "key": "automod" }).projection(doc! { "guildId": 1 }).await?;
        let mut out = Vec::new();
        while let Some(d) = cur.try_next().await? {
            if let Some(id) = d.get_str("guildId").ok().and_then(|g| g.parse().ok()) {
                out.push(id);
            }
        }
        Ok(out)
    }

    pub async fn ping(&self) -> bool {
        self.db.run_command(doc! { "ping": 1 }).await.is_ok()
    }

    pub async fn guild(&self, guild_id: u64) -> Result<Arc<GuildState>> {
        if let Some((at, state)) = self.guilds.read().await.get(&guild_id) {
            if at.elapsed() < TTL {
                return Ok(state.clone());
            }
        }
        let state = Arc::new(self.load(guild_id).await?);
        let mut g = self.guilds.write().await;
        if g.len() > 20_000 {
            g.retain(|_, (at, _)| at.elapsed() < TTL);
        }
        g.insert(guild_id, (Instant::now(), state.clone()));
        Ok(state)
    }

    async fn load(&self, guild_id: u64) -> Result<GuildState> {
        let gid = guild_id.to_string();
        let feature = self.col("guildfeatures").find_one(doc! { "guildId": &gid, "key": "automod" }).await?;
        let enabled = feature.and_then(|d| d.get_bool("enabled").ok()).unwrap_or(false);
        if !enabled {
            return Ok(GuildState { enabled: false, settings: Settings::default(), templates: Vec::new() });
        }
        let settings: Settings = match self.col("automodsettings").find_one(doc! { "guildId": &gid }).await? {
            Some(d) => from_document(d).unwrap_or_default(),
            None => Settings::default(),
        };
        let mut templates = Vec::new();
        for (i, it) in settings.installed.iter().enumerate().filter(|(_, it)| it.enabled) {
            match self.template(&it.template_id, it.version, &settings.allow_list).await {
                Ok(Some(t)) => templates.push((i, t)),
                Ok(None) => tracing::warn!(guild = guild_id, template = %it.template_id, version = it.version, "installed template not found"),
                Err(e) => tracing::warn!(guild = guild_id, template = %it.template_id, "loading template failed: {e}"),
            }
        }
        Ok(GuildState { enabled, settings, templates })
    }

    async fn template(&self, id: &str, version: u32, server_allow: &[String]) -> Result<Option<Arc<CompiledTemplate>>> {
        let key = format!("{id}@{version}#{}", server_allow.join("\u{1}"));
        if let Some(t) = self.compiled.read().await.get(&key) {
            return Ok(Some(t.clone()));
        }
        let doc = match self.col("automodtemplateversions").find_one(doc! { "templateId": id, "version": version as i64 }).await? {
            Some(d) => Some(d),
            None => self.col("automodtemplates").find_one(doc! { "templateId": id }).await?,
        };
        let Some(doc) = doc else { return Ok(None) };
        let tv: TemplateVersion = from_document(doc)?;
        let compiled = Arc::new(CompiledTemplate::compile(&tv, server_allow));
        let mut c = self.compiled.write().await;
        if c.len() > 5_000 {
            c.clear();
        }
        c.insert(key, compiled.clone());
        Ok(Some(compiled))
    }
}
