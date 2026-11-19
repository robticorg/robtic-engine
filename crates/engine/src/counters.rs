//! Sliding-window counters for rules and checks (messages per member / channel, repeated text, joins) — in memory,
//! one active engine per shard — and strikes, which live in Redis (they last up to 30 days and survive restarts).

use redis::aio::MultiplexedConnection;
use redis::AsyncCommands;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Longest in-memory window (rules can ask for more; older events simply aren't remembered).
const KEEP_SECS: f64 = 600.0;

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

#[derive(Default)]
struct Windows {
    member: HashMap<(u64, u64), VecDeque<(f64, u64)>>, // (guild, user) → (time, text hash)
    channel: HashMap<u64, VecDeque<f64>>,
    joins: HashMap<u64, VecDeque<f64>>,
}

pub struct Counters {
    w: Mutex<Windows>,
    redis: Option<MultiplexedConnection>,
}

fn trim<T>(q: &mut VecDeque<T>, t: f64, time: impl Fn(&T) -> f64) {
    while q.front().is_some_and(|x| t - time(x) > KEEP_SECS) {
        q.pop_front();
    }
}

impl Counters {
    pub fn new(redis: Option<MultiplexedConnection>) -> Self {
        Self { w: Mutex::new(Windows::default()), redis }
    }

    /// Records a message before rules run (so "messages in 5 s" includes this one).
    pub fn message(&self, guild: u64, user: u64, channel: u64, text_hash: u64) {
        let t = now();
        let mut w = self.w.lock().unwrap();
        let q = w.member.entry((guild, user)).or_default();
        q.push_back((t, text_hash));
        trim(q, t, |x| x.0);
        let c = w.channel.entry(channel).or_default();
        c.push_back(t);
        trim(c, t, |x| *x);
        if w.member.len() > 200_000 {
            w.member.retain(|_, q| q.back().is_some_and(|x| t - x.0 < KEEP_SECS));
        }
    }

    pub fn join(&self, guild: u64) {
        let t = now();
        let mut w = self.w.lock().unwrap();
        let q = w.joins.entry(guild).or_default();
        q.push_back(t);
        trim(q, t, |x| *x);
    }

    pub fn member_messages(&self, guild: u64, user: u64, window: f64) -> f64 {
        let t = now();
        self.w.lock().unwrap().member.get(&(guild, user)).map(|q| q.iter().filter(|x| t - x.0 <= window).count() as f64).unwrap_or(0.0)
    }

    /// Earlier messages from this member with the same text (the current one not counted).
    pub fn same_message(&self, guild: u64, user: u64, text_hash: u64, window: f64) -> f64 {
        let t = now();
        let n = self.w.lock().unwrap().member.get(&(guild, user)).map(|q| q.iter().filter(|x| t - x.0 <= window && x.1 == text_hash).count()).unwrap_or(0);
        n.saturating_sub(1) as f64
    }

    pub fn channel_messages(&self, channel: u64, window: f64) -> f64 {
        let t = now();
        self.w.lock().unwrap().channel.get(&channel).map(|q| q.iter().filter(|x| t - *x <= window).count() as f64).unwrap_or(0.0)
    }

    pub fn joins(&self, guild: u64, window: f64) -> f64 {
        let t = now();
        self.w.lock().unwrap().joins.get(&guild).map(|q| q.iter().filter(|x| t - *x <= window).count() as f64).unwrap_or(0.0)
    }

    fn strike_key(guild: u64, user: u64, name: &str) -> String {
        format!("robtic:engine:strikes:{guild}:{user}:{name}")
    }

    /// Timestamps of a member's strikes of these names in the last 30 days (fetched once per message).
    pub async fn strikes(&self, guild: u64, user: u64, names: &[String]) -> HashMap<String, Vec<f64>> {
        let mut out = HashMap::new();
        let Some(mut r) = self.redis.clone() else { return out };
        let since = now() - 30.0 * 86_400.0;
        for name in names {
            let times: Vec<f64> = r.zrangebyscore(Self::strike_key(guild, user, name), since, "+inf").await.unwrap_or_default();
            out.insert(name.clone(), times);
        }
        out
    }

    pub async fn add_strike(&self, guild: u64, user: u64, name: &str) {
        let Some(mut r) = self.redis.clone() else { return };
        let key = Self::strike_key(guild, user, name);
        let t = now();
        let _: Result<(), _> = r.zadd(&key, t, t).await;
        let _: Result<(), _> = r.zrembyscore(&key, "-inf", t - 30.0 * 86_400.0).await;
        let _: Result<(), _> = r.expire(&key, 31 * 86_400).await;
    }

    /// Hands a moderation record (warn / mute / jail) to the System bot through a Redis queue — protection never
    /// waits for the bot; the bot records it (reasons, staff points) when it's up.
    pub async fn queue_moderation(&self, record: &serde_json::Value) -> bool {
        let Some(mut r) = self.redis.clone() else { return false };
        r.lpush::<_, _, ()>("robtic:automod:moderation", record.to_string()).await.is_ok()
    }
}
