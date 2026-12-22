#!/usr/bin/env bash
# After session 1, with nobody watching: copy the recording to the bucket, leave the
# node's service enabled but off, schedule the power-off and take the sudo grant away.
# session1.sh runs this at every ending (SESSION OVER, exit 3, 4 and 5), only when
# $SESSION1_DIR/upload.conf exists. Page: docs/bench/SESSION1.md.
#
# upload.conf holds names only, one key=value a line (no secrets):
#   bucket=<BUCKET>
#   prefix=session1-<UTC>        must start with session1-
#   aws_config=<PATH>            an AWS config file whose profile may write the prefix
#   profile=up                   optional, default up
#
# Every step writes its result to post.txt and a failure does not stop the next one:
# the power-off and the removal of the grant run even when every upload failed.
# post.txt is copied last, as the done marker, so it holds everything but its own copy.
# Exit 0 when every step worked, 1 when one did not, 2 when there is no usable upload.conf.
set -uo pipefail

SESSION_DIR="${SESSION1_DIR:-$HOME/session1}"
PROC="${SESSION1_PROC:-/proc}"
SUDOERS="${SESSION1_SUDOERS:-/etc/sudoers.d/90-session1}"
RAW_MAX_BYTES=50000000000 # a raw archive of this size or more stays on the disk
RAW_MAX_UP_MIN=375        # and so does one when the machine has been up this long (the power-off is at 400)
SHUTDOWN_IN_MIN=2
CONF="$SESSION_DIR/upload.conf"
POST="$SESSION_DIR/post.txt"
FAILED=0
CONF_OK=0 # 1 once upload.conf has passed the checks

record() { printf '%s %s\n' "$(date -u +%FT%TZ)" "$*" | tee -a "$POST"; }
failed() { FAILED=1; record "$*"; }
conf() { sed -n "s/^$1=//p" "$CONF" | tail -n1; } # one value of upload.conf, read as text and never run

if [ ! -s "$CONF" ]; then echo "session1_post.sh: no upload.conf in $SESSION_DIR: nothing is copied and nothing is changed" >&2; exit 2; fi
BUCKET="$(conf bucket)"
PREFIX="$(conf prefix)"
AWS_CFG="$(conf aws_config)"
PROFILE="$(conf profile)"; PROFILE="${PROFILE:-up}"

conf_ok() { # the three names are well formed; the prefix has to be one of this session's
  case "$PREFIX" in
    session1-*) ;;
    *) failed "upload.conf: prefix '$PREFIX' does not start with session1-: nothing is copied"; return 1 ;;
  esac
  if ! grep -Eq '^[A-Za-z0-9._/-]+$' <<< "$PREFIX" || grep -q '\.\.' <<< "$PREFIX"; then
    failed "upload.conf: prefix '$PREFIX' has characters it should not: nothing is copied"; return 1
  fi
  if ! grep -Eq '^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$' <<< "$BUCKET"; then failed "upload.conf: bucket '$BUCKET' is not a bucket name: nothing is copied"; return 1; fi
  if [ -z "$AWS_CFG" ]; then failed "upload.conf: no aws_config: nothing is copied"; return 1; fi
}

up() { # up FILE : copy one file under the prefix, with the SHA256 checksum; the result goes to post.txt
  local f="$1" rc=0
  if [ ! -s "$f" ]; then failed "upload $(basename "$f"): FAILED, no such file or empty"; return 0; fi
  AWS_CONFIG_FILE="$AWS_CFG" AWS_PROFILE="$PROFILE" aws s3 cp "$f" "s3://$BUCKET/$PREFIX/$(basename "$f")" --checksum-algorithm SHA256 --only-show-errors || rc=$?
  if ((rc == 0)); then record "upload $(basename "$f"): ok"; else failed "upload $(basename "$f"): FAILED (exit $rc)"; fi
}

uptime_min() { echo $(($(cut -d. -f1 "$PROC/uptime") / 60)); }

upload_all() {
  local out="$SESSION_DIR/out" f size
  if conf_ok; then CONF_OK=1; else return 0; fi
  up "$out/SHA256SUMS"
  up "$out/records.tgz"
  up "$SESSION_DIR/STATUS.txt"
  up "$SESSION_DIR/RECORDING.txt"
  up "$SESSION_DIR/pack.txt"
  for f in "$out"/session1-*.tar.*; do
    case "$f" in *'*'* | *.part) continue ;; esac
    size="$(wc -c < "$f")"
    if ((size >= RAW_MAX_BYTES)); then record "raw archive $(basename "$f"): skipped, $size bytes is not under 50 GB; it stays on the disk"; continue; fi
    if (($(uptime_min) >= RAW_MAX_UP_MIN)); then record "raw archive $(basename "$f"): skipped, the machine has been up $(uptime_min) min, not under ${RAW_MAX_UP_MIN} min; it stays on the disk"; continue; fi
    up "$f"
  done
}

# Each of these runs whatever the uploads did. No sudo grant is needed after the removal.
enable_visor() {
  if sudo -n systemctl enable hl-visor.service > /dev/null 2>&1; then record "hl-visor.service enable: ok (left inactive)"
  else failed "hl-visor.service enable: FAILED"; fi
}
schedule_shutdown() {
  if sudo -n shutdown -h "+$SHUTDOWN_IN_MIN" > /dev/null 2>&1; then record "shutdown -h +$SHUTDOWN_IN_MIN: scheduled"
  else failed "shutdown -h +$SHUTDOWN_IN_MIN: FAILED, the earlier power-off timer stands"; fi
}
remove_grant() {
  if sudo -n rm -f "$SUDOERS" > /dev/null 2>&1; then record "sudoers grant removal: ok"; else failed "sudoers grant removal: FAILED"; fi
  if sudo -n true > /dev/null 2>&1; then failed "sudo -n true: FAILED, it still works: the node user still has root"
  else record "sudo -n true: refused, the grant is gone"; fi
}

mkdir -p "$SESSION_DIR"
record "post-session start; up $(uptime_min) min"
upload_all
enable_visor
schedule_shutdown
remove_grant
if ((CONF_OK == 1)); then up "$POST"; fi # the done marker, last; the power-off is 2 min away and one small file is quick
exit "$FAILED"
