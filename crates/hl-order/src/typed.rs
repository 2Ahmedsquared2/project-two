//! The signer of a typed-data action, from its signature.
//!
//! Actions that carry a `signatureChainId` (transfers, withdrawals, approvals,
//! staking) are signed as EIP-712 typed data in the domain
//! `{name "HyperliquidSignTransaction", version "1", chainId = signatureChainId,
//! verifyingContract 0}`, over a struct named `HyperliquidTransaction:<Name>`
//! whose fields are the action's own, in the SDK's order. Reading only: nothing
//! here signs.

use sha3::{Digest, Keccak256};

use crate::ordered::Json;
use crate::recover::recover;
use crate::signing::{keccak, Signature};

/// How one struct field is encoded in the hash.
#[derive(Clone, Copy)]
enum Ty {
    Str,
    Address,
    Uint,
    Bool,
    Bytes,
    /// A string the chain records in one letter but signs spelled out.
    Abstraction,
}

impl Ty {
    const fn name(self, width: &'static str) -> &'static str {
        match self {
            Ty::Str | Ty::Abstraction => "string",
            Ty::Address => "address",
            Ty::Uint => width,
            Ty::Bool => "bool",
            Ty::Bytes => "bytes",
        }
    }
}

use Ty::{Abstraction, Address, Bool, Bytes, Str, Uint};

const U64: &str = "uint64";
const CHAIN: (&str, Ty, &str) = ("hyperliquidChain", Str, "");

/// `(action type, struct name, fields as (key, type, solidity uint width))`. Every
/// struct starts with `hyperliquidChain`; the SDK's `*_SIGN_TYPES`.
type Fields = &'static [(&'static str, Ty, &'static str)];

#[allow(clippy::too_many_lines)] // a table of field lists, one arm per kind
fn layout(kind: &str) -> Option<(&'static str, Fields)> {
    Some(match kind {
        "usdSend" => (
            "UsdSend",
            &[
                CHAIN,
                ("destination", Str, ""),
                ("amount", Str, ""),
                ("time", Uint, U64),
            ],
        ),
        "withdraw3" => (
            "Withdraw",
            &[
                CHAIN,
                ("destination", Str, ""),
                ("amount", Str, ""),
                ("time", Uint, U64),
            ],
        ),
        "spotSend" => (
            "SpotSend",
            &[
                CHAIN,
                ("destination", Str, ""),
                ("token", Str, ""),
                ("amount", Str, ""),
                ("time", Uint, U64),
            ],
        ),
        "usdClassTransfer" => (
            "UsdClassTransfer",
            &[
                CHAIN,
                ("amount", Str, ""),
                ("toPerp", Bool, ""),
                ("nonce", Uint, U64),
            ],
        ),
        "sendAsset" => (
            "SendAsset",
            &[
                CHAIN,
                ("destination", Str, ""),
                ("sourceDex", Str, ""),
                ("destinationDex", Str, ""),
                ("token", Str, ""),
                ("amount", Str, ""),
                ("fromSubAccount", Str, ""),
                ("nonce", Uint, U64),
            ],
        ),
        "approveAgent" => (
            "ApproveAgent",
            &[
                CHAIN,
                ("agentAddress", Address, ""),
                ("agentName", Str, ""),
                ("nonce", Uint, U64),
            ],
        ),
        "approveBuilderFee" => (
            "ApproveBuilderFee",
            &[
                CHAIN,
                ("maxFeeRate", Str, ""),
                ("builder", Address, ""),
                ("nonce", Uint, U64),
            ],
        ),
        "userSetAbstraction" => (
            "UserSetAbstraction",
            &[
                CHAIN,
                ("user", Address, ""),
                ("abstraction", Abstraction, ""),
                ("nonce", Uint, U64),
            ],
        ),
        "userDexAbstraction" => (
            "UserDexAbstraction",
            &[
                CHAIN,
                ("user", Address, ""),
                ("enabled", Bool, ""),
                ("nonce", Uint, U64),
            ],
        ),
        "tokenDelegate" => (
            "TokenDelegate",
            &[
                CHAIN,
                ("validator", Address, ""),
                ("wei", Uint, U64),
                ("isUndelegate", Bool, ""),
                ("nonce", Uint, U64),
            ],
        ),
        "cDeposit" => (
            "CDeposit",
            &[CHAIN, ("wei", Uint, U64), ("nonce", Uint, U64)],
        ),
        "cWithdraw" => (
            "CWithdraw",
            &[CHAIN, ("wei", Uint, U64), ("nonce", Uint, U64)],
        ),
        "convertToMultiSigUser" => (
            "ConvertToMultiSigUser",
            &[CHAIN, ("signers", Str, ""), ("nonce", Uint, U64)],
        ),
        "linkStakingUser" => (
            "LinkStakingUser",
            &[
                CHAIN,
                ("user", Address, ""),
                ("isFinalize", Bool, ""),
                ("nonce", Uint, U64),
            ],
        ),
        "sendToEvmWithData" => (
            "SendToEvmWithData",
            &[
                CHAIN,
                ("token", Str, ""),
                ("amount", Str, ""),
                ("sourceDex", Str, ""),
                ("destinationRecipient", Str, ""),
                ("addressEncoding", Str, ""),
                ("destinationChainId", Uint, "uint32"),
                ("gasLimit", Uint, "uint64"),
                ("data", Bytes, ""),
                ("nonce", Uint, U64),
            ],
        ),
        _ => return None,
    })
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.strip_prefix("0x")?;
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// One field's 32-byte word.
fn word(ty: Ty, value: &Json) -> Option<[u8; 32]> {
    let mut w = [0u8; 32];
    match (ty, value) {
        (Ty::Str, Json::Str(s)) => w = keccak(s.as_bytes()),
        // The SDK signs a missing optional string (an agent with no name) as "".
        (Ty::Str, Json::Null) => w = keccak(b""),
        (Ty::Address, Json::Str(s)) => {
            let b = unhex(s).filter(|b| b.len() == 20)?;
            w[12..].copy_from_slice(&b);
        }
        (Ty::Uint, Json::Uint(n)) => w[24..].copy_from_slice(&n.to_be_bytes()),
        (Ty::Bool, Json::Bool(b)) => w[31] = u8::from(*b),
        // The block holds "u"; the signed text is "unifiedAccount" (checked on 1,000+
        // recorded actions). "i" is the one other letter on the files; "p" is the
        // third SDK value, not seen in the files.
        (Ty::Abstraction, Json::Str(s)) => {
            w = keccak(match s.as_str() {
                "u" => b"unifiedAccount".as_slice(),
                "i" => b"disabled",
                "p" => b"portfolioMargin",
                other => other.as_bytes(),
            });
        }
        (Ty::Bytes, Json::Str(s)) => w = keccak(&unhex(s)?),
        _ => return None,
    }
    Some(w)
}

/// The EIP-712 digest of a `HyperliquidTransaction:<name>` struct in the
/// `HyperliquidSignTransaction` domain; `fields` are `(key, solidity type, word)`.
pub(crate) fn digest(name: &str, chain_id: u64, fields: &[(&str, &str, [u8; 32])]) -> [u8; 32] {
    let mut ty = format!("HyperliquidTransaction:{name}(");
    let mut st = Keccak256::new();
    let mut words = Vec::with_capacity(fields.len());
    for (i, (key, solidity, w)) in fields.iter().enumerate() {
        if i > 0 {
            ty.push(',');
        }
        ty.push_str(solidity);
        ty.push(' ');
        ty.push_str(key);
        words.push(*w);
    }
    ty.push(')');
    st.update(keccak(ty.as_bytes()));
    for w in &words {
        st.update(w);
    }
    let struct_hash: [u8; 32] = st.finalize().into();

    let mut dom = Keccak256::new();
    dom.update(keccak(
        b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)",
    ));
    dom.update(keccak(b"HyperliquidSignTransaction"));
    dom.update(keccak(b"1"));
    let mut c = [0u8; 32];
    c[24..].copy_from_slice(&chain_id.to_be_bytes());
    dom.update(c);
    dom.update([0u8; 32]);
    let domain: [u8; 32] = dom.finalize().into();

    let mut d = Keccak256::new();
    d.update([0x19, 0x01]);
    d.update(domain);
    d.update(struct_hash);
    d.finalize().into()
}

/// The word of an address given as hex text.
pub(crate) fn address_word(s: &str) -> Option<[u8; 32]> {
    let b = unhex(s).filter(|b| b.len() == 20)?;
    let mut w = [0u8; 32];
    w[12..].copy_from_slice(&b);
    Some(w)
}

pub(crate) fn chain_id_of(action: &Json) -> Option<u64> {
    u64::from_str_radix(
        action
            .get("signatureChainId")?
            .as_str()?
            .strip_prefix("0x")?,
        16,
    )
    .ok()
}

/// The signer of a typed-data action. `None` when the action is not one of the
/// kinds with a known field list, a field is missing or has the wrong form, the
/// `signatureChainId` is no hex number, or `sig` is no signature.
#[must_use]
pub fn recover_typed(action: &Json, sig: &Signature) -> Option<[u8; 20]> {
    recover_typed_in(action, None, sig)
}

/// As [`recover_typed`]; `multi_sig` is `(multiSigUser, outerSigner)` for an
/// action wrapped in a multi-sig envelope: the SDK adds both as address fields
/// right after `hyperliquidChain`.
pub(crate) fn recover_typed_in(
    action: &Json,
    multi_sig: Option<(&str, &str)>,
    sig: &Signature,
) -> Option<[u8; 20]> {
    let kind = action.get("type")?.as_str()?;
    let (name, fields) = layout(kind)?;
    let chain_id = chain_id_of(action)?;
    let mut out: Vec<(&str, &str, [u8; 32])> = Vec::with_capacity(fields.len() + 2);
    for (i, (key, t, width)) in fields.iter().enumerate() {
        out.push((key, t.name(width), word(*t, action.get(key)?)?));
        if i == 0 {
            if let Some((user, outer)) = multi_sig {
                out.push(("payloadMultiSigUser", "address", address_word(user)?));
                out.push(("outerSigner", "address", address_word(outer)?));
            }
        }
    }
    recover(&digest(name, chain_id, &out), sig)
}
