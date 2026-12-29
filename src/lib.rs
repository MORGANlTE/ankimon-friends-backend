pub mod auth;
pub mod error;
pub mod logic;
pub mod rate_limit;
pub mod routes;

use axum::{
    routing::{get, post},
    Router,
};
use sqlx::PgPool;
use tower_http::{limit::RequestBodyLimitLayer, trace::TraceLayer};

use crate::rate_limit::RateLimiter;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub token_pepper: String,
    pub rate_limiter: RateLimiter,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(routes::health))
        .route("/v1/auth/register", post(routes::register))
        .route("/v1/social/state", get(routes::get_social_state))
        .route("/v1/friends/invite", post(routes::create_invite))
        .route("/v1/friends/redeem", post(routes::redeem_invite))
        .route("/v1/gifts/send", post(routes::send_gift))
        .route("/v1/gifts/claim", post(routes::claim_all_gifts))
        .route("/v1/hyper/claim", post(routes::claim_hyper_rewards))
        .layer(RequestBodyLimitLayer::new(16 * 1024)) // 16 KB max request body
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
