//! Settings from the environment (the robtic-bots stack passes them, like the other bots).

use anyhow::{Context, Result};

#[derive(Clone)]
pub struct Config {
    /// The System bot's token — the engine acts as the System bot.
    pub discord_token: String,
    /// The bot database (`robtic`): guildfeatures, automodsettings, automodtemplates…
    pub mongodb_uri: String,
    /// Strikes and the moderation queue the System bot drains.
    pub redis_url: Option<String>,
    pub http_addr: String,
    /// Required on the internal API when set (header `x-internal-token`).
    pub internal_token: Option<String>,
    /// Log what would happen instead of doing it. **On unless ENGINE_DRY_RUN=0.**
    pub dry_run: bool,
}

fn var(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            discord_token: var("ENGINE_DISCORD_TOKEN").or_else(|| var("ROBTIC_SYSTEM_DISCORD_TOKEN")).context("ENGINE_DISCORD_TOKEN (the System bot token) is required")?,
            mongodb_uri: var("ENGINE_MONGODB_URI").or_else(|| var("ROBTIC_MONGODB_URI")).context("ENGINE_MONGODB_URI is required")?,
            redis_url: var("ENGINE_REDIS_URL").or_else(|| var("ROBTIC_REDIS_URL")),
            http_addr: var("ENGINE_HTTP_ADDR").unwrap_or_else(|| "0.0.0.0:8790".into()),
            internal_token: var("ENGINE_INTERNAL_TOKEN").or_else(|| var("ROBTIC_INTERNAL_API_TOKEN")),
            dry_run: var("ENGINE_DRY_RUN").map(|v| v != "0" && v.to_lowercase() != "false").unwrap_or(true),
        })
    }
}
