# AutoRename-RS — Complete Schema, Protocol & Command Parity Specification

This document records the exact observed MongoDB schema, index definitions, cryptographic gateway format, HTTP streaming contract, and 1-to-1 command/callback inventory extracted from the repaired Python codebase so the Rust rewrite (`autorename-rs`) remains 100% data- and UX-compatible.

---

## 1. MongoDB Collections & Index Contract (15 Collections Preserved)

The Rust `db/` layer connects via `mongodb = "3"` to `DB_URL` / `DB_NAME` (default `REIRENAME`) and preserves every existing collection name, field name, and index option without destructive schema migrations.

| Collection | Owner Module (Python) | Exact Index Definitions (`ensure_indexes`) |
|---|---|---|
| `user` | `helper/database.py` | `username_1` (`username: 1`), `ban_status_id` (`ban_status.is_banned: 1, _id: 1`), `is_premium_1_premium_expiry_1`, `referral_code_sparse` (sparse), `last_active_-1` (sparse), `media_type_1` (sparse) |
| `rename_logs` | `helper/database.py` | `user_id_1`, `last_rename_-1` (sparse), `rename_count_top` (`rename_count: -1, _id: 1`, sparse), `rename_count_-1` (sparse) |
| `token_links` | `helper/database.py` | `user_id_1`, `used_1`, `expiry_1` (TTL `expireAfterSeconds: 172800` / 48h) |
| `auto_delete_queue` | `helper/database.py` | `delete_due_lock_attempts` (`delete_at: 1, locked_until: 1, attempts: 1`), `claim_token_sparse` (sparse) |
| `broadcast_ledger` | `helper/database.py` | `broadcast_uid_unique` (`b_id: 1, uid: 1`, `unique: true`) |
| `broadcast_checkpoints` | `helper/database.py` | `checkpoint_status` (`status: 1, saved_at: -1`) |
| `token_txs` | `helper/database.py` | `token_tx_ttl` (`created_at: 1`, TTL `expireAfterSeconds: 604800` / 7d) |
| `global_settings` | `helper/database.py` | `_id` (setting key name, e.g. `short_mode`, `USER_SESSION_STRING`, `admin_mode`) |
| `admins` | `helper/database.py` | `_id` (admin Telegram user IDs) |
| `jobs` | `helper/job_ledger.py` | `job_id` (`unique: true`), `status + updated_at`, `status + lease_until`, `user_id + status`, `user_id + updated_at: -1`, `token_charge_state` |
| `fsub` | `helper/fsub.py` | `_id` (`channel_id: int`, `mode: "off" \| "on"`, `created_at`) |
| `request_forcesub` | `helper/fsub.py` | Global ForceSub request-mode config flags |
| `request_forcesub_channel` | `helper/fsub.py` | Pending join-request records (`channel_id`, user keys; purged with channel) |
| `settings` | `helper/fsub.py` | Legacy ForceSub settings handle |
| `channels` | `helper/fsub.py` | Legacy ForceSub channel metadata handle |

### `jobs` State Machine & Two-Phase Token Billing (`helper/job_ledger.py`)
- **Statuses**: `queued`, `downloading`, `processing`, `uploading`, `recovering`, `done`, `failed`, `cancelled`.
- **Legal Transitions**:
  - `queued -> {downloading, cancelled, failed, recovering}`
  - `downloading -> {downloading, processing, cancelled, failed, recovering}`
  - `processing -> {processing, uploading, cancelled, failed, recovering}`
  - `uploading -> {uploading, done, cancelled, failed, recovering}`
  - `recovering -> {queued, cancelled, failed}`
  - `failed | cancelled -> {queued}` (retry / re-enqueue)
  - `done -> {}` (terminal)
- **Token Charge States**: `not_charged`, `charge_pending`, `charged`, `refund_pending`, `refunded`.
- **Parameters**: `MAX_JOB_RETRIES = 3`, `JOB_RETENTION_HOURS = 24`, `CLEANUP_INTERVAL_SECONDS = 3600`, `RECOVERY_LEASE_SECONDS = 600`.

### Default `user` Fields (`Database._new_user_doc`)
Includes `_id`, `username`, `first_name`, `is_premium` (`false`), `premium_expiry` (`null`), `token` (`Config.DEFAULT_TOKEN`), `has_free_trial` (`false`), `media_type` (`"document"`), `anilist_thumb` (`false`), `thumb_engine` (`"off"`), `audio_conv_enabled` (`false`), `audio_format` (`"aac"`), `audio_bitrate` (`"128k"`), `ban_status` (`{is_banned, ban_duration, ban_reason}`), `meta_revision` (`0`), `metadata_history` (`[]`), `metadata_profiles` (`{}`), plus thumbnail/caption/format/PDF banner/introsub fields.

---

## 2. HTTP Web & Anti-Bypass Wire Contract (`route.py` + `helper/antibypass.py`)

| Endpoint | Method | Contract |
|---|---|---|
| `/health` | `GET` | JSON `{ status: "healthy" \| "degraded", timestamp, uptime_seconds, checks: { server, bot, error_rate, total_requests, total_errors } }` — HTTP `200` healthy, `503` degraded |
| `/ping` | `GET` | Plain-text `pong` |
| `/ddl/status`, `/metrics`, `/stats` | `GET` | JSON telemetry & active cache/rate-limit diagnostics |
| `/dl/{chat_id}/{msg_id}` | `GET` | Bearer/query `DDL_SECRET_KEY` check; supports HTTP `Range` + `MemoryChunkCache`; streams via parallel MTProto backend (`DDL_PARALLEL_BACKEND=true`) or single-pass MTProto chunk stream (`false`) |
| `/verify`, `/style.css`, `/script.js` | `GET` | Serves `web/index.html` with `{{TURNSTILE_SITE_KEY}}`, `{{TURNSTILE_ENABLED}}`, `{{DWELL_NONCE}}` injected |
| `/api/resolve` | `POST` | Validates UA, WebDriver flag, honeypot, dwell time (`>= 1.2s`), optional Turnstile verify, PoW (`SHA256("<token[0..32]>:<pow_nonce>")` starting with `"0" * d`), AES-GCM decrypts token (`SHA256(ANTI_BYPASS_SECRET)`, 12-byte nonce + ciphertext) and checks replay nonce map & expiry `payload["e"]` |

**AES-GCM Payload JSON (`AntiBypassEngine`)**:
```json
{ "u": 123456, "t": "token_id", "r": "https://...", "e": 1790000000, "n": "48-hex-nonce", "s": "32-hex-seed", "d": 3, "p": "padding" }
```

---

## 3. Command & Callback Parity Mapping (All 58 Command Groups & 87 Callback Regexes)

| Python Module | Commands | Callback Patterns (`r"..."`) | Target Rust Module |
|---|---|---|---|
| `bot.py` | `/ping`, `/transferdiag` (`diag`), `/transferbench` (`bench`) | — | `src/handlers/diagnostics.rs` |
| `plugins/start.py` | `/start` (+ `/start <token>` deep link) | `^(home\|about\|premiumx\|close` | `src/handlers/start.rs` |
| `plugins/admin_controls.py` | `/admin_mode`, `/update`, `/restart`, `/jobs` | `ignore_admin_status`, `toggle_admin_mode`, `sys_restart_confirm`, `sys_restart_cancel` | `src/handlers/admin_controls.rs` |
| `plugins/adminframework/admin.py` | `/add_admin`, `/remove_admin`, `/admins_list`, `/check_channels`, `/metrics` | `^admin:(list\|refresh\|remall_confirm\|remall_cancel\|close`, `^close_msg$` | `src/handlers/admin.rs` |
| `plugins/adminframework/autodel.py` | `/autodel` (`autodelete`) | `^autodel:(toggle\|timer\|refresh\|close` | `src/handlers/autodel.rs` |
| `plugins/adminframework/ban.py` | `/ban`, `/unban`, `/banlist` (`banned_users`, `bans`) | `^ban:(list\|refresh\|unbanall_confirm\|unbanall_cancel\|close`, `^noop_ban$`, `^banlist_p(\d+` | `src/handlers/ban.rs` |
| `plugins/adminframework/broadcast.py` | `/broadcast` | `^pause_bcast:`, `^resume_bcast:`, `^cancel_bcast:`, `^close_bcast$` | `src/handlers/broadcast.rs` |
| `plugins/adminframework/forcesub.py` | `/addfsub`, `/remfsub` (`delfsub`), `/fsublist` (`listfsub`, `channels`), `/reqfsub` | `^fsub:([a-zA-Z0-9_]+)...`, `^fsub_close$` | `src/handlers/forcesub.rs` |
| `plugins/adminframework/premium.py` | `/add_premium`, `/remove_premium`, `/premiumlist` | `^premium:(list\|refresh\|close` | `src/handlers/premium.rs` |
| `plugins/adminframework/session.py` | `/stringsession` (`session`, `ss`) | `^ss:*` (8 handlers: check, back, main, update, add, cancel, remove, mode, etc.) | `src/handlers/session.rs` |
| `plugins/adminframework/shortner.py` | `/shortener`, `/gentoken` | `^shortener_panel$`, `^short_mode_*`, `^short_act_*`, `^short_edit_*`, etc. (17 patterns) | `src/handlers/shortner.rs` |
| `plugins/adminframework/stats.py` | `/stats` (`system`, `systerm`) | `^stats(?:_refresh\|_close\|:r\|:c` | `src/handlers/stats.rs` |
| `plugins/adminframework/token.py` | `/addtoken`, `/remtoken`, `/settoken`, `/resettoken`, `/token` (`tokens`, `mytokens`, `bal`, `balance`, `token_left`) | `^token:(refresh\|close` | `src/handlers/token.rs` |
| `plugins/adminframework/workerpooling.py` | `/settings` (`pooling`, `workers`, `pool`) | `^pool:` | `src/handlers/workerpooling.rs` |
| `plugins/Features/anilist_thumb.py` | `/autothumb` (`auto_thumb`) | `^autothumb_toggle:`, `^autothumb_settings:`, `^autothumb_main:`, `^autothumb_engine:`, `^thumb_engine_` | `src/handlers/autothumb.rs` |
| `plugins/Features/info.py` | `/userinfo` (`id`, `info`) | — | `src/handlers/info.rs` |
| `plugins/fundamentals/format.py` | `/format`, `/delformat`, `/viewformat`, `/setmedia`, `/set_rename_source` (`source`, `setsource`, etc.) | `^del_fmt_btn:`, `^setmedia_`, `^setsource_` | `src/handlers/format.rs` |
| `plugins/fundamentals/leaderboard.py` | `/leaderboard` | `^lb_`, `^lb_close:` | `src/handlers/leaderboard.rs` |
| `plugins/fundamentals/thumbcaption.py` | `/get_thumb`, `/set_thumb` (aliases), `/del_thumb` (aliases), `/set_caption` (aliases), `/delcap` (aliases) | `^del_thumb_btn:`, `^del_cap_btn:` | `src/handlers/thumbcaption.rs` |
| `plugins/systems/introsub/` | `/introsub` (`intro`) | `^itro:` | `src/handlers/introsub.rs` |
| `plugins/systems/metadata/` | `/metadata` (+ `group=-100` text input) | `^(meta_\|close_msg` | `src/handlers/metadata.rs` |
| `plugins/systems/pdftools/` | `/pdf_panel` (aliases), `/set_pdf_remove` (aliases), `/banner_place`, `/addpdf`, `/pdf_extract` | `^pdf_pan_*`, `^pdf_cbz_*`, etc. (20 patterns) | `src/handlers/pdftools.rs` |
| `plugins/systems/renamecore/mode.py` | `/mode` (`renamemode`) | `^rmode:` | `src/handlers/mode.rs` |
| `plugins/systems/renamecore/filerename.py` | `/queue`, `/cancel` (`cancal`), plus private document/video/audio & manual rename reply listener | `^refresh_queue:`, `^copy_code:`, `^(?:cancel_`, `^ref_(?:cancel_` | `src/handlers/filerename.rs` |
