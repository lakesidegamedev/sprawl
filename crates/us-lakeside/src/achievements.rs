//! Lakeside Launcher native achievement snapshot export (`LAKESIDE_ACHIEVEMENTS_FILE`).
//!
//! Schema 1 rules: ASCII `[a-zA-Z0-9-]` IDs (<=64), names (<=120), descriptions (<=500),
//! UTF-8 JSON (<=256 KiB), UTC ISO 8601 timestamps or `null`, atomic temp-file + rename,
//! and silent no-op when `LAKESIDE_ACHIEVEMENTS_FILE` is absent or empty.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const ACHIEVEMENTS_SCHEMA: u32 = 1;
pub const ACHIEVEMENTS_ENV: &str = "LAKESIDE_ACHIEVEMENTS_FILE";
pub const MAX_ID_LEN: usize = 64;
pub const MAX_NAME_LEN: usize = 120;
pub const MAX_DESCRIPTION_LEN: usize = 500;
pub const MAX_SNAPSHOT_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AchievementEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(rename = "earnedAt")]
    pub earned_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AchievementSnapshot {
    pub schema: u32,
    pub achievements: Vec<AchievementEntry>,
}

impl AchievementSnapshot {
    pub fn new(achievements: Vec<AchievementEntry>) -> Self {
        Self {
            schema: ACHIEVEMENTS_SCHEMA,
            achievements,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema != ACHIEVEMENTS_SCHEMA {
            return Err(format!("unsupported achievements schema {}", self.schema));
        }
        let mut seen = HashSet::with_capacity(self.achievements.len());
        for entry in &self.achievements {
            if !is_valid_id(&entry.id) {
                return Err(format!("invalid achievement id {:?}", entry.id));
            }
            if !seen.insert(entry.id.as_str()) {
                return Err(format!("duplicate achievement id {:?}", entry.id));
            }
            let name_len = entry.name.chars().count();
            if name_len == 0 || name_len > MAX_NAME_LEN {
                return Err(format!(
                    "achievement {:?} name length {name_len} invalid",
                    entry.id
                ));
            }
            let desc_len = entry.description.chars().count();
            if desc_len > MAX_DESCRIPTION_LEN {
                return Err(format!(
                    "achievement {:?} description length {desc_len} invalid",
                    entry.id
                ));
            }
            if let Some(ts) = &entry.earned_at
                && !is_valid_utc_iso8601(ts)
            {
                return Err(format!(
                    "achievement {:?} invalid timestamp {ts:?}",
                    entry.id
                ));
            }
        }
        Ok(())
    }

    pub fn to_json_bytes(&self) -> Result<Vec<u8>, String> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("failed to serialize achievements snapshot: {e}"))?;
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(format!(
                "snapshot {} bytes exceeds {MAX_SNAPSHOT_BYTES}",
                bytes.len()
            ));
        }
        Ok(bytes)
    }
}

pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn is_valid_utc_iso8601(ts: &str) -> bool {
    let b = ts.as_bytes();
    b.len() == 20
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && b[19] == b'Z'
        && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18]
            .iter()
            .all(|&i| b[i].is_ascii_digit())
}

/// Convert Unix epoch seconds to UTC ISO 8601 using Howard Hinnant's civil-from-days.
pub fn format_utc_iso8601(secs_since_epoch: u64) -> String {
    let days = (secs_since_epoch / 86_400) as i64;
    let sod = secs_since_epoch % 86_400;
    let (hour, minute, second) = (sod / 3_600, (sod % 3_600) / 60, sod % 60);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

pub fn now_utc_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_utc_iso8601(secs)
}

/// Persistent per-user store of earned achievement timestamps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarnedStore {
    pub version: u32,
    pub earned: BTreeMap<String, String>,
}

impl EarnedStore {
    pub fn empty() -> Self {
        Self {
            version: ACHIEVEMENTS_SCHEMA,
            earned: BTreeMap::new(),
        }
    }

    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = std::fs::read(path) else {
            return Self::empty();
        };
        serde_json::from_slice::<Self>(&bytes)
            .ok()
            .filter(|s| s.version == ACHIEVEMENTS_SCHEMA)
            .map(|mut s| {
                s.earned
                    .retain(|k, v| is_valid_id(k) && is_valid_utc_iso8601(v));
                s
            })
            .unwrap_or_else(Self::empty)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        atomic_write(path, &bytes)
    }

    pub fn unlock(&mut self, id: &str, timestamp: &str) -> bool {
        if !is_valid_id(id) || !is_valid_utc_iso8601(timestamp) || self.earned.contains_key(id) {
            return false;
        }
        self.earned.insert(id.to_string(), timestamp.to_string());
        true
    }

    pub fn earned_at(&self, id: &str) -> Option<&str> {
        self.earned.get(id).map(String::as_str)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.earned.contains_key(id)
    }
}

fn temp_sibling(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("achievements.json");
    let temp_name = format!(".{file_name}.tmp.{}", std::process::id());
    match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(dir) => dir.join(temp_name),
        None => PathBuf::from(temp_name),
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = temp_sibling(path);
    if let Err(err) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub fn export_snapshot_to_path(path: &Path, snapshot: &AchievementSnapshot) -> io::Result<()> {
    let bytes = snapshot
        .to_json_bytes()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    atomic_write(path, &bytes)
}

pub fn export_snapshot_from_env(snapshot: &AchievementSnapshot) -> io::Result<bool> {
    let Some(raw) = std::env::var_os(ACHIEVEMENTS_ENV) else {
        return Ok(false);
    };
    if raw.is_empty() {
        return Ok(false);
    }
    export_snapshot_to_path(&PathBuf::from(raw), snapshot)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "us-ach-test-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn formats_utc_iso8601_correctly() {
        assert_eq!(format_utc_iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_iso8601(1_709_251_199), "2024-02-29T23:59:59Z");
        assert_eq!(format_utc_iso8601(1_798_243_200), "2026-12-26T00:00:00Z");
    }

    #[test]
    fn snapshot_serializes_expected_schema_shape() {
        let snap = AchievementSnapshot::new(vec![
            AchievementEntry {
                id: "goal-settle".into(),
                name: "First Town".into(),
                description: "Reach 300 people.".into(),
                earned_at: Some("2026-12-26T05:00:00Z".into()),
            },
            AchievementEntry {
                id: "goal-grow".into(),
                name: "Growing Town".into(),
                description: "Reach 1,000 people.".into(),
                earned_at: None,
            },
        ]);
        let json: serde_json::Value =
            serde_json::from_slice(&snap.to_json_bytes().unwrap()).unwrap();
        assert_eq!(json["schema"], 1);
        assert_eq!(json["achievements"][0]["id"], "goal-settle");
        assert_eq!(json["achievements"][0]["earnedAt"], "2026-12-26T05:00:00Z");
        assert!(json["achievements"][1]["earnedAt"].is_null());
    }

    #[test]
    fn validates_ids_lengths_duplicates_and_size() {
        let dup = AchievementSnapshot::new(vec![
            AchievementEntry {
                id: "same-id".into(),
                name: "A".into(),
                description: "".into(),
                earned_at: None,
            },
            AchievementEntry {
                id: "same-id".into(),
                name: "B".into(),
                description: "".into(),
                earned_at: None,
            },
        ]);
        assert!(dup.validate().is_err());
        let bad = AchievementSnapshot::new(vec![AchievementEntry {
            id: "bad_id".into(),
            name: "A".into(),
            description: "".into(),
            earned_at: None,
        }]);
        assert!(bad.validate().is_err());
        let long_name = AchievementSnapshot::new(vec![AchievementEntry {
            id: "ok".into(),
            name: "x".repeat(MAX_NAME_LEN + 1),
            description: "".into(),
            earned_at: None,
        }]);
        assert!(long_name.validate().is_err());
        let big = AchievementSnapshot::new(
            (0..600)
                .map(|i| AchievementEntry {
                    id: format!("id-{i}"),
                    name: "A".into(),
                    description: "d".repeat(MAX_DESCRIPTION_LEN),
                    earned_at: Some("2026-12-26T05:00:00Z".into()),
                })
                .collect(),
        );
        assert!(big.to_json_bytes().is_err());
    }

    #[test]
    fn atomic_export_and_earned_store_round_trip() {
        let dir = unique_temp_dir("roundtrip");
        let target = dir.join("nested").join("achievements.json");
        let s1 = AchievementSnapshot::new(vec![AchievementEntry {
            id: "first".into(),
            name: "First".into(),
            description: "Desc".into(),
            earned_at: None,
        }]);
        export_snapshot_to_path(&target, &s1).unwrap();
        let s2 = AchievementSnapshot::new(vec![AchievementEntry {
            id: "first".into(),
            name: "First".into(),
            description: "Desc".into(),
            earned_at: Some("2026-12-26T06:00:00Z".into()),
        }]);
        export_snapshot_to_path(&target, &s2).unwrap();
        assert_eq!(
            serde_json::from_slice::<AchievementSnapshot>(&std::fs::read(&target).unwrap())
                .unwrap(),
            s2
        );
        assert!(!temp_sibling(&target).exists());

        let store_path = dir.join("earned.json");
        let mut store = EarnedStore::load(&store_path);
        assert!(store.unlock("goal-settle", "2026-12-26T05:00:00Z"));
        assert!(!store.unlock("goal-settle", "2026-12-27T05:00:00Z"));
        store.save(&store_path).unwrap();
        assert_eq!(
            EarnedStore::load(&store_path).earned_at("goal-settle"),
            Some("2026-12-26T05:00:00Z")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_export_skips_when_absent() {
        // Test only when unset in this test process.
        if std::env::var_os(ACHIEVEMENTS_ENV).is_none() {
            let snap = AchievementSnapshot::new(vec![]);
            assert!(!export_snapshot_from_env(&snap).unwrap());
        }
    }
}
