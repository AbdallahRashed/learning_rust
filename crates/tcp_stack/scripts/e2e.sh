#!/usr/bin/env bash
# Build tcp_echo, start it inside a private network namespace, and run the
# Python end-to-end client against it. No sudo needed.
#
#   crates/tcp_stack/scripts/e2e.sh
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"

cargo build --quiet --manifest-path "$root/Cargo.toml" -p tcp_stack --bin tcp_echo

exec "$here/netns.sh" bash -euo pipefail -c '
    "$1/target/debug/tcp_echo" 9000 > /tmp/tcp_echo.$$.log 2>&1 &
    server=$!
    trap "kill $server 2>/dev/null; echo; echo \"--- server log (last 15 lines)\"; tail -n 15 /tmp/tcp_echo.$$.log; rm -f /tmp/tcp_echo.$$.log" EXIT
    sleep 0.3
    python3 "$2/e2e_client.py"
' e2e "$root" "$here"
