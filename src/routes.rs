use axum::{
    extract::State,
    http::{
        header::{ETAG, IF_NONE_MATCH},
        HeaderMap, HeaderValue, StatusCode,
    },
    response::{IntoResponse, Response},
    Json,
};
use chrono::{Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{
    auth::{generate_raw_token, hash_token, AuthUser},
    error::AppError,
    logic::{
        canonical_pair, generate_invite_code, generate_tag_code, next_streak,
        roll_daily_gift_reward, roll_hyper_friend_reward, validate_display_name,
        DAILY_GIFT_CLAIM_CAP, HYPER_FRIEND_DAYS, MAX_FRIENDS,
    },
    AppState,
};

pub async fn health() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({ "status": "ok" })))
}

#[derive(Deserialize)]
pub struct RegisterReq {
    pub display_name: String,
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
    let user_id = Uuid::new_v4();
    let raw_token = generate_raw_token();
    let token_hash = hash_token(&state.token_pepper, &raw_token);

    // Retry tag_code a few times in case (display_name, tag_code) collides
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
}

#[derive(Serialize)]
pub struct SocialStateRes {
    pub user_id: Uuid,
    pub display_name: String,
    pub tag_code: String,
    pub state_version: i64,
    pub friends: Vec<FriendSummary>,
    pub unclaimed_gifts: Vec<PendingGift>,
    pub unclaimed_hyper_rewards: i64,
}

pub async fn get_social_state(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let user_row = sqlx::query(
        "SELECT display_name, tag_code, state_version FROM social_users WHERE user_id = $1",
    )
    .bind(auth.user_id)
    .fetch_one(&state.db)
    .await?;

    let state_version: i64 = user_row.get("state_version");
    let etag_str = format!("\"v{state_version}\"");

    if let Some(inm) = headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.trim() == etag_str {
            let mut resp = StatusCode::NOT_MODIFIED.into_response();
            resp.headers_mut()
                .insert(ETAG, HeaderValue::from_str(&etag_str).unwrap());
            return Ok(resp);
        }
    }

    let friend_rows = sqlx::query(
        "SELECT u.user_id, u.display_name, u.tag_code, f.streak_days,
                (f.hyper_unlocked_at IS NOT NULL) AS is_hyper
         FROM friendships f
         JOIN social_users u
           ON u.user_id = CASE WHEN f.user_a_id = $1 THEN f.user_b_id ELSE f.user_a_id END
         WHERE f.user_a_id = $1 OR f.user_b_id = $1
         ORDER BY f.streak_days DESC, u.display_name ASC",
    )
    .bind(auth.user_id)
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
        "SELECT gift_id, sender_id, utc_day
         FROM daily_gifts
         WHERE recipient_id = $1 AND claimed_at IS NULL
         ORDER BY created_at ASC",
    )
    .bind(auth.user_id)
    .fetch_all(&state.db)
    .await?;

    let unclaimed_gifts = gift_rows
        .into_iter()
        .map(|r| PendingGift {
            gift_id: r.get("gift_id"),
            sender_id: r.get("sender_id"),
            utc_day: r.get("utc_day"),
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
    pub expires_at: chrono::DateTime<Utc>,
}

pub async fn create_invite(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<(StatusCode, Json<CreateInviteRes>), AppError> {
    let code = generate_invite_code();
    let expires_at = Utc::now() + Duration::hours(24);

    sqlx::query(
        "INSERT INTO friend_invites (invite_code, creator_id, expires_at)
         VALUES ($1, $2, $3)",
    )
    .bind(&code)
    .bind(auth.user_id)
    .bind(expires_at)
    .execute(&state.db)
    .await?;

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
    let code = req.invite_code.trim().to_uppercase();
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
    let expires_at: chrono::DateTime<Utc> = inv.get("expires_at");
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

    // Enforce MAX_FRIENDS for both users
    for uid in [creator_id, auth.user_id] {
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

    let (a, b) = canonical_pair(creator_id, auth.user_id);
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

    sqlx::query(
        "UPDATE social_users SET state_version = state_version + 1 WHERE user_id IN ($1, $2)",
    )
    .bind(creator_id)
    .bind(auth.user_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SendGiftReq {
    pub recipient_id: Uuid,
}

pub async fn send_gift(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(req): Json<SendGiftReq>,
) -> Result<StatusCode, AppError> {
    if req.recipient_id == auth.user_id {
        return Err(AppError::BadRequest("cannot send gift to self"));
    }

    let (a, b) = canonical_pair(auth.user_id, req.recipient_id);
    let mut tx = state.db.begin().await?;

    let is_friend: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM friendships WHERE user_a_id = $1 AND user_b_id = $2)",
    )
    .bind(a)
    .bind(b)
    .fetch_one(&mut *tx)
    .await?;

    if !is_friend {
        return Err(AppError::Forbidden("not friends"));
    }

    let today = Utc::now().date_naive();
    let reward = roll_daily_gift_reward();

    let res = sqlx::query(
        "INSERT INTO daily_gifts (gift_id, sender_id, recipient_id, utc_day, reward_payload)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(auth.user_id)
    .bind(req.recipient_id)
    .bind(today)
    .bind(&reward)
    .execute(&mut *tx)
    .await;

    match res {
        Ok(_) => {}
        Err(sqlx::Error::Database(db_err)) if db_err.code().as_deref() == Some("23505") => {
            return Err(AppError::Conflict("gift already sent today"));
        }
        Err(e) => return Err(e.into()),
    }

    sqlx::query("UPDATE social_users SET state_version = state_version + 1 WHERE user_id = $1")
        .bind(req.recipient_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(StatusCode::CREATED)
}

#[derive(Serialize)]
pub struct ClaimedGift {
    pub gift_id: Uuid,
    pub sender_id: Uuid,
    pub reward: Value,
    pub new_streak: i32,
    pub hyper_unlocked: bool,
}

#[derive(Serialize)]
pub struct ClaimAllRes {
    pub claimed: Vec<ClaimedGift>,
    pub remaining_daily_quota: i64,
}

pub async fn claim_all_gifts(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ClaimAllRes>, AppError> {
    let today = Utc::now().date_naive();
    let mut tx = state.db.begin().await?;

    // Lock user row to serialize concurrent claim-all requests from same user
    sqlx::query("SELECT user_id FROM social_users WHERE user_id = $1 FOR UPDATE")
        .bind(auth.user_id)
        .fetch_one(&mut *tx)
        .await?;

    let claimed_today: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM daily_gifts
         WHERE recipient_id = $1 AND utc_day = $2 AND claimed_at IS NOT NULL",
    )
    .bind(auth.user_id)
    .bind(today)
    .fetch_one(&mut *tx)
    .await?;

    let remaining = (DAILY_GIFT_CLAIM_CAP - claimed_today).max(0);
    if remaining == 0 {
        tx.commit().await?;
        return Ok(Json(ClaimAllRes {
            claimed: vec![],
            remaining_daily_quota: 0,
        }));
    }

    let pending = sqlx::query(
        "SELECT gift_id, sender_id, reward_payload
         FROM daily_gifts
         WHERE recipient_id = $1 AND claimed_at IS NULL
         ORDER BY created_at ASC
         LIMIT $2
         FOR UPDATE",
    )
    .bind(auth.user_id)
    .bind(remaining)
    .fetch_all(&mut *tx)
    .await?;

    let mut claimed = Vec::with_capacity(pending.len());

    for row in pending {
        let gift_id: Uuid = row.get("gift_id");
        let sender_id: Uuid = row.get("sender_id");
        let reward: Value = row.get("reward_payload");

        sqlx::query("UPDATE daily_gifts SET claimed_at = NOW() WHERE gift_id = $1")
            .bind(gift_id)
            .execute(&mut *tx)
            .await?;

        let (a, b) = canonical_pair(auth.user_id, sender_id);
        let f_row = sqlx::query(
            "SELECT streak_days, last_exchange_utc_day, hyper_unlocked_at
             FROM friendships
             WHERE user_a_id = $1 AND user_b_id = $2
             FOR UPDATE",
        )
        .bind(a)
        .bind(b)
        .fetch_one(&mut *tx)
        .await?;

        let cur_streak: i32 = f_row.get("streak_days");
        let last_day: Option<NaiveDate> = f_row.get("last_exchange_utc_day");
        let already_hyper: Option<chrono::DateTime<Utc>> = f_row.get("hyper_unlocked_at");

        let new_streak = next_streak(cur_streak, last_day, today);
        let unlock_now = already_hyper.is_none() && new_streak >= HYPER_FRIEND_DAYS;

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
            for recipient in [a, b] {
                let hyper_reward = roll_hyper_friend_reward();
                sqlx::query(
                    "INSERT INTO hyper_friend_rewards (user_a_id, user_b_id, recipient_id, reward_payload)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT DO NOTHING",
                )
                .bind(a)
                .bind(b)
                .bind(recipient)
                .bind(&hyper_reward)
                .execute(&mut *tx)
                .await?;
            }
        }

        claimed.push(ClaimedGift {
            gift_id,
            sender_id,
            reward,
            new_streak,
            hyper_unlocked: unlock_now,
        });
    }

    if !claimed.is_empty() {
        sqlx::query("UPDATE social_users SET state_version = state_version + 1 WHERE user_id = $1")
            .bind(auth.user_id)
            .execute(&mut *tx)
            .await?;
    }

    let new_remaining = (remaining - claimed.len() as i64).max(0);
    tx.commit().await?;

    Ok(Json(ClaimAllRes {
        claimed,
        remaining_daily_quota: new_remaining,
    }))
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
        sqlx::query("UPDATE social_users SET state_version = state_version + 1 WHERE user_id = $1")
            .bind(auth.user_id)
            .execute(&mut *tx)
            .await?;
    }

    tx.commit().await?;
    Ok(Json(ClaimHyperRes { rewards }))
}
