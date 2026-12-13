#!/usr/bin/env python3
"""Publish all verified assets once; never replace an existing release asset."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys


DIST = Path('dist')


def local_digests(tag):
    names = {
        f'CNMPlayer_{tag}_{platform}_{arch}.{extension}'
        for platform, extension in [('linux', 'tar.xz'), ('macos', 'tar.gz'), ('windows', 'zip')]
        for arch in ('amd64', 'aarch64')
    } | {'install.sh', 'install.ps1'}
    if {path.name for path in DIST.iterdir()} != names | {'SHA256SUMS'}:
        raise ValueError('发布文件不完整或含多余文件 / Incomplete or unexpected release files')
    digests = {}
    for name in sorted(names):
        with (DIST / name).open('rb') as stream:
            digests[name] = hashlib.file_digest(stream, 'sha256').hexdigest()
    manifest = (DIST / 'SHA256SUMS').read_bytes()
    expected = [f'{digest}  {name}'.encode('ascii') for name, digest in digests.items()]
    if sorted(manifest.splitlines()) != sorted(expected):
        raise ValueError('校验清单与发布文件不符 / SHA256SUMS does not match the release files')
    digests['SHA256SUMS'] = hashlib.sha256(manifest).hexdigest()
    return {name: f'sha256:{digest}' for name, digest in digests.items()}


def api(*args):
    return json.loads(subprocess.check_output(['gh', 'api', *args]))


def missing_assets(release, tag, digests):
    if (release['tag_name'] != tag or release['draft'] is not False
            or release['prerelease'] is not False or not release.get('published_at')):
        raise ValueError(f'{tag} 不是已公开的稳定版 / Not a published stable release: {tag}')
    missing = set(digests)
    for asset in release['assets']:
        name = asset['name']
        if name not in missing:
            raise ValueError(f'意外或重复的发布资产 / Unexpected or duplicate release asset: {name}')
        if asset.get('state') != 'uploaded' or asset.get('digest') != digests[name]:
            raise ValueError(f'发布资产未完成或摘要不符 / Incomplete asset or digest mismatch: {name}')
        missing.remove(name)
    return missing


def publish():
    tag = os.environ['TAG']
    if not re.fullmatch(r'v[0-9]+\.[0-9]+\.[0-9]+', tag):
        raise ValueError(f'无效发布标签 / Invalid release tag: {tag}')
    digests = local_digests(tag)
    endpoint = f"repos/{os.environ['GH_REPO']}/releases"
    # Unlike the public tag endpoint, the authenticated list includes drafts.
    # A failed lookup must never be mistaken for an absent release.
    pages = api('--paginate', '--slurp', f'{endpoint}?per_page=100')
    if not isinstance(pages, list) or not pages or not all(isinstance(page, list) for page in pages):
        raise ValueError('无法确认发布列表 / Invalid release list response')
    matches = [release for page in pages for release in page if release['tag_name'] == tag]
    if len(matches) > 1:
        raise ValueError(f'同一标签存在多个发布 / Multiple releases for {tag}')
    if matches:
        # Complete the entire preflight before the first upload.
        missing = missing_assets(matches[0], tag, digests)
        if not missing:
            return
        command = ['gh', 'release', 'upload', tag]
    else:
        # gh stages the assets before publication. A failed create is terminal.
        missing = set(digests)
        command = ['gh', 'release', 'create', tag, '--verify-tag', '--generate-notes']
    subprocess.run([*command, *(str(DIST / name) for name in sorted(missing))], check=True)
    published = api(f'{endpoint}/tags/{tag}')
    if matches and published['id'] != matches[0]['id']:
        raise ValueError(f'发布对象已改变 / Release changed during upload: {tag}')
    remaining = missing_assets(published, tag, digests)
    if remaining:
        raise ValueError('发布资产仍有缺失 / Missing published assets: ' + ', '.join(sorted(remaining)))


if __name__ == '__main__':
    try:
        publish()
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f'发布失败 / Release failed: {error}')
