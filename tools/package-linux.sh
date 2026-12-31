#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Assemble an installer and its matching source from a clean, local commit.
set -euo pipefail
unset CONTAINER_HOST CONTAINER_CONNECTION CDPATH
cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
(( $# <= 1 )) || { echo 'Usage: tools/package-linux.sh [output-directory]' >&2; exit 2; }
[[ $(uname -sm) == 'Linux x86_64' && $EUID != 0 ]] || { echo 'Build as an ordinary Linux x86-64 user.' >&2; exit 1; }
if [[ -n $(git status --porcelain) ]]; then
    echo 'Commit or set aside outstanding source changes before packaging.' >&2
    exit 1
fi
# A clean commit can still contain forced additions or pasted credentials.
# Check the index before creating either archive. Rust runs inside Podman.
python3 -I tests/public_files.py --staged --git-only
commit=$(git rev-parse --verify HEAD)
version=$(python3 -I -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["package"]["version"])')
part='(0|[1-9][0-9]{0,8})'
[[ $version =~ ^$part\.$part\.$part$ ]] || { echo 'Expected a stable X.Y.Z version.' >&2; exit 1; }
if [[ ${GITHUB_REF_TYPE:-} == tag && ${GITHUB_REF_NAME:-} != v"$version" ]]; then
    echo 'Release tag must match v followed by the exact Cargo.toml version.' >&2
    exit 1
fi
name=matterscout-$version
out=${1:-dist}
mkdir -p -- "$out"
out=$(realpath -e -- "$out")
installer=$name-linux-amd64.run
archive=$name-source.zip
crates=$name-crate-sources.zip
for file in "$installer" "$archive" "$crates" SHA256SUMS; do
    if [[ -e $out/$file || -L $out/$file ]]; then
        echo "Output already exists: $file. Choose an empty directory." >&2
        exit 1
    fi
done
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
src=$tmp/source
bundle=$tmp/package
mkdir -p "$src" "$bundle"
git archive --format=tar "$commit" | tar -xf - -C "$src"
git archive --format=zip --prefix="$name/" --output="$tmp/$archive" "$commit"
grep -qF "org.opencontainers.image.version=\"$version\"" "$src/Containerfile"
podman --remote=false build --pull=missing --layers --target builder \
    --iidfile "$tmp/builder-id" -f "$src/Containerfile" "$src"
mkdir "$tmp/notices"
podman --remote=false run --rm --pull=never --network=none --http-proxy=false \
    --cap-drop=all --security-opt=no-new-privileges --volume "$tmp/notices:/out" \
    "$(<"$tmp/builder-id")" python3 tools/rust_notices.py /out/RUST-NOTICES.txt \
    --rust-library --sources "/out/$crates"
mv "$tmp/notices/$crates" "$tmp/$crates"
podman --remote=false build --pull=missing --layers --target app \
    --output "type=local,dest=$bundle" -f "$src/Containerfile" "$src"
binary=$bundle/payload/usr/local/libexec/matter-gw
[[ -f $binary && $(stat -c %a "$binary") == *[1357]?? ]]
for notice in RUST-NOTICES.txt COPYRIGHT-library.html; do
    cmp "$tmp/notices/$notice" "$bundle/payload/usr/local/share/doc/matterscout/$notice"
done

# Use the same runtime stage as a full build. Include only our compiled
# application, notices and setup scripts. Podman fetches OTBR from upstream.
sed -n '/^FROM docker.io\/openthread\/border-router@/,$p' "$src/Containerfile" |
    sed 's|^COPY --from=app /payload/ /$|COPY payload/ /|' > "$bundle/Containerfile"
grep -qxF 'COPY payload/ /' "$bundle/Containerfile"
mkdir "$bundle/deploy"
cp "$src/install.sh" "$bundle/"
cp "$src/deploy/matterscout" "$src/deploy/matterscout.service" "$src/deploy/update.py" "$bundle/deploy/"
tar --sort=name --mtime="@$(git show -s --format=%ct "$commit")" \
    --owner=0 --group=0 --numeric-owner -C "$bundle" -cf - . | gzip -n > "$tmp/bundle.tar.gz"
digest=$(sha256sum < "$tmp/bundle.tar.gz")
sed "s/@PAYLOAD_SHA256@/${digest%% *}/" "$src/deploy/installer-header" > "$tmp/$installer"
cat "$tmp/bundle.tar.gz" >> "$tmp/$installer"
bash "$tmp/$installer" --check
(cd "$tmp" && sha256sum "$installer" "$archive" "$crates" > SHA256SUMS)
install -m 755 "$tmp/$installer" "$out/"
install -m 644 "$tmp/$archive" "$tmp/$crates" "$tmp/SHA256SUMS" "$out/"
printf 'Packaged commit %s in %s\n' "$commit" "$out"
