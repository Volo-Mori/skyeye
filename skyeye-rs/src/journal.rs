use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MAX_JOURNAL_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JournalEntry {
    pub ts: String,
    pub op: String,
    pub target: String,
    pub policy_mode: String,
    pub latency_ms: f64,
    pub ok: bool,
    pub summary: String,
}

/// Convert epoch seconds into UTC YYYY-MM-DD and ISO-8601 timestamp without external crates.
fn utc_date_and_iso() -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;

    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    let date = format!("{year:04}-{m:02}-{d:02}");
    let iso = format!("{date}T{hh:02}:{mm:02}:{ss:02}Z");
    (date, iso)
}

fn journal_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("SkyEye").join("journal")
}

#[derive(Clone)]
pub struct JournalHandle {
    lock: Arc<Mutex<()>>,
}

impl JournalHandle {
    pub fn new() -> Self {
        let _ = std::fs::create_dir_all(journal_dir());
        Self {
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn append(&self, mut entry: JournalEntry) {
        let (date, iso) = utc_date_and_iso();
        if entry.ts.is_empty() {
            entry.ts = iso;
        }
        let Ok(line) = serde_json::to_string(&entry) else {
            return;
        };
        let Ok(_g) = self.lock.lock() else {
            return;
        };
        let dir = journal_dir();
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("{date}.jsonl"));

        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() >= MAX_JOURNAL_BYTES {
                let rotated = dir.join(format!("{date}.1.jsonl"));
                let _ = std::fs::remove_file(&rotated);
                let _ = std::fs::rename(&path, &rotated);
            }
        }

        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{line}");
        }
    }

    pub fn read_recent(&self, limit: usize) -> Vec<JournalEntry> {
        let cap = limit.clamp(1, 500);
        let Ok(_g) = self.lock.lock() else {
            return Vec::new();
        };
        let (date, _) = utc_date_and_iso();
        let path = journal_dir().join(format!("{date}.jsonl"));
        let Ok(f) = File::open(&path) else {
            return Vec::new();
        };
        let reader = BufReader::new(f);
        let mut all: Vec<JournalEntry> = Vec::new();
        for line in reader.lines().map_while(Result::ok) {
            if let Ok(ent) = serde_json::from_str::<JournalEntry>(&line) {
                all.push(ent);
            }
        }
        all.reverse();
        all.truncate(cap);
        all
    }
}
