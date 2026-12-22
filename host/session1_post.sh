#!/usr/bin/env bash
# After session 1, with nobody watching: copy the recording to the bucket, leave the
# node's service enabled but off, schedule the power-off and take the sudo grant away.
# session1.sh runs this at every ending (SESSION OVER, exit 3, 4 and 5), only when
# $SESSION1_DIR/upload.conf exists. Page: docs/bench/SESSION1.md.
#
# session1_post.sh --test-upload   step 1 of session1.sh: check upload.conf and aws,
#   copy one small file to the prefix, and do nothing else. Its record is upload-test.log.
#
# upload.conf holds names only, one key=value a line (no secrets):
#   bucket=<BUCKET>
#   prefix=session1-<UTC>        must start with session1-
#   aws_config=<PATH>            an AWS config file whose profile may write the prefix,
#                                with multipart_chunksize = 64MB (the checksums in post.txt count on it)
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
POWER_OFF_MIN=400  # the timer session1.sh set, from boot: what is not copied by then is cut off, and so are the steps after it
UPLOAD_END_MIN=388 # no copy runs longer than this after boot
SUM_END_MIN=396    # nor the checksum of a copied file: 2 min for the steps after it, and the power-off 2 min later
SMALL_MAX_S=180    # one small file: a network that hangs must not use up the time of the raw archive
CONF="$SESSION_DIR/upload.conf"
POST="$SESSION_DIR/post.txt"
here="$(cd "$(dirname "$0")" && pwd)"
case "$#:${1:-}" in
  0:) ;;
  1:--test-upload) POST="$SESSION_DIR/upload-test.log" ;;
  *) echo "session1_post.sh: takes nothing or --test-upload" >&2; exit 2 ;;
esac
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
  if [ ! -r "$AWS_CFG" ]; then failed "upload.conf: aws_config '$AWS_CFG' cannot be read: nothing is copied"; return 1; fi
  if ! command -v aws > /dev/null; then failed "aws is not on PATH ($PATH): nothing is copied"; return 1; fi
}

up() { # up FILE [MAX_S] : copy one file under the prefix, with the SHA256 checksum; the result, size and checksum go to post.txt
  local f="$1" rc=0 left sum
  if [ ! -s "$f" ]; then failed "upload $(basename "$f"): FAILED, no such file or empty"; return 0; fi
  left="$(left_s "$UPLOAD_END_MIN")"
  if ((left > ${2:-$SMALL_MAX_S})); then left="${2:-$SMALL_MAX_S}"; fi
  if ((left < 1)); then failed "upload $(basename "$f"): FAILED, not started: the power-off is too near"; return 0; fi
  # INT, not TERM: aws then ends its multipart upload instead of leaving it unfinished in the bucket.
  AWS_CONFIG_FILE="$AWS_CFG" AWS_PROFILE="$PROFILE" timeout -k 20 -s INT "$left" aws s3 cp "$f" "s3://$BUCKET/$PREFIX/$(basename "$f")" --checksum-algorithm SHA256 --only-show-errors || rc=$?
  if ((rc != 0)); then failed "upload $(basename "$f"): FAILED (exit $rc; 124 or 137 = stopped after $left s)"; return 0; fi
  left="$(left_s "$SUM_END_MIN")"
  if ((left < 1)) || ! sum="$(timeout -k 5 "$left" python3 -I "$here/session1_input.py" s3sum "$f")"; then
    sum="$(($(wc -c < "$f"))) bytes, checksum NOT computed: compare a download with SHA256SUMS"
  fi
  record "upload $(basename "$f"): ok, $sum"
}

uptime_min() { echo $(($(cut -d. -f1 "$PROC/uptime") / 60)); }
left_s() { # left_s MIN : seconds until MIN minutes after boot; an hour when the machine is up past the 400: then no such timer stands
  local up_s
  up_s="$(cut -d. -f1 "$PROC/uptime")"
  if ((up_s >= POWER_OFF_MIN * 60)); then echo 3600; else echo $(($1 * 60 - up_s)); fi
}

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
    up "$f" $((UPLOAD_END_MIN * 60))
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
if [ "${1:-}" = --test-upload ]; then
  if ! conf_ok; then exit 1; fi
  if ! grep -Eq '^[[:space:]]*multipart_chunksize[[:space:]]*=[[:space:]]*64MB[[:space:]]*$' "$AWS_CFG"; then
    record "WARNING: no 'multipart_chunksize = 64MB' in $AWS_CFG: the checksum of a large file in post.txt will not be the one S3 shows"
  fi
  record "test upload before the session" > "$SESSION_DIR/upload-test.txt"
  up "$SESSION_DIR/upload-test.txt"
  exit "$FAILED"
fi
record "post-session start; up $(uptime_min) min"
upload_all
enable_visor
schedule_shutdown
remove_grant
UPLOAD_END_MIN="$POWER_OFF_MIN" # nothing comes after this copy
if ((CONF_OK == 1)); then up "$POST" 60; fi # the done marker, last; the power-off is 2 min away and one small file is quick
exit "$FAILED"
