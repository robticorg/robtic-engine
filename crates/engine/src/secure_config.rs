//! The admin console's config store — the same place the System bot reads its real token from.
//!
//! The System bot overrides its environment at start with the values saved in the admin console: collection
//! `discord_bot_config` (config database `ROBTIC_CONFIG_MONGO_URI`), document `_id: "system"`, field `env`, each value
//! AES-256-GCM encrypted as `v1.<iv>.<tag>.<data>` (base64) with `ROBTIC_CONFIG_KEY` (32 bytes, base64). Written by
//! robtic-discord `libs/server/src/secure-config.ts`, read by robtic-system `libs/shared/src/remote-config.ts`.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mongodb::bson::{doc, Document};

pub fn decrypt(value: &str, key: &[u8]) -> Result<String> {
    let parts: Vec<&str> = value.split('.').collect();
    let [v, iv, tag, data] = parts[..] else { bail!("unknown format") };
    if v != "v1" {
        bail!("unknown format");
    }
    let iv = B64.decode(iv)?;
    let tag = B64.decode(tag)?;
    let mut ct = B64.decode(data)?;
    // aes-gcm expects ciphertext‖tag.
    ct.extend_from_slice(&tag);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| anyhow!("ROBTIC_CONFIG_KEY must be 32 bytes"))?;
    if iv.len() != 12 {
        bail!("unexpected IV length {}", iv.len());
    }
    let plain = cipher.decrypt(Nonce::from_slice(&iv), Payload { msg: &ct, aad: b"" }).map_err(|_| anyhow!("decryption failed (wrong key?)"))?;
    Ok(String::from_utf8(plain)?)
}

/// One decrypted value from the System bot's saved environment, or None when the store has none.
pub async fn read_env(uri: &str, key_b64: &str, collection: &str, bot: &str, name: &str) -> Result<Option<String>> {
    let key = B64.decode(key_b64.trim()).context("ROBTIC_CONFIG_KEY isn't base64")?;
    let client = mongodb::Client::with_uri_str(uri).await?;
    let db = client.default_database().context("ROBTIC_CONFIG_MONGO_URI needs a database name")?;
    let doc: Option<Document> = db.collection::<Document>(collection).find_one(doc! { "_id": bot }).await?;
    let Some(value) = doc.as_ref().and_then(|d| d.get_document("env").ok()).and_then(|e| e.get_str(name).ok()) else { return Ok(None) };
    Ok(Some(decrypt(value, &key)?.trim().to_string()).filter(|s| !s.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decrypts_the_dashboards_format() {
        // Encrypt here exactly like secure-config.ts does (12-byte IV, separate 16-byte tag) and read it back.
        let key = [7u8; 32];
        let iv = [9u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
        let mut out = cipher.encrypt(Nonce::from_slice(&iv), b"MTI.secret.token".as_ref()).unwrap();
        let tag = out.split_off(out.len() - 16);
        let value = format!("v1.{}.{}.{}", B64.encode(iv), B64.encode(tag), B64.encode(out));
        assert_eq!(decrypt(&value, &key).unwrap(), "MTI.secret.token");
        assert!(decrypt(&value, &[1u8; 32]).is_err());
        assert!(decrypt("v2.a.b.c", &key).is_err());
    }
}
