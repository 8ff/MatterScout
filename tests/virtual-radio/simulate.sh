#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Both simulated Thread radios share only this container's loopback interface.
set -euo pipefail
[[ -e /run/.containerenv ]]

if [[ $1 != peer ]]; then
    # --network=none must leave only loopback. Match the launcher's private IP.
    [[ $$ == 1 && $(ip -o link show | wc -l) == 1 ]]
    ip link set lo up
    ip link add tap0 type dummy
    ip addr add 10.0.2.100/24 dev tap0
    ip link set tap0 up
    # Our simulator holds a second slave descriptor for its entire life.
    # TIOCEXCL would survive the probe and block the real router's open.
    if [[ -f /work/state/.restore-radio ]]; then
        export OT_RCP_DEVICE=${OT_RCP_DEVICE%&uart-exclusive}
    fi
    exec /qa/uart "$@"
fi

[[ $(readlink -f /dev/slzb07) == /dev/pts/* && $2 =~ ^[a-f0-9]{16}$ ]]
cd /tmp
# Pass the temporary dataset through a pipe, never argv or a log. Pace the
# commands for the simulator's serial input. Keep stdin open until shutdown.
{
    read -r dataset < <(ot-ctl dataset active -x)
    dataset=${dataset%$'\r'}
    [[ $dataset =~ ^[A-Fa-f0-9]{2,508}$ ]]
    printf 'dataset set active %s\n' "$dataset"
    unset dataset
    for command in 'mode rn' 'srp client autostart enable' "srp client host name qa-$2" \
                   'srp client host address auto' \
                   "srp client service add ${2^^}-0000000000000002 _matter._tcp 5540" \
                   'ifconfig up' 'thread start'; do
        sleep .15
        printf '%s\n' "$command"
    done
    sleep infinity
} | /qa/ot-cli-mtd -L 127.0.0.1 2 >/dev/null
