# AutoRename-RS — Complete MTProto-First Rust Migration Architecture

> **Status Notice (Strict Accuracy)**
> - **Original Python repository (`../`)**: Audited, repaired, and verified locally (**33 / 33 automated pytest tests passing**). Preserved intact as the live rollback reference.
> - **Rust scaffold (`autorename-rs/`)**: Design architecture, verified dependency/RPC matrix, `Cargo.toml`, `Dockerfile`, and `koyeb.yaml` prepared. **Zero Rust code has been compiled or executed here** because `rustc`, `cargo`, a Windows/Linux C linker (`cl`/`gcc`), and `crates.io` access are unavailable in this environment.

---

## 1. Python Codebase Inventory (Observed Baseline)

- **Scale**: 60 source `.py` files (~65,491 LOC, 3,262,749 bytes excluding `tests/`).
- **Commands**: 58 `@Client.on_message(filters.command(...))` definitions across 18 modules.
- **Callbacks**: 87 `@Client.on_callback_query(filters.regex(...))` dispatchers across 18 modules.
- **MongoDB Collections (10 total)**:
  - `helper/database.py`: `user`, `rename_logs`, `token_links`, `global_settings`, `auto_delete_queue`, `broadcast_checkpoints`, `broadcast_ledger`, `token_txs`, `admins`
  - `helper/job_ledger.py`: `jobs` (lease-based crash recovery + token charge idempotency)
- **Raw Telegram MTProto RPCs Required**:
  - `help.GetConfig` — DC endpoint/config discovery (`bot.py`)
  - `auth.ExportAuthorization` + `auth.ImportAuthorization` — cross-DC session bridging (`download.py`)
  - `upload.GetFile` (1 MiB pipelined chunks via `InputDocumentFileLocation`, `InputPhotoFileLocation`, `InputPeerPhotoFileLocation`) + `upload.FileCdnRedirect` handling (`download.py`)
  - `upload.GetFileHashes` — authoritative SHA-256 verification (`download.py`)
  - `upload.SaveFilePart` / `upload.SaveBigFilePart` (512 KiB sliding-window pipelining -> `InputFile` / `InputFileBig`) (`uploader.py`)
  - `messages.SendMedia` / `messages.SendMultiMedia` (`uploader.py`)
  - Multi-bot pooling (`WORKER_TOKENS`) + optional 4 GB `USER_SESSION_STRING` companion client (`bot.py`, `session.py`, `workerpooling.py`)

---

## 2. MTProto Library Decision & RPC Compatibility Matrix

**Standard Bot API (`teloxide`) is rejected** as the primary engine because Telegram's HTTP Bot API enforces 20 MB download / 50 MB upload limits unless backed by a heavyweight C++ `telegram-bot-api` server.

**Selected Engine: `grammers-client = "0.12"` + `grammers-session = "0.12"` (`sqlite-storage`)**

| Python Capability (Kurigram/Pyrogram) | Rust (`grammers` 0.12) Equivalent | Notes / Prototype Verification Required |
|---|---|---|
| Bot token login (`bot_token`) | `Client::bot_sign_in(&token)` | Verify multi-client initialization sharing `api_id`/`api_hash` |
| Companion user session (`USER_SESSION_STRING`) | `grammers-session` SQLite storage + custom Pyrogram string decoder | Decode Pyrogram Base64 URL-safe `>BI?256sQ?` (351 bytes: `dc_id: u8`, `api_id: u32`, `test_mode: bool`, `auth_key: [u8; 256]`, `user_id: u64`, `is_bot: bool`) into `grammers-session` so existing DB-stored `USER_SESSION_STRING` sessions migrate seamlessly without re-login |
| `raw.functions.upload.GetFile` | `client.invoke(&tl::functions::upload::GetFile { ... })` | Combine with `auth::ExportAuthorization` / `auth::ImportAuthorization` for cross-DC media |
| `upload.GetFileHashes` | `client.invoke(&tl::functions::upload::GetFileHashes { ... })` | Verify SHA-256 chunk hashes post-download |
| `upload.SaveFilePart` / `SaveBigFilePart` | `client.invoke(&tl::functions::upload::SaveBigFilePart { ... })` | Sliding-window `tokio` semaphore (max in-flight bounded by RAM tier) -> `tl::types::InputFileBig` |
| Multi-bot swarm (`WORKER_TOKENS`) | `Vec<Arc<grammers_client::Client>>` worker pool | Independent MTProto sockets per worker token, adaptive health scoring & backoff |
| `FloodWait` + `AuthKeyDuplicated` / `Migrate` | Match `InvocationError::Rpc(rpc)` / `InvocationError::Migrate(dc_id)` | Central retry governor respecting `FLOOD_WAIT_X` |
| Conversation prompt (`pyromod` `client.listen`) | Per-user `oneshot::Sender<Message>` in `DashMap<i64, oneshot::Sender>` | Replaces `pyromod` monkeypatch cleanly in `session.py` / `shortner.py` |

**First Deliverable Before Full Bot Port**: Standalone `mtproto_proto` binary verifying:
1. Primary bot auth + `WORKER_TOKENS` worker pool startup.
2. Decoding existing `USER_SESSION_STRING` and signing in as 4 GB companion user.
3. Cross-DC `ExportAuthorization` + pipelined `upload::GetFile` (1 MiB chunks) + `GetFileHashes`.
4. Sliding-window `upload::SaveBigFilePart` + `InputFileBig` `SendMedia`.
5. `FLOOD_WAIT` recovery and graceful disconnect.

---

## 3. Dependency Compatibility Matrix

| Subsystem | Python Dependency | Rust Crate / External Binary | Native Requirement |
|---|---|---|---|
| Async runtime | `asyncio` + `uvloop` / `winloop` | `tokio` (`full`), `tokio-util`, `futures` | None |
| Telegram MTProto | `kurigram`, `TgCrypto-pyrofork`, `pyromod` | `grammers-client = "0.12"`, `grammers-session = "0.12"` | SQLite (`sqlite-storage` bundled or system) |
| MongoDB | `pymongo` (`AsyncMongoClient`), `zstandard`, `dnspython` | `mongodb = "3"`, `bson = "2"` | TLS (`rustls`), CMake/NASM on some hosts (`aws_lc_rs` in `mongodb 3.x`) |
| HTTP server & Fast DDL | `aiohttp` (`route.py`) | `axum = "0.8"`, `tower`, `tower-http`, `bytes` | None |
| HTTP client & resume | `aiohttp`, `aiodns` (`http_download.py`) | `reqwest = "0.12"` (`rustls-tls`, `stream`) + HTTP `Range` state | None |
| Anti-Bypass crypto | `cryptography` (AES-GCM) | `aes-gcm = "0.11"`, `sha2`, `hmac`, `base64`, `hex`, `rand` | None |
| PDF manipulation | `pymupdf` (`fitz`), `img2pdf` | `pdfium-render = "0.8"` + `image = "0.25"` | `libpdfium.so` / `pdfium.dll` shared library |
| Images / thumbnails | `Pillow` | `image = "0.25"` (JPEG, PNG, WebP, BMP) | None (pure Rust) |
| Archives (CBZ / CBR / 7z) | Python `zipfile`, `rarfile`, `py7zr` | `zip = "2"`, `sevenz-rust2 = "0.7"`, `bsdtar`/`unrar` subprocess | `libarchive-tools` (`bsdtar`) for `.cbr`/`.rar` |
| Media A/V/Subtitles | `ffmpeg` / `ffprobe` (`ffmpeg.py`, `media.py`, `subtitles.py`, `introsub`) | Safe `tokio::process::Command::new("ffmpeg" \| "ffprobe")` (no shell) | `ffmpeg` & `ffprobe` binaries |
| Anime / TMDB / Groq | `aiohttp` + JSON | `reqwest = "0.12"` + `serde_json` | None |
| Logging & telemetry | `logging`, `rich`, `psutil` | `tracing`, `tracing-subscriber`, `sysinfo = "0.33"` | None |

---

## 4. Target Rust Project Structure

```text
autorename-rs/
├── Cargo.toml
├── Dockerfile
├── koyeb.yaml
├── ARCHITECTURE.md
└── src/
    ├── main.rs                  # Config validation, tracing, DB warmup, MTProto + Axum lifecycle, SIGTERM
    ├── config.rs                # Env parsing, KOYEB_PUBLIC_DOMAIN / PUBLIC_URL detection, hardware tiers
    ├── db/
    │   ├── mod.rs               # MongoDB pool, warmup ping, index migrations (10 collections preserved)
    │   ├── cache.rs             # Bounded TTL DashMap L1 caches
    │   ├── user_repo.rs         # User prefs, tokens, premium, bans, leaderboard, stats coalescing
    │   ├── fsub_repo.rs         # ForceSub channels + join-request cache
    │   └── job_ledger.rs        # Atomic lease recovery + idempotent token accounting
    ├── telegram/
    │   ├── mod.rs               # Primary client, WORKER_TOKENS pool, USER_SESSION_STRING companion
    │   ├── pyro_session.rs      # Pyrogram Base64 string session -> grammers-session converter
    │   ├── downloader.rs        # Cross-DC GetFile pipelining, Range/partial tracker, pwrite RandomAccessWriter
    │   ├── uploader.rs          # Sliding-window SaveFilePart/SaveBigFilePart + bounded artifact cache
    │   ├── access.rs            # Maintenance, admin/premium/free tier, ban & ForceSub middleware
    │   ├── router.rs            # Dispatch table for all 58 commands & 87 callback regex patterns
    │   └── listener.rs          # Oneshot interactive prompt replacement for pyromod listen()
    ├── web/
    │   ├── mod.rs               # Axum router: /health, /ping, /stats, /metrics, /ddl/status, /dl/{c}/{m}, /verify, /api/resolve
    │   ├── antibypass.rs        # AES-GCM 1000+ char tokens, PoW check, bounded nonce replay guard
    │   └── http_download.rs     # Reqwest streaming downloader with HTTP 206 Range resume
    ├── media/
    │   ├── ffmpeg.rs            # Safe subprocess wrapper (no shell) + bounded semaphore concurrency
    │   ├── ffprobe.rs           # MediaManifest / ProbeLevel parser
    │   ├── metadata.rs          # Tag rewriting (video/audio/subtitles/language/title)
    │   ├── pdf_cbz.rs           # Pdfium rendering, page strip/banner injection, zip/7z/bsdtar comic conversion
    │   ├── rename_engine.rs     # Pattern parser (regex/anime/movie), AniList/TMDB/Fanart/Groq metadata
    │   └── antinsfw.rs          # Filename/content keyword & moderation checks
    └── handlers/                # Domain command + callback handlers (start, rename, mode, metadata, introsub, pdf, admin, ban, forcesub, premium, broadcast, shortner, token, autodel, stats, session, workerpooling)
```

---

## 5. Incremental 12-Stage Migration Roadmap

Each stage requires `cargo check`, `cargo clippy --all-targets`, unit tests, and parity verification against the Python implementation before advancing:

1. **Stage 1 — Config, Logging & Hardware Tiering**: Port `config.py` & `deploy/ramadaptive.py` -> `config.rs`; strict startup validation (`API_ID`, `API_HASH`, `BOT_TOKEN`, `DB_URL`, `OWNER_ID`).
2. **Stage 2 — Database & JobLedger**: Port `helper/database.py`, `helper/fsub.py`, `helper/job_ledger.py` against real MongoDB collections (`user`, `jobs`, `admins`, etc.); verify zero schema drift.
3. **Stage 3 — HTTP Engine & Web Gateway**: Port `helper/http_download.py`, `helper/antibypass.py`, and `route.py` (`/health`, `/ping`, `/verify`, `/api/resolve`, `/dl/...`) to `axum` + `reqwest`. Verify 206 Range resume + PoW/AES-GCM token parity against Python `web/`.
4. **Stage 4 — Standalone MTProto Prototype (`mtproto_proto`)**: Validate `grammers-client` 0.12 bot auth, `WORKER_TOKENS` pool, Pyrogram `USER_SESSION_STRING` conversion, cross-DC `upload::GetFile`, `upload::GetFileHashes`, `upload::SaveBigFilePart`, and `FloodWait` backoff.
5. **Stage 5 — Parallel Transfer Engine**: Implement `RandomAccessWriter` (`tokio::task::spawn_blocking` + `pwrite`/`File::write_all_at`), `.partial.json` coverage tracker parity, 2 GB / 4 GB routing, and bounded upload artifact cache.
6. **Stage 6 — Access Control & Interactive Listener**: Port `plugins/access_control.py`, `admin_controls.py`, and `DashMap`-backed interactive prompts (`pyromod` replacement).
7. **Stage 7 — Command & Callback Router (`/start`, fundamentals, features)**: Port `/start`, `/ping`, `/transferdiag`, `/transferbench`, `/userinfo`, `/format`, `/thumb`, `/caption`, `/leaderboard`, `/autothumb` (AniList/TMDB/Fanart).
8. **Stage 8 — Rename Core & Queue**: Port `mode.py`, `antinsfw.py`, `regex.py`, `rename.py`, `files.py`, `filerename.py` (user concurrency quotas, cancel codes, job persistence).
9. **Stage 9 — FFmpeg Subsystems**: Port `ffmpeg.py`, `media.py`, `subtitles.py`, `metadata/*`, and `introsub/*` via `tokio::process::Command` + `ffprobe -of json`.
10. **Stage 10 — PDF / CBZ / Archive Pipeline**: Port `pdfcore.py`, `pdfservice.py`, `pdfinterface.py` via `pdfium-render`, `image`, `zip`, `sevenz-rust2`, and `bsdtar`.
11. **Stage 11 — Admin Framework & Background Workers**: Port `admin`, `ban`, `forcesub`, `premium`, `broadcast`, `shortner`, `token`, `autodel`, `stats`, `session`, `workerpooling` + background auto-delete/expiry/cleanup loops.
12. **Stage 12 — Full Integration, Benchmarks & Koyeb Cutover**: Run full parity suite, compare RSS/throughput vs Python (`rss_after_import_mb=79.84 MB`, `175 MB/s` loopback HTTP benchmark baseline), build multi-stage Docker image without Python, and verify live on Koyeb.

---

## 6. Reproducible Installation & Verification Instructions

### Windows (Local Development)
1. Install Visual Studio Build Tools 2022 ("Desktop development with C++" for MSVC `link.exe`).
2. Install Rust via `winget install Rustlang.Rustup` (or `rustup-init.exe`), then run:
   ```powershell
   rustup default stable
   rustup component add rustfmt clippy
   ```
3. Install runtime media tools (`ffmpeg`, `libarchive`/bsdtar) and download `pdfium.dll` (`PDFIUM_DYNAMIC_LIB_PATH`).
4. Inside `autorename-rs/`:
   ```powershell
   cargo check
   cargo fmt --check
   cargo clippy --all-targets --all-features -- -D warnings
   cargo test
   cargo build --release
   ```

### Linux / Docker / Koyeb CI
1. Install build tools and Rust:
   ```bash
   apt-get update && apt-get install -y build-essential pkg-config libssl-dev ffmpeg libarchive-tools curl
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
   rustup component add rustfmt clippy
   ```
2. Install `libpdfium.so` matching container architecture (`x86_64` or `aarch64`) at `/usr/local/lib/libpdfium.so`.
3. Build and run verification suite:
   ```bash
   cd autorename-rs
   cargo fmt --check
   cargo clippy --all-targets --all-features
   cargo test
   cargo build --release
   ```
