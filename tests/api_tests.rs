use std::time::Duration;
use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;

use ankimon_friends_backend::{build_router, rate_limit::RateLimiter, AppState};

fn test_app(db: PgPool) -> axum::Router {
    build_router(AppState {
        db,
        token_pepper: "test-pepper-secret".into(),
        rate_limiter: RateLimiter::new(200, Duration::from_secs(60)),
    })
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    if_none_match: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if let Some(etag) = if_none_match {
        req = req.header(header::IF_NONE_MATCH, etag);
    }
    let body = if let Some(b) = body {
        req = req.header(header::CONTENT_TYPE, "application/json");
        Body::from(b.to_string())
    } else {
        Body::empty()
    };

    let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, headers, json)
}

async fn register_user(app: &axum::Router, name: &str) -> (String, String) {
    let (status, _, body) = send_json(
        app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(json!({ "display_name": name })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    (
        body["user_id"].as_str().unwrap().to_string(),
        body["bearer_token"].as_str().unwrap().to_string(),
    )
}

#[sqlx::test(migrations = "./migrations")]
async fn auth_rejects_missing_and_invalid_tokens(db: PgPool) {
    let app = test_app(db);
    let (s1, _, _) = send_json(&app, Method::GET, "/v1/social/state", None, None, None).await;
    assert_eq!(s1, StatusCode::UNAUTHORIZED);

    let (s2, _, _) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&"0".repeat(64)),
        None,
        None,
    )
    .await;
    assert_eq!(s2, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "./migrations")]
async fn invite_friend_gift_etag_and_claim_flow(db: PgPool) {
    let app = test_app(db);
    let (alice_id, alice_tok) = register_user(&app, "Alice").await;
    let (bob_id, bob_tok) = register_user(&app, "Bob").await;

    // 1. ETag returns 304 when unchanged
    let (s, h, _) = send_json(&app, Method::GET, "/v1/social/state", Some(&bob_tok), None, None).await;
    assert_eq!(s, StatusCode::OK);
    let etag = h.get(header::ETAG).unwrap().to_str().unwrap().to_string();

    let (s304, _, _) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&bob_tok),
        Some(&etag),
        None,
    )
    .await;
    assert_eq!(s304, StatusCode::NOT_MODIFIED);

    // 2. Non-friend cannot send gift
    let (s_forbid, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_forbid, StatusCode::FORBIDDEN);

    // 3. Invite creation, self-redeem rejected, Bob redeems, double-redeem rejected
    let (s_inv, _, inv_body) = send_json(&app, Method::POST, "/v1/friends/invite", Some(&alice_tok), None, None).await;
    assert_eq!(s_inv, StatusCode::CREATED);
    let code = inv_body["invite_code"].as_str().unwrap().to_string();

    let (s_self, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&alice_tok),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_self, StatusCode::BAD_REQUEST);

    let (s_ok, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&bob_tok),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_ok, StatusCode::NO_CONTENT);

    let (s_dup, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&bob_tok),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_dup, StatusCode::CONFLICT);

    // 4. Alice sends gift -> second gift same day rejected -> Bob claims -> streak = 1
    let (s_g1, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_g1, StatusCode::CREATED);

    let (s_g2, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_g2, StatusCode::CONFLICT);

    let (s_claim, _, claim_body) = send_json(&app, Method::POST, "/v1/gifts/claim", Some(&bob_tok), None, None).await;
    assert_eq!(s_claim, StatusCode::OK);
    assert_eq!(claim_body["claimed"].as_array().unwrap().len(), 1);
    assert_eq!(claim_body["claimed"][0]["sender_id"], alice_id);
    assert_eq!(claim_body["claimed"][0]["new_streak"], 1);
    assert_eq!(claim_body["remaining_daily_quota"], 9);

    // 5. Old ETag is now stale -> returns 200 OK
    let (s_fresh, _, _) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&bob_tok),
        Some(&etag),
        None,
    )
    .await;
    assert_eq!(s_fresh, StatusCode::OK);
}
