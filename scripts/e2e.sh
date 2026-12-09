#!/usr/bin/env bash
# End-to-end check of the queue against a real daemon: lane limits, cancel (queued + running),
# scheduling, failure + retry, crash recovery, and builds of git refs and watched tags. Uses a throwaway LAUNCHBAY_HOME and port.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -q
BIN=$PWD/target/debug/launchbay
export LAUNCHBAY_HOME; LAUNCHBAY_HOME=$(mktemp -d)
export LAUNCHBAY_PORT=$((20000 + RANDOM % 20000))
DPID=
# Keeps the script's own exit code: bash 5 applies `set -e` inside an EXIT trap, so one cleanup
# command finding nothing to kill would otherwise fail a passing run.
cleanup() {
  local rc=$?
  kill $(jobs -p) 2>/dev/null || true
  pkill -f "sleep 3[01]7" 2>/dev/null || true
  rm -rf "$LAUNCHBAY_HOME"
  exit $rc
}
trap cleanup EXIT

lb() { "$BIN" "$@"; }
fail() { echo "FAIL: $*"; lb ls || true; exit 1; }
ok() { echo "ok - $*"; }
start() {
  "$BIN" daemon --no-notify --limit android=2 >>"$LAUNCHBAY_HOME/daemon.log" 2>&1 &
  DPID=$!
  for _ in $(seq 100); do lb ls >/dev/null 2>&1 && return; sleep 0.1; done
  cat "$LAUNCHBAY_HOME/daemon.log"; fail "daemon did not start"
}
field() { lb ls --json | jq -r ".[] | select(.id == $1) | .$2"; }
count() { lb ls --json | jq "[.[] | select(.lane == \"$1\" and .status == \"$2\")] | length"; }
add() { lb add "$@" | awk '{print $3}'; }
wait_status() { # id status [timeout-seconds]
  for _ in $(seq $((${3:-5} * 10))); do [ "$(field "$1" status)" = "$2" ] && return; sleep 0.1; done
  fail "job $1 expected $2, got $(field "$1" status)"
}

start

# Lane limits: ios is capped at 1 by default, android at 2 here.
I1=$(add --lane ios -- sleep 3)
I2=$(add --lane ios -- sleep 3)
I3=$(add --lane ios -- sleep 3)
A1=$(add --lane android -- sleep 3)
A2=$(add --lane android -- sleep 3)
A3=$(add --lane android -- sleep 3)
sleep 1
[ "$(count ios running)" = 1 ] || fail "ios should run 1, runs $(count ios running)"
[ "$(count android running)" = 2 ] || fail "android should run 2, runs $(count android running)"
ok "lane limits (ios 1, android 2)"

# Cancel a queued job, then the running one; the next ios job must take the slot.
lb cancel "$I3" >/dev/null
[ "$(field "$I3" status)" = canceled ] || fail "queued cancel"
lb cancel "$I1" >/dev/null
wait_status "$I1" canceled
wait_status "$I2" running
ok "cancel queued + running, slot handed on"

# Scheduling: a job set 2s out stays queued until then.
S=$(add --at +2s -- echo scheduled-hello)
sleep 0.5
[ "$(field "$S" status)" = queued ] || fail "scheduled job started early"
wait_status "$S" succeeded 5
lb logs "$S" | grep -q scheduled-hello || fail "log missing output"
ok "scheduled job waits, runs, logs output"

# Failure is recorded; retry queues a fresh copy.
F=$(add -- sh -c 'echo boom >&2; exit 3')
wait_status "$F" failed
[ "$(field "$F" exit_code)" = 3 ] || fail "exit code"
lb logs "$F" | grep -q boom || fail "stderr not logged"
R=$(lb retry "$F" | awk '{print $3}')
[ "$R" != "$F" ] || fail "retry reused id"
wait_status "$R" failed
ok "failure recorded, retry runs a new job"

# A job whose command can't start fails cleanly instead of hanging.
N=$(add -- /no/such/binary)
wait_status "$N" failed
lb logs "$N" | grep -q "could not start" || fail "unstartable: log should say why"
ok "unstartable command fails"

# Restarts: jobs outlive the daemon. Kill it mid-job (-9, and launchd's SIGTERM alike); the next
# daemon adopts the running jobs and records how they really end, including one that ended
# while no daemon was up.
wait_status "$A3" succeeded 10
C=$(add --lane recover -- sh -c 'echo before; sleep 2; echo after')
X=$(add --lane recover2 -- sh -c 'sleep 1; exit 4')
wait_status "$C" running; wait_status "$X" running
CPID=$(field "$C" pid)
kill -9 "$DPID"; wait "$DPID" 2>/dev/null || true
kill -0 "$CPID" 2>/dev/null || fail "job died with the daemon"
sleep 1.5 # X ends with no daemon to see it
start
[ "$(field "$C" status)" = running ] || fail "running job not adopted: $(field "$C" status)"
[ "$(field "$X" status)" = failed ] && [ "$(field "$X" exit_code)" = 4 ] \
  || fail "job that ended during the restart: $(field "$X" status) $(field "$X" exit_code)"
wait_status "$C" succeeded 5
lb logs "$C" | grep -q after || fail "adopted job's log lost its later output"
[ -z "$(ls "$LAUNCHBAY_HOME/status")" ] || fail "status files left behind: $(ls "$LAUNCHBAY_HOME/status")"
K=$(add --lane recover -- sleep 317)
wait_status "$K" running
kill "$DPID"; wait "$DPID" 2>/dev/null || true
start
wait_status "$K" running
lb cancel "$K" >/dev/null
wait_status "$K" canceled 5
ok "restart adopts running jobs, records ones that ended meanwhile, can still cancel them"

# Submit plumbing, without touching a store: no credentials means a clear failure, no network.
unset LAUNCHBAY_ASC_KEY_ID LAUNCHBAY_ASC_ISSUER_ID LAUNCHBAY_ASC_KEY_PATH LAUNCHBAY_PLAY_SERVICE_ACCOUNT
T=$(mktemp -d); touch "$T/App.app" "$T/App.ipa"
out=$(lb submit --path "$T/App.app" 2>&1 || true); grep -q simulator <<<"$out" || fail "submit accepted a simulator .app"
out=$(lb submit --job "$F" 2>&1 || true); grep -q "has no artifact" <<<"$out" || fail "submit --job without artifact"
U=$(lb submit --path "$T/App.ipa" --project "$T" | awk '{print $4}')
wait_status "$U" failed
[ "$(field "$U" lane)" = ios-submit ] || fail "ipa should go to the ios-submit lane"
lb logs "$U" | grep -q LAUNCHBAY_ASC_KEY_ID || fail "missing-credential message"
out=$(lb submit --path "$T/App.ipa" --project "$T" --notes hi --notes-language 'en US' 2>&1 || true)
grep -q "not a language code" <<<"$out" || fail "bad notes language: $out"
N=$(lb submit --path "$T/App.ipa" --project "$T" --notes "Try pairing" --notes-language de-DE --at +1d | awk '{print $4}')
[ "$(lb ls --json | jq -r ".[] | select(.id == $N) | .cmd | index(\"--notes\") as \$i | .[\$i+1] + \"|\" + .[\$i+3]")" = "Try pairing|de-DE" ] \
  || fail "submit notes not passed through"
lb cancel "$N" >/dev/null
rm -rf "$T"
ok "submit routes by extension, rejects simulator builds, explains missing credentials, passes notes"

# /builds validates up front and queues one job per platform lane (these fail fast: not a git repo).
P=$(mktemp -d); echo '{"build":{"production":{}}}' >"$P/eas.json"
out=$(lb build --platform ios --profile nope --project "$P" 2>&1 || true); grep -q 'no profile "nope"' <<<"$out" || fail "bad profile: $out"
out=$(lb build --platform ios --simulator --submit --project "$P" 2>&1 || true); grep -q "simulator" <<<"$out" || fail "simulator submit: $out"
ids=$(lb build --platform all --project "$P" | awk '{print $3}')
for id in $ids; do wait_status "$id" failed; lb logs "$id" | grep -q "git init" || fail "job $id: expected git error"; done
[ "$(for id in $ids; do field "$id" lane; done | tr '\n' ' ')" = "ios android " ] || fail "build lanes"
echo '{"build":{"production":{}},"submit":{"production":{}}}' >"$P/eas.json"
out=$(curl -s -X POST "http://127.0.0.1:$LAUNCHBAY_PORT/builds" -H "authorization: Bearer $(cat "$LAUNCHBAY_HOME/token")" \
  -H 'content-type: application/json' \
  -d "{\"platform\":\"android\",\"project\":\"$P\",\"notes\":\"hi\"}")
grep -q "add --submit" <<<"$out" || fail "notes without submit: $out"
B=$(lb build --platform android --project "$P" --submit --notes "Fixes the TV button" --notes-language fr-FR --at +1d | awk '{print $3}')
[ "$(lb ls --json | jq -r ".[] | select(.id == $B) | .cmd | index(\"--notes\") as \$i | .[\$i+1] + \"|\" + .[\$i+3]")" = "Fixes the TV button|fr-FR" ] \
  || fail "build notes not passed through"
lb cancel "$B" >/dev/null
out=$(curl -s -X POST "http://127.0.0.1:$LAUNCHBAY_PORT/builds" -H "authorization: Bearer $(cat "$LAUNCHBAY_HOME/token")" \
  -H 'content-type: application/json' -d "{\"platform\":\"ios\",\"project\":\"$P\",\"release\":true,\"simulator\":true}")
grep -q "for devices" <<<"$out" || fail "release accepted a simulator build: $out"
RL=$(lb release --platform android --project "$P" --at +1d | awk '{print $3}')
grep -q "release android (production)" <<<"$(lb ls)" || fail "release not described as one"
[ "$(lb ls --json | jq -r ".[] | select(.id == $RL) | .cmd | index(\"--release\") != null")" = true ] || fail "release flag not passed"
lb cancel "$RL" >/dev/null
rm -rf "$P"
ok "builds endpoint validates profiles, queues per-platform jobs, carries upload notes, queues releases"

# --ref: a ref that names no commit is refused at queue time; a real one reaches the job, which
# exports that commit (these jobs then fail fast: the test repo has nothing to build).
P=$(mktemp -d)
g() { git -C "$P" -c user.name=t -c user.email=t@example.com "$@"; }
jobs_at() { lb ls --json | jq "[.[] | select(.cmd | index(\"--git-ref\") as \$i | \$i != null and .[\$i+1] == \"$1\")] | length"; }
g init -q; echo '{"build":{"production":{}}}' >"$P/eas.json"; g add .; g commit -qm one; g tag v1.0.0
out=$(lb build --platform android --project "$P" --ref nope 2>&1 || true)
grep -q "isn't a tag, branch or commit" <<<"$out" || fail "bad --ref accepted: $out"
R=$(lb build --platform android --project "$P" --ref v1.0.0 | awk '{print $3}')
grep -q "build android at v1.0.0" <<<"$(lb ls)" || fail "ls doesn't say which ref"
wait_status "$R" failed 10
grep -q "Exporting v1.0.0" <<<"$(lb logs "$R")" || fail "job didn't export the ref: $(lb logs "$R" | head -5)"
ok "build --ref is validated at queue time and the job builds that commit"

# Tag watches: tags that exist when the watch is made are old releases; one made after it gets a
# build when the daemon polls (at start, then every 5 minutes), once, and other patterns don't.
grep -q "1 existing tags" <<<"$(lb tags watch --project "$P" --platform android)" || fail "watch baseline"
grep -q "v\*" <<<"$(lb tags ls)" || fail "tags ls"
g commit -q --allow-empty -m two; g tag v1.1.0; g tag nightly-1
kill "$DPID"; wait "$DPID" 2>/dev/null || true
start
for _ in $(seq 50); do [ "$(jobs_at v1.1.0)" = 1 ] && break; sleep 0.1; done
[ "$(jobs_at v1.1.0)" = 1 ] || fail "new tag not built: $(grep tags: "$LAUNCHBAY_HOME/daemon.log")"
[ "$(jobs_at nightly-1)" = 0 ] || fail "a tag outside the pattern was built"
[ "$(jobs_at v1.0.0)" = 1 ] || fail "the baseline tag was built again"
kill "$DPID"; wait "$DPID" 2>/dev/null || true
start
sleep 1
[ "$(jobs_at v1.1.0)" = 1 ] || fail "a handled tag was built again after a restart"
# A --release watch queues releases.
grep -q "release" <<<"$(lb tags watch --project "$P" --platform android --release)" || true
grep -q -- "--release" <<<"$(lb tags ls)" || fail "tags ls doesn't show --release"
g commit -q --allow-empty -m three; g tag v1.2.0
kill "$DPID"; wait "$DPID" 2>/dev/null || true
start
for _ in $(seq 50); do [ "$(jobs_at v1.2.0)" = 1 ] && break; sleep 0.1; done
[ "$(lb ls --json | jq -r '[.[] | select(.cmd | index("v1.2.0") != null) | .cmd | index("--release") != null] | .[0]')" = true ] \
  || fail "a --release watch queued a plain build"
lb tags unwatch --project "$P"
[ -z "$(lb tags ls)" ] || fail "unwatch left a watch"
rm -rf "$P"
ok "tag watches build each new matching tag once, not old ones or other patterns; --release watches release"

# /screenshots checks launchbay.json up front.
P=$(mktemp -d)
out=$(lb screenshots --project "$P" 2>&1 || true); grep -q "has no launchbay.json yet" <<<"$out" || fail "screenshots without config: $out"
echo '{"screenshots":{"routes":["/"],"ios":{"phoneScreenshots":"x"}}}' >"$P/launchbay.json"
out=$(lb screenshots --project "$P" 2>&1 || true); grep -q "not a ios screenshot set" <<<"$out" || fail "screenshots bad set: $out"
echo '{"screenshots":{"routes":["/"],"android":{"phoneScreenshots":"x"}}}' >"$P/launchbay.json"
out=$(lb screenshots --platform ios --project "$P" 2>&1 || true); grep -q "no ios screenshot sets" <<<"$out" || fail "screenshots missing platform: $out"
rm -rf "$P"
ok "screenshots endpoint validates launchbay.json"

# /promotes checks up front, then queues on the submit lane (fails fast: no credentials).
P=$(mktemp -d); echo '{"submit":{"production":{}}}' >"$P/eas.json"
out=$(lb promote --platform ios --to beta --project "$P" 2>&1 || true); grep -q "app-store" <<<"$out" || fail "ios --to beta: $out"
out=$(lb promote --platform android --to production --profile nope --project "$P" 2>&1 || true); grep -q 'nope' <<<"$out" || fail "bad promote profile: $out"
(cd "$P" && lb promote --platform android --to production --rollout 0.1) >"$P/out" || fail "promote: $(cat "$P/out")"
X=$(awk '{print $4}' "$P/out")
wait_status "$X" failed
[ "$(field "$X" lane)" = android-submit ] || fail "promote lane"
[ "$(field "$X" cwd)" = "$(cd "$P" && pwd -P)" ] || fail "promote cwd: $(field "$X" cwd)"
rm -rf "$P"
ok "promotes endpoint validates and queues on the submit lane"

# Live updates over WebSocket: `watch` sees every transition, `logs -f` streams while running.
W=$LAUNCHBAY_HOME/watch.jsonl
# The binary itself, not the lb function: backgrounding a function forks a subshell, and killing
# that leaves the real watch process running.
"$BIN" watch --json >"$W" & WPID=$!
sleep 0.5
L=$(add -- sh -c 'echo one; sleep 1.5; printf "two \303\251\n"')
sleep 0.5
out=$(lb logs -f "$L"); code=$?
[ $code = 0 ] || fail "logs -f on a succeeded job exited $code"
grep -q one <<<"$out" && grep -q "two é" <<<"$out" || fail "logs -f output: $out"
lb logs -f "$F" >/dev/null 2>&1 && fail "logs -f on a failed job exited 0"
sleep 0.3; kill $WPID
[ "$(head -1 "$W" | jq -r .type)" = snapshot ] || fail "watch should start with a snapshot"
seen=$(jq -r "select(.type == \"job\" and .job.id == $L) | .job.status" "$W" | tr '\n' ' ')
[ "$seen" = "queued running succeeded " ] || fail "watch saw: $seen"
ok "watch streams transitions; logs -f follows live output and exits with the job"

# Build logs run to megabytes: streaming must deliver every byte, in order.
B=$(add -- sh -c 'head -c 5000000 /dev/urandom | base64')
lb logs -f "$B" >"$LAUNCHBAY_HOME/big.ws" 2>/dev/null || fail "big log job failed"
cmp -s "$LAUNCHBAY_HOME/big.ws" "$LAUNCHBAY_HOME/logs/$B.log" || fail "streamed log differs from log file"
ok "streams a $(wc -c <"$LAUNCHBAY_HOME/big.ws" | tr -d ' ')-byte log intact"

# Prune removes finished jobs' files but keeps their rows, and leaves a running job alone.
P=$(add -- sh -c 'echo pruning; sleep 30')
wait_status "$P" running
mkdir -p "$LAUNCHBAY_HOME/blobs"; echo old >"$LAUNCHBAY_HOME/blobs/unused-old"; echo new >"$LAUNCHBAY_HOME/blobs/unused-new"
touch -t 202001010000 "$LAUNCHBAY_HOME/blobs/unused-old"
lb prune --days 0 --keep 0 | grep -q "removed the files of .* and 1 unused listing images" || fail "prune output"
[ ! -e "$LAUNCHBAY_HOME/blobs/unused-old" ] || fail "old unused listing image survived prune"
[ -e "$LAUNCHBAY_HOME/blobs/unused-new" ] || fail "prune removed a just-imported listing image"
[ ! -e "$LAUNCHBAY_HOME/logs/$B.log" ] || fail "finished job's log survived prune"
[ -e "$LAUNCHBAY_HOME/logs/$P.log" ] || fail "prune removed a running job's log"
lb ls | awk '{print $1}' | grep -qx "$B" || fail "pruned job's row is gone"
lb cancel "$P" >/dev/null
ok "prune removes finished jobs' files and old unused listing images, keeps rows, running jobs and fresh imports"

TOKEN=$(cat "$LAUNCHBAY_HOME/token")
code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$LAUNCHBAY_PORT/jobs?token=$TOKEN")
[ "$code" = 200 ] || fail "?token= auth got $code"
ok "auth accepts ?token= (for WebSocket clients without headers)"

# Bad token is rejected.
code=$(curl -s -o /dev/null -w '%{http_code}' -H 'Authorization: Bearer nope' "http://127.0.0.1:$LAUNCHBAY_PORT/jobs")
[ "$code" = 401 ] || fail "bad token got $code"
ok "auth rejects bad token"

echo "all e2e checks passed"
