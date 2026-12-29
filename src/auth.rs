use axum::extract::FromRequestParts;
use axum::http::{header::AUTHORIZATION, request::Parts};
use rand::RngCore;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{error::AppError, AppState};

pub struct AuthUser {
    pub user_id: Uuid,
}

pub fn generate_raw_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub fn hash_token(pepper: &str, raw_token: &str) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(pepper.as_bytes());
    hasher.update(b":");
    hasher.update(raw_token.as_bytes());
    hasher.finalize().to_vec()
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or(AppError::Unauthorized)?;

        let raw_token = header
            .strip_prefix("Bearer ")
            .map(str::trim)
            .filter(|t| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or(AppError::Unauthorized)?;

        let token_hash = hash_token(&state.token_pepper, raw_token);

        let user_id =
            sqlx::query_scalar::<_, Uuid>("SELECT user_id FROM social_users WHERE token_hash = $1")
                .bind(&token_hash)
                .fetch_optional(&state.db)
                .await?
                .ok_or(AppError::Unauthorized)?;

        if !state.user_rate_limiter.check(&user_id.to_string()) {
            return Err(AppError::TooManyRequests);
        }

        Ok(AuthUser { user_id })
    }
}
