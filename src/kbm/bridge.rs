//! Linux evdev -> uinput mouse-look bridge.
//!
//! The bridge turns mouse motion into the right analog stick of a virtual pad. It runs only
//! while a RetroArch game with a KBM profile is running and exits with it (and with the
//! SaveVault window that started it); there is no background daemon. The pad itself exists
//! only while such a game is loaded, so it never lingers as a phantom controller. By default it opens mice only. Keyboards are opened solely when the active
//! profile opted into keyboard capture for multi-key hotkey combos.
//!
//! Two threads:
//! * the input thread blocks in `poll(2)` on the opened devices and ticks the mapper at 250 Hz
//!   while the mouse is moving (it sleeps when the mouse is still);
//! * the monitor thread does every slow check (profile file, RetroArch still alive, device
//!   hot-plug) so none of them can stall a tick.

use crate::evdev::{
    ABS_RX, ABS_RY, ALL_VIRTUAL_BUTTONS, BTN_TR, EV_ABS, EV_KEY, EV_REL, EvdevSource,
    InputEvent, Keyboards, REL_WHEEL, REL_X, REL_Y, SourceKind, UinputGamepad,
    VIRTUAL_DEVICE_NAME, check_access, event_nodes, scan_input_devices,
    verify_virtual_device_node,
};
use anyhow::{Context, Result, bail};
use save_game_manager::kbm::keys::{KbmProfile, PSEUDO_WHEEL_DOWN, PSEUDO_WHEEL_UP};
use save_game_manager::kbm::mapping::{
    ComboResolver, MouseLookState, NOMINAL_TICK_SECS,
};
use save_game_manager::models::GameId;
use save_game_manager::retroarch::{
    KbmGameProfileEntry, KbmProfileRegistry, is_retroarch_executable_name,
    load_kbm_profiles_registry,
};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant, SystemTime};

/// Set by the signal handler; both threads wind down when it flips.
pub static STOP: AtomicBool = AtomicBool::new(false);

const TICK: Duration = Duration::from_micros((NOMINAL_TICK_SECS * 1_000_000.0) as u64);
/// How long the input thread may block when nothing is moving.
const IDLE_POLL_MS: i32 = 250;
const WHEEL_PULSE_TICKS: u8 = 10; // ~40 ms

fn stopping() -> bool {
    STOP.load(Ordering::Relaxed)
}

/// Translates input for one profile. Owns no devices.
struct LiveMapper {
    mouse: MouseLookState,
    /// Hotkey combos; only consulted when the profile captures the keyboard.
    resolver: ComboResolver,
    capture_keyboard: bool,
    pressed_codes: HashSet<u16>,
    wheel_pulses: HashMap<u16, u8>,
    last_buttons: [bool; 28],
    last_rx: i32,
    last_ry: i32,
}

impl LiveMapper {
    fn new(profile: &KbmProfile, game_hint: &str) -> Self {
        Self {
            mouse: MouseLookState::from_profile_for_game(profile, game_hint),
            resolver: ComboResolver::from_profile_hotkeys(profile),
            capture_keyboard: profile.capture_keyboard,
            pressed_codes: HashSet::new(),
            wheel_pulses: HashMap::new(),
            last_buttons: [false; 28],
            last_rx: 0,
            last_ry: 0,
        }
    }

    /// Keyboards are needed only when the profile asked for them and has hotkeys to resolve.
    fn wants_keyboards(&self) -> bool {
        self.capture_keyboard && !self.resolver.is_empty()
    }

    fn keyboards(&self) -> Keyboards {
        if self.wants_keyboards() {
            Keyboards::Open
        } else {
            Keyboards::Skip
        }
    }

    fn update_profile(
        &mut self,
        ui: &UinputGamepad,
        profile: &KbmProfile,
        game_hint: &str,
    ) -> Result<()> {
        self.mouse.update_from_profile_for_game(profile, game_hint);
        self.resolver.rebuild_hotkeys(profile);
        self.capture_keyboard = profile.capture_keyboard;
        if !self.wants_keyboards() {
            self.pressed_codes.clear();
            self.wheel_pulses.clear();
        }
        if self.reconcile(ui)? {
            ui.syn()?;
        }
        Ok(())
    }

    fn handle_key(
        &mut self,
        ui: &UinputGamepad,
        code: u16,
        value: i32,
    ) -> Result<bool> {
        if !self.wants_keyboards() || value == 2 {
            return Ok(false);
        }
        let changed = if value == 1 {
            self.pressed_codes.insert(code)
        } else {
            self.pressed_codes.remove(&code)
        };
        if changed {
            self.reconcile(ui)
        } else {
            Ok(false)
        }
    }

    fn trigger_wheel(&mut self, ui: &UinputGamepad, wheel_code: u16) -> Result<bool> {
        if !self.wants_keyboards() {
            return Ok(false);
        }
        let fresh = self
            .wheel_pulses
            .insert(wheel_code, WHEEL_PULSE_TICKS)
            .is_none();
        if fresh { self.reconcile(ui) } else { Ok(false) }
    }

    fn decay_wheel_pulses(&mut self, ui: &UinputGamepad) -> Result<bool> {
        if self.wheel_pulses.is_empty() {
            return Ok(false);
        }
        let before = self.wheel_pulses.len();
        self.wheel_pulses.retain(|_, ticks| {
            *ticks = ticks.saturating_sub(1);
            *ticks > 0
        });
        if self.wheel_pulses.len() == before {
            return Ok(false);
        }
        self.reconcile(ui)
    }

    /// Pushes hotkey button changes to the virtual pad. Returns true if anything was written.
    fn reconcile(&mut self, ui: &UinputGamepad) -> Result<bool> {
        let next = if self.wants_keyboards() {
            let mut held = self.pressed_codes.clone();
            held.extend(self.wheel_pulses.keys().copied());
            self.resolver.resolve(&held).buttons
        } else {
            [false; 28]
        };
        let mut dirty = false;
        for (idx, (&was, &is)) in self.last_buttons.iter().zip(next.iter()).enumerate()
        {
            if was != is {
                ui.write_event(EV_KEY, ALL_VIRTUAL_BUTTONS[idx], i32::from(is))?;
                dirty = true;
            }
        }
        self.last_buttons = next;
        Ok(dirty)
    }

    fn tick_mouse(
        &mut self,
        ui: &UinputGamepad,
        dx: f64,
        dy: f64,
        elapsed: Duration,
    ) -> Result<bool> {
        let (rx, ry) =
            self.mouse
                .compute_right_stick_timed(dx, dy, elapsed.as_secs_f64());
        self.write_stick(ui, rx, ry)
    }

    fn write_stick(&mut self, ui: &UinputGamepad, rx: i32, ry: i32) -> Result<bool> {
        let mut dirty = false;
        if rx != self.last_rx {
            ui.write_event(EV_ABS, ABS_RX, rx)?;
            self.last_rx = rx;
            dirty = true;
        }
        if ry != self.last_ry {
            ui.write_event(EV_ABS, ABS_RY, ry)?;
            self.last_ry = ry;
            dirty = true;
        }
        Ok(dirty)
    }

    /// Centres the stick and releases every button (used when translation pauses or ends).
    fn release_all(&mut self, ui: &UinputGamepad) -> Result<()> {
        self.pressed_codes.clear();
        self.wheel_pulses.clear();
        let mut dirty = self.reconcile(ui)?;
        dirty |= self.write_stick(ui, 0, 0)?;
        if dirty {
            ui.syn()?;
        }
        Ok(())
    }

    /// True while the mapper still has motion to play out and must keep ticking.
    fn needs_ticks(&self) -> bool {
        !self.mouse.is_at_rest() || !self.wheel_pulses.is_empty()
    }
}

fn read_cmdline(pid: u32) -> Vec<u8> {
    fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default()
}

fn is_retroarch_pid(pid: u32) -> bool {
    let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    if is_retroarch_executable_name(comm.trim()) {
        return true;
    }
    let cmdline = read_cmdline(pid);
    let first = cmdline.split(|&b| b == 0).next().unwrap_or_default();
    is_retroarch_executable_name(&String::from_utf8_lossy(first))
}

/// How a RetroArch process was matched to a game.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Evidence {
    /// The process holds the ROM file open: it is playing it right now.
    RomOpen,
    /// Only the launch command names the ROM. True while it plays a ROM it loaded into memory,
    /// but also after the content was closed or swapped for another game.
    LaunchCommand,
}

/// The enabled KBM game RetroArch process `pid` appears to have loaded, and how we know.
fn kbm_game_for_pid(
    reg: &KbmProfileRegistry,
    pid: u32,
) -> Option<(KbmGameProfileEntry, Evidence)> {
    let open_files: Vec<String> = fs::read_dir(format!("/proc/{pid}/fd"))
        .map(|fds| {
            fds.flatten()
                .filter_map(|fd| fs::read_link(fd.path()).ok())
                .map(|target| target.to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let enabled = || reg.games.iter().filter(|g| g.enabled);

    // An open ROM beats the launch command: the process may have been started with one game
    // and switched to another from RetroArch's own menu.
    if let Some(game) = enabled().find(|game| {
        let rom = game.rom_path.to_string_lossy();
        let stem = game.rom_stem.as_str();
        open_files.iter().any(|f| {
            (!rom.is_empty() && f == rom.as_ref())
                || (!stem.is_empty() && f.contains(stem))
        })
    }) {
        return Some((game.clone(), Evidence::RomOpen));
    }

    let cmd_str = String::from_utf8_lossy(&read_cmdline(pid)).replace('\0', " ");
    enabled()
        .find(|game| {
            let rom = game.rom_path.to_string_lossy();
            let stem = game.rom_stem.as_str();
            (!rom.is_empty() && cmd_str.contains(rom.as_ref()))
                || (!stem.is_empty() && cmd_str.contains(stem))
        })
        .map(|game| (game.clone(), Evidence::LaunchCommand))
}

/// Tracks, for one RetroArch process, which KBM game is loaded *now*.
///
/// A game seen with its ROM open and later matched only by the launch command has been closed
/// (or replaced by another game), so the virtual pad must go away even though RetroArch itself
/// is still running.
#[derive(Default)]
struct LoadedGame {
    seen_open: HashSet<GameId>,
}

impl LoadedGame {
    fn check(
        &mut self,
        reg: &KbmProfileRegistry,
        pid: u32,
    ) -> Option<KbmGameProfileEntry> {
        let (game, evidence) = kbm_game_for_pid(reg, pid)?;
        match evidence {
            Evidence::RomOpen => {
                self.seen_open.insert(game.game_id.clone());
                Some(game)
            }
            Evidence::LaunchCommand if self.seen_open.contains(&game.game_id) => None,
            Evidence::LaunchCommand => Some(game),
        }
    }
}

/// Finds a running RetroArch process (native, Flatpak or AppImage) playing an enabled KBM game.
fn find_running_kbm_game(
    reg: &KbmProfileRegistry,
) -> Option<(u32, KbmGameProfileEntry)> {
    if !reg.games.iter().any(|g| g.enabled) {
        return None;
    }
    let procs = fs::read_dir("/proc").ok()?;
    for entry in procs.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if is_retroarch_pid(pid)
            && let Some((game, _)) = kbm_game_for_pid(reg, pid)
        {
            return Some((pid, game));
        }
    }
    None
}

fn process_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn game_hint(entry: &KbmGameProfileEntry) -> String {
    format!("{} {}", entry.name, entry.rom_stem)
}

/// Messages from the monitor thread to the input thread.
enum Control {
    /// The profile to translate with, or `None` to pause (game unloaded or KBM switched off).
    Profile(Option<Box<KbmGameProfileEntry>>),
    /// An input device was plugged in or removed.
    RescanDevices,
    /// RetroArch exited.
    Exit,
}

/// Slow checks, kept off the input thread. Costs a handful of syscalls per second.
fn monitor(
    tx: Sender<Control>,
    profiles_path: PathBuf,
    mut reg: KbmProfileRegistry,
    watched_pid: Option<u32>,
    owner_pid: Option<u32>,
    mut current: Option<KbmGameProfileEntry>,
) {
    const STEP: Duration = Duration::from_millis(250);
    let mut last_mtime = file_mtime(&profiles_path);
    let mut nodes = event_nodes();
    let mut step: u32 = 0;
    let mut loaded = LoadedGame::default();

    while !stopping() {
        std::thread::sleep(STEP);
        step = step.wrapping_add(1);

        // Live edits from the app: the registry file is replaced atomically on every change.
        let mtime = file_mtime(&profiles_path);
        let mut reloaded = false;
        if mtime != last_mtime {
            last_mtime = mtime;
            reg = load_kbm_profiles_registry(&profiles_path);
            reloaded = true;
        }

        // Once a second: is the SaveVault window that started us still open? Mouse look is
        // SaveVault's feature, so its virtual pad must not outlive it.
        if step.is_multiple_of(4) && owner_pid.is_some_and(|pid| !process_alive(pid)) {
            let _ = tx.send(Control::Exit);
            return;
        }

        let next = match watched_pid {
            Some(pid) => {
                // Once a second: is RetroArch still there?
                if step.is_multiple_of(4) && !process_alive(pid) {
                    let _ = tx.send(Control::Exit);
                    return;
                }
                // Once a second (or after an edit): which game does it have loaded now?
                if reloaded || step.is_multiple_of(4) {
                    Some(loaded.check(&reg, pid))
                } else {
                    None
                }
            }
            // Manual mode keeps its game; only its settings can change.
            None if reloaded => current.as_ref().map(|cur| {
                reg.games
                    .iter()
                    .find(|g| g.game_id == cur.game_id)
                    .cloned()
                    .or_else(|| Some(cur.clone()))
            }),
            None => None,
        };
        if let Some(next) = next
            && next != current
        {
            current = next;
            if tx
                .send(Control::Profile(current.clone().map(Box::new)))
                .is_err()
            {
                return;
            }
        }

        // Every three seconds: hot-plug. Only directory names are read here.
        if step.is_multiple_of(12) {
            let now = event_nodes();
            if now != nodes {
                nodes = now;
                if tx.send(Control::RescanDevices).is_err() {
                    return;
                }
            }
        }
    }
}

pub fn self_test() -> Result<()> {
    let ui = UinputGamepad::create(VIRTUAL_DEVICE_NAME)?;
    let mut mouse = MouseLookState::from_profile(&KbmProfile::default());
    let (rx, ry) = mouse.compute_right_stick(12.0, -4.0);
    if rx <= 0 || ry >= 0 {
        bail!("unexpected right stick test output: ({rx}, {ry})");
    }
    ui.write_event(EV_ABS, ABS_RX, rx)?;
    ui.write_event(EV_ABS, ABS_RY, ry)?;
    ui.write_event(EV_KEY, BTN_TR, 1)?;
    ui.syn()?;

    std::thread::sleep(Duration::from_millis(200));
    let node = verify_virtual_device_node()?;

    ui.write_event(EV_KEY, BTN_TR, 0)?;
    ui.write_event(EV_ABS, ABS_RX, 0)?;
    ui.write_event(EV_ABS, ABS_RY, 0)?;
    ui.syn()?;
    println!(
        "[OK]   uinput virtual controller created at {} (test right stick={rx},{ry})",
        node.display()
    );
    Ok(())
}

/// Prints the permission report as `key=value` lines (read by the SaveVault app) and returns
/// whether the default mouse-only bridge can run. Creates no device and reads no input.
pub fn print_check() -> bool {
    let report = check_access();
    match &report.uinput_error {
        None => println!("uinput=ok"),
        Some(err) => println!("uinput=error: {err}"),
    }
    println!("mice_readable={}", report.mice_readable);
    println!("mice_denied={}", report.mice_denied);
    println!("keyboards_readable={}", report.keyboards_readable);
    println!("keyboards_denied={}", report.keyboards_denied);
    println!("ready={}", report.mouse_ready());
    report.mouse_ready()
}

pub enum BridgeMode {
    /// Wait up to `wait` for RetroArch to be running a KBM-enabled game, translate for as long as
    /// that RetroArch process lives, then exit.
    Attach { wait: Duration },
    /// Translate right away with the named game's profile (or the default) until signalled.
    Manual(Option<String>),
}

/// Holds an exclusive lock for the life of the process so two bridges never drive two pads.
fn single_instance_lock() -> Result<Option<fs::File>> {
    let dir =
        dirs::runtime_dir().unwrap_or_else(save_game_manager::config::default_data_dir);
    fs::create_dir_all(&dir).with_context(|| {
        format!("Failed to create lock directory {}", dir.display())
    })?;
    let path = dir.join("savevault-mkb-bridge.lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("Failed to open {}", path.display()))?;
    Ok(file.try_lock().ok().map(|()| file))
}

fn manual_entry(reg: &KbmProfileRegistry, target: Option<&str>) -> KbmGameProfileEntry {
    let found = match target {
        Some(t) => reg
            .games
            .iter()
            .find(|g| g.game_id == t || g.rom_stem.contains(t) || g.name.contains(t)),
        None => reg.games.iter().find(|g| g.enabled),
    };
    found.cloned().unwrap_or_else(|| {
        let label = target.unwrap_or("Default KBM").to_string();
        KbmGameProfileEntry {
            game_id: GameId::new(target.unwrap_or("default")),
            name: label.clone(),
            rom_path: PathBuf::new(),
            rom_stem: if target.is_some() {
                label
            } else {
                String::new()
            },
            core_path: PathBuf::new(),
            core_name: String::new(),
            enabled: true,
            profile: reg.default_profile.clone(),
        }
    })
}

/// Runs the bridge. With `owner_pid`, it also stops as soon as that process (the SaveVault
/// window that started it) is gone.
pub fn run_bridge(
    mode: BridgeMode,
    profiles_path: &Path,
    owner_pid: Option<u32>,
) -> Result<()> {
    let Some(_lock) = single_instance_lock()? else {
        println!("retroarch-mkb-bridge is already running.");
        return Ok(());
    };
    let mut reg = load_kbm_profiles_registry(profiles_path);

    let (watched_pid, entry) = match &mode {
        BridgeMode::Manual(target) => (None, manual_entry(&reg, target.as_deref())),
        BridgeMode::Attach { wait } => {
            let deadline = Instant::now() + *wait;
            let mut mtime = file_mtime(profiles_path);
            loop {
                if stopping() || owner_pid.is_some_and(|pid| !process_alive(pid)) {
                    return Ok(());
                }
                if let Some((pid, game)) = find_running_kbm_game(&reg) {
                    break (Some(pid), game);
                }
                if Instant::now() >= deadline {
                    println!(
                        "No RetroArch game with a KBM profile is running; exiting."
                    );
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(500));
                let now = file_mtime(profiles_path);
                if now != mtime {
                    mtime = now;
                    reg = load_kbm_profiles_registry(profiles_path);
                }
            }
        }
    };

    let mut pad = Some(ActivePad::open(&entry)?);
    if pad
        .as_ref()
        .is_some_and(|p| !p.sources.values().any(|s| s.kind == SourceKind::Mouse))
    {
        eprintln!(
            "warning: no readable mouse found; install the udev rule (--print-udev-rule) \
             or plug in a mouse."
        );
    }

    let (tx, rx) = channel();
    {
        let profiles_path = profiles_path.to_path_buf();
        std::thread::Builder::new()
            .name("mkb-monitor".to_string())
            .spawn(move || {
                monitor(tx, profiles_path, reg, watched_pid, owner_pid, Some(entry))
            })
            .context("Failed to start monitor thread")?;
    }

    let result = input_loop(&mut pad, &rx);
    // Leave the pad centred whatever happened, so the game does not keep turning. Closing it
    // afterwards removes the virtual controller from the system.
    if let Some(mut pad) = pad {
        let _ = pad.mapper.release_all(&pad.device);
        let _ = pad.device.close();
    }
    result
}

/// The virtual pad plus everything that feeds it. It exists only while a KBM game is loaded:
/// an idle pad would still show up as "controller 1" in other games.
struct ActivePad {
    device: UinputGamepad,
    mapper: LiveMapper,
    sources: HashMap<PathBuf, EvdevSource>,
}

impl ActivePad {
    fn open(entry: &KbmGameProfileEntry) -> Result<Self> {
        let device = UinputGamepad::create(VIRTUAL_DEVICE_NAME)?;
        let mapper = LiveMapper::new(&entry.profile, &game_hint(entry));
        let sources = scan_input_devices(mapper.keyboards()).into_iter().collect();
        Ok(Self {
            device,
            mapper,
            sources,
        })
    }
}

fn rescan(sources: &mut HashMap<PathBuf, EvdevSource>, keyboards: Keyboards) {
    let found: HashMap<PathBuf, EvdevSource> =
        scan_input_devices(keyboards).into_iter().collect();
    sources.retain(|path, _| found.contains_key(path));
    for (path, src) in found {
        sources.entry(path).or_insert(src);
    }
}

fn input_loop(pad_slot: &mut Option<ActivePad>, rx: &Receiver<Control>) -> Result<()> {
    let ev_size = std::mem::size_of::<InputEvent>();
    let mut buf = [InputEvent::default(); 64];
    let mut dx = 0.0f64;
    let mut dy = 0.0f64;
    // `Some` while the mapper is ticking: (start of the current tick, when it is due).
    let mut tick: Option<(Instant, Instant)> = None;

    while !stopping() {
        loop {
            match rx.try_recv() {
                Ok(Control::Exit) | Err(TryRecvError::Disconnected) => return Ok(()),
                Ok(Control::RescanDevices) => {
                    if let Some(pad) = pad_slot.as_mut() {
                        rescan(&mut pad.sources, pad.mapper.keyboards());
                    }
                }
                Ok(Control::Profile(Some(entry))) => match pad_slot.as_mut() {
                    Some(pad) => {
                        let had_keyboards = pad.mapper.wants_keyboards();
                        pad.mapper.update_profile(
                            &pad.device,
                            &entry.profile,
                            &game_hint(&entry),
                        )?;
                        if had_keyboards != pad.mapper.wants_keyboards() {
                            // Dropping the map closes keyboards that are no longer wanted.
                            pad.sources.clear();
                            rescan(&mut pad.sources, pad.mapper.keyboards());
                        }
                    }
                    // A KBM game was loaded again: bring the pad back.
                    None => *pad_slot = Some(ActivePad::open(&entry)?),
                },
                Ok(Control::Profile(None)) => {
                    // No KBM game loaded: remove the pad and stop reading every device.
                    if let Some(mut pad) = pad_slot.take() {
                        pad.mapper.release_all(&pad.device)?;
                    }
                    tick = None;
                    dx = 0.0;
                    dy = 0.0;
                }
                Err(TryRecvError::Empty) => break,
            }
        }

        let timeout_ms = match tick {
            Some((_, due)) => {
                let left = due.saturating_duration_since(Instant::now());
                // Round up so the tick is not taken early.
                left.as_micros().div_ceil(1000) as i32
            }
            None => IDLE_POLL_MS,
        };
        let Some(pad) = pad_slot.as_mut() else {
            // Nothing to translate; just wait for the monitor.
            #[allow(unsafe_code)]
            // SAFETY: `nfds` is 0 so `poll` does not read the null pointer.
            unsafe {
                libc::poll(std::ptr::null_mut(), 0, IDLE_POLL_MS);
            }
            continue;
        };
        let (ui, mapper) = (&pad.device, &mut pad.mapper);

        let mut pollfds: Vec<libc::pollfd> = pad
            .sources
            .values()
            .map(|s| libc::pollfd {
                fd: s.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // With no devices this is just an interruptible sleep. EINTR falls through to the checks.
        #[allow(unsafe_code)]
        // SAFETY: `pollfds` is a valid mutable slice whose length matches `nfds`.
        unsafe {
            libc::poll(
                pollfds.as_mut_ptr(),
                pollfds.len() as libc::nfds_t,
                timeout_ms,
            );
        }

        let mut dirty = false;
        let mut dead_paths = Vec::new();
        for (path, src) in pad.sources.iter() {
            loop {
                let ptr = buf.as_mut_ptr() as *mut libc::c_void;
                #[allow(unsafe_code)]
                // SAFETY: `src.fd` is a live OwnedFd and `ptr` points to `ev_size * buf.len()` writable bytes.
                let n =
                    unsafe { libc::read(src.fd.as_raw_fd(), ptr, ev_size * buf.len()) };
                if n < 0 {
                    let err = std::io::Error::last_os_error();
                    match err.kind() {
                        std::io::ErrorKind::WouldBlock => {}
                        std::io::ErrorKind::Interrupted => continue,
                        _ => dead_paths.push(path.clone()),
                    }
                    break;
                }
                if n == 0 {
                    break;
                }
                for ev in &buf[..(n as usize) / ev_size] {
                    match (ev.type_, ev.code) {
                        (EV_REL, REL_X) => dx += ev.value as f64,
                        (EV_REL, REL_Y) => dy += ev.value as f64,
                        (EV_REL, REL_WHEEL) => {
                            let code = if ev.value > 0 {
                                PSEUDO_WHEEL_UP
                            } else {
                                PSEUDO_WHEEL_DOWN
                            };
                            dirty |= mapper.trigger_wheel(ui, code)?;
                        }
                        (EV_KEY, code) => {
                            dirty |= mapper.handle_key(ui, code, ev.value)?
                        }
                        _ => {}
                    }
                }
            }
        }
        for dead in dead_paths {
            pad.sources.remove(&dead);
        }

        let now = Instant::now();
        if tick.is_none() && (dx != 0.0 || dy != 0.0 || mapper.needs_ticks()) {
            // First motion after rest: gather one full tick of counts before mapping them.
            tick = Some((now, now + TICK));
        }
        if let Some((started, due)) = tick
            && now >= due
        {
            dirty |= mapper.decay_wheel_pulses(ui)?;
            dirty |= mapper.tick_mouse(ui, dx, dy, now - started)?;
            dx = 0.0;
            dy = 0.0;
            tick = if mapper.needs_ticks() {
                // Keep a steady cadence; after a stall, restart it instead of bursting.
                let next = due + TICK;
                Some((now, if next > now { next } else { now + TICK }))
            } else {
                None
            };
        }
        if dirty {
            ui.syn()?;
        }
    }
    Ok(())
}
