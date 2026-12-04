//! `host/prune-node-data.sh`: what it deletes and what it must leave, on a
//! fake node data directory. Free space comes from the script's test seam
//! `P2_PRUNE_ASSUME_FREE_KB`, so the test does not depend on the real disk.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../host/prune-node-data.sh")
}

struct Fake {
    /// Everything the test creates; removed on drop.
    root: PathBuf,
    /// The node's data directory handed to `--data`.
    dir: PathBuf,
}

impl Fake {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("p2-prune-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Fake {
            root: dir.clone(),
            dir,
        }
    }
    /// The node's layout: `<root>/hl/data` is the data directory and
    /// `<root>/hl/hyperliquid_data` is the node's own state, which the script
    /// must never touch.
    fn with_hl(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("p2-prune-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("hl/data");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(root.join("hl/hyperliquid_data")).unwrap();
        Fake { root, dir }
    }
    /// A file outside the data directory, as old as `age_min` says.
    fn victim(&self, rel: &str, age_min: u32) -> PathBuf {
        let p = self.root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, b"node state").unwrap();
        age(&p, age_min);
        p
    }
    /// A 1 MiB file whose modification time is `age_min` minutes ago.
    fn file(&self, rel: &str, age_min: u32) {
        let p = self.dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, vec![b'x'; 1024 * 1024]).unwrap();
        age(&p, age_min);
    }
    fn has(&self, rel: &str) -> bool {
        self.dir.join(rel).exists()
    }
    fn run(&self, free_kb: u64, args: &[&str]) -> Output {
        Command::new("bash")
            .arg(script())
            .arg("--data")
            .arg(&self.dir)
            .args(args)
            .env("P2_PRUNE_ASSUME_FREE_KB", free_kb.to_string())
            .output()
            .unwrap()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn age(p: &Path, age_min: u32) {
    let ok = Command::new("touch")
        .arg("-d")
        .arg(format!("{age_min} minutes ago"))
        .arg(p)
        .status()
        .unwrap();
    assert!(ok.success());
}

const GB_KB: u64 = 1024 * 1024;

#[test]
fn plenty_of_space_deletes_only_old_state_and_block_files() {
    let f = Fake::new("plenty");
    f.file("replica_cmds/2026-11-26T00:36:14Z/20261126/1", 300);
    f.file("replica_cmds/2026-11-26T00:36:14Z/20261126/2", 5);
    f.file("periodic_abci_states/20261126/1.rmp", 300);
    f.file("periodic_abci_states/20261126/2.rmp", 5);
    f.file("node_raw_book_diffs_by_block/hourly/20261124/0", 3000);
    f.file("node_fills_by_block/hourly/20261124/0", 3000);
    let out = f.run(600 * GB_KB, &[]);
    assert!(out.status.success(), "{out:?}");
    assert!(!f.has("replica_cmds/2026-11-26T00:36:14Z/20261126/1"));
    assert!(f.has("replica_cmds/2026-11-26T00:36:14Z/20261126/2"));
    assert!(!f.has("periodic_abci_states/20261126/1.rmp"));
    assert!(f.has("periodic_abci_states/20261126/2.rmp"));
    // Output the reader uses stays while there is room, however old it is.
    assert!(f.has("node_raw_book_diffs_by_block/hourly/20261124/0"));
    assert!(f.has("node_fills_by_block/hourly/20261124/0"));
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("deleted=2"), "{s}");
}

#[test]
fn low_space_deletes_oldest_output_first_and_stops_at_the_mark() {
    let f = Fake::new("low");
    f.file("node_order_statuses_by_block/hourly/20261124/0", 3000);
    f.file("node_raw_book_diffs_by_block/hourly/20261124/1", 2000);
    f.file("node_raw_book_diffs_by_block/hourly/20261126/0", 1000);
    f.file("node_fills_by_block/hourly/20261126/1", 500);
    f.file("node_logs/gossip_rpc/hourly/20261124/0", 9000);
    // 2 MiB short of the 1 GB mark: the two oldest 1 MiB files go, no more.
    let out = f.run(GB_KB - 2048, &["--min-free-gb", "1"]);
    assert!(out.status.success(), "{out:?}");
    assert!(!f.has("node_order_statuses_by_block/hourly/20261124/0"));
    assert!(!f.has("node_raw_book_diffs_by_block/hourly/20261124/1"));
    assert!(f.has("node_raw_book_diffs_by_block/hourly/20261126/0"));
    assert!(f.has("node_fills_by_block/hourly/20261126/1"));
    // Not an output directory the script owns, however old.
    assert!(f.has("node_logs/gossip_rpc/hourly/20261124/0"));
}

#[test]
fn low_space_covers_streaming_and_plain_output_directories() {
    let f = Fake::new("modes");
    f.file("node_order_statuses_streaming/hourly/20261130/3", 3000);
    f.file("node_raw_book_diffs/hourly/20261130/3", 2000);
    f.file("node_fills_streaming/hourly/20261130/3", 100);
    let out = f.run(GB_KB - 2048, &["--min-free-gb", "1"]);
    assert!(out.status.success(), "{out:?}");
    assert!(!f.has("node_order_statuses_streaming/hourly/20261130/3"));
    assert!(!f.has("node_raw_book_diffs/hourly/20261130/3"));
    assert!(f.has("node_fills_streaming/hourly/20261130/3"));
}

#[test]
fn files_still_being_written_are_never_deleted_and_the_run_says_so() {
    let f = Fake::new("hot");
    f.file("node_raw_book_diffs_by_block/hourly/20261130/2", 1);
    f.file("node_fills_by_block/hourly/20261130/2", 1);
    f.file("visor_abci_states/keep", 9000);
    let out = f.run(0, &["--min-free-gb", "1"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(f.has("node_raw_book_diffs_by_block/hourly/20261130/2"));
    assert!(f.has("node_fills_by_block/hourly/20261130/2"));
    // Directories the script does not own are left alone.
    assert!(f.has("visor_abci_states/keep"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("still below the mark"));
}

#[test]
fn dry_run_deletes_nothing() {
    let f = Fake::new("dry");
    f.file("replica_cmds/a/b/1", 300);
    f.file("node_order_statuses_by_block/hourly/20261124/0", 3000);
    let out = f.run(0, &["--min-free-gb", "1", "--dry-run"]);
    assert!(f.has("replica_cmds/a/b/1"));
    assert!(f.has("node_order_statuses_by_block/hourly/20261124/0"));
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("would delete"), "{s}");
}

#[test]
fn a_missing_data_directory_is_an_error() {
    let out = Command::new("bash")
        .arg(script())
        .arg("--data")
        .arg("/nonexistent/p2-prune")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
}

/// Under `folder`, a decoy file whose directory name is `prefix` followed by
/// the absolute path of `victim` with its leading slash dropped. Printed one
/// path per line, the decoy's path reads as two lines, the second being the
/// victim: `<prefix>/<victim>`.
fn decoy(f: &Fake, folder: &str, prefix: &str, victim: &Path) {
    let rel = victim.strip_prefix("/").unwrap();
    let p = f.dir.join(folder).join(prefix).join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, vec![b'x'; 1024 * 1024]).unwrap();
    age(&p, 3000);
}

#[test]
fn a_newline_in_a_directory_name_cannot_make_step_1_delete_outside_the_data_dir() {
    let f = Fake::with_hl("nl1");
    let victim = f.victim("hl/hyperliquid_data/abci_state.rmp", 3000);
    // Step 1 reads "<kb>\t<path>": a name ending "\n1\t" turns the rest of
    // the real path into a second record that names the victim.
    decoy(&f, "replica_cmds", "a\n1\t", &victim);
    let out = f.run(600 * GB_KB, &[]);
    assert!(victim.exists(), "root deleted the node's state: {out:?}");
    assert!(out.status.success(), "{out:?}");
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("deleted=0"), "{s}");
    assert!(s.contains("skipped=1"), "{s}");
}

#[test]
fn a_newline_in_a_directory_name_cannot_make_step_2_delete_outside_the_data_dir() {
    let f = Fake::with_hl("nl2");
    let victim = f.victim("hl/hyperliquid_data/abci_state.rmp", 3000);
    // Step 2 reads "<mtime>\t<kb>\t<path>"; "0\t1\t" sorts first.
    decoy(&f, "node_fills_by_block", "a\n0\t1\t", &victim);
    let out = f.run(0, &["--min-free-gb", "1"]);
    assert!(victim.exists(), "root deleted the node's state: {out:?}");
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("deleted=0"), "{s}");
    assert!(s.contains("skipped=1"), "{s}");
}

#[test]
fn a_hyperliquid_data_directory_inside_a_pruned_folder_is_never_pruned() {
    let f = Fake::with_hl("hld");
    f.file("replica_cmds/hyperliquid_data/abci_state.rmp", 3000);
    f.file("node_fills_by_block/x/hyperliquid_data/f", 3000);
    let out = f.run(0, &["--min-free-gb", "1"]);
    assert!(f.has("replica_cmds/hyperliquid_data/abci_state.rmp"));
    assert!(f.has("node_fills_by_block/x/hyperliquid_data/f"));
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("deleted=0"), "{s}");
}

#[test]
fn a_symlink_inside_a_pruned_folder_never_deletes_its_target() {
    let f = Fake::with_hl("link");
    let file = f.victim("hl/hyperliquid_data/abci_state.rmp", 3000);
    let dir_file = f.victim("hl/hyperliquid_data/snap/1", 3000);
    let dir = file.parent().unwrap().join("snap");
    fs::create_dir_all(f.dir.join("replica_cmds")).unwrap();
    fs::create_dir_all(f.dir.join("node_fills_by_block/hourly")).unwrap();
    symlink(&file, f.dir.join("replica_cmds/link-to-file")).unwrap();
    symlink(&dir, f.dir.join("replica_cmds/link-to-dir")).unwrap();
    symlink(&file, f.dir.join("node_fills_by_block/hourly/link-to-file")).unwrap();
    symlink(&dir, f.dir.join("node_fills_by_block/hourly/link-to-dir")).unwrap();
    let out = f.run(0, &["--min-free-gb", "1"]);
    assert!(file.exists() && dir_file.exists(), "{out:?}");
}

#[test]
fn a_pruned_folder_that_is_itself_a_symlink_is_not_followed() {
    let f = Fake::with_hl("toplink");
    let outside = f.root.join("hl/elsewhere");
    for rel in [
        "replica_cmds/1",
        "periodic_abci_states/1",
        "node_fills_by_block/hourly/1",
    ] {
        let p = outside.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, vec![b'x'; 1024]).unwrap();
        age(&p, 3000);
    }
    symlink(outside.join("replica_cmds"), f.dir.join("replica_cmds")).unwrap();
    symlink(
        outside.join("periodic_abci_states"),
        f.dir.join("periodic_abci_states"),
    )
    .unwrap();
    symlink(
        outside.join("node_fills_by_block"),
        f.dir.join("node_fills_by_block"),
    )
    .unwrap();
    let out = f.run(0, &["--min-free-gb", "1"]);
    for rel in [
        "replica_cmds/1",
        "periodic_abci_states/1",
        "node_fills_by_block/hourly/1",
    ] {
        assert!(
            outside.join(rel).exists(),
            "followed a symlinked folder: {rel} {out:?}"
        );
    }
}

#[test]
fn state_keep_min_below_hot_min_is_raised_to_hot_min() {
    let f = Fake::new("clamp");
    f.file("replica_cmds/a/10-min-old", 10);
    f.file("periodic_abci_states/20261126/10-min-old.rmp", 10);
    f.file("replica_cmds/a/30-min-old", 30);
    let out = f.run(600 * GB_KB, &["--state-keep-min", "5", "--hot-min", "20"]);
    assert!(out.status.success(), "{out:?}");
    // Younger than --hot-min: the node may still be writing it.
    assert!(f.has("replica_cmds/a/10-min-old"));
    assert!(f.has("periodic_abci_states/20261126/10-min-old.rmp"));
    assert!(!f.has("replica_cmds/a/30-min-old"));
}

#[test]
fn bad_arguments_are_refused_with_exit_2_and_delete_nothing() {
    let f = Fake::new("args");
    f.file("replica_cmds/a/old", 3000);
    for args in [
        vec!["--hot-min", "abc"],
        vec!["--hot-min", ""],
        vec!["--state-keep-min", "-5"],
        vec!["--state-keep-min", "1;2"],
        vec!["--min-free-gb", "1.5"],
        vec!["--min-free-gb"],
    ] {
        let out = f.run(600 * GB_KB, &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(f.has("replica_cmds/a/old"), "{args:?}");
    }
    for data in ["", "relative/data", "."] {
        let out = Command::new("bash")
            .arg(script())
            .arg("--data")
            .arg(data)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "--data {data:?}: {out:?}");
    }
}

#[test]
fn the_cron_job_runs_as_hl_not_root() {
    let cron =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../host/p2-prune.cron"))
            .unwrap();
    let job: Vec<&str> = cron
        .lines()
        .filter(|l| !l.trim_start().starts_with('#') && !l.trim().is_empty())
        .collect();
    assert_eq!(job.len(), 1, "{cron}");
    let fields: Vec<&str> = job[0].split_whitespace().collect();
    assert_eq!(fields[5], "hl", "{}", job[0]);
    assert!(
        !job[0].contains("/run/"),
        "lock must be where hl can write: {}",
        job[0]
    );
}
