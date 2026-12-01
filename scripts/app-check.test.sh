#!/usr/bin/env bash
# Self-test of the pure parts of scripts/app-check.sh: the socket rule and the
# memory statistics. It needs no display and no permission, so it runs in the
# gate (scripts/check.sh quick). Each rule has a case that must pass and a case
# that must be refused.
set -euo pipefail

# shellcheck source=scripts/app-check.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/app-check.sh"

FAILURES=0

expect_empty() { # name text
  if [ -n "$2" ]; then
    echo "FAIL: $1: expected no violation, got: $2"
    FAILURES=$((FAILURES + 1))
  else
    echo "ok: $1"
  fi
}

expect_flagged() { # name text needle
  if echo "$2" | grep -q -- "$3"; then
    echo "ok: $1"
  else
    echo "FAIL: $1: expected a violation containing \"$3\", got: \"$2\""
    FAILURES=$((FAILURES + 1))
  fi
}

expect_equal() { # name expected actual
  if [ "$2" = "$3" ]; then
    echo "ok: $1"
  else
    echo "FAIL: $1: expected \"$2\", got \"$3\""
    FAILURES=$((FAILURES + 1))
  fi
}

lsof_out() { printf '%s\n' "$@"; }

expect_empty "no socket at all" "$(printf '' | socket_violations)"
expect_empty "loopback connection" "$(lsof_out p100 PTCP n127.0.0.1:50000-\>127.0.0.1:8080 | socket_violations)"
expect_empty "loopback listener with a state" "$(lsof_out p100 PTCP 'n127.0.0.1:1234 (LISTEN)' | socket_violations)"
expect_empty "IPv6 loopback" "$(lsof_out p100 PTCP 'n[::1]:50000->[::1]:8080' | socket_violations)"
expect_empty "localhost name" "$(lsof_out p100 PTCP n127.0.0.1:50001-\>localhost:8080 | socket_violations)"

expect_flagged "wildcard listener" "$(lsof_out p100 PTCP 'n*:8080 (LISTEN)' | socket_violations)" '\*:8080'
expect_flagged "wildcard UDP socket" "$(lsof_out p100 PUDP 'n*:*' | socket_violations)" '\*:\*'
expect_flagged "remote address" "$(lsof_out p100 PTCP n127.0.0.1:50000-\>93.184.216.34:443 | socket_violations)" '93.184.216.34'
expect_flagged "remote address on the local side" "$(lsof_out p100 PTCP n10.0.0.5:50000-\>127.0.0.1:8080 | socket_violations)" '10.0.0.5'
expect_flagged "IPv6 remote address" "$(lsof_out p100 PTCP 'n[::1]:50000->[2001:db8::1]:443' | socket_violations)" '2001:db8::1'
expect_flagged "the pid is named" "$(lsof_out p4242 PTCP 'n*:80 (LISTEN)' | socket_violations)" 'pid 4242'

expect_equal "median of five" "5" "$(printf '9\n1\n5\n7\n3\n' | median)"
expect_equal "median of an even count is the lower middle" "2" "$(printf '4\n1\n3\n2\n' | median)"
expect_equal "minimum" "1" "$(printf '9\n1\n5\n' | min_of)"
expect_equal "maximum" "9" "$(printf '9\n1\n5\n' | max_of)"
if printf '' | median >/dev/null 2>&1; then
  echo "FAIL: median of nothing must fail"
  FAILURES=$((FAILURES + 1))
else
  echo "ok: median of nothing fails"
fi

expect_status() { # name expected_status actual_status
  expect_equal "$1" "$2" "$3"
}

status_of() { local rc=0; "$@" >/dev/null 2>&1 || rc=$?; echo "$rc"; }

REAL_BIN="rustc --crate-name interlo_desktop --crate-type bin -C opt-level=3 -C lto=thin -C codegen-units=1 -C strip=symbols"
expect_status "rustc line of the agreed profile" 0 "$(status_of assert_rustc_line "$REAL_BIN" bin)"
expect_status "rustc line with opt-level=1" 1 "$(status_of assert_rustc_line "${REAL_BIN//opt-level=3/opt-level=1}" bin)"
expect_status "rustc line with codegen-units=16" 1 "$(status_of assert_rustc_line "${REAL_BIN//codegen-units=1/codegen-units=16}" bin)"
expect_status "bin line without lto=thin" 1 "$(status_of assert_rustc_line "${REAL_BIN//-C lto=thin/}" bin)"
expect_status "rustc line without a strip flag" 1 "$(status_of assert_rustc_line "${REAL_BIN//-C strip=symbols/}" bin)"
expect_status "rustc line with panic=abort" 1 "$(status_of assert_rustc_line "$REAL_BIN -C panic=abort" bin)"
expect_status "lib line needs no lto=thin" 0 "$(status_of assert_rustc_line "rustc --crate-type lib -C opt-level=3 -C linker-plugin-lto -C codegen-units=1 -C strip=symbols" lib)"

expect_status "window of 1200 by 780 named Interlo" 0 "$(status_of assert_window Interlo 1200 780 1324)"
expect_status "window of 1000 by 700" 1 "$(status_of assert_window Interlo 1000 700 1324)"
expect_status "window named Other" 1 "$(status_of assert_window Other 1200 780 1324)"
expect_status "window found after 61 s" 1 "$(status_of assert_window Interlo 1200 780 61000)"
expect_status "window with an empty title is BLOCKED" 3 "$(status_of assert_window "" 1200 780 1324)"

RSS_DIR="$(mktemp -d "${TMPDIR:-/tmp}/app-check-testXXXXXX")"
printf 'rss_kb=1\nrss_kb=2\nrss_kb=3\nrss_kb=4\nrss_kb=5\n' >"$RSS_DIR/ok.txt"
printf 'rss_kb=1\nrss_kb=2\nrss_kb=3\n' >"$RSS_DIR/short.txt"
expect_status "five memory readings" 0 "$(status_of assert_rss_file "$RSS_DIR/ok.txt")"
expect_status "three memory readings" 1 "$(status_of assert_rss_file "$RSS_DIR/short.txt")"
expect_equal "memory readings are read back" "1 2 3 4 5" "$(rss_values "$RSS_DIR/ok.txt" | tr '\n' ' ' | sed 's/ $//')"
rm -f "$RSS_DIR/ok.txt" "$RSS_DIR/short.txt"
rmdir "$RSS_DIR"

# Boundaries of the window rule: each of the three limits is tested on its own, on both sides.
expect_status "width one point short" 1 "$(status_of assert_window Interlo 1199 780 1324)"
expect_status "height one point short" 1 "$(status_of assert_window Interlo 1200 779 1324)"
expect_status "exactly 60000 ms is within the limit" 0 "$(status_of assert_window Interlo 1200 780 60000)"
expect_status "60001 ms is over the limit" 1 "$(status_of assert_window Interlo 1200 780 60001)"

# Boundary of the memory rule: five readings pass, four do not.
BOUNDARY_DIR="$(mktemp -d "${TMPDIR:-/tmp}/app-check-boundaryXXXXXX")"
printf 'rss_kb=1\nrss_kb=2\nrss_kb=3\nrss_kb=4\n' >"$BOUNDARY_DIR/four.txt"
expect_status "four memory readings" 1 "$(status_of assert_rss_file "$BOUNDARY_DIR/four.txt")"
rm -f "$BOUNDARY_DIR/four.txt"
rmdir "$BOUNDARY_DIR"

# scripts/check.sh: the typing flag belongs to the app mode only, and a bad second word is refused.
CHECK_SH="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check.sh"
expect_status "--typing with quick is refused" 64 "$(APP_CHECK_SELF_TEST=1 status_of bash "$CHECK_SH" quick --typing)"
expect_status "an unknown second word is refused" 64 "$(APP_CHECK_SELF_TEST=1 status_of bash "$CHECK_SH" app --bogus)"
# A control that expects refuse:3 counts exit 3 as right and any other refusal as wrong.
wrong_controls() { # expected rc... -> prints how many controls were wrong
  local expected="$1" rc
  shift
  EVID="$(mktemp -d "${TMPDIR:-/tmp}/app-check-ctlXXXXXX")"
  CONTROL_N=0
  CONTROL_BAD=0
  for rc in "$@"; do control_record "t" "$expected" "$rc" "" >/dev/null; done
  echo "$CONTROL_BAD"
  find "$EVID" -type f -delete
  rmdir "$EVID"
}
expect_equal "refuse:3 with exit 3 is right" "0" "$(wrong_controls refuse:3 3)"
expect_equal "refuse:3 with exit 1 is wrong" "1" "$(wrong_controls refuse:3 1)"
expect_equal "refuse:3 with exit 0 is wrong" "1" "$(wrong_controls refuse:3 0)"
expect_equal "refuse accepts any non-zero exit" "0" "$(wrong_controls refuse 1 3)"
expect_equal "refuse with exit 0 is wrong" "1" "$(wrong_controls refuse 0)"

# The typing check compares in Unicode form NFC.
NFC_DIR="$(mktemp -d "${TMPDIR:-/tmp}/app-check-nfcXXXXXX")"
printf '%s' "Hôm nay mình rảnh, cũng gặp nhau ở quán bạn nhé." >"$NFC_DIR/sentence.txt"
cp "$NFC_DIR/sentence.txt" "$NFC_DIR/same.txt"
printf '%s' "Hôm nay mính rảnh, cũng gặp nhau ở quán bạn nhé." >"$NFC_DIR/wrong-tone.txt"
python3 -I -c 'import sys, unicodedata
text = open(sys.argv[1], encoding="utf-8").read()
open(sys.argv[2], "w", encoding="utf-8").write(unicodedata.normalize("NFD", text))' "$NFC_DIR/sentence.txt" "$NFC_DIR/decomposed.txt"
expect_status "the same text" 0 "$(status_of nfc_diff "$NFC_DIR/same.txt" "$NFC_DIR/sentence.txt")"
expect_status "the same text in decomposed form equals it in NFC" 0 "$(status_of nfc_diff "$NFC_DIR/decomposed.txt" "$NFC_DIR/sentence.txt")"
expect_equal "the decomposed file is a different byte sequence" "differ" "$(cmp -s "$NFC_DIR/decomposed.txt" "$NFC_DIR/sentence.txt" && echo same || echo differ)"
expect_status "a wrong tone" 1 "$(status_of nfc_diff "$NFC_DIR/wrong-tone.txt" "$NFC_DIR/sentence.txt")"
expect_flagged "the diff names the wrong tone" "$(nfc_diff "$NFC_DIR/wrong-tone.txt" "$NFC_DIR/sentence.txt" || true)" 'mính'
rm -f "$NFC_DIR"/*.txt
rmdir "$NFC_DIR"

# A locked screen is detected from the ioreg text.
LOCKED_TEXT='	<key>CGSSessionScreenIsLocked</key>
	<true/>
	<key>kCGSSessionOnConsoleKey</key>
	<true/>'
UNLOCKED_TEXT='	<key>kCGSSessionOnConsoleKey</key>
	<true/>
	<key>kCGSSessionUserIDKey</key>
	<integer>501</integer>'
expect_status "a locked screen is detected" 0 "$(echo "$LOCKED_TEXT" | status_of screen_is_locked)"
expect_status "an unlocked screen is not reported as locked" 1 "$(echo "$UNLOCKED_TEXT" | status_of screen_is_locked)"

# The repository evidence folder holds text only: an image under it is refused.
TXT_DIR="$(mktemp -d "${TMPDIR:-/tmp}/app-check-textXXXXXX")"
mkdir -p "$TXT_DIR/ok" "$TXT_DIR/image" "$TXT_DIR/binary"
printf 'RESULT: Hôm nay\n' >"$TXT_DIR/ok/log.txt"
: >"$TXT_DIR/ok/empty.log"
printf 'RESULT: text\n' >"$TXT_DIR/image/log.txt"
printf '%s' 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==' | base64 -d >"$TXT_DIR/image/shot.png"
printf '\000\001\002\003\377\376' >"$TXT_DIR/binary/data.bin"
expect_status "a folder of text logs" 0 "$(status_of assert_text_only "$TXT_DIR/ok")"
expect_status "a folder with a PNG image" 1 "$(status_of assert_text_only "$TXT_DIR/image")"
expect_status "a folder with a binary file" 1 "$(status_of assert_text_only "$TXT_DIR/binary")"
expect_flagged "the refusal names the image" "$(assert_text_only "$TXT_DIR/image" || true)" 'shot.png'
rm -f "$TXT_DIR"/ok/* "$TXT_DIR"/image/* "$TXT_DIR"/binary/*
rmdir "$TXT_DIR/ok" "$TXT_DIR/image" "$TXT_DIR/binary" "$TXT_DIR"

# ------------------------------------------- the launch under a temporary home folder
# Each case runs in a new shell, with `set -euo pipefail` and the traps of the real script, and
# with stand-ins for every command that would start an app, signal a process or change the
# clipboard. Nothing here starts the app, reads the real home folder or signals another process.
SCRIPT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/app-check.sh"
# Two steps: in bash 3.2 `cd ""` succeeds, so a failed mktemp inside `cd "$(...)"` would make
# the current folder the cases folder, which the end of this test removes.
CASES_MADE="$(mktemp -d "${TMPDIR:-/tmp}/app-check-launchXXXXXX")"
CASES="$(cd "${CASES_MADE:?}" && pwd -P)"
CASE=""
cat >"$CASES/stand-ins.sh" <<'EOF'
OUT="$CASE/out"; EVID="$CASE/evidence"; SHOTS="$CASE/shots"; ROOT="$CASE/checkout"
REAL_HOME="$CASE/real home"; APP="$CASE/Interlo.app"
export TMPDIR="${CASE_TMPDIR:-$CASE/tmp}"
DB_DEADLINE_MS=300; IDLE_SECONDS=1; IDLE_LAUNCHES=1; SHOT_LATE_AFTER_S=0
INPUT_SOURCE=fake_input_source; DRIVE=fake_drive; HELPER=fake_helper
# Notes what the launch passed and what the folder looked like at that moment. FAKE_DB=0: the app
# makes no database. FAKE_ALIVE: how many process readings find the app.
open() {
  local home="" arg
  printf '%s\n' "$@" >>"$CASE/open.args"
  for arg in "$@"; do case "$arg" in HOME=*) home="${arg#HOME=}" ;; esac; done
  if [ -n "$home" ]; then
    echo "$home" >>"$CASE/homes"
    echo "exists=$([ -d "$home" ] && echo 1 || echo 0) entries=$(ls -A "$home" 2>/dev/null | wc -l | tr -d ' ') folders=$(find "$TMPDIR" -maxdepth 1 -name 'interlo-app-check-home.*' | wc -l | tr -d ' ')" >>"$CASE/at-launch"
    if [ "${FAKE_DB:-1}" = 1 ]; then
      mkdir -p "$home/Library/Application Support/Interlo"
      printf 'db' >"$home/Library/Application Support/Interlo/interlo.db"
    fi
  fi
  [ "${FAKE_OPEN_RC:-0}" = 0 ] || return "$FAKE_OPEN_RC"
  echo "${FAKE_ALIVE:-100000}" >"$CASE/alive"
}
app_pids() {
  local n
  [ -f "$CASE/alive" ] || return 0
  n="$(cat "$CASE/alive")"
  [ "$n" -gt 0 ] || return 0
  if [ -f "$CASE/db-after" ]; then
    echo "$(($(cat "$CASE/db-after") - 1))" >"$CASE/db-after"
    if [ "$(cat "$CASE/db-after")" -le 0 ]; then
      rm "$CASE/db-after"
      mkdir -p "$(tail -1 "$CASE/homes")/Library/Application Support/Interlo"
      printf 'db' >"$(tail -1 "$CASE/homes")/Library/Application Support/Interlo/interlo.db"
    fi
  fi
  echo $((n - 1)) >"$CASE/alive"
  echo 4242
}
kill() { rm -f "$CASE/alive"; }
webkit_pids() { :; }
swiftc() { :; }
screencapture() { local last; for last in "$@"; do :; done; printf 'x' >"$last"; }
pbpaste() { cat "$CASE/clipboard" 2>/dev/null || printf 'mine'; }
pbcopy() { echo pbcopy >>"$CASE/changes"; cat >"$CASE/clipboard"; }
fake_input_source() {
  case "$1" in
    list) echo "$TELEX_SOURCE" ;;
    current) cat "$CASE/source" 2>/dev/null || echo orig ;;
    select) echo "$2" >"$CASE/source"; echo "select $2" >>"$CASE/changes" ;;
  esac
}
fake_drive() { [ "$1" = trusted ] && return 0; eval "${FAKE_DRIVE:-return 0}"; }
fake_helper() { printf '7\tInterlo\t1200\t780\n'; }
EOF

new_case() { # name
  CASE="$CASES/$1"
  mkdir -p "$CASE/out" "$CASE/evidence" "$CASE/tmp" "$CASE/real home" "$CASE/checkout"
}

echo "the launch cases run with bash $BASH_VERSION"
# Runs the commands in a new shell of the same bash; INT and HUP are reset first, so that the traps can be set
# even when the gate itself runs with them ignored. Prints the exit status.
case_status() { # commands
  local rc=0
  CASE="$CASE" perl -e '$SIG{INT} = "DEFAULT"; $SIG{HUP} = "DEFAULT"; exec @ARGV' \
    "$BASH" -c 'set -euo pipefail; source "$1"; source "$2"; eval "$3"' case "$SCRIPT" "$CASES/stand-ins.sh" "$1" \
    >"$CASE/log" 2>&1 || rc=$?
  echo "$rc"
}
case_file() { cat "$CASE/$1" 2>/dev/null || true; }
homes_left() { find "$CASE/tmp" -maxdepth 1 -name 'interlo-app-check-home.*' | wc -l | tr -d ' '; }
opened() { [ -f "$CASE/open.args" ] && echo yes || echo no; }
real_data() { echo "$CASE/real home/Library/Application Support/Interlo"; }

# AC-01: the launch passes a new, empty temporary home.
new_case launch
expect_equal "a launch passes" 0 "$(case_status 'pid="$(launch_app)"; echo "pid=$pid" >"$CASE/pid"')"
expect_equal "the pid of the app is returned" "pid=4242" "$(case_file pid)"
expect_flagged "the launch passes --env" "$(case_file open.args)" '^--env$'
expect_flagged "the launch passes a temporary home" "$(case_file open.args)" "^HOME=$CASE/tmp/interlo-app-check-home\."
expect_flagged "the launch is a new instance" "$(case_file open.args)" '^-n$'
expect_equal "the folder exists and is empty at the launch" "exists=1 entries=0 folders=1" "$(case_file at-launch)"

# AC-02, AC-09: two launches use two folders, and the first is gone before the second.
new_case twice
expect_equal "two launches pass" 0 "$(case_status 'a="$(launch_app)"; b="$(launch_app)"')"
expect_equal "two launches use two folders" 2 "$(case_file homes | sort -u | wc -l | tr -d ' ')"
expect_equal "only one temporary home exists at each launch" 2 "$(case_file at-launch | grep -c 'folders=1' || true)"
expect_equal "stop removes the temporary home" 0 "$(case_status 'a="$(launch_app)"; stop_app')"
expect_equal "no temporary home is left after stop" 0 "$(homes_left)"

# AC-03: no folder, no launch.
new_case no-tmp
expect_equal "no launch when the temporary folder cannot be entered" 1 "$(CASE_TMPDIR="$CASE/missing" case_status 'pid="$(launch_app)"')"
expect_equal "the app was not launched (no temporary folder)" no "$(opened)"
expect_flagged "the cause is named (no temporary folder)" "$(case_file log)" 'missing'
new_case no-mktemp
expect_equal "no launch when mktemp fails" 1 "$(case_status 'mktemp() { return 1; }; pid="$(launch_app)"')"
expect_equal "the app was not launched (mktemp)" no "$(opened)"
expect_flagged "the cause is named (mktemp)" "$(case_file log)" 'mktemp'
new_case in-checkout
mkdir -p "$CASE/checkout/tmp"
expect_equal "no launch with a temporary home inside the checkout" 1 "$(CASE_TMPDIR="$CASE/checkout/tmp" case_status 'pid="$(launch_app)"')"
expect_equal "the app was not launched (checkout)" no "$(opened)"
expect_flagged "the cause is named (checkout)" "$(case_file log)" 'inside the checkout'
for protected in Desktop Documents Downloads; do
  new_case "in-$protected"
  mkdir -p "$CASE/real home/$protected/tmp"
  expect_equal "no launch with a temporary home under $protected" 1 "$(CASE_TMPDIR="$CASE/real home/$protected/tmp" case_status 'pid="$(launch_app)"')"
  expect_equal "the app was not launched ($protected)" no "$(opened)"
done

new_case no-marker
mkdir "$CASE/out/launch.home"
expect_equal "no launch when the marker cannot be written" 1 "$(case_status 'pid="$(launch_app)" || exit 1')"
expect_flagged "the cause is named (marker)" "$(case_file log)" 'launch.home'
expect_equal "the app was not launched (marker)" no "$(opened)"
expect_equal "no temporary home stays after a marker failure" 0 "$(homes_left)"

# AC-04: the app does not start.
new_case open-fails
expect_equal "a failed launch command fails" 1 "$(FAKE_OPEN_RC=1 case_status 'pid="$(launch_app)"')"
expect_equal "no temporary home after a failed launch command" 0 "$(homes_left)"
new_case no-process
expect_equal "no process fails" 1 "$(FAKE_ALIVE=0 case_status 'sleep() { :; }; pid="$(launch_app)"')"
expect_equal "no temporary home without a process" 0 "$(homes_left)"
expect_flagged "the missing process is named" "$(case_file log)" 'did not start'

# AC-05: the database appears after the check began to wait; the limit is 10 s.
expect_equal "the database limit is 10 s" 10000 "$DB_DEADLINE_MS"
new_case db-late
echo 4 >"$CASE/db-after"
expect_equal "a database that appears later is accepted" 0 "$(FAKE_DB=0 case_status 'DB_DEADLINE_MS=5000; pid="$(launch_app)"; echo "pid=$pid" >"$CASE/pid"')"
expect_equal "the pid is returned after the wait" "pid=4242" "$(case_file pid)"
expect_equal "the database appeared during the wait" no "$([ -f "$CASE/db-after" ] && echo yes || echo no)"
# The limit itself, on a clock that only the waits move: 100 ms each.
fake_clock='echo 0 >"$CASE/clock"; now_ms() { cat "$CASE/clock"; }; app_pid() { echo 4242; }; DB_DEADLINE_MS=10000
sleep() { echo "$(($(cat "$CASE/clock") + 100))" >"$CASE/clock"; [ "$(cat "$CASE/clock")" != "${DB_AT:-}" ] || { mkdir -p "$CASE/home/$DATA_RELATIVE"; : >"$CASE/home/$DB_RELATIVE"; }; }'
new_case db-at-limit
expect_equal "a database 100 ms before the limit is accepted" 0 "$(DB_AT=9900 case_status "$fake_clock"'; wait_for_database "$CASE/home" 4242')"
new_case db-past-limit
expect_equal "no database is a timeout" 1 "$(case_status "$fake_clock"'; wait_for_database "$CASE/home" 4242')"
expect_equal "the timeout comes at 10 s, not earlier and not later" 10000 "$(case_file clock)"

# AC-06: no database under the temporary home.
new_case no-db
expect_equal "a launch without a database fails" 1 "$(FAKE_DB=0 case_status 'pid="$(launch_app)"')"
expect_flagged "the missing database is named" "$(case_file log)" 'no database appeared under the temporary home'
expect_equal "no temporary home after a launch without a database" 0 "$(homes_left)"
expect_equal "the app is stopped after a launch without a database" no "$([ -f "$CASE/alive" ] && echo yes || echo no)"
new_case no-db-window
expect_equal "the window step fails without a database" 1 "$(FAKE_DB=0 case_status 'step_window')"
expect_flagged "the window step names the database" "$(case_file log)" 'no database appeared'
new_case no-db-idle
expect_equal "the idle step fails without a database" 1 "$(FAKE_DB=0 case_status 'step_idle')"
expect_flagged "the idle step names the database" "$(case_file log)" 'no database appeared'
new_case no-db-attempt
expect_equal "a window attempt returns the failure" 0 "$(FAKE_DB=0 case_status 'rc=0; window_attempt || rc=$?; [ "$rc" -eq 1 ]')"
new_case no-db-idle-launch
expect_equal "an idle launch returns the failure" 0 "$(FAKE_DB=0 case_status 'rc=0; idle_launch 1 || rc=$?; [ "$rc" -eq 1 ]')"

# AC-07: the process ends before the database, window and idle.
new_case ends-window
expect_equal "a window attempt is interrupted when the app ends first" 0 "$(FAKE_DB=0 FAKE_ALIVE=1 case_status 'fake_helper() { :; }; rc=0; window_attempt || rc=$?; [ "$rc" -eq "$EXIT_APP_ENDED" ]')"
new_case ends-idle
expect_equal "an idle launch is interrupted when the app ends first" 0 "$(FAKE_DB=0 FAKE_ALIVE=1 case_status 'rc=0; idle_launch 1 || rc=$?; [ "$rc" -eq "$EXIT_APP_ENDED" ]')"

# AC-10: every way a launch step ends removes the temporary home and keeps its exit status.
launched='record_real_db; begin_launch_step test; pid="$(launch_app)"'
for ending in 'pass:0:true' 'fail:1:fail stop' 'blocked:3:blocked stop' 'set -e:1:false' \
  'SIGINT:130:builtin kill -INT $$; sleep 1' 'SIGTERM:143:builtin kill -TERM $$; sleep 1' 'SIGHUP:129:builtin kill -HUP $$; sleep 1'; do
  name="${ending%%:*}"; rest="${ending#*:}"; want="${rest%%:*}"; command="${rest#*:}"
  new_case "end-${name// /-}"
  expect_equal "a step ending by $name exits $want" "$want" "$(case_status "$launched; $command")"
  expect_equal "no temporary home after $name" 0 "$(homes_left)"
  expect_equal "no app after $name" no "$([ -f "$CASE/alive" ] && echo yes || echo no)"
done

# AC-11: a folder that cannot be removed.
new_case locked
expect_equal "a folder that cannot be removed fails" 1 "$(case_status 'pid="$(launch_app)"; home="$(head -1 "$CASE/homes")"; mkdir "$home/locked"; : >"$home/locked/file"; chmod 500 "$home/locked"; stop_app')"
expect_flagged "the folder is named" "$(case_file log)" "$(case_file homes | head -1)"
new_case locked-step
expect_equal "a step with a folder that cannot be removed exits 1" 1 "$(case_status "$launched; "'home="$(head -1 "$CASE/homes")"; mkdir "$home/locked"; : >"$home/locked/file"; chmod 500 "$home/locked"')"

# AC-12: a left-over folder is removed by the next launch; other folders stay.
new_case leftover
mkdir -p "$CASE/tmp/interlo-app-check-home.old" "$CASE/tmp/interlo-app-check-home.other"
echo "$CASE/tmp/interlo-app-check-home.old" >"$CASE/out/launch.home"
expect_equal "a launch after a left-over folder passes" 0 "$(case_status 'pid="$(launch_app)"')"
expect_equal "the left-over folder is removed" no "$([ -d "$CASE/tmp/interlo-app-check-home.old" ] && echo yes || echo no)"
expect_equal "a folder that the marker does not name stays" yes "$([ -d "$CASE/tmp/interlo-app-check-home.other" ] && echo yes || echo no)"
new_case gone-marker
echo "/nowhere/interlo-app-check-home.gone" >"$CASE/out/launch.home"
expect_equal "a marker of a missing folder is no failure" 0 "$(case_status 'stop_app')"
expect_equal "a marker of a missing folder is cleared" no "$([ -e "$CASE/out/launch.home" ] && echo yes || echo no)"
new_case unreadable-marker
mkdir -p "$CASE/tmp/interlo-app-check-home.kept"
echo "$CASE/tmp/interlo-app-check-home.kept" >"$CASE/out/launch.home"
chmod 000 "$CASE/out/launch.home"
# Under "||", as the callers do it: set -e is off there.
expect_equal "a marker that cannot be read is a failure" 1 "$(case_status 'stop_app || exit 1')"
expect_equal "the unreadable marker stays" yes "$([ -e "$CASE/out/launch.home" ] && echo yes || echo no)"

# AC-13: only a folder of the check is removed.
for foreign in elsewhere link nested other-name; do
  new_case "foreign-$foreign"
  mkdir -p "$CASE/foreign" "$CASE/tmp/nest/interlo-app-check-home.nested" "$CASE/tmp/other-folder"
  : >"$CASE/foreign/keep"
  case "$foreign" in
    elsewhere) target="$CASE/foreign" ;;
    link) target="$CASE/tmp/interlo-app-check-home.link"; ln -s "$CASE/foreign" "$target" ;;
    nested) target="$CASE/tmp/nest/interlo-app-check-home.nested" ;;
    other-name) target="$CASE/tmp/other-folder" ;;
  esac
  echo "$target" >"$CASE/out/launch.home"
  expect_equal "a marker naming a foreign folder ($foreign) is refused" 1 "$(case_status 'stop_app')"
  expect_equal "the foreign folder stays ($foreign)" yes "$([ -e "$target" ] && [ -f "$CASE/foreign/keep" ] && echo yes || echo no)"
  expect_flagged "the marker is named ($foreign)" "$(case_file log)" 'launch.home'
done

# AC-14: the baseline holds metadata only, and "absent" for a path that does not exist.
new_case baseline-absent
expect_equal "a baseline without a data folder" 0 "$(case_status 'record_real_db')"
expect_equal "five absent paths" 5 "$(case_file out/real-db.before | grep -c ': absent$' || true)"
expect_equal "the baseline shows the real home as ~" 0 "$(case_file out/real-db.before | grep -c "$CASE" || true)"
new_case baseline-files
mkdir -p "$(real_data)"
printf 'secret-content' >"$(real_data)/interlo.db"
chmod 000 "$(real_data)/interlo.db"
: >"$CASE/target-file"
ln -s "$CASE/target-file" "$(real_data)/interlo.db-wal"
expect_equal "a baseline of a file without read permission and of a link" 0 "$(case_status 'record_real_db')"
expect_flagged "the database file is described" "$(case_file out/real-db.before)" 'interlo.db: Regular File|14|'
expect_flagged "a link is described with its target" "$(case_file out/real-db.before)" 'interlo.db-wal: Symbolic Link.*target.*Regular File|0|'
expect_equal "no content is in the baseline" 0 "$(case_file out/real-db.before | grep -c 'secret' || true)"
chmod 600 "$(real_data)/interlo.db"

# AC-15: a path that cannot be read is a failure, not "absent".
new_case unreadable
mkdir -p "$(real_data)"
: >"$(real_data)/interlo.db"
chmod 000 "$(real_data)"
expect_equal "an unreadable path fails" 1 "$(case_status 'record_real_db')"
expect_equal "no baseline is written" no "$([ -f "$CASE/out/real-db.before" ] && echo yes || echo no)"
chmod 700 "$(real_data)"

# AC-14: a prereq that is blocked leaves the baseline; a passing prereq writes it.
new_case prereq-blocked
echo "old baseline" >"$CASE/out/real-db.before"
expect_equal "a blocked prereq exits 3" 3 "$(case_status 'cargo() { :; }; security() { :; }; step_prereq')"
expect_equal "a blocked prereq keeps the baseline" "old baseline" "$(case_file out/real-db.before)"
new_case prereq-pass
expect_equal "a passing prereq" 0 "$(case_status 'EVID="$ROOT/target/evidence"; mkdir -p "$ROOT/target"; cargo() { echo cargo; }; rustc() { echo rustc; }; git() { :; }; security() { echo "$IDENTITY"; }; ioreg() { :; }; step_prereq')"
expect_equal "a passing prereq writes the baseline" 5 "$(case_file out/real-db.before | grep -c ': absent$' || true)"

# AC-16, AC-18: the comparison at the end of a launch step.
change='mkdir -p "$REAL_HOME/Library/Application Support/Interlo"; db="$REAL_HOME/Library/Application Support/Interlo/interlo.db"'
new_case db-created
expect_equal "a database created during a step fails it" 1 "$(case_status "$launched; $change; "': >"$db"')"
expect_flagged "the change is named" "$(case_file log)" 'the real database changed'
expect_flagged "the path is named" "$(case_file log)" 'interlo.db: Regular File'
for edit in 'size:printf more >>"$db"' 'time:touch -m -t 202001010000 "$db"'; do
  new_case "db-${edit%%:*}"
  mkdir -p "$(real_data)"
  printf 'x' >"$(real_data)/interlo.db"
  expect_equal "a changed ${edit%%:*} fails the step" 1 "$(case_status "$launched; $change; ${edit#*:}")"
done
new_case db-same
mkdir -p "$(real_data)"
printf 'x' >"$(real_data)/interlo.db"
expect_equal "an unchanged database passes" 0 "$(case_status "$launched")"
new_case db-fail-and-change
expect_equal "a changed database turns a blocked step into a failure" 1 "$(case_status "$launched; $change; "': >"$db"; blocked stop')"
new_case no-baseline
expect_equal "a step without a baseline fails" 1 "$(case_status 'begin_launch_step test; pid="$(launch_app)"')"
expect_flagged "the missing baseline says what to run" "$(case_file log)" 'run the prereq step'

# AC-17: the evidence step compares too.
evidence_files='printf "commit: c\ndate: d\n" >"$EVID/meta.txt"; echo "RESULT: x" >"$EVID/00-bundle.txt"; printf "CONTROL 1: a\n  verdict: b\n" >"$EVID/05-negative-controls.txt"; printf "# t\nlimit\n" >"$EVID/03-limits.txt"'
new_case evidence-same
expect_equal "the evidence step passes with an unchanged database" 0 "$(case_status "record_real_db; $evidence_files; step_evidence")"
expect_flagged "the evidence step records the comparison" "$(case_file evidence/08-isolation.txt)" '^RESULT: evidence: real database paths: unchanged'
new_case evidence-changed
expect_equal "the evidence step fails on a changed database" 1 "$(case_status "record_real_db; $evidence_files; $change; "': >"$db"; step_evidence')"
expect_flagged "the evidence step names the change" "$(case_file log)" 'the real database changed'

# AC-19: the evidence of the isolation, with the real home shown as ~.
new_case isolation-log
mkdir -p "$CASE/real home/tmp"
expect_equal "a step with two launches passes" 0 "$(CASE_TMPDIR="$CASE/real home/tmp" case_status 'record_real_db; begin_launch_step window; a="$(launch_app)"; b="$(launch_app)"')"
expect_equal "one line for each launch" 2 "$(case_file evidence/08-isolation.txt | grep -c '^RESULT: window: temporary home ~/tmp/interlo-app-check-home\..*database appeared (2 bytes); folder removed$' || true)"
expect_equal "one line for the comparison" 1 "$(case_file evidence/08-isolation.txt | grep -c '^RESULT: window: real database paths: unchanged$' || true)"
expect_equal "the real home is not written out" 0 "$(case_file evidence/08-isolation.txt | grep -c "$CASE/real home" || true)"
new_case isolation-ended
expect_equal "an interrupted launch in a passing step" 0 "$(FAKE_DB=0 FAKE_ALIVE=1 case_status 'record_real_db; begin_launch_step idle; pid="$(launch_app)"')"
expect_flagged "the interrupted launch is recorded" "$(case_file evidence/08-isolation.txt)" 'the process ended before the database appeared; folder removed'

# AC-21: the negative controls of the database rules.
new_case controls
expect_equal "the database controls behave as expected" 0 "$(case_status 'CONTROL_N=0; CONTROL_BAD=0; database_controls "$CASE/tmp"; [ "$CONTROL_N" -eq 3 ] && [ "$CONTROL_BAD" -eq 0 ]')"
expect_equal "three controls are recorded" 3 "$(case_file evidence/05-negative-controls.txt | grep -c 'verdict: behaved as expected' || true)"

# AC-08, AC-22: the typing step restores the input source and the clipboard, or leaves them alone.
typing='sleep() { :; }; record_real_db; step_telex'
new_case typing-no-db
expect_equal "typing fails when the launch has no database" 1 "$(FAKE_DB=0 case_status "$typing")"
expect_equal "a failed launch changes nothing" "" "$(case_file changes)"
expect_equal "a failed launch removes the saved clipboard" no "$([ -e "$CASE/out/clipboard.saved" ] && echo yes || echo no)"
expect_equal "a failed launch leaves no temporary home" 0 "$(homes_left)"
new_case typing-ends
expect_equal "typing fails when the app ends before the database" 1 "$(FAKE_DB=0 FAKE_ALIVE=1 case_status "$typing")"
expect_flagged "the ended app is named" "$(case_file log)" 'ended before the typing'
# "set -e": a folder in the place of a file makes an unguarded write fail after the change.
for ending in 'fail:1:return 1' 'blocked:3:return 3' 'set -e:1:mkdir -p "$EVID/07-sentence.txt"; return 0' \
  'SIGTERM:143:builtin kill -TERM $$; return 0' \
  'SIGINT:130:builtin kill -INT $$; return 0' 'SIGHUP:129:builtin kill -HUP $$; return 0'; do
  name="${ending%%:*}"; rest="${ending#*:}"; want="${rest%%:*}"; command="${rest#*:}"
  new_case "typing-$name"
  expect_equal "typing ending by $name exits $want" "$want" "$(FAKE_DRIVE="$command" case_status "$typing")"
  expect_equal "the input source is back after $name" orig "$(case_file source)"
  expect_flagged "the clipboard is written back after $name" "$(case_file changes)" '^pbcopy$'
  expect_equal "the clipboard text is back after $name" mine "$(case_file clipboard)"
  expect_equal "the saved clipboard is removed after $name" no "$([ -e "$CASE/out/clipboard.saved" ] && echo yes || echo no)"
  expect_equal "no temporary home after typing ending by $name" 0 "$(homes_left)"
done

chmod -R u+rwx "$CASES"
rm -rf "$CASES"

if [ "$FAILURES" -ne 0 ]; then
  echo "$FAILURES failed"
  exit 1
fi
echo "all passed"
