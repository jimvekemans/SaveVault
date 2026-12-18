#!/usr/bin/env bash
# Starts a new SaveVault plugin: plugins/<id>/ with a manifest, a crate whose tab shows a heading
# and a button, a native test, and an entry in the workspace (docs/PLUGINS.md, section 8).
#
# Usage: scripts/new_plugin.sh <id> "<Name>" "<One-line summary>"
#   <id>  lowercase letters, digits and inner '-', at most 40 long (also the crate's name)
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd -- "${SCRIPT_DIR}/.." && pwd)"

if [[ $# -ne 3 ]]; then
    sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
fi
ID="$1"
NAME="$2"
SUMMARY="$3"
if ! [[ "${ID}" =~ ^[a-z0-9]([a-z0-9-]{0,38}[a-z0-9])?$ ]]; then
    echo "Error: '${ID}' is not a plugin id (lowercase letters, digits and inner '-')." >&2
    exit 2
fi
DIR="${PROJECT_DIR}/plugins/${ID}"
if [[ -e "${DIR}" ]]; then
    echo "Error: ${DIR} already exists." >&2
    exit 1
fi
TYPE="$(sed -E 's/(^|-)([a-z0-9])/\U\2/g' <<<"${ID}")"

mkdir -p "${DIR}/src"
python3 - "${DIR}/plugin.json" "${ID}" "${NAME}" "${SUMMARY}" <<'PY'
import json, sys
path, plugin_id, name, summary = sys.argv[1:]
manifest = {
    "id": plugin_id,
    "name": name,
    "version": "0.1.0",
    "summary": summary,
    "api": 1,
    "module": True,
    "tab": {"label": name, "icon": "gamepad"},
    "permissions": {"saves": "none"},
}
with open(path, "w") as f:
    json.dump(manifest, f, indent=2)
    f.write("\n")
PY

cat > "${DIR}/Cargo.toml" <<TOML
[package]
name = "${ID}"
version = "0.1.0"
edition = "2024"
description = "SaveVault plugin: ${SUMMARY}"
license = "MIT"
publish = false

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
savevault-plugin-api = { path = "../../crates/savevault-plugin-api", features = ["guest"] }
serde_json = "1.0"

[lints.rust]
# \`export_plugin!\` brings the ABI's few unsafe lines, allowed there and nowhere else.
unsafe_code = "deny"

[lints.clippy]
all = { level = "warn", priority = -1 }
TOML

cat > "${DIR}/src/lib.rs" <<RUST
//! ${NAME}: ${SUMMARY}
//!
//! A SaveVault plugin (docs/PLUGINS.md). \`render\` runs every frame its tab is open and builds
//! the tab from SaveVault's widgets; \`call\` asks SaveVault for data, within the permissions in
//! plugin.json.

use savevault_plugin_api::guest::{Plugin, Ui, call};
use savevault_plugin_api::{ButtonTone, Event, GameInfo, Gap, RenderInput, Reply, Request};

#[derive(Default)]
pub struct ${TYPE} {
    games: Option<Vec<GameInfo>>,
    clicks: u32,
}

impl Plugin for ${TYPE} {
    fn render(&mut self, ui: &mut Ui, _input: &RenderInput) {
        if self.games.is_none() {
            self.games = match call(&Request::GamesList) {
                Reply::Ok(value) => serde_json::from_value(value).ok(),
                Reply::Error(_) => Some(Vec::new()),
            };
        }
        ui.heading("${NAME}");
        ui.muted("${SUMMARY}");
        ui.gap(Gap::Group);
        ui.card(|ui| {
            let games = self.games.as_ref().map_or(0, Vec::len);
            ui.text(format!("SaveVault tracks {games} games."));
            ui.gap(Gap::Item);
            if ui.button("hello", "Say hello", ButtonTone::Primary) {
                self.clicks += 1;
            }
            if self.clicks > 0 {
                ui.text(format!("Hello {} times.", self.clicks));
            }
        });
    }

    fn event(&mut self, event: &Event) {
        if let Event::GameSelected { .. } = event {
            // Something to react to; see docs/PLUGINS.md, section 4, for every event.
        }
    }
}

savevault_plugin_api::export_plugin!(${TYPE});

#[cfg(test)]
mod tests {
    use super::*;
    use savevault_plugin_api::guest::{render_json, testing};
    use savevault_plugin_api::{Interaction, Node};

    fn frame(plugin: &mut ${TYPE}, interactions: Vec<Interaction>) -> String {
        let input = RenderInput {
            width: 600.0,
            dark: false,
            interactions,
        };
        let tree = render_json(plugin, &serde_json::to_vec(&input).unwrap());
        let node: Node = serde_json::from_slice(&tree).unwrap();
        serde_json::to_string(&node).unwrap()
    }

    #[test]
    fn a_click_on_the_button_is_counted() {
        testing::answer_with(|request| match request {
            Request::GamesList => Reply::Ok(serde_json::json!([])),
            _ => Reply::Error("not in this test".into()),
        });
        let mut plugin = ${TYPE}::default();

        frame(&mut plugin, Vec::new());
        let tree = frame(&mut plugin, vec![Interaction::Clicked { key: "hello".into() }]);

        assert_eq!(plugin.clicks, 1);
        assert!(tree.contains("Hello 1 times."), "{tree}");
    }
}
RUST

python3 - "${PROJECT_DIR}/Cargo.toml" "plugins/${ID}" <<'PY'
import re, sys
path, member = sys.argv[1:]
text = open(path).read()
match = re.search(r'members = \[(.*?)\]', text, re.S)
if not match:
    sys.exit("Error: no [workspace] members list in Cargo.toml")
members = [m.strip().strip('"') for m in match.group(1).split(",") if m.strip()]
if member not in members:
    members.append(member)
listed = ", ".join(f'"{m}"' for m in members)
text = text[:match.start()] + f"members = [{listed}]" + text[match.end():]
open(path, "w").write(text)
PY

echo "==> Started ${ID} in plugins/${ID}. Next:"
echo "    cargo test -p ${ID}"
echo "    scripts/build_plugin.sh ${ID}"
echo "    SAVEVAULT_PLUGIN_DEV=target/plugins/${ID} cargo run"
