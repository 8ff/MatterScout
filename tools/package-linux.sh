#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Assemble native, installer and OCI releases from the same Linux binary.
set -euo pipefail
unset CONTAINER_HOST CONTAINER_CONNECTION CDPATH
cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
(( $# <= 1 )) || { echo 'Usage: tools/package-linux.sh [output-directory]' >&2; exit 2; }
[[ $(uname -s) == Linux && $(getconf LONG_BIT) == 64 && $EUID != 0 ]] ||
    { echo 'Build as an ordinary 64-bit Linux user.' >&2; exit 1; }
machine=$(uname -m)
case $machine in
    x86_64) arch=amd64 ;;
    aarch64) arch=arm64 ;;
    *) echo 'Use x86-64 or ARM64.' >&2; exit 1 ;;
esac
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
platform=$name-linux-$arch
installer=$platform.run
native=$platform.tar.gz
image_archive=$platform.oci
archive=$name-source.zip
crates=$platform-crate-sources.zip
outputs=("$installer" "$native" "$image_archive" "$crates" "$archive")
for file in "${outputs[@]}" SHA256SUMS; do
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
podman --remote=false build --pull=missing --network=slirp4netns --http-proxy=false --layers --target builder \
    --iidfile "$tmp/builder-id" -f "$src/Containerfile" "$src"
mkdir "$tmp/notices"
podman --remote=false run --rm --pull=never --network=none --http-proxy=false \
    --cap-drop=all --security-opt=no-new-privileges --volume "$tmp/notices:/out" \
    "$(<"$tmp/builder-id")" python3 tools/rust_notices.py /out/RUST-NOTICES.txt \
    --rust-library --sources "/out/$crates"
mv "$tmp/notices/$crates" "$tmp/$crates"
podman --remote=false build --pull=missing --network=slirp4netns --http-proxy=false --layers --target app \
    --output "type=local,dest=$bundle" -f "$src/Containerfile" "$src"
binary=$bundle/payload/usr/local/libexec/matter-gw
[[ -f $binary && $(stat -c %a "$binary") == *[1357]?? ]]
[[ $("$binary" --version) == "matter-gw $version" ]]
for notice in RUST-NOTICES.txt COPYRIGHT-library.html; do
    cmp "$tmp/notices/$notice" "$bundle/payload/usr/local/share/doc/matterscout/$notice"
done

# Include the same license and dependency texts with the standalone executable.
mtime=$(git show -s --format=%ct "$commit")
mkdir "$tmp/$platform"
install -m 755 "$binary" "$tmp/$platform/matter-gw"
cp -R "$bundle/payload/usr/local/share/doc/matterscout" "$tmp/$platform/notices"
(cd "$tmp/$platform" && ./matter-gw check)
tar --sort=name --mtime="@$mtime" --owner=0 --group=0 --numeric-owner \
    -C "$tmp" -cf - "$platform" | gzip -n > "$tmp/$native"
python3 -I "$src/tests/download.py" "$binary" "$tmp/$native"

# Use the same runtime stage as a full build. Include only our compiled
# application, notices and setup scripts. Podman fetches OTBR from upstream.
sed -n '/^FROM docker.io\/openthread\/border-router@/,$p' "$src/Containerfile" |
    sed 's|^COPY --from=app /payload/ /$|COPY payload/ /|' > "$bundle/Containerfile"
grep -qxF 'COPY payload/ /' "$bundle/Containerfile"
printf 'LABEL org.opencontainers.image.revision="%s" org.opencontainers.image.url="https://github.com/8ff/MatterScout/releases/tag/v%s"\n' \
    "$commit" "$version" >> "$bundle/Containerfile"

# Build before adding any host files. Publish the complete tested image so a
# pull, a standalone OCI download and an installed gateway run the same code.
podman --remote=false build --pull=missing --layers --network=none --http-proxy=false \
    --iidfile "$tmp/image-id" -f "$bundle/Containerfile" "$bundle"
image=$(<"$tmp/image-id")
[[ $(podman --remote=false image inspect --format '{{.Os}}/{{.Architecture}}' "$image") == "linux/$arch" ]]
run=(podman --remote=false run --rm --pull=never --network=none --http-proxy=false --cap-drop=all)
"${run[@]}" "$image" check
python3 -I "$src/tests/webui.py" podman "$image"
python3 -I "$src/tests/migration.py" "$image"
if [[ ${MATTERSCOUT_TEST_VIRTUAL_RADIOS:-0} == 1 ]]; then
    python3 -I "$src/tests/virtual-radio/run.py" "$image"
fi
# The format string is interpreted by dpkg-query.
# shellcheck disable=SC2016
"${run[@]}" --entrypoint /usr/bin/dpkg-query "$image" -W '-f=${source:Package} ${source:Version}\n' |
    LC_ALL=C sort -u > "$tmp/packages"
awk '/^\| [a-z0-9]/ {print $2, $4}' "$src/docs/ubuntu-sources.md" | LC_ALL=C sort | diff -u - "$tmp/packages"
podman --remote=false save --format oci-archive --output "$tmp/$image_archive" "$image"

mkdir "$bundle/deploy"
cp "$src/install.sh" "$bundle/"
cp "$src/deploy/matterscout" "$src/deploy/matterscout.service" "$src/deploy/update.py" \
    "$src/deploy/flash.py" "$bundle/deploy/"
tar --sort=name --mtime="@$mtime" \
    --owner=0 --group=0 --numeric-owner -C "$bundle" -cf - . | gzip -n > "$tmp/bundle.tar.gz"
digest=$(sha256sum < "$tmp/bundle.tar.gz")
sed -e "s/@PAYLOAD_SHA256@/${digest%% *}/" -e "s/@MACHINE@/$machine/" \
    "$src/deploy/installer-header" > "$tmp/$installer"
cat "$tmp/bundle.tar.gz" >> "$tmp/$installer"
bash "$tmp/$installer" --check
(cd "$tmp" && sha256sum "${outputs[@]}" > SHA256SUMS)
install -m 755 "$tmp/$installer" "$out/"
install -m 644 "$tmp/$archive" "$tmp/$crates" "$tmp/$native" "$tmp/$image_archive" "$tmp/SHA256SUMS" "$out/"
printf 'Packaged %s commit %s in %s\n' "$arch" "$commit" "$out"
