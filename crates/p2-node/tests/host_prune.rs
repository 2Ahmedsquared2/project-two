//! `host/prune-node-data.sh`: what it deletes and what it must leave, on a
//! fake node data directory. Free space comes from the script's test seam
//! `P2_PRUNE_ASSUME_FREE_KB`, so the test does not depend on the real disk.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../host/prune-node-data.sh")
}

struct Fake {
    dir: PathBuf,
}

impl Fake {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("p2-prune-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Fake { dir }
    }
    /// A 1 MiB file whose modification time is `age_min` minutes ago.
    fn file(&self, rel: &str, age_min: u32) {
        let p = self.dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, vec![b'x'; 1024 * 1024]).unwrap();
        let ok = Command::new("touch")
            .arg("-d")
            .arg(format!("{age_min} minutes ago"))
            .arg(&p)
            .status()
            .unwrap();
        assert!(ok.success());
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
        let _ = fs::remove_dir_all(&self.dir);
    }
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
