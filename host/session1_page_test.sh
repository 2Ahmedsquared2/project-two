#!/usr/bin/env bash
# Every session1.sh command in the code blocks of the runbook must be one that
# host/session1.sh accepts. Only its argument parser runs: nothing is started.
# Usage: bash host/session1_page_test.sh [PAGE]        (exit 0 = all pass)
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
script="$here/session1.sh"
page="${1:-$here/../docs/bench/SESSION1.md}"
fail=0
ok() { printf 'ok   %s\n' "$1"; }
bad() { printf 'FAIL %s\n' "$1"; fail=1; }

work="$(mktemp -d "${TMPDIR:-/tmp}/s1page.XXXXXX")"
trap 'rm -rf "$work"' EXIT
mkdir "$work/recording" "$work/bin"
# The real run is refused off Linux, so this check would depend on the machine.
printf '#!/bin/sh\necho Linux\n' > "$work/bin/uname"
chmod +x "$work/bin/uname"
# Nothing may be started here, on a host least of all: these only leave a trace.
for n in sudo systemd-run systemctl shutdown; do
  printf '#!/bin/sh\necho "%s $*" >> "%s"\nexit 1\n' "$n" "$work/calls" > "$work/bin/$n"
  chmod +x "$work/bin/$n"
done

# accepts ARGS... : PARSED only when parse_args came back; --help exits 0 without it.
# $0 must not be the script: it runs main when it finds its own name there.
accepts() {
  S1="$script" HOME="$work" PATH="$work/bin:$PATH" bash -c 'source "$S1"; parse_args "$@"; echo PARSED' page-test "$@" 2> "$work/err" | grep -qx PARSED
}

try() { # try COMMAND : COMMAND is a line of the page with its step number filled in
  local line="$1" args
  local -a words=()
  case "$line" in
    "bash <REPO_DIR>/host/session1.sh "* | "sudo -u <NODE_USER> -H bash <REPO_DIR>/host/session1.sh "*) ;;
    "sudo -u <NODE_USER> -H env SESSION1_DIR=<SESSION_DIR> bash <REPO_DIR>/host/session1.sh "*) ;;
    *) bad "not started as 'bash <REPO_DIR>/host/session1.sh ...': $line"; return ;;
  esac
  case "$line" in # else the recording goes to the root disk and not to the temporary volume
    *" SESSION1_DIR=<SESSION_DIR> "*) ;;
    *--i-have-ahmeds-yes*) bad "a real run without SESSION1_DIR: $line"; return ;;
  esac
  args="${line#*/host/session1.sh }"
  args="${args//<RECORDING_DIR>/$work/recording}"
  case "$args" in *"<"*) bad "a placeholder this test does not know: $line"; return ;; esac
  read -r -a words <<< "$args" # split on blanks only: text of the page is never run
  if accepts "${words[@]}"; then ok "accepted: $line"; else bad "refused: $line ($(head -n1 "$work/err"))"; fi
}

found=0
while IFS= read -r line; do
  found=$((found + 1))
  case "$line" in
    *"<N>"*) for n in 1 2 3 4 5 7; do try "${line//<N>/$n}"; done ;;
    *) try "$line" ;;
  esac
done < <(awk '/^ *```/ { code = !code; next } code && /session1\.sh/ { sub(/^ +/, ""); print }' "$page")
if ((found > 0)); then ok "$found commands found on the page"; else bad "no session1.sh command found in $page"; fi
if [ -e "$work/calls" ]; then bad "the script was run, not only read: $(head -n1 "$work/calls")"; else ok "nothing was started"; fi
exit "$fail"
