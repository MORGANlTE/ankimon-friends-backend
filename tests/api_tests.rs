use std::time::Duration;

use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use ankimon_friends_backend::{
    build_router, cleanup,
    logic::canonical_pair,
    rate_limit::RateLimiter,
    stealth::{has_leading_zero_bits, PowStore},
    AppState,
};

fn test_app(db: PgPool) -> axum::Router {
    test_app_with_limits(db, 200, 200, 200)
}

fn test_app_with_limits(
    db: PgPool,
    user_limit: u32,
    ip_limit: u32,
    register_limit: u32,
) -> axum::Router {
    build_router(AppState {
        db,
        token_pepper: "test-pepper-secret".into(),
        user_rate_limiter: RateLimiter::new(user_limit, Duration::from_secs(60), 10_000),
        ip_rate_limiter: RateLimiter::new(ip_limit, Duration::from_secs(60), 10_000),
        register_ip_rate_limiter: RateLimiter::new(
            register_limit,
            Duration::from_secs(3600),
            10_000,
        ),
        trusted_ip_header: Some("X-Test-IP".into()),
        pow_difficulty_bits: 0, // disabled for general flow tests; tested explicitly below
        pow_store: PowStore::new(10_000),
        required_client_header: None,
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
    send_json_from_ip(
        app,
        method,
        uri,
        token,
        if_none_match,
        body,
        "198.51.100.10",
    )
    .await
}

async fn send_json_from_ip(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    if_none_match: Option<&str>,
    body: Option<Value>,
    ip: &str,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("X-Test-IP", ip);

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

async fn befriend(app: &axum::Router, tok_a: &str, tok_b: &str) {
    let (s_inv, _, inv_body) = send_json(
        app,
        Method::POST,
        "/v1/friends/invite",
        Some(tok_a),
        None,
        None,
    )
    .await;
    assert_eq!(s_inv, StatusCode::CREATED);
    let code = inv_body["invite_code"].as_str().unwrap().to_string();

    let (s_ok, _, _) = send_json(
        app,
        Method::POST,
        "/v1/friends/redeem",
        Some(tok_b),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_ok, StatusCode::NO_CONTENT);
}

#[sqlx::test(migrations = "./migrations")]
async fn auth_and_ip_rate_limiting_protect_unauthenticated_endpoints(db: PgPool) {
    let app = test_app_with_limits(db, 100, 100, 2);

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

    // Register limit = 2 per IP
    let (r1, _, _) = send_json_from_ip(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(json!({ "display_name": "User1" })),
        "203.0.113.5",
    )
    .await;
    let (r2, _, _) = send_json_from_ip(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(json!({ "display_name": "User2" })),
        "203.0.113.5",
    )
    .await;
    let (r3, _, _) = send_json_from_ip(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(json!({ "display_name": "User3" })),
        "203.0.113.5",
    )
    .await;
    assert_eq!(r1, StatusCode::CREATED);
    assert_eq!(r2, StatusCode::CREATED);
    assert_eq!(r3, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrations = "./migrations")]
async fn invite_friend_gift_etag_and_claim_flow(db: PgPool) {
    let app = test_app(db);
    let (alice_id, alice_tok) = register_user(&app, "Alice").await;
    let (bob_id, bob_tok) = register_user(&app, "Bob").await;

    // 1. ETag returns 304 when unchanged
    let (s, h, _) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&bob_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let bob_etag = h.get(header::ETAG).unwrap().to_str().unwrap().to_string();

    let (s304, _, _) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&bob_tok),
        Some(&bob_etag),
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
    let (s_inv, _, inv_body) = send_json(
        &app,
        Method::POST,
        "/v1/friends/invite",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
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

    // 4. Alice sends gift -> second gift same day rejected -> Bob claims -> both ETags invalidated
    let (s_g1, _, g1_body) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_g1, StatusCode::CREATED);
    assert_eq!(g1_body["gifts_sent_today"], 1);
    assert_eq!(g1_body["daily_gift_send_cap"], 5);

    let (_, alice_h, _) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    let alice_etag_before_claim = alice_h
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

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

    let (s_claim, _, claim_body) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&bob_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_claim, StatusCode::OK);
    assert_eq!(claim_body["claimed"].as_array().unwrap().len(), 1);
    assert_eq!(claim_body["claimed"][0]["sender_id"], alice_id);
    assert_eq!(claim_body["claimed"][0]["new_streak"], 1);
    assert_eq!(claim_body["claimed"][0]["streak_broken"], false);

    // 5. Alice's ETag was invalidated by Bob claiming, so she immediately sees streak = 1
    let (s_alice, _, alice_state) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&alice_tok),
        Some(&alice_etag_before_claim),
        None,
    )
    .await;
    assert_eq!(s_alice, StatusCode::OK);
    assert_eq!(alice_state["friends"][0]["streak_days"], 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn enforces_daily_five_gift_send_cap_and_allows_unlimited_claims(db: PgPool) {
    let app = test_app(db);
    let (sender_id, sender_tok) = register_user(&app, "Sender").await;

    let mut friends = Vec::new();
    for i in 0..6 {
        let (fid, ftok) = register_user(&app, &format!("Friend{i}")).await;
        befriend(&app, &sender_tok, &ftok).await;
        friends.push((fid, ftok));
    }

    // First 5 sends succeed, 6th is rejected
    for (i, (fid, _)) in friends.iter().enumerate() {
        let (status, _, _) = send_json(
            &app,
            Method::POST,
            "/v1/gifts/send",
            Some(&sender_tok),
            None,
            Some(json!({ "recipient_id": fid })),
        )
        .await;
        if i < 5 {
            assert_eq!(status, StatusCode::CREATED);
        } else {
            assert_eq!(status, StatusCode::CONFLICT);
        }
    }

    // All 6 friends send a gift to Sender -> Sender claims all 6 at once (no claim cap)
    for (_, ftok) in &friends {
        let (status, _, _) = send_json(
            &app,
            Method::POST,
            "/v1/gifts/send",
            Some(ftok),
            None,
            Some(json!({ "recipient_id": sender_id })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let (s_claim, _, claim_body) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&sender_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_claim, StatusCode::OK);
    assert_eq!(claim_body["claimed"].as_array().unwrap().len(), 6);
}

#[sqlx::test(migrations = "./migrations")]
async fn streak_breaks_after_24h_unless_reciprocated(db: PgPool) {
    let app = test_app(db.clone());
    let (alice_id, alice_tok) = register_user(&app, "Alice").await;
    let (bob_id, bob_tok) = register_user(&app, "Bob").await;
    befriend(&app, &alice_tok, &bob_tok).await;

    let a_uuid = Uuid::parse_str(&alice_id).unwrap();
    let b_uuid = Uuid::parse_str(&bob_id).unwrap();
    let (u_a, u_b) = canonical_pair(a_uuid, b_uuid);

    // Seed an active 10-day streak from yesterday
    sqlx::query(
        "UPDATE friendships
         SET streak_days = 10, last_exchange_utc_day = (CURRENT_DATE - 1)
         WHERE user_a_id = $1 AND user_b_id = $2",
    )
    .bind(u_a)
    .bind(u_b)
    .execute(&db)
    .await
    .unwrap();

    // Case A: Alice sends a gift, Bob does NOT open it, but Bob sends a gift back within 24h -> streak advances to 11
    let (s1, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s1, StatusCode::CREATED);

    let (s2, _, send_back_body) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&bob_tok),
        None,
        Some(json!({ "recipient_id": alice_id })),
    )
    .await;
    assert_eq!(s2, StatusCode::CREATED);
    assert_eq!(send_back_body["streak_days"], 11);

    // Even if Alice's original gift ages >24h before Bob opens it, reciprocation saved the streak
    sqlx::query(
        "UPDATE daily_gifts SET created_at = NOW() - INTERVAL '30 hours' WHERE sender_id = $1",
    )
    .bind(a_uuid)
    .execute(&db)
    .await
    .unwrap();

    let (s_claim_saved, _, claim_saved) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&bob_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_claim_saved, StatusCode::OK);
    assert_eq!(claim_saved["claimed"][0]["new_streak"], 11);
    assert_eq!(claim_saved["claimed"][0]["streak_broken"], false);

    // Case B: Bob's gift to Alice ages >24h WITHOUT Alice opening or reciprocating -> streak breaks to 0
    sqlx::query(
        "UPDATE daily_gifts
         SET created_at = NOW() - INTERVAL '25 hours', reciprocated_at = NULL
         WHERE sender_id = $1",
    )
    .bind(b_uuid)
    .execute(&db)
    .await
    .unwrap();

    // Live state immediately reports streak = 0 even before Alice claims
    let (_, _, state_before) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(state_before["friends"][0]["streak_days"], 0);

    // Background maintenance also zeroes it in DB cleanly
    let expired = cleanup::expire_stale_streaks(&db).await.unwrap();
    assert_eq!(expired, 1);

    let (s_claim_late, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_claim_late, StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
async fn unfriend_and_hyper_friend_unlock_work_cleanly(db: PgPool) {
    let app = test_app(db.clone());
    let (alice_id, alice_tok) = register_user(&app, "Alice").await;
    let (bob_id, bob_tok) = register_user(&app, "Bob").await;
    befriend(&app, &alice_tok, &bob_tok).await;

    let a_uuid = Uuid::parse_str(&alice_id).unwrap();
    let b_uuid = Uuid::parse_str(&bob_id).unwrap();
    let (u_a, u_b) = canonical_pair(a_uuid, b_uuid);

    // Seed streak at 99 from yesterday
    sqlx::query(
        "UPDATE friendships
         SET streak_days = 99, last_exchange_utc_day = (CURRENT_DATE - 1)
         WHERE user_a_id = $1 AND user_b_id = $2",
    )
    .bind(u_a)
    .bind(u_b)
    .execute(&db)
    .await
    .unwrap();

    // Alice sends, Bob claims -> streak hits 100 -> both unlock hyper friend reward
    let (s_send, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_send, StatusCode::CREATED);

    let (_, _, claim_body) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&bob_tok),
        None,
        None,
    )
    .await;
    assert_eq!(claim_body["claimed"][0]["new_streak"], 100);
    assert_eq!(claim_body["claimed"][0]["hyper_unlocked"], true);

    // Both can claim hyper reward once; second claim returns empty
    for tok in [&alice_tok, &bob_tok] {
        let (s_h1, _, h1) =
            send_json(&app, Method::POST, "/v1/hyper/claim", Some(tok), None, None).await;
        assert_eq!(s_h1, StatusCode::OK);
        assert_eq!(h1["rewards"].as_array().unwrap().len(), 1);

        let (s_h2, _, h2) =
            send_json(&app, Method::POST, "/v1/hyper/claim", Some(tok), None, None).await;
        assert_eq!(s_h2, StatusCode::OK);
        assert_eq!(h2["rewards"].as_array().unwrap().len(), 0);
    }

    // Bob sends a gift, then Alice unfriends Bob before claiming -> claim still succeeds without 500
    let (s_g, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&bob_tok),
        None,
        Some(json!({ "recipient_id": alice_id })),
    )
    .await;
    assert_eq!(s_g, StatusCode::CREATED);

    let (s_del, _, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/v1/friends/{bob_id}"),
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_del, StatusCode::NO_CONTENT);

    let (s_claim_after, _, claim_after) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_claim_after, StatusCode::OK);
    assert_eq!(claim_after["claimed"].as_array().unwrap().len(), 1);
}

fn solve_pow(challenge: &str, bits: u8) -> String {
    for n in 0u64.. {
        let nonce = n.to_string();
        let digest = Sha256::digest(format!("{challenge}:{nonce}").as_bytes());
        if has_leading_zero_bits(&digest, bits) {
            return nonce;
        }
    }
    unreachable!()
}

#[sqlx::test(migrations = "./migrations")]
async fn stealth_client_header_and_unknown_routes_return_bare_404(db: PgPool) {
    let app = build_router(AppState {
        db,
        token_pepper: "test-pepper-secret".into(),
        user_rate_limiter: RateLimiter::new(100, Duration::from_secs(60), 10_000),
        ip_rate_limiter: RateLimiter::new(100, Duration::from_secs(60), 10_000),
        register_ip_rate_limiter: RateLimiter::new(100, Duration::from_secs(3600), 10_000),
        trusted_ip_header: Some("X-Test-IP".into()),
        pow_difficulty_bits: 0,
        pow_store: PowStore::new(10_000),
        required_client_header: Some("ankimon-secret-v1".into()),
    });

    // Missing header on valid route -> silent 404 (not 401/403)
    let (s_missing, _, body_missing) =
        send_json(&app, Method::GET, "/v1/auth/challenge", None, None, None).await;
    assert_eq!(s_missing, StatusCode::NOT_FOUND);
    assert_eq!(body_missing, Value::Null);

    // Unknown root path -> silent 404
    let (s_root, _, _) = send_json(&app, Method::GET, "/", None, None, None).await;
    assert_eq!(s_root, StatusCode::NOT_FOUND);

    // Correct header -> 200 OK
    let req = Request::builder()
        .method(Method::GET)
        .uri("/v1/auth/challenge")
        .header("X-Test-IP", "198.51.100.10")
        .header("X-Ankimon-Client", "ankimon-secret-v1")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
async fn registration_enforces_proof_of_work_and_blocks_replay(db: PgPool) {
    let app = build_router(AppState {
        db,
        token_pepper: "test-pepper-secret".into(),
        user_rate_limiter: RateLimiter::new(100, Duration::from_secs(60), 10_000),
        ip_rate_limiter: RateLimiter::new(100, Duration::from_secs(60), 10_000),
        register_ip_rate_limiter: RateLimiter::new(100, Duration::from_secs(3600), 10_000),
        trusted_ip_header: Some("X-Test-IP".into()),
        pow_difficulty_bits: 10,
        pow_store: PowStore::new(10_000),
        required_client_header: None,
    });

    // Missing PoW rejected
    let (s_no_pow, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(json!({ "display_name": "BotUser" })),
    )
    .await;
    assert_eq!(s_no_pow, StatusCode::BAD_REQUEST);

    // Fetch challenge and solve it
    let (s_ch, _, ch_body) =
        send_json(&app, Method::GET, "/v1/auth/challenge", None, None, None).await;
    assert_eq!(s_ch, StatusCode::OK);
    let challenge = ch_body["challenge"].as_str().unwrap().to_string();
    let nonce = solve_pow(&challenge, 10);

    let payload = json!({
        "display_name": "RealTrainer",
        "pow_challenge": challenge,
        "pow_nonce": nonce,
    });

    // First registration with solved PoW succeeds
    let (s_ok, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(payload.clone()),
    )
    .await;
    assert_eq!(s_ok, StatusCode::CREATED);

    // Replaying the exact same solved PoW fails
    let (s_replay, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(payload),
    )
    .await;
    assert_eq!(s_replay, StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = "./migrations")]
async fn concurrent_invite_redeem_and_gift_claim_are_serialized(db: PgPool) {
    let app = test_app(db);
    let (_, alice_tok) = register_user(&app, "Alice").await;
    let (bob_id, bob_tok) = register_user(&app, "Bob").await;
    let (_, charlie_tok) = register_user(&app, "Charlie").await;

    let (_, _, inv_body) = send_json(
        &app,
        Method::POST,
        "/v1/friends/invite",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    let code = inv_body["invite_code"].as_str().unwrap().to_string();

    // Race Bob and Charlie redeeming the exact same invite simultaneously
    let ((s_bob, _, _), (s_charlie, _, _)) = tokio::join!(
        send_json(
            &app,
            Method::POST,
            "/v1/friends/redeem",
            Some(&bob_tok),
            None,
            Some(json!({ "invite_code": code })),
        ),
        send_json(
            &app,
            Method::POST,
            "/v1/friends/redeem",
            Some(&charlie_tok),
            None,
            Some(json!({ "invite_code": code })),
        ),
    );

    let mut statuses = [s_bob, s_charlie];
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(statuses, [StatusCode::NO_CONTENT, StatusCode::CONFLICT]);

    // Ensure Alice and Bob are friends for the concurrent claim test
    if s_bob != StatusCode::NO_CONTENT {
        befriend(&app, &alice_tok, &bob_tok).await;
    }

    let (s_send, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_send, StatusCode::CREATED);

    // Race two claim_all calls for Bob simultaneously -> gift must only be claimed once total
    let ((sc1, _, b1), (sc2, _, b2)) = tokio::join!(
        send_json(
            &app,
            Method::POST,
            "/v1/gifts/claim",
            Some(&bob_tok),
            None,
            None
        ),
        send_json(
            &app,
            Method::POST,
            "/v1/gifts/claim",
            Some(&bob_tok),
            None,
            None
        ),
    );
    assert_eq!(sc1, StatusCode::OK);
    assert_eq!(sc2, StatusCode::OK);
    let total_claimed =
        b1["claimed"].as_array().unwrap().len() + b2["claimed"].as_array().unwrap().len();
    assert_eq!(total_claimed, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn enforces_50_friend_cap_and_allows_adding_after_unfriend(db: PgPool) {
    let app = test_app(db.clone());
    let (alice_id, alice_tok) = register_user(&app, "Alice").await;
    let (_, extra_tok) = register_user(&app, "Friend51").await;
    let alice_uuid = Uuid::parse_str(&alice_id).unwrap();

    // Seed 50 existing friends directly in SQL to keep test execution fast
    let seeded_friend: Uuid = sqlx::query_scalar(
        "WITH inserted_users AS (
             INSERT INTO social_users (user_id, token_hash, display_name, tag_code)
             SELECT gen_random_uuid(),
                    decode(md5('seed-' || i::text), 'hex'),
                    'SeedFriend' || i::text,
                    lpad(i::text, 4, '0')
             FROM generate_series(1, 50) AS i
             RETURNING user_id
         ),
         inserted_links AS (
             INSERT INTO friendships (user_a_id, user_b_id)
             SELECT LEAST($1, user_id), GREATEST($1, user_id)
             FROM inserted_users
             RETURNING user_a_id, user_b_id
         )
         SELECT user_id FROM inserted_users LIMIT 1",
    )
    .bind(alice_uuid)
    .fetch_one(&db)
    .await
    .unwrap();

    // 51st friend rejected with 409
    let (_, _, inv) = send_json(
        &app,
        Method::POST,
        "/v1/friends/invite",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    let code = inv["invite_code"].as_str().unwrap().to_string();

    let (s_full, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&extra_tok),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_full, StatusCode::CONFLICT);

    // Unfriend one -> same invite now succeeds
    let (s_del, _, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/v1/friends/{seeded_friend}"),
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_del, StatusCode::NO_CONTENT);

    let (s_ok, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&extra_tok),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_ok, StatusCode::NO_CONTENT);
}
