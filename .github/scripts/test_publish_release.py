#!/usr/bin/env python3
"""Offline publication tests. The child PATH contains only the local gh fixture."""

import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


PUBLISH = Path(__file__).resolve().with_name('publish_release.py')
TAG = 'v1.2.3'
GH = r'''#!/bin/sh
set -eu
printf '%s\n' "$*" >> calls
case "$*" in
  'api --paginate --slurp repos/test/repo/releases?per_page=100')
    if [ "$FAIL" = list ]; then exit 22; fi
    printf '%s\n' "$PAGES" ;;
  "api repos/test/repo/releases/tags/$TAG")
    if [ "$FAIL" = verify ]; then exit 22; fi
    printf '%s\n' "$AFTER" ;;
  'release create '*|'release upload '*)
    if [ "$FAIL" = "$2" ]; then exit 1; fi ;;
  *) exit 97 ;;
esac
'''


class Publish(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        gh = self.root / 'gh'
        gh.write_text(GH)
        gh.chmod(0o755)
        self.dist = self.root / 'dist'
        self.dist.mkdir()
        names = [f'CNMPlayer_{TAG}_{suffix}' for suffix in (
            'linux_amd64.tar.xz', 'linux_aarch64.tar.xz',
            'macos_amd64.tar.gz', 'macos_aarch64.tar.gz',
            'windows_amd64.zip', 'windows_aarch64.zip',
        )] + ['install.sh', 'install.ps1']
        manifest = []
        for name in names:
            data = f'fixture {name}\n'.encode()
            (self.dist / name).write_bytes(data)
            manifest.append(f'{hashlib.sha256(data).hexdigest()}  {name}\n')
        (self.dist / 'SHA256SUMS').write_text(''.join(manifest))
        self.assets = [
            {'name': name, 'state': 'uploaded',
             'digest': 'sha256:' + hashlib.sha256((self.dist / name).read_bytes()).hexdigest()}
            for name in names + ['SHA256SUMS']
        ]
        self.release = {'id': 42, 'tag_name': TAG, 'draft': False, 'prerelease': False,
                        'published_at': '2026-01-01T00:00:00Z', 'assets': self.assets}

    def attempt(self, before=(), *, after=None, fail='', ok=True):
        log = self.root / 'calls'
        log.write_text('')
        pages = [[{'tag_name': 'v0.9.0'}], list(before)]
        result = subprocess.run(
            [sys.executable, str(PUBLISH)], cwd=self.root, timeout=10,
            env={'PATH': str(self.root), 'GH_REPO': 'test/repo', 'TAG': TAG,
                 'PAGES': json.dumps(pages), 'FAIL': fail,
                 'AFTER': json.dumps(self.release if after is None else after)},
            text=True, capture_output=True,
        )
        self.assertEqual(result.returncode == 0, ok, (result.stdout, result.stderr))
        return [line.split() for line in log.read_text().splitlines() if line.startswith('release ')]

    def test_first_publication_includes_every_asset(self):
        writes = self.attempt()
        files = sorted('dist/' + asset['name'] for asset in self.assets)
        self.assertEqual(writes, [['release', 'create', TAG, '--verify-tag', '--generate-notes', *files]])

    def test_failed_lookup_or_create_never_falls_back_to_upload(self):
        self.assertEqual(self.attempt(fail='list', ok=False), [])
        writes = self.attempt(fail='create', ok=False)
        self.assertEqual([write[:2] for write in writes], [['release', 'create']])

    def test_identical_rerun_is_read_only(self):
        self.assertEqual(self.attempt([self.release]), [])

    def test_only_missing_assets_are_uploaded(self):
        partial = self.release | {'assets': self.assets[1:-1]}
        files = sorted(['dist/' + self.assets[0]['name'], 'dist/SHA256SUMS'])
        self.assertEqual(self.attempt([partial]), [['release', 'upload', TAG, *files]])
        self.assertEqual(self.attempt([partial], fail='upload', ok=False),
                         [['release', 'upload', TAG, *files]])

    def test_late_conflict_prevents_even_an_earlier_missing_upload(self):
        for change in [{'digest': 'sha256:' + '0' * 64}, {'digest': None}, {'state': 'starter'}]:
            with self.subTest(change=change):
                assets = [*self.assets[1:-1], self.assets[-1] | change]
                self.assertEqual(self.attempt([self.release | {'assets': assets}], ok=False), [])
        assets = [*self.assets[1:], self.assets[-1]]
        self.assertEqual(self.attempt([self.release | {'assets': assets}], ok=False), [])
        assets = [*self.assets[1:], self.assets[-1] | {'name': 'other.zip'}]
        self.assertEqual(self.attempt([self.release | {'assets': assets}], ok=False), [])

    def test_unpublished_or_ambiguous_releases_are_not_modified(self):
        for change in [{'draft': True}, {'prerelease': True}, {'published_at': None}]:
            with self.subTest(change=change):
                self.assertEqual(self.attempt([self.release | change], ok=False), [])
        self.assertEqual(self.attempt([self.release, self.release | {'id': 43}], ok=False), [])

    def test_successful_cli_exit_requires_complete_public_assets(self):
        for change in [
            {'draft': True}, {'published_at': None}, {'assets': self.assets[:-1]},
            {'assets': [self.assets[0] | {'digest': None}, *self.assets[1:]]},
        ]:
            with self.subTest(change=change):
                writes = self.attempt(after=self.release | change, ok=False)
                self.assertEqual([write[:2] for write in writes], [['release', 'create']])
        partial = self.release | {'assets': self.assets[:-1]}
        for after in [partial, self.release | {'id': 43}]:
            writes = self.attempt([partial], after=after, ok=False)
            self.assertEqual(writes, [['release', 'upload', TAG, 'dist/SHA256SUMS']])
        writes = self.attempt([partial], fail='verify', ok=False)
        self.assertEqual(writes, [['release', 'upload', TAG, 'dist/SHA256SUMS']])

    def test_local_manifest_and_asset_failures_prevent_publication(self):
        sums = self.dist / 'SHA256SUMS'
        original = sums.read_bytes()
        lines = original.splitlines(keepends=True)
        for bad in [b''.join(lines[:-1]), original + lines[0], original.replace(lines[0], lines[1])]:
            sums.write_bytes(bad)
            self.assertEqual(self.attempt(ok=False), [])
        sums.write_bytes(original)
        installer = self.dist / 'install.sh'
        installer.write_bytes(b'changed after gate')
        self.assertEqual(self.attempt(ok=False), [])
        installer.unlink()
        self.assertEqual(self.attempt(ok=False), [])


if __name__ == '__main__':
    unittest.main(verbosity=2)
