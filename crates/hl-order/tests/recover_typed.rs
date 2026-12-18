//! Recovery of the signer of a typed-data action (EIP-712 domain
//! `HyperliquidSignTransaction`, chain id from `signatureChainId`). Every case is
//! an action of mainnet block 1256340000 as the chain recorded it; the expected
//! signer is the `user` native's response named for that action.
#![allow(clippy::unwrap_used)]

use hl_order::{parse_json, recover_typed, Signature};

fn hex<const N: usize>(s: &str) -> [u8; N] {
    let s = s.strip_prefix("0x").unwrap_or(s);
    let padded = format!("{s:0>width$}", width = 2 * N);
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&padded[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

fn check(action: &str, r: &str, s: &str, v: u8, user: &str) {
    let json = parse_json(action).unwrap();
    let sig = Signature {
        r: hex(r),
        s: hex(s),
        v,
    };
    assert_eq!(recover_typed(&json, &sig), Some(hex::<20>(user)));
}

macro_rules! kind {
    ($name:ident, $action:expr, $r:expr, $s:expr, $v:expr, $user:expr) => {
        #[test]
        fn $name() {
            check($action, $r, $s, $v, $user);
        }
    };
}

kind!(
    approve_builder_fee,
    r#"{"type":"approveBuilderFee","signatureChainId":"0xa4b1","hyperliquidChain":"Mainnet","maxFeeRate":"0.1%","builder":"0x891dc6f05ad47a3c1a05da55e7a7517971faaf0d","nonce":1797178198166}"#,
    "0x28f3b955f91c4fa72a893ac5aaccdf980995a8eb70076bd4bca6a35961c4347c",
    "0x4967e9d0f5b056d3c405ae721eb29fddc1226b247a1529ae1438d19c3c09f58e",
    28,
    "0x9e2ea055be62046ea6eef0422fe62da44a018208"
);

kind!(
    send_asset,
    r#"{"type":"sendAsset","signatureChainId":"0x66eee","hyperliquidChain":"Mainnet","destination":"0x91cD9A815C4AC1e37eE3D03E5cd997Fb242af541","sourceDex":"","destinationDex":"xyz","token":"USDC:0x6d1e7cde53ba9467b783cb7c530ce054","amount":"2.22","fromSubAccount":"","nonce":1797178198513}"#,
    "0xea98eac8d9dd5e3f16a1aa367b40dc82fa6bfd2922f1639b99546868ea1ec7da",
    "0x7e8e19f026cd828883822bad6b1143fea8c1ca2182592828ff6027971e2bfc54",
    27,
    "0x91cd9a815c4ac1e37ee3d03e5cd997fb242af541"
);

kind!(
    user_set_abstraction,
    r#"{"type":"userSetAbstraction","signatureChainId":"0xa4b1","hyperliquidChain":"Mainnet","user":"0xcedcf457c1d4e730d8a578f55d8fa6d59ac9a5f8","abstraction":"u","nonce":1797178198562}"#,
    "0xf5d75ee2f6997bc6b66aad64181fdb74a6d478f9beca14616ae862ce7c884ee8",
    "0x4bd6e45c3600325ef72b8f3039887e88e5e732617512c0aec59f9c0d79715c3e",
    27,
    "0xcedcf457c1d4e730d8a578f55d8fa6d59ac9a5f8"
);

kind!(
    approve_agent,
    r#"{"type":"approveAgent","signatureChainId":"0xa4b1","hyperliquidChain":"Mainnet","agentAddress":"0xf73315450e9cbd6bdd8419d6b3d310389d8a0999","agentName":"vergex-dc09ca51","nonce":1797178199355}"#,
    "0xb8ca0c07b85e4f9587d25dd6c1d96572410131d2f28f92f0d754f1027daa31b5",
    "0x210499b965d1d00d9740388c58ada854c1abc31ed35d7cc557fb1d551922b613",
    27,
    "0x138d1bc0a1297a6220fadd6522f299a4f1a4c27d"
);

// No agent name is `null` in the block and the empty string in what was signed.
kind!(
    approve_agent_without_a_name,
    r#"{"type":"approveAgent","signatureChainId":"0x3e7","hyperliquidChain":"Mainnet","agentAddress":"0x60aec46575b4ec3b7066e003dfe2ac507c2b38ae","agentName":null,"nonce":1797178234365}"#,
    "0xf3016b4fb57cf114265b63ccd04f7b1dcf93d6e2e8ddfdab40acbb09bf18c198",
    "0x7019010fa37038322949598b7f8ebfb023f4c9f7c5e891198009b8206a79fab8",
    28,
    "0x6b824332a92fffe321d6f31454ddc6876b886fa3"
);

kind!(
    withdraw3,
    r#"{"type":"withdraw3","signatureChainId":"0x66eee","hyperliquidChain":"Mainnet","destination":"0x56f4a54c029f8ea788d4f39a018356f58a78ec0b","amount":"32525.324084","time":1797178203069}"#,
    "0xb0136ea47407f48cd8a81663efe2b34acc3f025ecabdcb8077ade836b7326058",
    "0x7497416d0ff965d2bca5579b18cd362c61121ef733cd9a4e63de7fc2490b2f93",
    28,
    "0xf6f371fb269f8e7c078e340fb8d3a253463247f8"
);

kind!(
    send_to_evm_with_data,
    r#"{"type":"sendToEvmWithData","signatureChainId":"0x1","hyperliquidChain":"Mainnet","token":"USDC","amount":"1020.02","sourceDex":"spot","destinationRecipient":"0xbbe64c173284df22bd1f56767cf10967100eefc7","addressEncoding":"hex","destinationChainId":3,"gasLimit":200000,"data":"0x","nonce":1797178203820}"#,
    "0x7ef02135bef7d695a2b497daba8f31d117cec200044a67fd8d1839b72b7db157",
    "0x582790d9d448dd95f4c68157a2b260c8c9b5000a20f65cf9f4800c0555c67a6e",
    28,
    "0x055a75000c04a5684d06f8217bb732bcc9109b29"
);

kind!(
    usd_send,
    r#"{"type":"usdSend","signatureChainId":"0x1","hyperliquidChain":"Mainnet","destination":"0xf70da97812cb96acdf810712aa562db8dfa3dbef","amount":"5092.77000000","time":1797178213000}"#,
    "0x5e43e9098999511d797293fb8afda6c4a35a076e5b2ad2c6dc062484fae9125d",
    "0x2328a824362201dfe2b62310c868e933bc8702b84ca4e701ac106fcfc7439add",
    27,
    "0x66cf0aace1b4e562593bec10ec7868fba9932224"
);

kind!(
    spot_send,
    r#"{"type":"spotSend","signatureChainId":"0x66eee","hyperliquidChain":"Mainnet","destination":"0x8DAfBe89302656a7Df43c470e9EbCB4c540835c0","token":"UETH:0xe1edd30daaf5caac3fe63569e24748da","amount":"209.358072786","time":1797178233735}"#,
    "0x1469e8d9f60215798592ad3323327315ec40ea64642f5f0040d13c673491db12",
    "0x5cb9ebd0a2f089154efa4f05a13e35d2a8665130a593a8e125f7252defab72b5",
    28,
    "0x5b8dda92a24db1d2ea4f42349dc23c75bd0e1d61"
);

kind!(
    link_staking_user,
    r#"{"type":"linkStakingUser","signatureChainId":"0x1","hyperliquidChain":"Mainnet","user":"0xf6050db51e9f433f2bb7e35dc1f85569cd782de2","isFinalize":false,"nonce":1797178246528}"#,
    "0xba74e508b2d80dc914df229001fc5f82d488ab33176c00457a1c54a28cc791dc",
    "0x5bf94dcfdc34b64ba51e46ea3e6a82f3bcb1366a0ca70c375bb64ef32b63aad2",
    27,
    "0xcbca630521176e76d8a5f55f78703b92336a1411"
);

kind!(
    usd_class_transfer,
    r#"{"type":"usdClassTransfer","signatureChainId":"0x66eee","hyperliquidChain":"Mainnet","amount":"213.73","toPerp":true,"nonce":1797178305712}"#,
    "0x7bcc091ac1591473858ee58ebe633d026f79ed91f40391e47e3c241058213caf",
    "0x4e71cd782758c71b3dca40acef79821271dc73de40e86d020d74a7c594007bba",
    27,
    "0x783c838a30b8935e2eabeac3441a1a4065aa2399"
);

kind!(
    c_deposit,
    r#"{"type":"cDeposit","signatureChainId":"0x3e7","hyperliquidChain":"Mainnet","wei":100000000,"nonce":1797178372427}"#,
    "0xaf0576c575e5e7a2c401886e737fe283fb465d49caaf052dfcf81bbbdd3fec10",
    "0x294c98c18eddb1b69e0a20c64019c0d01e2af8951a1af3c4da971017933def72",
    28,
    "0x560793b307a3ee12cecba65e487dc74725cfb130"
);

kind!(
    token_delegate,
    r#"{"type":"tokenDelegate","signatureChainId":"0x3e7","hyperliquidChain":"Mainnet","validator":"0xa23b4556090260828ff3f939d2dbdd4f318b5f1f","wei":100000000,"isUndelegate":false,"nonce":1797178387414}"#,
    "0xdae616296688dd16026152b80f38e09acaca77623433f0ea218401407f045352",
    "0x59deb21393ff8eb29325488b0d78c509682b29665eb32cc21f010beafba26a3",
    28,
    "0x560793b307a3ee12cecba65e487dc74725cfb130"
);

kind!(
    c_withdraw,
    r#"{"type":"cWithdraw","signatureChainId":"0x3e7","hyperliquidChain":"Mainnet","wei":54938998310,"nonce":1797178479038}"#,
    "0x84a66803c8f092cd701ecb992b9f534a76049da70da8f3f45cae8bc1b447da80",
    "0x4b5b8af450266b2ce0a989c4fa454c1b25497a7e2fa985e221156ad581abcf9",
    28,
    "0x6f5a35d66a71612cbceba574cfbbc10bed1378f0"
);

kind!(
    convert_to_multi_sig_user,
    r#"{"type":"convertToMultiSigUser","signatureChainId":"0x66eee","hyperliquidChain":"Mainnet","signers":"{\"authorizedUsers\":[\"0x7652d443f5fd1cbe5849339636ca6ecbd0c5f55e\",\"0xc498aaba5aa9f5926f16b8faf09649d9cd9b6446\"],\"threshold\":2}","nonce":1797178699135}"#,
    "0xb2ebef78dbc36526d8a5613245380d524ec549683d41783823e77fc1cf61c43d",
    "0x18909974da99b11fc75787d061dc45ee0e02de44d456ed0d41834bdb47cfed5a",
    0,
    "0xf9c20c65aeb5ac634fc2acc560058303dae478cc"
);

#[test]
fn a_kind_without_a_known_field_list_gives_no_address() {
    let json = parse_json(
        r#"{"type":"noop","signatureChainId":"0x1","hyperliquidChain":"Mainnet","nonce":1}"#,
    )
    .unwrap();
    let sig = Signature {
        r: [1; 32],
        s: [1; 32],
        v: 27,
    };
    assert_eq!(recover_typed(&json, &sig), None);
}

#[test]
fn a_changed_field_names_another_signer() {
    let action = r#"{"type":"usdSend","signatureChainId":"0x1","hyperliquidChain":"Mainnet","destination":"0xf70da97812cb96acdf810712aa562db8dfa3dbef","amount":"5092.77000001","time":1797178213000}"#;
    let sig = Signature {
        r: hex("0x5e43e9098999511d797293fb8afda6c4a35a076e5b2ad2c6dc062484fae9125d"),
        s: hex("0x2328a824362201dfe2b62310c868e933bc8702b84ca4e701ac106fcfc7439add"),
        v: 27,
    };
    assert_ne!(
        recover_typed(&parse_json(action).unwrap(), &sig),
        Some(hex::<20>("0x66cf0aace1b4e562593bec10ec7868fba9932224"))
    );
}
