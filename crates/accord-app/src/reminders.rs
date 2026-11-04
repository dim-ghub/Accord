//! Reminders on chats: "remind me about this in an hour". Kept in the data folder (Beeper's own
//! reminder format isn't public, so these don't sync with Beeper's apps). When one is due, the
//! chat is marked unread and a notification is shown.

use std::path::PathBuf;

use accord_core::RoomKey;
use gpui::Global;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reminder {
    pub key: RoomKey,
    /// Milliseconds since the epoch.
    pub at_ms: u64,
    pub room_name: String,
}

#[derive(Default)]
pub struct Reminders {
    list: Vec<Reminder>,
    file: Option<PathBuf>,
}

impl Global for Reminders {}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl Reminders {
    pub fn load(data_dir: &std::path::Path) -> Self {
        let file = data_dir.join("reminders.json");
        let list = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { list, file: Some(file) }
    }

    fn save(&self) {
        if let (Some(f), Ok(json)) = (&self.file, serde_json::to_vec_pretty(&self.list)) {
            if let Some(dir) = f.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(f, json);
        }
    }

    /// When the chat's reminder is due, if it has one.
    pub fn at(&self, key: &RoomKey) -> Option<u64> {
        self.list.iter().find(|r| &r.key == key).map(|r| r.at_ms)
    }

    /// Set (or move) the chat's reminder.
    pub fn set(&mut self, key: RoomKey, at_ms: u64, room_name: String) {
        self.list.retain(|r| r.key != key);
        self.list.push(Reminder { key, at_ms, room_name });
        self.save();
    }

    pub fn cancel(&mut self, key: &RoomKey) {
        self.list.retain(|r| &r.key != key);
        self.save();
    }

    /// Remove and return the reminders that are due.
    pub fn take_due(&mut self, now_ms: u64) -> Vec<Reminder> {
        let (due, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.list).into_iter().partition(|r| r.at_ms <= now_ms);
        self.list = keep;
        if !due.is_empty() {
            self.save();
        }
        due
    }
}

/// Times offered in the menu: in an hour, tomorrow at 9:00, next Monday at 9:00 (local time).
pub fn presets(now: chrono::DateTime<chrono::Local>) -> [(&'static str, u64); 3] {
    use chrono::{Datelike, Duration, TimeZone};
    let nine = |d: chrono::NaiveDate| {
        chrono::Local
            .from_local_datetime(&d.and_hms_opt(9, 0, 0).expect("valid time"))
            .earliest()
            .map(|t| t.timestamp_millis() as u64)
            .unwrap_or(0)
    };
    let today = now.date_naive();
    let monday = today + Duration::days((7 - today.weekday().num_days_from_monday() as i64).max(1));
    [
        ("In an hour", (now + Duration::hours(1)).timestamp_millis() as u64),
        ("Tomorrow morning", nine(today + Duration::days(1))),
        ("Next week", nine(monday)),
    ]
}

/// "today 14:05", "tomorrow 09:00", or "Mon 3 Dec 09:00".
pub fn describe(at_ms: u64) -> String {
    let Some(t) = chrono::DateTime::from_timestamp_millis(at_ms as i64) else { return String::new() };
    let t = t.with_timezone(&chrono::Local);
    let today = chrono::Local::now().date_naive();
    let day = t.date_naive();
    if day == today {
        format!("today {}", t.format("%H:%M"))
    } else if day == today.succ_opt().unwrap_or(today) {
        format!("tomorrow {}", t.format("%H:%M"))
    } else {
        t.format("%a %-d %b %H:%M").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_reminders_leave_the_list() {
        let key = |n: &str| RoomKey::new(accord_core::AccountId::new(), format!("!{n}:x").as_str().try_into().unwrap());
        let mut r = Reminders::default();
        r.set(key("a"), 100, "A".into());
        r.set(key("b"), 300, "B".into());
        let due = r.take_due(200);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].room_name, "A");
        assert_eq!(r.list.len(), 1);
    }

    #[test]
    fn presets_are_ahead() {
        let now = chrono::Local::now();
        for (_, at) in presets(now) {
            assert!(at > now.timestamp_millis() as u64);
        }
    }
}
