#!/bin/sh
# CNMPlayer installer: GNU/Linux (glibc) and macOS. No sudo or shell profile edits.
# Usage: curl -fsSL https://cnmplayer.professorlee.work/install.sh | sh
# Env:   CNMPLAYER_VERSION (vX.Y.Z, default latest), CNMPLAYER_INSTALL_DIR.
#         CNMPLAYER_FONT (auto: ask [Y/n], always: opt in, never: skip).
#         CNMPLAYER_APPLY_FONT (separate consent: auto [y/N], always, never).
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
        # Symbol-only faces can supply icons, but must never replace the text font.
        printf '%s\n' "$_families" | awk -F, '
            tolower($0) ~ /nerd ?font|nf[mp]?([, -]|$)/ {
                found = 1
                if (tolower($1) ~ /symbol|propo|nfp$/ || $1 !~ /^[A-Za-z0-9][A-Za-z0-9 ._()+-]*$/) next
                if (!family || $1 == "JetBrainsMono Nerd Font Mono") family = $1
            }
            END { print found ? "present:" family : "missing" }'
    else
        osascript -l JavaScript <<'JXA'
function run() {
    ObjC.import('AppKit')
    const faces = ObjC.deepUnwrap($.NSFontManager.sharedFontManager.availableFonts)
    if (!faces.length) return 'unknown'
    const icons = [0xf004, 0xf00c, 0xf019, 0xf01e, 0xf048, 0xf04b, 0xf04c, 0xf051, 0xf074, 0xf08a, 0xf08f, 0xf0b6]
    let status = 'missing'
    for (const name of faces) {
        if (!/NerdFont|NF[MP]?(-|$)/i.test(name)) continue
        const font = $.NSFont.fontWithNameSize(name, 12)
        const chars = font.coveredCharacterSet
        if (!icons.every(code => chars.characterIsMember(code))) continue
        status = 'present:'
        if (chars.characterIsMember(65) && !/symbol|propo|NFP(-|$)/i.test(name))
            return status + ObjC.unwrap(font.familyName)
    }
    return status
}
JXA
    fi
}

# Only the optional configuration step needs Python. No installer bytes or
# responses travel through the same descriptor: stdin here is a here-document.
configure_terminal() (
    _apply=${CNMPLAYER_APPLY_FONT:-auto}
    case "$_apply" in
        never) return 1 ;;
        auto) [ -t 2 ] && ( : </dev/tty ) 2>/dev/null || return 1 ;;
        always) ;;
        *) say 'Warning: expected CNMPLAYER_APPLY_FONT=auto, always or never.'; return 1 ;;
    esac
    [ -n "$1" ] && [ -n "${HOME:-}" ] || return 1
    [ -z "${TMUX:-}${STY:-}${ZELLIJ:-}${ZELLIJ_SESSION_NAME:-}${VSCODE_PID:-}${SUDO_USER:-}" ] || return 1
    case "${TERM:-}" in screen*|tmux*|dumb|linux) return 1 ;; esac
    case "${TERM_PROGRAM:-}" in
        '') [ -n "${KITTY_WINDOW_ID:-}${GHOSTTY_RESOURCES_DIR:-}${ALACRITTY_WINDOW_ID:-}${ALACRITTY_SOCKET:-}${GNOME_TERMINAL_SCREEN:-}" ] || return 1 ;;
        kitty|ghostty|alacritty|Alacritty|gnome-terminal) ;;
        *) return 1 ;;
    esac
    _python=python3
    if [ -n "${GNOME_TERMINAL_SCREEN:-}" ] && [ -x /usr/bin/python3 ]; then _python=/usr/bin/python3; fi
    _python=$(command -v "$_python") || return 1
    # On a stock Mac, launching the developer-tools shim can open an install dialog.
    if [ "$OS" = macos ] && [ "$_python" = /usr/bin/python3 ]; then
        xcode-select -p >/dev/null 2>&1 || return 1
    fi
    "$_python" -I - "$OS" "$1" "$_apply" <<'PY'
import os
import re
import shlex
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

platform, family, consent = sys.argv[1:]
env = os.environ
home = Path.home()
xdg = Path(env.get('XDG_CONFIG_HOME') or home / '.config')
program = env.get('TERM_PROGRAM', '').lower()


def require(condition):
    if not condition:
        raise SystemExit(1)  # ambiguous, unsupported or declined: show manual instructions


def confirm(target, current):
    require(target.isprintable() and current.isprintable())
    if re.search(r'Nerd ?Font|\bNF[MP]?\b', current, re.I):
        print('Nerd Font: already selected in ' + target + '.')
        raise SystemExit(0)
    print(f'Terminal: {target}\nCurrent font: {current or "(default)"}\nNew font: {family}')
    if consent == 'auto':
        with open('/dev/tty', 'rb') as tty:
            print('Apply this font to this terminal configuration? [y/N] ', end='', flush=True)
            require(tty.readline().lower() in (b'y\n', b'yes\n'))


def check_overrides(terminal):
    # A custom launch can bypass the standard user file. Inspect only the
    # terminal in our parent chain, never infer the target from TERM alone.
    pid = os.getppid()
    while pid > 1:
        result = subprocess.run(['ps', '-p', str(pid), '-o', 'ppid=,comm='],
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        if result.returncode:
            break
        parent, name = result.stdout.strip().split(None, 1)
        if Path(name).name.lower() == terminal.lower():
            args = subprocess.run(['ps', '-ww', '-p', str(pid), '-o', 'args='],
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
            require(not args.returncode and not re.search(
                r'\s(?:--(?:config\S*|override|option|font-family)|-[co])(?:\s|=|$)', args.stdout))
            return
        pid = int(parent)


def config_path(terminal):
    if terminal == 'Kitty':
        directory = Path(env.get('KITTY_CONFIG_DIRECTORY') or xdg / 'kitty')
        paths = [directory / 'kitty.conf']
        if not env.get('KITTY_CONFIG_DIRECTORY'):
            paths.append(home / '.config/kitty/kitty.conf')
    elif terminal == 'Ghostty':
        roots = [xdg / 'ghostty']
        if platform == 'macos':
            roots.append(home / 'Library/Application Support/com.mitchellh.ghostty')
        paths = [root / name for root in roots for name in ('config', 'config.ghostty')]
    else:
        paths = [xdg / 'alacritty/alacritty.toml', xdg / 'alacritty.toml',
                 home / '.config/alacritty/alacritty.toml', home / '.alacritty.toml']
        require(not any(p.with_suffix('.yml').exists() for p in paths))
    existing = {p for p in paths if p.exists() or p.is_symlink()}
    require(len(existing) <= 1)
    if terminal == 'Alacritty' and not existing:
        require(not Path('/etc/alacritty/alacritty.toml').exists())
    path = next(iter(existing), paths[0])
    require(path.is_absolute() and not path.parent.is_symlink() and home.resolve() in path.parent.resolve().parents)
    return path


def alacritty(text, newline):
    import tomllib
    # Edit only a literal family, never reserialize the user's TOML. Accept a
    # candidate only when reparsing proves it changed exactly font.normal.family.
    wanted = tomllib.loads(text)
    general = wanted.get('general', {})
    require(isinstance(general, dict) and 'import' not in wanted and 'import' not in general)
    font = wanted.setdefault('font', {})
    require(isinstance(font, dict))
    normal = font.setdefault('normal', {})
    require(isinstance(normal, dict))
    current = normal.get('family', '')
    require(isinstance(current, str))
    quoted = '"' + family + '"'
    had_family = 'family' in normal
    normal['family'] = family

    def candidates():
        if had_family:
            for match in re.finditer(r'''\bfamily\s*=\s*("[^"\n]*"|'[^'\n]*')''', text):
                yield text[:match.start(1)] + quoted + text[match.end(1):]
        else:
            setting = 'family = ' + quoted + newline
            section = re.search(r'(?m)^\s*\[font\.normal\][^\n]*(?:\n|$)', text)
            if section:
                yield text[:section.end()].rstrip('\r\n') + newline + setting + text[section.end():]
            inline = re.search(r'(?m)^[ \t]*(?:font\.)?normal[ \t]*=[ \t]*\{', text)
            if inline:
                yield text[:inline.end()] + ' family = ' + quoted + ',' + text[inline.end():]
            yield text + newline + '[font.normal]' + newline + setting

    for candidate in candidates():
        try:
            if tomllib.loads(candidate) == wanted:
                return current, candidate
        except tomllib.TOMLDecodeError:
            continue
    raise SystemExit(1)


def edit_config(terminal, text):
    newline = '\r\n' if '\r\n' in text else '\n'
    if terminal == 'Alacritty':
        return alacritty(text, newline)
    if terminal == 'Kitty':
        require(not re.search(r'(?m)^\s*(?:\w*include\b|\\)', text))
        key, prefix = r'font_family\b', 'font_family '
    else:
        require(not re.search(r'(?m)^\s*(?:config-file\b|[^#\s]+:font-family\b)', text))
        key, prefix = r'font-family(?=[ \t=]|$)', 'font-family = '
    lines = list(re.finditer(r'(?m)^[ \t]*' + key + r'[^\r\n]*', text))
    require(len(lines) <= 1)
    if not lines:
        sep = '' if not text or text.endswith('\n') else newline
        return '', text + sep + prefix + family + newline
    sep = r'[ \t]+' if terminal == 'Kitty' else r'[ \t]*=[ \t]*'
    match = re.fullmatch(r'[ \t]*' + key + sep + r'("[^"\r\n]*"|[^#=\r\n]+?)[ \t]*(?:#.*)?', lines[0][0])
    require(match)
    start = lines[0].start()
    return (match[1].strip('"'), text[:start + match.start(1)] + family + text[start + match.end(1):])


def snapshot(path):
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None, b''
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_uid == os.getuid())
    require(info.st_mode & 0o200 and info.st_size <= 1024 * 1024)
    # Reading can change atime; compare identity, permissions and bytes instead.
    return (info.st_dev, info.st_ino, stat.S_IMODE(info.st_mode)), path.read_bytes()


def save_temp(directory, suffix, data, mode=0o600):
    with tempfile.NamedTemporaryFile(dir=directory, prefix='.cnmplayer-', suffix=suffix, delete=False) as out:
        out.write(data)
        os.fchmod(out.fileno(), mode)
        return Path(out.name)


def file_config(terminal):
    check_overrides(terminal)
    path = config_path(terminal)
    info, original = snapshot(path)
    text = original.decode('utf-8')
    require('\0' not in text and not text.startswith('\ufeff'))
    current, updated = edit_config(terminal, text)
    confirm(f'{terminal} ({path}; affects all windows using this file)', current)
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    tmp = save_temp(path.parent, '.tmp', updated.encode(), info[2] & 0o777 if info else 0o600)
    try:
        require(config_path(terminal) == path and snapshot(path) == (info, original))
        if info:
            backup = save_temp(path.parent, '.bak', original)
            os.replace(tmp, path)
            print(f'Restore the previous configuration: copy {backup} back to {path}.')
        else:
            os.link(tmp, path)  # never overwrite a file created during the prompt
            print(f'To undo, remove the newly created {path}.')
    finally:
        tmp.unlink(missing_ok=True)


def gnome_config():
    import gi
    gi.require_version('Pango', '1.0')
    from gi.repository import Gio, Pango
    def settings(name, path=None):
        source = Gio.SettingsSchemaSource.get_default()
        require(source)
        schema = source.lookup(name, True)
        require(schema)
        return Gio.Settings.new_full(schema, None, path)

    # GNOME_TERMINAL_SCREEN identifies a screen, not its profile. Never guess
    # that the default profile is current when the user has several.
    profiles = settings('org.gnome.Terminal.ProfilesList')
    ids = profiles.get_strv('list')
    require(len(ids) == 1 and re.fullmatch(r'[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}', ids[0]))
    path = '/org/gnome/terminal/legacy/profiles:/:' + ids[0] + '/'
    schema = 'org.gnome.Terminal.Legacy.Profile'
    profile = settings(schema, path)
    keys = ('font', 'use-system-font')
    require(all(profile.is_writable(k) for k in keys))
    before = [profile.get_user_value(k) for k in keys]
    def effective():
        if profile.get_boolean('use-system-font'):
            return settings('org.gnome.desktop.interface').get_string('monospace-font-name')
        return profile.get_string('font')
    old = effective()
    desc = Pango.FontDescription.from_string(old)
    require(desc.get_family() and desc.get_size() > 0)
    confirm(f'GNOME Terminal ({profile.get_string("visible-name")}, {ids[0]})', old)
    desc.set_family(family)
    state = Path(env.get('XDG_STATE_HOME') or home / '.local/state') / 'cnmplayer'
    require(state.is_absolute() and home.resolve() in state.resolve().parents)
    state.mkdir(mode=0o700, parents=True, exist_ok=True)
    commands = ['set -e']
    for key, value in zip(keys, before):
        args = ['gsettings', 'reset' if value is None else 'set', schema + ':' + path, key]
        if value is not None:
            args.append(value.print_(True))
        commands.append(shlex.join(args))
    require(profiles.get_strv('list') == ids and effective() == old and
            [profile.get_user_value(k) for k in keys] == before)
    backup = save_temp(state, '.sh', ('\n'.join(commands) + '\n').encode())
    print('Restore previous profile font: sh ' + shlex.quote(str(backup)))
    profile.delay()
    require(profile.set_string('font', desc.to_string()) and profile.set_boolean('use-system-font', False))
    profile.apply()
    Gio.Settings.sync()
    require(effective() == desc.to_string())


try:
    require(sys.version_info >= (3, 8) and re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9 ._()+-]{0,120}', family))
    targets = [label for label, active in (
        ('Kitty', program == 'kitty' or env.get('KITTY_WINDOW_ID')),
        ('Ghostty', program == 'ghostty' or env.get('GHOSTTY_RESOURCES_DIR')),
        ('Alacritty', program == 'alacritty' or env.get('ALACRITTY_WINDOW_ID') or env.get('ALACRITTY_SOCKET')),
        ('GNOME Terminal', env.get('GNOME_TERMINAL_SCREEN') and env.get('GNOME_TERMINAL_SERVICE')),
    ) if active]
    require(len(targets) == 1)
    if targets[0] == 'GNOME Terminal':
        require(platform == 'linux')
        gnome_config()
    else:
        file_config(targets[0])
    print('Terminal font configured. Reopen the terminal to use it.')
except (OSError, ValueError, ImportError, RuntimeError) as error:
    print(f'Terminal font not configured: {error}')
    raise SystemExit(1)
PY
)

select_font() {
    if ! configure_terminal "$1"; then
        say "Reopen your terminal and select '${1:-a compatible Nerd Font}' in its font settings if icons are missing."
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
        present:*)
            say 'Nerd Font: compatible font already installed. Skipping download.'
            select_font "${_status#present:}"
            return 0 ;;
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
        printf 'No compatible Nerd Font found. Install %s Regular for this user (2.6 MB)? [Y/n] ' "$_name" >&2
        IFS= read -r _answer </dev/tty || { say 'Nerd Font: skipped.'; return 0; }
        case "$_answer" in ''|[yY]|[yY][eE][sS]) ;; *) say 'Nerd Font: skipped.'; return 0 ;; esac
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
        if ! fc-cache -f "$_dir"; then
            say "Warning: could not refresh the font cache. Run fc-cache -f and select '$_name' manually."
            return 0
        fi
    fi
    say "Installed $_name Regular."
    say 'This shared user font is kept when you uninstall CNMPlayer.'
    select_font "$_name"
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
