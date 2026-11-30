#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
ARCH="$(uname -m)"

APP_VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "${PROJECT_DIR}/Cargo.toml" | head -n1)"
SKIP_CARGO_BUILD=0
# GitHub repository the update information points at (releases carry the .zsync file)
GITHUB_OWNER="jimvekemans"
GITHUB_REPO="SaveVault"
# AppImageHub naming: <App>-<version>-<arch>.AppImage
OUTPUT_PATH="${PROJECT_DIR}/dist/SaveVault-${APP_VERSION}-${ARCH}.AppImage"

usage() {
    cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Builds the release binaries (target/release/save_game_manager and
target/release/retroarch-mkb-bridge) and packages them into an executable Linux AppImage.

Options:
  --skip-cargo-build    Reuse existing target/release/save_game_manager binary
  --output <PATH>       Custom output AppImage path (default: dist/SaveVault-${APP_VERSION}-${ARCH}.AppImage)
  -h, --help            Show this help message and exit

The desktop file and AppStream metadata are checked with desktop-file-validate and
appstreamcli when they are installed (as AppImageHub does); a failed check stops the build.

The window libraries listed in BUNDLED_LIBS are copied from this system into the AppImage, so
they must be installed (on Ubuntu: libxkbcommon-x11-0, libxcursor1, libxi6, libwayland-egl1).
Build on the oldest system the AppImage should run on: it needs that glibc or newer.

When zsyncmake is installed (package zsync), the AppImage gets update information pointing at
the GitHub releases of ${GITHUB_OWNER}/${GITHUB_REPO}, and a matching .zsync file is written
next to it. Publish both in the same release. Without zsyncmake neither is made.
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --skip-cargo-build)
            SKIP_CARGO_BUILD=1
            shift
            ;;
        --output)
            if [[ $# -lt 2 ]]; then
                echo "Error: --output requires a file path argument" >&2
                exit 1
            fi
            OUTPUT_PATH="$2"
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

# Libraries the window toolkit loads at run time that AppImage's excludelist does not expect
# on every system (https://github.com/AppImageCommunity/pkg2appimage/blob/master/excludelist).
# X11, xcb, GL, EGL and wayland-client always come from the host.
BUNDLED_LIBS=(
    libxkbcommon.so.0 libxkbcommon-x11.so.0 libxcb-xkb.so.1
    libXcursor.so.1 libXi.so.6 libXrender.so.1 libXfixes.so.3 libXext.so.6
    libwayland-egl.so.1
)
# The binary looks in ../lib next to itself first (RPATH, not LD_LIBRARY_PATH, so git, ssh
# and anything SaveVault opens keep using the system's own libraries).
BUNDLE_RPATH='$ORIGIN/../lib'

RELEASE_BIN="${PROJECT_DIR}/target/release/save_game_manager"
if [[ "${SKIP_CARGO_BUILD}" -eq 0 ]]; then
    echo "==> Building release binary via cargo build --release..."
    RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,--disable-new-dtags,-rpath,${BUNDLE_RPATH}" \
        cargo build --release --manifest-path "${PROJECT_DIR}/Cargo.toml"
fi

if [[ ! -x "${RELEASE_BIN}" ]]; then
    echo "Error: release binary not found or not executable at ${RELEASE_BIN}" >&2
    exit 1
fi
if ! readelf -d "${RELEASE_BIN}" | grep -qF "Library rpath: [${BUNDLE_RPATH}]"; then
    echo "Error: ${RELEASE_BIN} was not built by this script (no RPATH ${BUNDLE_RPATH});" \
        "run without --skip-cargo-build." >&2
    exit 1
fi

WORK_DIR="${PROJECT_DIR}/target/appimage"
APPDIR="${WORK_DIR}/SaveVault.AppDir"
rm -rf "${APPDIR}"
mkdir -p \
    "${APPDIR}/usr/bin" \
    "${APPDIR}/usr/share/applications" \
    "${APPDIR}/usr/share/icons/hicolor/256x256/apps" \
    "${APPDIR}/usr/share/icons/hicolor/scalable/apps" \
    "${APPDIR}/usr/share/metainfo"

echo "==> Staging SaveVault.AppDir from ${RELEASE_BIN}..."
install -m 755 "${RELEASE_BIN}" "${APPDIR}/usr/bin/save_game_manager"
BRIDGE_BIN="${PROJECT_DIR}/target/release/retroarch-mkb-bridge"
if [[ ! -x "${BRIDGE_BIN}" ]]; then
    echo "Error: release bridge binary not found or not executable at ${BRIDGE_BIN}. Re-run without --skip-cargo-build." >&2
    exit 1
fi
install -m 755 "${BRIDGE_BIN}" "${APPDIR}/usr/bin/retroarch-mkb-bridge"

bundle_libs() {
    local arch_tag="${ARCH}"
    [[ "${ARCH}" == "x86_64" ]] && arch_tag="x86-64"
    mkdir -p "${APPDIR}/usr/lib"
    local lib path
    for lib in "${BUNDLED_LIBS[@]}"; do
        path="$(ldconfig -p | awk -v lib="${lib}" -v arch="${arch_tag}" '!found && $1 == lib && index($0, arch) { print $NF; found = 1 }')"
        if [[ -z "${path}" ]]; then
            echo "Error: ${lib} is not installed here, so it cannot be bundled (see --help)." >&2
            exit 1
        fi
        install -m 644 "$(readlink -f "${path}")" "${APPDIR}/usr/lib/${lib}"
    done
    echo "==> Bundled ${#BUNDLED_LIBS[@]} window libraries in usr/lib"
}
bundle_libs

ICON_SRC="${PROJECT_DIR}/assets/savevault.svg"
if [[ ! -f "${ICON_SRC}" ]]; then
    echo "Error: icon file missing at ${ICON_SRC}" >&2
    exit 1
fi
install -m 644 "${ICON_SRC}" "${APPDIR}/usr/share/icons/hicolor/scalable/apps/savevault.svg"

ICON_PNG="${APPDIR}/savevault.png"
if command -v rsvg-convert >/dev/null 2>&1; then
    rsvg-convert -w 256 -h 256 "${ICON_SRC}" -o "${ICON_PNG}"
elif command -v magick >/dev/null 2>&1; then
    magick -background none -density 256 "${ICON_SRC}" -resize 256x256 "${ICON_PNG}"
elif command -v convert >/dev/null 2>&1; then
    convert -background none -density 256 "${ICON_SRC}" -resize 256x256 "${ICON_PNG}"
fi
if [[ -f "${ICON_PNG}" ]]; then
    install -m 644 "${ICON_PNG}" "${APPDIR}/.DirIcon"
    install -m 644 "${ICON_PNG}" "${APPDIR}/usr/share/icons/hicolor/256x256/apps/savevault.png"
else
    install -m 644 "${ICON_SRC}" "${APPDIR}/savevault.svg"
    install -m 644 "${ICON_SRC}" "${APPDIR}/.DirIcon"
fi

cat > "${APPDIR}/savevault.desktop" <<EOF
[Desktop Entry]
Type=Application
Version=1.0
Name=SaveVault
GenericName=Game Save Manager
Comment=Automatic game save backup, profiles, rollback and sync
Exec=save_game_manager
Icon=savevault
Terminal=false
Categories=Utility;Archiving;
Keywords=game;save;backup;git;github;steam;gog;epic;
StartupWMClass=savevault
X-AppImage-Version=${APP_VERSION}
EOF
install -m 644 "${APPDIR}/savevault.desktop" "${APPDIR}/usr/share/applications/savevault.desktop"

RELEASE_DATE="$(date -u +%Y-%m-%d)"
RELEASE_TYPE="stable"
if [[ "${APP_VERSION}" == *-* ]]; then
    RELEASE_TYPE="development"
fi
cat > "${APPDIR}/usr/share/metainfo/io.github.jimvekemans.SaveVault.appdata.xml" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<component type="desktop-application">
  <id>io.github.jimvekemans.SaveVault</id>
  <name>SaveVault</name>
  <summary>Back up, restore and sync game saves</summary>
  <developer_name>Jim Vekemans</developer_name>
  <metadata_license>MIT</metadata_license>
  <project_license>MIT</project_license>
  <description>
    <p>SaveVault finds your installed games and their save folders, snapshots every change, and lets you go back to any earlier point.</p>
    <ul>
      <li>Finds games from Steam, GOG, Epic, Heroic, Lutris, Bottles, RetroArch and more</li>
      <li>Keeps separate save profiles per game and records mod setups</li>
      <li>Syncs saves between PCs through a private git repository</li>
    </ul>
  </description>
  <launchable type="desktop-id">savevault.desktop</launchable>
  <url type="homepage">https://github.com/jimvekemans/SaveVault</url>
  <url type="bugtracker">https://github.com/jimvekemans/SaveVault/issues</url>
  <content_rating type="oars-1.1"/>
  <releases>
    <release version="${APP_VERSION}" date="${RELEASE_DATE}" type="${RELEASE_TYPE}"/>
  </releases>
  <provides>
    <binary>save_game_manager</binary>
    <binary>retroarch-mkb-bridge</binary>
  </provides>
</component>
EOF

# AppRun only starts the app. A menu entry is added only when the user switches it on in
# Settings ("Show SaveVault in the app menu"); nothing is written on start.
cat > "${APPDIR}/AppRun" <<'EOF'
#!/usr/bin/env sh
HERE="$(dirname "$(readlink -f "${0}")")"
export PATH="${HERE}/usr/bin:${PATH}"
exec "${HERE}/usr/bin/save_game_manager" "$@"
EOF
chmod 755 "${APPDIR}/AppRun"

resolve_appimagetool() {
    if command -v appimagetool >/dev/null 2>&1; then
        command -v appimagetool
        return 0
    fi

    local cached="${WORK_DIR}/appimagetool-${ARCH}.AppImage"
    if [[ ! -x "${cached}" ]]; then
        local url="https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-${ARCH}.AppImage"
        echo "==> Downloading appimagetool from ${url}..." >&2
        mkdir -p "${WORK_DIR}"
        if command -v curl >/dev/null 2>&1; then
            curl -fsSL "${url}" -o "${cached}"
        elif command -v wget >/dev/null 2>&1; then
            wget -qO "${cached}" "${url}"
        else
            echo "Error: neither appimagetool nor curl/wget is installed." >&2
            return 1
        fi
        chmod 755 "${cached}"
    fi
    printf '%s\n' "${cached}"
}

validate_appdir() {
    if command -v desktop-file-validate >/dev/null 2>&1; then
        echo "==> desktop-file-validate"
        desktop-file-validate "${APPDIR}/savevault.desktop"
    else
        echo "Note: desktop-file-validate not installed; skipping the desktop file check." >&2
    fi
    if command -v appstreamcli >/dev/null 2>&1; then
        echo "==> appstreamcli validate-tree"
        appstreamcli validate-tree --no-net "${APPDIR}"
    else
        echo "Note: appstreamcli not installed; skipping the AppStream check." >&2
    fi
}

validate_appdir

# Update information lets AppImageUpdate and app stores fetch only the changed parts of a newer
# release from GitHub. It needs the .zsync file appimagetool makes with zsyncmake, published
# next to the AppImage. Release candidates follow every release; final versions only final ones.
gather_update_args() {
    if ! command -v zsyncmake >/dev/null 2>&1; then
        echo "Note: zsyncmake (package zsync) not installed; building without update information." >&2
        return 0
    fi
    local channel="latest"
    if [[ "${APP_VERSION}" == *-* ]]; then
        channel="latest-all"
    fi
    printf '%s\n' "-u" "gh-releases-zsync|${GITHUB_OWNER}|${GITHUB_REPO}|${channel}|SaveVault-*-${ARCH}.AppImage.zsync"
}

APPIMAGETOOL="$(resolve_appimagetool)"
mkdir -p "$(dirname -- "${OUTPUT_PATH}")"
OUTPUT_PATH="$(cd -- "$(dirname -- "${OUTPUT_PATH}")" && pwd)/$(basename -- "${OUTPUT_PATH}")"
mapfile -t UPDATE_ARGS < <(gather_update_args)

EXTRACT_ARGS=()
if ! "${APPIMAGETOOL}" --version >/dev/null 2>&1; then
    EXTRACT_ARGS=(--appimage-extract-and-run)
fi

echo "==> Packaging AppImage at ${OUTPUT_PATH}..."
# Run from the output folder: zsyncmake writes the .zsync file into the current folder.
(
    cd -- "$(dirname -- "${OUTPUT_PATH}")"
    ARCH="${ARCH}" "${APPIMAGETOOL}" "${EXTRACT_ARGS[@]}" --no-appstream "${UPDATE_ARGS[@]}" \
        "${APPDIR}" "${OUTPUT_PATH}"
)
chmod 755 "${OUTPUT_PATH}"
if [[ ${#UPDATE_ARGS[@]} -gt 0 && ! -f "${OUTPUT_PATH}.zsync" ]]; then
    echo "Error: appimagetool did not write ${OUTPUT_PATH}.zsync." >&2
    exit 1
fi

DEFAULT_LINK="${PROJECT_DIR}/SaveVault-${ARCH}.AppImage"
if [[ "${OUTPUT_PATH}" == "${PROJECT_DIR}/dist/SaveVault-${APP_VERSION}-${ARCH}.AppImage" ]]; then
    ln -sfn "dist/SaveVault-${APP_VERSION}-${ARCH}.AppImage" "${DEFAULT_LINK}"
fi

echo "==> Built AppImage successfully:"
ls -lh "${OUTPUT_PATH}"
if [[ -f "${OUTPUT_PATH}.zsync" ]]; then
    ls -lh "${OUTPUT_PATH}.zsync"
fi
