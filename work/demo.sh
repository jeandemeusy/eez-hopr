#!/usr/bin/env bash
# Start or stop the whole demo: the Kurtosis devnet and the eez-demo traffic generator and dashboard.
# Usage: bash work/demo.sh up|down|status
# The devnet is built from vendor/eez-rollup0; EEZ_ROLLUP points to another checkout.
#   up      removes any previous devnet, starts a fresh one from block 0, then the demo
#   down    stops the demo and removes the devnet (nothing keeps running afterwards)
#   status  prints what is running and where
set -euo pipefail

WORK="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(dirname "$WORK")"
ROLLUP="${EEZ_ROLLUP:-$ROOT/vendor/eez-rollup0}"
DEMO="$ROOT/tools/eez-demo"
LOGS="$WORK/logs"
RUN="$WORK/run"
ENCLAVE="${KURTOSIS_ENCLAVE:-eez-dev}"
LISTEN="${LISTEN:-127.0.0.1:8090}"
REGISTRY=0x5fbdb2315678afecb367f032d93f642f64180aa3

mkdir -p "$LOGS" "$RUN"

port() { kurtosis port print "$ENCLAVE" "$1" "$2" 2>/dev/null | sed -E 's#^[a-z]+://##'; }

stop_demo() {
    for name in traffic serve; do
        local pidfile="$RUN/$name.pid"
        if [ -f "$pidfile" ]; then
            local pid
            pid=$(cat "$pidfile")
            if kill -0 "$pid" 2>/dev/null; then
                kill "$pid"
                echo "stopped eez-demo $name (pid $pid)"
            fi
            rm -f "$pidfile"
        fi
    done
}

remove_devnet() {
    if kurtosis enclave inspect "$ENCLAVE" >/dev/null 2>&1; then
        echo "removing enclave $ENCLAVE"
        kurtosis enclave rm -f "$ENCLAVE" >/dev/null
    fi
}

wait_rpc() { # url
    for _ in $(seq 1 120); do
        if curl -sf -X POST -H 'content-type: application/json' \
            --data '{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}' "$1" >/dev/null; then
            return 0
        fi
        sleep 2
    done
    echo "no answer from $1" >&2
    return 1
}

up() {
    docker info >/dev/null 2>&1 || { echo "Docker is not running" >&2; exit 1; }
    kurtosis engine start >/dev/null 2>&1 || true
    stop_demo
    remove_devnet

    local n=1
    while [ -e "$LOGS/kurtosis-start-$n.log" ]; do n=$((n + 1)); done
    echo "starting devnet $ENCLAVE (log $LOGS/kurtosis-start-$n.log)"
    # start.sh exits 1 when the optional Blockscout verifier panics; the rollup is unaffected.
    (cd "$ROLLUP" && KURTOSIS_ENCLAVE="$ENCLAVE" bash testing/kurtosis/start.sh testing/kurtosis/ci-args.yaml) \
        >"$LOGS/kurtosis-start-$n.log" 2>&1 || echo "start.sh exited $? (expected when only the Blockscout verifier fails)"

    local l1 l2
    l1="http://$(port el-1-reth-lighthouse rpc)"
    l2="http://$(port eez-node l2-rpc)"
    wait_rpc "$l1"
    wait_rpc "$l2"
    echo "L1 $l1  L2 $l2"

    # A new chain: the packet store from an earlier one would mix two histories.
    rm -f "$LOGS"/eez-demo.db* "$LOGS/eez-demo-actions.jsonl"
    (cd "$DEMO" && cargo build --release >"$LOGS/eez-demo-build.log" 2>&1)

    # exec, so the recorded pid is the demo process itself and `down` stops it.
    (cd "$DEMO" && exec nohup ./target/release/eez-demo traffic --l2 "$l2" >"$LOGS/eez-demo-traffic.log" 2>&1) &
    echo $! >"$RUN/traffic.pid"
    (cd "$DEMO" && exec nohup ./target/release/eez-demo serve --l2 "$l2" --l1 "$l1" --registry "$REGISTRY" --enclave "$ENCLAVE" --listen "$LISTEN" >"$LOGS/eez-demo-serve.log" 2>&1) &
    echo $! >"$RUN/serve.pid"
    printf 'L1=%s\nL2=%s\n' "$l1" "$l2" >"$RUN/endpoints"
    echo "dashboard http://$LISTEN (traffic pid $(cat "$RUN/traffic.pid"), serve pid $(cat "$RUN/serve.pid"))"
}

down() {
    stop_demo
    remove_devnet
    rm -f "$RUN/endpoints"
    echo "demo and devnet stopped"
}

status() {
    for name in traffic serve; do
        if [ -f "$RUN/$name.pid" ] && kill -0 "$(cat "$RUN/$name.pid")" 2>/dev/null; then
            echo "eez-demo $name: running (pid $(cat "$RUN/$name.pid"))"
        else
            echo "eez-demo $name: stopped"
        fi
    done
    if kurtosis enclave inspect "$ENCLAVE" >/dev/null 2>&1; then
        echo "devnet $ENCLAVE: present"
        [ -f "$RUN/endpoints" ] && cat "$RUN/endpoints"
    else
        echo "devnet $ENCLAVE: absent"
    fi
}

case "${1:-}" in
    up) up ;;
    down) down ;;
    status) status ;;
    *) echo "usage: $0 up|down|status" >&2; exit 2 ;;
esac
