#!/usr/bin/env bash
# Self-test of scripts/network-off.sh. It needs no internet and compiles nothing:
# the test starts its own listener on loopback and uses it as the canary target.
# The only connections it makes go to that listener, and a sandboxed one must
# not get through. Needs a Mac with sandbox-exec, like the script itself.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Hooks inherited from the caller must not change a case; each case sets its own.
unset NETWORK_OFF_SANDBOX_EXEC NETWORK_OFF_CANARY
SCRIPT="${NETWORK_OFF_SCRIPT:-$HERE/network-off.sh}"
if [ -n "${NETWORK_OFF_SCRIPT:-}" ]; then
  echo "network-off self-test: testing $SCRIPT, not scripts/network-off.sh" >&2
fi
WORK="$(mktemp -d)"
LISTENER_PID=""
cleanup() {
  [ -z "$LISTENER_PID" ] || kill "$LISTENER_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

# Listener on loopback, free port; it answers every connection and exits after
# 120 seconds at the latest so a crashed test leaves nothing behind.
cat >"$WORK/listener.py" <<'PY'
import socket, sys, time
srv = socket.socket()
srv.bind(("127.0.0.1", 0))
srv.listen(16)
srv.settimeout(1.0)
with open(sys.argv[1], "w") as f:
    f.write(str(srv.getsockname()[1]))
end = time.time() + 120
while time.time() < end:
    try:
        conn, _ = srv.accept()
        conn.close()
    except socket.timeout:
        pass
PY
/usr/bin/python3 "$WORK/listener.py" "$WORK/port" &
LISTENER_PID=$!
for _ in $(seq 1 50); do
  [ -s "$WORK/port" ] && break
  sleep 0.1
done
[ -s "$WORK/port" ] || { echo "FAIL: the loopback listener did not start"; exit 1; }
PORT="$(cat "$WORK/port")"

# A command that connects to the listener and ignores a failed connect.
cat >"$WORK/swallow.py" <<'PY'
import socket, sys
try:
    socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=2).close()
except Exception:
    pass
PY

# Canary: connects to the listener. It succeeds outside the sandbox.
CANARY="/usr/bin/nc -z 127.0.0.1 $PORT"

# Tool stubs.
printf '#!/bin/sh\nexit 1\n' >"$WORK/tool-fails"
# Runs the command without any sandbox, so the canary reaches the listener.
printf '#!/bin/sh\nshift 2\nexec "$@"\n' >"$WORK/tool-no-sandbox"
chmod +x "$WORK/tool-fails" "$WORK/tool-no-sandbox"

FAILURES=0
STATUS=0
OUTPUT=""

run_script() { # [env assignments are set by the caller] args...
  STATUS=0
  OUTPUT="$(bash "$SCRIPT" "$@" 2>&1)" || STATUS=$?
}

expect() { # name status needle
  if [ "$STATUS" = "$2" ] && printf '%s' "$OUTPUT" | grep -q -F -- "$3"; then
    echo "ok: $1"
  else
    echo "FAIL: $1: expected exit $2 and \"$3\", got exit $STATUS and \"$OUTPUT\""
    FAILURES=$((FAILURES + 1))
  fi
}

expect_not_run() { # name status needle marker
  expect "$1" "$2" "$3"
  if [ -e "$4" ]; then
    echo "FAIL: $1: the command ran"
    FAILURES=$((FAILURES + 1))
    rm -f "$4"
  fi
}

# AC-01: a swallowed attempt is killed; the same command alone exits 0.
STATUS=0
/usr/bin/python3 "$WORK/swallow.py" "$PORT" >/dev/null 2>&1 || STATUS=$?
if [ "$STATUS" = 0 ]; then
  echo "ok: the swallowing command exits 0 without the script"
else
  echo "FAIL: the swallowing command exits $STATUS without the script"
  FAILURES=$((FAILURES + 1))
fi
NETWORK_OFF_CANARY="$CANARY" run_script /usr/bin/python3 "$WORK/swallow.py" "$PORT"
expect "AC-01 a swallowed network attempt is killed" 137 "canary ok"

# AC-02: exit codes of a quiet command are kept.
NETWORK_OFF_CANARY="$CANARY" run_script /bin/sh -c 'exit 0'
expect "AC-02 exit 0 is kept" 0 "canary ok"
NETWORK_OFF_CANARY="$CANARY" run_script /bin/sh -c 'exit 3'
expect "AC-02 exit 3 is kept" 3 "canary ok"

# AC-03: the sandbox tool is missing.
MARKER="$WORK/ran-03"
NETWORK_OFF_SANDBOX_EXEC="$WORK/does-not-exist" NETWORK_OFF_CANARY="$CANARY" \
  run_script /usr/bin/touch "$MARKER"
expect_not_run "AC-03 a missing sandbox tool is not run" 2 "NOT RUN, sandbox-exec is missing" "$MARKER"

# AC-04: the sandbox tool cannot run a command.
MARKER="$WORK/ran-04"
NETWORK_OFF_SANDBOX_EXEC="$WORK/tool-fails" NETWORK_OFF_CANARY="$CANARY" \
  run_script /usr/bin/touch "$MARKER"
expect_not_run "AC-04 a sandbox tool that cannot run is not run" 2 \
  "NOT RUN, sandbox-exec cannot run a command" "$MARKER"

# AC-05: the canary reaches the network inside the sandbox.
MARKER="$WORK/ran-05"
NETWORK_OFF_SANDBOX_EXEC="$WORK/tool-no-sandbox" NETWORK_OFF_CANARY="$CANARY" \
  run_script /usr/bin/touch "$MARKER"
expect_not_run "AC-05 a canary that gets through is not run" 2 \
  "NOT RUN, the canary reached the network" "$MARKER"

# AC-06: the canary fails outside the sandbox too.
MARKER="$WORK/ran-06"
NETWORK_OFF_CANARY="/usr/bin/false" run_script /usr/bin/touch "$MARKER"
expect_not_run "AC-06 a canary that fails outside is not run" 2 \
  "NOT RUN, the canary cannot reach the network even without the sandbox" "$MARKER"

# AC-07: no command is a usage error.
run_script
expect "AC-07 no command is a usage error" 64 "usage: scripts/network-off.sh"

# AC-08: the quick gate runs this self-test (the step must stay in run_quick).
CHECK_SH="${NETWORK_OFF_CHECK_SH:-$HERE/check.sh}"
if awk '/^run_quick\(\) \{/,/^\}/' "$CHECK_SH" |
  grep -q -E '^[[:space:]]*run_step "network-off self-test" "" bash scripts/network-off\.test\.sh'; then
  echo "ok: AC-08 the quick gate runs the network-off self-test"
else
  echo "FAIL: AC-08 run_quick in $CHECK_SH has no step that runs scripts/network-off.test.sh"
  FAILURES=$((FAILURES + 1))
fi

if [ "$FAILURES" -gt 0 ]; then
  echo "network-off self-test: $FAILURES failed"
  exit 1
fi
echo "network-off self-test: ok"
