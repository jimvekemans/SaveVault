#!/usr/bin/env bash
# Builds plugin <id> from plugins/<id>/ into one folder that holds everything its release needs:
# plugin.json, plugin.wasm (when the manifest says "module": true) and each helper built for
# this system as <program>-<os>-<arch>. That folder is what `plugin-index add` reads, and what
# SAVEVAULT_PLUGIN_DEV loads for testing (docs/PLUGINS.md).
#
# Usage: scripts/build_plugin.sh <id> [--out <DIR>]     (default: target/plugins/<id>)
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd -- "${SCRIPT_DIR}/.." && pwd)"

if [[ $# -lt 1 || "$1" == "-h" || "$1" == "--help" ]]; then
    sed -n '2,7p' "$0" | sed 's/^# \{0,1\}//'
    [[ $# -lt 1 ]] && exit 2 || exit 0
fi
ID="$1"
shift
OUT="${PROJECT_DIR}/target/plugins/${ID}"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --out) OUT="$2"; shift 2 ;;
        *) echo "Unknown option: $1" >&2; exit 2 ;;
    esac
done

MANIFEST="${PROJECT_DIR}/plugins/${ID}/plugin.json"
if [[ ! -f "${MANIFEST}" ]]; then
    echo "Error: ${MANIFEST} does not exist." >&2
    exit 1
fi
field() { python3 -c "import json,sys; m=json.load(open(sys.argv[1])); print($2)" "${MANIFEST}"; }

OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
case "${OS}" in darwin) OS=macos ;; mingw*|msys*|cygwin*) OS=windows ;; esac
ARCH="$(uname -m)"
[[ "${ARCH}" == arm64 ]] && ARCH=aarch64
SYSTEM="${OS}-${ARCH}"
EXE=""
[[ "${OS}" == windows ]] && EXE=".exe"

rm -rf -- "${OUT:?}"
mkdir -p "${OUT}"
cp "${MANIFEST}" "${OUT}/plugin.json"

if [[ "$(field "${MANIFEST}" "str(m.get('module', False)).lower()")" == "true" ]]; then
    echo "==> Building the module of ${ID} (wasm32-unknown-unknown)..."
    cargo build --locked --release --manifest-path "${PROJECT_DIR}/Cargo.toml" \
        -p "${ID}" --target wasm32-unknown-unknown
    crate_file="$(echo "${ID}" | tr '-' '_').wasm"
    cp "${PROJECT_DIR}/target/wasm32-unknown-unknown/release/${crate_file}" "${OUT}/plugin.wasm"
fi

for program in $(field "${MANIFEST}" "' '.join(h['program'] for h in m.get('helpers', []) if '${SYSTEM}' in h['systems'])"); do
    echo "==> Building helper ${program} for ${SYSTEM}..."
    cargo build --locked --release --manifest-path "${PROJECT_DIR}/Cargo.toml" --bin "${program}"
    install -m 755 "${PROJECT_DIR}/target/release/${program}${EXE}" "${OUT}/${program}-${SYSTEM}${EXE}"
done

echo "==> ${ID} $(field "${MANIFEST}" "m['version']") is in ${OUT}:"
ls -l "${OUT}"
