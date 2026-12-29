use chrono::{Duration, NaiveDate};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

pub const MAX_FRIENDS: i64 = 50;
pub const DAILY_GIFT_SEND_CAP: i64 = 5;
pub const MAX_ACTIVE_INVITES: i64 = 5;

pub const GOOD_FRIEND_DAYS: i32 = 1;
pub const GREAT_FRIEND_DAYS: i32 = 7;
pub const ULTRA_FRIEND_DAYS: i32 = 30;
pub const HYPER_FRIEND_DAYS: i32 = 100;

/// Default Lucky-Friend trigger chance on the first daily exchange between Hyper Friends
/// (500 basis points = 5.00%). Configurable via `LUCKY_CHANCE_BPS`.
pub const DEFAULT_LUCKY_CHANCE_BPS: u16 = 500;

const INVITE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789"; // unambiguous Base32
const INVITE_CODE_LEN: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuddyPokemon {
    pub species_id: u32,
    pub name: String,
    #[serde(default)]
    pub shiny: bool,
    pub level: u16,
}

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

pub fn validate_trainer_sprite(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if !(1..=48).contains(&len) {
        return Err("trainer_sprite must be 1..=48 characters");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    {
        return Err("trainer_sprite contains invalid characters");
    }
    Ok(trimmed.to_string())
}

fn validate_pokemon_name(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if !(1..=32).contains(&len) {
        return Err("pokemon name must be 1..=32 characters");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '\'' | '♀' | '♂'))
    {
        return Err("pokemon name contains invalid characters");
    }
    Ok(trimmed.to_string())
}

pub fn validate_buddy_pokemon(mut buddy: BuddyPokemon) -> Result<BuddyPokemon, &'static str> {
    if buddy.species_id == 0 || buddy.species_id > 30_000 {
        return Err("buddy_pokemon.species_id out of range");
    }
    if buddy.level == 0 || buddy.level > 100 {
        return Err("buddy_pokemon.level must be 1..=100");
    }
    buddy.name = validate_pokemon_name(&buddy.name)?;
    Ok(buddy)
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

/// Cumulative friendship progression: advances at most +1 per UTC day and never resets
/// when a day is missed.
pub fn advance_friendship_days(
    current_days: i32,
    last_exchange: Option<NaiveDate>,
    today_utc: NaiveDate,
) -> (i32, bool) {
    match last_exchange {
        Some(last) if last >= today_utc => (current_days.max(1), false),
        _ => (current_days + 1, true),
    }
}

/// Snapchat-style consecutive daily flame streak: grows +1 on consecutive UTC exchange
/// days and resets to 1 after a missed day (independent of cumulative friendship tiers).
pub fn advance_flame_days(
    current_flames: i32,
    last_exchange: Option<NaiveDate>,
    today_utc: NaiveDate,
) -> i32 {
    match last_exchange {
        Some(last) if last >= today_utc => current_flames.max(1),
        Some(last) if last + Duration::days(1) == today_utc => current_flames.max(0) + 1,
        _ => 1,
    }
}

/// Computes the live flame count and whether the flame is at risk of expiring at UTC midnight
/// (`flame_at_risk = true` when the pair exchanged yesterday but not yet today).
pub fn effective_flame_days(
    stored_flames: i32,
    last_exchange: Option<NaiveDate>,
    today_utc: NaiveDate,
) -> (i32, bool) {
    if stored_flames <= 0 {
        return (0, false);
    }
    match last_exchange {
        Some(last) if last >= today_utc => (stored_flames, false),
        Some(last) if last + Duration::days(1) == today_utc => (stored_flames, true),
        _ => (0, false),
    }
}

pub fn friendship_tier(days: i32) -> &'static str {
    if days >= HYPER_FRIEND_DAYS {
        "hyper"
    } else if days >= ULTRA_FRIEND_DAYS {
        "ultra"
    } else if days >= GREAT_FRIEND_DAYS {
        "great"
    } else if days >= GOOD_FRIEND_DAYS {
        "good"
    } else {
        "none"
    }
}

pub fn should_trigger_lucky(chance_bps: u16) -> bool {
    if chance_bps == 0 {
        return false;
    }
    if chance_bps >= 10_000 {
        return true;
    }
    rand::thread_rng().gen_range(0..10_000) < chance_bps
}

#[derive(Debug, Clone, Copy)]
pub struct WeightedReward {
    pub weight: u32,
    pub rarity: &'static str,
    pub item: Option<&'static str>,
    pub quantity: u32,
    pub cash: u32,
}

// Calibrated against Ankimon's 400 Pokédollar daily study cap and Poké Mart prices
// (oran/sitrus-berry 80¥, poke-ball/potion 200¥, great-ball 600¥, super-potion 700¥,
// ultra-ball 800¥, hyper-potion 1,500¥, revive 2,000¥, rare-candy 10,000¥).
// Every tier's weights sum to 100 so each weight is an exact percentage chance.
pub const GOOD_GIFT_TABLE: &[WeightedReward] = &[
    WeightedReward {
        weight: 35,
        rarity: "common",
        item: None,
        quantity: 0,
        cash: 50,
    },
    WeightedReward {
        weight: 25,
        rarity: "common",
        item: Some("poke-ball"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 20,
        rarity: "common",
        item: Some("oran-berry"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 15,
        rarity: "uncommon",
        item: Some("potion"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 5,
        rarity: "uncommon",
        item: None,
        quantity: 0,
        cash: 100,
    },
];

pub const GREAT_GIFT_TABLE: &[WeightedReward] = &[
    WeightedReward {
        weight: 30,
        rarity: "common",
        item: None,
        quantity: 0,
        cash: 75,
    },
    WeightedReward {
        weight: 25,
        rarity: "common",
        item: Some("poke-ball"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 18,
        rarity: "common",
        item: Some("potion"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 12,
        rarity: "uncommon",
        item: Some("sitrus-berry"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 10,
        rarity: "rare",
        item: Some("great-ball"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 5,
        rarity: "rare",
        item: Some("super-potion"),
        quantity: 1,
        cash: 0,
    },
];

pub const ULTRA_GIFT_TABLE: &[WeightedReward] = &[
    WeightedReward {
        weight: 28,
        rarity: "common",
        item: None,
        quantity: 0,
        cash: 100,
    },
    WeightedReward {
        weight: 22,
        rarity: "common",
        item: Some("poke-ball"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 18,
        rarity: "uncommon",
        item: Some("great-ball"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 12,
        rarity: "uncommon",
        item: Some("sitrus-berry"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 10,
        rarity: "uncommon",
        item: Some("super-potion"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 6,
        rarity: "rare",
        item: Some("ultra-ball"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 3,
        rarity: "rare",
        item: Some("hyper-potion"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 1,
        rarity: "jackpot",
        item: Some("rare-candy"),
        quantity: 1,
        cash: 0,
    },
];

pub const HYPER_GIFT_TABLE: &[WeightedReward] = &[
    WeightedReward {
        weight: 25,
        rarity: "common",
        item: None,
        quantity: 0,
        cash: 150,
    },
    WeightedReward {
        weight: 20,
        rarity: "common",
        item: Some("great-ball"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 18,
        rarity: "common",
        item: Some("sitrus-berry"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 15,
        rarity: "uncommon",
        item: Some("super-potion"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 12,
        rarity: "rare",
        item: Some("ultra-ball"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 5,
        rarity: "rare",
        item: Some("hyper-potion"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 3,
        rarity: "rare",
        item: Some("revive"),
        quantity: 1,
        cash: 0,
    },
    WeightedReward {
        weight: 2,
        rarity: "jackpot",
        item: Some("rare-candy"),
        quantity: 1,
        cash: 0,
    },
];

pub fn gift_table_for_days(friendship_days: i32) -> &'static [WeightedReward] {
    match friendship_tier(friendship_days) {
        "hyper" => HYPER_GIFT_TABLE,
        "ultra" => ULTRA_GIFT_TABLE,
        "great" => GREAT_GIFT_TABLE,
        _ => GOOD_GIFT_TABLE,
    }
}

/// Server-side weighted item / Pokédollar reward roll scaled by cumulative friendship tier.
pub fn roll_daily_gift_reward(friendship_days: i32) -> Value {
    let mut rng = rand::thread_rng();
    let table = gift_table_for_days(friendship_days);
    let total_weight: u32 = table.iter().map(|entry| entry.weight).sum();
    let mut roll = rng.gen_range(0..total_weight);

    let mut chosen = table[0];
    for entry in table {
        if roll < entry.weight {
            chosen = *entry;
            break;
        }
        roll -= entry.weight;
    }

    json!({
        "tier": friendship_tier(friendship_days),
        "rarity": chosen.rarity,
        "item": chosen.item,
        "quantity": chosen.quantity,
        "cash": chosen.cash
    })
}

pub fn hyper_friend_reward_payload() -> Value {
    json!({
        "tier": "hyper_friend",
        "items": [
            { "item": "master-ball", "quantity": 1 }
        ],
        "cash": 400
    })
}

pub fn lucky_friend_reward_payload() -> Value {
    json!({
        "type": "lucky_charm",
        "lucky_trade": true,
        "iv_floor": 12,
        "xp_multiplier": 1.5,
        "items": [
            { "item": "ultra-ball", "quantity": 1 }
        ],
        "cash": 150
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
    fn invite_code_validation_checks_length_and_alphabet() {
        let code = generate_invite_code();
        assert_eq!(validate_invite_code(&code.to_lowercase()).unwrap(), code);
        assert!(validate_invite_code("SHORT").is_err());
        assert!(validate_invite_code("0000000000").is_err());
        assert!(validate_invite_code("IIIIIIIIII").is_err());
    }

    #[test]
    fn cumulative_friendship_advances_once_per_day_and_never_resets() {
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        let d10 = NaiveDate::from_ymd_opt(2026, 12, 29).unwrap();

        assert_eq!(advance_friendship_days(0, None, d1), (1, true));
        assert_eq!(advance_friendship_days(5, Some(d1), d1), (5, false));
        assert_eq!(advance_friendship_days(5, Some(d1), d2), (6, true));
        // Missing 9 days preserves progress and still advances +1 on the next exchange
        assert_eq!(advance_friendship_days(5, Some(d1), d10), (6, true));
    }

    #[test]
    fn daily_flames_grow_consecutively_warn_when_at_risk_and_reset_on_gap() {
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        let d3 = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let d5 = NaiveDate::from_ymd_opt(2026, 12, 24).unwrap();

        // First day starts at 1; same day stays 1; consecutive day increments
        assert_eq!(advance_flame_days(0, None, d1), 1);
        assert_eq!(advance_flame_days(1, Some(d1), d1), 1);
        assert_eq!(advance_flame_days(1, Some(d1), d2), 2);
        assert_eq!(advance_flame_days(2, Some(d2), d3), 3);
        // Missing a day resets the flame back to 1 on next exchange
        assert_eq!(advance_flame_days(3, Some(d3), d5), 1);

        // Live flame readout: safe today, at risk yesterday, expired after >=2 day gap
        assert_eq!(effective_flame_days(3, Some(d3), d3), (3, false));
        assert_eq!(effective_flame_days(3, Some(d2), d3), (3, true));
        assert_eq!(effective_flame_days(3, Some(d1), d3), (0, false));
        assert_eq!(effective_flame_days(0, Some(d3), d3), (0, false));
    }

    #[test]
    fn friendship_tier_thresholds_match_spec() {
        assert_eq!(friendship_tier(0), "none");
        assert_eq!(friendship_tier(1), "good");
        assert_eq!(friendship_tier(6), "good");
        assert_eq!(friendship_tier(7), "great");
        assert_eq!(friendship_tier(29), "great");
        assert_eq!(friendship_tier(30), "ultra");
        assert_eq!(friendship_tier(99), "ultra");
        assert_eq!(friendship_tier(100), "hyper");
        assert_eq!(friendship_tier(250), "hyper");
    }

    #[test]
    fn weighted_reward_tables_sum_to_100_and_grant_item_or_cash() {
        for (name, table) in [
            ("good", GOOD_GIFT_TABLE),
            ("great", GREAT_GIFT_TABLE),
            ("ultra", ULTRA_GIFT_TABLE),
            ("hyper", HYPER_GIFT_TABLE),
        ] {
            let total: u32 = table.iter().map(|entry| entry.weight).sum();
            assert_eq!(total, 100, "{name} loot table weights must sum to 100");
            for entry in table {
                let has_item = entry.item.is_some() && entry.quantity > 0;
                let has_cash = entry.cash > 0;
                assert!(
                    has_item || has_cash,
                    "empty loot table entry in {name}: {entry:?}"
                );
            }
        }

        for days in [0, 1, 7, 30, 100] {
            let reward = roll_daily_gift_reward(days);
            assert!(
                reward["rarity"].is_string(),
                "missing rarity for days={days}: {reward}"
            );
            let has_item =
                reward["item"].is_string() && reward["quantity"].as_u64().unwrap_or(0) > 0;
            let has_cash = reward["cash"].as_u64().unwrap_or(0) > 0;
            assert!(
                has_item || has_cash,
                "empty reward for days={days}: {reward}"
            );
        }
    }

    #[test]
    fn profile_pokemon_validation_checks_bounds() {
        let valid_buddy = BuddyPokemon {
            species_id: 197,
            name: "Umbreon".into(),
            shiny: true,
            level: 64,
        };
        assert!(validate_buddy_pokemon(valid_buddy).is_ok());

        let bad_level = BuddyPokemon {
            species_id: 25,
            name: "Pikachu".into(),
            shiny: false,
            level: 101,
        };
        assert!(validate_buddy_pokemon(bad_level).is_err());

        let bad_name = BuddyPokemon {
            species_id: 25,
            name: "<script>".into(),
            shiny: false,
            level: 50,
        };
        assert!(validate_buddy_pokemon(bad_name).is_err());
    }
}
