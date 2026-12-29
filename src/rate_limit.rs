use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::HeaderMap,
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::{error::AppError, AppState};

#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<Mutex<HashMap<String, (u32, Instant)>>>,
    max_requests: u32,
    window: Duration,
    max_entries: usize,
}

impl RateLimiter {
    pub fn new(max_requests: u32, window: Duration, max_entries: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            max_requests,
            window,
            max_entries: max_entries.max(1),
        }
    }

    pub fn check(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        if let Some(entry) = map.get_mut(key) {
            if now.duration_since(entry.1) >= self.window {
                *entry = (1, now);
                return true;
            }
            if entry.0 < self.max_requests {
                entry.0 += 1;
                return true;
            }
            return false;
        }

        // Keep memory strictly bounded without ever locking out legitimate new keys:
        // prune expired windows first, then evict the oldest entries if still at capacity.
        if map.len() >= self.max_entries {
            map.retain(|_, (_, start)| now.duration_since(*start) < self.window);
            if map.len() >= self.max_entries {
                let evict_count = (self.max_entries / 10).max(1);
                let mut oldest: Vec<(String, Instant)> = map
                    .iter()
                    .map(|(k, (_, start))| (k.clone(), *start))
                    .collect();
                oldest.sort_by_key(|(_, start)| *start);
                for (old_key, _) in oldest.into_iter().take(evict_count) {
                    map.remove(&old_key);
                }
            }
        }

        map.insert(key.to_string(), (1, now));
        true
    }
}

pub fn extract_client_ip(
    headers: &HeaderMap,
    connect_info: Option<ConnectInfo<SocketAddr>>,
    trusted_header: Option<&str>,
) -> String {
    if let Some(header_name) = trusted_header {
        if let Some(val) = headers.get(header_name).and_then(|v| v.to_str().ok()) {
            // Take the leftmost IP if a comma-separated header (e.g. X-Forwarded-For) is configured
            if let Some(ip) = val
                .split(',')
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return ip.to_string();
            }
        }
    }

    connect_info
        .map(|ci| ci.0.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Runs before authentication on all `/v1/*` routes so invalid tokens cannot hammer Postgres.
pub async fn global_ip_rate_limit(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let connect_info = req.extensions().get::<ConnectInfo<SocketAddr>>().copied();
    let ip = extract_client_ip(
        req.headers(),
        connect_info,
        state.trusted_ip_header.as_deref(),
    );
    if !state.ip_rate_limiter.check(&ip) {
        return AppError::TooManyRequests.into_response();
    }
    next.run(req).await
}

/// Strict per-IP rate limit specifically for unauthenticated `POST /v1/auth/register`.
pub async fn register_ip_rate_limit(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let connect_info = req.extensions().get::<ConnectInfo<SocketAddr>>().copied();
    let ip = extract_client_ip(
        req.headers(),
        connect_info,
        state.trusted_ip_header.as_deref(),
    );
    if !state.register_ip_rate_limiter.check(&ip) {
        return AppError::TooManyRequests.into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_limit_and_resets_after_window() {
        let rl = RateLimiter::new(2, Duration::from_millis(20), 100);
        assert!(rl.check("user-1"));
        assert!(rl.check("user-1"));
        assert!(!rl.check("user-1"));
        assert!(rl.check("user-2"));
        std::thread::sleep(Duration::from_millis(25));
        assert!(rl.check("user-1"));
    }

    #[test]
    fn evicts_oldest_entries_without_locking_out_new_users() {
        let rl = RateLimiter::new(2, Duration::from_secs(60), 2);
        assert!(rl.check("ip-1"));
        assert!(rl.check("ip-2"));
        // New legitimate user is accepted by evicting oldest key while memory stays bounded
        assert!(rl.check("ip-3"));
        assert!(rl.check("ip-3"));
        // And ip-3 is still strictly rate-limited after hitting its own quota
        assert!(!rl.check("ip-3"));
    }
}
