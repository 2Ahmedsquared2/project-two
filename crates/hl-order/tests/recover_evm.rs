//! Sender recovery for Ethereum raw transactions (`evmRawTx` carries one).
#![allow(clippy::unwrap_used)]

use hl_order::recover_evm_tx;

fn unhex(s: &str) -> Vec<u8> {
    let s = s.strip_prefix("0x").unwrap_or(s);
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn addr(raw: &str) -> Option<String> {
    use std::fmt::Write as _;
    recover_evm_tx(&unhex(raw)).map(|a| {
        a.iter().fold(String::new(), |mut s, b| {
            write!(s, "{b:02x}").unwrap();
            s
        })
    })
}

/// An EIP-1559 transaction of mainnet block 1256340000 (chain id 999). The sender
/// is the `from` the `HyperEVM` node reports for transaction hash
/// 0x06a32dc04258a2e2c783a57243b84414e7f92e2b222b0a2af665f93f7c41b584.
#[test]
fn eip1559_recorded_on_hyperevm() {
    let raw = "0x02f8948203e782c5808316e360841893990682562294edb1a7f07b6faf868aae6521916e93bcd813901e87aa89ce8653f110a006c2c79d99bab1e7a1b796524805003713a118d1cbf903a280c0a95aa2783782c080a015add0a78da9a00f9a742db96b86f78d9be628b0fafdebca78967e28d86a8f15a0734541ef90c2bdb0f4c698988d17eb707220b3e7219c41e495ccb56f38480d0f";
    assert_eq!(
        addr(raw).as_deref(),
        Some("a67d7eb4dc68fa6ce8e34ef8cadaf075b9893fbb")
    );
}

/// The worked example of EIP-155 (chain id 1, key 0x4646...): sender
/// 0x9d8A62f656a8d1615C1294fd71e9CFb3E4855A4F.
#[test]
fn legacy_eip155_example() {
    let raw = "0xf86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008025a028ef61340bd939bc2195fe537567866003e1a15d3c71ff63e1590620aa636276a067cbe9d8997f761aecb703304b3800ccf555c9f3dc64214b297fb1966a3b6d83";
    assert_eq!(
        addr(raw).as_deref(),
        Some("9d8a62f656a8d1615c1294fd71e9cfb3e4855a4f")
    );
}

#[test]
fn garbage_is_none() {
    assert_eq!(addr("0x"), None);
    assert_eq!(addr("0x02"), None);
    assert_eq!(addr("0x02c0"), None);
    assert_eq!(addr("0x03f8"), None);
    // Truncated: the last byte of the signature is missing.
    assert_eq!(addr("0xf86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008025a028ef61340bd939bc2195fe537567866003e1a15d3c71ff63e1590620aa636276a067cbe9d8997f761aecb703304b3800ccf555c9f3dc64214b297fb1966a3b6d"), None);
}
