#!/usr/bin/env bash
# Build tcp_echo, start it inside a private network namespace, and run the
# Python end-to-end client against it. No sudo needed.
#
#   crates/tcp_stack/scripts/e2e.sh            # perfect link
#   LOSS=5 crates/tcp_stack/scripts/e2e.sh     # drop 5% of packets each way
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"

cargo build --quiet --manifest-path "$root/Cargo.toml" -p tcp_stack --bin tcp_echo

exec "$here/netns.sh" bash -euo pipefail -c '
    if [[ -n "${LOSS:-}" ]]; then
        # kernel → us: netem on tun0 egress
        tc qdisc add dev tun0 root netem loss "${LOSS}%"
        # us → kernel: tun0 ingress can only be shaped via an ifb device
        ip link add ifb0 type ifb
        ip link set ifb0 up
        tc qdisc add dev tun0 handle ffff: ingress
        tc filter add dev tun0 parent ffff: matchall action mirred egress redirect dev ifb0
        tc qdisc add dev ifb0 root netem loss "${LOSS}%"
        echo "simulating ${LOSS}% packet loss in each direction"
    fi
    "$1/target/debug/tcp_echo" 9000 > /tmp/tcp_echo.$$.log 2>&1 &
    server=$!
    trap "kill $server 2>/dev/null; echo; echo \"--- server log (last 25 lines)\"; tail -n 25 /tmp/tcp_echo.$$.log; rm -f /tmp/tcp_echo.$$.log" EXIT
    sleep 0.3
    python3 "$2/e2e_client.py"
' e2e "$root" "$here"
