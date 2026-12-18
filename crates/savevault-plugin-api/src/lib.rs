//! The contract between SaveVault and its plugins, as described in `docs/PLUGINS.md`.
//!
//! Everything that crosses between the app and a plugin is one of these types, as JSON:
//! - the [`Manifest`] a plugin declares and the signed [`Index`] that lists its releases;
//! - the [`Node`] tree a plugin's tab is drawn from, and the [`Interaction`]s that come back;
//! - the [`Request`]s a plugin makes of SaveVault and their [`Reply`], and the [`Event`]s it is
//!   told about.
//!
//! With the `guest` feature, [`guest`] is the plugin side of the WebAssembly ABI.

use serde::{Deserialize, Serialize};

/// The version of this contract a module is built for (`sv_api`).
pub const API_VERSION: u32 = 1;

/// The contract versions this copy of the crate can run, newest last. The app offers the newest
/// release of a plugin whose `api` is listed here.
pub const SUPPORTED_APIS: &[u32] = &[1];

/// The release file holding a plugin's module.
pub const MODULE_FILE: &str = "plugin.wasm";

// ---------------------------------------------------------------------------------------------
// Manifest and index

/// What a plugin is, what it needs and where its tab goes. Written by the plugin's author as
/// `plugins/<id>/plugin.json`; the release copies it into the signed index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Lowercase letters, digits and `-`, such as `save-notes`.
    pub id: String,
    pub name: String,
    /// `major.minor.patch`.
    pub version: String,
    pub summary: String,
    /// The contract version its module is built for. A plugin without a module says
    /// [`API_VERSION`] too.
    pub api: u32,
    /// Whether the release has a [`MODULE_FILE`].
    #[serde(default)]
    pub module: bool,
    /// Its entry in the sidebar, for a module that draws a tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<Tab>,
    #[serde(default)]
    pub permissions: Permissions,
    /// Native programs in the release, one file per system each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub helpers: Vec<Helper>,
}

/// A plugin's entry in SaveVault's sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    pub label: String,
    pub icon: TabIcon,
}

/// SaveVault's own icons a tab may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TabIcon {
    Gamepad,
    Pencil,
    Restore,
    Activity,
    Cloud,
    Search,
    Gear,
}

/// What a plugin may do beyond drawing its tab. Shown before it is installed; enforced for its
/// module.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    #[serde(default)]
    pub saves: SaveAccess,
    /// The only hosts `net.fetch` may reach, over HTTPS.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network: Vec<String>,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum SaveAccess {
    #[default]
    None,
    Read,
    ReadWrite,
}

/// A native program that comes with the plugin. It runs outside the sandbox, as the player, and
/// only SaveVault's own features start it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Helper {
    /// The file name without `.exe`, such as `retroarch-mkb-bridge`.
    pub program: String,
    /// Why it needs to run outside the sandbox, in words for the player.
    pub reason: String,
    /// The systems (`<os>-<arch>`, such as `linux-x86_64`) it is built for.
    pub systems: Vec<String>,
}

/// The signed list of every plugin release (`plugins.json`, signed as `plugins.json.minisig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    /// Raised on every change. SaveVault refuses an index with a lower number than one it has
    /// seen, so an old index cannot be replayed to bring back an old version.
    pub sequence: u64,
    #[serde(default)]
    pub plugins: Vec<IndexedPlugin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedPlugin {
    pub id: String,
    /// Oldest first.
    pub releases: Vec<Release>,
}

/// One version of a plugin: its manifest and the files that make it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub manifest: Manifest,
    pub files: Vec<ReleaseFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFile {
    /// [`MODULE_FILE`], or a helper's program name (with `.exe` on Windows).
    pub name: String,
    /// For a helper: the system it is built for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    pub url: String,
    pub size: u64,
    /// Lowercase hex.
    pub sha256: String,
}

impl Index {
    pub fn plugin(&self, id: &str) -> Option<&IndexedPlugin> {
        self.plugins.iter().find(|p| p.id == id)
    }

    /// The release `version` of plugin `id`.
    pub fn release(&self, id: &str, version: &str) -> Option<&Release> {
        self.plugin(id)?
            .releases
            .iter()
            .find(|r| r.manifest.version == version)
    }
}

impl IndexedPlugin {
    /// The newest release whose contract version is in `supported`.
    pub fn newest_for(&self, supported: &[u32]) -> Option<&Release> {
        self.releases
            .iter()
            .filter(|r| supported.contains(&r.manifest.api))
            .max_by(|a, b| compare_versions(&a.manifest.version, &b.manifest.version))
    }
}

/// Orders `major.minor.patch` versions; parts that are not numbers count as 0.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |v: &str| -> Vec<u64> {
        v.split('.')
            .map(|p| p.trim().parse::<u64>().unwrap_or(0))
            .collect()
    };
    parts(a).cmp(&parts(b))
}

/// Whether `id` is a valid plugin id: lowercase letters, digits and inner `-`, at most 40 long.
pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && !id.starts_with('-')
        && !id.ends_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

// ---------------------------------------------------------------------------------------------
// Frontend: the tab's tree

/// What a plugin's tab shows: a tree of SaveVault's own building blocks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Node {
    /// Children one under the other: the root of every tab.
    Column {
        children: Vec<Node>,
    },
    Heading {
        text: String,
    },
    Text {
        text: String,
        #[serde(default)]
        tone: Tone,
        #[serde(default)]
        size: TextSize,
    },
    /// Paths, hashes and other text that must keep its characters apart.
    Mono {
        text: String,
    },
    Badge {
        text: String,
        #[serde(default)]
        tone: Tone,
    },
    Button {
        key: String,
        text: String,
        #[serde(default)]
        tone: ButtonTone,
        #[serde(default = "enabled")]
        enabled: bool,
    },
    Checkbox {
        key: String,
        text: String,
        value: bool,
    },
    Slider {
        key: String,
        value: f64,
        min: f64,
        max: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suffix: Option<String>,
    },
    TextField {
        key: String,
        value: String,
        #[serde(default)]
        hint: String,
        #[serde(default)]
        width: FieldWidth,
        #[serde(default)]
        multiline: bool,
    },
    /// One of several options, as a row of pills.
    Choice {
        key: String,
        options: Vec<String>,
        selected: usize,
    },
    Card {
        children: Vec<Node>,
    },
    Subcard {
        children: Vec<Node>,
    },
    Notice {
        tone: Tone,
        children: Vec<Node>,
    },
    /// Children side by side, wrapping onto the next line when they do not fit.
    Row {
        children: Vec<Node>,
    },
    /// Equal columns side by side, one under the other on a narrow window.
    Columns {
        columns: Vec<Vec<Node>>,
    },
    Gap {
        size: Gap,
    },
    Separator,
    Spinner,
    /// Free drawing, in points from the canvas's top left corner.
    Canvas {
        key: String,
        height: f32,
        shapes: Vec<Shape>,
    },
}

fn enabled() -> bool {
    true
}

/// SaveVault's text colours.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tone {
    #[default]
    Normal,
    Muted,
    Accent,
    Ok,
    Warn,
    Error,
}

/// SaveVault's text sizes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextSize {
    Title,
    Section,
    #[default]
    Body,
    Label,
    Caption,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ButtonTone {
    Primary,
    #[default]
    Secondary,
    Ghost,
    Danger,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FieldWidth {
    Short,
    #[default]
    Medium,
    Long,
    Fill,
}

/// SaveVault's spacing scale.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Gap {
    Tight,
    #[default]
    Item,
    Group,
    Section,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Shape {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fill: Paint,
        #[serde(default)]
        radius: f32,
    },
    Circle {
        x: f32,
        y: f32,
        r: f32,
        fill: Paint,
    },
    Line {
        from: [f32; 2],
        to: [f32; 2],
        width: f32,
        color: Paint,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        #[serde(default)]
        size: TextSize,
        color: Paint,
    },
}

/// A colour: one of SaveVault's tones (which follow light and dark), or plain RGBA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Paint {
    Tone(Tone),
    Rgba([u8; 4]),
}

/// What the player did with the tab's widgets on the last frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Interaction {
    Clicked {
        key: String,
    },
    Toggled {
        key: String,
        value: bool,
    },
    Value {
        key: String,
        value: f64,
    },
    Text {
        key: String,
        value: String,
    },
    Chose {
        key: String,
        index: usize,
    },
    /// The pointer over a canvas, in canvas points.
    Pointer {
        key: String,
        x: f32,
        y: f32,
        pressed: bool,
    },
}

impl Interaction {
    pub fn key(&self) -> &str {
        match self {
            Self::Clicked { key }
            | Self::Toggled { key, .. }
            | Self::Value { key, .. }
            | Self::Text { key, .. }
            | Self::Chose { key, .. }
            | Self::Pointer { key, .. } => key,
        }
    }
}

/// What `sv_render` is given each frame.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RenderInput {
    /// Points available to the tab.
    pub width: f32,
    pub dark: bool,
    pub interactions: Vec<Interaction>,
}

// ---------------------------------------------------------------------------------------------
// Backend: host methods and events

/// A tracked game, as plugins see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameInfo {
    pub id: String,
    pub name: String,
    /// `steam`, `gog`, `retroarch`, ...
    pub store: String,
    pub save_folders: Vec<String>,
    pub running: bool,
}

/// One save file, relative to the save folder it is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveFile {
    /// Index into [`GameInfo::save_folders`].
    pub folder: usize,
    /// `/`-separated, relative to that folder.
    pub path: String,
    pub size: u64,
    /// Seconds since 1970, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<i64>,
}

/// What a plugin asks of SaveVault (`sv_call`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method")]
pub enum Request {
    #[serde(rename = "games.list")]
    GamesList,
    #[serde(rename = "games.selected")]
    GamesSelected,
    #[serde(rename = "saves.list")]
    SavesList { game: String },
    #[serde(rename = "saves.read")]
    SavesRead {
        game: String,
        folder: usize,
        path: String,
    },
    /// `data` is base64.
    #[serde(rename = "saves.write")]
    SavesWrite {
        game: String,
        folder: usize,
        path: String,
        data: String,
    },
    #[serde(rename = "storage.get")]
    StorageGet { key: String },
    #[serde(rename = "storage.set")]
    StorageSet {
        key: String,
        value: serde_json::Value,
    },
    /// Answers with a request id at once; the response comes as [`Event::NetDone`]. `body` is
    /// base64.
    #[serde(rename = "net.fetch")]
    NetFetch {
        url: String,
        /// `GET`, `POST`, ...
        #[serde(default = "get")]
        http_method: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    #[serde(rename = "log")]
    Log { text: String },
}

fn get() -> String {
    "GET".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reply {
    Ok(serde_json::Value),
    Error(String),
}

/// What SaveVault tells a plugin about (`sv_event`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Event {
    GameSelected {
        game: Option<String>,
    },
    SessionStarted {
        game: String,
    },
    SessionEnded {
        game: String,
    },
    /// `body` is base64; `error` is set when there is no response at all.
    NetDone {
        id: u64,
        status: u16,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// Packs a pointer and length into the `i64` that `sv_render` and `sv_call` return.
pub fn pack(ptr: u32, len: u32) -> i64 {
    ((u64::from(ptr) << 32) | u64::from(len)) as i64
}

/// The pointer and length packed by [`pack`].
pub fn unpack(packed: i64) -> (u32, u32) {
    let bits = packed as u64;
    ((bits >> 32) as u32, bits as u32)
}

#[cfg(feature = "guest")]
pub mod guest;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_reads_as_plain_tagged_json() {
        let node = Node::Column {
            children: vec![
                Node::Heading {
                    text: "Notes".into(),
                },
                Node::Button {
                    key: "save".into(),
                    text: "Save".into(),
                    tone: ButtonTone::Primary,
                    enabled: true,
                },
            ],
        };
        let json = serde_json::to_string(&node).unwrap();
        assert!(json.contains(r#""type":"Button""#), "{json}");
        assert!(json.contains(r#""tone":"primary""#), "{json}");
        let back: Node = serde_json::from_str(&json).unwrap();
        assert_eq!(back, node);
        // A plugin may leave out what has a default.
        let short: Node =
            serde_json::from_str(r#"{"type":"Button","key":"k","text":"Go"}"#).unwrap();
        assert!(matches!(
            short,
            Node::Button {
                tone: ButtonTone::Secondary,
                enabled: true,
                ..
            }
        ));
    }

    #[test]
    fn requests_name_their_method() {
        let json =
            serde_json::to_string(&Request::SavesList { game: "g".into() }).unwrap();
        assert_eq!(json, r#"{"method":"saves.list","game":"g"}"#);
        let reply: Reply = serde_json::from_str(r#"{"ok":[1,2]}"#).unwrap();
        assert_eq!(reply, Reply::Ok(serde_json::json!([1, 2])));
    }

    #[test]
    fn the_newest_supported_release_is_offered() {
        let release = |version: &str, api: u32| Release {
            manifest: Manifest {
                id: "p".into(),
                name: "P".into(),
                version: version.into(),
                summary: String::new(),
                api,
                module: true,
                tab: None,
                permissions: Permissions::default(),
                helpers: Vec::new(),
            },
            files: Vec::new(),
        };
        let plugin = IndexedPlugin {
            id: "p".into(),
            releases: vec![
                release("0.9.0", 1),
                release("0.10.0", 1),
                release("2.0.0", 2),
            ],
        };
        let offered = plugin.newest_for(&[1]).unwrap();
        assert_eq!(
            offered.manifest.version, "0.10.0",
            "10 > 9, and api 2 is not supported"
        );
    }

    #[test]
    fn packing_keeps_pointer_and_length_apart() {
        assert_eq!(unpack(pack(0xdead_beef, 0x1234)), (0xdead_beef, 0x1234));
        assert_eq!(unpack(pack(u32::MAX, u32::MAX)), (u32::MAX, u32::MAX));
    }

    #[test]
    fn ids_are_short_lowercase_words() {
        assert!(is_valid_id("save-notes"));
        assert!(is_valid_id("mouse-look"));
        assert!(!is_valid_id("../x"));
        assert!(!is_valid_id("Save"));
        assert!(!is_valid_id("-x"));
        assert!(!is_valid_id(""));
    }
}
