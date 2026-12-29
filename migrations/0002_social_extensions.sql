-- ============================================================================
-- Ankimon Social API — Profile Metadata, Cumulative Tiers, Lucky Friends,
--                      and Durable Unclaimed Rewards
-- ============================================================================

-- 1. Trainer profile showcase (buddy Pokemon, latest catch, trainer sprite)
ALTER TABLE social_users
    ADD COLUMN IF NOT EXISTS trainer_sprite VARCHAR(48),
    ADD COLUMN IF NOT EXISTS buddy_pokemon  JSONB,
    ADD COLUMN IF NOT EXISTS latest_catch   JSONB;

-- 2. Lucky-Friend status on friendships (eligible once Hyper-Friend is unlocked)
ALTER TABLE friendships
    ADD COLUMN IF NOT EXISTS lucky_unlocked_at TIMESTAMPTZ;

-- 3. Do NOT cascade-delete earned Hyper-Friend rewards when unfriending;
--    claimed rewards are pruned cleanly by background maintenance instead.
ALTER TABLE hyper_friend_rewards
    DROP CONSTRAINT IF EXISTS fk_hyper_friendship;

CREATE INDEX IF NOT EXISTS idx_hyper_rewards_claimed_cleanup
    ON hyper_friend_rewards (claimed_at)
    WHERE claimed_at IS NOT NULL;

-- 4. Lucky-Friend rewards (repeatable per Hyper-Friend pair, survive unfriending)
CREATE TABLE IF NOT EXISTS lucky_friend_rewards (
    reward_id      UUID PRIMARY KEY,
    user_a_id      UUID NOT NULL,
    user_b_id      UUID NOT NULL,
    recipient_id   UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    partner_id     UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    reward_payload JSONB NOT NULL,
    claimed_at     TIMESTAMPTZ,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT chk_lucky_recipient_member
        CHECK (recipient_id = user_a_id OR recipient_id = user_b_id),
    CONSTRAINT chk_lucky_partner_diff
        CHECK (partner_id <> recipient_id)
);

CREATE INDEX IF NOT EXISTS idx_lucky_rewards_unclaimed
    ON lucky_friend_rewards (recipient_id)
    WHERE claimed_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_lucky_rewards_pair_unclaimed
    ON lucky_friend_rewards (user_a_id, user_b_id)
    WHERE claimed_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_lucky_rewards_claimed_cleanup
    ON lucky_friend_rewards (claimed_at)
    WHERE claimed_at IS NOT NULL;
