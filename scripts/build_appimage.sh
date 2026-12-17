#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
ARCH="$(uname -m)"

APP_VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "${PROJECT_DIR}/Cargo.toml" | head -n1)"
SKIP_CARGO_BUILD=0
REQUIRE_BUNDLED_GIT=0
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
  --skip-cargo-build     Reuse existing target/release/save_game_manager binary
  --require-bundled-git  Fail if git, patchelf, or git-remote-http cannot be bundled (used in CI)
  --output <PATH>        Custom output AppImage path (default: dist/SaveVault-${APP_VERSION}-${ARCH}.AppImage)
  -h, --help             Show this help message and exit

The desktop file and AppStream metadata are checked with desktop-file-validate and
appstreamcli when they are installed (as AppImageHub does); a failed check stops the build.

The window libraries listed in BUNDLED_LIBS are copied from this system into the AppImage, so
they must be installed (on Ubuntu: libxkbcommon-x11-0, libxcursor1, libxi6, libwayland-egl1).
It also bundles this system's git (and its HTTPS helper with the libraries it needs) when git
and patchelf are installed, so users need no git of their own. Without patchelf, bundling git
is skipped with a note (SaveVault falls back to git on PATH) unless --require-bundled-git is set.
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
        --require-bundled-git)
            REQUIRE_BUNDLED_GIT=1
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
        cargo build --release --locked --manifest-path "${PROJECT_DIR}/Cargo.toml"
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
# Licences, including those of the bundled git and libraries (THIRD_PARTY_NOTICES.md).
install -D -m 644 -t "${APPDIR}/usr/share/doc/savevault" \
    "${PROJECT_DIR}/LICENSE" "${PROJECT_DIR}/THIRD_PARTY_NOTICES.md"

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

# Libraries AppImages leave to the host system (AppImage's excludelist, pinned from
# https://github.com/AppImageCommunity/pkg2appimage/blob/master/excludelist); everything else
# the bundled git needs is copied.
HOST_LIBS=(
    ld-linux.so.2 ld-linux-x86-64.so.2 libanl.so.1 libBrokenLocale.so.1 libcidn.so.1 libc.so.6
    libdl.so.2 libm.so.6 libmvec.so.1 libnss_compat.so.2 libnss_dns.so.2 libnss_files.so.2
    libnss_hesiod.so.2 libnss_nisplus.so.2 libnss_nis.so.2 libpthread.so.0 libresolv.so.2
    librt.so.1 libthread_db.so.1 libutil.so.1 libstdc++.so.6 libGL.so.1 libEGL.so.1
    libGLdispatch.so.0 libGLX.so.0 libOpenGL.so.0 libdrm.so.2 libglapi.so.0 libgbm.so.1
    libxcb.so.1 libX11.so.6 libX11-xcb.so.1 libwayland-client.so.0 libasound.so.2
    libfontconfig.so.1 libfreetype.so.6 libharfbuzz.so.0 libcom_err.so.2 libexpat.so.1
    libgcc_s.so.1 libgpg-error.so.0 libICE.so.6 libSM.so.6 libusb-1.0.so.0 libuuid.so.1
    libz.so.1 libjack.so.0 libpipewire-0.3.so.0 libxcb-dri3.so.0 libxcb-dri2.so.0
    libfribidi.so.0 libgmp.so.10
)
# Users without git get this one (src/git_program.rs finds it). Only git itself and its HTTPS
# helper are copied: every command SaveVault runs is built into git, and SSH uses the system ssh.
# The local transports start git-upload-pack and friends, which are git under another name.
GIT_SELF_LINKS=(git git-upload-pack git-receive-pack git-upload-archive)

copy_needed_libs() {
    local binary lib path
    for binary in "$@"; do
        while read -r lib path; do
            lib="${lib##*/}"
            if [[ " ${HOST_LIBS[*]} " == *" ${lib} "* || -e "${APPDIR}/usr/lib/${lib}" ]]; then
                continue
            fi
            install -m 644 "$(readlink -f "${path}")" "${APPDIR}/usr/lib/${lib}"
        done < <(ldd "${binary}" | awk '$2 == "=>" && $3 ~ /^\// { print $1, $3 }')
    done
}

bundle_git() {
    local system_git="" exec_path=""
    local missing=()
    if ! system_git="$(command -v git)"; then
        missing+=("git")
    fi
    if ! command -v patchelf >/dev/null 2>&1; then
        missing+=("patchelf")
    fi
    if [[ -n "${system_git}" ]]; then
        exec_path="$("${system_git}" --exec-path)"
        if [[ ! -f "${exec_path}/git-remote-http" ]]; then
            missing+=("git-remote-http (${exec_path}/git-remote-http)")
        fi
    fi

    if [[ ${#missing[@]} -gt 0 ]]; then
        local missing_str
        missing_str="$(printf ', %s' "${missing[@]}")"
        missing_str="${missing_str#, }"
        local hint=""
        if ! command -v patchelf >/dev/null 2>&1; then
            hint=" Install patchelf to bundle git."
        fi
        if [[ "${REQUIRE_BUNDLED_GIT}" -eq 1 ]]; then
            echo "Error: cannot bundle git; missing ${missing_str} (see --help)." >&2
            exit 1
        fi
        echo "Note: missing ${missing_str}; building without bundled git (SaveVault will use git from PATH).${hint}" >&2
        return 0
    fi
    local git_dir="${APPDIR}/usr/lib/git"
    local core="${git_dir}/libexec/git-core"
    mkdir -p "${git_dir}/bin" "${core}" "${git_dir}/templates"
    install -m 755 "$(readlink -f "${system_git}")" "${git_dir}/bin/git"
    install -m 755 "$(readlink -f "${exec_path}/git-remote-http")" "${core}/git-remote-http"
    ln -s git-remote-http "${core}/git-remote-https"
    local link
    for link in "${GIT_SELF_LINKS[@]}"; do
        ln -s ../../bin/git "${core}/${link}"
    done
    copy_needed_libs "${git_dir}/bin/git" "${core}/git-remote-http"
    # DT_RPATH (not RUNPATH) also covers the libraries those libraries load.
    patchelf --force-rpath --set-rpath '$ORIGIN/../..' "${git_dir}/bin/git"
    patchelf --force-rpath --set-rpath '$ORIGIN/../../..' "${core}/git-remote-http"
    echo "==> Bundled $("${git_dir}/bin/git" --version) in usr/lib/git"
}
bundle_git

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

# appimagetool is downloaded and run, so it is pinned to a fixed release and checked against
# the SHA-256 GitHub publishes for that release asset (api.github.com/repos/AppImage/appimagetool/
# releases, field "digest"); the moving "continuous" build is not used. Release 1.9.0 and older
# publish no digest. Bump the tag and the digests together.
APPIMAGETOOL_TAG="1.9.1"
declare -A APPIMAGETOOL_SHA256=(
    [x86_64]="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"
    [aarch64]="f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158"
)

file_sha256() {
    sha256sum -- "$1" | cut -d' ' -f1
}

download_appimagetool() {
    local url="$1" target="$2"
    echo "==> Downloading appimagetool ${APPIMAGETOOL_TAG} from ${url}..." >&2
    mkdir -p "${WORK_DIR}"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "${url}" -o "${target}"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "${target}" "${url}"
    else
        echo "Error: neither appimagetool nor curl/wget is installed." >&2
        return 1
    fi
}

resolve_appimagetool() {
    if command -v appimagetool >/dev/null 2>&1; then
        command -v appimagetool
        return 0
    fi

    local expected="${APPIMAGETOOL_SHA256[${ARCH}]:-}"
    if [[ -z "${expected}" ]]; then
        echo "Error: no pinned appimagetool for ${ARCH}; install appimagetool and put it on PATH." >&2
        return 1
    fi
    local cached="${WORK_DIR}/appimagetool-${APPIMAGETOOL_TAG}-${ARCH}.AppImage"
    if [[ -f "${cached}" && "$(file_sha256 "${cached}")" == "${expected}" ]]; then
        printf '%s\n' "${cached}"
        return 0
    fi

    # Checked before the file is made executable, and never kept when it does not match.
    local partial="${cached}.part"
    download_appimagetool \
        "https://github.com/AppImage/appimagetool/releases/download/${APPIMAGETOOL_TAG}/appimagetool-${ARCH}.AppImage" \
        "${partial}"
    if [[ "$(file_sha256 "${partial}")" != "${expected}" ]]; then
        rm -f -- "${partial}"
        echo "Error: the downloaded appimagetool ${APPIMAGETOOL_TAG} does not match its pinned" \
            "SHA-256 ${expected}; it was not used." >&2
        return 1
    fi
    chmod 755 "${partial}"
    mv -f -- "${partial}" "${cached}"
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
