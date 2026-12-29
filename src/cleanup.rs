use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use sqlx::{PgPool, Row};
use tokio::sync::watch;
use uuid::Uuid;

use crate::logic::GIFT_STREAK_WINDOW_HOURS;

/// Periodically expires stale >24h streaks (busting both users' ETags) and prunes old rows.
pub async fn run_maintenance_loop(db: PgPool, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(Duration::from_secs(5 * 60));
    let mut tick_count: u64 = 0;

    loop {
        tokio::select! {
            _ = interval.tick() => {
                if let Err(err) = expire_stale_streaks(&db).await {
                    tracing::error!(error = ?err, "failed to expire stale streaks");
                }
                // Run full table pruning once per hour (every 12th 5-minute tick)
                if tick_count.is_multiple_of(12) {
                    if let Err(err) = prune_old_records(&db).await {
                        tracing::error!(error = ?err, "failed to prune old records");
                    }
                }
                tick_count = tick_count.wrapping_add(1);
            }
            _ = shutdown.changed() => {
                tracing::info!("stopping background maintenance loop");
                break;
            }
        }
    }
}

pub async fn expire_stale_streaks(db: &PgPool) -> Result<usize, sqlx::Error> {
    let now = Utc::now();
    let today = now.date_naive();
    let cutoff = now - ChronoDuration::hours(GIFT_STREAK_WINDOW_HOURS);

    // Process in small batches so maintenance never holds broad locks
    let pairs = sqlx::query(
        "SELECT f.user_a_id, f.user_b_id
         FROM friendships f
         WHERE f.streak_days > 0
           AND (
               EXISTS (
                   SELECT 1 FROM daily_gifts dg
                   WHERE ((dg.sender_id = f.user_a_id AND dg.recipient_id = f.user_b_id)
                       OR (dg.sender_id = f.user_b_id AND dg.recipient_id = f.user_a_id))
                     AND dg.claimed_at IS NULL
                     AND dg.reciprocated_at IS NULL
                     AND dg.streak_broken_processed = FALSE
                     AND dg.created_at < $1
               )
               OR f.last_exchange_utc_day IS NULL
               OR f.last_exchange_utc_day < ($2::date - 2)
               OR (
                   f.last_exchange_utc_day = ($2::date - 2)
                   AND NOT EXISTS (
                       SELECT 1 FROM daily_gifts dg
                       WHERE ((dg.sender_id = f.user_a_id AND dg.recipient_id = f.user_b_id)
                           OR (dg.sender_id = f.user_b_id AND dg.recipient_id = f.user_a_id))
                         AND dg.utc_day = ($2::date - 1)
                         AND dg.created_at >= $1
                   )
               )
           )
         LIMIT 100",
    )
    .bind(cutoff)
    .bind(today)
    .fetch_all(db)
    .await?;

    let mut expired_count = 0;
    for row in pairs {
        let a: Uuid = row.get("user_a_id");
        let b: Uuid = row.get("user_b_id");
        let mut tx = db.begin().await?;

        sqlx::query(
            "SELECT user_id FROM social_users WHERE user_id IN ($1, $2) ORDER BY user_id FOR UPDATE",
        )
        .bind(a)
        .bind(b)
        .fetch_all(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE daily_gifts
             SET streak_broken_processed = TRUE
             WHERE ((sender_id = $1 AND recipient_id = $2)
                 OR (sender_id = $2 AND recipient_id = $1))
               AND claimed_at IS NULL
               AND reciprocated_at IS NULL
               AND streak_broken_processed = FALSE
               AND created_at < $3",
        )
        .bind(a)
        .bind(b)
        .bind(cutoff)
        .execute(&mut *tx)
        .await?;

        let updated = sqlx::query(
            "UPDATE friendships
             SET streak_days = 0, last_exchange_utc_day = NULL
             WHERE user_a_id = $1 AND user_b_id = $2 AND streak_days > 0",
        )
        .bind(a)
        .bind(b)
        .execute(&mut *tx)
        .await?;

        if updated.rows_affected() > 0 {
            sqlx::query(
                "UPDATE social_users
                 SET state_version = state_version + 1
                 WHERE user_id IN ($1, $2)",
            )
            .bind(a)
            .bind(b)
            .execute(&mut *tx)
            .await?;
            expired_count += 1;
        }

        tx.commit().await?;
    }

    Ok(expired_count)
}

pub async fn prune_old_records(db: &PgPool) -> Result<(), sqlx::Error> {
    let invites_deleted =
        sqlx::query("DELETE FROM friend_invites WHERE expires_at < NOW() - INTERVAL '7 days'")
            .execute(db)
            .await?
            .rows_affected();

    let gifts_deleted = sqlx::query(
        "DELETE FROM daily_gifts
         WHERE (claimed_at IS NOT NULL AND claimed_at < NOW() - INTERVAL '30 days')
            OR (created_at < NOW() - INTERVAL '30 days' AND streak_broken_processed = TRUE)",
    )
    .execute(db)
    .await?
    .rows_affected();

    if invites_deleted > 0 || gifts_deleted > 0 {
        tracing::info!(invites_deleted, gifts_deleted, "pruned old social records");
    }
    Ok(())
}
