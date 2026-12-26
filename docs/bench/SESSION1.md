# Host session 1: runbook

One paid session of about 6 hours on a rented Linux machine. It records the
native `hl-node` while it follows the chain, and does nothing else. Script:
`host/session1.sh`. Method: [METHOD.md](METHOD.md), section B1.

It needs Ahmed's yes. The script runs no AWS command: it prints what the `aws`
agent must do as `MANUAL (aws agent)`. Words in `<...>` are placeholders; the
real values never go into this repo. `<NODE_USER>` is the Linux user whose home,
`<NODE_HOME>`, holds `hl-visor`. `<REPO_DIR>` is this repo on the machine.
`<SESSION_DIR>` is `<NODE_HOME>/hl/session1`, on the temporary volume; the text
calls it `session1/`.

## What the session gives, and what it does not

It gives a recording: native's own data at the tip, with its time for each block,
two whole books 20,100 blocks apart, and a list of what is there and what is
missing.

It does not give:

- **A speed comparison with native.** That needs both sides on one machine, one
  after the other ([METHOD.md](METHOD.md)). Our engine does not run in this
  session, so the comparison is not part of it. A replay of the recording on
  another machine is no comparison either, whatever times it prints.
- **A replay.** That is its own command, later, on any machine (below).
- A full check of the engine. Our counting stops at the first block we do not
  reproduce, and on the two recorded files of 2026-12-13 (10,000 blocks each) no
  block is free of something the engine did not model then: orders placed for a
  sub-account, reduce-only orders, margin and balance refusals, other action types.

## Before the yes

What the script expects from the aws side, and how the script checks it.

| Expected | Checked by the script |
|---|---|
| The price per hour is read again and told to Ahmed | not checked by the script |
| Termination protection is on | not checked by the script |
| The shutdown behaviour of `<INSTANCE>` reads `stop`, not `terminate`: the timer powers off from inside, and `terminate` would delete the disk | not checked by the script; step 1 prints the reminder |
| Nobody outside reaches port 3001 of `<SG>`; 4001 and 4002 are let in. Read the rule, write it down, change nothing. Report it if it differs | the script does not test the port. It refuses to start native without `--port-3001-closed`, which is the operator's word |
| After boot, `--preflight` prints `a power-off is scheduled 240 min after boot` | preflight fails without a scheduled power-off |
| An upload role is on the machine. It may write `session1-*` keys of `<BUCKET>` | step 1 copies a small test file there and refuses when that fails |
| The `aws` command is on the `PATH` of `<NODE_USER>` | step 1, before the test file |
| `host/p2-s1-sudoers-rm.service` is installed in `/etc/systemd/system`, enabled, and the machine was rebooted once after that. It removes the temporary sudo grant at every boot | preflight: the installed file equals the committed one byte for byte, `systemctl is-enabled` says enabled, and `/run/p2-s1-sudoers-rm.done` exists (`/run` is empty after every boot, so the unit ran at this boot). `systemd-analyze verify` runs when the tool is there; when it complains about other units only, that is a warning |
| `$SESSION1_DIR/upload.conf` holds `bucket=`, `prefix=session1-<UTC>`, `aws_config=<PATH>` and optionally `profile=` (default `up`): names only, no secret. The AWS config file has `multipart_chunksize = 64MB` under `s3 =` | step 1 of the real run, not `--preflight`. A missing or wrong file exits 2; another part size is a warning |
| The session is driven with `aws ssm send-command`. The `session-manager-plugin` is not installed on the Mac | not checked by the script |
| The Mac has 10 GB free | not checked by the script; step 1 prints the reminder |
| The code is at the exact commit (end of this page). The repo is public, so no credential is needed | step 1 writes `git rev-parse HEAD` to `steps.log`. It does not compare it |
| The script runs as `<NODE_USER>`, not as root | preflight looks for `hl-visor`, `visor.json`, `override_gossip_config.json` and `hl/` in the home of the user it runs as |
| `hl-visor.asc` is next to `hl-visor`, and the key of `pub_key.asc` is imported by `<NODE_USER>` (the Install section of `docs/NODE_SETUP.md`) | preflight runs `gpg --verify hl-visor.asc hl-visor` and wants a `VALIDSIG` line with the vendor key's fingerprint (step 3 of "Start"); a missing file, a missing key, a bad signature or a good one of another key exits 2 and names what is missing. Step 2 checks it again right before native starts; a failure there exits 2 too, native is not started and nothing is recorded. Not checked again before the restart in step 5 |
| `<NODE_USER>` may use `sudo` without a password, by the file `/etc/sudoers.d/90-session1` and by no other: both removals know only that name | `--detach` and the power-off timer need it; without it nothing starts. The name is not checked by the script |
| `systemd-run` and python3 3.9 or later are there | preflight |
| A new, empty temporary volume of 800 GB is mounted over `<NODE_HOME>/hl` ("The temporary volume") and its price is told to Ahmed | preflight wants 250 GB free on the disk that holds `<NODE_HOME>/hl`. It does not check that this is the volume |
| The volume and the machine's link to it both give at least 1,000 MB/s ("How fast the disk must be") | not checked by the script: read it back before the start |
| The clock is synchronized and at most 0.5 s off | preflight |
| No native runs, and `hl-visor.service` is stopped and disabled (step 2 of "Start") | preflight, and again before native starts: exit 2 when `hl-visor` or `hl-node` runs or the service is active or enabled |

No `cargo` and no build: the session runs none of our tools.

### How fast the disk must be

At least **1,000 MB/s**. This is an estimate, not a measurement on the machine. The
sizes per block come from native files of 2026-11-24, the one for the statuses from
folder sizes on an older disk. A quieter day gives less.

| Data | Per block | Blocks | Total |
|---|---|---|---|
| `replica_cmds` | 0.728 MB | 137,000 | 100 GB |
| diffs | 0.160 MB | 137,000 | 22 GB |
| order statuses, flag set A only | about 0.45 MB | about 113,000 | 51 GB |
| all that the check reads | | | 173 GB |
| states | 2.04 GB each | about 11 | 22 GB |
| all that the pack reads | | | 195 GB |

137,000 blocks is the stretch from the state the window starts from to the end of
step 5, at about 0.07 seconds a block.

- **The check** has 300 seconds: 173 GB / 300 s = 577 MB/s.
- **The pack** has what is left of the 30 minutes: 1,800 s, less at most 300 to stop
  native, 300 for the check and 300 kept for the small records, is 900 s. The archive
  is then unpacked twice to read it back. At about 1 GB/s of unpacked data (measured
  on a Mac, not on the machine) that is 2 x 195 = 390 s, so 510 s are left:
  195 GB / 510 s = 382 MB/s to read, and the archive is written in the same time.
- So about 600 MB/s is the least that can work, and 1,000 MB/s leaves a margin of
  1.7 over the check. Whether the processor keeps up was not measured.
- At 125 MB/s, what a gp3 volume has when nothing else is asked for, the check alone
  would take 173 GB / 125 MB/s = 23 minutes. It would end as `NOT CHECKED`, then
  `PACK FAILED`, with nothing raw uploaded and the machine to be paid for again.

A gp3 volume gives 0.25 MB/s per IOPS, so ask for at least 4,000 IOPS with it.
Read both limits back, the volume's and the machine's; the lower one counts:

```
aws ec2 describe-volumes --volume-ids <VOLUME> --region <REGION> --query 'Volumes[].[VolumeType,Size,Iops,Throughput]'
aws ec2 describe-instance-types --instance-types <INSTANCE_TYPE> --region <REGION> --query 'InstanceTypes[].EbsInfo.EbsOptimizedInfo.[BaselineThroughputInMBps,MaximumThroughputInMBps]'
```

Set termination protection and the shutdown behaviour before the start:

```
aws ec2 modify-instance-attribute --instance-id <INSTANCE> --disable-api-termination --region <REGION>
aws ec2 modify-instance-attribute --instance-id <INSTANCE> --instance-initiated-shutdown-behavior stop --region <REGION>
aws ec2 describe-instance-attribute --instance-id <INSTANCE> --attribute instanceInitiatedShutdownBehavior --region <REGION>
```

## Start

The clock that counts is the machine's uptime: it is billed from boot. The
machine sets itself to power off 240 minutes after each boot. The script's first
action moves that to 400 minutes after boot. It refuses to start if it cannot.

1. Start the machine:

   ```
   aws ec2 start-instances --instance-ids <INSTANCE> --region <REGION>
   ```

2. Run every command below on the machine in this form. `send-command` runs as
   root, so each command names the user. Output over 24,000 characters is cut.

   Save one block of this page, with its placeholders filled in, as `<BLOCK_FILE>`.
   Use an editor, not `echo`: a shell would change the quotes. The first command
   makes the parameters file `<FILE>` from it. Never type a command into
   `--parameters` itself, because the quotes in it break that form:

   ```
   python3 -c 'import json,sys; print(json.dumps({"commands": open(sys.argv[1]).read().splitlines(), "executionTimeout": ["3600"]}))' <BLOCK_FILE> > <FILE>
   aws ssm send-command --instance-ids <INSTANCE> --region <REGION> --document-name AWS-RunShellScript --parameters file://<FILE>
   aws ssm get-command-invocation --command-id <COMMAND_ID> --instance-id <INSTANCE> --region <REGION>
   ```

   The lines of a block run as one `sh` script. Only the exit of its last command
   counts, unless it starts with `set -e`, which stops it at the first failure. Go on
   only after `Success`. A bare `pgrep` named in the text is the exception: it exits 1,
   shown as `Failed`, when it finds nothing.

   First stop native's own service and keep it off. An earlier session left it
   enabled, so it may have started at this boot. While it runs, it could start an
   `hl-visor` that nobody has verified yet:

   ```
   set -e
   systemctl disable --now hl-visor.service
   rc=0; pgrep -a 'hl-visor|hl-node' || rc=$?; [ "$rc" = 1 ] && echo NONE-RUNS
   ```

   It must end with `NONE-RUNS`: exit 1 of `pgrep` means that it found none, any
   other exit is a failure. `host/session1_post.sh` enables the service again at the
   end.

3. Before the preflight, fetch the signature and the key as in `docs/NODE_SETUP.md`
   (Install): `hl-visor.asc` next to `hl-visor`, and `pub_key.asc` imported with
   `gpg --import` by `<NODE_USER>`. Without them the preflight exits 2, before
   anything is recorded. This is not repeated before the restart in step 5.

   Fetch `hl-visor` and `hl-visor.asc` together, then verify. The signature
   belongs to the build the vendor serves now, so an `hl-visor` fetched earlier
   fails with BAD signature although it is genuine:

   ```
   set -e
   sudo -u <NODE_USER> -H curl -sSf https://binaries.hyperliquid.xyz/Mainnet/hl-visor -o <NODE_HOME>/hl-visor
   sudo -u <NODE_USER> -H curl -sSf https://binaries.hyperliquid.xyz/Mainnet/hl-visor.asc -o <NODE_HOME>/hl-visor.asc
   sudo -u <NODE_USER> -H curl -sSf https://raw.githubusercontent.com/hyperliquid-dex/node/main/pub_key.asc -o <NODE_HOME>/pub_key.asc
   sudo -u <NODE_USER> -H chmod a+x <NODE_HOME>/hl-visor
   sudo -u <NODE_USER> -H gpg --import <NODE_HOME>/pub_key.asc
   sudo -u <NODE_USER> -H env LC_ALL=C gpg --batch --status-fd 1 --verify <NODE_HOME>/hl-visor.asc <NODE_HOME>/hl-visor
   ```

   The script does not take any key of the keyring: it needs a `GOODSIG` line (an
   expired or revoked key gives none) and a `VALIDSIG` line
   with the vendor key's full fingerprint, `CF2C2EA3DC3E8F042A55FB6503254A9349F1820B`
   (the same constant is in `host/session1.sh`). The vendor's README prints no
   fingerprint. It was read from `pub_key.asc` and from the signer named in
   `hl-visor.asc` on the vendor's binary host, on 2026-12-18; both vendor sources.
   Compare it with `gpg --fingerprint` on the host.

   Two left-overs end a start with the timer at 400 minutes: the state file of an
   earlier `tune.sh` (`/var/lib/p2-tune/p2-tune.state`: the next step 1 dies), and
   a refusal in step 2. The script now runs `tune.sh --undo` before that refusal;
   after a death in step 1 run `sudo <REPO_DIR>/host/tune.sh --undo` yourself.

   Native runs as `<NODE_USER>`, who may use `sudo` without a password: a flaw in
   native could become root. This is accepted for one session; the node holds no key.

   Then fetch the code at the exact commit. The last line must print `<COMMIT>`:

   ```
   sudo -u <NODE_USER> -H git clone <PUBLIC_REPO_URL> <REPO_DIR>
   sudo -u <NODE_USER> -H git -C <REPO_DIR> fetch origin <COMMIT>
   sudo -u <NODE_USER> -H git -C <REPO_DIR> checkout --detach <COMMIT>
   sudo -u <NODE_USER> -H git -C <REPO_DIR> rev-parse HEAD
   ```

   Then "The boot unit" and "The temporary volume" below, in this order, because a
   reboot drops the mounts. Only then step 4.

4. Run the preflight alone. It does not start the node. It may take 10 minutes,
   because it tries native's `compute-l4-snapshots` on an old state. On the empty
   volume there is no old state or timing line: it says `not checked` for both. It ends with `PREFLIGHT PASSED`,
   or exits 2 and names what is wrong:

   ```
   sudo -u <NODE_USER> -H bash <REPO_DIR>/host/session1.sh --preflight
   ```

5. Read the inbound rule of `<SG>`: nobody outside reaches 3001. Native answers
   requests there that write files, at a path the caller chooses. The flag
   `--port-3001-closed` in the next command says you did.

6. **Start the session:**

   ```
   sudo -u <NODE_USER> -H env SESSION1_DIR=<SESSION_DIR> bash <REPO_DIR>/host/session1.sh --i-have-ahmeds-yes --port-3001-closed --detach
   ```

   Without `SESSION1_DIR` the session folder would be on the root disk, whose free
   space nothing watches, and every state would be copied beside native.

   It returns at once. The script goes on as the systemd unit `session1`. Native
   runs in its own unit, `visor-A`, and from step 5 on `visor-B`. A lost
   connection stops neither.

   Step 1 checks `upload.conf`, looks for `aws` and copies a small test file,
   `upload-test.txt`, to the prefix. When that fails it exits 2: native is not
   started, the timer goes back to 240 minutes, and `STATUS.txt` and
   `upload-test.log` say why. `--upload-unchecked` skips this. Then nobody knows
   whether the recording can leave the disk, so use it only when somebody will
   copy it by hand.

### The boot unit

The marker `/run/p2-s1-sudoers-rm.done` shows that the unit ran, not that it can
remove the file: `rm -f` of a missing file succeeds too. An earlier unit did not
remove the grant at a real boot, and the cause was never found. So before the one
reboot, put a file there that grants nothing:

```
set -e
install -m 0644 <REPO_DIR>/host/p2-s1-sudoers-rm.service /etc/systemd/system/p2-s1-sudoers-rm.service
systemctl daemon-reload
systemctl enable p2-s1-sudoers-rm.service
install -m 0440 /dev/null /etc/sudoers.d/90-session1
echo '# removal test, grants nothing' > /etc/sudoers.d/90-session1
```

Then, as a command of its own, this must print `THERE` and the boot id. Without
`THERE` do not reboot: the test would pass without having tested anything.

```
test -s /etc/sudoers.d/90-session1 && echo THERE && cat /proc/sys/kernel/random/boot_id
```

Then the reboot, again alone. The status that `send-command` gives for it may be
wrong, so it proves nothing:

```
systemctl reboot
```

After the reboot turn native's service off again (step 2 of "Start"). Then this must
print `REMOVED` and another boot id than before:

```
test ! -e /etc/sudoers.d/90-session1 && test -e /run/p2-s1-sudoers-rm.done && echo REMOVED && cat /proc/sys/kernel/random/boot_id
```

If it does not, do not write the real grant: remove the file by hand, stop the
machine and report it. If it does, write the real grant now, under the same name and
with mode 0440. The block first wants `sudo -n true` refused (exit 1) for
`<NODE_USER>`: if another grant let it through, `GRANTED` would prove nothing. The
file is checked before it is put in place, and the last command must print `GRANTED`:

```
set -e
sudo -u <NODE_USER> -H sudo -V > /dev/null
rc=0; sudo -u <NODE_USER> -H sudo -n true || rc=$?
[ "$rc" = 1 ]
echo '<NODE_USER> ALL=(ALL) NOPASSWD: ALL' > /root/90-session1
visudo -cf /root/90-session1
install -m 0440 /root/90-session1 /etc/sudoers.d/90-session1
rm /root/90-session1
sudo -u <NODE_USER> -H sudo -n true && echo GRANTED
```

Without `GRANTED` do not go on: remove `/etc/sudoers.d/90-session1` if it is there,
stop the machine and report it. Neither removal would take another grant away.

After a refusal, a death in step 1 or an end without `upload.conf` the script does
not take the grant away: the `aws` agent removes the file then, before it stops the
machine.

### The temporary volume

Native writes under `<NODE_HOME>/hl` and has no other place for its data. So the new
volume is mounted over that folder, with the session folder inside it. Both are
then under one mount, which hard links need. The old node data underneath is hidden,
not changed and not deleted. Native starts from an empty folder; in the session of
2026-12-19 it was at the tip after 6 minutes that way.

The volume must be encrypted: create it with `--encrypted`. Before it is attached, this
must print `True`:

```
aws ec2 describe-volumes --volume-ids <VOLUME> --region <REGION> --query 'Volumes[].Encrypted' --output text
```

If it prints `False`, do not attach or format it: a volume cannot be encrypted
afterwards. Make a new one with `--encrypted` and check that one the same way. The
wrong one is billed until it is deleted.

As root, after the last reboot. Look first, and read the answer before you go on.
`<DEVICE>` is the disk whose `SERIAL` is the new volume's id without its dash.
`blkid` must print nothing for it and the block must end with `EMPTY`; anything else
means that the volume is not empty or not there: stop, because `mkfs` would erase it.

```
set -e
lsblk -o NAME,SIZE,SERIAL,FSTYPE,MOUNTPOINTS
[ -b <DEVICE> ]
rc=0; blkid -p <DEVICE> || rc=$?; [ "$rc" = 2 ] && echo EMPTY
```

Then `mkfs`, sent alone. With `send-command` it does not ask before it erases, so the
command checks both points itself. Exit 2 of `blkid -p` means that nothing was found
on the disk. It must end with `FORMATTED`:

```
rc=0; blkid -p <DEVICE> || rc=$?; [ "$rc" = 2 ] && [ "$(lsblk -dno SERIAL <DEVICE>)" = "<VOLUME_ID_WITHOUT_DASH>" ] && mkfs.ext4 <DEVICE> && echo FORMATTED
```

If it does not, mount nothing. The machine stays on and billed, so remove the sudo
grant and then stop the machine, from outside it:

```
aws ec2 stop-instances --instance-ids <INSTANCE> --region <REGION>
```

After `FORMATTED`, the mounts:

```
set -e
mkdir -p /mnt/s1
mount -o noatime <DEVICE> /mnt/s1
install -d -o <NODE_USER> /mnt/s1/hl /mnt/s1/hl/session1
mount --bind /mnt/s1/hl <NODE_HOME>/hl
```

Check it. `findmnt` must name `<DEVICE>`, `df` must show the size of the new volume,
and `ln` must work between the two folders:

```
findmnt -T <SESSION_DIR>
df -h <NODE_HOME>/hl
sudo -u <NODE_USER> -H sh -c 'cd <NODE_HOME>/hl && touch t && ln t session1/t && rm t session1/t && echo LINKS'
```

Then the speed, with 20 GB written and read past the page cache. Under 1,000 MB/s
find out why; under 600 MB/s do not start. If it fails, remove `speed.tmp` by hand:

```
set -e
dd if=/dev/zero of=/mnt/s1/speed.tmp bs=4M count=5000 oflag=direct
dd if=/mnt/s1/speed.tmp of=/dev/null bs=4M iflag=direct
rm /mnt/s1/speed.tmp
```

Then write `upload.conf` into `<SESSION_DIR>`, readable by `<NODE_USER>`.

The mounts do not survive a boot, and `host/session1_post.sh` left native's service
enabled, so native starts by itself at the next boot, in the old folder. To look at the
recording after a boot, in this order: turn the service off, and send this again until it
ends with `NONE-RUNS`:

```
set -e
systemctl disable --now hl-visor.service
rc=0; pgrep -a 'hl-visor|hl-node' || rc=$?; [ "$rc" = 1 ] && echo NONE-RUNS
```

Only then, as a command of its own, mount the volume again, without `mkfs`. Sent
together with the block above, it would mount even while a node still runs. The device
name can be another one after a boot, so the disk is looked up again by its `SERIAL`:

```
set -e
dev="$(lsblk -dnpo NAME,SERIAL | awk '$2 == "<VOLUME_ID_WITHOUT_DASH>" { print $1 }')"
[ -b "$dev" ]
mount "$dev" /mnt/s1
mount --bind /mnt/s1/hl <NODE_HOME>/hl
```

### Watch it

```
systemctl is-active session1
systemctl is-active visor-A visor-B
tail -n 50 <SESSION_DIR>/run.log
tail -n 20 <SESSION_DIR>/STATUS.txt
```

`STATUS.txt` has one dated line for each event the operator must know of, in
order; a line that needs a look starts with `ATTENTION`. It is written at once,
so poll it instead of reading all of `run.log`.

Look within the first minutes: a failed preflight shows only in `run.log`. When
`session1` is not active any more, look in `run.log` for these, in this order:

- `PREFLIGHT FAILED` or `refused`: nothing was started.
- `PACK FAILED`: see "Stop conditions", exit 4.
- `STOP CONDITION`: it stopped early, with the reason. Step 7 ran after it, so
  `SESSION OVER` follows. `--only 7` is not needed after it.
- `RECORDING INCOMPLETE`: the run went to the end and is packed, but something a
  later task needs is missing. The lines under it name it.
- `SESSION OVER` alone: the run went to the end and the recording is complete.
- None of these, but `ended with exit`: the script died (below).

### Run one step again

```
sudo -u <NODE_USER> -H env SESSION1_DIR=<SESSION_DIR> bash <REPO_DIR>/host/session1.sh --i-have-ahmeds-yes --port-3001-closed --detach --only <N>
```

`<N>` is 1 to 5 or 7; there is no step 6. `--only` runs that step and no later
one. To go on, run the next steps the same way, one after the other. Wait until
`session1` is not active before each.

- **Step 2:** stop native first, with `systemctl stop visor-A` (`visor-B` once step 5
  began), and wait until `pgrep -x hl-node` prints nothing. If one still runs, the
  script refuses with exit 2 and leaves it running, with nobody checking the stop
  conditions: stop it and run the step again. The 120 minutes start again, and native goes on from what is on the
  disk.
- **Steps 3 and 4:** native must be running. Step 3 keeps a saved answer when the
  new request gets none. Step 4 keeps its first start time and its first snapshot,
  records what is left of the 120 minutes (at least 5) and notes in
  `capture-A.txt` that a gap may exist.
- **Step 5:** stops native and starts it again on flag set B.
- **Step 7:** stops native, checks and packs. It goes without `--port-3001-closed`.

## The steps

| Step | What it does | Budget |
|---|---|---|
| 1 | preflight, the test upload, disk and memory, commit, host record, `tune.sh --hugepages 0` | 20 min |
| 2 | start native on flag set A, record its hash and version, wait for the tip | 90 min |
| 3 | check: at the tip, files grow, a timing line reads; keep the `meta` answers and the memory figures | 10 min |
| 4 | capture A: 120 minutes at the tip, with the book snapshots | 120 min |
| 5 | restart native on flag set B, then three tests of `apply_duration` | 45 min |
| 7 | stop native, host record, final hash, check the recording, pack, checksums, print the upload commands | 30 min |

The budgets add up to 315 minutes. A budget is a plan. The limits are these, all
inside the 400 minutes of the power-off timer:

| Part | Limit | Who holds it |
|---|---|---|
| steps 1 to 5, from boot | 330 min | the script: a stop condition |
| step 7 | 30 min | the script: what runs over is stopped and named as a failed pack |
| upload | 30 min | the `aws` agent |
| spare | 10 min | |

**The tip** means: on 3 polls in a row the wall clock minus the node's
`exchangeStatus` time is at least -2 and under 10 seconds. While native catches
up, the newest block it wrote must also be at most 60 seconds old.

**By hand, once, in step 3:** compare the height in `accept.txt` with the latest
height of the public API. They must be within a few blocks.

**Flag sets.** Both follow `hl-visor run-non-validator`.

- A, every file we want: `--write-order-statuses --write-raw-book-diffs
  --write-fills --write-misc-events --batch-by-block --replica-cmds-style
  actions-and-responses --serve-info --disable-output-file-buffering`
- B, only what our input needs: `--write-raw-book-diffs --write-fills
  --batch-by-block --replica-cmds-style actions-and-responses --serve-info
  --disable-output-file-buffering`

Output buffering is off in both. That adds disk writes, so native's times are
from a node run that way. Say so wherever they are quoted.

**Step 3, folders.** Native must have written a new file, since it started, in each
folder of the table below except `misc_events_by_block` and
`periodic_abci_states`. With no new file for 3 minutes in one of them, the session
stops: the recording would lack a must-have, and a stop here costs about $1. At
the tip native writes a block about every 0.07 seconds and flushes each line, so 3
minutes are about 2,500 blocks. The stop names the folder, and `accept.txt` lists
the folders that are there. No new `misc_events_by_block` file is an `ATTENTION`
line and no stop.

**Step 4, files.** They are under `<NODE_HOME>/hl/data/`. With `--batch-by-block`
native adds `_by_block` to four of the names:

| Data | Path |
|---|---|
| blocks with responses | `replica_cmds/{start_time}/{date}/{height}` |
| book diffs | `node_raw_book_diffs_by_block/hourly/{date}/{hour}` |
| order statuses (set A only) | `node_order_statuses_by_block/hourly/{date}/{hour}` |
| fills | `node_fills_by_block/hourly/{date}/{hour}` |
| misc events (set A only) | `misc_events_by_block/hourly/{date}/{hour}` |
| time per block | `node_fast_block_times/hourly/{date}/{hour}` |
| states | `periodic_abci_states/{date}/{height}.rmp`; linked into `session1/abci`, see below |

A state is taken only when it has not changed for 60 seconds, so none that native
is still writing. A hard link costs nothing, but works only when `session1/` and
`<NODE_HOME>/hl` are under one mount ("The temporary volume"). Otherwise each state
is copied, about 2 GB read and written beside native, and a copy counts only when
the file did not change meanwhile. After native has stopped, step 7 compares each
size in `abci/` with native's own file. A copy that differs is made again or taken
out, and `states.txt` or `STATUS.txt` says so. A state from the last minute before
native stops may be cut off: it is not taken and stays in native's folder.

The snapshots go to `session1/l4`:

- `start` and `second` are the replay pair: 20,100 blocks apart, which is 20,000
  to count after 100 of warm-up. The second is taken at the first minute after its
  height is reached, so the window is somewhat longer. If capture A ends first, it
  is taken then, and `snapshots.txt` says how many blocks there are.
- A snapshot that fails is asked for again. The first, every 3 minutes for up to
  60 minutes inside capture A (20,100 blocks still fit after it); the second is
  asked for again at every poll while native writes blocks (a request that failed
  after 120 seconds still leaves a pair), and only every 3 minutes while native
  writes no block, since the request itself may be what holds it. It is asked for
  until the height is 25,300 blocks past the first, and the end of capture A asks
  once more at once; a failure there is the give-up. A pair over 25,300 blocks
  gets an ATTENTION line. Every failure and the give-up are lines in `STATUS.txt`, and a late success says after how many
  tries it came and that the window starts from it.
- `triggers`, right after the first, has the trigger orders too. The account
  answers for 20 users are asked then as well, of the local node only.
- `later` is 10,000 blocks after the first, `end` 5 minutes before the end.

`snapshots.txt` has how long each took, because a snapshot may slow native.

The raw archive is `session1-<utc>.tar.zst`. Without `zstd` the preflight only
warns, and the archive is `.tar.gz`, made on one core; that may not fit the 30
minutes of step 7. Install `zstd` first. The archive holds the data written since
the state the window starts from, the newest state file from before it, the
states, and the snapshots; `check` and `pack` list the same files.

**Step 5, tests.** (a) 30 minutes on flag set B, to compare `apply_duration` with
capture A. (b) In 10 of those minutes, the sum of `apply_duration`, native's CPU
seconds and the wall seconds, in `test-b.txt`. (c) How long native took to catch
up after the restart, in `test-c-catchup.txt`. If it is not at the tip within 15
minutes, that is recorded and the step goes on.

## What a complete recording holds

Step 7 looks at the files themselves and writes one line per item to
`RECORDING.txt`: `ok`, `MISSING` or `DIFFERS`. The last line says
`RECORDING COMPLETE` or `RECORDING INCOMPLETE`. The check has 300 seconds; if it
does not finish, it says `NOT CHECKED`, which counts as incomplete.

Must be there, else the script exits 5:

- the snapshots at both ends of the window, and a window not over 25,300 blocks;
- diffs and blocks for every height from the state file the window starts from
  to the window's end, and native's block times for every height of the window;
- order statuses and fills that reach over the window;
- a state file at or before the window's start, and one after it;
- `perpDexs`, `meta` of every dex, `spotMeta`, and `meta.json`;
- native's hash and its flags.

Should be there; a missing one is named and does not change the exit:

- a window of 20,100 to 25,300 blocks;
- misc events, native's binary, the snapshot with trigger orders. The binary is
  copied when capture A starts as `hl-node.bin`: the build that wrote the state
  files. It is never written over, whatever the path of native looks like
  afterwards (a binary replaced on the disk, a restart that names the new file):
  a file left by an earlier run is kept as `hl-node.before.bin`. If native was upgraded since, the build at the end is saved apart as
  `hl-node.end.bin`, and `RECORDING.txt` says which belongs to the state files
  (`binary-note.txt` has the same line);
- `metaAndAssetCtxs` and `perpsAtOpenInterestCap` of every dex, the answers for
  users.

**A height written twice.** Native may write some heights again after a restart.
Equal diffs or blocks are taken once and named. If the two differ, the item reads
`DIFFERS`, and a replay refuses the window. A height with two records has no
native sample in the replay: its first time goes to `measured-twice.jsonl`. That
lowers the coverage, and under 99 % the table says "NOT a like-for-like claim".

## Stop conditions

A stop writes `STOPPED.txt`, stops native, packs and exits 3. What is kept:

- **Before the tip was reached once:** `records.tgz` only. All raw files stay on
  the disk.
- **After it:** the raw archive and `records.tgz`. All raw files stay on the disk
  too.

| Stop | When it is checked |
|---|---|
| over 330 minutes since boot | while the script waits |
| under 100 GB of disk free | while the script waits |
| under 4,096 MB of memory available | while the script waits |
| native's major faults rise by over 1,000 per 60 s, 3 times in a row | while the script waits |
| the hash of `hl-node` is not the start hash | while the script waits, after step 4, after the restart in step 5 |
| the power-off timer cannot be set, 5 times in a row | while the script waits |
| the unit of native does not start, or no `hl-node` process comes up | steps 2 and 5 |
| no block applied 15 minutes after native started | step 2 |
| native gains 1 second of blocks per second or less, or will need over 120 minutes in all | step 2, every 10 minutes |
| not at the tip after 120 minutes | step 2 |
| no new file for 3 minutes in a must-have folder (above) | step 3 |
| not at the tip within 5 minutes, no readable timing line, the newest one over 60 s old, or no file grows in 60 s | step 3 |
| no new block for 5 minutes | step 4 |
| native does not stop within 300 s | step 5 |
| 45 GB sent since step 1 (transmit bytes of `/proc/net/dev`, `lo` left out; the count is written to `net_sent_start` in step 1) | while the script waits |

"While the script waits" is every 30 seconds in a wait for the tip and every
minute in steps 4 and 5. Steps 1 and 3 check once or twice as well. It is not
checked while a snapshot is taken; there the time limit of 120 seconds holds.

If native writes new states or blocks but no block times, the 15-minute stop and
the speed stop do not work. Then only the 120 minutes decide.

In step 7 native also gets 300 s to stop. If it does not, the pack goes on and
`pack.txt` says so.

Four other ends:

- **Exit 1 in step 1.** Native was never started, so there is nothing to pack and
  no step 7. `STATUS.txt` says so and says to stop the machine now: hand it to the
  aws agent, because the timer would only stop it after its minutes since boot.
- **Exit 1, the script died.** A step from 2 to 7 failed in a way no stop
  condition names. Step 7 still runs, once, and `STATUS.txt` names the step and
  says what step 7 ended with (0 = packed). If step 7 itself died half way, it
  runs once more. Check `STATUS.txt` before you run anything again.
- **Exit 2, refused.** A flag is missing, preflight or the test upload failed, the
  timer could not be set, or `--only` found no earlier run. This run started nothing and packed
  nothing. If preflight fails before native ever ran, the script sets the timer
  back to 240 minutes after boot.
- **Exit 4, `PACK FAILED`.** The bad archive is removed and the raw files stay.
  It is also the exit when the pack fails after a death in an earlier step. Fix
  the cause and run step 7 again. With an `upload.conf` the host powers off 2 minutes
  later and the grant is gone, so that needs a new start and then, in this order:
  `systemctl disable --now hl-visor.service` before anything else, until
  `pgrep -a 'hl-visor|hl-node'` prints nothing; the volume mounted again ("The
  temporary volume"); the grant; step 7. That service is enabled after a session.
  Left on, it would write into the recording that waits to be packed.
- **Exit 5, `RECORDING INCOMPLETE`.** The pack is good and is uploaded like any
  other. The exit says that a must-have item is missing. After a stop condition
  the exit stays 3, and `RECORDING.txt` says the same.

**After every end of steps 1 to 7 the machine is still on and billed**, until the
host stops itself (next section), the `aws` agent stops it or the timer does, 400
minutes after boot. A reboot starts the 240, 330 and 400 minutes again, so the
`aws` agent keeps its own deadline, counted from the first start.

## The host uploads and stops itself

Nobody has to be awake at the end. After step 7, and after a stop (exit 3), a failed
pack (exit 4) or an incomplete recording (exit 5), `session1.sh` runs
`host/session1_post.sh`, when `$SESSION1_DIR/upload.conf` exists. In order, each
step written to `post.txt`, a failure written and the next step still run:

1. copy `SHA256SUMS`, `records.tgz`, `STATUS.txt` (its last line is the outcome of
   step 7), `RECORDING.txt` and `pack.txt` to `s3://<BUCKET>/<prefix>/`, each with
   `--checksum-algorithm SHA256`;
2. the raw `session1-*.tar.*`, only when it is under 50 GB and the machine has been
   up under 375 minutes (the power-off is at 400); otherwise `post.txt` says it
   stays on the disk;
3. `systemctl enable hl-visor.service`, left inactive;
4. `shutdown -h +2`;
5. remove `/etc/sudoers.d/90-session1` and check that `sudo -n true` is refused;
6. copy `post.txt` last. It is the done marker: it exists in the bucket only when
   the host got to its end. The power-off is 2 minutes away by then.

For each copied file `post.txt` has the size and the SHA256 as S3 shows it: of the
whole file under 8 MiB, else of its 64 MB parts, with `-<parts>` at the end. So the
copy can be checked when the machine is off. A small file has at most 180 seconds
and the raw archive until 388 minutes after boot. What runs over is stopped and
written as `FAILED`, so steps 3 to 6 fit before the power-off. A checksum not done
by minute 396 is written as `NOT computed`.

The prefix must start with `session1-`; any other is refused and nothing is copied,
but 3 to 5 still run. Without `upload.conf` the host does none of it, and the aws
agent copies and stops the machine as before. The boot unit
`host/p2-s1-sudoers-rm.service` is the second guard for the sudo grant: it removes
the file at every boot, early (`DefaultDependencies=no`, before `sysinit.target`, no
ordering on the network), and writes `/run/p2-s1-sudoers-rm.done` so that preflight
can see it ran at this boot.

## If the sync cannot finish

On the empty temporary volume native fetches a fresh state; that took 6 minutes in
the one session that did it. Without the volume it starts from the node's data on
the root disk, about 13 days old, and how fast it catches up from there was never
measured. That would be the likeliest way to end early.

- Cost by then: about $3. That is 20 minutes for step 1, 120 for the sync and
  up to 30 to pack, at $1.09 an hour. The minutes between boot and the start
  command come on top. An early stop costs less.
- Native's progress stays on the disk. A later try goes on from there.
- Moving the old node data aside, to start from a fresh state, is **Ahmed's
  decision**. So is deleting it.

## If the script itself dies

A death inside steps 2 to 7 is caught: step 7 runs and the exit is 1 (see "Stop
conditions"). Only a death the script cannot catch (a killed process, a lost
unit) leaves native going until the power-off timer with nobody checking the stop
conditions. The raw files stay. Either run the step it was in again and go on from there, or
stop native and pack:

```
sudo -u <NODE_USER> -H env SESSION1_DIR=<SESSION_DIR> bash <REPO_DIR>/host/session1.sh --i-have-ahmeds-yes --detach --only 7
```

## What comes back

Step 7 writes to `<SESSION_DIR>/out`:

- `session1-<utc>.tar.zst` (`.tar.gz` without zstd), the raw capture: the data
  files changed since the tip was first reached, the linked states and the
  snapshots. It leaves out the catch-up.
- `records.tgz`: the files at the top of `session1/`, `host-before` and
  `host-after`. A file over 50 MB is named in `pack.txt` and goes to the raw
  archive instead; before the tip it stays on the disk.
- `SHA256SUMS`.

Each archive is read back on the machine before it counts. With an `upload.conf`
the host has copied them by now (above) and the aws agent only verifies S3: the
file count, `post.txt` present, no unfinished multipart upload, and for each file
the size and checksum of its line in `post.txt`:

```
aws s3 cp s3://<BUCKET>/<PREFIX>/post.txt - --region <REGION>
aws s3api head-object --bucket <BUCKET> --key <PREFIX>/<FILE> --checksum-mode ENABLED --query '[ContentLength,ChecksumSHA256]' --region <REGION>
```

**The temporary volume may be deleted only when** both of these were seen, because
it holds the only other copy:

- the raw `session1-<utc>.tar.*` is in S3 with the size and checksum of `post.txt`
  (an archive that was skipped, failed or `NOT computed` does not count);
- its file list has files in all four `_by_block` folders. The list is `raw.list`
  in `records.tgz`; step 7 read the archive back and found as many files. Each of
  these must print more than 0:

  ```
  for d in node_raw_book_diffs_by_block node_order_statuses_by_block node_fills_by_block misc_events_by_block; do echo "$d $(tar -xzOf records.tgz ./raw.list | grep -c "/data/$d/")"; done
  ```

If one of them fails, keep the volume and say so. Without an `upload.conf` (the
session ran with `--upload-unchecked`) the same holds for the volume, and:

1. Upload each file and read it back **before the machine stops**. `run.log` prints
   these lines with the real names. The second command must print the hash that
   `SHA256SUMS` has for that file. For `SHA256SUMS` itself, compare with
   `sha256sum` of the local file:

   ```
   aws s3 cp <SESSION_DIR>/out/<FILE> s3://<BUCKET>/session1-<utc>/<FILE> --region <REGION>
   aws s3 cp s3://<BUCKET>/session1-<utc>/<FILE> - --region <REGION> | sha256sum
   ```

   A role that may write and not read refuses the second one. Then upload with
   `--checksum-algorithm SHA256` and compare the size and the checksum that S3
   holds, read from outside the machine, with the file on the disk.

   With no role, or when the upload is refused, the data stays on the disk. Do not
   delete the disk. The timer does not wait for an upload: if it cuts one off, the
   files are still on the disk.
2. Copy `records.tgz`, and nothing else, from the bucket to the Mac. Step 7
   prints its size. Over 500 MB it prints `do NOT copy records.tgz to the Mac`,
   and the file stays on the disk. The raw capture stays in the bucket.
   **No file from `records.tgz` is committed as it is: it holds host names,
   addresses and peers, the machine's asset tag (on AWS that can be the instance
   id), and `upload.conf` with the bucket's name.** It goes to the private bucket
   and to the Mac, nowhere else. Unpack it only into a folder named `session1/`:
   the archive has no top folder, and git ignores that name but not the files:

   ```
   mkdir session1 && tar -xzf records.tgz -C session1
   ```
3. Stop the machine and confirm it. Never terminate it:

   ```
   aws ec2 stop-instances --instance-ids <INSTANCE> --region <REGION>
   aws ec2 describe-instances --instance-ids <INSTANCE> --region <REGION> --query 'Reservations[].Instances[].State.Name'
   ```

4. Leave the security group and termination protection as they are.
5. Write the hours run and the bill estimate in the spend record.

## Later: the replay

**The replay needs code that is not in the pull request that brought this page:**
`p2-node grids`, the streamed `p2-node replay` with a seed and an end check, and
`book-check --candidate hl-exec`. They come with pull requests 124 to 126. Until
those are on `main`, the recording commit cannot replay. Replay later, from a
`main` that has them. The recording itself needs none of them.

Not part of the paid session. It starts no native node and works on any machine
with `cargo`, python3 3.9 or later, `tar`, `zstd`, and GNU `timeout` and
`sha256sum`. Put the three files of `out/` in one folder, then:

```
bash <REPO_DIR>/host/session1.sh replay <RECORDING_DIR>
```

It checks the hashes, builds our tools with `--locked`, unpacks, cuts the window
and runs the tools. Everything goes to `<RECORDING_DIR>/replay`; if that folder is
there, it refuses. `replay/session/replay.log` has every exit code. It ends with
`REPLAY DONE`, or with `REPLAY INCOMPLETE` and exit 1.

The tools are `p2-node grids`, `p2-node replay`, `hl-node-convert`, `book-check`
and `hl-block census`, and on Linux native's `compute-l4-snapshots` on the first
state. Each has a time limit and, where `systemd-run` and `sudo` without a
password are there, a memory cap of at most 24,000 MB. A tool that fails stops no
other. A window over 25,300 blocks, or one with a missing block, is refused; a
shorter one than wanted is replayed and `replay.log` says so. `book-check` runs
only when the convert ended well and its counts are clean. The convert leaves out
diffs of coins that are not in `meta.json`, such as those of builder-deployed
dexes; `replay.log` has how many.

**The label of the replay.** The end check compares every book we have a grid
for: main perps, spot pairs and the perps of every builder dex whose `meta` the
node or the public API answered. `p2-node replay` prints one of three labels:

- `like-for-like: ...`: every block matched with no resync, every seed order was
  held, and every native book was compared and equal.
- `like-for-like on the modelled books only: ...; NOT compared: 2 builder perp
  books with 3 orders, 1 outcome market books with 1 orders`: the same, but
  native also has books we have no grid for, counted by kind. A main perp or spot
  book with no grid is never put there: it fails the end check.
- `NOT like-for-like (<every condition that failed>): ...`.

Each label has the number of blocks that matched; the first two also have the
books and orders compared. The label is about equal results. It says nothing about
speed.

**"NOT like-for-like" is the expected label for this recording**, and no sign that
the session failed. Two things cause it: the seed holds no reduce-only or trigger
orders, and actions the engine does not model make it resync from native's diffs.
What the replay gives is how many blocks matched and why the others did not.

## Cost

About $8. $1.09 an hour is a figure from 2026-11-19, **not confirmed today**. Six
hours are $6.54; the 400 minutes to the power-off are $7.27. Traffic to peers,
address and storage come on top. The machine's 1,000 GB disk is paid with or
without this session. The limit is $15. The `aws` agent watches it: the script
knows no price.

## Not confirmed

None of this was seen on a real machine. The script was tested on macOS only, with
stand-ins for native, systemd and the tools. Files named here are in
`<SESSION_DIR>` unless a path is given.

| Not confirmed | Check on the machine |
|---|---|
| The child process is called `hl-node` | `ps -e` in the first minute of step 2 |
| `hl-node --version` prints a version | `binary-version.txt`; if it is empty, save `hl-node --help` by hand |
| Native takes all flags of set A together | the preflight line on `--help`, then `visor-A.log` |
| Native writes `node_fast_block_times` with these flags, also while it catches up | `ls <NODE_HOME>/hl/data` in the first 10 minutes, and `sync-time.txt`. If it is missing in step 3, the session stops |
| How fast native catches up | `sync-time.txt`, from about 10 minutes after the first block |
| `exchangeStatus` gives the chain's time, not the server's clock | `accept.txt`: the newest written block is under 60 s old too |
| Which public request gives the latest height | the `blockDetails` request in `docs/LATENCY_PROBE.md`, or `hl-latency` |
| The local server answers `meta` for each dex | `meta-source.txt` names each answer as local, public or NO |
| The local server answers the account requests for users | `snapshots.txt`: `user answers` |
| `fileSnapshot` answers only when the file is complete, how long it takes, and what it writes | `snapshots.txt`; a bad file is kept as `l4/<label>.bad` |
| Native keeps old states long enough to link them | `capture-A-files.txt` against `abci/` |
| Native writes a diffs line for every block, also an empty one | `RECORDING.txt`, the `diffs` line |
| `replica_cmds` and the diffs give a block the same time | `RECORDING.txt`, the `blocks` line: if not, heights are missing there |
| The check of the recording fits its 300 s, and the pack its 30 min | `RECORDING.txt` and `pack.txt` |
| The raw capture fits the disk, is under 50 GB, and its upload fits its 30 min | `pack.txt` for the size; `post.txt` for the upload |
| Native writes a new file in every must-have folder within 3 minutes at the tip | `accept.txt`, `STATUS.txt` |
| Today's price per hour | the `aws` agent, before the yes |

And for the replay, later:

| Not confirmed | Check in `replay/session` |
|---|---|
| The tools fit their time and memory on a real window | `replay.log`: 124 is the time limit, 137 is killed |
| The real converter prints its counts as our test stand-in does | `tool-convert.log`; if not, `replay.log` says `book-check: not run` |
| `compute-l4-snapshots` reads a new state | `replay.log`, the `compute-l4` line |

## The commit

The commit that records is the reviewed head of the pull request that brought
this page. A page cannot hold the hash of its own commit, so the brief for the
session gives it in full, and step 3 of "Start" compares it. The squashed commit
on `main` has another hash.

Check it before the yes: `scripts/check.sh` ends with `all checks passed`, and
`SESSION1_TOOLS_SRC=<TOOLS_DIR>/crates bash host/session1_test.sh` exits 0 with no
line that starts with `skip flags`. Those lines are about the options of the
replay tools, so `<TOOLS_DIR>` is a checkout that has pull requests 124 to 126.
With the `crates` of the recording commit, or with a repo root, the checks are
skipped. `host/session1_page_test.sh` takes every `session1.sh` command of this
page and fails when the script would refuse it.
