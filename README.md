# Robtic Engine

AutoMod for Robtic System as its own service, in Rust. It opens its **own** Discord gateway connection with the
System bot's token, so protection keeps running while the System bot restarts. Later it will hold more (see
`Documents/architecture.md`).

Design: `Documents/automod.md` (templates, engines, Robtic Rules).

```
crates/
  rules/    Robtic Rules — the English-like rules language: parser, limits, evaluator.
            Must accept exactly what the dashboard accepts (robtic-discord libs/shared/src/robtic-rules.ts).
  automod/  Templates: normalization (Arabic, leetspeak, split letters, repeats), word lists with Discord's
            wildcards (Aho-Corasick), regex (Rust regex = Discord's flavour), the 8 checks, rules → verdicts.
  engine/   The service: gateway (twilight), MongoDB (what the dashboard saved), Redis (strikes + moderation
            queue), actions, internal API.
```

## What it does now

- Reads per server: `guildfeatures` (`automod` must be **on** — off by default), `automodsettings`
  (installed templates, actions, inputs, ignored roles/channels, log channel, images-only / YouTube-only channels),
  template contents from `automodtemplateversions` (fallback `automodtemplates`). Cached 30 s.
- On each message: words / regex / checks / Robtic Rules of every installed template → verdicts → one merged plan:
  delete once, the strongest punishment, every strike, one alert.
- Actions: delete, timeout (Discord), reply (auto-delete), react, strike (Redis, 30 days), slowmode (reverts),
  alert to the log channel. **Warn / mute / jail** are queued to Redis `robtic:automod:moderation` for the System
  bot (records, reasons, staff points) — the bot side that drains it is **not built yet**.
- A template punishes at most 10 members per minute, then pauses for that minute.
- Member joins: rules with `when member_join` (raid guard), using a join counter.
- **Dry-run by default**: logs `DRY RUN — would act: …` instead of acting, unless `ENGINE_DRY_RUN=0`.

- **Message edits** are checked like new messages (without counting toward flood limits).
- **Names & profiles**: templates with the `profile` Discord rule check usernames, display names and nicknames on join
  and on change (the engine does it: Discord's member-profile rule isn't in the API library).
- **Discord AutoMod planner** (`planner.rs`): templates asking for Discord's **spam**, **mention spam** or **word
  presets** rule get a real Discord AutoMod rule named `Robtic · <template>` (actions, alert channel, timeout,
  exemptions from the server's settings). Re-planned every minute; only `Robtic · ` rules are ever touched; AutoMod
  off → removed. Needs Manage Server.

Not yet: lock / raid mode (logged only), Open word lists packed into Discord keyword rules (they run on the engine —
Discord's limit is 6 keyword rules), Cyrillic look-alike letters, analytics events.

## Configuration

| Variable | |
|---|---|
| `ROBTIC_CONFIG_MONGO_URI` + `ROBTIC_CONFIG_KEY` | The admin console's config store: the engine reads the System bot's **real** token from it (`discord_bot_config`, `_id: system`, `env.MainBotToken`, AES-256-GCM) — same as the System bot. Preferred |
| `ENGINE_DISCORD_TOKEN` (or `ROBTIC_SYSTEM_DISCORD_TOKEN` / `MainBotToken`) | Fallback token when the config store has none |
| `ENGINE_MONGODB_URI` (or `ROBTIC_MONGODB_URI`) | The bot database (`robtic`) |
| `ENGINE_REDIS_URL` (or `ROBTIC_REDIS_URL`) | Strikes + moderation queue (optional, both off without it) |
| `ENGINE_HTTP_ADDR` | Internal API, default `0.0.0.0:8790` |
| `ENGINE_INTERNAL_TOKEN` (or `ROBTIC_INTERNAL_API_TOKEN`) | Required header `x-internal-token` on `/validate` |
| `ENGINE_DRY_RUN` | `0` to really act. Anything else / unset = dry run |
| `RUST_LOG` | Log filter, default `info` |

Gateway intents: Guilds, Guild Messages, **Message Content**, **Guild Members** (privileged — already enabled for the
System bot).

## Internal API (LAN only)

- `GET /health` → `{ ok, gateway, database, dryRun, events, actions, version }` (Docker health check)
- `POST /validate` `{ rules?: string, regex?: string[] }` → `{ ok, rules: { ok, rules, inputs } | { ok: false, error: { line, col, message } }, regexErrors }`

## Develop

Rust isn't needed on the machine — build in Docker:

```bash
docker run --rm -v "$PWD:/src" -v robtic-cargo:/usr/local/cargo/registry -w /src rust:1-bookworm cargo test --workspace
docker build -t robtic-engine .
```

## Deploy

Push to `main` → GitHub Actions runs the tests and pushes `ghcr.io/robticorg/robtic-engine:production` (private).
Then the `redeploy` job calls the robtic-bots stack webhook: the engine runs as the `robtic-engine` container
(`infra/docker/compose/portainer-robtic-bots.yml` in robtic-system), with `ENGINE_DRY_RUN=0`.
