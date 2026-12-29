use std::time::Duration;

use sqlx::PgPool;
use tokio::sync::watch;

const PRUNE_BATCH_SIZE: i64 = 500;
const MAX_BATCHES_PER_TICK: usize = 50;

/// Periodically prunes expired invites, aged daily gifts, and already-claimed
/// Hyper/Lucky rewards in small batches so Postgres never holds long table locks.
pub async fn run_maintenance_loop(db: PgPool, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(Duration::from_secs(60 * 60));

    loop {
        tokio::select! {
            _ = interval.tick() => {
                if let Err(err) = prune_old_records(&db).await {
                    tracing::error!(error = ?err, "failed to prune old records");
                }
            }
            _ = shutdown.changed() => {
                tracing::info!("stopping background maintenance loop");
                break;
            }
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PruneStats {
    pub invites_deleted: u64,
    pub gifts_deleted: u64,
    pub hyper_rewards_deleted: u64,
    pub lucky_rewards_deleted: u64,
}

async fn delete_in_batches(db: &PgPool, sql: &str) -> Result<u64, sqlx::Error> {
    let mut total = 0u64;
    for _ in 0..MAX_BATCHES_PER_TICK {
        let deleted = sqlx::query(sql)
            .bind(PRUNE_BATCH_SIZE)
            .execute(db)
            .await?
            .rows_affected();
        total += deleted;
        if (deleted as i64) < PRUNE_BATCH_SIZE {
            break;
        }
    }
    Ok(total)
}

/// Prunes old records in bounded batches until caught up (up to `MAX_BATCHES_PER_TICK`).
/// Never deletes unclaimed Hyper-Friend or Lucky-Friend rewards.
pub async fn prune_old_records(db: &PgPool) -> Result<PruneStats, sqlx::Error> {
    let invites_deleted = delete_in_batches(
        db,
        "DELETE FROM friend_invites
         WHERE ctid IN (
             SELECT ctid FROM friend_invites
             WHERE expires_at < NOW() - INTERVAL '7 days'
             LIMIT $1
         )",
    )
    .await?;

    let gifts_deleted = delete_in_batches(
        db,
        "DELETE FROM daily_gifts
         WHERE ctid IN (
             SELECT ctid FROM daily_gifts
             WHERE (claimed_at IS NOT NULL AND claimed_at < NOW() - INTERVAL '30 days')
                OR created_at < NOW() - INTERVAL '30 days'
             LIMIT $1
         )",
    )
    .await?;

    let hyper_rewards_deleted = delete_in_batches(
        db,
        "DELETE FROM hyper_friend_rewards
         WHERE ctid IN (
             SELECT ctid FROM hyper_friend_rewards
             WHERE claimed_at IS NOT NULL AND claimed_at < NOW() - INTERVAL '30 days'
             LIMIT $1
         )",
    )
    .await?;

    let lucky_rewards_deleted = delete_in_batches(
        db,
        "DELETE FROM lucky_friend_rewards
         WHERE ctid IN (
             SELECT ctid FROM lucky_friend_rewards
             WHERE claimed_at IS NOT NULL AND claimed_at < NOW() - INTERVAL '30 days'
             LIMIT $1
         )",
    )
    .await?;

    let stats = PruneStats {
        invites_deleted,
        gifts_deleted,
        hyper_rewards_deleted,
        lucky_rewards_deleted,
    };

    if stats.invites_deleted > 0
        || stats.gifts_deleted > 0
        || stats.hyper_rewards_deleted > 0
        || stats.lucky_rewards_deleted > 0
    {
        tracing::info!(?stats, "pruned old social records");
    }

    Ok(stats)
}
