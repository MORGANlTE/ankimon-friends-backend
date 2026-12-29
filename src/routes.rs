use std::collections::BTreeSet;

use axum::{
    extract::{Path, State},
    http::{
        header::{ETAG, IF_NONE_MATCH},
        HeaderMap, HeaderValue, StatusCode,
    },
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{
    auth::{generate_raw_token, hash_token, AuthUser},
    error::AppError,
    logic::{
        canonical_pair, generate_invite_code, generate_tag_code, next_streak,
        validate_display_name, validate_invite_code, DAILY_GIFT_SEND_CAP,
        GIFT_STREAK_WINDOW_HOURS, HYPER_FRIEND_DAYS, MAX_ACTIVE_INVITES, MAX_FRIENDS,
    },
    stealth,
    AppState,
};

/// Internal health endpoint (returns silent 404 if reached through a proxy/tunnel).
pub async fn health(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    if let Some(hdr) = state.trusted_ip_header.as_deref() {
        if headers.contains_key(hdr) {
            return Ok(stealth::not_found_stealth().await);
        }
    }
    sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.db)
        .await?;
    Ok((StatusCode::OK, Json(json!({ "status": "ok" }))).into_response())
}

#[derive(Serialize)]
pub struct ChallengeRes {
    pub challenge: String,
    pub difficulty_bits: u8,
    pub expires_at: i64,
}

pub async fn get_pow_challenge(State(state): State<AppState>) -> Json<ChallengeRes> {
    let (challenge, expires_at) =
        stealth::issue_challenge(&state.token_pepper, state.pow_difficulty_bits);
    Json(ChallengeRes {
        challenge,
        difficulty_bits: state.pow_difficulty_bits,
        expires_at,
    })
}

#[derive(Deserialize)]
pub struct RegisterReq {
    pub display_name: String,
    #[serde(default)]
    pub pow_challenge: String,
    #[serde(default)]
    pub pow_nonce: String,
}

#[derive(Serialize)]
pub struct RegisterRes {
    pub user_id: Uuid,
    pub display_name: String,
    pub tag_code: String,
    pub bearer_token: String,
}

pub async fn register(
    State(state): State<AppState>,
    Json(req): Json<RegisterReq>,
) -> Result<(StatusCode, Json<RegisterRes>), AppError> {
    let display_name = validate_display_name(&req.display_name).map_err(AppError::BadRequest)?;
    if state.pow_difficulty_bits > 0 {
        stealth::verify_and_consume_challenge(
            &state.pow_store,
            &state.token_pepper,
            state.pow_difficulty_bits,
            &req.pow_challenge,
            &req.pow_nonce,
        )
        .map_err(AppError::BadRequest)?;
    }
    let user_id = Uuid::new_v4();
    let raw_token = generate_raw_token();
    let token_hash = hash_token(&state.token_pepper, &raw_token);

    for _ in 0..5 {
        let tag_code = generate_tag_code();
        let res = sqlx::query(
            "INSERT INTO social_users (user_id, token_hash, display_name, tag_code)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(user_id)
        .bind(&token_hash)
        .bind(&display_name)
        .bind(&tag_code)
        .execute(&state.db)
        .await;

        match res {
            Ok(_) => {
                return Ok((
                    StatusCode::CREATED,
                    Json(RegisterRes {
                        user_id,
                        display_name,
                        tag_code,
                        bearer_token: raw_token,
                    }),
                ));
            }
            Err(sqlx::Error::Database(db_err)) if db_err.code().as_deref() == Some("23505") => {
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(AppError::Conflict("could not allocate unique tag_code"))
}

#[derive(Serialize)]
pub struct FriendSummary {
    pub user_id: Uuid,
    pub display_name: String,
    pub tag_code: String,
    pub streak_days: i32,
    pub is_hyper_friend: bool,
}

#[derive(Serialize)]
pub struct PendingGift {
    pub gift_id: Uuid,
    pub sender_id: Uuid,
    pub utc_day: NaiveDate,
    pub created_at: DateTime<Utc>,
    pub streak_expires_at: DateTime<Utc>,
}

#[derive(Serialize)]
pub struct SocialStateRes {
    pub user_id: Uuid,
    pub display_name: String,
    pub tag_code: String,
    pub state_version: i64,
    pub gifts_sent_today: i64,
    pub daily_gift_send_cap: i64,
    pub friends: Vec<FriendSummary>,
    pub unclaimed_gifts: Vec<PendingGift>,
    pub unclaimed_hyper_rewards: i64,
}

pub async fn get_social_state(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let now = Utc::now();
    let today = now.date_naive();
    let cutoff = now - Duration::hours(GIFT_STREAK_WINDOW_HOURS);

    let user_row = sqlx::query(
        "SELECT display_name, tag_code, state_version FROM social_users WHERE user_id = $1",
    )
    .bind(auth.user_id)
    .fetch_one(&state.db)
    .await?;

    let state_version: i64 = user_row.get("state_version");
    // Include UTC date so cached clients refresh automatically when daily send quota resets at midnight
    let etag_str = format!("\"v{state_version}-{today}\"");

    if let Some(inm) = headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.trim() == etag_str {
            let mut resp = StatusCode::NOT_MODIFIED.into_response();
            resp.headers_mut()
                .insert(ETAG, HeaderValue::from_str(&etag_str).unwrap());
            return Ok(resp);
        }
    }

    let gifts_sent_today: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM daily_gifts WHERE sender_id = $1 AND utc_day = $2",
    )
    .bind(auth.user_id)
    .bind(today)
    .fetch_one(&state.db)
    .await?;

    // Compute live effective streak (immediately reflects >24h unreciprocated gift expiry)
    let friend_rows = sqlx::query(
        "SELECT u.user_id,
                u.display_name,
                u.tag_code,
                CASE
                    WHEN f.streak_days = 0 THEN 0
                    WHEN EXISTS (
                        SELECT 1 FROM daily_gifts dg
                        WHERE ((dg.sender_id = f.user_a_id AND dg.recipient_id = f.user_b_id)
                            OR (dg.sender_id = f.user_b_id AND dg.recipient_id = f.user_a_id))
                          AND dg.claimed_at IS NULL
                          AND dg.reciprocated_at IS NULL
                          AND dg.streak_broken_processed = FALSE
                          AND dg.created_at < $2
                    ) THEN 0
                    WHEN f.last_exchange_utc_day IS NULL THEN 0
                    WHEN f.last_exchange_utc_day < ($3::date - 2) THEN 0
                    WHEN f.last_exchange_utc_day = ($3::date - 2)
                     AND NOT EXISTS (
                        SELECT 1 FROM daily_gifts dg
                        WHERE ((dg.sender_id = f.user_a_id AND dg.recipient_id = f.user_b_id)
                            OR (dg.sender_id = f.user_b_id AND dg.recipient_id = f.user_a_id))
                          AND dg.utc_day = ($3::date - 1)
                          AND dg.created_at >= $2
                    ) THEN 0
                    ELSE f.streak_days
                END AS streak_days,
                (f.hyper_unlocked_at IS NOT NULL) AS is_hyper
         FROM friendships f
         JOIN social_users u
           ON u.user_id = CASE WHEN f.user_a_id = $1 THEN f.user_b_id ELSE f.user_a_id END
         WHERE f.user_a_id = $1 OR f.user_b_id = $1
         ORDER BY streak_days DESC, u.display_name ASC",
    )
    .bind(auth.user_id)
    .bind(cutoff)
    .bind(today)
    .fetch_all(&state.db)
    .await?;

    let friends = friend_rows
        .into_iter()
        .map(|r| FriendSummary {
            user_id: r.get("user_id"),
            display_name: r.get("display_name"),
            tag_code: r.get("tag_code"),
            streak_days: r.get("streak_days"),
            is_hyper_friend: r.get("is_hyper"),
        })
        .collect();

    let gift_rows = sqlx::query(
        "SELECT gift_id, sender_id, utc_day, created_at
         FROM daily_gifts
         WHERE recipient_id = $1 AND claimed_at IS NULL
         ORDER BY created_at ASC",
    )
    .bind(auth.user_id)
    .fetch_all(&state.db)
    .await?;

    let unclaimed_gifts = gift_rows
        .into_iter()
        .map(|r| {
            let created_at: DateTime<Utc> = r.get("created_at");
            PendingGift {
                gift_id: r.get("gift_id"),
                sender_id: r.get("sender_id"),
                utc_day: r.get("utc_day"),
                created_at,
                streak_expires_at: created_at + Duration::hours(GIFT_STREAK_WINDOW_HOURS),
            }
        })
        .collect();

    let unclaimed_hyper_rewards: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM hyper_friend_rewards
         WHERE recipient_id = $1 AND claimed_at IS NULL",
    )
    .bind(auth.user_id)
    .fetch_one(&state.db)
    .await?;

    let body = SocialStateRes {
        user_id: auth.user_id,
        display_name: user_row.get("display_name"),
        tag_code: user_row.get("tag_code"),
        state_version,
        gifts_sent_today,
        daily_gift_send_cap: DAILY_GIFT_SEND_CAP,
        friends,
        unclaimed_gifts,
        unclaimed_hyper_rewards,
    };

    let mut resp = (StatusCode::OK, Json(body)).into_response();
    resp.headers_mut()
        .insert(ETAG, HeaderValue::from_str(&etag_str).unwrap());
    Ok(resp)
}

#[derive(Serialize)]
pub struct CreateInviteRes {
    pub invite_code: String,
    pub expires_at: DateTime<Utc>,
}

pub async fn create_invite(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<(StatusCode, Json<CreateInviteRes>), AppError> {
    let mut tx = state.db.begin().await?;

    sqlx::query("SELECT user_id FROM social_users WHERE user_id = $1 FOR UPDATE")
        .bind(auth.user_id)
        .fetch_one(&mut *tx)
        .await?;

    let active_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM friend_invites
         WHERE creator_id = $1 AND redeemed_by_id IS NULL AND expires_at > NOW()",
    )
    .bind(auth.user_id)
    .fetch_one(&mut *tx)
    .await?;

    if active_count >= MAX_ACTIVE_INVITES {
        return Err(AppError::Conflict("active invite limit reached"));
    }

    let code = generate_invite_code();
    let expires_at = Utc::now() + Duration::hours(24);

    sqlx::query(
        "INSERT INTO friend_invites (invite_code, creator_id, expires_at)
         VALUES ($1, $2, $3)",
    )
    .bind(&code)
    .bind(auth.user_id)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(CreateInviteRes {
            invite_code: code,
            expires_at,
        }),
    ))
}

#[derive(Deserialize)]
pub struct RedeemInviteReq {
    pub invite_code: String,
}

pub async fn redeem_invite(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(req): Json<RedeemInviteReq>,
) -> Result<StatusCode, AppError> {
    let code = validate_invite_code(&req.invite_code).map_err(AppError::BadRequest)?;
    let mut tx = state.db.begin().await?;

    let inv = sqlx::query(
        "SELECT creator_id, expires_at, redeemed_by_id
         FROM friend_invites
         WHERE invite_code = $1
         FOR UPDATE",
    )
    .bind(&code)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound("invite not found"))?;

    let creator_id: Uuid = inv.get("creator_id");
    let expires_at: DateTime<Utc> = inv.get("expires_at");
    let redeemed_by: Option<Uuid> = inv.get("redeemed_by_id");

    if redeemed_by.is_some() {
        return Err(AppError::Conflict("invite already redeemed"));
    }
    if expires_at < Utc::now() {
        return Err(AppError::BadRequest("invite expired"));
    }
    if creator_id == auth.user_id {
        return Err(AppError::BadRequest("cannot redeem own invite"));
    }

    // Lock both users in canonical ascending order to prevent deadlocks and MAX_FRIENDS races
    let (a, b) = canonical_pair(creator_id, auth.user_id);
    lock_users_sorted(&mut tx, &[a, b]).await?;

    for uid in [a, b] {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM friendships WHERE user_a_id = $1 OR user_b_id = $1",
        )
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
        if count >= MAX_FRIENDS {
            return Err(AppError::Conflict("friend limit reached"));
        }
    }

    let inserted = sqlx::query(
        "INSERT INTO friendships (user_a_id, user_b_id)
         VALUES ($1, $2)
         ON CONFLICT DO NOTHING",
    )
    .bind(a)
    .bind(b)
    .execute(&mut *tx)
    .await?;

    if inserted.rows_affected() == 0 {
        return Err(AppError::Conflict("already friends"));
    }

    sqlx::query(
        "UPDATE friend_invites
         SET redeemed_by_id = $1, redeemed_at = NOW()
         WHERE invite_code = $2",
    )
    .bind(auth.user_id)
    .bind(&code)
    .execute(&mut *tx)
    .await?;

    bump_state_versions(&mut tx, &[a, b], Some(auth.user_id)).await?;

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_friend(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(friend_id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    if friend_id == auth.user_id {
        return Err(AppError::BadRequest("cannot remove self"));
    }

    let (a, b) = canonical_pair(auth.user_id, friend_id);
    let mut tx = state.db.begin().await?;

    lock_users_sorted(&mut tx, &[a, b]).await?;

    let deleted = sqlx::query(
        "DELETE FROM friendships WHERE user_a_id = $1 AND user_b_id = $2",
    )
    .bind(a)
    .bind(b)
    .execute(&mut *tx)
    .await?;

    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("friendship not found"));
    }

    bump_state_versions(&mut tx, &[a, b], Some(auth.user_id)).await?;

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SendGiftReq {
    pub recipient_id: Uuid,
}

#[derive(Serialize)]
pub struct SendGiftRes {
    pub gifts_sent_today: i64,
    pub daily_gift_send_cap: i64,
    pub streak_days: i32,
    pub hyper_unlocked: bool,
}

pub async fn send_gift(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(req): Json<SendGiftReq>,
) -> Result<(StatusCode, Json<SendGiftRes>), AppError> {
    if req.recipient_id == auth.user_id {
        return Err(AppError::BadRequest("cannot send gift to self"));
    }

    let now = Utc::now();
    let today = now.date_naive();
    let cutoff = now - Duration::hours(GIFT_STREAK_WINDOW_HOURS);
    let (a, b) = canonical_pair(auth.user_id, req.recipient_id);

    let mut tx = state.db.begin().await?;

    // Lock both users in ascending UUID order so concurrent reciprocal sends never deadlock
    lock_users_sorted(&mut tx, &[a, b]).await?;

    let f_row = sqlx::query(
        "SELECT streak_days, last_exchange_utc_day, hyper_unlocked_at
         FROM friendships
         WHERE user_a_id = $1 AND user_b_id = $2
         FOR UPDATE",
    )
    .bind(a)
    .bind(b)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::Forbidden("not friends"))?;

    // Enforce max 5 gifts sent per UTC day
    let sent_today: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM daily_gifts WHERE sender_id = $1 AND utc_day = $2",
    )
    .bind(auth.user_id)
    .bind(today)
    .fetch_one(&mut *tx)
    .await?;

    if sent_today >= DAILY_GIFT_SEND_CAP {
        return Err(AppError::Conflict("daily gift send limit reached"));
    }

    let mut cur_streak: i32 = f_row.get("streak_days");
    let mut last_day: Option<NaiveDate> = f_row.get("last_exchange_utc_day");
    let already_hyper: Option<DateTime<Utc>> = f_row.get("hyper_unlocked_at");

    // Apply penalty for any previously expired (>24h) unreciprocated gift between this pair
    if mark_expired_unreciprocated_gifts(&mut tx, a, b, cutoff, None).await? {
        cur_streak = 0;
        last_day = None;
        sqlx::query(
            "UPDATE friendships
             SET streak_days = 0, last_exchange_utc_day = NULL
             WHERE user_a_id = $1 AND user_b_id = $2",
        )
        .bind(a)
        .bind(b)
        .execute(&mut *tx)
        .await?;
    }

    // Rewards are decided client-side for now; keep empty JSONB stub for future server RNG
    let reward_stub = json!({});

    let res = sqlx::query(
        "INSERT INTO daily_gifts (gift_id, sender_id, recipient_id, utc_day, reward_payload, created_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(Uuid::new_v4())
    .bind(auth.user_id)
    .bind(req.recipient_id)
    .bind(today)
    .bind(&reward_stub)
    .bind(now)
    .execute(&mut *tx)
    .await;

    match res {
        Ok(_) => {}
        Err(sqlx::Error::Database(db_err)) if db_err.code().as_deref() == Some("23505") => {
            return Err(AppError::Conflict("gift already sent today"));
        }
        Err(e) => return Err(e.into()),
    }

    // Check if the recipient sent a gift to us within the last 24h (reciprocation preserves/advances streak)
    let reciprocated_days: Vec<NaiveDate> = sqlx::query_scalar(
        "UPDATE daily_gifts
         SET reciprocated_at = $1
         WHERE sender_id = $2
           AND recipient_id = $3
           AND reciprocated_at IS NULL
           AND streak_broken_processed = FALSE
           AND created_at >= $4
         RETURNING utc_day",
    )
    .bind(now)
    .bind(req.recipient_id)
    .bind(auth.user_id)
    .bind(cutoff)
    .fetch_all(&mut *tx)
    .await?;

    let mut unlock_now = false;
    if let Some(&earliest_day) = reciprocated_days.iter().min() {
        let new_streak = next_streak(cur_streak, last_day, earliest_day, today);
        unlock_now = already_hyper.is_none() && new_streak >= HYPER_FRIEND_DAYS;

        sqlx::query(
            "UPDATE friendships
             SET streak_days = $1,
                 last_exchange_utc_day = $2,
                 hyper_unlocked_at = CASE WHEN $3 THEN NOW() ELSE hyper_unlocked_at END
             WHERE user_a_id = $4 AND user_b_id = $5",
        )
        .bind(new_streak)
        .bind(today)
        .bind(unlock_now)
        .bind(a)
        .bind(b)
        .execute(&mut *tx)
        .await?;

        if unlock_now {
            insert_hyper_rewards(&mut tx, a, b).await?;
        }
        cur_streak = new_streak;
    }

    // Bump state_version for both users (sender's gifts_sent_today changed; recipient has a new gift)
    bump_state_versions(&mut tx, &[a, b], Some(auth.user_id)).await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(SendGiftRes {
            gifts_sent_today: sent_today + 1,
            daily_gift_send_cap: DAILY_GIFT_SEND_CAP,
            streak_days: cur_streak,
            hyper_unlocked: unlock_now,
        }),
    ))
}

#[derive(Serialize)]
pub struct ClaimedGift {
    pub gift_id: Uuid,
    pub sender_id: Uuid,
    pub reward: Value,
    pub new_streak: i32,
    pub streak_broken: bool,
    pub hyper_unlocked: bool,
}

#[derive(Serialize)]
pub struct ClaimAllRes {
    pub claimed: Vec<ClaimedGift>,
}

pub async fn claim_all_gifts(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ClaimAllRes>, AppError> {
    let now = Utc::now();
    let today = now.date_naive();
    let cutoff = now - Duration::hours(GIFT_STREAK_WINDOW_HOURS);
    let mut tx = state.db.begin().await?;

    // Snapshot distinct senders of pending gifts, then lock all involved users in sorted order
    let sender_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT sender_id
         FROM daily_gifts
         WHERE recipient_id = $1 AND claimed_at IS NULL",
    )
    .bind(auth.user_id)
    .fetch_all(&mut *tx)
    .await?;

    if sender_ids.is_empty() {
        return Ok(Json(ClaimAllRes { claimed: vec![] }));
    }

    let mut lock_ids = sender_ids.clone();
    lock_ids.push(auth.user_id);
    lock_users_sorted(&mut tx, &lock_ids).await?;

    // Unlimited claims: claim every pending gift from the locked senders in chronological order
    let pending = sqlx::query(
        "SELECT gift_id, sender_id, utc_day, reward_payload, created_at, reciprocated_at, streak_broken_processed
         FROM daily_gifts
         WHERE recipient_id = $1
           AND claimed_at IS NULL
           AND sender_id = ANY($2)
         ORDER BY created_at ASC
         FOR UPDATE",
    )
    .bind(auth.user_id)
    .bind(&sender_ids)
    .fetch_all(&mut *tx)
    .await?;

    let mut claimed = Vec::with_capacity(pending.len());
    let mut affected_users = BTreeSet::new();

    for row in pending {
        let gift_id: Uuid = row.get("gift_id");
        let sender_id: Uuid = row.get("sender_id");
        let gift_utc_day: NaiveDate = row.get("utc_day");
        let reward: Value = row.get("reward_payload");
        let created_at: DateTime<Utc> = row.get("created_at");
        let reciprocated_at: Option<DateTime<Utc>> = row.get("reciprocated_at");
        let already_penalized: bool = row.get("streak_broken_processed");

        affected_users.insert(auth.user_id);

        sqlx::query("UPDATE daily_gifts SET claimed_at = $1 WHERE gift_id = $2")
            .bind(now)
            .bind(gift_id)
            .execute(&mut *tx)
            .await?;

        let (a, b) = canonical_pair(auth.user_id, sender_id);
        let Some(f_row) = sqlx::query(
            "SELECT streak_days, last_exchange_utc_day, hyper_unlocked_at
             FROM friendships
             WHERE user_a_id = $1 AND user_b_id = $2
             FOR UPDATE",
        )
        .bind(a)
        .bind(b)
        .fetch_optional(&mut *tx)
        .await?
        else {
            // Sender and recipient are no longer friends; still deliver the pending gift safely
            claimed.push(ClaimedGift {
                gift_id,
                sender_id,
                reward,
                new_streak: 0,
                streak_broken: false,
                hyper_unlocked: false,
            });
            continue;
        };

        let mut cur_streak: i32 = f_row.get("streak_days");
        let mut last_day: Option<NaiveDate> = f_row.get("last_exchange_utc_day");
        let already_hyper: Option<DateTime<Utc>> = f_row.get("hyper_unlocked_at");

        // Check if any OTHER unprocessed gift between this pair already expired >24h ago
        let mut streak_broken = false;
        if mark_expired_unreciprocated_gifts(&mut tx, a, b, cutoff, Some(gift_id)).await? {
            cur_streak = 0;
            last_day = None;
            streak_broken = true;
            sqlx::query(
                "UPDATE friendships
                 SET streak_days = 0, last_exchange_utc_day = NULL
                 WHERE user_a_id = $1 AND user_b_id = $2",
            )
            .bind(a)
            .bind(b)
            .execute(&mut *tx)
            .await?;
            affected_users.insert(sender_id);
        }

        let within_24h = created_at >= cutoff;
        let was_reciprocated = reciprocated_at.is_some();

        let (new_streak, unlock_now) = if within_24h {
            let next = next_streak(cur_streak, last_day, gift_utc_day, today);
            let unlock = already_hyper.is_none() && next >= HYPER_FRIEND_DAYS;

            sqlx::query(
                "UPDATE friendships
                 SET streak_days = $1,
                     last_exchange_utc_day = $2,
                     hyper_unlocked_at = CASE WHEN $3 THEN NOW() ELSE hyper_unlocked_at END
                 WHERE user_a_id = $4 AND user_b_id = $5",
            )
            .bind(next)
            .bind(today)
            .bind(unlock)
            .bind(a)
            .bind(b)
            .execute(&mut *tx)
            .await?;

            if unlock {
                insert_hyper_rewards(&mut tx, a, b).await?;
            }
            affected_users.insert(sender_id);
            (next, unlock)
        } else if !was_reciprocated && !already_penalized {
            // Gift was not opened within 24h AND no gift was sent back within 24h -> lose streak
            sqlx::query("UPDATE daily_gifts SET streak_broken_processed = TRUE WHERE gift_id = $1")
                .bind(gift_id)
                .execute(&mut *tx)
                .await?;

            sqlx::query(
                "UPDATE friendships
                 SET streak_days = 0, last_exchange_utc_day = NULL
                 WHERE user_a_id = $1 AND user_b_id = $2",
            )
            .bind(a)
            .bind(b)
            .execute(&mut *tx)
            .await?;

            streak_broken = true;
            affected_users.insert(sender_id);
            (0, false)
        } else {
            // Either saved by a return gift within 24h, or already penalized earlier
            (cur_streak, false)
        };

        claimed.push(ClaimedGift {
            gift_id,
            sender_id,
            reward,
            new_streak,
            streak_broken,
            hyper_unlocked: unlock_now,
        });
    }

    if !affected_users.is_empty() {
        let ids: Vec<Uuid> = affected_users.into_iter().collect();
        bump_state_versions(&mut tx, &ids, Some(auth.user_id)).await?;
    }

    tx.commit().await?;
    Ok(Json(ClaimAllRes { claimed }))
}

#[derive(Serialize)]
pub struct ClaimHyperRes {
    pub rewards: Vec<Value>,
}

pub async fn claim_hyper_rewards(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ClaimHyperRes>, AppError> {
    let mut tx = state.db.begin().await?;

    lock_users_sorted(&mut tx, &[auth.user_id]).await?;

    let rows = sqlx::query(
        "UPDATE hyper_friend_rewards
         SET claimed_at = NOW()
         WHERE recipient_id = $1 AND claimed_at IS NULL
         RETURNING reward_payload",
    )
    .bind(auth.user_id)
    .fetch_all(&mut *tx)
    .await?;

    let rewards: Vec<Value> = rows.into_iter().map(|r| r.get("reward_payload")).collect();

    if !rewards.is_empty() {
        bump_state_versions(&mut tx, &[auth.user_id], Some(auth.user_id)).await?;
    }

    tx.commit().await?;
    Ok(Json(ClaimHyperRes { rewards }))
}

// --- Transaction helpers ---

async fn lock_users_sorted(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
) -> Result<(), sqlx::Error> {
    let mut sorted = ids.to_vec();
    sorted.sort();
    sorted.dedup();
    if sorted.is_empty() {
        return Ok(());
    }
    sqlx::query("SELECT user_id FROM social_users WHERE user_id = ANY($1) ORDER BY user_id FOR UPDATE")
        .bind(&sorted)
        .fetch_all(&mut **tx)
        .await?;
    Ok(())
}

async fn bump_state_versions(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
    active_user: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    let mut sorted = ids.to_vec();
    sorted.sort();
    sorted.dedup();
    if sorted.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE social_users
         SET state_version = state_version + 1,
             last_seen_at = CASE WHEN user_id = $2 THEN NOW() ELSE last_seen_at END
         WHERE user_id = ANY($1)",
    )
    .bind(&sorted)
    .bind(active_user)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn mark_expired_unreciprocated_gifts(
    tx: &mut Transaction<'_, Postgres>,
    a: Uuid,
    b: Uuid,
    cutoff: DateTime<Utc>,
    exclude_gift_id: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE daily_gifts
         SET streak_broken_processed = TRUE
         WHERE ((sender_id = $1 AND recipient_id = $2)
             OR (sender_id = $2 AND recipient_id = $1))
           AND claimed_at IS NULL
           AND reciprocated_at IS NULL
           AND streak_broken_processed = FALSE
           AND created_at < $3
           AND ($4::uuid IS NULL OR gift_id <> $4)",
    )
    .bind(a)
    .bind(b)
    .bind(cutoff)
    .bind(exclude_gift_id)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected() > 0)
}

async fn insert_hyper_rewards(
    tx: &mut Transaction<'_, Postgres>,
    a: Uuid,
    b: Uuid,
) -> Result<(), sqlx::Error> {
    let reward_stub = json!({});
    for recipient in [a, b] {
        sqlx::query(
            "INSERT INTO hyper_friend_rewards (user_a_id, user_b_id, recipient_id, reward_payload)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT DO NOTHING",
        )
        .bind(a)
        .bind(b)
        .bind(recipient)
        .bind(&reward_stub)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}
