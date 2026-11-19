//! Settings from the environment (the robtic-bots stack passes them, like the other bots).

use anyhow::{Context, Result};

#[derive(Clone)]
pub struct Config {
    /// The System bot's token — the engine acts as the System bot. Replaced at start by the admin console's saved
    /// token when the config store is set (that's where the System bot itself reads it from).
    pub discord_token: String,
    /// The admin console's config store (see secure_config.rs).
    pub config_store: Option<ConfigStore>,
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

#[derive(Clone)]
pub struct ConfigStore {
    pub uri: String,
    pub key: String,
    pub collection: String,
    /// Document id in the store (`system`) and the token's name in it (`MainBotToken`).
    pub bot: String,
    pub token_key: String,
}

fn var(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            discord_token: var("ENGINE_DISCORD_TOKEN").or_else(|| var("ROBTIC_SYSTEM_DISCORD_TOKEN")).or_else(|| var("MainBotToken")).unwrap_or_default(),
            config_store: match (var("ROBTIC_CONFIG_MONGO_URI"), var("ROBTIC_CONFIG_KEY")) {
                (Some(uri), Some(key)) => Some(ConfigStore {
                    uri,
                    key,
                    collection: var("ROBTIC_CONFIG_COLLECTION").unwrap_or_else(|| "discord_bot_config".into()),
                    bot: var("ENGINE_CONFIG_BOT").unwrap_or_else(|| "system".into()),
                    token_key: var("ENGINE_CONFIG_TOKEN_KEY").unwrap_or_else(|| "MainBotToken".into()),
                }),
                _ => None,
            },
            mongodb_uri: var("ENGINE_MONGODB_URI").or_else(|| var("ROBTIC_MONGODB_URI")).context("ENGINE_MONGODB_URI is required")?,
            redis_url: var("ENGINE_REDIS_URL").or_else(|| var("ROBTIC_REDIS_URL")),
            http_addr: var("ENGINE_HTTP_ADDR").unwrap_or_else(|| "0.0.0.0:8790".into()),
            internal_token: var("ENGINE_INTERNAL_TOKEN").or_else(|| var("ROBTIC_INTERNAL_API_TOKEN")),
            dry_run: var("ENGINE_DRY_RUN").map(|v| v != "0" && v.to_lowercase() != "false").unwrap_or(true),
        })
    }
}
