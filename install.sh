#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# One installer for an extracted checkout and for the precompiled bundle.
set -euo pipefail
umask 077
unset CONTAINER_HOST CONTAINER_CONNECTION GLOBIGNORE CDPATH

fail() { printf 'MatterScout: %s\n' "$1" >&2; exit 1; }
say() { printf 'MatterScout: %s\n' "$1"; }
usage() {
    cat <<'USAGE'
Install MatterScout as your regular Linux user (x86-64 or ARM64).

  No options   Choose a new network or import in the browser, or resume a saved gateway
  --no-start   Install the image, launcher and unit without enabling or starting
  --help       Show this help

Use a base SLZB-07 with OpenThread RCP firmware and a powered hci0 adapter.
With no stick on a fresh host, open the setup dashboard until Ctrl+C.
The installer preserves your saved gateway and never flashes a radio.
USAGE
}
mode=${1:-install}
update=false
if [[ $mode == --update ]]; then
    # Internal handoff from the installed updater. Recheck the starting pin
    # under the install lock, in case another upgrade won the race.
    [[ $# == 3 && $2 =~ ^[0-9a-f]{64}$ && $3 =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] ||
        fail 'Use matterscout update to upgrade an existing installation.'
    update=true
    previous_image=$2
    expected_version=$3
    mode=install
elif (( $# > 1 )); then
    usage >&2
    exit 2
fi
case $mode in
    install|--check|--no-start) ;;
    --help|-h) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac
(( EUID != 0 )) || fail 'Run this as a regular user. Do not run the installer with sudo.'
case $(uname -sm) in
    'Linux x86_64'|'Linux aarch64') ;;
    *) fail 'Use 64-bit Linux on an x86-64 or ARM64 machine.' ;;
esac
[[ $(getconf LONG_BIT) == 64 ]] || fail 'Use a 64-bit Linux user space.'
[[ $HOME == /* && $HOME != *:* && $HOME != *$'\n'* ]] || fail 'Use an absolute home directory without colons or newlines.'
cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")"
base=$HOME/.local/share/matterscout
launcher=$HOME/.local/bin/matterscout
service=matterscout.service
unit=$HOME/.config/systemd/user/$service
pin=$base/image-id
updater=$base/update.py
flasher=$base/flash.py
receipt=$base/installed.sha256
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
local_podman() { podman --remote=false "$@"; }
user_service() { systemctl --user "$@"; }
exists() { [[ -e $1 || -L $1 ]]; }
find_radios() {
    shopt -s nullglob
    radios=(/dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07_*)
    shopt -u nullglob
}

# A first visit with no radio must not provision a gateway. Do not enter
# this path on update, staging, migration or a partial/failed installation.
if [[ $mode == install ]] && ! "$update" && ! exists "$base" &&
    ! exists "$launcher" && ! exists "$unit"; then
    find_radios
    if (( ${#radios[@]} == 0 )); then
        say 'No USB stick detected. No gateway service will be installed.'
        say 'Open http://127.0.0.1:5580/ when ready. Press Ctrl+C and rerun setup with the stick connected.'
        # The unpacked release can serve setup without any host packages.
        # Start in an empty directory, never alongside a native installation.
        native=$PWD/payload/usr/local/libexec/matter-gw
        if [[ ! -e Cargo.toml && -f $native && -x $native ]] &&
            "$native" --version >/dev/null 2>&1; then
            (cd "$tmp" && exec "$native")
            exit 0
        fi
        # A source build or a noexec temporary directory needs Podman.
        mode=setup
    fi
fi

# Ask only for missing host tools. Never run Podman or the installer as root.
commands=(podman crun newuidmap newgidmap)
packages=(podman crun uidmap uidmap)
if [[ $mode == setup || ( $mode == --check && -f Cargo.toml ) ]]; then
    commands+=(slirp4netns)
    packages+=(slirp4netns)
elif [[ $mode != --check ]]; then
    commands+=(slirp4netns xdg-dbus-proxy python3 flock busctl systemctl bluetoothctl cmp)
    packages+=(slirp4netns xdg-dbus-proxy python3 util-linux systemd systemd bluez diffutils)
    # Only an interactive setup without serial access can offer a temporary ACL.
    if [[ $mode == install && -t 0 ]] && ! "$update"; then
        find_radios
        if (( ${#radios[@]} == 1 )) && [[ ! -r ${radios[0]} || ! -w ${radios[0]} ]]; then
            commands+=(setfacl)
            packages+=(acl)
        fi
    fi
fi
missing=()
for index in "${!commands[@]}"; do
    if ! command -v "${commands[index]}" >/dev/null; then
        package=${packages[index]}
        [[ " ${missing[*]} " == *" $package "* ]] || missing+=("$package")
    fi
done
if (( ${#missing[@]} )); then
    say "Required packages: ${missing[*]}"
    if "$update" || [[ $mode == --check || ! -t 0 ]] || ! command -v apt-get >/dev/null || ! command -v sudo >/dev/null; then
        fail 'Install the required packages and run this command again.'
    fi
    read -r -p 'Install the listed packages with sudo apt-get? [y/N] ' answer
    [[ $answer == [yY] || $answer == [yY]es ]] || fail 'Setup cancelled.'
    sudo apt-get update
    sudo apt-get install -y --no-install-recommends "${missing[@]}"
fi
if [[ $mode != --check && $mode != setup ]]; then
    (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )) ||
        fail 'The launcher needs Bash 5.1 or later.'
    python3 -I -c 'import sys; sys.exit(sys.version_info < (3, 9))' ||
        fail 'The launcher needs Python 3.9 or later.'
fi
engine=$(local_podman info --format '{{.Host.Security.Rootless}} {{.Host.OCIRuntime.Name}}') ||
    fail 'Check rootless Podman and the subordinate UID/GID ranges for this account.'
[[ $engine == 'true crun' ]] || fail 'Use rootless Podman with the crun runtime.'

# A check may run next to an existing home gateway. Only an actual installation
# inspects unit files. Never reuse someone else's launcher or user service.
receipt_data() {
    # Receipts predating the update and flash helpers list only files that
    # existed then. Missing helpers still fail against a newer receipt.
    local paths=("$launcher" "$unit" "$pin")
    if exists "$updater"; then paths+=("$updater"); fi
    if exists "$flasher"; then paths+=("$flasher"); fi
    sha256sum -- "${paths[@]}"
}
verify_installation() {
    local path
    local files=("$launcher" "$unit" "$pin")
    if exists "$updater"; then files+=("$updater"); fi
    if exists "$flasher"; then files+=("$flasher"); fi
    if exists "$base"; then
        [[ -d $base && -O $base && ! -L $base ]] || fail 'Check ownership of the installation directory.'
    fi
    if exists "$receipt"; then
        for path in "$receipt" "${files[@]}"; do
            [[ -f $path && -O $path && ! -L $path ]] || fail "Missing or unowned file: $path"
        done
        receipt_data | cmp -s -- - "$receipt" || fail 'The installed files were edited. Review them before replacing them.'
    else
        for path in "${files[@]}"; do
            ! exists "$path" || fail "Will not overwrite an existing file: $path"
        done
    fi
    if "$update"; then
        [[ -f $receipt && -f $updater && $(<"$pin") == "$previous_image" ]] ||
            fail 'Installation changed while downloading. Run matterscout update again.'
    fi
}
if [[ $mode != --check && $mode != setup ]]; then verify_installation; fi

update_mode() {
    local status
    status=$(user_service show --property=ActiveState --value "$service") ||
        fail 'Cannot check the user service. Log in again and retry.'
    case $status in
        active) echo install ;;
        inactive|failed) echo --no-start ;;
        *) fail 'The user service is changing state. Try again later.' ;;
    esac
}
if [[ $mode == install ]]; then
    user_service show-environment >/dev/null || fail 'Log in to a systemd user session first.'
    fragment=$(user_service show --property=FragmentPath --value "$service" 2>/dev/null || true)
    [[ -z $fragment || ( $fragment == "$unit" && -f $receipt ) ]] ||
        fail 'A different service already uses the name matterscout.service.'
    if "$update"; then mode=$(update_mode); fi
fi
automatic=false
if [[ -v MATTERSCOUT_AUTO_POLICY || -v MATTERSCOUT_AUTO_INVOCATION ]]; then
    [[ $update == true && $mode == install && ${MATTERSCOUT_AUTO_POLICY:-} =~ ^[0-9a-f]{64}$ &&
        ${MATTERSCOUT_AUTO_INVOCATION:-} =~ ^[0-9a-f]{32}$ ]] ||
        fail 'Automatic update cancelled. The running installation changed.'
    automatic=true
fi
if [[ $mode == install ]]; then
    rc=0
    local_podman container exists matter-gw-otbr || rc=$?
    if (( rc == 0 )); then
        [[ $(local_podman container inspect --format '{{.State.Running}}' matter-gw-otbr) == false ]] ||
            fail 'Your original gateway is running. Follow the migration guide before switching.'
    elif (( rc != 1 )); then
        fail 'Could not check for an existing Thread router.'
    fi
    if ! user_service is-active --quiet "$service"; then
        python3 -I -c 'import socket
with socket.socket() as s:
    try:
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind(("0.0.0.0", 5580))
        s.listen()
    except OSError:
        raise SystemExit("MatterScout: port 5580 is busy. Check for an existing gateway.")'
    fi
    [[ -c /dev/net/tun && -r /dev/net/tun && -w /dev/net/tun ]] || fail 'Enable /dev/net/tun for this user.'
    find_radios
    (( ${#radios[@]} == 1 )) || fail 'Connect one base SMLIGHT SLZB-07 with Thread RCP firmware.'
    radio=${radios[0]}
    [[ -c $radio ]] || fail 'Check the USB radio.'
    if [[ ! -r $radio || ! -w $radio ]]; then
        say 'Serial access is required. For persistent access see docs/installation.md.'
        if "$update" || [[ ! -t 0 ]] || ! command -v sudo >/dev/null || ! command -v setfacl >/dev/null; then
            fail 'Grant your account read/write access to the USB serial device, then retry.'
        fi
        read -r -p 'Use sudo setfacl to allow this account to use the stick until unplugged? [y/N] ' answer
        [[ $answer == [yY] || $answer == [yY]es ]] || fail 'Setup cancelled.'
        sudo setfacl -m "u:$UID:rw" -- "$radio"
        [[ -r $radio && -w $radio ]] || fail 'Cannot access the serial port.'
    fi
    if [[ $(busctl --system get-property org.bluez /org/bluez/hci0 org.bluez.Adapter1 Powered 2>/dev/null) != 'b true' ]]; then
        say 'Turn on Bluetooth (hci0) before adding devices. Existing Thread devices can still operate.'
    fi
fi

# Build only from the public inputs. Do not pass a live checkout as the context.
context=$tmp/context
mkdir "$context"
if [[ -f Containerfile && -f Cargo.toml ]]; then
    say 'Building from source. The first build downloads and compiles Rust dependencies.'
    build_options=(--network=slirp4netns)
    # ZIP installs have no Git index. Reuse the container allowlist, expanding
    # only the two supported filename patterns and never copying a directory.
    [[ -f .containerignore && ! -L .containerignore ]] || fail 'Missing build input list.'
    inputs=(.containerignore)
    while IFS= read -r item; do
        case $item in
            '!src/'*'/*.rs'|'!src/*.rs') item=${item#!}; inputs+=("${item%/*}"/*.rs) ;;
            '!src/native/dashboard/*.css') inputs+=(src/native/dashboard/*.css) ;;
            '!'*) inputs+=("${item#!}") ;;
        esac
    done < .containerignore
    for path in "${inputs[@]}"; do
        [[ -f $path && $path != /* && /$path/ != */../* ]] || fail 'Missing or invalid build input.'
        while true; do
            [[ ! -L $path ]] || fail 'Build inputs must not be symbolic links.'
            [[ $path == */* ]] || break
            path=${path%/*}
        done
    done
    cp --parents --no-dereference -- "${inputs[@]}" "$context/"
elif [[ -f Containerfile && -f payload/usr/local/libexec/matter-gw &&
        $(stat -c %a payload/usr/local/libexec/matter-gw) == *[1357]?? ]]; then
    # Check the stored owner execute bit. A noexec TMPDIR is fine because
    # the application is executed by the container, never from this path.
    say 'Installing the prebuilt application. Podman will fetch the pinned router image if needed.'
    # Only Podman needs to pull the base. The package's RUN instructions
    # are local, so don't require the host's default rootless network helper.
    build_options=(--network=none --http-proxy=false)
    cp -R -- Containerfile payload "$context/"
    # Both extraction and staging use umask 077. COPY preserves those
    # modes, including /usr itself. Restore access for the unprivileged
    # status page only in the public payload inside our private context.
    chmod -R a+rX -- "$context/payload"
else
    fail 'Run the installer from an intact checkout or a complete Linux package.'
fi
build_image() {
    local_podman build --pull=missing --layers "${build_options[@]}" \
        --iidfile "$tmp/image-id" -f "$context/Containerfile" "$context"
}
if [[ -f Cargo.toml ]]; then
    build_image
elif ! build_image >"$tmp/build.log" 2>&1; then
    tail -n 20 "$tmp/build.log" >&2
    fail 'Podman could not prepare the gateway image.'
fi
image=$(<"$tmp/image-id")
image=${image#sha256:}
if [[ ! $image =~ ^[0-9a-f]{64}$ ]] || ! local_podman image exists "$image"; then
    fail 'Cannot find the expected local image.'
fi
if [[ $mode == setup ]]; then
    local_podman run --rm --pull=never --read-only --http-proxy=false \
        --cap-drop=all --security-opt=no-new-privileges --network=slirp4netns \
        --publish 127.0.0.1:5580:5580 "$image"
    exit 0
fi
if "$update"; then
    label=$(local_podman image inspect --format '{{ index .Labels "org.opencontainers.image.version" }}' "$image")
    [[ $label == "$expected_version" && $image != "$previous_image" ]] ||
        fail 'Downloaded image does not match the expected release.'
fi
say 'Verifying the gateway image.'
# The waiting page must be able to start as nobody when TUN is missing.
# Exercise the installed entrypoint without opening a host socket.
local_podman run --rm --pull=never --network=none --http-proxy=false \
    --user=65534:65534 --read-only --cap-drop=all --security-opt=no-new-privileges \
    "$image" --version >/dev/null
local_podman run --rm --pull=never --network=none --http-proxy=false \
    --cap-drop=all --security-opt=no-new-privileges "$image" check >/dev/null
if [[ $mode == --check ]]; then
    say 'Check passed. No host service or device data was installed.'
    exit 0
fi

mkdir -p -- "$base" "$(dirname "$launcher")" "$(dirname "$unit")"
[[ -d $base && -O $base && ! -L $base ]] || fail 'Invalid installation directory.'
chmod 700 -- "$base"
lock=$base/install.lock
if exists "$lock"; then
    [[ -f $lock && ! -L $lock && -O $lock ]] || fail 'Invalid installation lock.'
fi
exec 8<>"$lock"
flock -n 8 || fail 'Another installation is in progress.'
verify_installation
# Stage an unanswered setup choice. Only the owner can authorize a new
# network, including when setup was interrupted or started with --no-start.
state=$base/state
fresh=false
if ! exists "$receipt" && ! exists "$state"; then
    fresh=true
else
    for dir in "$state" "$state/otbr"; do
        [[ -d $dir && -O $dir && ! -L $dir && $(stat -c %a -- "$dir") == 700 ]] ||
            fail 'Missing or invalid private state directory. Restore the matching state before continuing.'
    done
fi
resume=false
activating=false
if "$update"; then
    [[ $mode == "$(update_mode)" ]] || fail 'The service changed during the update. Run matterscout update again.'
    if [[ $mode == install ]]; then resume=true; fi
elif [[ -f $receipt ]] && user_service is-active --quiet "$service"; then
    [[ $mode == install ]] || fail 'Stop matterscout.service before staging an update with --no-start.'
    resume=true
fi
# Before browser setup, --no-start left an empty directory that was
# indistinguishable from authorization to create a network. Ask again
# only when there is no identity, router data or other saved file.
legacy_staging() (
    shopt -s dotglob nullglob
    [[ -d $state/.starting && -O $state/.starting && ! -L $state/.starting &&
        $(stat -c %a -- "$state/.starting") == 700 ]] || exit 1
    local entries=("$state"/* "$state/.starting"/* "$state/otbr"/*)
    [[ ${#entries[@]} == 2 ]]
)
if "$resume" && legacy_staging; then
    fail 'This gateway has not been set up. Stop matterscout.service and rerun the installer to choose a backup or a new network.'
fi
# A tagged image survives a normal cleanup of dangling builds. Launch by ID.
local_podman tag "$image" "localhost/matterscout:$image"
printf '%s\n' "$image" > "$tmp/id"
unchanged=false
if [[ -f $receipt && -x $launcher && -f $updater && -f $flasher ]] &&
    cmp -s "$launcher" deploy/matterscout && cmp -s "$flasher" deploy/flash.py &&
    cmp -s "$updater" deploy/update.py && cmp -s "$unit" deploy/matterscout.service && cmp -s "$pin" "$tmp/id"; then
    unchanged=true
fi
if ! "$unchanged"; then
    files=("$launcher" "$unit" "$pin" "$updater" "$flasher" "$receipt")
    backup=$tmp/previous
    mkdir "$backup"
    for path in "${files[@]}"; do
        if [[ -f $path ]]; then cp -p -- "$path" "$backup/"; fi
    done
    stage=
    initial_state=
    preserve_backup() {
        trap - EXIT
        fail "Automatic recovery could not finish. Previous installation files are in $backup."
    }
    # A stop can take effect even if systemctl reports an error or the SSH
    # connection drops. Until the replacement lock is held, leave files alone.
    recover_before_install() {
        trap - ERR
        trap '' HUP INT TERM
        exec 9<&-
        if "$resume"; then user_service start "$service" || preserve_backup; fi
        fail "${1:-Installation interrupted before replacing the installed files.}"
    }
    if "$automatic"; then
        # Recheck after all downloads, build and simulator tests. Commissioning,
        # a backup and preference changes hold a shared lock on this directory.
        exec 7<"$state/otbr"
        flock -n 7 || fail 'Automatic update deferred while the gateway is busy.'
        preference=$state/updates.json
        [[ -f $preference && -O $preference && ! -L $preference &&
            $(stat -c '%a:%h' -- "$preference") == 600:1 &&
            $(sha256sum < "$preference") == "$MATTERSCOUT_AUTO_POLICY  -" ]] ||
            fail 'Automatic update cancelled. The preference changed.'
        [[ $(user_service show --property=InvocationID --value "$service") == "$MATTERSCOUT_AUTO_INVOCATION" &&
            $(update_mode) == install ]] ||
            fail 'Automatic update cancelled. The service changed.'
    fi
    set -E
    trap recover_before_install ERR HUP INT TERM
    if "$resume"; then
        say 'Restarting the existing MatterScout installation with the verified image.'
        user_service stop "$service"
        if "$automatic"; then exec 7<&-; fi
    fi
    # The previous image pin is required to identify stale stopped containers.
    if [[ -f $receipt ]] && ! bash deploy/matterscout cleanup-stopped; then
        recover_before_install 'Cannot verify the old container. The installed files have not changed.'
    fi
    # Never change the image pin underneath a manually started launcher.
    exec 9<"$base"
    if ! flock -n 9; then
        recover_before_install 'Stop the other MatterScout launcher before upgrading.'
    fi
    replace_file() {
        local src=$1 target=$2 perms=$3
        stage=$(mktemp -- "$target.XXXXXXXX")
        install -m "$perms" -- "$src" "$stage"
        mv -fT -- "$stage" "$target"
        stage=
    }
    rollback() {
        local path
        trap - ERR
        trap '' HUP INT TERM
        # The parent handles failures from command substitutions once.
        if (( BASH_SUBSHELL )); then exit 1; fi
        set +e
        if [[ -n $stage ]]; then rm -f -- "$stage"; fi
        if [[ -n $initial_state ]]; then
            rmdir -- "$initial_state/.awaiting-setup" "$initial_state/otbr" "$initial_state" 2>/dev/null
        fi
        if "$activating"; then
            exec 9<&-
            user_service stop "$service" || preserve_backup
            bash deploy/matterscout cleanup-stopped || preserve_backup
            exec 9<"$base"
            flock -n 9 || preserve_backup
        fi
        for path in "${files[@]}"; do
            if [[ -f $backup/${path##*/} ]]; then
                cp -p -- "$backup/${path##*/}" "$path" || preserve_backup
            else
                rm -f -- "$path" || preserve_backup
            fi
        done
        exec 9<&-
        if "$activating" || "$update"; then user_service daemon-reload || preserve_backup; fi
        if "$resume"; then user_service start "$service" || preserve_backup; fi
        if "$activating"; then
            fail 'The new version was not ready. Restored the previous installation. Check the user service log.'
        fi
        fail 'Could not install the launcher and service. Check disk space and permissions.'
    }
    trap rollback ERR HUP INT TERM
    replace_file deploy/matterscout "$launcher" 755
    replace_file deploy/matterscout.service "$unit" 644
    replace_file "$tmp/id" "$pin" 600
    replace_file deploy/update.py "$updater" 600
    replace_file deploy/flash.py "$flasher" 600
    receipt_data > "$tmp/receipt"
    replace_file "$tmp/receipt" "$receipt" 600
    if "$fresh"; then
        initial_state=$(mktemp -d -- "$base/.new-state.XXXXXXXX")
        mkdir -m 700 -- "$initial_state/otbr" "$initial_state/.awaiting-setup"
        mv -nT -- "$initial_state" "$state"
        if exists "$initial_state"; then rollback; fi
        initial_state=
    elif legacy_staging; then
        mv -nT -- "$state/.starting" "$state/.awaiting-setup"
        if exists "$state/.starting"; then rollback; fi
        sync -f -- "$state"
    fi
    if "$update" && ! "$resume"; then user_service daemon-reload; fi
    # Roll back a failed upgrade even when the user stopped the gateway to
    # make a backup. Only restart the old unit if it was previously running.
    if [[ $mode == install && -f $backup/installed.sha256 && ! -d $state/.awaiting-setup ]]; then
        activating=true
    else
        trap - ERR HUP INT TERM
    fi
    exec 9<&-
fi
if [[ $mode == --no-start ]]; then
    if "$update" && [[ ! -d $state/.awaiting-setup ]]; then
        say 'Gateway remains stopped. To start it, run systemctl --user start matterscout.service'
        exit 0
    fi
    if [[ -d $state/.awaiting-setup ]]; then
        say 'Gateway staged. To import a backup or create a new network in the browser, run'
        printf '  ~/.local/bin/matterscout setup\n'
        say 'Only after setup completes, start the service'
    else
        say 'Installed without starting. When ready, run'
    fi
    printf '  systemctl --user daemon-reload && systemctl --user enable --now matterscout.service\n'
    say 'Wait until ~/.local/bin/matterscout ready succeeds, then run'
    printf '  ~/.local/bin/matterscout login\n'
    exit 0
fi

# New installations must choose between creating and restoring a network
# before the service can open the radio. Upgrades never enter the wizard.
if ! "$update" && [[ -d $state/.awaiting-setup ]]; then
    say 'Open http://127.0.0.1:5580/ to import your backup or choose a new network.'
    say 'After setup the dashboard listens on all IPv4 interfaces by default. Use a trusted network. HTTP is unencrypted.'
    "$launcher" setup
fi

user_service daemon-reload
user_service start "$service"
say 'Waiting for Thread and the dashboard.'
for (( attempt=0; attempt<90; attempt++ )); do
    if "$launcher" ready; then
        # Avoid enabling a failed candidate on a previously disabled account.
        if ! "$update"; then user_service enable "$service"; fi
        trap - ERR HUP INT TERM
        if ! "$update" && command -v loginctl >/dev/null &&
            [[ $(loginctl show-user "$UID" --property=Linger --value 2>/dev/null) == no ]]; then
            say 'To keep your user services running after logout and start them at boot, run'
            printf '  sudo loginctl enable-linger "$%s"\n' USER
        fi
        if "$update"; then
            say 'Gateway is ready.'
        elif [[ -t 1 ]]; then
            "$launcher" login
        else
            say 'Ready at http://127.0.0.1:5580/ — run ~/.local/bin/matterscout login for a code.'
        fi
        say 'Run ~/.local/bin/matterscout status to check your gateway.'
        exit 0
    fi
    if user_service is-failed --quiet "$service"; then break; fi
    sleep 1
done
if "$activating"; then rollback; fi
fail 'The gateway is not ready. Check journalctl --user -u matterscout.service -n 50 before retrying.'
