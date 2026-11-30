#!/usr/bin/env bash
# Run a command inside a throw-away network namespace that has a TUN device:
#
#   tun0  10.0.0.1/24   <- the kernel's side; our stack pretends to be 10.0.0.2
#
# No sudo needed: `unshare --user --map-root-user` creates a user namespace in
# which we are "root", which grants CAP_NET_ADMIN over a *new* network
# namespace only. The host's network is not affected, and everything
# disappears when the command exits.
#
# Usage:
#   scripts/netns.sh bash                       # interactive shell
#   scripts/netns.sh target/debug/tun_dump      # run one program
set -euo pipefail

if [[ $# -eq 0 ]]; then
    echo "usage: $0 <command> [args...]" >&2
    exit 2
fi

exec unshare --user --map-root-user --net -- bash -euo pipefail -c '
    ip link set lo up
    # Persistent device: our program attaches to it with TUNSETIFF.
    ip tuntap add dev tun0 mode tun
    ip addr add 10.0.0.1/24 dev tun0
    ip link set tun0 up
    exec "$@"
' netns "$@"
