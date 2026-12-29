# Ankimon Friends Backend

Lightweight, zero-PII Rust + PostgreSQL social backend (`ankimon-api`) for the **Ankimon** Anki add-on. Handles trainer profiles, invite-only friendships, daily gift exchanges, 24-hour streaks, and Hyper-Friend unlocks.

* **Production Endpoint:** `https://ankimon-backend.nozomi-home.art` *(Ankimon add-on clients only — run all development and tests locally)*
* **Contributor & Architecture Guide:** See [`CONTRIBUTING.md`](./CONTRIBUTING.md)

---

## Features & Game Rules

* **Zero-PII Authentication:** No emails or passwords. Clients receive a 256-bit `Bearer` token on registration; the server only stores `SHA-256(pepper ":" token)`.
* **Invite-Only Friendships:** Single-use, 24-hour Base32 invite codes (max **5 active invites** per user) prevent user enumeration. Max **50 friends** per user.
* **Daily Gifts:** Max **5 gifts sent per UTC day** (max 1 per friend per UTC day), with **unlimited claims**.
* **24-Hour Streak & Reciprocity:** Opening a gift within 24 hours of sending — or sending a gift back within 24 hours — preserves/advances the friendship streak (max +1 per UTC day, bridging UTC midnight). Unopened, unreciprocated gifts older than 24 hours reset the streak to `0`.
* **Hyper-Friends:** Reaching a **100-day streak** unlocks Hyper-Friend status and grants a one-time claimable reward for both friends.
* **Client-Side Rewards (v1):** Gift drop odds during Anki reviews and reward contents are currently resolved client-side (`reward` / `reward_payload` is returned as `{}` until server-side RNG is added).
* **Bandwidth-Friendly Sync:** `GET /v1/social/state` returns `ETag: "v<state_version>-<YYYY-MM-DD>"` and responds with `304 Not Modified` when nothing changed.
* **Hardened for Self-Hosting:** Proof-of-Work on registration, `X-Ankimon-Client` scanner filter with bare `404` fallback, bounded-memory per-IP & per-user rate limits, 5s Postgres statement timeouts, and isolated Docker networking via Cloudflare Tunnel.

---

## Quick Start (Local Dev & Testing)

### 1. Check Prerequisites (Rust + Docker)
```bash
chmod +x scripts/setup.sh scripts/test.sh
./scripts/setup.sh
```
*(Alternatively, open this repo in VS Code Dev Containers or GitHub Codespaces — `.devcontainer/devcontainer.json` preconfigures everything.)*

### 2. Run the Full Local Integration Test Suite
Spins up an ephemeral, RAM-only PostgreSQL container on port `5433`, checks formatting + Clippy, runs all unit and `#[sqlx::test]` integration tests, and cleans up automatically:

```bash
./scripts/test.sh
```

### 3. Run the API Locally & Execute the Walkthrough Example
In terminal 1, start local Postgres and the backend:
```bash
docker compose -f docker-compose.test.yml up -d --wait

DATABASE_URL="postgres://postgres:testpassword@127.0.0.1:5433/ankimon_test" \
TOKEN_PEPPER="local-dev-pepper" \
BIND_ADDR="127.0.0.1:8080" \
POW_DIFFICULTY_BITS=10 \
ANKIMON_CLIENT_HEADER="dev-local" \
cargo run
```

In terminal 2, run the zero-dependency Python walkthrough (registers Alice & Bob, solves PoW, tests `ETag` `304`, exchanges invites & gifts, claims rewards, and unfriends):
```bash
python3 examples/api_walkthrough.py
```

Stop the local test database when finished:
```bash
docker compose -f docker-compose.test.yml down -v
```

---

## API Overview

All `/v1/*` requests must include:
* `User-Agent: Ankimon-Addon/1.0` *(avoid default `Python-urllib/...`)*
* `X-Ankimon-Client: <value>` *(missing/wrong header returns an empty `404`)*
* `Authorization: Bearer <64-char-hex-token>` *(required on all routes except `/v1/auth/*`)*

| Method | Endpoint | Auth | Purpose | Success |
| --- | --- | --- | --- | --- |
| `GET` | `/v1/auth/challenge` | No | Fetch 120s HMAC-signed PoW challenge | `200 OK` |
| `POST` | `/v1/auth/register` | No | Solve PoW & create trainer account | `201 Created` |
| `GET` | `/v1/social/state` | Bearer | Fetch friends, streaks, pending gifts, quota (`ETag` / `If-None-Match`) | `200 OK` / `304` |
| `POST` | `/v1/friends/invite` | Bearer | Create 24h single-use invite code (max 5 active) | `201 Created` |
| `POST` | `/v1/friends/redeem` | Bearer | Redeem invite code to become friends (max 50 friends) | `204 No Content` |
| `DELETE` | `/v1/friends/{friend_id}` | Bearer | Remove a friendship | `204 No Content` |
| `POST` | `/v1/gifts/send` | Bearer | Send daily gift (max 5/day total, 1/friend/day) | `201 Created` |
| `POST` | `/v1/gifts/claim` | Bearer | Claim all pending gifts (no daily claim cap) | `200 OK` |
| `POST` | `/v1/hyper/claim` | Bearer | Claim unlocked 100-day Hyper-Friend rewards | `200 OK` |

> `GET /health` is container-internal for Docker `HEALTHCHECK` and returns a bare `404` if reached through a proxy header (`TRUSTED_IP_HEADER`).

---

## Sample Output (`examples/api_walkthrough.py`)

```text
Target API: [http://127.0.0.1:8080](http://127.0.0.1:8080)

=== 1. Register Alice & Bob (GET /v1/auth/challenge -> POST /v1/auth/register) ===
[Alice] GET  /v1/auth/challenge -> 200 (difficulty=10 bits)
[Alice] Solved PoW in 4ms (nonce=1842)
[Alice] POST /v1/auth/register -> 201
{
  "user_id": "2c8b0f2e-5f44-4d0e-9e6d-1d9e0f2d7c11",
  "display_name": "Alice",
  "tag_code": "4812",
  "bearer_token": "<redacted-64-char-hex>"
}

=== 2. ETag Caching (GET /v1/social/state + If-None-Match) ===
[Bob]   GET  /v1/social/state -> 200 | ETag: "v1-2026-12-29"
[Bob]   GET  /v1/social/state (If-None-Match: "v1-2026-12-29") -> 304 Not Modified

=== 3. Friend Invite & Redeem ===
[Alice] POST /v1/friends/invite -> 201
{
  "invite_code": "K7M9P2X4Q8",
  "expires_at": "2026-12-30T15:16:00Z"
}
[Bob]   POST /v1/friends/redeem -> 204 No Content

=== 4. Send Gift, Claim Gift & Reciprocate ===
[Alice] POST /v1/gifts/send -> 201
{
  "gifts_sent_today": 1,
  "daily_gift_send_cap": 5,
  "streak_days": 0,
  "hyper_unlocked": false
}
[Bob]   POST /v1/gifts/claim -> 200
{
  "claimed": [
    {
      "gift_id": "9a7d1e40-8b2c-4f0b-91f2-3c4d5e6f7a8b",
      "sender_id": "2c8b0f2e-5f44-4d0e-9e6d-1d9e0f2d7c11",
      "reward": {},
      "new_streak": 1,
      "streak_broken": false,
      "hyper_unlocked": false
    }
  ]
}

=== 5. Check Updated State & Hyper Rewards ===
[Alice] GET  /v1/social/state -> 200 | ETag: "v4-2026-12-29" (Bob streak_days=1)
[Alice] POST /v1/hyper/claim -> 200 {"rewards": []}

=== 6. Cleanup (DELETE /v1/friends/{friend_id}) ===
[Alice] DELETE /v1/friends/7e4a... -> 204 No Content

Walkthrough completed successfully!
```

---

## Self-Hosting (Docker Compose + Cloudflare Tunnel)

1. Copy `.env.example` to `.env` and fill in generated secrets (`chmod 600 .env`).
2. Create a Cloudflare Tunnel routing your API hostname to `http://ankimon-api:8080`, and disable **Browser Integrity Check** on that hostname via a Cloudflare Configuration Rule so Python clients are never blocked with `1010`.
3. Build and start the isolated stack:
   ```bash
   docker compose up -d --build
   docker compose ps
   ```

| Environment Variable | Default | Description |
| --- | --- | --- |
| `DATABASE_URL` | *(required)* | PostgreSQL connection URL |
| `TOKEN_PEPPER` | *(required)* | Server-side secret pepper for token hashing & PoW HMACs |
| `BIND_ADDR` | `127.0.0.1:8080` | Bind address (`0.0.0.0:8080` inside Docker) |
| `RUST_LOG` | `info` | `tracing` log filter |
| `TRUSTED_IP_HEADER` | *(none)* | Reverse proxy IP header (set `CF-Connecting-IP` behind Cloudflare) |
| `POW_DIFFICULTY_BITS` | `18` | Leading zero bits required for registration (`0` disables PoW) |
| `ANKIMON_CLIENT_HEADER` | *(none)* | Expected `X-Ankimon-Client` value (`404` on mismatch) |

For full endpoint contracts, concurrency conventions, and PR rules, read [`CONTRIBUTING.md`](./CONTRIBUTING.md).
