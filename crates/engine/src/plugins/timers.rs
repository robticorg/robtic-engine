//! Plugin timers in one Redis sorted set (score = when it's due). Starting a timer that's already waiting moves it,
//! so "each claim pushes the deadline back" costs one write. Several engines can poll: a timer fires only for the one
//! that removes it.

use redis::aio::MultiplexedConnection;
use redis::AsyncCommands;

const KEY: &str = "robtic:plugins:timers";

#[derive(Debug, Clone, PartialEq)]
pub enum Due {
    /// A plugin's `start timer`.
    Timer { guild: u64, plugin: String, member: u64, name: String },
    /// A role given `for` a while: take it back.
    Role { guild: u64, member: u64, role: u64 },
}

impl Due {
    fn key(&self) -> String {
        match self {
            Due::Timer { guild, plugin, member, name } => format!("t|{guild}|{plugin}|{member}|{name}"),
            Due::Role { guild, member, role } => format!("r|{guild}|{member}|{role}"),
        }
    }
    fn parse(s: &str) -> Option<Due> {
        let mut p = s.splitn(5, '|');
        match p.next()? {
            "t" => Some(Due::Timer { guild: p.next()?.parse().ok()?, plugin: p.next()?.to_string(), member: p.next()?.parse().ok()?, name: p.next()?.to_string() }),
            "r" => Some(Due::Role { guild: p.next()?.parse().ok()?, member: p.next()?.parse().ok()?, role: p.next()?.parse().ok()? }),
            _ => None,
        }
    }
}

pub struct Timers {
    redis: Option<MultiplexedConnection>,
}

impl Timers {
    pub fn new(redis: Option<MultiplexedConnection>) -> Self {
        Self { redis }
    }

    pub fn available(&self) -> bool {
        self.redis.is_some()
    }

    pub async fn start(&self, due: &Due, at: f64) {
        let Some(mut r) = self.redis.clone() else { return };
        let _: Result<(), _> = r.zadd(KEY, due.key(), at).await;
    }

    pub async fn stop(&self, due: &Due) {
        let Some(mut r) = self.redis.clone() else { return };
        let _: Result<(), _> = r.zrem(KEY, due.key()).await;
    }

    /// Takes up to 100 timers that are due; each is returned to exactly one caller.
    pub async fn take_due(&self, now: f64) -> Vec<Due> {
        let Some(mut r) = self.redis.clone() else { return vec![] };
        let keys: Vec<String> = r.zrangebyscore_limit(KEY, "-inf", now, 0, 100).await.unwrap_or_default();
        let mut out = vec![];
        for k in keys {
            let removed: i64 = r.zrem(KEY, &k).await.unwrap_or(0);
            if removed == 1 {
                if let Some(d) = Due::parse(&k) {
                    out.push(d);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip() {
        for d in [Due::Timer { guild: 1, plugin: "streaks".into(), member: 2, name: "lost|later".into() }, Due::Role { guild: 1, member: 2, role: 3 }] {
            assert_eq!(Due::parse(&d.key()), Some(d));
        }
    }
}

/// Against a real Redis: `ENGINE_TEST_REDIS=redis://… cargo test -p robtic-engine -- --ignored`.
#[cfg(test)]
mod redis_tests {
    use super::*;

    #[tokio::test]
    #[ignore]
    async fn restart_stop_and_fire_once() {
        let Ok(url) = std::env::var("ENGINE_TEST_REDIS") else { return };
        let c = redis::Client::open(url.as_str()).unwrap().get_multiplexed_async_connection().await.unwrap();
        let t = Timers::new(Some(c));
        let a = Due::Timer { guild: 1, plugin: "streaks".into(), member: 2, name: "lost".into() };
        let b = Due::Role { guild: 1, member: 2, role: 3 };
        t.start(&a, 100.0).await;
        t.start(&a, 500.0).await; // restarting moves it
        t.start(&b, 200.0).await;
        assert_eq!(t.take_due(300.0).await, vec![b.clone()]);
        assert!(t.take_due(300.0).await.is_empty(), "each fires once");
        t.stop(&a).await;
        assert!(t.take_due(1000.0).await.is_empty(), "stopped");
    }
}
