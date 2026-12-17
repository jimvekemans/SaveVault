//! Background watcher: notices when tracked games start and stop, and when their save
//! files change, so SaveVault can snapshot right after a play session without being asked.

use crate::detect::version::detect_installed_version_with_meta;
use crate::game_version::provider_roots_for;
use crate::models::GameId;
use crate::models::{AppConfig, GameEntry, Provider, VersionKey, VersionTracking};
use crate::sync_engine::{LiveState, live_state};
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// What is needed to recognise one game's process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameProbe {
    pub id: GameId,
    /// Steam app id, matched against Steam's `AppId=<id>` launcher argument.
    pub steam_app_id: Option<String>,
    /// Install folder with forward slashes and no trailing slash.
    pub install_dir: Option<String>,
    /// Full path to a RetroArch ROM file when launched via `retroarch -L <core> <rom>`.
    pub retroarch_rom: Option<String>,
}

fn normalize(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_string()
}

/// Builds probes for every tracked game that can be recognised.
pub fn probes_for(games: &[GameEntry]) -> Vec<GameProbe> {
    games
        .iter()
        .filter_map(|g| {
            let retroarch_rom = (g.provider == Provider::RetroArch)
                .then(|| {
                    g.retroarch
                        .as_ref()
                        .map(|r| normalize(&r.rom_path.to_string_lossy()))
                })
                .flatten()
                .filter(|p| !p.is_empty());
            let install_dir = g
                .install_dir
                .as_deref()
                .map(|p| normalize(&p.to_string_lossy()))
                .filter(|p| p.len() >= 8);
            let steam_app_id = (g.provider == Provider::Steam)
                .then(|| g.app_id.clone())
                .flatten()
                .filter(|id| !id.is_empty());
            if install_dir.is_none()
                && steam_app_id.is_none()
                && retroarch_rom.is_none()
            {
                return None;
            }
            Some(GameProbe {
                id: g.id.clone(),
                steam_app_id,
                install_dir,
                retroarch_rom,
            })
        })
        .collect()
}

fn looks_like_executable(arg: &str) -> bool {
    let lower = arg.to_ascii_lowercase();
    lower.ends_with(".exe")
        || lower.ends_with(".x86_64")
        || lower.ends_with(".x86")
        || lower.ends_with(".sh")
        || lower.ends_with(".appimage")
        || lower.ends_with(".bin")
}

/// Strips a Windows drive prefix ("Z:/home/..." -> "/home/...").
fn strip_drive(arg: &str) -> &str {
    let bytes = arg.as_bytes();
    if bytes.len() > 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        &arg[2..]
    } else {
        arg
    }
}

fn is_steam_install_helper(args: &[String]) -> bool {
    args.iter().any(|a| {
        a == "Install=1"
            || normalize(a).ends_with("/iscriptevaluator.exe")
            || a.eq_ignore_ascii_case("iscriptevaluator.exe")
    })
}

fn process_matches(probe: &GameProbe, args: &[String]) -> bool {
    if let Some(rom) = &probe.retroarch_rom {
        let exe_is_ra = args
            .first()
            .is_some_and(|a| crate::retroarch::is_retroarch_executable_name(a));
        if exe_is_ra && args.iter().skip(1).any(|a| normalize(a) == *rom) {
            return true;
        }
    }
    if let Some(app_id) = &probe.steam_app_id {
        let needle = format!("AppId={app_id}");
        if args.iter().any(|a| a == &needle) && !is_steam_install_helper(args) {
            return true;
        }
    }
    let Some(install) = &probe.install_dir else {
        return false;
    };
    let prefix = format!("{install}/");
    let tail = install.rsplit('/').next().unwrap_or("");
    let tail_needle = format!("/{tail}/");
    for (i, raw) in args.iter().enumerate() {
        let arg = normalize(raw);
        let arg = strip_drive(&arg);
        // The program itself lives in the install folder…
        if i == 0 && arg.starts_with(&prefix) {
            return true;
        }
        // …or an executable inside it is being launched through Wine / a wrapper.
        if looks_like_executable(arg)
            && (arg.starts_with(&prefix)
                || (tail.len() >= 4 && arg.contains(&tail_needle)))
        {
            return true;
        }
    }
    false
}

/// Returns the ids of games that have a matching process in `cmdlines`.
pub fn running_games(
    probes: &[GameProbe],
    cmdlines: &[Vec<String>],
) -> BTreeSet<GameId> {
    let mut out = BTreeSet::new();
    for args in cmdlines {
        if args.is_empty() {
            continue;
        }
        for probe in probes {
            if !out.contains(&probe.id) && process_matches(probe, args) {
                out.insert(probe.id.clone());
            }
        }
    }
    out
}

/// Reads the command lines of all processes visible to the current user.
pub struct ProcessLister {
    system: Option<System>,
}

impl Default for ProcessLister {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessLister {
    pub fn new() -> Self {
        Self {
            system: System::new().ok(),
        }
    }

    pub fn cmdlines(&mut self) -> Vec<Vec<String>> {
        let Some(system) = self.system.as_mut() else {
            return Vec::new();
        };
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
        );
        let me = std::process::id();
        system
            .processes()
            .iter()
            .filter(|(pid, _)| pid.as_u32() != me)
            .map(|(_, p)| {
                p.cmd()
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<String>>()
            })
            .filter(|args| !args.is_empty())
            .collect()
    }
}

/// A play session boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    Started {
        game_id: GameId,
    },
    Ended {
        game_id: GameId,
        started_at: SystemTime,
    },
}

/// Turns successive "which games are running" observations into start / end events.
/// A game must be absent for `grace` consecutive observations before its session ends,
/// because launchers and anti-cheat wrappers briefly restart processes.
#[derive(Debug, Default)]
pub struct SessionTracker {
    active: HashMap<GameId, (SystemTime, u8)>,
    grace: u8,
}

impl SessionTracker {
    pub fn new(grace: u8) -> Self {
        Self {
            active: HashMap::new(),
            grace,
        }
    }

    pub fn running_ids(&self) -> BTreeSet<GameId> {
        self.active.keys().cloned().collect()
    }

    pub fn update(
        &mut self,
        running: &BTreeSet<GameId>,
        now: SystemTime,
    ) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        for id in running {
            match self.active.get_mut(id) {
                Some(slot) => slot.1 = 0,
                None => {
                    self.active.insert(id.clone(), (now, 0));
                    events.push(SessionEvent::Started {
                        game_id: id.clone(),
                    });
                }
            }
        }
        let mut ended = Vec::new();
        for (id, (started, misses)) in self.active.iter_mut() {
            if running.contains(id) {
                continue;
            }
            *misses += 1;
            if *misses > self.grace {
                ended.push((id.clone(), *started));
            }
        }
        for (id, started_at) in ended {
            self.active.remove(&id);
            events.push(SessionEvent::Ended {
                game_id: id,
                started_at,
            });
        }
        events
    }
}

/// Message from the background watcher to the UI.
#[derive(Debug, Clone)]
pub enum WatchEvent {
    Session(SessionEvent),
    /// Fresh live states for tracked games (used for "new progress" badges).
    LiveStates(HashMap<GameId, LiveState>),
    /// Installed game version changed for a game with version tracking enabled.
    VersionChanged {
        game_id: GameId,
    },
    /// The watcher thread ended by itself and sends nothing more. The window should say so
    /// and start another.
    Stopped {
        reason: String,
    },
}

/// Handle to the background watcher thread.
pub struct WatcherHandle {
    shared: Arc<Mutex<AppConfig>>,
    stop: Arc<AtomicBool>,
}

impl WatcherHandle {
    /// Gives the watcher the latest configuration (call after every change).
    pub fn update_config(&self, config: &AppConfig) {
        if let Ok(mut slot) = self.shared.lock() {
            *slot = config.clone();
        }
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// How often the watcher looks.
#[derive(Debug, Clone, Copy)]
pub struct WatchIntervals {
    /// Running games.
    pub processes: Duration,
    /// Save files and installed game versions.
    pub files: Duration,
}

impl Default for WatchIntervals {
    fn default() -> Self {
        Self {
            processes: Duration::from_secs(4),
            files: Duration::from_secs(20),
        }
    }
}

/// Starts the watcher. `wake` is called after every event so the UI can repaint.
///
/// When the thread ends for any reason but being dropped (a panic, a poisoned lock) the last
/// thing it sends is [`WatchEvent::Stopped`]; a thread that cannot be started is an error.
pub fn spawn_watcher(
    config: &AppConfig,
    tx: Sender<WatchEvent>,
    wake: Box<dyn Fn() + Send>,
) -> std::io::Result<WatcherHandle> {
    spawn_watcher_every(WatchIntervals::default(), config, tx, wake)
}

/// [`spawn_watcher`] with its own intervals.
pub fn spawn_watcher_every(
    intervals: WatchIntervals,
    config: &AppConfig,
    tx: Sender<WatchEvent>,
    wake: Box<dyn Fn() + Send>,
) -> std::io::Result<WatcherHandle> {
    let shared = Arc::new(Mutex::new(config.clone()));
    let stop = Arc::new(AtomicBool::new(false));
    let handle = WatcherHandle {
        shared: shared.clone(),
        stop: stop.clone(),
    };

    thread::Builder::new()
        .name("savevault-watcher".to_string())
        .spawn(move || {
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    watch_until_stopped(intervals, &shared, &stop, &tx, &*wake)
                }));
            let reason = match outcome {
                Ok(WatchEnd::AskedToStop | WatchEnd::NobodyListening) => return,
                Ok(WatchEnd::SettingsLockBroken) => {
                    "its copy of the settings became unusable".to_string()
                }
                Err(payload) => format!(
                    "it crashed ({})",
                    crate::log::panic_message(payload.as_ref())
                ),
            };
            if tx.send(WatchEvent::Stopped { reason }).is_ok() {
                wake();
            }
        })?;

    Ok(handle)
}

/// Why the watching loop ended.
enum WatchEnd {
    AskedToStop,
    /// The window is gone.
    NobodyListening,
    SettingsLockBroken,
}

fn watch_until_stopped(
    intervals: WatchIntervals,
    shared: &Mutex<AppConfig>,
    stop: &AtomicBool,
    tx: &Sender<WatchEvent>,
    wake: &dyn Fn(),
) -> WatchEnd {
    let mut lister = ProcessLister::new();
    let mut tracker = SessionTracker::new(2);
    let mut last_files: Option<Instant> = None;
    let mut last_versions: HashMap<GameId, VersionKey> = HashMap::new();

    loop {
        if stop.load(Ordering::Relaxed) {
            return WatchEnd::AskedToStop;
        }
        let config = match shared.lock() {
            Ok(c) => c.clone(),
            Err(_) => return WatchEnd::SettingsLockBroken,
        };

        let probes = probes_for(&config.games);
        let running = running_games(&probes, &lister.cmdlines());
        let mut woke = false;
        for event in tracker.update(&running, SystemTime::now()) {
            if tx.send(WatchEvent::Session(event)).is_err() {
                return WatchEnd::NobodyListening;
            }
            woke = true;
        }

        if last_files.is_none_or(|t| t.elapsed() >= intervals.files) {
            last_files = Some(Instant::now());
            let states: HashMap<GameId, LiveState> = config
                .games
                .iter()
                .filter(|g| !g.is_placeholder())
                .map(|g| (g.id.clone(), live_state(&config, g)))
                .collect();
            if tx.send(WatchEvent::LiveStates(states)).is_err() {
                return WatchEnd::NobodyListening;
            }
            for g in config.games.iter().filter(|g| {
                !g.is_placeholder() && g.version_tracking != VersionTracking::Off
            }) {
                let roots = provider_roots_for(&config, g.provider);
                let Some(detected) = detect_installed_version_with_meta(g, &roots)
                else {
                    continue;
                };
                let key = detected.version.key;
                let remembered = last_versions
                    .get(&g.id)
                    .or_else(|| g.version_state.installed.as_ref().map(|v| &v.key));
                if let Some(prev) = remembered
                    && *prev != key
                    && tx
                        .send(WatchEvent::VersionChanged {
                            game_id: g.id.clone(),
                        })
                        .is_err()
                {
                    return WatchEnd::NobodyListening;
                }
                last_versions.insert(g.id.clone(), key);
            }
            woke = true;
        }

        if woke {
            wake();
        }
        thread::sleep(intervals.processes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn probe(id: &str, app: Option<&str>, dir: Option<&str>) -> GameProbe {
        GameProbe {
            id: id.into(),
            steam_app_id: app.map(str::to_string),
            install_dir: dir.map(str::to_string),
            retroarch_rom: None,
        }
    }

    #[test]
    fn recognises_retroarch_rom_processes() {
        let probes = vec![GameProbe {
            id: "retroarch:black_europe".into(),
            steam_app_id: None,
            install_dir: Some("/home/u/Games/ROMs/ps2".into()),
            retroarch_rom: Some("/home/u/Games/ROMs/ps2/Black (Europe).iso".into()),
        }];
        let procs = vec![
            args(&[
                "/usr/bin/retroarch",
                "-L",
                "/usr/lib/libretro/pcsx2_libretro.so",
                "/home/u/Games/ROMs/ps2/Black (Europe).iso",
            ]),
            args(&["/usr/bin/dolphin", "/home/u/Games/ROMs/ps2"]),
        ];
        let running = running_games(&probes, &procs);
        assert_eq!(running.len(), 1);
        assert!(running.contains("retroarch:black_europe"));
    }

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn recognises_steam_launcher_proton_and_native_processes() {
        let probes = vec![
            probe(
                "steam:elden_ring",
                Some("1245620"),
                Some("/mnt/T7/SteamLibrary/steamapps/common/ELDEN RING"),
            ),
            probe("gog:cyberpunk", None, Some("/mnt/T7/Cyberpunk 2077")),
            probe("other:native", None, Some("/home/u/Games/Native Game")),
        ];
        let procs = vec![
            args(&[
                "/usr/bin/dolphin",
                "/mnt/T7/SteamLibrary/steamapps/common/ELDEN RING",
            ]),
            args(&[
                "/home/u/.steam/ubuntu12_32/reaper",
                "SteamLaunch",
                "AppId=1245620",
                "--",
                "proton",
            ]),
            args(&[
                r"Z:\mnt\T7\Cyberpunk 2077\bin\x64\Cyberpunk2077.exe",
                "-skipStartScreen",
            ]),
            args(&["/home/u/Games/Native Game/game.x86_64"]),
            args(&["/usr/bin/firefox"]),
        ];
        let running = running_games(&probes, &procs);
        assert_eq!(running.len(), 3);

        // A file manager showing the install folder is not the game.
        let only_dolphin = running_games(&probes, &procs[..1]);
        assert!(only_dolphin.is_empty());

        // Different AppId with the same prefix must not match.
        let other = running_games(
            &probes[..1],
            &[args(&["reaper", "SteamLaunch", "AppId=12456200"])],
        );
        assert!(other.is_empty());

        // Wine drive letters other than Z: still match on the install folder name.
        let s_drive = running_games(
            &probes[..1],
            &[args(&[r"S:\common\ELDEN RING\Game\eldenring.exe"])],
        );
        assert_eq!(s_drive.len(), 1);
    }

    #[test]
    fn ignores_steam_install_script_evaluator() {
        let probes = vec![probe(
            "steam:elden_ring",
            Some("1245620"),
            Some("/mnt/T7/SteamLibrary/steamapps/common/ELDEN RING"),
        )];
        let install_helper = vec![args(&[
            "/home/u/.local/share/Steam/steamrt64/reaper",
            "SteamLaunch",
            "AppId=1245620",
            "Install=1",
            "--",
            "/mnt/T7/SteamLibrary/steamapps/common/Proton - Experimental/proton",
            "run",
            "/home/u/.local/share/Steam/legacycompat/iscriptevaluator.exe",
            "legacycompat\\evaluatorscript_1245620.vdf",
        ])];
        assert!(running_games(&probes, &install_helper).is_empty());

        let actual_launch = vec![args(&[
            "/home/u/.local/share/Steam/steamrt64/reaper",
            "SteamLaunch",
            "AppId=1245620",
            "--",
            "/mnt/T7/SteamLibrary/steamapps/common/Proton - Experimental/proton",
            "waitforexitandrun",
            "/mnt/T7/SteamLibrary/steamapps/common/ELDEN RING/Game/start_protected_game.exe",
        ])];
        assert_eq!(running_games(&probes, &actual_launch).len(), 1);
    }

    #[test]
    fn probes_skip_games_without_identifying_facts() {
        let games = vec![
            GameEntry {
                id: "steam:a".into(),
                provider: Provider::Steam,
                app_id: Some("10".into()),
                ..Default::default()
            },
            GameEntry {
                id: "other:b".into(),
                provider: Provider::Other,
                install_dir: Some(PathBuf::from("/x")),
                ..Default::default()
            },
            GameEntry {
                id: "gog:c".into(),
                provider: Provider::Gog,
                app_id: Some("123".into()),
                install_dir: Some(PathBuf::from("/games/Some Game/")),
                ..Default::default()
            },
        ];
        let probes = probes_for(&games);
        assert_eq!(probes.len(), 2);
        assert_eq!(probes[0].steam_app_id.as_deref(), Some("10"));
        assert_eq!(probes[1].install_dir.as_deref(), Some("/games/Some Game"));
        assert_eq!(
            probes[1].steam_app_id, None,
            "GOG ids are not Steam launcher ids"
        );
    }

    #[test]
    fn sessions_end_only_after_grace_period() {
        let mut t = SessionTracker::new(2);
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let on: BTreeSet<GameId> = [GameId::new("g")].into();
        let off = BTreeSet::new();

        assert_eq!(
            t.update(&on, t0),
            vec![SessionEvent::Started {
                game_id: "g".into()
            }]
        );
        assert!(t.update(&on, t0).is_empty());
        assert!(t.update(&off, t0).is_empty(), "first miss is tolerated");
        assert!(t.update(&on, t0).is_empty(), "came back: same session");
        assert!(t.update(&off, t0).is_empty());
        assert!(t.update(&off, t0).is_empty());
        assert_eq!(
            t.update(&off, t0),
            vec![SessionEvent::Ended {
                game_id: "g".into(),
                started_at: t0
            }]
        );
        assert!(t.running_ids().is_empty());
    }

    #[test]
    fn a_watcher_that_stops_on_its_own_says_why_before_it_goes() {
        let (tx, rx) = std::sync::mpsc::channel();
        let intervals = WatchIntervals {
            processes: Duration::from_millis(10),
            files: Duration::from_millis(10),
        };
        let handle = spawn_watcher_every(
            intervals,
            &crate::config::default_config(),
            tx,
            Box::new(|| {}),
        )
        .unwrap();
        // Something panics while it holds the settings: the watcher cannot read them again.
        let shared = handle.shared.clone();
        let _ = std::thread::spawn(move || {
            let _held = shared.lock().unwrap();
            panic!("poisoned on purpose");
        })
        .join();

        let events: Vec<WatchEvent> = rx.iter().collect();

        let last = events.last().expect("the watcher said something");
        assert!(
            matches!(last, WatchEvent::Stopped { reason } if reason.contains("settings")),
            "{last:?}"
        );
    }

    #[test]
    fn a_watcher_that_is_dropped_goes_quietly() {
        let (tx, rx) = std::sync::mpsc::channel();
        let intervals = WatchIntervals {
            processes: Duration::from_millis(10),
            files: Duration::from_millis(10),
        };
        let handle = spawn_watcher_every(
            intervals,
            &crate::config::default_config(),
            tx,
            Box::new(|| {}),
        )
        .unwrap();

        drop(handle);
        let events: Vec<WatchEvent> = rx.iter().collect();

        assert!(
            !events
                .iter()
                .any(|e| matches!(e, WatchEvent::Stopped { .. })),
            "{events:?}"
        );
    }
}
