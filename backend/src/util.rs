//! Small shared helpers: ids, time, and JS-flavoured accessors over `serde_json::Value`.
//!
//! The workspace state is kept as dynamic JSON on purpose: the web UI, the MCP tools and the
//! persisted `workspace.json` all share one loosely-typed shape, and keeping it as `Value`
//! guarantees the wire format stays byte-compatible with the previous Node implementation.

use serde_json::{Map, Value};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub static NULL: Value = Value::Null;

/// `prefix-xxxxxxxx` with 8 random hex chars (same shape as the old `uid()`).
pub fn uid(prefix: &str) -> String {
    use std::io::Read;
    let mut buf = [0u8; 4];
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_ok();
    if !ok {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
            ^ std::process::id().rotate_left(13);
        buf = n.to_be_bytes();
    }
    format!("{prefix}-{:02x}{:02x}{:02x}{:02x}", buf[0], buf[1], buf[2], buf[3])
}

/// Milliseconds since the Unix epoch (JS `Date.now()`).
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// JS `new Date().toISOString()`.
pub fn now_iso() -> String {
    iso_from_ms(now_ms())
}

/// JS `new Date(ms).toISOString()`.
pub fn iso_from_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        millis
    )
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Subset of JS `Date.parse`: `YYYY-MM-DD[THH:MM[:SS[.fff]]][Z|±HH[:]MM]`.
/// A missing zone on a date-time is treated as UTC. Returns epoch milliseconds.
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |a: usize, z: usize| -> Option<i64> { s.get(a..z)?.parse::<i64>().ok() };
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let mut ms = days_from_civil(y, mo, d) * 86_400_000;
    let mut i = 10;
    if i < b.len() && (b[i] == b'T' || b[i] == b' ') {
        if b.len() < i + 6 {
            return None;
        }
        let h = num(i + 1, i + 3)?;
        let mi = num(i + 4, i + 6)?;
        i += 6;
        let mut sec = 0;
        if i < b.len() && b[i] == b':' {
            sec = num(i + 1, i + 3)?;
            i += 3;
        }
        let mut frac_ms = 0i64;
        if i < b.len() && (b[i] == b'.' || b[i] == b',') {
            let start = i + 1;
            let mut j = start;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let digits = &s[start..j];
            let mut padded: String = digits.chars().take(3).collect();
            while padded.len() < 3 {
                padded.push('0');
            }
            frac_ms = padded.parse().ok()?;
            i = j;
        }
        ms += h * 3_600_000 + mi * 60_000 + sec * 1000 + frac_ms;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            let sign = if b[i] == b'-' { -1 } else { 1 };
            let rest: String = s[i + 1..].chars().filter(|c| c.is_ascii_digit()).collect();
            if rest.len() >= 2 {
                let oh: i64 = rest[0..2].parse().ok()?;
                let om: i64 = if rest.len() >= 4 { rest[2..4].parse().ok()? } else { 0 };
                ms -= sign * (oh * 3_600_000 + om * 60_000);
            }
        }
    }
    Some(ms)
}

/// The executable sits inside a downloaded `.app` with no project checkout around it: the
/// page is in the bundle's Resources and the data lives in Application Support.
pub fn is_bundled() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = exe.canonicalize().unwrap_or(exe);
    if !exe.to_string_lossy().contains(".app/Contents/MacOS/") {
        return false;
    }
    // A release app carries its page; a development app built from a checkout does not.
    let carries_page = exe.parent().and_then(|d| d.parent()).map(|c| c.join("Resources").join("dist").is_dir()).unwrap_or(false);
    carries_page || !exe.ancestors().skip(1).any(|d| d.join("backend").join("Cargo.toml").is_file())
}

/// Where the board keeps its files: the folder of `EDGEDOCK_DATA_FILE`, else
/// `EDGEDOCK_DATA_DIR`, else Application Support for a downloaded app, else `<project>/data`.
pub fn data_dir() -> PathBuf {
    if let Some(file) = std::env::var_os("EDGEDOCK_DATA_FILE").filter(|v| !v.is_empty()) {
        let file = PathBuf::from(file);
        let file = if file.is_absolute() { file } else { std::env::current_dir().unwrap_or_default().join(file) };
        if let Some(dir) = file.parent() {
            return dir.to_path_buf();
        }
    }
    if let Some(dir) = std::env::var_os("EDGEDOCK_DATA_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    if is_bundled() {
        let support = home_dir().join("Library").join("Application Support");
        let dir = support.join("EdgeDock");
        // The project was called VibePlan Studio before: its data comes along once.
        let old = support.join("VibePlan Studio");
        if !dir.exists() && old.is_dir() {
            let _ = std::fs::rename(&old, &dir);
        }
        return dir;
    }
    project_root().join("data")
}

/// The board's default port; another free one is used when it is taken.
pub const DEFAULT_PORT: u16 = 3456;

/// File the running board writes its port to, so MCP clients and the CLI can find it.
pub fn port_file() -> PathBuf {
    data_dir().join("edgedock.port")
}

/// Held by the one board that serves a data folder; a second one would overwrite its saves.
pub fn server_lock_file() -> PathBuf {
    data_dir().join("edgedock-server.lock")
}

/// The board picks its own port (and writes it down) only in a downloaded app with no `PORT`
/// given; development and tests keep the fixed port they always had.
pub fn auto_port() -> bool {
    std::env::var("PORT").map(|p| p.is_empty()).unwrap_or(true) && is_bundled()
}

/// Port of the running board: what it last wrote down, else the default.
pub fn board_port() -> u16 {
    std::fs::read_to_string(port_file())
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .filter(|p: &u16| *p != 0)
        .unwrap_or(DEFAULT_PORT)
}

/// `http://127.0.0.1:<port>` of the running board, without a trailing slash.
pub fn board_url() -> String {
    format!("http://127.0.0.1:{}", board_port())
}

/// The page bundled next to a downloaded app's executable (`Contents/Resources/dist`).
pub fn bundled_dist_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.parent()?.join("Resources").join("dist");
    dir.is_dir().then_some(dir)
}

static LANG_EN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LANG_SET: std::sync::Once = std::sync::Once::new();

/// English when the board's page or the Mac app says so (`EDGEDOCK_LANG`), else when the
/// system's first language is not Chinese.
fn init_lang() {
    LANG_SET.call_once(|| {
        let en = match std::env::var("EDGEDOCK_LANG").ok().as_deref() {
            Some("en") => true,
            Some("zh") => false,
            _ => {
                let first = std::process::Command::new("defaults")
                    .args(["read", "-g", "AppleLanguages"])
                    .output()
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                    .and_then(|t| t.lines().nth(1).map(|l| l.trim().trim_matches(|c| c == '"' || c == ',').to_string()))
                    .or_else(|| std::env::var("LANG").ok())
                    .unwrap_or_default();
                !first.to_lowercase().starts_with("zh")
            }
        };
        LANG_EN.store(en, std::sync::atomic::Ordering::Relaxed);
    });
}

pub fn set_lang_en(en: bool) {
    init_lang();
    LANG_EN.store(en, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_en() -> bool {
    if cfg!(test) {
        return false;
    }
    init_lang();
    LANG_EN.load(std::sync::atomic::Ordering::Relaxed)
}

/// A formatted string in the board's language: `trf!("读不了 {}", "Couldn't read {}", path)`.
#[macro_export]
macro_rules! trf {
    ($zh:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if $crate::util::is_en() { format!($en $(, $arg)*) } else { format!($zh $(, $arg)*) }
    };
}

/// The text in the board's language: `tr("中文", "English")`.
pub fn tr<'a>(zh: &'a str, en: &'a str) -> &'a str {
    if is_en() { en } else { zh }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Root of the project checkout: `EDGEDOCK_ROOT`, else the directory that holds `backend/`
/// (walking up from the executable), else the current directory.
pub fn project_root() -> PathBuf {
    if let Some(root) = std::env::var_os("EDGEDOCK_ROOT") {
        return PathBuf::from(root);
    }
    if let Ok(exe) = std::env::current_exe() {
        let exe = exe.canonicalize().unwrap_or(exe);
        for dir in exe.ancestors().skip(1) {
            if dir.join("backend").join("Cargo.toml").is_file() {
                return dir.to_path_buf();
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// First `n` characters (JS `str.slice(0, n)`, counted in chars rather than UTF-16 units).
pub fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Last `n` characters (JS `str.slice(-n)`).
pub fn last_chars(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(n)).collect()
}

/// JS truthiness of a JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// JS `Number(v)` for the cases the board uses; non-numeric input yields `NaN`.
pub fn to_num(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Bool(b) => *b as i32 as f64,
        Value::Null => 0.0,
        _ => f64::NAN,
    }
}

/// A JSON number from an `f64`, written as an integer when it has no fractional part
/// (so `50.0` serialises as `50`, like JS).
pub fn num(f: f64) -> Value {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 {
        Value::from(f as i64)
    } else {
        serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null)
    }
}

/// JS-flavoured accessors on JSON values. Missing keys and wrong types fall back to
/// empty/zero values instead of panicking, mirroring `obj?.key || default`.
pub trait V {
    /// `obj[key]`, or `null` when absent or when `self` is not an object.
    fn at(&self, key: &str) -> &Value;
    /// String at `key`, or `""`.
    fn s(&self, key: &str) -> &str;
    /// Non-empty string at `key`.
    fn opt_s(&self, key: &str) -> Option<&str>;
    /// `Number(obj[key])`, with `NaN`/missing mapped to `0`.
    fn n(&self, key: &str) -> f64;
    /// Number at `key` only when it really is a finite number.
    fn opt_n(&self, key: &str) -> Option<f64>;
    /// JS truthiness of `obj[key]`.
    fn t(&self, key: &str) -> bool;
    /// Array at `key`, or an empty slice.
    fn arr(&self, key: &str) -> &[Value];
    /// Mutable array at `key`, created (or replaced) when it is not already an array.
    fn arr_mut(&mut self, key: &str) -> &mut Vec<Value>;
    /// Mutable object at `key`, created (or replaced) when it is not already an object.
    fn obj_mut(&mut self, key: &str) -> &mut Map<String, Value>;
    /// `obj[key] = value` (no-op when `self` is not an object).
    fn set(&mut self, key: &str, value: impl Into<Value>);
    /// `delete obj[key]`, keeping the order of the remaining keys.
    fn del(&mut self, key: &str);
}

impl V for Value {
    fn at(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&NULL)
    }
    fn s(&self, key: &str) -> &str {
        self.get(key).and_then(Value::as_str).unwrap_or("")
    }
    fn opt_s(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
    }
    fn n(&self, key: &str) -> f64 {
        let f = to_num(self.at(key));
        if f.is_nan() {
            0.0
        } else {
            f
        }
    }
    fn opt_n(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Value::as_f64).filter(|f| f.is_finite())
    }
    fn t(&self, key: &str) -> bool {
        truthy(self.at(key))
    }
    fn arr(&self, key: &str) -> &[Value] {
        self.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
    }
    fn arr_mut(&mut self, key: &str) -> &mut Vec<Value> {
        if !self.is_object() {
            *self = Value::Object(Map::new());
        }
        let map = self.as_object_mut().unwrap();
        let slot = map.entry(key.to_string()).or_insert_with(|| Value::Array(Vec::new()));
        if !slot.is_array() {
            *slot = Value::Array(Vec::new());
        }
        slot.as_array_mut().unwrap()
    }
    fn obj_mut(&mut self, key: &str) -> &mut Map<String, Value> {
        if !self.is_object() {
            *self = Value::Object(Map::new());
        }
        let map = self.as_object_mut().unwrap();
        let slot = map.entry(key.to_string()).or_insert_with(|| Value::Object(Map::new()));
        if !slot.is_object() {
            *slot = Value::Object(Map::new());
        }
        slot.as_object_mut().unwrap()
    }
    fn set(&mut self, key: &str, value: impl Into<Value>) {
        if let Some(map) = self.as_object_mut() {
            map.insert(key.to_string(), value.into());
        }
    }
    fn del(&mut self, key: &str) {
        if let Some(map) = self.as_object_mut() {
            map.shift_remove(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_round_trip() {
        assert_eq!(iso_from_ms(0), "1970-01-01T00:00:00.000Z");
        let ms = parse_iso_ms("2026-12-12T07:10:18.379Z").unwrap();
        assert_eq!(iso_from_ms(ms), "2026-12-12T07:10:18.379Z");
        assert_eq!(
            parse_iso_ms("2026-12-12T15:10:18+08:00"),
            parse_iso_ms("2026-12-12T07:10:18Z")
        );
        assert!(parse_iso_ms("not a date").is_none());
    }

    #[test]
    fn js_number_formatting() {
        assert_eq!(num(50.0).to_string(), "50");
        assert_eq!(num(12.5).to_string(), "12.5");
    }
}
