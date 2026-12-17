//! What was deleted, so that the other PCs delete it too.
//!
//! The repository catalog (`sgm_repo_metadata.json`) is rebuilt by every PC from its own
//! settings, and every PC adds to its settings what the catalog lists that it lacks. So a
//! profile, a game, a label or a version pin that one PC deleted came back from the next PC
//! that still had it. A tombstone says "this was deleted at this time": whoever reads it
//! removes the item, and an item made or edited after that time (the same name used again)
//! is a new item and stays.
//!
//! Every PC also keeps the tombstones in its own settings (`catalog_tombstones`). An older
//! SaveVault rewrites the catalog without knowing the field and drops them; the PC that
//! deleted the item writes them back with its next catalog.

use crate::models::{GameId, VersionKey};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// How long a tombstone is kept. A PC that was off for longer than this and still has the
/// item brings it back.
const KEEP_FOR: Duration = Duration::days(180);

/// One kind of thing the catalog lists, with what names it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Removed {
    /// A game removed together with its backups.
    Game {
        game_id: GameId,
    },
    Profile {
        game_id: GameId,
        profile_id: String,
    },
    /// A label of one snapshot (the snapshot is gone, or its id changed in a rewrite).
    Label {
        game_id: GameId,
        commit_hash: String,
    },
    /// A version pin whose snapshot is gone or changed its id.
    Checkpoint {
        game_id: GameId,
        profile_id: String,
        version_key: VersionKey,
        commit_hash: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Tombstone {
    #[serde(flatten)]
    pub item: Removed,
    pub deleted_at: DateTime<Utc>,
}

/// Notes that `item` was deleted at `when`. A tombstone already there keeps the later time.
pub fn note_removed(list: &mut Vec<Tombstone>, item: Removed, when: DateTime<Utc>) {
    merge(
        list,
        &[Tombstone {
            item,
            deleted_at: when,
        }],
        when,
    );
}

/// Adds what `incoming` knows to `list` (the later time per item wins) and forgets what is
/// older than [`KEEP_FOR`] at `now`.
pub fn merge(list: &mut Vec<Tombstone>, incoming: &[Tombstone], now: DateTime<Utc>) {
    for tombstone in incoming {
        match list.iter_mut().find(|known| known.item == tombstone.item) {
            Some(known) => {
                known.deleted_at = known.deleted_at.max(tombstone.deleted_at)
            }
            None => list.push(tombstone.clone()),
        }
    }
    list.retain(|tombstone| tombstone.deleted_at > now - KEEP_FOR);
    list.sort();
}

/// True when `item`, made or last edited at `made_at`, was deleted at that time or later.
pub fn is_removed(list: &[Tombstone], item: &Removed, made_at: DateTime<Utc>) -> bool {
    list.iter()
        .any(|known| known.item == *item && known.deleted_at >= made_at)
}

/// True when the game was deleted and nothing says it was made again.
pub fn game_is_removed(list: &[Tombstone], game_id: &GameId) -> bool {
    list.iter().any(
        |known| matches!(&known.item, Removed::Game { game_id: id } if id == game_id),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_800_000_000 + day * 86_400, 0).unwrap()
    }

    fn profile(id: &str) -> Removed {
        Removed::Profile {
            game_id: GameId::new("steam:g"),
            profile_id: id.to_string(),
        }
    }

    #[test]
    fn an_item_made_after_its_tombstone_is_a_new_item() {
        let mut list = Vec::new();
        note_removed(&mut list, profile("alt"), at(10));

        assert!(is_removed(&list, &profile("alt"), at(9)), "older: deleted");
        assert!(
            is_removed(&list, &profile("alt"), at(10)),
            "same moment: deleted"
        );
        assert!(
            !is_removed(&list, &profile("alt"), at(11)),
            "newer: made again"
        );
        assert!(!is_removed(&list, &profile("other"), at(9)));
    }

    #[test]
    fn merging_keeps_the_later_time_per_item_and_forgets_the_old() {
        let mut mine = Vec::new();
        note_removed(&mut mine, profile("alt"), at(10));
        let theirs = vec![
            Tombstone {
                item: profile("alt"),
                deleted_at: at(20),
            },
            Tombstone {
                item: profile("ancient"),
                deleted_at: at(-400),
            },
        ];

        merge(&mut mine, &theirs, at(30));

        assert_eq!(mine.len(), 1, "the 400 day old one is forgotten: {mine:?}");
        assert_eq!(mine[0].deleted_at, at(20));
    }

    #[test]
    fn a_catalog_without_tombstones_reads_and_one_with_them_survives_a_round_trip() {
        let mut list = Vec::new();
        note_removed(&mut list, profile("alt"), at(1));
        note_removed(
            &mut list,
            Removed::Game {
                game_id: GameId::new("steam:gone"),
            },
            at(2),
        );
        note_removed(
            &mut list,
            Removed::Label {
                game_id: GameId::new("steam:g"),
                commit_hash: "abc".into(),
            },
            at(3),
        );
        note_removed(
            &mut list,
            Removed::Checkpoint {
                game_id: GameId::new("steam:g"),
                profile_id: String::new(),
                version_key: VersionKey::new("1.0"),
                commit_hash: "abc".into(),
            },
            at(4),
        );

        let text = serde_json::to_string(&list).unwrap();
        let back: Vec<Tombstone> = serde_json::from_str(&text).unwrap();

        assert_eq!(back, list);
        assert!(text.contains("\"kind\":\"profile\""), "{text}");
        assert!(game_is_removed(&back, &GameId::new("steam:gone")));
        assert!(!game_is_removed(&back, &GameId::new("steam:g")));
    }
}
