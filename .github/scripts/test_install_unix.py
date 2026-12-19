#!/usr/bin/env python3
"""Offline installer tests; release jobs also pass their archive and executable."""
import errno
import hashlib
import io
import os
from pathlib import Path
import pty
import re
import select
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest

INSTALLER = Path(__file__).resolve().parents[2] / 'packaging' / 'install.sh'
RELEASES = 'https://github.com/professor-lee/CNMPlayer/releases'
FILES = ('cnmplayer', 'LICENSE', 'THIRD_PARTY_NOTICES.md')
FONT = 'JetBrainsMonoNerdFontMono-Regular.ttf'
CURL = '''
while [ "$#" -gt 1 ]; do
  case "$1" in -o) out=$2; shift 2;; *) shift;; esac
done
printf '%s\\n' "$1" >> "$HOME/requests"
case "$1" in
  'https://raw.githubusercontent.com/ryanoasis/nerd-fonts/v3.5.1/patched-fonts/JetBrainsMono/Ligatures/JetBrainsMonoNerdFontMono-Regular.ttf') cp "$HOME/font" "$out";;
  "$RELEASES/latest") printf '%s/tag/%s' "$RELEASES" "$latest";;
  "$RELEASES/download/"*) cp "$HOME/releases/${1#"$RELEASES/download/"}" "$out";;
  *) exit 22;;
esac
'''


def sha(path):
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b''):
            digest.update(chunk)
    return digest.hexdigest()


class Install(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        self.bin = self.home / ".local/bin"
        self.tools = self.home / 'tools'
        self.tools.mkdir()
        self.env = {key: value for key, value in os.environ.items() if not key.startswith('CNMPLAYER_')}
        self.env.update(HOME=str(self.home), LC_ALL='C', PATH=f'{self.tools}:{os.environ["PATH"]}',
                        RELEASES=RELEASES, latest='v1.2.3', kernel='Linux', cpu='x86_64', libc='glibc 2.39')
        self.env['CNMPLAYER_FONT'] = 'never'
        self.stub('curl', CURL)

    def stub(self, name, body):
        path = self.tools / name
        path.write_text('#!/bin/sh\nset -eu\n' + body + '\n')
        path.chmod(0o755)

    def fake_host(self):
        self.stub('uname', 'case "$1" in -s) echo "$kernel";; -m) echo "$cpu";; *) exit 1;; esac')
        self.stub('sysctl', 'case "$2" in hw.optional.arm64) echo "${apple_arm:-0}";; *) echo 0;; esac')
        self.stub('getconf', 'echo "$libc"')
        self.stub('ldd', 'echo "$libc"')

    def fixture(self, tag='v1.2.3', platform='linux', arch='amd64', omit=(), empty=(), symlink=False):
        directory = self.home / 'releases' / tag
        directory.mkdir(parents=True, exist_ok=True)
        suffix = 'xz' if platform == 'linux' else 'gz'
        archive = directory / f'CNMPlayer_{tag}_{platform}_{arch}.tar.{suffix}'
        with tarfile.open(archive, 'w:' + suffix) as bundle:
            for name in FILES:
                if name in omit:
                    continue
                member = tarfile.TarInfo(name)
                data = b'' if name in empty else f'{name} {tag} {arch}\n'.encode()
                if name == 'cnmplayer' and not empty:
                    data = b'#!/bin/sh\n: > "$HOME/player-ran"\n# ' + data
                if name == 'LICENSE' and symlink:
                    member.type, member.linkname = tarfile.SYMTYPE, 'cnmplayer'
                    data = b''
                member.size = len(data)
                bundle.addfile(member, io.BytesIO(data))
        (directory / 'SHA256SUMS').write_text(f'{sha(archive)}  {archive.name}\n')
        return archive

    def install(self, ok=True, args=(), source=None, **env):
        command = ['sh', str(INSTALLER), *args] if source is None else ['sh']
        proc = subprocess.run(command, cwd=self.home, env=self.env | env, input=source,
                              text=True, capture_output=True, timeout=20)
        self.assertEqual(proc.returncode == 0, ok, (proc.stdout, proc.stderr))
        self.assertFalse((self.home / 'player-ran').exists(), 'installer launched the TUI')
        return proc

    def installed(self, archive, directory=None):
        launcher = (directory or self.bin) / 'cnmplayer'
        self.assertTrue(launcher.is_symlink() and os.access(launcher, os.X_OK))
        version = launcher.resolve().parent
        with tarfile.open(archive) as bundle:
            for name in FILES:
                self.assertEqual((version / name).read_bytes(), bundle.extractfile(name).read())
        return version

    def test_architecture_and_same_tag_urls(self):
        self.fake_host()
        for kernel, cpu, apple, platform, arch in [
            ('Linux', 'x86_64', '0', 'linux', 'amd64'), ('Linux', 'aarch64', '0', 'linux', 'aarch64'),
            ('Darwin', 'x86_64', '0', 'macos', 'amd64'), ('Darwin', 'arm64', '1', 'macos', 'aarch64'),
            ('Darwin', 'x86_64', '1', 'macos', 'aarch64'),
        ]:
            with self.subTest(kernel=kernel, arch=arch, cpu=cpu):
                archive = self.fixture(platform=platform, arch=arch)
                self.install(kernel=kernel, cpu=cpu, apple_arm=apple)
                self.installed(archive)
                self.assertEqual((self.home / 'requests').read_text().splitlines()[-3:],
                                 [RELEASES + '/latest', RELEASES + '/download/v1.2.3/SHA256SUMS',
                                  RELEASES + '/download/v1.2.3/' + archive.name])

    def test_unsupported_input_before_download(self):
        self.fake_host()
        for env in [dict(cpu='s390x'), dict(kernel='FreeBSD'), dict(libc='musl'), dict(libc='unknown'),
                    dict(CNMPLAYER_VERSION='../v1'), dict(CNMPLAYER_VERSION='v1.2.3-rc1')]:
            with self.subTest(env=env):
                self.install(False, **env)
                self.assertFalse((self.home / 'requests').exists())
        self.install(False, args=('unexpected',))
        self.install(False, latest='not-a-tag')
        self.assertFalse((self.bin / 'cnmplayer').exists())

    def test_rejected_update_preserves_the_whole_install(self):
        self.fake_host()
        original = self.fixture()
        self.install()
        old = self.installed(original)
        tag = 'v2.0.0'
        for issue in ('missing manifest', 'missing entry', 'duplicate', 'invalid hash', 'trailing field',
                      'mismatch', 'missing asset', 'truncation', 'missing member', 'empty executable', 'link'):
            with self.subTest(issue=issue):
                archive = self.fixture(tag, omit=('LICENSE',) if issue == 'missing member' else (),
                                       empty=('cnmplayer',) if issue == 'empty executable' else (), symlink=issue == 'link')
                sums = archive.parent / 'SHA256SUMS'
                original_sum = sums.read_text()
                malformed = {'missing entry': original_sum.replace(archive.name, 'elsewhere'),
                             'duplicate': original_sum * 2, 'invalid hash': f'bad  {archive.name}',
                             'trailing field': original_sum.strip() + ' unexpected', 'mismatch': f'{"0"*64}  {archive.name}'}
                if issue in malformed:
                    sums.write_text(malformed[issue])
                elif issue == 'missing manifest':
                    sums.unlink()
                elif issue == 'missing asset':
                    archive.unlink()
                elif issue == 'truncation':
                    archive.write_bytes(b'truncated')
                (self.home / 'requests').unlink()
                self.install(False, CNMPLAYER_VERSION=tag)
                if issue in ('missing entry', 'duplicate', 'invalid hash', 'trailing field'):
                    self.assertEqual((self.home / 'requests').read_text().splitlines(),
                                     [f'{RELEASES}/download/{tag}/SHA256SUMS'])
                self.assertEqual(self.installed(original), old)
                self.assertEqual(list(old.parent.glob('version.*')), [old])

    def test_first_install_does_not_link_inside_a_late_directory(self):
        self.fake_host()
        self.fixture()
        self.stub('curl', CURL + '''
case "$1" in
  *.tar.xz)
    if [ "$linked" = yes ]; then
      ln -s "$HOME/foreign" "$HOME/.local/bin/cnmplayer"
    else
      mkdir "$HOME/.local/bin/cnmplayer"
    fi
    ;;
esac
''')
        launcher = self.bin / 'cnmplayer'
        foreign = self.home / 'foreign'
        foreign.mkdir()
        for linked in ('no', 'yes'):
            with self.subTest(linked=linked):
                result = self.install(False, linked=linked)
                self.assertNotIn('Installed CNMPlayer', result.stdout)
                self.assertEqual(list(launcher.iterdir()), [])
                self.assertEqual(list((self.bin / '.cnmplayer').iterdir()), [])
                if linked == 'yes':
                    self.assertEqual(launcher.readlink(), foreign)
                else:
                    launcher.rmdir()

    def test_upgrade_cannot_move_a_link_inside_a_late_directory(self):
        self.fake_host()
        original = self.fixture()
        self.fixture('v2.0.0')
        self.install()
        old = self.installed(original)
        before = {p.name: p.read_bytes() for p in old.iterdir()}
        launcher = self.bin / 'cnmplayer'
        self.stub('mv', '''
rm "$launcher"
mkdir "$launcher"
printf 'keep' > "$launcher/note"
exec "$real_mv" "$@"
''')
        result = self.install(False, CNMPLAYER_VERSION='v2.0.0', launcher=str(launcher),
                              real_mv=shutil.which('mv'))
        self.assertNotIn('Installed CNMPlayer', result.stdout)
        self.assertEqual(list(launcher.iterdir()), [launcher / 'note'])
        self.assertEqual((launcher / 'note').read_text(), 'keep')
        self.assertEqual({p.name: p.read_bytes() for p in old.iterdir()}, before)
        self.assertEqual(list(old.parent.iterdir()), [old])

    def test_upgrade_checks_the_switched_link_before_retiring_old_files(self):
        self.fake_host()
        original = self.fixture()
        self.fixture('v2.0.0')
        self.install()
        old = self.installed(original)
        self.stub('mv', 'exit 0')
        result = self.install(False, CNMPLAYER_VERSION='v2.0.0')
        self.assertNotIn('Installed CNMPlayer', result.stdout)
        self.assertEqual(self.installed(original), old)
        self.assertEqual(list(old.parent.iterdir()), [old])

    def test_colon_directory_prints_a_usable_direct_command_not_a_path_entry(self):
        self.fake_host()
        archive = self.fixture()
        directory = self.home / "one:two player's $bin"
        for shadowed in (False, True):
            with self.subTest(shadowed=shadowed):
                if shadowed:
                    self.stub('cnmplayer', 'exit 1')
                result = self.install(CNMPLAYER_INSTALL_DIR=str(directory))
                self.installed(archive, directory)
                self.assertNotIn('export PATH=', result.stdout)
                command = result.stdout.split('Run directly:\n', 1)[1].splitlines()[0]
                subprocess.run(['sh', '-c', command], env=self.env, cwd=self.home, check=True)
                (self.home / 'player-ran').unlink()

    def test_changes_during_download_preserve_original_launcher_and_user_edits(self):
        self.fake_host()
        original = self.fixture()
        self.fixture('v2.0.0')
        self.install()
        old = self.installed(original)
        launcher = self.bin / 'cnmplayer'
        link = os.readlink(launcher)
        binary = old / 'cnmplayer'
        receipt = old / 'install-receipt'
        before_binary = binary.read_bytes()
        before_receipt = receipt.read_bytes()
        edited = b'user-edited executable\n'
        matching = before_receipt.replace(hashlib.sha256(before_binary).hexdigest().encode(),
                                          hashlib.sha256(edited).hexdigest().encode())
        self.stub('curl', CURL + '''
case "$1" in
  *.tar.xz)
    cp "$HOME/next-binary" "$old/cnmplayer"
    cp "$HOME/next-receipt" "$old/install-receipt"
    ;;
esac
''')
        for issue, new_binary, new_receipt in [
            ('binary only', edited, before_receipt),
            ('receipt only', before_binary, before_receipt + b'local-note=keep\n'),
            ('matching replacement pair', edited, matching),
        ]:
            with self.subTest(issue=issue):
                binary.write_bytes(before_binary)
                receipt.write_bytes(before_receipt)
                (self.home / 'next-binary').write_bytes(new_binary)
                (self.home / 'next-receipt').write_bytes(new_receipt)
                result = self.install(False, CNMPLAYER_VERSION='v2.0.0', old=str(old))
                self.assertIn('managed install changed while installing', result.stderr)
                self.assertEqual(os.readlink(launcher), link)
                self.assertEqual(binary.read_bytes(), new_binary)
                self.assertEqual(receipt.read_bytes(), new_receipt)
                self.assertEqual(list(old.parent.iterdir()), [old])

    def test_linked_receipt_appearing_during_download_is_not_deleted(self):
        self.fake_host()
        original = self.fixture()
        self.fixture('v2.0.0')
        self.install()
        old = self.installed(original)
        old.chmod(0o755)
        receipt = old / 'install-receipt'
        before = receipt.read_bytes()
        self.stub('curl', CURL + '''
case "$1" in
  *.tar.xz)
    mv "$old/install-receipt" "$HOME/saved-receipt"
    ln -s "$HOME/saved-receipt" "$old/install-receipt"
    ;;
esac
''')
        self.install(False, CNMPLAYER_VERSION='v2.0.0', old=str(old))
        self.assertEqual(self.installed(original), old)
        self.assertTrue(receipt.is_symlink())
        self.assertEqual(receipt.read_bytes(), before)
        self.assertEqual(list(old.parent.iterdir()), [old])

    def test_update_switch_failure_and_independent_bin_directories(self):
        self.fake_host()
        first, second = self.fixture(), self.fixture('v2.0.0')
        other = self.home / "bin dir's $value"
        self.install(CNMPLAYER_INSTALL_DIR=str(other))
        self.install()
        old = self.installed(first)
        old.chmod(0o755)
        (old / 'my-note').write_text('keep')
        self.stub('mv', 'exit 1')
        self.install(False, CNMPLAYER_VERSION='v2.0.0')
        self.assertEqual(self.installed(first), old)
        (self.tools / 'mv').unlink()
        self.install(CNMPLAYER_VERSION='v2.0.0')
        self.installed(second)
        self.installed(first, other)
        self.assertEqual((old / 'my-note').read_text(), 'keep')
        (self.bin / 'cnmplayer').write_text('user modified')
        self.install(False)
        self.assertEqual((self.bin / 'cnmplayer').read_text(), 'user modified')

    def test_foreign_paths_and_path_precedence(self):
        self.fake_host()
        self.fixture()
        self.bin.mkdir(parents=True)
        launcher = self.bin / 'cnmplayer'
        launcher.write_text('foreign')
        self.install(False)
        self.assertEqual(launcher.read_text(), 'foreign')
        launcher.unlink()
        launcher.mkdir()
        self.install(False)
        launcher.rmdir()
        launcher.symlink_to(self.home / 'elsewhere')
        self.install(False)
        self.assertEqual(os.readlink(launcher), str(self.home / 'elsewhere'))
        launcher.unlink()
        (self.bin / 'LICENSE').write_text('unrelated')
        self.stub('cnmplayer', 'exit 1')
        self.assertIn(str(self.tools / 'cnmplayer'), self.install().stdout)
        self.assertEqual((self.bin / 'LICENSE').read_text(), 'unrelated')

    def font_host(self):
        self.fake_host()
        for name in ('SSH_TTY', 'SSH_CLIENT', 'SSH_CONNECTION', 'WSL_INTEROP', 'WSL_DISTRO_NAME', 'CNMPLAYER_FONT',
                     'TERM_PROGRAM', 'TMUX', 'STY', 'ZELLIJ', 'ZELLIJ_SESSION_NAME', 'VSCODE_PID', 'SUDO_USER',
                     'KITTY_CONFIG_DIRECTORY', 'KITTY_WINDOW_ID', 'GHOSTTY_RESOURCES_DIR', 'ALACRITTY_WINDOW_ID',
                     'ALACRITTY_SOCKET', 'GNOME_TERMINAL_SCREEN', 'GNOME_TERMINAL_SERVICE'):
            self.env.pop(name, None)
        self.env.update(TERM='xterm', XDG_CONFIG_HOME=str(self.home / '.config'), XDG_STATE_HOME=str(self.home / 'state'))
        self.env['XDG_DATA_HOME'] = str(self.home / 'user data')
        self.stub('fc-list', 'echo "${families:-}"; exit "${probe_status:-0}"')
        self.stub('fc-cache', 'if [ "$1" = -f ]; then echo "$2" > "$HOME/cache-dir"; fi')
        self.stub('osascript', 'cat >/dev/null; echo "${mac_fonts:-missing}"')
        # Only the synthetic font payload is trusted in these offline fixtures.
        real_sha = shutil.which('sha256sum') or shutil.which('shasum')
        flags = '' if real_sha.endswith('sha256sum') else '-a 256'
        self.stub('sha256sum', f'''
result=$("{real_sha}" {flags})
case "$result" in
  {hashlib.sha256(b'fixture font').hexdigest()}*) echo f2a5ea6cfab397445ffab00c0370927b66d61e560a05db5db271b42006381c1a;;
  *) echo "$result";;
esac
''')
        (self.home / 'font').write_bytes(b'fixture font')
        return Path(self.env['XDG_DATA_HOME']) / 'fonts' / FONT

    def test_optional_font_skip_conditions(self):
        dest = self.font_host()
        archive = self.fixture()
        for env, message in [({}, 'no interactive terminal'),
                             (dict(CNMPLAYER_FONT='never'), 'never'),
                             (dict(CNMPLAYER_FONT='invalid'), 'Warning'),
                             (dict(CNMPLAYER_FONT='always', families='FiraCode Nerd Font Mono'), 'already installed'),
                             (dict(CNMPLAYER_FONT='always', probe_status='1'), 'could not check'),
                             (dict(CNMPLAYER_FONT='always', SSH_CONNECTION='remote'), 'remote session'),
                             (dict(CNMPLAYER_FONT='always', WSL_DISTRO_NAME='Ubuntu'), 'WSL')]:
            with self.subTest(env=env):
                result = self.install(**env)
                self.installed(archive)
                self.assertIn(message, result.stderr)
                self.assertNotIn('[Y/n]', result.stderr)
                self.assertNotIn('[y/N]', result.stderr)
                self.assertNotIn(FONT, (self.home / 'requests').read_text())
                self.assertFalse(dest.exists())

    def run_piped_installer(self, answer, apply=None, before_apply=None):
        # forkpty gives the child a controlling terminal on both Darwin and Linux.
        # Only the shell's script goes through stdin; the reply belongs to /dev/tty.
        deadline = time.monotonic() + 15
        pid, master = pty.fork()
        if pid == 0:
            try:
                os.chdir(self.home)
                os.execve('/bin/sh', ['sh', '-c', 'cat "$1" | sh', 'sh', str(INSTALLER)], self.env)
            finally:
                os._exit(127)

        output = bytearray()
        answered = applied = False
        exited = False
        try:
            os.set_blocking(master, False)
            while not exited:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    self.fail(f'installer PTY timeout (answered={answered}): {output!r}')
                if select.select([master], [], [], min(remaining, 0.1))[0]:
                    try:
                        chunk = os.read(master, 4096)
                    except BlockingIOError:
                        continue
                    except OSError as error:
                        if error.errno != errno.EIO:  # Linux returns EIO on PTY hangup, macOS EOF.
                            raise
                        chunk = b''
                    if chunk:
                        output.extend(chunk)
                        if not answered and b'[Y/n]' in output:
                            self.assertIsNotNone(answer, output)
                            os.write(master, answer)
                            answered = True
                        if not applied and b'[y/N]' in output:
                            self.assertIsNotNone(apply, output)
                            if before_apply:
                                before_apply()
                            os.write(master, apply)
                            applied = True
                        continue
                exited, status = os.waitpid(pid, os.WNOHANG)
            self.assertEqual(os.waitstatus_to_exitcode(status), 0, output)
            self.assertEqual((answered, applied), (answer is not None, apply is not None), output)
            return output
        finally:
            os.close(master)
            if not exited:
                try:
                    os.killpg(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                os.waitpid(pid, 0)

    def test_piped_installer_reads_consent_from_terminal_only(self):
        dest = self.font_host()
        self.env['TERM'] = 'xterm'
        archive = self.fixture()
        for answer, accepted in [(b'\x04', False), (b'n\n', False), (b'bad\n', False),
                                 (b'\n', True), (b'y\n', True), (b'YES\n', True)]:
            with self.subTest(answer=answer):
                dest.unlink(missing_ok=True)
                (self.home / 'requests').unlink(missing_ok=True)
                output = self.run_piped_installer(answer)
                self.assertIn(b'[Y/n]', output)
                self.assertIn(b'[==========----------]  50%', output)
                self.assertIn(b'[====================] 100%', output)
                self.assertIn(b'[6/6] Installing Nerd Font', output)
                self.assertEqual(dest.exists(), accepted)
                self.assertEqual(FONT in (self.home / 'requests').read_text(), accepted)
                self.installed(archive)
        self.assertEqual(dest.read_bytes(), b'fixture font')
        self.assertIn(b"select 'JetBrainsMono Nerd Font Mono'", output)
        self.assertEqual((self.home / 'cache-dir').read_text().strip(), str(dest.parent))

    def test_install_and_terminal_consent_are_independent(self):
        dest = self.font_host()
        archive = self.fixture()
        self.env['KITTY_WINDOW_ID'] = '1'
        path = self.home / '.config/kitty/kitty.conf'
        path.parent.mkdir(parents=True)
        original = b'# font_family Ignore\r\nfont_family  Monospace\r\nfont_size 12.0\r\n'
        path.write_bytes(original)
        self.run_piped_installer(b'\n', b'\n')
        self.assertEqual(dest.read_bytes(), b'fixture font')
        self.assertEqual(path.read_bytes(), original)
        self.assertEqual(list(path.parent.iterdir()), [path])
        self.env.update(families='JetBrainsMono Nerd Font Mono', CNMPLAYER_FONT='always')
        self.run_piped_installer(None, b'n\n')
        self.assertEqual(path.read_bytes(), original)
        self.run_piped_installer(None, b'YES\n')
        updated = original.replace(b'Monospace', b'JetBrainsMono Nerd Font Mono')
        self.assertEqual(path.read_bytes(), updated)
        self.run_piped_installer(None)
        self.assertEqual(path.read_bytes(), updated)
        self.assertEqual([p.read_bytes() for p in path.parent.glob('*.bak')], [original])
        self.assertEqual((self.home / 'requests').read_text().count(FONT), 1)
        self.installed(archive)

    def test_terminal_changes_are_never_overwritten_after_consent(self):
        self.font_host()
        archive = self.fixture()
        self.env.update(TERM_PROGRAM='ghostty', families='FiraCode Nerd Font Mono')
        path = self.home / '.config/ghostty/config.ghostty'
        path.parent.mkdir(parents=True)
        path.write_text('font-size = 11\n')
        self.run_piped_installer(None, b'y\n', lambda: path.write_text('font-size = 14\n'))
        self.assertEqual(path.read_text(), 'font-size = 14\n')
        self.assertEqual(list(path.parent.iterdir()), [path])
        self.installed(archive)

    def test_apply_only_changes_the_regular_font_and_saves_original(self):
        self.font_host()
        archive = self.fixture()
        family = 'FiraCode Nerd Font Mono'
        cases = [('ghostty', 'ghostty/config', 'font-family = Old\nfont-family-bold = Heavy\nfont-size = 13'),
                 ('kitty', 'kitty/kitty.conf', 'font_family Old\nbold_font Heavy\n')]
        if sys.version_info >= (3, 11):
            cases.extend([('alacritty', 'alacritty/alacritty.toml',
                           '[font.bold]\nfamily = "Heavy"\n[font.normal]\nfamily = "Old" # note\nstyle = "Book"\n'),
                          ('alacritty', 'alacritty.toml', '[font]\nsize=12\nnormal = {family="Old",style="Book"}\n')])
        for term, name, original in cases:
            with self.subTest(name=name):
                path = self.home / '.config' / name
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_text(original)
                path.chmod(0o640)
                self.install(families=family, TERM_PROGRAM=term, CNMPLAYER_APPLY_FONT='always')
                self.assertEqual(path.read_text(), original.replace('Old', family))
                self.assertEqual(path.stat().st_mode & 0o777, 0o640)
                self.assertEqual([p.read_text() for p in path.parent.glob('*.bak')], [original])
                path.unlink()
        self.assertNotIn(FONT, (self.home / 'requests').read_text())
        self.installed(archive)

    def test_no_implicit_or_ambiguous_terminal_edits(self):
        self.font_host()
        archive = self.fixture()
        self.env.update(TERM_PROGRAM='kitty', families='FiraCode Nerd Font Mono', CNMPLAYER_APPLY_FONT='always')
        path = self.home / '.config/kitty/kitty.conf'
        for opts in (dict(CNMPLAYER_APPLY_FONT='auto'), dict(CNMPLAYER_APPLY_FONT='never'),
                     dict(CNMPLAYER_APPLY_FONT='invalid'), dict(CNMPLAYER_FONT='never'), dict(TERM_PROGRAM='vscode'),
                     dict(TMUX='mux'), dict(STY='screen'), dict(ZELLIJ='0'), dict(ALACRITTY_WINDOW_ID='1'),
                     dict(SSH_CONNECTION='remote'), dict(WSL_INTEROP='wsl'), dict(families='Symbols Nerd Font Mono')):
            with self.subTest(opts=opts):
                self.install(**opts)
                self.assertFalse(path.parent.exists())
        self.install()
        self.assertEqual(path.read_text(), 'font_family FiraCode Nerd Font Mono\n')
        path.unlink()
        other = self.home / 'dotfile'
        other.write_text('font_family MyFont\n')
        path.symlink_to(other)
        self.install()
        self.assertTrue(path.is_symlink())
        self.assertEqual(other.read_text(), 'font_family MyFont\n')
        path.unlink()
        for original in ('include local.conf\n', 'font_family First\nfont_family Second\n'):
            path.write_text(original)
            self.install()
            self.assertEqual(path.read_text(), original)
        self.assertEqual(list(path.parent.iterdir()), [path])
        self.installed(archive)

    def test_font_checksum_download_and_collision_are_nonfatal(self):
        dest = self.font_host()
        archive = self.fixture()
        payload = self.home / 'font'
        payload.write_bytes(b'untrusted')
        self.assertIn('checksum mismatch', self.install(CNMPLAYER_FONT='always').stderr)
        self.assertEqual(list(dest.parent.iterdir()), [])
        payload.unlink()
        self.assertIn('installation failed', self.install(CNMPLAYER_FONT='always').stderr)
        self.assertEqual(list(dest.parent.iterdir()), [])
        payload.write_bytes(b'fixture font')
        self.stub('curl', CURL + '''
case "$1" in *.ttf) printf foreign > "$target";; esac
''')
        self.install(CNMPLAYER_FONT='always', target=str(dest))
        self.assertEqual(dest.read_bytes(), b'foreign')
        (self.home / 'requests').unlink()
        self.install(CNMPLAYER_FONT='always')
        self.assertNotIn(FONT, (self.home / 'requests').read_text())
        self.assertEqual(dest.read_bytes(), b'foreign')
        self.installed(archive)

    def test_macos_font_is_shared_across_reinstalls(self):
        self.font_host()
        archive = self.fixture(platform='macos')
        opts = dict(kernel='Darwin', CNMPLAYER_FONT='always')
        for status in ('present:FiraCode Nerd Font Mono', 'unknown', 'missing', 'missing'):
            self.install(mac_fonts=status, **opts)
        dest = self.home / 'Library/Fonts' / FONT
        self.assertEqual(dest.read_bytes(), b'fixture font')
        self.assertEqual((self.home / 'requests').read_text().count(FONT), 1)
        self.assertFalse((self.home / 'cache-dir').exists())
        self.assertFalse(dest.is_relative_to(self.installed(archive)))

    def test_redirected_progress_and_early_failure(self):
        self.fake_host()
        archive = self.fixture()
        result = self.install()
        self.assertEqual(re.findall(r'^\[(\d)/6\]', result.stderr, re.M), list('123456'))
        self.assertNotIn('/6]', result.stdout)
        self.assertNotIn('100%', result.stderr)
        archive.write_bytes(b'corrupt')
        result = self.install(False)
        self.assertIn('[4/6]', result.stderr)
        self.assertNotIn('[5/6]', result.stderr)
        self.assertNotIn('[6/6]', result.stderr)

    def test_hosted_pipeline_installs_the_matching_release(self):
        self.fake_host()
        for kernel, platform, arch, cpu in [('Linux', 'linux', 'amd64', 'x86_64'),
                                             ('Darwin', 'macos', 'aarch64', 'arm64')]:
            with self.subTest(platform=platform):
                archive = self.fixture(platform=platform, arch=arch)
                self.install(source=INSTALLER.read_text(), kernel=kernel, cpu=cpu)
                self.installed(archive)

    def test_incomplete_pipeline_does_not_install(self):
        self.fake_host()
        self.fixture()
        source = INSTALLER.read_text().rstrip()
        self.install(source=source[:source.rindex('\n{')])
        self.assertFalse((self.home / 'requests').exists())
        self.assertFalse(self.bin.exists())
        # Include EOF immediately after the bare command name and after its arguments.
        for end in range(source.rindex('main "$@"') + len('main'), len(source)):
            with self.subTest(missing=len(source) - end):
                self.install(False, source=source[:end])
                self.assertFalse((self.home / 'requests').exists())
                self.assertFalse(self.bin.exists())

    def test_real_runner_package(self):
        archive_env, binary_env = (os.getenv('CNMPLAYER_TEST_' + key) for key in ('ARCHIVE', 'BINARY'))
        if not (archive_env or binary_env):
            self.skipTest('no runner archive supplied')
        self.assertTrue(archive_env and binary_env, 'provide both archive and binary')
        archive, binary = Path(archive_env), Path(binary_env)
        self.assertTrue(archive.is_absolute() and binary.is_absolute())
        match = re.fullmatch(r'CNMPlayer_(v\d+\.\d+\.\d+)_(linux|macos)_(amd64|aarch64)\.tar\.(xz|gz)', archive.name)
        self.assertIsNotNone(match, archive.name)
        tag = match[1]
        release = self.home / 'releases' / tag
        release.mkdir(parents=True)
        shutil.copyfile(archive, release / archive.name)
        (release / 'SHA256SUMS').write_text(f'{sha(archive)}  {archive.name}\n')
        self.install(CNMPLAYER_VERSION=tag)
        self.installed(archive)
        self.assertEqual(sha(self.bin / 'cnmplayer'), sha(binary))


if __name__ == '__main__':
    unittest.main(verbosity=2)
