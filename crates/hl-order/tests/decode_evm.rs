//! Reading Ethereum raw transactions (`evmRawTx` carries one). Except for the
//! EIP-155 example, the signatures are made up (r = 1, s = 1), so nobody holds
//! a key; the expected values come from an independent decoder in Python.
#![allow(clippy::unwrap_used)]

use hl_order::{decode_evm_tx, EvmTx};

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn array<const N: usize>(s: &str) -> [u8; N] {
    unhex(s).try_into().unwrap()
}

const EIP155: &str = "f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008025a028ef61340bd939bc2195fe537567866003e1a15d3c71ff63e1590620aa636276a067cbe9d8997f761aecb703304b3800ccf555c9f3dc64214b297fb1966a3b6d83";

/// The worked example of EIP-155.
#[test]
fn legacy_eip155_example() {
    let tx = decode_evm_tx(&unhex(EIP155)).unwrap();
    assert_eq!(tx.sender, array("9d8a62f656a8d1615c1294fd71e9cfb3e4855a4f"));
    assert_eq!((tx.chain_id, tx.nonce, tx.gas), (Some(1), 9, 21_000));
    assert_eq!((tx.max_fee, tx.max_tip), (20_000_000_000, 20_000_000_000));
}

#[test]
fn every_type_the_blocks_carry() {
    let cases = [
        ("02ea8203e7078203e8840bebc2008252089411111111111111111111111111111111111111118080c0800101",
         "6a8b8c639838f4becb112df12940673cafde0db9",
         "71c9da85330342a5da4eb07b4d51b775a7b1cbc64ab17a117df3395ccc67680f", 7, 1_000),
        ("01e78203e707840bebc2008252089411111111111111111111111111111111111111118080c0800101",
         "8d531e09ffb446d97ed959fad44637480101c2ba",
         "14b1aa84b5d39607cfddb244fcbd710547e26837252ebbe6113e4a997bb765fe", 7, 200_000_000),
        ("e782012c840bebc20082520894111111111111111111111111111111111111111180808207f10101",
         "5b2101a7116e74d4060eee472d88d89330ce141a",
         "7b696a7d41f9d77fcb8c8ca94f525f720c72f33aeb8d156f6db8f9a88ddb208a", 300, 200_000_000),
    ];
    for (raw, sender, hash, nonce, max_tip) in cases {
        let want = EvmTx {
            sender: array(sender),
            hash: array(hash),
            chain_id: Some(999),
            nonce,
            gas: 21_000,
            max_fee: 200_000_000,
            max_tip,
        };
        assert_eq!(decode_evm_tx(&unhex(raw)), Some(want));
    }
}

#[test]
fn garbage_is_none() {
    for raw in ["", "02", "02c0", "03f8", "c0", "f8"] {
        assert_eq!(decode_evm_tx(&unhex(raw)), None);
    }
    // Truncated, and with a byte too many.
    let raw = unhex(EIP155);
    assert_eq!(decode_evm_tx(&raw[..raw.len() - 1]), None);
    assert_eq!(decode_evm_tx(&[raw.as_slice(), &[0]].concat()), None);
}
