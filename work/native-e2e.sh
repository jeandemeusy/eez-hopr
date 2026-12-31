#!/usr/bin/env bash
# End-to-end test of the native contracts on the local Kurtosis devnet.
# Usage: L2=http://127.0.0.1:<port> bash native-e2e.sh
# Uses the well-known development keys (accounts 0 and 1), prefunded by the devnet.
set -euo pipefail

: "${L2:?set L2 to the devnet L2 RPC URL}"
CAST="${CAST:-cast}"
export FOUNDRY_DISABLE_NIGHTLY_WARNING=1
TICKET="${TICKET:-$(dirname "$0")/../vendor/eez-rollup0/target/debug/examples/hoprd_ticket}"
ANNOUNCE="${ANNOUNCE:-$(dirname "$0")/../vendor/eez-rollup0/target/debug/examples/hoprd_announce}"

HELLO=0x00000000000000000000000000000000000ee001
CHANNELS=0x00000000000000000000000000000000000ee002
TOKEN=0x00000000000000000000000000000000000ee003
ANNOUNCEMENTS=0x00000000000000000000000000000000000ee004
ALICE=0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266
ALICE_KEY=0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80
BOB=0x70997970C51812dc3A010C7d01b50e0d17dc79C8
BOB_KEY=0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d

send() { # key to sig/calldata [args...]
    local key=$1 to=$2; shift 2
    "$CAST" send --rpc-url "$L2" --private-key "$key" --gas-limit 1000000 "$to" "$@" --json \
        | python3 -c 'import json,sys; r=json.load(sys.stdin); print("  tx", r["transactionHash"], "block", int(r["blockNumber"],16), "status", r["status"], "gas", int(r["gasUsed"],16), "logs", len(r["logs"])); sys.exit(0 if r["status"]=="0x1" else 1)'
}
call() { "$CAST" call --rpc-url "$L2" "$@"; }

CHAIN_ID=$("$CAST" chain-id --rpc-url "$L2")
echo "L2 chain $CHAIN_ID, head $("$CAST" block-number --rpc-url "$L2")"

echo "== step 1: hello world"
send "$ALICE_KEY" "$HELLO" "$("$CAST" format-bytes32-string 'hello eez')"
echo "  read: $(call "$HELLO" 0x)"

echo "== step 2a: native announcements (hoprd's announce payload, sent through the native token)"
send "$ALICE_KEY" "$TOKEN" "$("$ANNOUNCE" "$TOKEN" "$ANNOUNCEMENTS" "$ALICE_KEY" 1 10000000000000000 /ip4/10.0.0.1/tcp/9091)"
send "$BOB_KEY" "$TOKEN" "$("$ANNOUNCE" "$TOKEN" "$ANNOUNCEMENTS" "$BOB_KEY" 2 10000000000000000 /ip4/10.0.0.2/tcp/9091)"
echo "  key bindings: $(call "$ANNOUNCEMENTS" 'getKeyBindingCount()(uint256)')"
echo "== step 2: native channels"
echo "  alice HOPR: $(call "$TOKEN" 'balanceOf(address)(uint256)' "$ALICE")"
send "$ALICE_KEY" "$CHANNELS" 'updateDomainSeparator()'
send "$ALICE_KEY" "$CHANNELS" 'updateLedgerDomainSeparator()'
echo "  domain separator: $(call "$CHANNELS" 'domainSeparator()(bytes32)')"
echo "  fund alice -> bob with 10 HOPR"
send "$ALICE_KEY" "$CHANNELS" 'fundChannel(address,uint96)' "$BOB" 10000000000000000000
ID=$(call "$CHANNELS" '_getChannelId(address,address)(bytes32)' "$ALICE" "$BOB")
echo "  channel $ID state $(call "$CHANNELS" 'channelState(bytes32)(bytes32)' "$ID")"
echo "  bob redeems a 1 HOPR ticket issued by alice (built with hopr-types, as hoprd does)"
CALLDATA=$("$TICKET" "$CHAIN_ID" "$ALICE_KEY" "$BOB_KEY" 1000000000000000000 0 1)
send "$BOB_KEY" "$CHANNELS" "$CALLDATA"
echo "  channel state after: $(call "$CHANNELS" 'channelState(bytes32)(bytes32)' "$ID")"
echo "  bob HOPR: $(call "$TOKEN" 'balanceOf(address)(uint256)' "$BOB")"
echo "  replaying the same ticket must fail:"
if send "$BOB_KEY" "$CHANNELS" "$CALLDATA" 2>/dev/null; then echo "  UNEXPECTED: replay accepted"; exit 1; else echo "  replay rejected"; fi
echo "== step 3: hopr_* API (values with storage proofs)"
rpc() { curl -s "$L2" -H 'content-type: application/json' -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":$2}"; }
summ() { python3 -c 'import json,sys; r=json.load(sys.stdin); r=r.get("result",r); p=r.pop("proof",None); b=r.pop("block",{}); print("  block", int(b.get("number","0x0"),16), "proof accounts", len(p) if isinstance(p,list) else (1 if p else 0), json.dumps(r)[:600])'; }
rpc hopr_listAccounts '[0,10,"latest"]' | summ
rpc hopr_getAccount "[\"$BOB\",\"latest\"]" | summ
rpc hopr_listChannels "[\"$ALICE\",\"outgoing\",0,10,\"latest\"]" | summ
rpc hopr_listAllChannels '[0,10,"latest"]' | summ
rpc hopr_getBalance "[\"$BOB\",\"latest\"]" | summ
echo "== done, head $("$CAST" block-number --rpc-url "$L2")"
