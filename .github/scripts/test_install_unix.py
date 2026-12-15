#!/usr/bin/env python3
"""Offline installer tests; release jobs also pass their archive and executable."""
import hashlib
import io
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import unittest

INSTALLER = Path(__file__).resolve().parents[2] / 'packaging' / 'install.sh'
RELEASES = 'https://github.com/professor-lee/CNMPlayer/releases'
FILES = ('cnmplayer', 'LICENSE', 'THIRD_PARTY_NOTICES.md')
CURL = '''
while [ "$#" -gt 1 ]; do
  case "$1" in -o) out=$2; shift 2;; *) shift;; esac
done
printf '%s\\n' "$1" >> "$HOME/requests"
case "$1" in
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
