#!/usr/bin/env bash
# Run from the tested source checkout. The argument is a dedicated Pages checkout.
set -euo pipefail
site=${1:?missing Pages checkout}
files=(install.sh install.ps1)

# A delayed run must not roll back a more recent installer update. Unrelated
# main commits do not invalidate the tests of these exact script bytes.
git -C "$site" fetch --no-tags --depth=1 origin refs/heads/main
for file in "${files[@]}"; do
    if ! git -C "$site" show "FETCH_HEAD:packaging/$file" | cmp -s - "packaging/$file"; then
        echo "Refusing to publish $file: the tested file no longer matches main." >&2
        exit 1
    fi
    [[ -s packaging/$file && ! -L packaging/$file && ! -L $site/$file && ! -d $site/$file ]]
done
install -m 755 packaging/install.sh "$site/install.sh"
install -m 644 packaging/install.ps1 "$site/install.ps1"
cd "$site"
git add -- "${files[@]}"
if git diff --cached --quiet -- "${files[@]}"; then
    echo 'The published installers are already up to date.'
    exit 0
fi
git -c user.name='github-actions[bot]' -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
    commit -m "deploy: sync installers from ${GITHUB_SHA:?}" -- "${files[@]}"
git push origin HEAD:refs/heads/gh-pages
