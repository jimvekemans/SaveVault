//! Human-readable copy helpers: natural pluralization, relative times, and commit summaries.

use chrono::Utc;

/// Singular and plural noun pair so call sites never pass look-alike strings side by side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Noun {
    pub singular: &'static str,
    pub plural: &'static str,
}

impl Noun {
    pub const fn new(singular: &'static str, plural: &'static str) -> Self {
        Self { singular, plural }
    }

    pub const FILE: Self = Self::new("file", "files");
    pub const GAME: Self = Self::new("game", "games");
    pub const DAY: Self = Self::new("day", "days");
    pub const HOUR: Self = Self::new("hr", "hrs");
    pub const MONTH: Self = Self::new("month", "months");
    pub const SNAPSHOT: Self = Self::new("snapshot", "snapshots");
    pub const CATEGORY: Self = Self::new("category", "categories");
    pub const FOLDER: Self = Self::new("folder", "folders");
    pub const PROFILE: Self = Self::new("profile", "profiles");
    pub const SAVE: Self = Self::new("save", "saves");
    pub const ITEM: Self = Self::new("item", "items");
    pub const ENTRY: Self = Self::new("entry", "entries");
    pub const TEMPORARY_SAVE: Self = Self::new("temporary save", "temporary saves");
    pub const SAVE_LABEL: Self = Self::new("save label", "save labels");
    pub const MATCHING_GAME: Self = Self::new("matching game", "matching games");
    pub const CHANGED_GAME: Self = Self::new("changed game", "changed games");
    pub const COMMIT: Self = Self::new("commit", "commits");
    pub const CONFLICT: Self = Self::new("conflict", "conflicts");
}

/// Formats a count with natural singular/plural wording (eliminates robotic `(s)` suffixes).
pub fn plural(count: usize, noun: Noun) -> String {
    if count == 1 {
        format!("1 {}", noun.singular)
    } else {
        format!("{count} {}", noun.plural)
    }
}

/// Natural "3 hours ago" style rendering of a Unix timestamp relative to `now_unix`.
pub fn relative_time_human_from(unix: i64, now_unix: i64) -> String {
    if unix <= 0 {
        return String::new();
    }
    let secs = (now_unix - unix).max(0) as usize;
    match secs {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} ago", plural(secs / 3600, Noun::HOUR)),
        86_400..=2_591_999 => format!("{} ago", plural(secs / 86_400, Noun::DAY)),
        _ => format!("{} ago", plural(secs / 2_592_000, Noun::MONTH)),
    }
}

/// Natural "3 hours ago" style rendering of a Unix timestamp relative to current UTC time.
pub fn relative_time_human(unix: i64) -> String {
    relative_time_human_from(unix, Utc::now().timestamp())
}

/// Turns an internal git commit subject into clean, player-friendly text.
pub fn humanize_commit_subject(message: &str) -> String {
    let base = message.split(" [Label:").next().unwrap_or(message).trim();
    if let Some(rest) = base.strip_prefix("Sync ") {
        if let Some((count, _)) = rest.split_once(" game save folder") {
            let n = count.trim().parse::<usize>().ok();
            return match n {
                Some(c) => format!("Snapshot ({})", plural(c, Noun::GAME)),
                None => "Snapshot".to_string(),
            };
        }
        return "Snapshot".to_string();
    }
    if let Some(rest) = base.strip_prefix("Rollback ") {
        let short = rest.rsplit(' ').next().unwrap_or("").trim();
        return if short.is_empty() {
            "Restored an earlier snapshot".to_string()
        } else {
            format!("Restored snapshot {short}")
        };
    }
    if let Some(rest) = base.strip_prefix("Kept trial of ") {
        // Strip raw ISO timestamp prefix if present (e.g. `2026-12-01 20:46:48 +0100 · Name`)
        let clean = rest.split_once(" · ").map_or(rest, |(_, after)| after);
        return format!("Kept from trial: {clean}");
    }
    if let Some(rest) = base.strip_prefix("Purge non-") {
        let kind = rest.split(' ').next().unwrap_or("extra");
        return format!("Cleaned non-{kind} files");
    }
    if base.starts_with("Combine saves") {
        return "Combined with saves from another PC".to_string();
    }
    if base.starts_with("Switch ") || base.starts_with("Create profile") {
        return base.to_string();
    }
    base.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plural_formats_singular_zero_and_plural_counts_cleanly() {
        assert_eq!(plural(0, Noun::DAY), "0 days");
        assert_eq!(plural(1, Noun::DAY), "1 day");
        assert_eq!(plural(4, Noun::DAY), "4 days");
        assert_eq!(plural(1, Noun::FILE), "1 file");
        assert_eq!(plural(2, Noun::FILE), "2 files");
    }

    #[test]
    fn relative_time_human_from_formats_all_age_buckets() {
        let now = 1_700_000_000_i64;
        assert_eq!(relative_time_human_from(0, now), "");
        assert_eq!(relative_time_human_from(now - 30, now), "just now");
        assert_eq!(relative_time_human_from(now - 300, now), "5 min ago");
        assert_eq!(relative_time_human_from(now - 3600, now), "1 hr ago");
        assert_eq!(relative_time_human_from(now - 7200, now), "2 hrs ago");
        assert_eq!(relative_time_human_from(now - 86_400, now), "1 day ago");
        assert_eq!(
            relative_time_human_from(now - 3 * 86_400, now),
            "3 days ago"
        );
        assert_eq!(
            relative_time_human_from(now - 2 * 2_592_000, now),
            "2 months ago"
        );
    }

    #[test]
    fn humanize_commit_subject_strips_internal_jargon_and_raw_timestamps() {
        assert_eq!(humanize_commit_subject("Sync steam/elden_ring"), "Snapshot");
        assert_eq!(
            humanize_commit_subject("Sync 3 game save folder(s) [Label: Boss]"),
            "Snapshot (3 games)"
        );
        assert_eq!(
            humanize_commit_subject(
                "Kept trial of 2026-12-01 20:46:48 +0100 · Found old saves again (5d15b8a)"
            ),
            "Kept from trial: Found old saves again (5d15b8a)"
        );
        assert_eq!(
            humanize_commit_subject("Rollback steam/elden_ring to eaeae75"),
            "Restored snapshot eaeae75"
        );
    }
}
