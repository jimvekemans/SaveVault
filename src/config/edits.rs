//! What a job changed in the settings, put onto the settings as they are when it ends.
//!
//! A job works on a copy of the settings for seconds or minutes. Meanwhile the player may add
//! a game, move a save folder or switch protection off, and another window or a cron run may
//! save the file. Storing the job's copy over all that would undo it, and keeping the other
//! copy would lose what the job recorded. `ConfigEdits::between(&base, &edited)` notes only
//! what `edited` changed since `base`; `apply_to(&mut current)` puts exactly that onto
//! `current`.
//!
//! # Merge rules
//!
//! A field the job did not change is never touched. A field it changed is set to the job's
//! value when `current` still has the base value (nobody else changed it) or already has the
//! job's value. When both changed it, the field's owner decides:
//!
//! - bookkeeping belongs to the **job** and its value wins: sync state, trial, version state,
//!   last sync status and time, the active profile, the version checkpoints;
//! - what the player typed belongs to the **user** and `current` wins: names, folders,
//!   excludes, switches, labels, categories, the settings.
//!
//! Lists are merged per item, never as a whole: an item the job added is added unless
//! `current` has it, an item the job removed is removed, an item both sides changed follows
//! the list's owner. An item that `current` removed is not brought back by the job's changes
//! to it. Games are merged per field: the game's own fields are the rows of the table in
//! [`game_edits`], the sync state and version state per field again.
//!
//! The order of a list follows `current`. If the job reordered it (and `current` did not),
//! the job's order is applied.
//!
//! The same rules read the other way round for what the player typed in a window that saves
//! onto a file a command has saved meanwhile (`apply_as(Owner::User, ..)`): there the edits are
//! the player's, so typed fields take the edited value (the player is typing now, and a value
//! that reverted right after it was typed would be worse than losing the command's) and
//! bookkeeping stays what the file says (a command recorded it).
//!
//! Every field of `AppConfig`, `GameEntry`, `GameSyncState` and `GameVersionState` is named in
//! exactly one list of its `record_fields!` call. A new field does not compile until it has a
//! rule.

use crate::cloud_storage::CloudStorageSettings;
use crate::models::{
    AppConfig, FinishedTrial, GameEntry, GameId, GameSyncState, GameVersionState,
    ProviderLibraryConfig, SaveProfile, SaveRoot, SaveStateLabel, VersionCheckpoint,
};
use crate::tombstones::Tombstone;
use std::sync::Arc;

/// Who a field belongs to when the edits and the copy they are put onto both changed it.
/// Also who made a set of edits: where the two agree the edited value wins, otherwise the
/// other copy's does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// Bookkeeping: a job's value wins.
    Job,
    /// Typed by the player: the player's value wins.
    User,
}

/// Puts one change onto a `T`; the `Owner` is who made the edits it belongs to.
type Apply<T> = Arc<dyn Fn(&mut T, Owner) + Send + Sync>;
type Slot<T, V> = fn(&mut T) -> &mut V;

/// One change, ready to be put onto a `T`.
struct Edit<T> {
    /// Names what it changes, for logs and tests: `games/steam:x/save_dir`.
    fields: Vec<String>,
    apply: Apply<T>,
}

impl<T> Clone for Edit<T> {
    fn clone(&self) -> Self {
        Self {
            fields: self.fields.clone(),
            apply: Arc::clone(&self.apply),
        }
    }
}

/// A field's name and whose it is.
#[derive(Clone, Copy)]
struct Field {
    name: &'static str,
    owner: Owner,
}

/// The value of one field in the base and in the edited copy.
struct Pair<'a, V> {
    base: &'a V,
    edited: &'a V,
}

/// The changes found so far in one struct.
struct Collector<T> {
    edits: Vec<Edit<T>>,
}

impl<T: 'static> Collector<T> {
    fn new() -> Self {
        Self { edits: Vec::new() }
    }

    /// A field changed as a whole: see the module docs for what wins.
    fn field<V>(&mut self, field: Field, pair: Pair<'_, V>, slot: Slot<T, V>)
    where
        V: Clone + PartialEq + Send + Sync + 'static,
    {
        if pair.base != pair.edited {
            self.edits.push(replace(
                field.name,
                field.owner,
                (pair.base.clone(), pair.edited.clone()),
                slot,
            ));
        }
    }

    /// A struct inside this one, merged field by field.
    fn nested<S: 'static>(
        &mut self,
        name: &str,
        inner: Vec<Edit<S>>,
        slot: Slot<T, S>,
    ) {
        if inner.is_empty() {
            return;
        }
        let fields = inner
            .iter()
            .flat_map(|edit| edit.fields.iter().map(|f| format!("{name}.{f}")))
            .collect();
        self.edits.push(Edit {
            fields,
            apply: Arc::new(move |target: &mut T, by: Owner| {
                let inner_target = slot(target);
                for edit in &inner {
                    (edit.apply)(inner_target, by);
                }
            }),
        });
    }

    /// A list inside this one, merged per item.
    fn list<K, I>(&mut self, name: &str, list: ListEdits<K, I>, slot: Slot<T, Vec<I>>)
    where
        K: Clone + PartialEq + Send + Sync + 'static,
        I: Clone + PartialEq + Send + Sync + 'static,
    {
        if list.is_empty() {
            return;
        }
        self.edits.push(Edit {
            fields: list.describe(name),
            apply: Arc::new(move |target: &mut T, by: Owner| {
                list.apply_to(slot(target), by)
            }),
        });
    }
}

/// `from` became `to`.
fn replace<T, V>(
    name: &str,
    owner: Owner,
    (from, to): (V, V),
    slot: Slot<T, V>,
) -> Edit<T>
where
    T: 'static,
    V: Clone + PartialEq + Send + Sync + 'static,
{
    Edit {
        fields: vec![name.to_string()],
        apply: Arc::new(move |target: &mut T, by: Owner| {
            let current = slot(target);
            if *current == from || owner == by {
                *current = to.clone();
            }
        }),
    }
}

/// How to read one kind of list.
struct ListKind<K, I> {
    key: fn(&I) -> K,
    /// Who wins when the edits and `current` both changed one item, or both added one.
    owner: Owner,
    /// What changed inside an item that is in both copies.
    inside: ItemChanges<I>,
}

enum ItemChanges<I> {
    /// The item is replaced as a whole.
    Whole,
    /// The item is merged field by field.
    PerField(fn(&I, &I) -> Vec<Edit<I>>),
}

/// What a job did to a list: items added, removed and changed, and the order it left them in.
struct ListEdits<K, I> {
    key: fn(&I) -> K,
    owner: Owner,
    added: Vec<I>,
    removed: Vec<K>,
    changed: Vec<(K, Vec<Edit<I>>)>,
    order: Option<Reordering<K>>,
}

/// The keys both copies hold, in the order the base had them and the job left them.
struct Reordering<K> {
    was: Vec<K>,
    now: Vec<K>,
}

impl<K, I> ListEdits<K, I>
where
    K: Clone + PartialEq + Send + Sync + 'static,
    I: Clone + PartialEq + Send + Sync + 'static,
{
    fn between(kind: ListKind<K, I>, base: &[I], edited: &[I]) -> Self {
        let key = kind.key;
        let mut found = Self {
            key,
            owner: kind.owner,
            added: Vec::new(),
            removed: Vec::new(),
            changed: Vec::new(),
            order: None,
        };
        for item in edited {
            match base.iter().find(|before| key(before) == key(item)) {
                None => found.added.push(item.clone()),
                Some(before) if before != item => {
                    let edits = found.inside_item(&kind.inside, before, item);
                    found.changed.push((key(item), edits));
                }
                Some(_) => {}
            }
        }
        found.removed = base
            .iter()
            .map(key)
            .filter(|k| !edited.iter().any(|item| key(item) == *k))
            .collect();
        found.order = found.reordering(base, edited);
        found
    }

    fn inside_item(
        &self,
        inside: &ItemChanges<I>,
        before: &I,
        after: &I,
    ) -> Vec<Edit<I>> {
        match inside {
            ItemChanges::Whole => {
                let whole: Slot<I, I> = |item| item;
                vec![replace(
                    "item",
                    self.owner,
                    (before.clone(), after.clone()),
                    whole,
                )]
            }
            ItemChanges::PerField(read) => read(before, after),
        }
    }

    fn reordering(&self, base: &[I], edited: &[I]) -> Option<Reordering<K>> {
        let key = self.key;
        let in_both = |items: &[I], other: &[I]| -> Vec<K> {
            items
                .iter()
                .map(key)
                .filter(|k| other.iter().any(|item| key(item) == *k))
                .collect()
        };
        let (was, now) = (in_both(base, edited), in_both(edited, base));
        (was != now).then_some(Reordering { was, now })
    }

    fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.changed.is_empty()
            && self.order.is_none()
    }

    fn describe(&self, name: &str) -> Vec<String> {
        let mut fields = Vec::new();
        fields.extend(self.added.iter().map(|_| format!("{name}: item added")));
        fields.extend(self.removed.iter().map(|_| format!("{name}: item removed")));
        for (_, edits) in &self.changed {
            fields.extend(
                edits
                    .iter()
                    .flat_map(|edit| edit.fields.iter().map(|f| format!("{name}.{f}"))),
            );
        }
        if self.order.is_some() {
            fields.push(format!("{name}: order"));
        }
        fields
    }

    fn apply_to(&self, current: &mut Vec<I>, by: Owner) {
        let key = self.key;
        current.retain(|item| !self.removed.contains(&key(item)));
        for (changed_key, edits) in &self.changed {
            if let Some(item) =
                current.iter_mut().find(|item| key(item) == *changed_key)
            {
                edits.iter().for_each(|edit| (edit.apply)(item, by));
            }
        }
        for added in &self.added {
            match current.iter().position(|item| key(item) == key(added)) {
                None => current.push(added.clone()),
                Some(at) if self.owner == by => current[at] = added.clone(),
                Some(_) => {}
            }
        }
        self.put_in_order(current);
    }

    /// The job's order, unless `current` was reordered by someone else meanwhile.
    fn put_in_order(&self, current: &mut [I]) {
        let (Some(order), key) = (&self.order, self.key) else {
            return;
        };
        let present: Vec<K> = current
            .iter()
            .map(key)
            .filter(|k| order.was.contains(k))
            .collect();
        let expected: Vec<K> = order
            .was
            .iter()
            .filter(|k| present.contains(k))
            .cloned()
            .collect();
        if present != expected {
            return;
        }
        current.sort_by_key(|item| {
            let wanted = key(item);
            order
                .now
                .iter()
                .position(|k| *k == wanted)
                .unwrap_or(usize::MAX)
        });
    }
}

/// Names every field of `$ty` in exactly one list and records the changes of the listed
/// ones: `user` fields belong to the player, `job` fields to the job, `special` fields are
/// recorded by hand next to the call. A field of `$ty` in no list does not compile.
macro_rules! record_fields {
    (
        $edits:ident, $ty:ident, $base:ident, $edited:ident,
        user: [$($user:ident),* $(,)?],
        job: [$($job:ident),* $(,)?],
        special: [$($special:ident),* $(,)?] $(,)?
    ) => {
        let $ty { $($user: _,)* $($job: _,)* $($special: _,)* } = $base;
        $(
            $edits.field(
                Field { name: stringify!($user), owner: Owner::User },
                Pair { base: &$base.$user, edited: &$edited.$user },
                |target: &mut $ty| &mut target.$user,
            );
        )*
        $(
            $edits.field(
                Field { name: stringify!($job), owner: Owner::Job },
                Pair { base: &$base.$job, edited: &$edited.$job },
                |target: &mut $ty| &mut target.$job,
            );
        )*
    };
}

/// What `edited` changed in a game since `base`, field by field.
fn game_edits(base: &GameEntry, edited: &GameEntry) -> Vec<Edit<GameEntry>> {
    let mut edits = Collector::<GameEntry>::new();
    record_fields!(
        edits, GameEntry, base, edited,
        user: [
            name, game_slug, provider, app_id, install_dir, save_dir, enabled,
            sync_selection, sync_rate_override, sync_across_providers, prefix_dir,
            library_root, save_dir_template, exclude_globs, detection, main_profile_name,
            main_profile_renamed_at,
            mod_sources, backup_on_exit, registry_keys, retroarch,
            primary_steam_account_id, primary_root_enabled, favorite, categories,
            version_tracking, manual_version,
        ],
        job: [
            last_synced_at, last_sync_status, active_save_label, active_profile, trial,
        ],
        special: [id, extra_roots, profiles, sync_state, trial_history, version_state],
    );
    // The id names the game: it is what the edits are filed under, and never changes.
    edits.list(
        "extra_roots",
        ListEdits::between(
            ListKind {
                key: |root: &SaveRoot| root.id.clone(),
                owner: Owner::User,
                inside: ItemChanges::Whole,
            },
            &base.extra_roots,
            &edited.extra_roots,
        ),
        |game| &mut game.extra_roots,
    );
    edits.list(
        "profiles",
        ListEdits::between(
            ListKind {
                key: |profile: &SaveProfile| profile.id.clone(),
                owner: Owner::User,
                inside: ItemChanges::Whole,
            },
            &base.profiles,
            &edited.profiles,
        ),
        |game| &mut game.profiles,
    );
    edits.list(
        "trial_history",
        ListEdits::between(
            ListKind {
                key: |trial: &FinishedTrial| trial.id.clone(),
                owner: Owner::Job,
                inside: ItemChanges::Whole,
            },
            &base.trial_history,
            &edited.trial_history,
        ),
        |game| &mut game.trial_history,
    );
    edits.nested(
        "sync_state",
        sync_state_edits(&base.sync_state, &edited.sync_state),
        |game| &mut game.sync_state,
    );
    edits.nested(
        "version_state",
        version_state_edits(&base.version_state, &edited.version_state),
        |game| &mut game.version_state,
    );
    edits.edits
}

fn sync_state_edits(
    base: &GameSyncState,
    edited: &GameSyncState,
) -> Vec<Edit<GameSyncState>> {
    let mut edits = Collector::<GameSyncState>::new();
    record_fields!(
        edits, GameSyncState, base, edited,
        user: [],
        job: [
            live_fingerprint, mirror_digest, conflict, last_played_at,
            interrupted_restore,
        ],
        special: [],
    );
    edits.edits
}

fn cloud_storage_edits(
    base: &CloudStorageSettings,
    edited: &CloudStorageSettings,
) -> Vec<Edit<CloudStorageSettings>> {
    let mut edits = Collector::<CloudStorageSettings>::new();
    record_fields!(
        edits, CloudStorageSettings, base, edited,
        user: [account, schedule, keep, google_client],
        job: [last_backup, last_checked_at],
        special: [],
    );
    edits.edits
}

fn version_state_edits(
    base: &GameVersionState,
    edited: &GameVersionState,
) -> Vec<Edit<GameVersionState>> {
    let mut edits = Collector::<GameVersionState>::new();
    record_fields!(
        edits, GameVersionState, base, edited,
        user: [],
        job: [installed, saves_written_by, installed_seen_at],
        special: [],
    );
    edits.edits
}

/// What a job changed in the settings: [`between`](Self::between) finds it,
/// [`apply_to`](Self::apply_to) puts it onto the settings as they are now.
#[derive(Clone)]
pub struct ConfigEdits {
    edits: Vec<Edit<AppConfig>>,
}

impl std::fmt::Debug for ConfigEdits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.changed_fields()).finish()
    }
}

impl ConfigEdits {
    /// What `edited` changed since `base`.
    pub fn between(base: &AppConfig, edited: &AppConfig) -> Self {
        let mut edits = Collector::<AppConfig>::new();
        record_fields!(
            edits, AppConfig, base, edited,
            user: [
                repo_name, local_repo_path, auth, global_sync_rate, split_large_saves,
                lfs_warning_threshold_mb, chunk_size_mb, theme_mode, sync_enabled,
                run_on_system_startup, machine_name, auto_update_detection_db,
                auto_track_new_games, backup_on_game_exit, safety_backups,
                safety_backup_keep, global_exclude_globs, conflict_policy,
                include_config_roots, onboarding_done, custom_remote_url,
                default_kbm_profile, retroarch_binary, mouse_keyboard_controls, layout, find_declined_games,
                steam_account_labels, ui_scale, public_remote_confirmed,
            ],
            job: [schema_version, separate_folder_per_provider],
            special: [
                games, provider_libraries, save_state_labels, version_checkpoints,
                categories, ignored_game_ids, catalog_tombstones, cloud_storage,
            ],
        );
        edits.nested(
            "cloud_storage",
            cloud_storage_edits(&base.cloud_storage, &edited.cloud_storage),
            |config| &mut config.cloud_storage,
        );
        edits.list(
            "games",
            ListEdits::between(
                ListKind {
                    key: |game: &GameEntry| game.id.clone(),
                    owner: Owner::User,
                    inside: ItemChanges::PerField(game_edits),
                },
                &base.games,
                &edited.games,
            ),
            |config| &mut config.games,
        );
        edits.list(
            "provider_libraries",
            ListEdits::between(
                ListKind {
                    key: |library: &ProviderLibraryConfig| library.provider,
                    owner: Owner::User,
                    inside: ItemChanges::Whole,
                },
                &base.provider_libraries,
                &edited.provider_libraries,
            ),
            |config| &mut config.provider_libraries,
        );
        edits.list(
            "save_state_labels",
            ListEdits::between(
                ListKind {
                    key: |label: &SaveStateLabel| {
                        (label.game_id.clone(), label.commit_hash.clone())
                    },
                    owner: Owner::User,
                    inside: ItemChanges::Whole,
                },
                &base.save_state_labels,
                &edited.save_state_labels,
            ),
            |config| &mut config.save_state_labels,
        );
        edits.list(
            "version_checkpoints",
            ListEdits::between(
                ListKind {
                    key: |checkpoint: &VersionCheckpoint| {
                        (
                            checkpoint.game_id.clone(),
                            checkpoint.profile_id.clone(),
                            checkpoint.version.key.clone(),
                        )
                    },
                    owner: Owner::Job,
                    inside: ItemChanges::Whole,
                },
                &base.version_checkpoints,
                &edited.version_checkpoints,
            ),
            |config| &mut config.version_checkpoints,
        );
        edits.list(
            "categories",
            ListEdits::between(
                ListKind {
                    key: |category: &String| category.to_lowercase(),
                    owner: Owner::User,
                    inside: ItemChanges::Whole,
                },
                &base.categories,
                &edited.categories,
            ),
            |config| &mut config.categories,
        );
        edits.list(
            "catalog_tombstones",
            ListEdits::between(
                ListKind {
                    key: |tombstone: &Tombstone| tombstone.item.clone(),
                    owner: Owner::Job,
                    inside: ItemChanges::Whole,
                },
                &base.catalog_tombstones,
                &edited.catalog_tombstones,
            ),
            |config| &mut config.catalog_tombstones,
        );
        edits.list(
            "ignored_game_ids",
            ListEdits::between(
                ListKind {
                    key: |id: &GameId| id.clone(),
                    owner: Owner::User,
                    inside: ItemChanges::Whole,
                },
                &base.ignored_game_ids,
                &edited.ignored_game_ids,
            ),
            |config| &mut config.ignored_game_ids,
        );
        Self { edits: edits.edits }
    }

    /// Puts a job's changes onto `current`, which may have changed in other ways since the
    /// base: bookkeeping the job changed is the job's, what the player typed stays theirs.
    pub fn apply_to(&self, current: &mut AppConfig) {
        self.apply_as(Owner::Job, current);
    }

    /// Puts the changes onto `current` as the changes of `author`: where both changed a
    /// field, the field's owner decides, and the edited value wins when the owner is the
    /// author. `Owner::User` is a window saving what the player typed onto a file that a
    /// command may have saved meanwhile.
    pub fn apply_as(&self, author: Owner, current: &mut AppConfig) {
        for edit in &self.edits {
            (edit.apply)(current, author);
        }
    }

    /// True when the edited copy was the base.
    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    /// What changed, for logs and tests: `games: item added`, `repo_name`,
    /// `sync_state.mirror_digest`.
    pub fn changed_fields(&self) -> Vec<String> {
        self.edits
            .iter()
            .flat_map(|edit| edit.fields.iter().cloned())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::default_config;
    use crate::models::{
        ConflictInfo, GameVersion, InterruptedRestore, Provider, SaveRoot, VersionKey,
        VersionSource,
    };
    use chrono::Utc;
    use std::path::PathBuf;

    fn game(name: &str) -> GameEntry {
        GameEntry {
            id: GameId::new(format!("steam:{}", name.to_lowercase())),
            name: name.to_string(),
            game_slug: name.to_lowercase(),
            provider: Provider::Steam,
            save_dir: PathBuf::from(format!("/saves/{name}")),
            enabled: true,
            ..Default::default()
        }
    }

    fn config_with(names: &[&str]) -> AppConfig {
        let mut config = default_config();
        config.games = names.iter().map(|name| game(name)).collect();
        config
    }

    fn merged(base: &AppConfig, job: &AppConfig, current: &AppConfig) -> AppConfig {
        let mut result = current.clone();
        ConfigEdits::between(base, job).apply_to(&mut result);
        result
    }

    fn ids(config: &AppConfig) -> Vec<&str> {
        config.games.iter().map(|g| g.id.as_str()).collect()
    }

    fn label(game: &str, commit: &str, text: &str) -> SaveStateLabel {
        SaveStateLabel {
            game_id: GameId::new(game),
            commit_hash: commit.to_string(),
            label: text.to_string(),
            created_at: Utc::now(),
        }
    }

    fn checkpoint(game: &str, version: &str, commit: &str) -> VersionCheckpoint {
        VersionCheckpoint {
            game_id: GameId::new(game),
            profile_id: String::new(),
            version: GameVersion {
                key: VersionKey::new(version),
                name: version.to_string(),
                source: VersionSource::Manual,
            },
            commit_hash: commit.to_string(),
            pinned_at: Utc::now(),
            machine: None,
        }
    }

    #[test]
    fn a_copy_that_changed_nothing_has_no_edits_and_leaves_the_current_copy_alone() {
        let base = config_with(&["Alpha"]);
        let mut current = base.clone();
        current.games[0].save_dir = PathBuf::from("/moved");

        let edits = ConfigEdits::between(&base, &base.clone());

        assert!(edits.is_empty());
        let before = current.clone();
        edits.apply_to(&mut current);
        assert_eq!(current, before);
    }

    #[test]
    fn what_the_player_typed_during_a_job_survives_what_the_job_recorded() {
        let base = config_with(&["Alpha", "Beta"]);
        let mut job = base.clone();
        job.games[0].last_sync_status = Some("Synced".into());
        job.games[0].sync_state.mirror_digest = Some("digest".into());
        job.version_checkpoints
            .push(checkpoint("steam:alpha", "1.0", "abc"));
        let mut current = base.clone();
        current.games[0].save_dir = PathBuf::from("/new/folder");
        current.games[0].exclude_globs = vec!["*.log".into()];
        current.games[1].enabled = false;
        current.games.push(game("Gamma"));
        current.sync_enabled = true;

        let result = merged(&base, &job, &current);

        assert_eq!(result.games[0].save_dir, PathBuf::from("/new/folder"));
        assert_eq!(result.games[0].exclude_globs, ["*.log"]);
        assert!(!result.games[1].enabled);
        assert_eq!(ids(&result), ["steam:alpha", "steam:beta", "steam:gamma"]);
        assert!(result.sync_enabled);
        assert_eq!(result.games[0].last_sync_status.as_deref(), Some("Synced"));
        assert_eq!(
            result.games[0].sync_state.mirror_digest.as_deref(),
            Some("digest")
        );
        assert_eq!(result.version_checkpoints.len(), 1);
    }

    /// Both sides changed the same field: bookkeeping is the job's, typing is the player's.
    #[test]
    fn when_both_changed_a_field_the_owner_of_that_field_wins() {
        let base = config_with(&["Alpha"]);
        let mut job = base.clone();
        let mut current = base.clone();
        {
            let (j, c) = (&mut job.games[0], &mut current.games[0]);
            j.save_dir = PathBuf::from("/job");
            c.save_dir = PathBuf::from("/user");
            j.enabled = false;
            c.enabled = true;
            c.enabled = false;
            j.name = "Job name".into();
            c.name = "User name".into();
            j.last_sync_status = Some("job".into());
            c.last_sync_status = Some("user".into());
            j.active_profile = "alt".into();
            c.active_profile = "other".into();
            j.sync_state.live_fingerprint = Some("job".into());
            c.sync_state.live_fingerprint = Some("user".into());
            j.sync_state.interrupted_restore = Some(InterruptedRestore {
                noticed_at: Utc::now(),
                message: "job".into(),
            });
            j.sync_state.conflict = Some(ConflictInfo {
                detected_at: Utc::now(),
                cloud_commit: "abc".into(),
                cloud_machine: None,
                cloud_time: None,
            });
            j.version_state.installed_seen_at = Some(Utc::now());
        }
        job.separate_folder_per_provider = !base.separate_folder_per_provider;
        current.separate_folder_per_provider = base.separate_folder_per_provider;
        job.machine_name = "job-pc".into();
        current.machine_name = "my-pc".into();

        let result = merged(&base, &job, &current);

        let game = &result.games[0];
        assert_eq!(game.save_dir, PathBuf::from("/user"));
        assert_eq!(game.name, "User name");
        assert_eq!(game.last_sync_status.as_deref(), Some("job"));
        assert_eq!(game.active_profile, "alt");
        assert_eq!(game.sync_state.live_fingerprint.as_deref(), Some("job"));
        assert!(game.sync_state.interrupted_restore.is_some());
        assert!(game.sync_state.conflict.is_some());
        assert!(game.version_state.installed_seen_at.is_some());
        assert_eq!(
            result.separate_folder_per_provider,
            !base.separate_folder_per_provider
        );
        assert_eq!(result.machine_name, "my-pc");
    }

    #[test]
    fn a_game_the_job_removed_is_removed_and_one_the_player_removed_stays_removed() {
        let base = config_with(&["Alpha", "Beta", "Gamma"]);
        let mut job = base.clone();
        job.games.retain(|g| g.id != "steam:alpha");
        job.games[0].last_sync_status = Some("Synced".into());
        let mut current = base.clone();
        current.games.retain(|g| g.id != "steam:gamma");
        current.games[0].save_dir = PathBuf::from("/edited-after-removal");

        let result = merged(&base, &job, &current);

        assert_eq!(ids(&result), ["steam:beta"]);
        assert_eq!(result.games[0].last_sync_status.as_deref(), Some("Synced"));
    }

    #[test]
    fn a_game_the_job_added_comes_after_the_games_the_player_added() {
        let base = config_with(&["Alpha"]);
        let mut job = base.clone();
        job.games.push(game("FromScan"));
        let mut current = base.clone();
        current.games.push(game("ByHand"));

        let result = merged(&base, &job, &current);

        assert_eq!(
            ids(&result),
            ["steam:alpha", "steam:byhand", "steam:fromscan"]
        );
    }

    #[test]
    fn a_game_added_by_both_keeps_the_players_version() {
        let base = config_with(&[]);
        let mut job = base.clone();
        job.games.push(game("Same"));
        let mut current = base.clone();
        let mut typed = game("Same");
        typed.save_dir = PathBuf::from("/typed");
        current.games.push(typed);

        let result = merged(&base, &job, &current);

        assert_eq!(result.games.len(), 1);
        assert_eq!(result.games[0].save_dir, PathBuf::from("/typed"));
    }

    #[test]
    fn the_players_order_of_games_wins_and_the_jobs_applies_when_the_player_did_not_sort()
     {
        let base = config_with(&["Alpha", "Beta", "Gamma"]);
        let mut job = base.clone();
        job.games.reverse();
        let untouched = base.clone();
        let mut sorted_by_player = base.clone();
        sorted_by_player.games.swap(0, 1);

        let followed_job = merged(&base, &job, &untouched);
        let kept_player = merged(&base, &job, &sorted_by_player);

        assert_eq!(
            ids(&followed_job),
            ["steam:gamma", "steam:beta", "steam:alpha"]
        );
        assert_eq!(
            ids(&kept_player),
            ["steam:beta", "steam:alpha", "steam:gamma"]
        );
    }

    #[test]
    fn labels_and_checkpoints_merge_per_item() {
        let mut base = config_with(&["Alpha"]);
        base.save_state_labels = vec![
            label("steam:alpha", "aaa", "boss"),
            label("steam:alpha", "bbb", "old"),
        ];
        base.version_checkpoints = vec![checkpoint("steam:alpha", "1.0", "c1")];
        let mut job = base.clone();
        job.save_state_labels.retain(|l| l.commit_hash != "bbb");
        job.save_state_labels
            .push(label("steam:alpha", "ccc", "from cloud"));
        job.version_checkpoints[0].commit_hash = "c2".into();
        job.version_checkpoints
            .push(checkpoint("steam:alpha", "2.0", "c3"));
        let mut current = base.clone();
        current.save_state_labels[0].label = "boss (typed)".into();
        current
            .save_state_labels
            .push(label("steam:alpha", "ddd", "typed"));

        let result = merged(&base, &job, &current);

        let texts: Vec<&str> = result
            .save_state_labels
            .iter()
            .map(|l| l.label.as_str())
            .collect();
        assert_eq!(texts, ["boss (typed)", "typed", "from cloud"]);
        let pinned: Vec<&str> = result
            .version_checkpoints
            .iter()
            .map(|c| c.commit_hash.as_str())
            .collect();
        assert_eq!(pinned, ["c2", "c3"]);
    }

    #[test]
    fn checkpoints_pinned_by_a_job_are_kept_even_when_the_player_changed_the_game_list()
    {
        let base = config_with(&["Alpha"]);
        let mut job = base.clone();
        job.version_checkpoints
            .push(checkpoint("steam:alpha", "1.0", "c1"));
        let mut current = base.clone();
        current.games[0].exclude_globs = vec!["*.log".into()];

        let result = merged(&base, &job, &current);

        assert_eq!(
            result.version_checkpoints.len(),
            1,
            "REQ-42: pinned versions stay"
        );
        assert_eq!(result.games[0].exclude_globs, ["*.log"]);
    }

    #[test]
    fn categories_and_ignored_games_are_merged_as_sets() {
        let mut base = config_with(&["Alpha"]);
        base.categories = vec!["RPG".into()];
        let mut job = base.clone();
        job.categories.push("Co-op".into());
        job.ignored_game_ids.push(GameId::new("steam:gone"));
        let mut current = base.clone();
        current.categories.push("co-OP".into());
        current.categories.push("Indie".into());
        current.ignored_game_ids.push(GameId::new("steam:declined"));

        let result = merged(&base, &job, &current);

        assert_eq!(result.categories, ["RPG", "co-OP", "Indie"]);
        assert_eq!(
            result.ignored_game_ids,
            [GameId::new("steam:declined"), GameId::new("steam:gone")]
        );
    }

    #[test]
    fn profiles_extra_roots_and_finished_trials_merge_inside_a_game() {
        use crate::models::{FinishedTrial, SaveProfile};
        let base = config_with(&["Alpha"]);
        let mut job = base.clone();
        job.games[0].trial_history.push(FinishedTrial {
            id: "t1".into(),
            started_at: Utc::now(),
            ended_at: Utc::now(),
            source_label: "older".into(),
            outcome: "reverted".into(),
            checkpoints: Vec::new(),
        });
        job.games[0].profiles.push(SaveProfile {
            id: "made-by-job".into(),
            name: "Job".into(),
            note: String::new(),
            created_at: Utc::now(),
            renamed_at: None,
        });
        let mut current = base.clone();
        current.games[0].profiles.push(SaveProfile {
            id: "made-by-hand".into(),
            name: "Hand".into(),
            note: String::new(),
            created_at: Utc::now(),
            renamed_at: None,
        });
        current.games[0].extra_roots.push(SaveRoot {
            id: "cfg".into(),
            label: "Config".into(),
            ..Default::default()
        });

        let result = merged(&base, &job, &current);

        let game = &result.games[0];
        let profiles: Vec<&str> = game.profiles.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(profiles, ["made-by-hand", "made-by-job"]);
        assert_eq!(game.trial_history.len(), 1);
        assert_eq!(game.extra_roots.len(), 1);
    }

    /// The window saves what the player typed onto a file a command saved meanwhile: the
    /// edits are the player's, so typing wins and the command's bookkeeping stays.
    #[test]
    fn typed_edits_win_the_fields_the_player_owns_and_leave_a_commands_bookkeeping() {
        let base = config_with(&["Alpha"]);
        let mut typed = base.clone();
        typed.games[0].save_dir = PathBuf::from("/typed");
        typed.games[0].last_sync_status = Some("typed".into());
        typed.games[0].sync_state.mirror_digest = Some("typed".into());
        typed.categories.push("rpg".into());
        typed.games.push(GameEntry {
            save_dir: PathBuf::from("/typed/beta"),
            ..game("Beta")
        });
        let mut file = base.clone();
        file.games[0].save_dir = PathBuf::from("/command");
        file.games[0].last_sync_status = Some("command".into());
        file.games[0].sync_state.mirror_digest = Some("command".into());
        file.games.push(game("Beta"));
        file.games.push(game("Gamma"));

        let mut result = file.clone();
        ConfigEdits::between(&base, &typed).apply_as(Owner::User, &mut result);

        assert_eq!(result.games[0].save_dir, PathBuf::from("/typed"));
        assert_eq!(result.games[0].last_sync_status.as_deref(), Some("command"));
        assert_eq!(
            result.games[0].sync_state.mirror_digest.as_deref(),
            Some("command")
        );
        assert_eq!(ids(&result), ["steam:alpha", "steam:beta", "steam:gamma"]);
        assert_eq!(
            result.games[1].save_dir,
            PathBuf::from("/typed/beta"),
            "a game both sides added is the player's"
        );
        assert_eq!(result.categories, ["rpg"]);
    }

    #[test]
    fn the_names_of_the_changed_fields_are_listed() {
        let base = config_with(&["Alpha"]);
        let mut edited = base.clone();
        edited.repo_name = "other".into();
        edited.games[0].sync_state.mirror_digest = Some("d".into());
        edited.games.push(game("Beta"));

        let fields = ConfigEdits::between(&base, &edited).changed_fields();

        assert!(fields.contains(&"repo_name".to_string()), "{fields:?}");
        assert!(
            fields.contains(&"games.sync_state.mirror_digest".to_string()),
            "{fields:?}"
        );
        assert!(
            fields.contains(&"games: item added".to_string()),
            "{fields:?}"
        );
    }
}
