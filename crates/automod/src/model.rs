//! What the dashboard stores (robtic-discord `libs/shared/src/automod.ts`), as it comes out of MongoDB / JSON.

use robtic_rules::Value;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Condition {
    #[serde(rename_all = "camelCase")]
    Caps { percent: f64, min_length: usize },
    Emojis { max: usize },
    Mentions { max: usize },
    Repeats { count: usize, seconds: u64 },
    #[serde(rename_all = "camelCase")]
    Duplicate { min_length: usize },
    #[serde(rename_all = "camelCase")]
    Links { allow_domains: Vec<String> },
    #[serde(rename_all = "camelCase")]
    Invites { allow_own: bool },
    AccountAge { days: f64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NativeRule {
    Spam,
    MentionSpam,
    Preset,
    Profile,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Contents {
    pub words: Vec<String>,
    pub regex: Vec<String>,
    pub allow: Vec<String>,
    pub conditions: Vec<Condition>,
    pub native: Option<NativeRule>,
    pub rules: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Punishment {
    None,
    Warn,
    Mute,
    Timeout,
    Jail,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Actions {
    pub remove: bool,
    pub alert: bool,
    pub punish: Punishment,
    pub minutes: u64,
    pub reason: String,
}

impl Default for Actions {
    fn default() -> Self {
        Self { remove: true, alert: true, punish: Punishment::None, minutes: 10, reason: String::new() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Installed {
    pub template_id: String,
    pub version: u32,
    pub enabled: bool,
    pub actions: Actions,
    pub inputs: HashMap<String, Value>,
}

impl Default for Installed {
    fn default() -> Self {
        Self { template_id: String::new(), version: 1, enabled: true, actions: Actions::default(), inputs: HashMap::new() }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub installed: Vec<Installed>,
    pub allow_list: Vec<String>,
    pub ignored_role_ids: Vec<String>,
    pub ignored_channel_ids: Vec<String>,
    pub log_channel_id: Option<String>,
    pub images_only_channel_ids: Vec<String>,
    pub youtube_only_channel_ids: Vec<String>,
}

/// One template version as the engine needs it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateVersion {
    pub template_id: String,
    pub name: String,
    pub version: u32,
    pub contents: Contents,
}
