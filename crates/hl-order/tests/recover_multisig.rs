//! Signer recovery for `multiSig` actions, from actions of mainnet block 1256340000
//! as the chain recorded them. The outer signature signs the typed-data envelope
//! `HyperliquidTransaction:SendMultiSig`; its signer is the payload's `outerSigner`.
//! Each inner signature signs the wrapped action with the multi-sig user and the
//! outer signer added: typed data for user-signed kinds, the L1 hash of
//! `[multiSigUser, outerSigner, action]` for the others.
#![allow(clippy::unwrap_used)]

use hl_order::{parse_json, recover_multisig_inner, recover_multisig_outer, Json, Signature};

fn hex<const N: usize>(s: &str) -> [u8; N] {
    let s = s.strip_prefix("0x").unwrap_or(s);
    let padded = format!("{s:0>width$}", width = 2 * N);
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&padded[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

fn sig_of(j: &Json) -> Signature {
    Signature {
        r: hex(j.get("r").unwrap().as_str().unwrap()),
        s: hex(j.get("s").unwrap().as_str().unwrap()),
        v: match j.get("v") {
            Some(Json::Uint(n)) => u8::try_from(*n).unwrap(),
            _ => panic!("v"),
        },
    }
}

/// Recover the outer signer, check it is the payload's `outerSigner`, return the
/// inner signers.
fn run(signed_action: &str) -> Vec<Option<[u8; 20]>> {
    let sa = parse_json(signed_action).unwrap();
    let action = sa.get("action").unwrap();
    let nonce = match sa.get("nonce") {
        Some(Json::Uint(n)) => *n,
        _ => panic!("nonce"),
    };
    let outer = recover_multisig_outer(
        action,
        nonce,
        None,
        None,
        &sig_of(sa.get("signature").unwrap()),
    );
    let claimed = action
        .get("payload")
        .unwrap()
        .get("outerSigner")
        .unwrap()
        .as_str()
        .unwrap();
    assert_eq!(outer, Some(hex::<20>(claimed)), "outer signer");
    recover_multisig_inner(action, nonce, None, None).unwrap()
}

const APPROVE_AGENT: &str = r#"{"signature":{"r":"0xee295210ff56324309755f847bd3c91442021faaaffa0badafd71597050c4619","s":"0x633be611e361c63ff5a3030474c9b78aba6ea61e39ee2493849bc6a4f8d4b834","v":27},"action":{"type":"multiSig","signatureChainId":"0x66eee","signatures":[{"r":"0xc09417f1774f101f804df9f0ea95b18cc1a43758b30090033e2c0250503f9952","s":"0x483aa87f96b1db6fa17c9382b47e62f5906a7d2816a0dffec56d60bb0883a0fd","v":27},{"r":"0x884fbaecf92c7a27917d5ff14d1291bbfa458f71c77c2cb591db19c9e9fb2673","s":"0x5ad75edd6875e8e9d4085b122076438ce645b921cdaeea4672bfdc41581ea135","v":27}],"payload":{"multiSigUser":"0xd7cfc58f0aaffa8430a402b85520051e1ba88371","outerSigner":"0xd2552951218cb71adbdb742d2468b60c4423d8e9","action":{"type":"approveAgent","signatureChainId":"0x66eee","hyperliquidChain":"Mainnet","agentAddress":"0x623ba9f544c7b8b327366a518fb6a7d20687f096","agentName":"okto-agent","nonce":1797178198592}}},"nonce":1797178198592}"#;

const SEND_ASSET: &str = r#"{"signature":{"r":"0xe0eae837f9df75edab2eecdd21508201daba2032def17d192ca25182b7e7b3c","s":"0x503107a2b070c3206f36c688f33aa1e390780f842a2ad5a93475d4f3d9c23af0","v":27},"action":{"type":"multiSig","signatureChainId":"0x66eee","signatures":[{"r":"0xcfec08dd15f2278231e3ec22ccd0679227f6403d767ac57462619f6c429aca0","s":"0x1bc66b85c743d3a02a3cd79da6646f8f8eafb84907b0e6b135333ff1e77e77ee","v":27},{"r":"0xd9b1aa46ee29eae365c501aecfccdfcf916e9c7ffc1cff5f516a62c443ec39dc","s":"0x28cc907d2db59fd513a62887a55abd04c89a419fcde02f877838b5ddca7ed596","v":28}],"payload":{"multiSigUser":"0xe6c60d221ff9fe8d5e6e8958d6e13b77c4433c9d","outerSigner":"0x3c582975bc65fa920900beba730a1d65c3406b20","action":{"type":"sendAsset","signatureChainId":"0x66eee","hyperliquidChain":"Mainnet","destination":"0xcC1A4Be5746624dfC37700FB45e3b6F17E1077fF","sourceDex":"spot","destinationDex":"","token":"USDC","amount":"59.149906","fromSubAccount":"","nonce":1797178288968}}},"nonce":1797178288968}"#;

const PERP_DEPLOY: &str = r#"{"signature":{"r":"0xa5765c74a7e81afb98bf90aec56ad58fd5497a7b6c62da108b966d6f84180a68","s":"0x3685156b1c5dfbfc4a51bb50a0c4b6b5ea993db8c5f1f23cffc26a4cdb15477b","v":27},"action":{"type":"multiSig","signatureChainId":"0x66eee","signatures":[{"r":"0x7b624e15cd76656939f21d172c2d9d076dfcf8e2a857ce5fdae86042937586eb","s":"0x61614fed049b67a6903651afb2a56515c8cde169bc66c0d995ab05611c57b63e","v":27},{"r":"0x9dc6dfe583e390a7f36af8c18202ea947f5e892978f3494eedc121c0acf7e2c3","s":"0x32401e92c7004885f7b357a341996e480c9c417a5b2c64cb43d8a27923ceb479","v":28},{"r":"0xa1b93c122780cdccec5ce2a1f22591f70828ba0c2d3b1c83c9e3b1bdf469c764","s":"0x4f06bd775f66844145dbc307161092f2bcb222640bf89a1b2ac8a2c0a81d900","v":28},{"r":"0xbbde47021bd90ba67a67636c60380cb8ea79dfedb6b2475caa33feff59f9903","s":"0x64e24230c08824693b65e42ef5d28b5a41dfabd4be50a033f2aa5f351627481","v":27}],"payload":{"multiSigUser":"0x94757f8dcb4bf73b850195660e959d1105cfedd5","outerSigner":"0x1b19c451ba9afba29865cd4202523629624bfecf","action":{"type":"perpDeploy","setOracle":{"dex":"io","oraclePxs":[["io:AAPL","339.93"],["io:AMD","423.74"],["io:ANTH","2120.6"],["io:CRCL","45.453"],["io:DRAM","40.841"],["io:EWY","141.18"],["io:GOOGL","270.74"],["io:GPRO","0.48635"],["io:INTC","55.039"],["io:IONQ","29.147"],["io:META","690.28"],["io:MU","769.67"],["io:NBIS","86.209"],["io:NVDA","127.84"],["io:NVDL","9.7926"],["io:OAI","1392.6"],["io:PRL","1.6292"],["io:SKHX","917.45"],["io:SNDK","86.97"],["io:SOXL","34.567"],["io:SOXS","48.173"],["io:TCNT","44.729"],["io:XIAOMI","3.0692"]],"markPxs":[[["io:AAPL","339.96"],["io:AMD","423.84"],["io:ANTH","2119.7"],["io:CRCL","45.486"],["io:DRAM","40.845"],["io:EWY","140.83"],["io:GOLD","3730.5"],["io:GOOGL","270.76"],["io:GPRO","0.48227"],["io:INTC","55.05"],["io:IONQ","29.152"],["io:META","690.31"],["io:MU","769.91"],["io:NBIS","86.265"],["io:NVDA","127.82"],["io:NVDL","9.74"],["io:OAI","1394.4"],["io:PRL","1.6332"],["io:SKHX","919.49"],["io:SNDK","87"],["io:SOXL","34.61"],["io:SOXS","47.976"],["io:TCNT","45.06"],["io:U","53.116"],["io:XIAOMI","3.0866"]],[["io:AAPL","339.96"],["io:AMD","423.84"],["io:ANTH","2119.7"],["io:CRCL","45.486"],["io:DRAM","40.845"],["io:EWY","140.83"],["io:GOLD","3730.5"],["io:GOOGL","270.76"],["io:GPRO","0.48227"],["io:INTC","55.05"],["io:IONQ","29.152"],["io:META","690.31"],["io:MU","769.91"],["io:NBIS","86.265"],["io:NVDA","127.82"],["io:NVDL","9.74"],["io:OAI","1394.4"],["io:PRL","1.6332"],["io:SKHX","919.49"],["io:SNDK","87"],["io:SOXL","34.61"],["io:SOXS","47.976"],["io:TCNT","45.06"],["io:U","53.116"],["io:XIAOMI","3.0866"]]],"externalPerpPxs":[["io:AAPL","340.12"],["io:AMD","424"],["io:ANTH","2119.6"],["io:CRCL","45.487"],["io:DRAM","40.865"],["io:EWY","140.83"],["io:GOLD","3730.5"],["io:GOOGL","270.94"],["io:GPRO","0.48217"],["io:INTC","55.086"],["io:IONQ","29.192"],["io:META","690.37"],["io:MU","770.17"],["io:NBIS","86.354"],["io:NVDA","127.93"],["io:NVDL","9.7546"],["io:OAI","1393.9"],["io:PRL","1.6332"],["io:SKHX","919.81"],["io:SNDK","87.03"],["io:SOXL","34.647"],["io:SOXS","47.923"],["io:TCNT","45.09"],["io:U","53.116"],["io:XIAOMI","3.0865"]]}}}},"nonce":1797178419000}"#;

#[test]
fn approve_agent_outer_and_inner() {
    let inner = run(APPROVE_AGENT);
    assert_eq!(inner.len(), 2);
    assert!(inner.iter().all(Option::is_some));
    assert_ne!(inner[0], inner[1]);
}

#[test]
fn send_asset_outer_and_inner() {
    let inner = run(SEND_ASSET);
    assert_eq!(inner.len(), 2);
    assert!(inner.iter().all(Option::is_some));
}

#[test]
fn perp_deploy_l1_outer_and_inner() {
    let inner = run(PERP_DEPLOY);
    assert_eq!(inner.len(), 4);
    assert!(inner.iter().all(Option::is_some));
}

/// A wrong hash recovers a different random address each time. The four inner
/// signers of one deploy are signers of the same account, so a second recorded
/// action of that account must name the same addresses; here the typed and L1
/// examples differ in account, so instead check the L1 path is not accidentally
/// the typed one: tampering with the wrapped action changes every inner signer.
#[test]
fn tampered_payload_changes_inner_signers() {
    let good = run(PERP_DEPLOY);
    let bad = PERP_DEPLOY.replace("\"339.93\"", "\"339.94\"");
    let sa = parse_json(&bad).unwrap();
    let action = sa.get("action").unwrap();
    let nonce = 1_797_178_419_000;
    let inner = recover_multisig_inner(action, nonce, None, None).unwrap();
    assert!(inner.iter().zip(&good).all(|(a, b)| a != b));
}
