//! What plugins read and write in MongoDB (Documents/plugins.md §5):
//!
//! - `plugininstalls` `{ guildId, pluginId, version, enabled, settings: { <input>: json }, updatedAt }`
//! - `pluginversions` `{ pluginId, version, code }`: the Robtic Rules source, checked here before it runs
//! - `pluginstore` `{ guildId, pluginId, scope: "member"|"server", memberId?, data: { <key>: json } }`
//! - `pluginrows` `{ guildId, pluginId, input, rows: [{ id, row }] }`: the rows of each table input as the engine last
//!   saw them, so a row the server adds, edits or removes on the settings page becomes an event
//! - `serverconfigs.language` (the System bot's): which side of bilingual text a server reads
//!
//! Installs are cached per guild for 30 s (the dashboard promises "within a minute"), checked plugins by version.

use anyhow::Result;
use futures_util::TryStreamExt;
use mongodb::bson::{doc, Bson, Document};
use mongodb::options::FindOptions;
use mongodb::{Collection, Database};
use rrl::ast::Plugin;
use rrl::eval::{self, Outcome, Settings};
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

const TTL: Duration = Duration::from_secs(30);

/// One plugin installed on one server, ready to run.
pub struct Installed {
    pub plugin_id: String,
    pub version: u32,
    pub plugin: Arc<Plugin>,
    pub settings: Settings,
    /// It reads server tags (the engine then asks Discord on member updates).
    pub reads_tags: bool,
}

pub struct GuildPlugins {
    pub language: String,
    pub list: Vec<Arc<Installed>>,
}

pub struct Data {
    db: Database,
    guilds: RwLock<HashMap<u64, (Instant, Arc<GuildPlugins>)>>,
    /// `pluginId@version` → the checked plugin, or why it can't run.
    compiled: RwLock<HashMap<String, Result<Arc<Plugin>, String>>>,
}

pub fn json_of(b: Bson) -> Json {
    b.into_relaxed_extjson()
}

fn doc_json(d: Option<&Document>) -> BTreeMap<String, Json> {
    d.map(|d| d.iter().map(|(k, v)| (k.clone(), json_of(v.clone()))).collect()).unwrap_or_default()
}

impl Data {
    pub fn new(db: Database) -> Self {
        Self { db, guilds: RwLock::new(HashMap::new()), compiled: RwLock::new(HashMap::new()) }
    }

    fn col(&self, name: &str) -> Collection<Document> {
        self.db.collection(name)
    }

    /// The plugins switched on for a server.
    pub async fn guild(&self, guild: u64) -> Result<Arc<GuildPlugins>> {
        if let Some((at, g)) = self.guilds.read().await.get(&guild) {
            if at.elapsed() < TTL {
                return Ok(g.clone());
            }
        }
        let g = Arc::new(self.load(guild).await?);
        let mut all = self.guilds.write().await;
        if all.len() > 20_000 {
            all.retain(|_, (at, _)| at.elapsed() < TTL);
        }
        all.insert(guild, (Instant::now(), g.clone()));
        Ok(g)
    }

    /// Forgets a server's cached installs (after the command sync saw a change).
    pub async fn forget(&self, guild: u64) {
        self.guilds.write().await.remove(&guild);
    }

    async fn load(&self, guild: u64) -> Result<GuildPlugins> {
        let gid = guild.to_string();
        let language = match self.col("serverconfigs").find_one(doc! { "guildId": &gid }).projection(doc! { "language": 1 }).await? {
            Some(d) if d.get_str("language") == Ok("en") => "en".to_string(),
            // Unset: Arabic, as the System bot does.
            _ => "ar".to_string(),
        };
        let mut list = vec![];
        let mut cur = self.col("plugininstalls").find(doc! { "guildId": &gid, "enabled": true }).await?;
        while let Some(d) = cur.try_next().await? {
            let Ok(plugin_id) = d.get_str("pluginId").map(str::to_string) else { continue };
            let version = d.get_i64("version").map(|v| v as u32).or_else(|_| d.get_i32("version").map(|v| v as u32)).unwrap_or(1);
            let plugin = match self.plugin(&plugin_id, version).await {
                Ok(p) => p,
                Err(why) => {
                    tracing::warn!(guild, plugin = %plugin_id, version, "plugin can't run: {why}");
                    continue;
                }
            };
            let saved = match json_of(Bson::Document(d.get_document("settings").cloned().unwrap_or_default())) {
                Json::Object(m) => m,
                _ => Default::default(),
            };
            let settings = eval::settings_from_json(&plugin, &saved);
            let missing = eval::missing_required(&plugin, &settings);
            if !missing.is_empty() {
                tracing::info!(guild, plugin = %plugin_id, "plugin waits for settings: {}", missing.join(", "));
                continue;
            }
            let reads_tags = super::reads_tags(&plugin);
            list.push(Arc::new(Installed { plugin_id, version, plugin, settings, reads_tags }));
        }
        Ok(GuildPlugins { language, list })
    }

    /// A plugin version's code, read and checked once. Anything with an error never runs.
    async fn plugin(&self, id: &str, version: u32) -> Result<Arc<Plugin>, String> {
        let key = format!("{id}@{version}");
        if let Some(r) = self.compiled.read().await.get(&key) {
            return r.clone();
        }
        let r = match self.col("pluginversions").find_one(doc! { "pluginId": id, "version": version as i64 }).await {
            Err(e) => return Err(format!("reading its code failed: {e}")),
            Ok(None) => Err(format!("no code for version {version}")),
            Ok(Some(d)) => match d.get_str("code") {
                Err(_) => Err("its code is missing".to_string()),
                Ok(code) => {
                    let (p, report) = rrl::check_source(code);
                    match p {
                        Some(p) if report.ok() => Ok(Arc::new(p)),
                        _ => Err(format!("its code has errors: {}", report.errors().map(|d| d.to_string()).collect::<Vec<_>>().join("; "))),
                    }
                }
            },
        };
        let mut c = self.compiled.write().await;
        if c.len() > 2_000 {
            c.clear();
        }
        c.insert(key, r.clone());
        r
    }

    /// Every server with a plugin switched on (for the command sync), with when its installs last changed.
    pub async fn installed_guilds(&self) -> Result<HashMap<u64, i64>> {
        let mut out: HashMap<u64, i64> = HashMap::new();
        let mut cur = self.col("plugininstalls").find(doc! {}).projection(doc! { "guildId": 1, "updatedAt": 1, "enabled": 1 }).await?;
        while let Some(d) = cur.try_next().await? {
            let Some(g) = d.get_str("guildId").ok().and_then(|g| g.parse().ok()) else { continue };
            let at = d.get_datetime("updatedAt").map(|t| t.timestamp_millis()).unwrap_or(0);
            let e = out.entry(g).or_insert(0);
            *e = (*e).max(at);
        }
        Ok(out)
    }

    // ── storage ───────────────────────────────────────────────────────────────────────────────────

    pub async fn member_stores(&self, guild: u64, plugin: &str, members: &[String]) -> Result<HashMap<String, BTreeMap<String, Json>>> {
        let mut out = HashMap::new();
        if members.is_empty() {
            return Ok(out);
        }
        let mut cur = self.col("pluginstore").find(doc! { "guildId": guild.to_string(), "pluginId": plugin, "scope": "member", "memberId": { "$in": members } }).await?;
        while let Some(d) = cur.try_next().await? {
            if let Ok(m) = d.get_str("memberId") {
                out.insert(m.to_string(), doc_json(d.get_document("data").ok()));
            }
        }
        Ok(out)
    }

    /// `store row.…` values of one table row.
    pub async fn row_store(&self, guild: u64, plugin: &str, row: &str) -> Result<BTreeMap<String, Json>> {
        let d = self.col("pluginstore").find_one(doc! { "guildId": guild.to_string(), "pluginId": plugin, "scope": "row", "memberId": row }).await?;
        Ok(doc_json(d.as_ref().and_then(|d| d.get_document("data").ok())))
    }

    /// Keeps one stored value (where `send … as` put its message).
    pub async fn keep(&self, guild: u64, plugin: &str, scope: &str, owner: &str, key: &str, value: &str) -> Result<()> {
        let mut filter = doc! { "guildId": guild.to_string(), "pluginId": plugin, "scope": scope };
        if scope != "server" {
            filter.insert("memberId", owner);
        }
        self.col("pluginstore").update_one(filter, doc! { "$set": { format!("data.{key}"): value } }).upsert(true).await?;
        Ok(())
    }

    pub async fn server_store(&self, guild: u64, plugin: &str) -> Result<BTreeMap<String, Json>> {
        let d = self.col("pluginstore").find_one(doc! { "guildId": guild.to_string(), "pluginId": plugin, "scope": "server" }).await?;
        Ok(doc_json(d.as_ref().and_then(|d| d.get_document("data").ok())))
    }

    /// The highest `n` members by a stored number.
    pub async fn top(&self, guild: u64, plugin: &str, key: &str, n: usize) -> Result<Vec<(String, f64)>> {
        let field = format!("data.{key}");
        let opts = FindOptions::builder().sort(doc! { &field: -1 }).limit(n as i64).build();
        let mut cur = self.col("pluginstore").find(doc! { "guildId": guild.to_string(), "pluginId": plugin, "scope": "member", &field: { "$gt": 0 } }).with_options(opts).await?;
        let mut out = vec![];
        while let Some(d) = cur.try_next().await? {
            let v = d.get_document("data").ok().and_then(|x| x.get(key)).and_then(|b| json_of(b.clone()).as_f64());
            if let (Ok(m), Some(v)) = (d.get_str("memberId"), v) {
                out.push((m.to_string(), v));
            }
        }
        Ok(out)
    }

    /// Writes what a run changed. `null` values go back to their default (removed).
    pub async fn write(&self, guild: u64, plugin: &str, out: &Outcome) -> Result<()> {
        let gid = guild.to_string();
        let col = self.col("pluginstore");
        let update = |clear: bool, set: &BTreeMap<String, Json>| -> Result<Document> {
            let mut sets = Document::new();
            let mut unsets = Document::new();
            for (k, v) in set {
                if v.is_null() {
                    unsets.insert(format!("data.{k}"), "");
                } else {
                    sets.insert(format!("data.{k}"), mongodb::bson::to_bson(v)?);
                }
            }
            let mut u = Document::new();
            if clear {
                // Forget everything, then keep only what this run set.
                let data: Document = set.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| Ok((k.clone(), mongodb::bson::to_bson(v)?))).collect::<Result<_>>()?;
                u.insert("$set", doc! { "data": data });
                return Ok(u);
            }
            if !sets.is_empty() {
                u.insert("$set", sets);
            }
            if !unsets.is_empty() {
                u.insert("$unset", unsets);
            }
            Ok(u)
        };
        for (member, w) in &out.member_writes {
            let u = update(w.clear, &w.set)?;
            if u.is_empty() {
                continue;
            }
            col.update_one(doc! { "guildId": &gid, "pluginId": plugin, "scope": "member", "memberId": member }, u).upsert(true).await?;
        }
        for (row, w) in &out.row_writes {
            let u = update(false, &w.set)?;
            if !u.is_empty() {
                col.update_one(doc! { "guildId": &gid, "pluginId": plugin, "scope": "row", "memberId": row }, u).upsert(true).await?;
            }
        }
        if !out.server_writes.is_empty() {
            let u = update(false, &out.server_writes)?;
            if !u.is_empty() {
                col.update_one(doc! { "guildId": &gid, "pluginId": plugin, "scope": "server" }, u).upsert(true).await?;
            }
        }
        Ok(())
    }

    // ── table rows the engine has seen ────────────────────────────────────────────────────────────

    /// `None`: never looked at (the first look only notes the rows).
    pub async fn seen_rows(&self, guild: u64, plugin: &str, input: &str) -> Result<Option<BTreeMap<String, Json>>> {
        let d = self.col("pluginrows").find_one(doc! { "guildId": guild.to_string(), "pluginId": plugin, "input": input }).await?;
        Ok(d.map(|d| {
            d.get_array("rows")
                .map(|a| a.iter().filter_map(Bson::as_document).filter_map(|r| Some((r.get_str("id").ok()?.to_string(), json_of(r.get("row")?.clone())))).collect())
                .unwrap_or_default()
        }))
    }

    pub async fn save_rows(&self, guild: u64, plugin: &str, input: &str, rows: &BTreeMap<String, Json>) -> Result<()> {
        let list: Vec<Document> = rows.iter().map(|(id, row)| Ok(doc! { "id": id, "row": mongodb::bson::to_bson(row)? })).collect::<Result<_>>()?;
        self.col("pluginrows").update_one(doc! { "guildId": guild.to_string(), "pluginId": plugin, "input": input }, doc! { "$set": { "rows": list } }).upsert(true).await?;
        Ok(())
    }

    /// Timers a move from the bot's built-in code asks to start (`plugintimerseeds`), taken once:
    /// (plugin, timer name, member, unix seconds).
    pub async fn take_timer_seeds(&self, guild: u64) -> Result<Vec<(String, String, u64, f64)>> {
        let col = self.col("plugintimerseeds");
        let mut out = vec![];
        let mut cur = col.find(doc! { "guildId": guild.to_string() }).await?;
        let mut ids = vec![];
        while let Some(d) = cur.try_next().await? {
            let plugin = d.get_str("pluginId").unwrap_or_default().to_string();
            for t in d.get_array("timers").map(|a| a.iter().filter_map(Bson::as_document).collect::<Vec<_>>()).unwrap_or_default() {
                let member = t.get_str("member").ok().and_then(|m| m.parse::<u64>().ok());
                let at = t.get("at").and_then(|b| json_of(b.clone()).as_f64());
                if let (Ok(name), Some(member), Some(at)) = (t.get_str("name"), member, at) {
                    out.push((plugin.clone(), name.to_string(), member, at));
                }
            }
            if let Ok(id) = d.get_object_id("_id") {
                ids.push(id);
            }
        }
        if !ids.is_empty() {
            col.delete_many(doc! { "_id": { "$in": ids } }).await?;
        }
        Ok(out)
    }

    // ── what the System bot keeps ─────────────────────────────────────────────────────────────────

    /// `member.level`: the combined level (`activityxps`).
    pub async fn level(&self, guild: u64, user: u64) -> f64 {
        let d = self.col("activityxps").find_one(doc! { "guildId": guild.to_string(), "discordId": user.to_string() }).projection(doc! { "level": 1 }).await.ok().flatten();
        d.and_then(|d| d.get("level").map(|b| json_of(b.clone()))).and_then(|j| j.as_f64()).unwrap_or(0.0)
    }

    /// `member.warnings`: active warns (`punishments`).
    pub async fn warnings(&self, guild: u64, user: u64) -> f64 {
        self.col("punishments").count_documents(doc! { "guildId": guild.to_string(), "userId": user.to_string(), "type": "warn", "active": true }).await.map(|n| n as f64).unwrap_or(0.0)
    }

    // ── commands the engine registered ────────────────────────────────────────────────────────────

    /// `name` → (command id, hash of its definition).
    pub async fn registered(&self, guild: u64) -> Result<HashMap<String, (u64, String)>> {
        let d = self.col("plugincommands").find_one(doc! { "guildId": guild.to_string() }).await?;
        let mut out = HashMap::new();
        if let Some(arr) = d.as_ref().and_then(|d| d.get_array("commands").ok()) {
            for c in arr.iter().filter_map(Bson::as_document) {
                if let (Ok(name), Some(id), Ok(hash)) = (c.get_str("name"), c.get_str("id").ok().and_then(|i| i.parse().ok()), c.get_str("hash")) {
                    out.insert(name.to_string(), (id, hash.to_string()));
                }
            }
        }
        Ok(out)
    }

    pub async fn save_registered(&self, guild: u64, cmds: &HashMap<String, (u64, String)>) -> Result<()> {
        let list: Vec<Document> = cmds.iter().map(|(n, (id, h))| doc! { "name": n, "id": id.to_string(), "hash": h }).collect();
        self.col("plugincommands").update_one(doc! { "guildId": guild.to_string() }, doc! { "$set": { "commands": list } }).upsert(true).await?;
        Ok(())
    }
}

/// Against a real MongoDB: `ENGINE_TEST_MONGO=mongodb://… cargo test -p robtic-engine -- --ignored`.
#[cfg(test)]
mod mongo_tests {
    use super::*;
    use rrl::eval::{MemberWrite, Outcome};

    #[tokio::test]
    #[ignore]
    async fn installs_storage_and_top() {
        let Ok(uri) = std::env::var("ENGINE_TEST_MONGO") else { return };
        let client = mongodb::Client::with_uri_str(&uri).await.unwrap();
        let db = client.database("robtic_engine_test");
        db.drop().await.unwrap();
        let code = include_str!("../../../rrl/examples/streaks.rrl");
        db.collection::<Document>("pluginversions").insert_one(doc! { "pluginId": "streaks", "version": 1_i64, "code": code }).await.unwrap();
        db.collection::<Document>("pluginversions").insert_one(doc! { "pluginId": "broken", "version": 1_i64, "code": "plugin \"B\" for system\nversion 1\nrule \"x\"\nwhen nope\nthen delete\n" }).await.unwrap();
        let installs = db.collection::<Document>("plugininstalls");
        installs.insert_one(doc! { "guildId": "1", "pluginId": "streaks", "version": 1_i64, "enabled": true, "settings": { "channels": ["10"], "min_length": 3 }, "updatedAt": mongodb::bson::DateTime::now() }).await.unwrap();
        installs.insert_one(doc! { "guildId": "1", "pluginId": "broken", "version": 1_i64, "enabled": true, "settings": {} }).await.unwrap();
        // Required `channels` missing: waits.
        installs.insert_one(doc! { "guildId": "2", "pluginId": "streaks", "version": 1_i64, "enabled": true, "settings": {} }).await.unwrap();

        let data = Data::new(db.clone());
        let g = data.guild(1).await.unwrap();
        assert_eq!(g.language, "ar", "no serverconfig: Arabic, like the bot");
        assert_eq!(g.list.len(), 1, "the broken plugin never runs");
        assert_eq!(g.list[0].settings.get("min_length"), Some(&rrl::eval::Value::Number(3.0)));
        assert!(data.guild(2).await.unwrap().list.is_empty(), "waits for its required settings");

        let mut out = Outcome::default();
        out.member_writes.insert("100".into(), MemberWrite { clear: false, set: BTreeMap::from([("streak".to_string(), Json::from(4)), ("best".to_string(), Json::from(4))]) });
        out.member_writes.insert("200".into(), MemberWrite { clear: false, set: BTreeMap::from([("streak".to_string(), Json::from(9))]) });
        out.server_writes.insert("total".into(), Json::from(2));
        data.write(1, "streaks", &out).await.unwrap();
        // Back to the default, and forget-everything.
        let mut out = Outcome::default();
        out.member_writes.insert("100".into(), MemberWrite { clear: false, set: BTreeMap::from([("best".to_string(), Json::Null)]) });
        out.member_writes.insert("300".into(), MemberWrite { clear: true, set: BTreeMap::from([("streak".to_string(), Json::from(1))]) });
        data.write(1, "streaks", &out).await.unwrap();

        let s = data.member_stores(1, "streaks", &["100".into(), "200".into(), "300".into()]).await.unwrap();
        assert_eq!(s["100"].get("streak"), Some(&Json::from(4)));
        assert_eq!(s["100"].get("best"), None);
        assert_eq!(s["300"].len(), 1);
        assert_eq!(data.server_store(1, "streaks").await.unwrap().get("total"), Some(&Json::from(2)));
        let top = data.top(1, "streaks", "streak", 2).await.unwrap();
        assert_eq!(top, vec![("200".to_string(), 9.0), ("100".to_string(), 4.0)]);
        assert!(data.installed_guilds().await.unwrap().contains_key(&1));

        let mut cmds = HashMap::new();
        cmds.insert("streak".to_string(), (55_u64, "h".to_string()));
        data.save_registered(1, &cmds).await.unwrap();
        assert_eq!(data.registered(1).await.unwrap(), cmds);
        db.drop().await.unwrap();
    }
}

#[cfg(test)]
mod mongo_rows_tests {
    use super::*;

    #[tokio::test]
    #[ignore]
    async fn seen_rows_round_trip() {
        let Ok(uri) = std::env::var("ENGINE_TEST_MONGO") else { return };
        let db = mongodb::Client::with_uri_str(&uri).await.unwrap().database("robtic_engine_rows_test");
        db.drop().await.unwrap();
        let data = Data::new(db.clone());
        assert_eq!(data.seen_rows(1, "partners", "partners").await.unwrap(), None, "never looked at");
        let rows = BTreeMap::from([("r1".to_string(), serde_json::json!({ "name": "Robtic", "representative": "123456789012345678" }))]);
        data.save_rows(1, "partners", "partners", &rows).await.unwrap();
        assert_eq!(data.seen_rows(1, "partners", "partners").await.unwrap(), Some(rows));
        data.save_rows(1, "partners", "partners", &BTreeMap::new()).await.unwrap();
        assert_eq!(data.seen_rows(1, "partners", "partners").await.unwrap(), Some(BTreeMap::new()), "an empty table is still looked at");
        // Row storage: a run's row writes, and the message `send … as row.post` kept.
        let mut out = rrl::eval::Outcome::default();
        out.row_writes.insert("r1".into(), rrl::eval::MemberWrite { clear: false, set: BTreeMap::from([("number".to_string(), serde_json::json!(3))]) });
        data.write(1, "partners", &out).await.unwrap();
        data.keep(1, "partners", "row", "r1", "post", "10/20").await.unwrap();
        let r = data.row_store(1, "partners", "r1").await.unwrap();
        assert_eq!(r.get("number"), Some(&serde_json::json!(3)));
        assert_eq!(r.get("post"), Some(&serde_json::json!("10/20")));
        data.keep(1, "partners", "server", "", "last", "1/2").await.unwrap();
        // Timer seeds are taken once.
        db.collection::<Document>("plugintimerseeds").insert_one(doc! { "guildId": "1", "pluginId": "streaks", "timers": [{ "name": "lost", "member": "123", "at": 1_800_000_000_i64 }] }).await.unwrap();
        assert_eq!(data.take_timer_seeds(1).await.unwrap(), vec![("streaks".to_string(), "lost".to_string(), 123, 1_800_000_000.0)]);
        assert!(data.take_timer_seeds(1).await.unwrap().is_empty());
        assert_eq!(data.server_store(1, "partners").await.unwrap().get("last"), Some(&serde_json::json!("1/2")));
        db.drop().await.unwrap();
    }
}
