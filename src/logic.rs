use chrono::NaiveDate;
use rand::Rng;
use uuid::Uuid;

pub const MAX_FRIENDS: i64 = 50;
pub const DAILY_GIFT_SEND_CAP: i64 = 5;
pub const MAX_ACTIVE_INVITES: i64 = 5;
pub const HYPER_FRIEND_DAYS: i32 = 100;
pub const GIFT_STREAK_WINDOW_HOURS: i64 = 24;

const INVITE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789"; // unambiguous Base32
const INVITE_CODE_LEN: usize = 10;

pub fn canonical_pair(a: Uuid, b: Uuid) -> (Uuid, Uuid) {
    if a < b {
        (a, b)
    } else {
        (b, a)
    }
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

pub fn validate_invite_code(raw: &str) -> Result<String, &'static str> {
    let normalized = raw.trim().to_uppercase();
    if normalized.len() != INVITE_CODE_LEN
        || !normalized.bytes().all(|b| INVITE_ALPHABET.contains(&b))
    {
        return Err("invalid invite_code format");
    }
    Ok(normalized)
}

pub fn generate_tag_code() -> String {
    let n: u16 = rand::thread_rng().gen_range(0..10_000);
    format!("{n:04}")
}

pub fn generate_invite_code() -> String {
    let mut rng = rand::thread_rng();
    (0..INVITE_CODE_LEN)
        .map(|_| INVITE_ALPHABET[rng.gen_range(0..INVITE_ALPHABET.len())] as char)
        .collect()
}

pub fn next_streak(
    current_streak: i32,
    last_exchange: Option<NaiveDate>,
    gift_utc_day: NaiveDate,
    today_utc: NaiveDate,
) -> i32 {
    match last_exchange {
        Some(last) if last == today_utc => current_streak.max(1),
        Some(last) if last.succ_opt() == Some(today_utc) => current_streak + 1,
        Some(last)
            if gift_utc_day.succ_opt() == Some(today_utc)
                && last.succ_opt() == Some(gift_utc_day) =>
        {
            current_streak + 1
        }
        _ => 1,
    }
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
    fn invite_code_validation_checks_length_and_alphabet() {
        let code = generate_invite_code();
        assert_eq!(validate_invite_code(&code.to_lowercase()).unwrap(), code);
        assert!(validate_invite_code("SHORT").is_err());
        assert!(validate_invite_code("0000000000").is_err());
        assert!(validate_invite_code("IIIIIIIIII").is_err());
    }

    #[test]
    fn streak_handles_consecutive_same_day_midnight_bridge_and_reset() {
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 26).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 27).unwrap();
        let d3 = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        let d4 = NaiveDate::from_ymd_opt(2026, 12, 29).unwrap();

        assert_eq!(next_streak(0, None, d1, d1), 1);
        assert_eq!(next_streak(5, Some(d1), d1, d1), 5);
        assert_eq!(next_streak(5, Some(d1), d2, d2), 6);
        assert_eq!(next_streak(5, Some(d1), d2, d3), 6);
        assert_eq!(next_streak(5, Some(d1), d3, d3), 1);
        assert_eq!(next_streak(5, Some(d1), d4, d4), 1);
    }
}
