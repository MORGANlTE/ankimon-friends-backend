-- ============================================================================
-- Ankimon Social API — Initial Schema (PostgreSQL)
-- ============================================================================

-- 1. Trainer-Profiles (Zero-PII: no emails, no cleartext tokens)
CREATE TABLE social_users (
    user_id        UUID PRIMARY KEY,
    token_hash     BYTEA NOT NULL UNIQUE,           -- SHA-256(pepper || ":" || raw_bearer_token)
    display_name   VARCHAR(24) NOT NULL,
    tag_code       CHAR(4) NOT NULL,
    state_version  BIGINT NOT NULL DEFAULT 1,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_seen_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT uq_social_users_name_tag UNIQUE (display_name, tag_code),
    CONSTRAINT chk_display_name_len CHECK (char_length(trim(display_name)) >= 2),
    CONSTRAINT chk_tag_code_format  CHECK (tag_code ~ '^[0-9]{4}$')
);

-- 2. Friend Invites (prevents user enumeration)
CREATE TABLE friend_invites (
    invite_code    VARCHAR(16) PRIMARY KEY,
    creator_id     UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    expires_at     TIMESTAMPTZ NOT NULL,
    redeemed_by_id UUID REFERENCES social_users(user_id) ON DELETE SET NULL,
    redeemed_at    TIMESTAMPTZ,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT chk_invite_not_self CHECK (redeemed_by_id IS NULL OR redeemed_by_id <> creator_id)
);

CREATE INDEX idx_friend_invites_active_creator
    ON friend_invites (creator_id, expires_at)
    WHERE redeemed_by_id IS NULL;

CREATE INDEX idx_friend_invites_expires
    ON friend_invites (expires_at);

-- 3. Friendships + Gift Streak + Hyper-Friend Status
--    Canonical order (user_a_id < user_b_id) prevents duplicate pairs.
CREATE TABLE friendships (
    user_a_id             UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    user_b_id             UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    streak_days           INTEGER NOT NULL DEFAULT 0,
    last_exchange_utc_day DATE,
    hyper_unlocked_at     TIMESTAMPTZ,              -- set once streak_days >= 100
    created_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    PRIMARY KEY (user_a_id, user_b_id),
    CONSTRAINT chk_friendship_order CHECK (user_a_id < user_b_id),
    CONSTRAINT chk_streak_non_neg   CHECK (streak_days >= 0)
);

CREATE INDEX idx_friendships_user_b ON friendships (user_b_id);
CREATE INDEX idx_friendships_active_streak
    ON friendships (last_exchange_utc_day)
    WHERE streak_days > 0;

-- 4. Daily Gifts (max 1 per sender->recipient per UTC day; max 5 sent per UTC day enforced in API)
CREATE TABLE daily_gifts (
    gift_id                 UUID PRIMARY KEY,
    sender_id               UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    recipient_id            UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    utc_day                 DATE NOT NULL,
    reward_payload          JSONB NOT NULL DEFAULT '{}'::jsonb, -- client-resolved for now
    claimed_at              TIMESTAMPTZ,
    reciprocated_at         TIMESTAMPTZ,                        -- set if recipient sends back within 24h
    streak_broken_processed BOOLEAN NOT NULL DEFAULT FALSE,     -- prevents an old expired gift from breaking future streaks
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT uq_daily_gifts_once_per_day UNIQUE (sender_id, recipient_id, utc_day),
    CONSTRAINT chk_gift_not_self           CHECK (sender_id <> recipient_id)
);

-- Fast inbox lookup for unclaimed gifts
CREATE INDEX idx_daily_gifts_unclaimed
    ON daily_gifts (recipient_id, created_at)
    WHERE claimed_at IS NULL;

-- Fast enforcement of max 5 gifts sent per UTC day
CREATE INDEX idx_daily_gifts_sender_day
    ON daily_gifts (sender_id, utc_day);

-- Fast 24h reciprocity and expiry checks between a pair
CREATE INDEX idx_daily_gifts_pair_unreciprocated
    ON daily_gifts (sender_id, recipient_id, created_at)
    WHERE reciprocated_at IS NULL AND streak_broken_processed = FALSE;

-- Fast background cleanup of expired unclaimed / old claimed gifts
CREATE INDEX idx_daily_gifts_unprocessed_expiry
    ON daily_gifts (created_at)
    WHERE claimed_at IS NULL AND reciprocated_at IS NULL AND streak_broken_processed = FALSE;

CREATE INDEX idx_daily_gifts_claimed_cleanup
    ON daily_gifts (claimed_at)
    WHERE claimed_at IS NOT NULL;

-- 5. Hyper-Friend Rewards (claimable once per user per friendship)
CREATE TABLE hyper_friend_rewards (
    user_a_id      UUID NOT NULL,
    user_b_id      UUID NOT NULL,
    recipient_id   UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    reward_payload JSONB NOT NULL DEFAULT '{}'::jsonb, -- client-resolved for now
    claimed_at     TIMESTAMPTZ,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    PRIMARY KEY (user_a_id, user_b_id, recipient_id),
    CONSTRAINT fk_hyper_friendship
        FOREIGN KEY (user_a_id, user_b_id)
        REFERENCES friendships (user_a_id, user_b_id) ON DELETE CASCADE,
    CONSTRAINT chk_hyper_recipient_member
        CHECK (recipient_id = user_a_id OR recipient_id = user_b_id)
);

CREATE INDEX idx_hyper_rewards_unclaimed
    ON hyper_friend_rewards (recipient_id)
    WHERE claimed_at IS NULL;
