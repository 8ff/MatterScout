#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# The entire installer is one function so a truncated pipe cannot run half a script.
install_matterscout() (
    set -eu
    umask 077
    export LC_ALL=C
    unset CDPATH
    fail() { printf 'MatterScout: %s\n' "$1" >&2; exit 1; }
    current=
    requested=
    check_only=false
    stopped=false
    if [ "$#" = 2 ] && [ "$1" = --gateway ] && [ "$2" = --no-start ]; then
        stopped=true
        set -- --gateway
    elif [ "$#" = 3 ] && [ "$1" = --install-release ]; then
        current=$2
        requested=$3
        if [ -z "$current" ] || [ -z "$requested" ]; then fail 'Missing release version.'; fi
        shift 3
    elif [ "$#" = 2 ] && [ "$1" = --check-from ]; then
        current=$2
        check_only=true
        shift 2
    elif [ "$#" = 2 ] && [ "$1" = --update-from ]; then
        # Private handoff from the installed executable, which embeds this
        # script. Updating never downloads another script from main.
        current=$2
        shift 2
    fi
    usage='Usage: sh get.sh [--binary | --gateway [--no-start]]'
    [ "$#" -le 1 ] || fail "$usage"
    case ${1:-} in
        ''|--binary) extension=tar.gz ;;
        --gateway) extension=run ;;
        --help|-h)
            printf '%s\n' 'Run sh get.sh to install the standalone Linux binary.' \
                'Run sh get.sh --gateway for the managed gateway and user service.' \
                'Add --no-start to stage the gateway for a restore.'
            exit 0 ;;
        *) fail "$usage" ;;
    esac
    if [ "$(id -u)" = 0 ]; then
        # The live standalone dashboard enters the router's namespace with
        # podman unshare. Accept only an existing binary's update handoff
        # where UID 0 maps to one non-root host user. Never install as root.
        case ${MATTER_GW_ENTERED:-} in
            ''|*[!0-9]*) fail 'Run as a regular user, without sudo.' ;;
        esac
        if [ -z "$current" ] || [ "$extension" != tar.gz ] ||
            ! awk 'NR == 1 && $1 == 0 && $2 > 0 && $3 == 1 {ok=1} END {exit !ok}' /proc/self/uid_map; then
            fail 'Run as a regular user, without sudo.'
        fi
    fi
    case ${HOME:-} in /*) ;; *) fail 'Set HOME to your home directory.' ;; esac
    case "$(uname -sm)" in
        'Linux x86_64') arch=amd64 ;;
        'Linux aarch64') arch=arm64 ;;
        *) fail 'Use 64-bit Linux on x86-64 or ARM64.' ;;
    esac
    [ "$(getconf LONG_BIT)" = 64 ] || fail 'Install a 64-bit Linux user space.'
    for tool in curl awk sha256sum tar; do
        command -v "$tool" >/dev/null || fail "Install $tool and retry."
    done
    base=$HOME/.local/share/matterscout-native
    bin=$HOME/.local/bin
    link=$bin/matter-gw
    previous=
    installed_version=
    if [ "$extension" = tar.gz ]; then
        if [ -L "$link" ]; then
            previous=$(readlink "$link")
            part=${previous#"$base"/matterscout-}
            installed_version=${part%-linux-"$arch"/matter-gw}
            case "$installed_version" in
                ''|*[!0-9.]*) fail 'An unrelated link exists at ~/.local/bin/matter-gw.' ;;
            esac
            case "$previous" in
                "$base/matterscout-$installed_version-linux-$arch/matter-gw") ;;
                *) fail 'An unrelated link exists at ~/.local/bin/matter-gw.' ;;
            esac
        elif [ -e "$link" ]; then
            fail 'An unrelated file exists at ~/.local/bin/matter-gw.'
        fi
        if [ -n "$current" ]; then
            [ "$previous" = "$base/matterscout-$current-linux-$arch/matter-gw" ] ||
                fail 'Run the current ~/.local/bin/matter-gw update.'
        fi
    fi
    releases=https://github.com/8ff/MatterScout/releases
    download() {
        curl -qfsSL --proto '=https' --proto-redir '=https' --connect-timeout 12 \
            --max-time 300 --retry 2 --max-filesize "$3" -o "$2" "$releases/$1" ||
            fail 'Download failed. Check the connection and latest GitHub release.'
    }
    case ${TMPDIR:-/tmp} in /*) ;; *) fail 'Use an absolute TMPDIR.' ;; esac
    temp=$(mktemp -d "${TMPDIR:-/tmp}/matterscout-get.XXXXXXXX")
    stage=
    trap 'rm -rf -- "$temp"; if [ -n "$stage" ]; then rm -rf -- "$stage"; fi' EXIT
    trap 'exit 1' HUP INT TERM
    cd "$temp"
    download latest/download/SHA256SUMS SHA256SUMS 65536
    # Capture a single stable version from the manifest. Fetch its exact tag,
    # even if a new release becomes latest during this download.
    line=$(awk -v suffix="-linux-$arch.$extension" -v previous="$installed_version" '
        function valid(v, parts, i) {
            if (split(v, parts, /[.]/) != 3) return 0
            for (i=1; i<=3; i++)
                if (parts[i] !~ /^(0|[1-9][0-9]*)$/ || length(parts[i]) > 9) return 0
            return 1
        }
        function older(v, old, a, b, i) {
            split(v,a,/[.]/); split(old,b,/[.]/)
            for (i=1; i<=3; i++)
                if (a[i]+0 != b[i]+0) return a[i]+0 < b[i]+0
            return 0
        }
        BEGIN { if (previous != "" && !valid(previous)) exit 1 }
        NF == 2 && length($1) == 64 && $1 ~ /^[0-9a-f]+$/ &&
        $2 ~ /^matterscout-[0-9]+\.[0-9]+\.[0-9]+-linux-/ &&
        substr($2, length($2)-length(suffix)+1) == suffix {
            version=substr($2, length("matterscout-")+1, length($2)-length("matterscout-")-length(suffix))
            if (valid(version)) {
                n++
                if (previous != "" && older(version, previous)) print "older", version
                else print $1, version
            }
        }
        END {if (n != 1) exit 1}
    ' SHA256SUMS) || fail 'Expected one matching Linux download in SHA256SUMS.'
    digest=${line% *}
    version=${line#* }
    if [ -n "$requested" ] && [ "$version" != "$requested" ]; then
        fail 'The release changed. Check again before installing.'
    fi
    if "$check_only"; then
        if [ "$digest" = older ] || [ "$version" = "$current" ]; then
            printf 'current\n'
        else
            printf 'available %s\n' "$version"
        fi
        exit 0
    fi
    if [ "$digest" = older ]; then
        printf 'Keeping MatterScout %s. The latest release is older.\n' "$installed_version"
        exit 0
    fi
    if [ "$version" = 0.1.0 ]; then
        fail 'The dashboard needs v0.1.1 or later. Please retry after the release is available.'
    fi
    if [ "$extension" = run ] && [ "$version" = 0.1.1 ]; then
        fail 'Browser setup needs v0.1.2 or later. Retry when the new gateway release is available.'
    fi
    if [ "$version" = "$current" ]; then
        printf 'MatterScout %s is up to date.\n' "$current"
        exit 0
    fi
    stem=matterscout-$version-linux-$arch
    file=$stem.$extension
    printf 'Downloading MatterScout %s for Linux %s\n' "$version" "$arch"
    download "download/v$version/$file" "$file" 134217728
    printf '%s  %s\n' "$digest" "$file" | sha256sum --check --strict - ||
        fail 'The download did not match SHA256SUMS.'
    if [ "$extension" = run ]; then
        set --
        if "$stopped"; then set -- --no-start; fi
        if ( : </dev/tty ) 2>/dev/null; then
            bash "$file" "$@" </dev/tty
        else
            bash "$file" "$@" </dev/null
        fi
        exit
    fi

    # The native CLI is separate from the managed "matterscout" launcher.
    # Keep licenses beside the executable. Switch only a link we own.
    mkdir -p "$base" "$bin"
    if [ ! -d "$base" ] || [ -L "$base" ]; then
        fail 'Invalid native installation directory.'
    fi
    stage=$(mktemp -d "$base/.download.XXXXXXXX")
    tar --no-same-owner --no-same-permissions -xzf "$file" -C "$stage" -- "$stem"
    [ -d "$stage/$stem/notices" ] || fail 'The release is missing its license notices.'
    native=$stage/$stem/matter-gw
    if [ ! -f "$native" ] || [ -L "$native" ] || [ ! -x "$native" ] ||
        ! reported=$("$native" --version) || [ "$reported" != "matter-gw $version" ]; then
        fail 'The native executable failed verification.'
    fi
    if [ -e "$base/$stem" ] || [ -L "$base/$stem" ]; then
        installed=$base/$stem/matter-gw
        if [ ! -d "$base/$stem" ] || [ -L "$base/$stem" ] ||
            [ ! -f "$installed" ] || [ ! -x "$installed" ] || [ -L "$installed" ] ||
            ! cmp -s "$native" "$installed"; then
            fail 'A different local installation uses this version. Review it before retrying.'
        fi
        if [ ! -d "$base/$stem/notices" ] || [ -L "$base/$stem/notices" ] ||
            ! diff -qr --no-dereference "$stage/$stem/notices" "$base/$stem/notices" >/dev/null; then
            fail 'The installed license notices differ or are incomplete. Review the installation directory.'
        fi
    else
        mv -nT "$stage/$stem" "$base/$stem"
        [ ! -e "$stage/$stem" ] || fail 'Another installation is in progress.'
    fi
    ln -s "$base/$stem/matter-gw" "$stage/current"
    if [ -n "$previous" ]; then
        [ "$(readlink "$link")" = "$previous" ] || fail 'Installation changed during download.'
        mv -Tf "$stage/current" "$link"
    else
        mv -nT "$stage/current" "$link"
        [ ! -L "$stage/current" ] || fail 'Installation changed during download.'
    fi
    printf '%s\n' 'Installed ~/.local/bin/matter-gw' \
        'Run ~/.local/bin/matter-gw in a fresh directory, then open http://127.0.0.1:5580/' \
        'To upgrade later, run ~/.local/bin/matter-gw update.'
)
install_matterscout "$@"
