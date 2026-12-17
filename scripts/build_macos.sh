#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
APP_VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "${PROJECT_DIR}/Cargo.toml" | head -n1)"
# macOS bundle versions must be plain numbers: 1.0.0-rc.1 -> 1.0.0
BUNDLE_VERSION="${APP_VERSION%%-*}"

SKIP_CARGO_BUILD=0
ARCHS="universal"
OUTPUT_PATH=""
# git built into the app, so users need no Xcode tools (macOS's own git only offers to install
# them). Bump both together; the checksum is in kernel.org's sha256sums.asc.
GIT_VERSION="2.56.1"
GIT_SHA256="f0b0bf89264b9bd2e1c640363e7529643989da76281600473c50745cd34a607f"
GIT_SOURCE=""

usage() {
    cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Builds SaveVault.app for macOS and packs it into a disk image:
dist/SaveVault-${APP_VERSION}-macos-<arch>.dmg. Run on a Mac with the Rust toolchain
(https://rustup.rs) and Xcode command-line tools. The app is signed ad hoc only (no Apple
Developer ID), so macOS asks for confirmation the first time it is opened.

git ${GIT_VERSION} is built from source (downloaded once from kernel.org, checksum pinned) and
goes into SaveVault.app/Contents/Resources/git, linked against macOS's own libraries only. The
build is kept in target/macos-git and reused.

Options:
  --arch <universal|arm64|x86_64>  Which processors to build for (default: universal)
  --skip-cargo-build               Reuse existing release binaries in target/<triple>/release
  --output <PATH>                  Custom output .dmg path
  --git-source <TARBALL>           Use this git-${GIT_VERSION}.tar.xz instead of downloading it
  -h, --help                       Show this help message and exit
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --arch)
            [[ $# -ge 2 ]] || { echo "Error: --arch needs universal, arm64 or x86_64" >&2; exit 1; }
            ARCHS="$2"
            shift 2
            ;;
        --skip-cargo-build)
            SKIP_CARGO_BUILD=1
            shift
            ;;
        --output)
            [[ $# -ge 2 ]] || { echo "Error: --output requires a file path argument" >&2; exit 1; }
            OUTPUT_PATH="$2"
            shift 2
            ;;
        --git-source)
            [[ $# -ge 2 ]] || { echo "Error: --git-source requires a file path argument" >&2; exit 1; }
            GIT_SOURCE="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage >&2
            exit 1
            ;;
    esac
done

case "${ARCHS}" in
    universal) TARGETS=(aarch64-apple-darwin x86_64-apple-darwin) ;;
    arm64) TARGETS=(aarch64-apple-darwin) ;;
    x86_64) TARGETS=(x86_64-apple-darwin) ;;
    *) echo "Error: unknown --arch '${ARCHS}' (use universal, arm64 or x86_64)" >&2; exit 1 ;;
esac
OUTPUT_PATH="${OUTPUT_PATH:-${PROJECT_DIR}/dist/SaveVault-${APP_VERSION}-macos-${ARCHS}.dmg}"

if [[ "${SKIP_CARGO_BUILD}" -eq 0 ]]; then
    for target in "${TARGETS[@]}"; do
        echo "==> Building release binary for ${target}..."
        rustup target add "${target}" >/dev/null
        cargo build --release --locked --bin save_game_manager --target "${target}" --manifest-path "${PROJECT_DIR}/Cargo.toml"
    done
fi

WORK_DIR="${PROJECT_DIR}/target/macos"
APP="${WORK_DIR}/dmg/SaveVault.app"
rm -rf "${WORK_DIR}"
mkdir -p "${APP}/Contents/MacOS" "${APP}/Contents/Resources"

BINARIES=()
for target in "${TARGETS[@]}"; do
    binary="${PROJECT_DIR}/target/${target}/release/save_game_manager"
    [[ -x "${binary}" ]] || { echo "Error: ${binary} not found; run without --skip-cargo-build." >&2; exit 1; }
    BINARIES+=("${binary}")
done
echo "==> Combining ${TARGETS[*]} into one executable..."
lipo -create -output "${APP}/Contents/MacOS/save_game_manager" "${BINARIES[@]}"

GIT_CACHE="${PROJECT_DIR}/target/macos-git/${GIT_VERSION}"

fetch_git_source() {
    local tarball="${GIT_SOURCE:-${GIT_CACHE}/git-${GIT_VERSION}.tar.xz}"
    if [[ ! -f "${tarball}" ]]; then
        local url="https://mirrors.edge.kernel.org/pub/software/scm/git/git-${GIT_VERSION}.tar.xz"
        echo "==> Downloading ${url}..." >&2
        curl -fsSL "${url}" -o "${tarball}"
    fi
    if [[ "$(shasum -a 256 "${tarball}" | cut -d' ' -f1)" != "${GIT_SHA256}" ]]; then
        echo "Error: ${tarball} does not match the pinned SHA-256 of git ${GIT_VERSION}." >&2
        exit 1
    fi
    printf '%s\n' "${tarball}"
}

# RUNTIME_PREFIX: git finds its helpers and templates relative to itself, wherever the app is.
build_git_for_arch() {
    local arch="$1" tarball="$2"
    local src="${GIT_CACHE}/src-${arch}" dest="${GIT_CACHE}/${arch}"
    [[ -x "${dest}/bin/git" ]] && return 0
    echo "==> Building git ${GIT_VERSION} for ${arch}..."
    rm -rf "${src}" "${dest}.tmp"
    mkdir -p "${src}"
    tar -xf "${tarball}" -C "${src}" --strip-components 1
    local flags="-O2 -arch ${arch} -mmacosx-version-min=11.0"
    # Git 2.55+ builds a Rust libgitcore.a for the host arch by default, breaking x86_64 cross-compiles on Apple Silicon.
    make -C "${src}" -j "$(sysctl -n hw.ncpu)" uname_M="${arch}" \
        prefix=/usr/local RUNTIME_PREFIX=YesPlease NO_GETTEXT=YesPlease NO_TCLTK=YesPlease \
        NO_PERL=YesPlease NO_PYTHON=YesPlease NO_RUST=1 SKIP_DASHED_BUILT_INS=YesPlease \
        INSTALL_SYMLINKS=YesPlease CFLAGS="${flags}" LDFLAGS="${flags}" \
        DESTDIR="${dest}.tmp" install >/dev/null
    mv "${dest}.tmp/usr/local" "${dest}"
    rm -rf "${src}" "${dest}.tmp"
}

# One git tree whose executables hold every requested architecture.
combine_git() {
    local combined="${GIT_CACHE}/${ARCHS}"
    rm -rf "${combined}"
    local first="${GIT_ARCHS[0]}"
    cp -R "${GIT_CACHE}/${first}" "${combined}"
    local file arch
    while IFS= read -r file; do
        local slices=()
        for arch in "${GIT_ARCHS[@]}"; do
            slices+=("${GIT_CACHE}/${arch}/${file}")
        done
        lipo -create -output "${combined}/${file}" "${slices[@]}"
    done < <(cd "${combined}" && find . -type f -perm -u+x | while IFS= read -r f; do
        file "${f}" | grep -q 'Mach-O' && printf '%s\n' "${f#./}"
    done)
    printf '%s\n' "${combined}"
}

# A Mac without Homebrew must be able to run it: only system libraries may be linked.
check_git_links() {
    local dir="$1" f foreign
    while IFS= read -r f; do
        foreign="$(otool -L "${f}" | awk '/^[[:space:]]/ {print $1}' | grep -vE '^(/usr/lib/|/System/)' || true)"
        if [[ -n "${foreign}" ]]; then
            echo "Error: ${f} links libraries a stock Mac lacks: ${foreign}" >&2
            exit 1
        fi
    done < <(find "${dir}" -type f -perm -u+x -exec sh -c 'file "$1" | grep -q Mach-O' _ {} \; -print)
}

bundle_git() {
    mkdir -p "${GIT_CACHE}"
    local tarball target
    tarball="$(fetch_git_source)"
    GIT_ARCHS=()
    for target in "${TARGETS[@]}"; do
        GIT_ARCHS+=("${target%%-*}")
    done
    GIT_ARCHS=("${GIT_ARCHS[@]/aarch64/arm64}")
    for arch in "${GIT_ARCHS[@]}"; do
        build_git_for_arch "${arch}" "${tarball}"
    done
    local combined
    combined="$(combine_git)"
    check_git_links "${combined}"
    ditto "${combined}" "${APP}/Contents/Resources/git"
    # Each executable gets its own ad hoc signature; Apple silicon refuses unsigned code.
    find "${APP}/Contents/Resources/git" -type f -perm -u+x -exec sh -c 'file "$1" | grep -q Mach-O' _ {} \; \
        -exec codesign --force --sign - {} \;
    echo "==> Bundled $("${APP}/Contents/Resources/git/bin/git" --version) for ${GIT_ARCHS[*]}"
}
bundle_git

make_icon() {
    local svg="${PROJECT_DIR}/assets/savevault.svg"
    local iconset="${WORK_DIR}/SaveVault.iconset"
    mkdir -p "${iconset}"
    # Quick Look renders SVG on every Mac; no extra tools needed.
    qlmanage -t -s 1024 -o "${WORK_DIR}" "${svg}" >/dev/null 2>&1 || return 1
    local png="${WORK_DIR}/savevault.svg.png"
    [[ -f "${png}" ]] || return 1
    for size in 16 32 128 256 512; do
        sips -z "${size}" "${size}" "${png}" --out "${iconset}/icon_${size}x${size}.png" >/dev/null
        sips -z $((size * 2)) $((size * 2)) "${png}" --out "${iconset}/icon_${size}x${size}@2x.png" >/dev/null
    done
    iconutil -c icns -o "${APP}/Contents/Resources/SaveVault.icns" "${iconset}"
}
if make_icon; then
    ICON_KEY="<key>CFBundleIconFile</key><string>SaveVault</string>"
else
    echo "Note: could not render the icon; the app gets the default icon." >&2
    ICON_KEY=""
fi

cat > "${APP}/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>SaveVault</string>
  <key>CFBundleDisplayName</key><string>SaveVault</string>
  <key>CFBundleIdentifier</key><string>io.github.jimvekemans.SaveVault</string>
  <key>CFBundleExecutable</key><string>save_game_manager</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${BUNDLE_VERSION}</string>
  <key>CFBundleVersion</key><string>${BUNDLE_VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  ${ICON_KEY}
</dict>
</plist>
EOF

echo "==> Signing ad hoc (no Developer ID)..."
codesign --force --deep --sign - "${APP}"

cp "${PROJECT_DIR}/README.md" "${PROJECT_DIR}/LICENSE" "${PROJECT_DIR}/THIRD_PARTY_NOTICES.md" "${WORK_DIR}/dmg/"
ln -s /Applications "${WORK_DIR}/dmg/Applications"

mkdir -p "$(dirname -- "${OUTPUT_PATH}")"
echo "==> Packing ${OUTPUT_PATH}..."
hdiutil create -volname "SaveVault ${APP_VERSION}" -srcfolder "${WORK_DIR}/dmg" -ov -format UDZO "${OUTPUT_PATH}" >/dev/null
ls -lh "${OUTPUT_PATH}"
