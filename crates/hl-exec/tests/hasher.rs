//! `FxHasher::write` reads whole words; the result is that of the plain
//! definition: 8 bytes at a time, little endian, the last word padded with 0.
#![allow(missing_docs)]

use std::hash::Hasher;

use hl_exec::engine::FxHasher;

fn plain(bytes: &[u8]) -> u64 {
    let mut h = FxHasher::default();
    for chunk in bytes.chunks(8) {
        let word = chunk.iter().rev().fold(0, |w, &b| w << 8 | u64::from(b));
        h.write_u64(word);
    }
    h.finish()
}

#[test]
fn every_length_hashes_like_the_plain_definition() {
    let bytes: Vec<u8> = (0..41u8).map(|i| i.wrapping_mul(37) ^ 0xa5).collect();
    for n in 0..=bytes.len() {
        let mut h = FxHasher::default();
        h.write(&bytes[..n]);
        assert_eq!(h.finish(), plain(&bytes[..n]), "{n} bytes");
    }
}
