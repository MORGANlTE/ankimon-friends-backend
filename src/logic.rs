use chrono::NaiveDate;
use rand::Rng;
use serde_json::{json, Value};
use uuid::Uuid;

pub const MAX_FRIENDS: i64 = 50;
pub const DAILY_GIFT_CLAIM_CAP: i64 = 5;
pub const HYPER_FRIEND_DAYS: i32 = 100;

pub fn canonical_pair(a: Uuid, b: Uuid) -> (Uuid, Uuid) {
    if a < b { (a, b) } else { (b, a) }
}

pub fn validate_display_name(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if !(2..=24).contains(&len) {
        return Err("display_name must be 2..=24 characters");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' '))
    {
        return Err("display_name contains invalid characters");
    }
    Ok(trimmed.to_string())
}

pub fn generate_tag_code() -> String {
    let n: u16 = rand::thread_rng().gen_range(0..10_000);
    format!("{n:04}")
}

pub fn generate_invite_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789"; // unambiguous Base32
    let mut rng = rand::thread_rng();
    (0..10)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

/// Computes the next streak value when a gift is claimed on `today_utc`.
pub fn next_streak(current_streak: i32, last_exchange: Option<NaiveDate>, today_utc: NaiveDate) -> i32 {
    match last_exchange {
        Some(last) if last == today_utc => current_streak.max(1),
        Some(last) if last.succ_opt() == Some(today_utc) => current_streak + 1,
        _ => 1,
    }
}

pub fn roll_daily_gift_reward() -> Value {
    let roll: u8 = rand::thread_rng().gen_range(0..100);
    match roll {
        0..=44 => json!({ "type": "item", "item_id": "poke-ball", "qty": 2 }),
        45..=74 => json!({ "type": "item", "item_id": "potion", "qty": 2 }),
        75..=89 => json!({ "type": "xp", "amount": 150 }),
        _ => json!({ "type": "pokedollars", "amount": 250 }),
    }
}

pub fn roll_hyper_friend_reward() -> Value {
    const LEGENDARY_POOL: &[u16] = &[144, 145, 146, 150, 243, 244, 245, 249, 250];
    let idx = rand::thread_rng().gen_range(0..LEGENDARY_POOL.len());
    json!({
        "type": "legendary_encounter",
        "species_id": LEGENDARY_POOL[idx]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_pair_orders_deterministically() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        assert_eq!(canonical_pair(a, b), (a, b));
        assert_eq!(canonical_pair(b, a), (a, b));
    }

    #[test]
    fn display_name_validation_rejects_bad_input() {
        assert!(validate_display_name("a").is_err());
        assert!(validate_display_name("   ").is_err());
        assert!(validate_display_name("liwoe<script>").is_err());
        assert_eq!(validate_display_name("  liwoe_01  ").unwrap(), "liwoe_01");
    }

    #[test]
    fn streak_handles_consecutive_same_day_and_reset() {
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 26).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 27).unwrap();
        let d4 = NaiveDate::from_ymd_opt(2026, 12, 29).unwrap();

        assert_eq!(next_streak(0, None, d1), 1);
        assert_eq!(next_streak(5, Some(d1), d1), 5); // idempotent same day
        assert_eq!(next_streak(5, Some(d1), d2), 6); // consecutive day
        assert_eq!(next_streak(5, Some(d1), d4), 1); // missed a day -> reset
    }
}
