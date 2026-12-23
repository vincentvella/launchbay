#!/usr/bin/env bash
# End-to-end check of runner mode: a local queue (wrangler dev) and two Launchbay daemons as two
# Macs. They join (setup token, then a code approved from the first), report what they can
# build, and take shared jobs from a pushed commit; a stand-in command replaces the build, so no
# toolchain is needed. Checks: each Mac takes a job, the log reaches the queue, a pinned job waits
# for its Mac, a job no Mac can build stays queued, and cancel reaches the building Mac.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -q
BIN=$PWD/target/debug/launchbay
T=$(mktemp -d)
QPORT=$((20000 + RANDOM % 20000))
Q=http://127.0.0.1:$QPORT
cleanup() {
  local rc=$?
  kill $(jobs -p) 2>/dev/null || true
  pkill -f "wrangler dev --port $QPORT" 2>/dev/null || true
  rm -rf "$T"
  exit $rc
}
trap cleanup EXIT
fail() { echo "FAIL: $*"; for h in a b; do echo "--- daemon $h"; tail -20 "$T/$h/daemon.log" || true; done; exit 1; }
ok() { echo "ok - $*"; }

# The queue.
(cd queue && bun install --frozen-lockfile >/dev/null && bunx wrangler dev --port "$QPORT" --persist-to "$T/wrangler-state" --var SETUP_TOKEN:e2e-setup \
  >"$T/wrangler.log" 2>&1 &)
for _ in $(seq 120); do curl -s "$Q/v1/" >/dev/null 2>&1 && break; sleep 0.5; done
curl -s "$Q/v1/" >/dev/null || { cat "$T/wrangler.log"; fail "wrangler dev did not start"; }

# An app: a repo with an origin both Macs can fetch from, one checkout each.
git init -q --bare -b main "$T/origin.git"
git init -q --bare -b main "$T/other.git"
git clone -q "$T/origin.git" "$T/src" 2>/dev/null
# An app.json, so it reads as an app: the queue only learns folders that are apps.
(cd "$T/src" && echo '{"expo":{"name":"e2e"}}' >app.json && git add app.json \
  && git -c user.name=t -c user.email=t@example.com commit -q -m one && git push -q origin HEAD:main)
git clone -q "$T/origin.git" "$T/app-a"
# mac-b's checkout sits where `runner setup` looks: a Workspace folder in its home.
mkdir -p "$T/user-b/Workspace" && git clone -q "$T/origin.git" "$T/user-b/Workspace/app-b"
# A second app no Mac builds.
git clone -q "$T/other.git" "$T/other" 2>/dev/null
(cd "$T/other" && git -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m one && git push -q origin HEAD:main)

# Two Macs. The stand-in build waits on a gate file, so a test can hold a job running.
touch "$T/gate"
# It ends with a burst far bigger than one log piece (as xcodebuild does), so "built", its last line,
# reaches the queue only if a finished job's log is sent to its end.
export LAUNCHBAY_TEST_SHARED_BUILD="echo building; for i in \$(seq 300); do [ -f '$T/gate' ] && break; sleep 0.1; done; yes 0123456789012345678901234567890123456789 | head -n 30000; echo built"
export ANDROID_HOME=$T/sdk LAUNCHBAY_ANDROID_KEYSTORE=$T/upload.jks
mkdir -p "$ANDROID_HOME"; touch "$LAUNCHBAY_ANDROID_KEYSTORE"
# Plain variables, not an associative array: macOS still ships bash 3.2.
PORT_a=$((QPORT + 1)) PORT_b=$((QPORT + 2))
port() { eval "echo \$PORT_$1"; }
lb() { local h=$1; shift; LAUNCHBAY_HOME=$T/$h LAUNCHBAY_PORT=$(port "$h") "$BIN" "$@"; }

lb a runner join "$Q" --name mac-a --setup-token e2e-setup >/dev/null
(cd "$T/app-a" && lb a runner app add >/dev/null)
# mac-b sets itself up in one command: join, then find its checkout of the app mac-a builds.
HOME=$T/user-b lb b runner setup "$Q" --name mac-b 2>"$T/join-b.log" >"$T/setup-b.log" &
SETUP=$!
for _ in $(seq 50); do grep -q "runner approve" "$T/join-b.log" 2>/dev/null && break; sleep 0.1; done
CODE=$(grep -oE "approve [A-Z0-9]{4}-[A-Z0-9]{4}" "$T/join-b.log" | awk '{print $2}')
# What the app's banner shows: the waiting Mac and its code.
curl -s -H "authorization: Bearer $(jq -r .token "$T/a/queue.json")" "$Q/v1/joins" | jq -e --arg c "$CODE" '.[] | select(.name == "mac-b" and .code == $c)' >/dev/null \
  || fail "mac-b isn't listed as waiting with its code"
# mac-a's signing keys for the app, sent with the approval, encrypted for mac-b alone.
mkdir -p "$T/app-a/credentials"
head -c 2048 /dev/urandom >"$T/app-a/credentials/upload.jks"
printf '{"android":{"keystore":{"keystorePath":"credentials/upload.jks","keystorePassword":"p","keyAlias":"a","keyPassword":"p"}}}' >"$T/app-a/credentials.json"
lb a runner approve "$CODE" --send "$T/app-a" | grep -q "sent .*keys, encrypted for it" || fail "approve --send didn't send"
wait $SETUP || { cat "$T/setup-b.log"; fail "mac-b's setup failed"; }
grep -q "found .*/user-b/Workspace/app-b" "$T/setup-b.log" || { cat "$T/setup-b.log"; fail "setup didn't find mac-b's checkout"; }
# Found, but only suggested: the queue's list isn't trusted to add apps.
grep -q "runner app add" "$T/setup-b.log" || { cat "$T/setup-b.log"; fail "setup adopted a suggested app"; }
ok "the first Mac joins with the setup token; the second sets itself up in one command, found its checkout, and was approved by its code"

for h in a b; do
  # mac-b's own home, so the checkouts it looks in (and any it clones) are the test's, not yours.
  user=$HOME; [ $h = b ] && user=$T/user-b
  HOME=$user LAUNCHBAY_HOME=$T/$h LAUNCHBAY_PORT=$(port "$h") "$BIN" daemon --no-notify --limit android=1 >>"$T/$h/daemon.log" 2>&1 &
done
for _ in $(seq 100); do
  [ "$(lb a runners --json | jq '[.[] | select(.caps | length > 0)] | length')" = 2 ] && break
  sleep 0.2
done
APP=$(lb a runner app ls | awk '{print $1}')
[ "$(lb a runners --json | jq --arg c "app:$APP:android" '[.[] | select(.caps | index($c))] | length')" = 2 ] \
  || fail "caps: $(lb a runners --json)"
ok "each Mac reports what it can build ($APP on Android)"

# The keys reach mac-b's own checkout, and only there.
for _ in $(seq 100); do [ -f "$T/user-b/Workspace/app-b/credentials/upload.jks" ] && break; sleep 0.2; done
cmp -s "$T/app-a/credentials/upload.jks" "$T/user-b/Workspace/app-b/credentials/upload.jks" \
  || fail "the keystore didn't arrive on mac-b: $(tail -5 "$T/b/daemon.log")"
mode() { if [ "$(uname)" = Darwin ]; then stat -f %Lp "$1"; else stat -c %a "$1"; fi; }
[ "$(mode "$T/user-b/Workspace/app-b/credentials/upload.jks")" = 600 ] \
  || fail "the keystore arrived readable by others"
ok "keys sent at approval arrive on the new Mac, encrypted in transit, 0600 on disk"

# The queue's app list is a suggestion: any Mac on it can add to it, so mac-b doesn't take up an
# app it wasn't given, even with a checkout of it right there.
git clone -q "$T/other.git" "$T/user-b/Workspace/stray"
STRAY=$(cd "$T/user-b/Workspace/stray" && lb b runner app ls >/dev/null; git -C . remote get-url origin)
curl -s -X PUT -H "authorization: Bearer $(jq -r .token "$T/a/queue.json")" -H 'content-type: application/json' \
  "$Q/v1/apps" -d "{\"keys\":[\"$(echo "$STRAY" | tr 'A-Z' 'a-z' | sed 's/\.git$//')\"]}" >/dev/null
R=$(curl -s -H "authorization: Bearer $(cat "$T/b/token")" "http://127.0.0.1:$(port b)/runner/readiness")
echo "$R" | jq -e '.missing[] | select(.path != null and (.path | endswith("/stray")))' >/dev/null || fail "the stray app isn't suggested: $R"
lb b runner app ls | grep -q stray && fail "mac-b took up an app it was only suggested"
ok "an app only listed on the queue is suggested, not taken up"

# Asked from another Mac to update now, mac-b hears it at its next capabilities report. Not
# running from the Runner app, it says so rather than installing anything.
lb a runner update mac-b | grep -q "asked mac-b to update" || fail "runner update didn't ask"
for _ in $(seq 100); do grep -q "asked to update" "$T/b/daemon.log" && break; sleep 0.3; done
grep -q "asked to update" "$T/b/daemon.log" || fail "mac-b never heard it was asked to update"
ok "a Mac asked to update hears it at its next report"

# Two jobs, two Macs: each takes one. The gate is closed so the first holds its Mac's one slot.
rm "$T/gate"
J1=$(cd "$T/app-a" && lb a build --platform android --ref main | awk '{print $4}')
J2=$(cd "$T/app-a" && lb a build --platform android --ref main | awk '{print $4}')
status() { lb a queue ls --json | jq -r ".[] | select(.id == $1) | .$2"; }
wait_for() { # id field value
  for _ in $(seq 150); do [ "$(status "$1" "$2")" = "$3" ] && return; sleep 0.2; done
  fail "shared job $1: $2 is $(status "$1" "$2"), expected $3"
}
wait_for "$J1" status running
wait_for "$J2" status running
[ "$(status "$J1" runner)" != "$(status "$J2" runner)" ] || fail "both jobs ran on $(status "$J1" runner)"
touch "$T/gate"
wait_for "$J1" status succeeded
wait_for "$J2" status succeeded
lb a queue logs "$J1" | grep -q "^built$" || fail "the log didn't reach the queue: $(lb a queue logs "$J1")"
ok "two jobs ran on two Macs at once, and their logs reached the queue"

# Pinned: waits for its Mac.
P=$(cd "$T/app-a" && lb a build --platform android --ref main --on mac-b | awk '{print $4}')
wait_for "$P" status succeeded
[ "$(status "$P" runner)" = mac-b ] || fail "pinned job ran on $(status "$P" runner)"
ok "a job pinned to a Mac runs there"

# No Mac builds that app: the job stays queued.
I=$(cd "$T/other" && lb a build --platform android --ref main | awk '{print $4}')
sleep 2
[ "$(status "$I" status)" = queued ] || fail "an iOS job no Mac can build was taken"
lb a queue cancel "$I" >/dev/null
ok "a job no Mac can build stays queued"

# Cancel a running job: the queue tells its Mac, which stops it.
rm "$T/gate"
C=$(cd "$T/app-a" && lb a build --platform android --ref main | awk '{print $4}')
wait_for "$C" status running
lb a queue cancel "$C" >/dev/null
wait_for "$C" status canceled
ok "cancel reaches the Mac that's building"

# A commit that isn't pushed is refused before it reaches the queue.
(cd "$T/app-a" && git -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m local)
out=$(cd "$T/app-a" && lb a build --platform android --ref HEAD 2>&1 || true)
grep -q "push it first" <<<"$out" || fail "unpushed commit: $out"
ok "an unpushed commit is refused"

echo "all runner checks passed"
