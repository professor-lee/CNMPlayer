#!/bin/sh
# CNMPlayer installer: GNU/Linux (glibc) and macOS. No sudo, no profile edits.
# Usage: curl -fsSL https://cnmplayer.professorlee.work/install.sh | sh
# Env:   CNMPLAYER_VERSION (vX.Y.Z, default latest), CNMPLAYER_INSTALL_DIR.
#         CNMPLAYER_FONT (auto: ask [y/N], always: opt in, never: skip).
# Each install keeps a private version directory under the bin directory and
# switches the cnmplayer symlink once, after checksum, archive and notices are
# verified. Everything runs from main(), so a truncated pipe installs nothing.

set -eu
REPO=professor-lee/CNMPlayer
BASE=https://github.com/$REPO/releases
STAGE='' LINK_DIR='' OLD_DIR='' OLD_LINK='' KEEP=0

# Keep the summary on stdout and all progress on stderr, including curl's own
# byte-based meter. A transfer with no known length gets its moving indicator.
LIVE=0
if [ -t 2 ] && [ "${TERM:-}" != dumb ]; then LIVE=1; fi

progress() {
    case $1 in
        1) _label='Checking environment' ;;
        2) _label='Resolving release' ;;
        3) _label='Downloading CNMPlayer' ;;
        4) _label='Verifying & extracting' ;;
        5) _label='Installing CNMPlayer' ;;
        6) _label='Installing Nerd Font' ;;
    esac
    if [ "$#" -eq 1 ] || [ "$LIVE" = 0 ]; then
        if [ "${2:-0}" -eq 0 ]; then printf '[%s/6] %s\n' "$1" "$_label" >&2; fi
        return 0
    fi
    _cells=$(( $2 / 5 ))
    printf '\r[%s/6] %-23s [%.*s%.*s] %3d%%' "$1" "$_label" \
        "$_cells" '====================' "$((20 - _cells))" '--------------------' "$2" >&2
    if [ "$2" = 100 ]; then printf '\n' >&2; fi
}

transfer() {
    if [ "$LIVE" = 1 ]; then fetch --progress-bar "$@"
    else fetch -s "$@"; fi
}

die() {
    if [ "$LIVE" = 1 ]; then printf '\n' >&2; fi
    printf 'error: %s\n' "$*" >&2
    exit 1
}
say() { printf '%s\n' "$*"; }

cleanup() {
    if [ -n "${LINK_DIR:-}" ]; then
        rm -f "$LINK_DIR/cnmplayer" 2>/dev/null || true
        rmdir "$LINK_DIR" 2>/dev/null || true
        LINK_DIR=
    fi
    [ -n "${STAGE:-}" ] || return 0
    if [ "${KEEP:-0}" = 1 ]; then STAGE=; return 0; fi
    chmod u+w "$STAGE" 2>/dev/null || true
    rm -f "$STAGE/cnmplayer" "$STAGE/LICENSE" "$STAGE/THIRD_PARTY_NOTICES.md" \
        "$STAGE/install-receipt" "$STAGE/SHA256SUMS" 2>/dev/null || true
    [ -n "${ASSET:-}" ] && rm -f "$STAGE/$ASSET" 2>/dev/null || true
    rmdir "$STAGE" 2>/dev/null || true
    STAGE=
}

fetch() {
    curl -q -fSL --proto '=https' --proto-redir '=https' \
        --connect-timeout 10 --max-time 300 \
        --retry 3 --retry-delay 1 --retry-connrefused "$@"
}

tag_ok() {
    case "$1" in *[!0-9A-Za-z._-]*) return 1 ;; esac
    printf '%s\n' "$1" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$'
}

sha_of() {
    if [ "$SHA_KIND" = sha256sum ]; then _raw=$(sha256sum < "$1") || return 1
    else _raw=$(shasum -a 256 < "$1") || return 1; fi
    printf '%s\n' "$_raw" | awk '{print $1}'
}

platform() {
    _os=$(uname -s) || die "cannot determine the operating system"
    _cpu=$(uname -m) || die "cannot determine the CPU architecture"
    case "$_os" in
    Linux|GNU/Linux)
        _glibc=0
        if command -v getconf >/dev/null 2>&1; then
            case "$(getconf GNU_LIBC_VERSION 2>/dev/null || true)" in glibc\ [0-9]*) _glibc=1 ;; esac
        fi
        if [ "$_glibc" -eq 0 ] && command -v ldd >/dev/null 2>&1; then
            _ldd=$(ldd --version 2>&1 || true)
            case "$_ldd" in *musl*) die "musl libc is not supported; glibc is required" ;; esac
            case "$_ldd" in *"GNU libc"*|*GLIBC*) _glibc=1 ;; esac
        fi
        [ "$_glibc" -eq 1 ] || die "cannot confirm glibc; only GNU/Linux glibc builds are supported"
        case "$_cpu" in
            x86_64|amd64|x64) ARCH=amd64 ;;
            aarch64|arm64|arm64e) ARCH=aarch64 ;;
            *) die "unsupported Linux CPU architecture: $_cpu" ;;
        esac
        OS=linux EXT=tar.xz TMODE=J ;;
    Darwin|macOS|MacOSX)
        case "$_cpu" in
            x86_64|amd64|x64)
                if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ] \
                    || [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
                    ARCH=aarch64
                else
                    ARCH=amd64
                fi ;;
            arm64|aarch64|arm64e) ARCH=aarch64 ;;
            *) die "unsupported macOS CPU architecture: $_cpu" ;;
        esac
        OS=macos EXT=tar.gz TMODE=z ;;
    *) die "unsupported operating system: $_os (only GNU/Linux and macOS)" ;;
    esac
}

pick_tag() {
    if [ -n "${CNMPLAYER_VERSION:-}" ]; then
        TAG=$CNMPLAYER_VERSION
        tag_ok "$TAG" || die "invalid CNMPLAYER_VERSION '$TAG': expected a tag such as v0.7.5"
        return
    fi
    _url=$(fetch -sI -o /dev/null -w '%{url_effective}' "$BASE/latest") \
        || die "failed to resolve the latest release"
    case "$_url" in
        "$BASE"/tag/*) TAG=${_url#"$BASE"/tag/} ;;
        *) die "unexpected latest release URL: $_url" ;;
    esac
    tag_ok "$TAG" || die "could not resolve a stable latest release from: $_url"
}

setup() {
    if [ -n "${CNMPLAYER_INSTALL_DIR:-}" ]; then
        case "$CNMPLAYER_INSTALL_DIR" in /*) INSTALL_DIR=$CNMPLAYER_INSTALL_DIR ;; *) INSTALL_DIR=$PWD/$CNMPLAYER_INSTALL_DIR ;; esac
    else
        [ -n "${HOME:-}" ] || die "HOME is not set; set CNMPLAYER_INSTALL_DIR"
        INSTALL_DIR=$HOME/.local/bin
    fi
    while [ "$INSTALL_DIR" != / ] && [ "${INSTALL_DIR%/}" != "$INSTALL_DIR" ]; do INSTALL_DIR=${INSTALL_DIR%/}; done
    PRIV=$INSTALL_DIR/.cnmplayer
    LAUNCHER=$INSTALL_DIR/cnmplayer
    mkdir -p "$INSTALL_DIR" || die "cannot create install directory: $INSTALL_DIR"
    [ -w "$INSTALL_DIR" ] || die "install directory is not writable: $INSTALL_DIR"
    if [ -L "$PRIV" ] || { [ -e "$PRIV" ] && [ ! -d "$PRIV" ]; }; then
        die "refusing to use non-directory private path: $PRIV"
    fi
}

existing_hashes() {
    if [ -L "$PRIV" ] || [ ! -d "$OLD_DIR" ] || [ -L "$OLD_DIR" ] \
        || [ ! -f "$OLD_DIR/cnmplayer" ] || [ -L "$OLD_DIR/cnmplayer" ]; then
        die "refusing to overwrite broken managed install: $LAUNCHER"
    fi
    _rec=$OLD_DIR/install-receipt
    [ -f "$_rec" ] && [ ! -L "$_rec" ] || die "refusing to overwrite install without receipt: $LAUNCHER"
    _receipt_hash=$(sha_of "$_rec") || die "cannot hash existing receipt"
    _binary_hash=$(sha_of "$OLD_DIR/cnmplayer") || die "cannot hash existing install"
}

owner() {
    if [ -L "$LAUNCHER" ]; then
        OLD_LINK=$(readlink "$LAUNCHER") || die "cannot read launcher symlink: $LAUNCHER"
        case "$OLD_LINK" in .cnmplayer/*/cnmplayer) ;; *) die "refusing to overwrite third-party symlink: $LAUNCHER" ;; esac
        _name=${OLD_LINK#.cnmplayer/}
        _name=${_name%/cnmplayer}
        case "$_name" in version.??????) ;; *) die "refusing to overwrite malformed managed symlink: $LAUNCHER" ;; esac
        case "$_name" in */*) die "refusing to overwrite malformed managed symlink: $LAUNCHER" ;; esac
        OLD_DIR=$PRIV/$_name
        existing_hashes
        _want=$(sed -n 's/^binary_sha256=//p' "$_rec" | awk 'NF {print; exit}')
        [ -n "$_want" ] || die "refusing to overwrite install with invalid receipt: $LAUNCHER"
        [ "$_binary_hash" = "$_want" ] || die "refusing to overwrite modified install: $LAUNCHER"
        OLD_RECEIPT_HASH=$_receipt_hash
        OLD_BINARY_HASH=$_binary_hash
    elif [ -e "$LAUNCHER" ]; then
        die "refusing to overwrite $LAUNCHER: not managed by this installer"
    fi
}

install_release() {
    ASSET=CNMPlayer_${TAG}_${OS}_${ARCH}.${EXT}
    _sum=$STAGE/SHA256SUMS
    _arc=$STAGE/$ASSET
    fetch -s -o "$_sum" "$BASE/download/$TAG/SHA256SUMS" || die "failed to download SHA256SUMS for $TAG"
    _want=$(awk -v n="$ASSET" '$2 == n || $2 == ("*" n) {print (NF == 2 ? $1 : "invalid")}' "$_sum") || die "cannot parse SHA256SUMS"
    [ "$(printf '%s\n' "$_want" | awk 'NF {c++} END {print c+0}')" -eq 1 ] \
        || die "SHA256SUMS must list exactly one $ASSET"
    printf '%s\n' "$_want" | grep -Eq '^[0-9a-fA-F]{64}$' \
        || die "SHA256SUMS has an invalid SHA-256 for $ASSET"
    _want=$(printf '%s\n' "$_want" | tr '[:upper:]' '[:lower:]')
    progress 2 100
    progress 3
    transfer -o "$_arc" "$BASE/download/$TAG/$ASSET" || die "failed to download $ASSET"
    [ -s "$_arc" ] || die "downloaded archive is empty: $ASSET"
    progress 4 0
    _got=$(sha_of "$_arc") || die "cannot hash downloaded archive"
    [ "$_got" = "$_want" ] || die "checksum mismatch for $ASSET"
    progress 4 25
    _members=$(tar -t"$TMODE"f "$_arc") || die "cannot list archive"
    _listing=$(tar -tv"$TMODE"f "$_arc") || die "cannot inspect archive members"
    if printf '%s\n' "$_listing" | grep -qv '^-'; then die "archive contains a non-regular member"; fi
    [ "$(printf '%s\n' "$_members" | awk 'NF {c++} END {print c+0}')" -eq 3 ] \
        || die "unexpected archive contents"
    for _f in cnmplayer LICENSE THIRD_PARTY_NOTICES.md; do
        printf '%s\n' "$_members" | grep -Fxq "$_f" || die "archive is missing $_f"
    done
    progress 4 50
    tar -x"$TMODE"f "$_arc" -C "$STAGE" cnmplayer LICENSE THIRD_PARTY_NOTICES.md \
        || die "cannot extract $ASSET"
    for _f in cnmplayer LICENSE THIRD_PARTY_NOTICES.md; do
        [ -f "$STAGE/$_f" ] && [ ! -L "$STAGE/$_f" ] && [ -s "$STAGE/$_f" ] || die "invalid or empty archive member: $_f"
    done
    progress 4 75
    chmod 755 "$STAGE/cnmplayer" || die "cannot make binary executable"
    _bin=$(sha_of "$STAGE/cnmplayer") || die "cannot hash installed binary"
    rm -f "$_sum" "$_arc"
    printf 'tag=%s\nasset=%s\nos=%s\narch=%s\nbinary_sha256=%s\n' \
        "$TAG" "$ASSET" "$OS" "$ARCH" "$_bin" > "$STAGE/install-receipt" \
        || die "cannot write install receipt"
    chmod 644 "$STAGE/LICENSE" "$STAGE/THIRD_PARTY_NOTICES.md" "$STAGE/install-receipt"
    chmod 555 "$STAGE"
}

commit() {
    _target=.cnmplayer/${STAGE##*/}/cnmplayer
    if [ -n "$OLD_DIR" ]; then
        LINK_DIR=$(mktemp -d "$PRIV/.link.XXXXXX") || die "cannot stage launcher"
        ln -s "$_target" "$LINK_DIR/cnmplayer" || die "cannot create launcher"
        # Recheck the original bytes, not just the new receipt/binary pair.
        existing_hashes
        if [ "$_receipt_hash" != "$OLD_RECEIPT_HASH" ] || [ "$_binary_hash" != "$OLD_BINARY_HASH" ]; then
            die "managed install changed while installing"
        fi
        [ "$(readlink "$LAUNCHER" 2>/dev/null || true)" = "$OLD_LINK" ] || die "launcher changed while installing"
        KEEP=1
        # Use the parent as the destination. A directory that replaces the
        # launcher during mv must collide, not receive the staged link.
        mv -f "$LINK_DIR/cnmplayer" "$INSTALL_DIR/" || { KEEP=0; die "cannot switch launcher"; }
    else
        KEEP=1
        # The target basename is cnmplayer. Name its parent as the destination so
        # a late directory at $LAUNCHER is a collision, not a directory to enter.
        ln -s "$_target" "$INSTALL_DIR/" || { KEEP=0; die "refusing to replace a file that appeared at $LAUNCHER"; }
    fi
    # Never retire the old version unless the launcher points at this one.
    if [ "$(readlink "$LAUNCHER" 2>/dev/null || true)" != "$_target" ]; then
        if [ -n "$LINK_DIR" ] && [ -L "$LINK_DIR/cnmplayer" ]; then KEEP=0; fi
        die "launcher changed during switch"
    fi
    progress 5 50
    ACTIVE_DIR=$STAGE
    STAGE=
    if [ -n "$OLD_DIR" ] && [ "$OLD_DIR" != "$ACTIVE_DIR" ]; then
        chmod u+w "$OLD_DIR" 2>/dev/null || true
        rm -f "$OLD_DIR/cnmplayer" "$OLD_DIR/LICENSE" "$OLD_DIR/THIRD_PARTY_NOTICES.md" \
            "$OLD_DIR/install-receipt" 2>/dev/null || true
        rmdir "$OLD_DIR" 2>/dev/null || true
    fi
}

# Match the playback/navigation glyphs, not just an installed family name.
font_status() {
    if [ "$OS" = linux ]; then
        _families=$(fc-list -f '%{family}\n' ':charset=f004 f00c f019 f01e f048 f04b f04c f051 f074 f08a f08f f0b6') || return 1
        if printf '%s\n' "$_families" | grep -Eiq 'Nerd ?Font|NF[MP]?([, -]|$)'; then
            printf 'present\n'
        else
            printf 'missing\n'
        fi
    else
        osascript -l JavaScript <<'JXA'
function run() {
    ObjC.import('AppKit')
    const faces = ObjC.deepUnwrap($.NSFontManager.sharedFontManager.availableFonts)
    if (!faces.length) return 'unknown'
    const icons = [0xf004, 0xf00c, 0xf019, 0xf01e, 0xf048, 0xf04b, 0xf04c, 0xf051, 0xf074, 0xf08a, 0xf08f, 0xf0b6]
    return faces.some(name => {
        if (!/NerdFont|NF[MP]?(-|$)/i.test(name)) return false
        const chars = $.NSFont.fontWithNameSize(name, 12).coveredCharacterSet
        return icons.every(code => chars.characterIsMember(code))
    }) ? 'present' : 'missing'
}
JXA
    fi
}

# The player is already active. Keep font staging and cleanup independent of it.
install_font() (
    _mode=${CNMPLAYER_FONT:-auto}
    case "$_mode" in
        never) say 'Nerd Font: skipped (CNMPLAYER_FONT=never).' ; return 0 ;;
        auto|always) ;;
        *) say 'Warning: expected CNMPLAYER_FONT=auto, always or never. Skipping font.'; return 0 ;;
    esac
    if [ -n "${SSH_TTY:-}${SSH_CONNECTION:-}${SSH_CLIENT:-}${WSL_INTEROP:-}${WSL_DISTRO_NAME:-}" ]; then
        say 'Nerd Font: remote session or WSL. Install and select a Nerd Font on the machine running your terminal.'
        return 0
    fi
    _status=$(font_status 2>/dev/null) || _status=unknown
    case "$_status" in
        present) say 'Nerd Font: compatible font already installed. Skipping download.'; return 0 ;;
        missing) ;;
        *) say 'Warning: could not check installed fonts. Select a Nerd Font in your terminal if icons are missing.'; return 0 ;;
    esac

    _name='JetBrainsMono Nerd Font Mono'
    _file=JetBrainsMonoNerdFontMono-Regular.ttf
    _url='https://raw.githubusercontent.com/ryanoasis/nerd-fonts/v3.5.1/patched-fonts/JetBrainsMono/Ligatures/JetBrainsMonoNerdFontMono-Regular.ttf'
    _sha=f2a5ea6cfab397445ffab00c0370927b66d61e560a05db5db271b42006381c1a
    if [ "$OS" = linux ] && [ -n "${XDG_DATA_HOME:-}" ]; then
        _dir=$XDG_DATA_HOME/fonts
    elif [ -z "${HOME:-}" ]; then
        return 1
    elif [ "$OS" = macos ]; then
        _dir=$HOME/Library/Fonts
    else
        _dir=$HOME/.local/share/fonts
    fi
    case "$_dir" in /*) ;; *) return 1 ;; esac
    if [ -e "$_dir/$_file" ] || [ -L "$_dir/$_file" ]; then
        say "Nerd Font: leaving existing $_dir/$_file untouched. Check your terminal font settings."
        return 0
    fi
    if [ "$_mode" = auto ]; then
        # stdin carries the installer itself under curl | sh. Never read an answer from it.
        if ! [ -t 2 ] || ! ( : </dev/tty ) 2>/dev/null; then
            say 'Nerd Font: no interactive terminal. Skipping font (set CNMPLAYER_FONT=always to opt in).'
            return 0
        fi
        printf 'No compatible Nerd Font found. Install %s Regular for this user (2.6 MB)? [y/N] ' "$_name" >&2
        IFS= read -r _answer </dev/tty || _answer=''
        case "$_answer" in [yY]|[yY][eE][sS]) ;; *) say 'Nerd Font: skipped.'; return 0 ;; esac
    fi

    mkdir -p "$_dir" || return 1
    _tmp=$(mktemp -d "$_dir/.cnmplayer-font.XXXXXX") || return 1
    trap 'rm -f "$_tmp/$_file"; rmdir "$_tmp"' EXIT
    transfer --max-time 60 --retry 1 -o "$_tmp/$_file" "$_url" || return 1
    _actual=$(sha_of "$_tmp/$_file") || return 1
    if [ "$_actual" != "$_sha" ]; then
        say 'Warning: Nerd Font checksum mismatch.'
        return 1
    fi
    # A new file, directory or symlink with this basename must win the race.
    chmod 644 "$_tmp/$_file" || return 1
    ln "$_tmp/$_file" "$_dir/" || return 1
    if [ "$OS" = linux ] && command -v fc-cache >/dev/null 2>&1; then
        # A same-second install can leave a previously empty cache marked valid.
        fc-cache -f "$_dir" || say 'Warning: could not refresh the font cache. Try fc-cache -f before reopening your terminal.'
    fi
    say "Installed $_name Regular. Reopen your terminal and select '$_name' in its font settings."
    say 'This shared user font is kept when you uninstall CNMPlayer.'
)

summary() {
    say "Installed CNMPlayer $TAG ($OS/$ARCH)"
    say "  launcher: $LAUNCHER -> .cnmplayer/${ACTIVE_DIR##*/}/cnmplayer"
    say "  version:  $ACTIVE_DIR"
    say "  notices:  $ACTIVE_DIR/LICENSE"
    say "            $ACTIVE_DIR/THIRD_PARTY_NOTICES.md"
    say "  receipt:  $ACTIVE_DIR/install-receipt"
    _winner=$(command -v cnmplayer 2>/dev/null || true)
    if [ -n "$_winner" ] && [ "$_winner" != "$LAUNCHER" ]; then
        say "Warning: 'cnmplayer' resolves first to $_winner, not the launcher above."
    fi
    case "$INSTALL_DIR" in
        *:*)
            _q=$(printf '%s' "$LAUNCHER" | sed "s/'/'\\\\''/g")
            say "This directory contains ':' and cannot be a single PATH entry. Run directly:"
            say "  '$_q'" ;;
        *)
            if [ -z "$_winner" ]; then
                _q=$(printf '%s' "$INSTALL_DIR" | sed "s/'/'\\\\''/g")
                say "PATH hint: add this directory before other entries in PATH, for example:"
                say "  export PATH='$_q':\"\$PATH\""
            fi ;;
    esac
    if [ "$OS" = linux ]; then
        say "Runtime hint: GNU/Linux packages require glibc and the native libraries below."
        say "Typical packages: alsa-lib, chafa, glib2, openssl, pipewire."
    fi
    say "Re-run the same command to reinstall, update, or pin another CNMPLAYER_VERSION."
    say "Uninstall: remove $LAUNCHER and its version directory above (known files only)."
}

main() {
    [ "$#" -eq 0 ] || die "this installer takes no arguments; use CNMPLAYER_VERSION and CNMPLAYER_INSTALL_DIR"
    trap cleanup EXIT
    trap 'exit 130' HUP INT TERM
    progress 1 0
    for _c in curl tar mktemp readlink uname sed awk grep tr; do
        command -v "$_c" >/dev/null 2>&1 || die "required command not found: $_c"
    done
    if command -v sha256sum >/dev/null 2>&1; then SHA_KIND=sha256sum
    elif command -v shasum >/dev/null 2>&1; then SHA_KIND=shasum
    else die "need sha256sum or shasum to verify the release"; fi
    progress 1 33
    platform
    progress 1 67
    setup
    owner
    [ -d "$PRIV" ] || mkdir -m 700 "$PRIV" || die "cannot create private directory: $PRIV"
    [ -w "$PRIV" ] || die "private directory is not writable: $PRIV"
    progress 1 100
    progress 2 0
    pick_tag
    progress 2 50
    STAGE=$(mktemp -d "$PRIV/version.XXXXXX") || die "cannot create version directory in $PRIV"
    install_release
    progress 4 100
    progress 5 0
    commit
    progress 5 100
    progress 6
    install_font >&2 || say 'Warning: optional font installation failed. Select a Nerd Font manually in your terminal.' >&2
    summary
}

# A shell reading a pipe must see the closing brace before it can run main.
{
    main "$@"
}
