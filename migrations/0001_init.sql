-- ============================================================================
-- Ankimon Social API — Initial Schema (PostgreSQL)
-- ============================================================================

-- 1. Trainer-Profiles (Zero-PII: keine emails, keine clear-data)
CREATE TABLE social_users (
    user_id        UUID PRIMARY KEY,
    token_hash     BYTEA NOT NULL UNIQUE,           -- SHA-256(pepper || raw_bearer_token)
    display_name   VARCHAR(24) NOT NULL,            -- z. B. "liwoe"
    tag_code       CHAR(4) NOT NULL,                -- z. B. "0420" -> eindeutig als liwoe#0420
    state_version  BIGINT NOT NULL DEFAULT 1,       -- wird bei jeder Änderung erhöht -> perfekter ETag!
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_seen_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT uq_social_users_name_tag UNIQUE (display_name, tag_code),
    CONSTRAINT chk_display_name_len CHECK (char_length(trim(display_name)) >= 2),
    CONSTRAINT chk_tag_code_format  CHECK (tag_code ~ '^[0-9]{4}$')
);

-- 2. Einladungs-Codes (verhindert User-Enumeration)
CREATE TABLE friend_invites (
    invite_code    VARCHAR(16) PRIMARY KEY,         -- kryptografisch zufällig (z. B. Base32)
    creator_id     UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    expires_at     TIMESTAMPTZ NOT NULL,
    redeemed_by_id UUID REFERENCES social_users(user_id) ON DELETE SET NULL,
    redeemed_at    TIMESTAMPTZ,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT chk_invite_not_self CHECK (redeemed_by_id IS NULL OR redeemed_by_id <> creator_id)
);

CREATE INDEX idx_friend_invites_creator ON friend_invites (creator_id, expires_at);

-- 3. Freundschaften + Gift-Streak + Hyper-Friend-Status
--    Kanonische Ordnung (user_a_id < user_b_id) verhindert doppelte Paare (A,B) und (B,A).
CREATE TABLE friendships (
    user_a_id             UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    user_b_id             UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    streak_days           INTEGER NOT NULL DEFAULT 0,
    last_exchange_utc_day DATE,                     -- UTC-Datum des letzten erfolgreichen Austauschs
    hyper_unlocked_at     TIMESTAMPTZ,              -- gesetzt, sobald streak_days >= 30 erreicht
    created_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    PRIMARY KEY (user_a_id, user_b_id),
    CONSTRAINT chk_friendship_order  CHECK (user_a_id < user_b_id),
    CONSTRAINT chk_streak_non_neg    CHECK (streak_days >= 0)
);

-- Schnelle Abfrage "Alle Freunde von User X" in beide Richtungen
CREATE INDEX idx_friendships_user_b ON friendships (user_b_id);

-- 4. Tägliche Geschenke (idempotent pro Sender, Empfänger und UTC-Tag)
CREATE TABLE daily_gifts (
    gift_id        UUID PRIMARY KEY,
    sender_id      UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    recipient_id   UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    utc_day        DATE NOT NULL,                   -- verhindert >1 Geschenk pro Freund & Tag
    reward_payload JSONB NOT NULL,                  -- serverseitig gewürfelt (Items / XP / Cash)
    claimed_at     TIMESTAMPTZ,                     -- NULL = noch nicht abgeholt
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT uq_daily_gifts_once_per_day UNIQUE (sender_id, recipient_id, utc_day),
    CONSTRAINT chk_gift_not_self           CHECK (sender_id <> recipient_id)
);

-- Partial Index: extrem schnell für "alle offenen Geschenke eines Users"
CREATE INDEX idx_daily_gifts_unclaimed
    ON daily_gifts (recipient_id, created_at)
    WHERE claimed_at IS NULL;

-- Index für das serverseitige Tages-Cap (z. B. max. 10 abgeholte Geschenke pro UTC-Tag)
CREATE INDEX idx_daily_gifts_claimed_day
    ON daily_gifts (recipient_id, utc_day)
    WHERE claimed_at IS NOT NULL;

-- 5. Hyper-Friend-Belohnungen (1x pro User und Freundschaft einlösbar)
CREATE TABLE hyper_friend_rewards (
    user_a_id      UUID NOT NULL,
    user_b_id      UUID NOT NULL,
    recipient_id   UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    reward_payload JSONB NOT NULL,                  -- z. B. {"type": "legendary_encounter", "species_id": ...}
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
