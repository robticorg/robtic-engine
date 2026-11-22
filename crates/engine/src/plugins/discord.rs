//! A plugin's messages as Discord JSON, and the requests that carry out its actions. Messages go out as raw JSON
//! (twilight 0.16 has no Components V2 types); everything else uses twilight's own calls.

use anyhow::{Context, Result};
use rrl::eval::OutMessage;
use serde_json::{json, Value as Json};
use twilight_http::request::Request;
use twilight_http::routing::Route;
use twilight_http::Client;

/// `IS_COMPONENTS_V2` and `EPHEMERAL` message flags.
const COMPONENTS_V2: u64 = 1 << 15;
pub const EPHEMERAL: u64 = 1 << 6;

fn color_int(c: &Option<String>) -> Option<u64> {
    c.as_deref().and_then(|c| {
        let h = c.trim_start_matches('#');
        let h = if h.len() == 3 { h.chars().flat_map(|x| [x, x]).collect::<String>() } else { h.to_string() };
        u64::from_str_radix(&h, 16).ok()
    })
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n - 1).collect::<String>() + "…"
    }
}

/// Only http(s) links and uploads; anything else is dropped rather than failing the whole message.
fn url(u: &Option<String>) -> Option<String> {
    u.as_deref().filter(|u| u.starts_with("https://") || u.starts_with("http://")).map(str::to_string)
}

fn style(s: &str) -> u8 {
    match s {
        "primary" => 1,
        "success" => 3,
        "danger" => 4,
        _ => 2,
    }
}

/// The message body for `POST /channels/{id}/messages`, an interaction reply or a follow-up. Mentions ping members
/// only (never @everyone or roles), as with the bot's own announcements.
pub fn message_json(plugin: &str, m: &OutMessage, extra_flags: u64) -> Json {
    let buttons: Vec<Json> = m
        .buttons
        .iter()
        .take(5)
        .map(|b| {
            // A button posted for a table row carries the row's id: `rrl:<plugin>:b:<button>|<row>` (100 at most).
            let id = match &b.row {
                Some(r) => format!("rrl:{plugin}:b:{}|{r}", b.id),
                None => format!("rrl:{plugin}:b:{}", b.id),
            };
            json!({ "type": 2, "style": style(&b.style), "label": clip(&b.label, 80), "custom_id": clip(&id, 100) })
        })
        .collect();
    let row = (!buttons.is_empty()).then(|| json!({ "type": 1, "components": buttons }));
    let mentions = json!({ "parse": ["users"] });
    match m.style.as_str() {
        "embed" => {
            let mut e = serde_json::Map::new();
            if let Some(t) = &m.title {
                e.insert("title".into(), json!(clip(t, 256)));
            }
            if let Some(t) = &m.text {
                e.insert("description".into(), json!(clip(t, 4096)));
            }
            if let Some(t) = &m.footer {
                e.insert("footer".into(), json!({ "text": clip(t, 2048) }));
            }
            if let Some(c) = color_int(&m.color) {
                e.insert("color".into(), json!(c));
            }
            if let Some(u) = url(&m.image) {
                e.insert("image".into(), json!({ "url": u }));
            }
            if let Some(u) = url(&m.thumbnail) {
                e.insert("thumbnail".into(), json!({ "url": u }));
            }
            let mut out = json!({ "embeds": [e], "allowed_mentions": mentions });
            if let Some(r) = row {
                out["components"] = json!([r]);
            }
            if extra_flags != 0 {
                out["flags"] = json!(extra_flags);
            }
            out
        }
        "components" => {
            // One container: the title and text (beside the thumbnail when there is one), the picture, the footer.
            let mut inner: Vec<Json> = vec![];
            let mut text = String::new();
            if let Some(t) = &m.title {
                text.push_str(&format!("## {t}\n"));
            }
            if let Some(t) = &m.text {
                text.push_str(t);
            }
            let text = clip(text.trim_end(), 3800);
            match url(&m.thumbnail) {
                Some(u) if !text.is_empty() => inner.push(json!({ "type": 9, "components": [{ "type": 10, "content": text }], "accessory": { "type": 11, "media": { "url": u } } })),
                _ if !text.is_empty() => inner.push(json!({ "type": 10, "content": text })),
                _ => {}
            }
            if let Some(u) = url(&m.image) {
                inner.push(json!({ "type": 12, "items": [{ "media": { "url": u } }] }));
            }
            if let Some(f) = &m.footer {
                inner.push(json!({ "type": 14, "divider": true, "spacing": 1 }));
                inner.push(json!({ "type": 10, "content": format!("-# {}", clip(f, 500)) }));
            }
            if let Some(r) = row {
                inner.push(r);
            }
            if inner.is_empty() {
                inner.push(json!({ "type": 10, "content": "​" }));
            }
            let mut container = json!({ "type": 17, "components": inner });
            if let Some(c) = color_int(&m.color) {
                container["accent_color"] = json!(c);
            }
            json!({ "flags": COMPONENTS_V2 | extra_flags, "components": [container], "allowed_mentions": mentions })
        }
        _ => {
            let content = m.content.clone().unwrap_or_default();
            let mut out = json!({ "content": clip(if content.trim().is_empty() { "​" } else { &content }, 2000), "allowed_mentions": mentions });
            if let Some(r) = row {
                out["components"] = json!([r]);
            }
            if extra_flags != 0 {
                out["flags"] = json!(extra_flags);
            }
            out
        }
    }
}

/// A modal for `show form`.
pub fn modal_json(plugin: &str, id: &str, title: &str, fields: &[rrl::eval::OutField]) -> Json {
    let rows: Vec<Json> = fields
        .iter()
        .take(5)
        .map(|f| {
            json!({ "type": 1, "components": [{
                "type": 4,
                "custom_id": f.name,
                "label": clip(&f.label, 45),
                "style": if f.kind == "long_text" { 2 } else { 1 },
                "required": f.required,
                "max_length": if f.kind == "long_text" { 2000 } else if f.kind == "number" { 20 } else { 200 },
            }] })
        })
        .collect();
    json!({ "type": 9, "data": { "custom_id": format!("rrl:{plugin}:f:{id}"), "title": clip(title, 45), "components": rows } })
}

async fn send_raw(http: &Client, route: Route<'_>, body: &Json) -> Result<Json> {
    let req = Request::builder(&route).json(body).build().context("building the request")?;
    let resp = http.request::<Json>(req).await.context("Discord refused it")?;
    // Interaction callbacks answer 204: nothing to read.
    Ok(resp.model().await.unwrap_or(Json::Null))
}

pub async fn create_message(http: &Client, channel: u64, body: &Json) -> Result<Json> {
    send_raw(http, Route::CreateMessage { channel_id: channel }, body).await
}

/// Replaces a message the plugin posted before (its kept reference).
pub async fn edit_message(http: &Client, channel: u64, message: u64, body: &Json) -> Result<()> {
    send_raw(http, Route::UpdateMessage { channel_id: channel, message_id: message }, body).await.map(|_| ())
}

pub async fn interaction_callback(http: &Client, id: u64, token: &str, body: &Json) -> Result<()> {
    send_raw(http, Route::InteractionCallback { interaction_id: id, interaction_token: token }, body).await.map(|_| ())
}

pub async fn followup(http: &Client, application: u64, token: &str, body: &Json) -> Result<()> {
    send_raw(http, Route::ExecuteWebhook { thread_id: None, token, wait: None, webhook_id: application }, body).await.map(|_| ())
}

/// Opens (or finds) the DM channel and sends there.
pub async fn dm(http: &Client, user: u64, body: &Json) -> Result<()> {
    let ch = send_raw(http, Route::CreatePrivateChannel, &json!({ "recipient_id": user.to_string() })).await?;
    let id: u64 = ch["id"].as_str().and_then(|s| s.parse().ok()).context("no DM channel")?;
    create_message(http, id, body).await.map(|_| ())
}

pub async fn create_guild_command(http: &Client, app: u64, guild: u64, body: &Json) -> Result<u64> {
    let r = send_raw(http, Route::CreateGuildCommand { application_id: app, guild_id: guild }, body).await?;
    r["id"].as_str().and_then(|s| s.parse().ok()).context("no command id")
}

pub async fn update_guild_command(http: &Client, app: u64, guild: u64, command: u64, body: &Json) -> Result<()> {
    let req = Request::builder(&Route::UpdateGuildCommand { application_id: app, command_id: command, guild_id: guild }).json(body).build()?;
    http.request::<Json>(req).await?;
    Ok(())
}

pub async fn delete_guild_command(http: &Client, app: u64, guild: u64, command: u64) -> Result<()> {
    let req = Request::builder(&Route::DeleteGuildCommand { application_id: app, command_id: command, guild_id: guild }).build()?;
    http.request::<Json>(req).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(style: &str) -> OutMessage {
        OutMessage { style: style.into(), title: Some("Robtic".into()), text: Some("Bots".into()), footer: Some("Partner #1".into()), color: Some("#5865f2".into()), image: Some("https://cdn.example/b.png".into()), ..Default::default() }
    }

    #[test]
    fn components_messages_are_one_container() {
        let j = message_json("partners", &msg("components"), EPHEMERAL);
        assert_eq!(j["flags"], json!(COMPONENTS_V2 | EPHEMERAL));
        let c = &j["components"][0];
        assert_eq!(c["type"], 17);
        assert_eq!(c["accent_color"], 0x5865f2);
        assert_eq!(c["components"][0]["content"], "## Robtic\nBots");
        assert_eq!(c["components"][1]["items"][0]["media"]["url"], "https://cdn.example/b.png");
        assert_eq!(c["components"][3]["content"], "-# Partner #1");
    }

    #[test]
    fn embeds_and_buttons() {
        let mut m = msg("embed");
        m.buttons.push(rrl::eval::OutButton { id: "yes".into(), label: "Yes".into(), style: "success".into(), row: None });
        m.buttons.push(rrl::eval::OutButton { id: "info".into(), label: "Info".into(), style: "secondary".into(), row: Some("r1".into()) });
        m.image = Some("javascript:alert(1)".into());
        let j = message_json("p", &m, 0);
        assert_eq!(j["embeds"][0]["description"], "Bots");
        assert!(j["embeds"][0].get("image").is_none(), "only http(s) pictures");
        assert_eq!(j["components"][0]["components"][0]["custom_id"], "rrl:p:b:yes");
        assert_eq!(j["components"][0]["components"][1]["custom_id"], "rrl:p:b:info|r1");
        assert_eq!(j["allowed_mentions"]["parse"], json!(["users"]));
    }
}
