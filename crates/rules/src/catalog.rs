//! What the language knows: events, fields, operators, actions, input types.
//! Must stay identical to the dashboard (robtic-discord `libs/shared/src/robtic-rules.ts`).

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
    Number,
    Percent,
    Duration,
    Text,
    Bool,
    List,
    Role,
    Channel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    Message,
    MessageEdit,
    MemberJoin,
    MemberUpdate,
}

impl When {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "message" => Self::Message,
            "message_edit" => Self::MessageEdit,
            "member_join" => Self::MemberJoin,
            "member_update" => Self::MemberUpdate,
            _ => return None,
        })
    }
    pub fn describe(self) -> &'static str {
        match self {
            Self::Message => "a message is sent",
            Self::MessageEdit => "a message is edited",
            Self::MemberJoin => "a member joins",
            Self::MemberUpdate => "a member changes name or profile",
        }
    }
}

pub struct FieldInfo {
    pub key: &'static str,
    pub label: &'static str,
    pub ty: ValueType,
    pub args: &'static [ValueType],
    pub events: &'static [When],
}

const MSG: &[When] = &[When::Message, When::MessageEdit];
const ALL: &[When] = &[When::Message, When::MessageEdit, When::MemberJoin, When::MemberUpdate];
use ValueType as T;

pub const FIELDS: &[FieldInfo] = &[
    FieldInfo { key: "message.content", label: "Message text", ty: T::Text, args: &[], events: MSG },
    FieldInfo { key: "message.length", label: "Message length", ty: T::Number, args: &[], events: MSG },
    FieldInfo { key: "message.words", label: "Word count", ty: T::Number, args: &[], events: MSG },
    FieldInfo { key: "message.lines", label: "Line count", ty: T::Number, args: &[], events: MSG },
    FieldInfo { key: "message.caps_ratio", label: "Capitals", ty: T::Percent, args: &[], events: MSG },
    FieldInfo { key: "message.emoji_count", label: "Emojis", ty: T::Number, args: &[], events: MSG },
    FieldInfo { key: "message.mention_count", label: "Mentions", ty: T::Number, args: &[], events: MSG },
    FieldInfo { key: "message.link_count", label: "Links", ty: T::Number, args: &[], events: MSG },
    FieldInfo { key: "message.invites", label: "Invites", ty: T::Number, args: &[], events: MSG },
    FieldInfo { key: "message.attachments", label: "Attachments", ty: T::Number, args: &[], events: MSG },
    FieldInfo { key: "message.has_image", label: "Has an image", ty: T::Bool, args: &[], events: MSG },
    FieldInfo { key: "message.is_reply", label: "Is a reply", ty: T::Bool, args: &[], events: MSG },
    FieldInfo { key: "message.matches", label: "Text matches regex", ty: T::Bool, args: &[T::Text], events: MSG },
    FieldInfo { key: "message.any_word", label: "Has a word from list", ty: T::Bool, args: &[T::List], events: MSG },
    FieldInfo { key: "member.account_age", label: "Account age", ty: T::Duration, args: &[], events: ALL },
    FieldInfo { key: "member.joined", label: "Time in server", ty: T::Duration, args: &[], events: ALL },
    FieldInfo { key: "member.level", label: "Level", ty: T::Number, args: &[], events: ALL },
    FieldInfo { key: "member.warnings", label: "Warnings", ty: T::Number, args: &[], events: ALL },
    FieldInfo { key: "member.is_booster", label: "Is a booster", ty: T::Bool, args: &[], events: ALL },
    FieldInfo { key: "member.has_role", label: "Has role", ty: T::Bool, args: &[T::Role], events: ALL },
    FieldInfo { key: "member.name", label: "Member name", ty: T::Text, args: &[], events: ALL },
    FieldInfo { key: "member.messages", label: "Messages in a window", ty: T::Number, args: &[T::Duration], events: MSG },
    FieldInfo { key: "member.same_message", label: "Same message repeated", ty: T::Number, args: &[T::Duration], events: MSG },
    FieldInfo { key: "member.strikes", label: "Strikes", ty: T::Number, args: &[T::Text, T::Duration], events: ALL },
    FieldInfo { key: "channel.in", label: "Channel is", ty: T::Bool, args: &[T::Channel], events: MSG },
    FieldInfo { key: "channel.messages", label: "Channel messages in a window", ty: T::Number, args: &[T::Duration], events: MSG },
    FieldInfo { key: "server.joins", label: "Joins in a window", ty: T::Number, args: &[T::Duration], events: ALL },
];

pub fn field(key: &str) -> Option<&'static FieldInfo> {
    FIELDS.iter().find(|f| f.key == key)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Op {
    #[serde(rename = ">")]
    Gt,
    #[serde(rename = ">=")]
    Ge,
    #[serde(rename = "<")]
    Lt,
    #[serde(rename = "<=")]
    Le,
    #[serde(rename = "=")]
    Eq,
    #[serde(rename = "!=")]
    Ne,
    #[serde(rename = "contains")]
    Contains,
    #[serde(rename = "starts_with")]
    StartsWith,
    #[serde(rename = "ends_with")]
    EndsWith,
    #[serde(rename = "is")]
    Is,
}

impl Op {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            ">" => Self::Gt,
            ">=" => Self::Ge,
            "<" => Self::Lt,
            "<=" => Self::Le,
            "=" => Self::Eq,
            "!=" => Self::Ne,
            "contains" => Self::Contains,
            "starts_with" => Self::StartsWith,
            "ends_with" => Self::EndsWith,
            _ => return None,
        })
    }
}

pub fn ops_for(ty: ValueType) -> &'static [Op] {
    match ty {
        T::Number => &[Op::Gt, Op::Ge, Op::Lt, Op::Le, Op::Eq, Op::Ne],
        T::Percent => &[Op::Gt, Op::Ge, Op::Lt, Op::Le],
        T::Duration => &[Op::Lt, Op::Le, Op::Gt, Op::Ge],
        T::Text => &[Op::Contains, Op::StartsWith, Op::EndsWith, Op::Eq, Op::Ne],
        T::Bool => &[Op::Is],
        _ => &[],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Delete,
    Warn,
    Mute,
    Timeout,
    Jail,
    Alert,
    Reply,
    React,
    Strike,
    Slowmode,
    Lock,
    RaidMode,
    LogOnly,
}

pub struct ArgInfo {
    pub name: &'static str,
    pub ty: ValueType,
    pub optional: bool,
    pub keyword: Option<&'static str>,
}

pub struct ActionInfo {
    pub kind: ActionKind,
    pub word: &'static str,
    pub label: &'static str,
    pub args: &'static [ArgInfo],
}

const fn arg(name: &'static str, ty: ValueType) -> ArgInfo {
    ArgInfo { name, ty, optional: false, keyword: None }
}

pub const ACTIONS: &[ActionInfo] = &[
    ActionInfo { kind: ActionKind::Delete, word: "delete", label: "Delete the message", args: &[] },
    ActionInfo { kind: ActionKind::Warn, word: "warn", label: "Warn", args: &[arg("reason", T::Text)] },
    ActionInfo { kind: ActionKind::Mute, word: "mute", label: "Mute", args: &[arg("for", T::Duration), arg("reason", T::Text)] },
    ActionInfo { kind: ActionKind::Timeout, word: "timeout", label: "Timeout", args: &[arg("for", T::Duration), arg("reason", T::Text)] },
    ActionInfo { kind: ActionKind::Jail, word: "jail", label: "Jail", args: &[arg("reason", T::Text)] },
    ActionInfo { kind: ActionKind::Alert, word: "alert", label: "Alert the log channel", args: &[ArgInfo { name: "note", ty: T::Text, optional: true, keyword: None }] },
    ActionInfo { kind: ActionKind::Reply, word: "reply", label: "Reply", args: &[arg("text", T::Text), ArgInfo { name: "for", ty: T::Duration, optional: true, keyword: Some("for") }] },
    ActionInfo { kind: ActionKind::React, word: "react", label: "React", args: &[arg("emoji", T::Text)] },
    ActionInfo { kind: ActionKind::Strike, word: "strike", label: "Add a strike", args: &[arg("name", T::Text)] },
    ActionInfo { kind: ActionKind::Slowmode, word: "slowmode", label: "Slowmode the channel", args: &[arg("delay", T::Duration), ArgInfo { name: "for", ty: T::Duration, optional: false, keyword: Some("for") }] },
    ActionInfo { kind: ActionKind::Lock, word: "lock", label: "Lock the channel", args: &[ArgInfo { name: "for", ty: T::Duration, optional: false, keyword: Some("for") }] },
    ActionInfo { kind: ActionKind::RaidMode, word: "raid_mode", label: "Raid mode", args: &[ArgInfo { name: "for", ty: T::Duration, optional: false, keyword: Some("for") }] },
    ActionInfo { kind: ActionKind::LogOnly, word: "log_only", label: "Log only (dry run)", args: &[] },
];

pub fn action(word: &str) -> Option<&'static ActionInfo> {
    ACTIONS.iter().find(|a| a.word == word)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputType {
    Text,
    Number,
    Percent,
    Duration,
    Role,
    Channel,
    Words,
    Bool,
}

impl InputType {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "text" => Self::Text,
            "number" => Self::Number,
            "percent" => Self::Percent,
            "duration" => Self::Duration,
            "role" => Self::Role,
            "channel" => Self::Channel,
            "words" => Self::Words,
            "bool" => Self::Bool,
            _ => return None,
        })
    }
}

pub mod limits {
    pub const RULES: usize = 20;
    pub const CONDITIONS_PER_RULE: usize = 25;
    pub const ACTIONS_PER_RULE: usize = 5;
    pub const LISTS: usize = 10;
    pub const LIST_ITEMS: usize = 5000;
    pub const INPUTS: usize = 15;
    pub const STRIKE_NAMES: usize = 10;
    pub const MAX_WINDOW_SECONDS: u64 = 30 * 86_400;
}
