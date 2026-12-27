use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::Config;

const MAX_FRECENCY_ENTRIES: usize = 512;
const MAX_FRECENCY_BOOST: i64 = 8_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrecencyEntry {
    pub count: u32,
    pub last_used: u64,
}

/// Lightweight local frecency store persisted at `%APPDATA%\Darkcast\frecency.json`.
/// Zero external JSON dependencies, bounded to 512 entries (~15 KB max), and saved asynchronously.
#[derive(Debug, Clone, Default)]
pub struct FrecencyStore {
    path: PathBuf,
    entries: HashMap<String, FrecencyEntry>,
}

impl FrecencyStore {
    pub fn load_default() -> Self {
        let path = Config::config_path().with_file_name("frecency.json");
        Self::load_from_path(path)
    }

    pub fn load_from_path(path: PathBuf) -> Self {
        let entries = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| parse_frecency_json(&raw))
            .unwrap_or_default();
        Self { path, entries }
    }

    pub fn app_id(path: &Path) -> String {
        format!("app:{}", path.to_string_lossy().to_ascii_lowercase())
    }

    pub fn alias_id(keyword: &str) -> String {
        format!("alias:{}", keyword.trim().to_ascii_lowercase())
    }

    pub fn command_id(slash: &str) -> String {
        let trimmed = slash.trim().trim_start_matches('/').to_ascii_lowercase();
        format!("cmd:/{trimmed}")
    }

    pub fn now_unix_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// Computes a bounded frecency ranking boost (`0..=8000`) combining sublinear launch count
    /// with recency decay so frequently used items float to `#1` on 1–2 keystrokes without
    /// overriding an explicit exact name match (`+10_000`).
    pub fn boost_for(&self, id: &str, now_secs: u64) -> i64 {
        let Some(entry) = self.entries.get(id) else {
            return 0;
        };
        if entry.count == 0 {
            return 0;
        }
        let age_secs = now_secs.saturating_sub(entry.last_used);
        let recency_weight: f64 = if age_secs < 3_600 {
            4.0
        } else if age_secs < 86_400 {
            2.5
        } else if age_secs < 7 * 86_400 {
            1.5
        } else if age_secs < 30 * 86_400 {
            0.8
        } else {
            0.35
        };
        let freq = (1.0 + f64::from(entry.count)).ln();
        ((freq * recency_weight * 650.0).round() as i64).clamp(0, MAX_FRECENCY_BOOST)
    }

    /// Increments the usage counter and updates `last_used` for `id`, pruning stale overflow
    /// entries and persisting `frecency.json` cleanly on a one-shot background thread.
    pub fn record(&mut self, id: String) {
        let now = Self::now_unix_secs();
        self.record_at(id, now);
        self.save_async();
    }

    fn record_at(&mut self, id: String, now_secs: u64) {
        let entry = self.entries.entry(id).or_insert(FrecencyEntry {
            count: 0,
            last_used: now_secs,
        });
        entry.count = entry.count.saturating_add(1);
        entry.last_used = now_secs;

        if self.entries.len() > MAX_FRECENCY_ENTRIES {
            let mut by_age: Vec<(String, u64)> = self
                .entries
                .iter()
                .map(|(k, v)| (k.clone(), v.last_used))
                .collect();
            by_age.sort_by_key(|(_, ts)| *ts);
            let remove_count = self.entries.len() - MAX_FRECENCY_ENTRIES;
            for (old_key, _) in by_age.into_iter().take(remove_count) {
                self.entries.remove(&old_key);
            }
        }
    }

    fn save_async(&self) {
        let path = self.path.clone();
        let json = serialize_frecency_json(&self.entries);
        let _ = thread::Builder::new()
            .name("darkcast-frecency-save".to_string())
            .spawn(move || {
                let _ = write_atomic(&path, &json);
            });
    }
}

fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, content)?;
    if fs::rename(&tmp, path).is_err() {
        fs::write(path, content)?;
        let _ = fs::remove_file(&tmp);
    }
    Ok(())
}

fn serialize_frecency_json(entries: &HashMap<String, FrecencyEntry>) -> String {
    let mut keys: Vec<&String> = entries.keys().collect();
    keys.sort();

    let mut out = String::with_capacity(entries.len() * 48 + 4);
    out.push_str("{\n");
    for (idx, key) in keys.iter().enumerate() {
        let entry = entries[*key];
        out.push_str("  \"");
        push_json_escaped(&mut out, key);
        out.push_str("\": {\"count\": ");
        out.push_str(&entry.count.to_string());
        out.push_str(", \"last_used\": ");
        out.push_str(&entry.last_used.to_string());
        out.push('}');
        if idx + 1 < keys.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push('}');
    out
}

fn push_json_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn consume(&mut self, expected: u8) -> bool {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if !self.consume(b'"') {
            return None;
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'u' => {
                            let hex = std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4)?)
                                .ok()?;
                            let code = u32::from_str_radix(hex, 16).ok()?;
                            self.pos += 4;
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            }
                        }
                        _ => return None,
                    }
                }
                _ => {
                    // Decode full UTF-8 scalar from `pos - 1`.
                    let start = self.pos - 1;
                    let rest = std::str::from_utf8(&self.bytes[start..]).ok()?;
                    let ch = rest.chars().next()?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        None
    }

    fn parse_u64(&mut self) -> Option<u64> {
        self.skip_ws();
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .parse::<u64>()
            .ok()
    }
}

fn parse_frecency_json(input: &str) -> Option<HashMap<String, FrecencyEntry>> {
    let mut cur = JsonCursor::new(input);
    if !cur.consume(b'{') {
        return None;
    }
    let mut map = HashMap::new();
    if cur.consume(b'}') {
        return Some(map);
    }

    loop {
        let key = cur.parse_string()?;
        if !cur.consume(b':') || !cur.consume(b'{') {
            return None;
        }

        let mut count: u32 = 0;
        let mut last_used: u64 = 0;
        if !cur.consume(b'}') {
            loop {
                let field = cur.parse_string()?;
                if !cur.consume(b':') {
                    return None;
                }
                let val = cur.parse_u64()?;
                match field.as_str() {
                    "count" => count = val.min(u64::from(u32::MAX)) as u32,
                    "last_used" => last_used = val,
                    _ => {}
                }
                if cur.consume(b'}') {
                    break;
                }
                if !cur.consume(b',') {
                    return None;
                }
            }
        }

        map.insert(key, FrecencyEntry { count, last_used });
        if cur.consume(b'}') {
            break;
        }
        if !cur.consume(b',') {
            return None;
        }
        if cur.peek() == Some(b'}') {
            let _ = cur.consume(b'}');
            break;
        }
    }

    Some(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frecency_json_round_trips_windows_paths_and_unicode() {
        let mut map = HashMap::new();
        map.insert(
            r#"app:c:\program files\my "app"\darkcast.exe"#.to_string(),
            FrecencyEntry {
                count: 14,
                last_used: 1_766_865_000,
            },
        );
        map.insert(
            "cmd:/calc".to_string(),
            FrecencyEntry {
                count: 3,
                last_used: 1_766_864_123,
            },
        );
        map.insert(
            "alias:café".to_string(),
            FrecencyEntry {
                count: 2,
                last_used: 1_766_800_000,
            },
        );

        let raw = serialize_frecency_json(&map);
        let parsed = parse_frecency_json(&raw).expect("serialized frecency JSON must parse");
        assert_eq!(parsed, map);
    }

    #[test]
    fn frecency_boost_prefers_recent_frequent_items_and_stays_bounded() {
        let now = 1_800_000_000u64;
        let mut store = FrecencyStore::default();
        store.record_at("app:chrome".to_string(), now - 60);
        store.record_at("app:chrome".to_string(), now - 30);
        store.record_at("app:old".to_string(), now - 40 * 86_400);

        let chrome_boost = store.boost_for("app:chrome", now);
        let old_boost = store.boost_for("app:old", now);
        assert!(chrome_boost > old_boost);
        assert!(chrome_boost > 1_500);
        assert!(chrome_boost <= MAX_FRECENCY_BOOST);
        assert_eq!(store.boost_for("app:unknown", now), 0);
    }
}
