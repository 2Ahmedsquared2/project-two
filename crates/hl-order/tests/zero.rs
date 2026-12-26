//! Price 0 and size 0 around the signer. Public test key and a fake transport
//! only: nothing here touches a network.
//!
//! Recorded mainnet responses refuse price 0 every time, and accept size 0 on
//! reduce-only orders only (see `docs/ORDER_CLIENT.md`).
#![allow(clippy::expect_used, clippy::unwrap_used)]

use hl_order::{
    Action, ClientError, Decimal8, ExchangeClient, LimitOrder, Network, PxRuleError, SignError,
    Signer, Tif, Transport, TransportError,
};

/// The throwaway public test key used by the goldens. Never a real key.
fn signer() -> Signer {
    let mut k = [0u8; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = [0x01, 0x23, 0x45, 0x67, 0x89][i % 5];
    }
    Signer::from_bytes(&k).expect("key")
}

#[derive(Default)]
struct FakeTransport {
    sent: Vec<String>,
}

impl Transport for FakeTransport {
    fn post(&mut self, _: &str, body: &[u8]) -> Result<Vec<u8>, TransportError> {
        self.sent
            .push(String::from_utf8(body.to_vec()).expect("utf8"));
        Ok(Vec::new())
    }
}

fn d(s: &str) -> Decimal8 {
    Decimal8::parse(s).expect("decimal")
}

fn order(px: &str, sz: &str, reduce_only: bool, tif: Tif) -> Action {
    Action::Order(LimitOrder {
        asset: 0,
        is_buy: true,
        px: d(px),
        sz: d(sz),
        reduce_only,
        tif,
        cloid: None,
    })
}

#[test]
fn a_price_that_is_or_rounds_to_zero_is_an_error() {
    // 0.0500004 becomes 0.05 at 5 significant figures, then ties to 0.
    for px in ["0", "0.04", "0.05", "0.0500004", "0.00000001"] {
        assert_eq!(
            d(px).round_px_perp(5),
            Err(PxRuleError::ZeroPrice),
            "price {px}"
        );
    }
    // Just over half a tick (0.1 for szDecimals 5) still rounds up.
    assert_eq!(d("0.050001").round_px_perp(5), Ok(d("0.1")));
}

#[test]
fn zero_is_not_a_valid_price() {
    for szd in 0..=6 {
        assert!(!d("0").is_valid_px_perp(szd), "szDecimals {szd}");
    }
}

#[test]
fn a_size_that_rounds_to_zero_is_an_error() {
    assert_eq!(d("0.000009").floor_to_lot(5), Err(PxRuleError::BelowOneLot));
    assert_eq!(
        d("0.99999999").floor_to_lot(0),
        Err(PxRuleError::BelowOneLot)
    );
    assert_eq!(d("0.00001").floor_to_lot(5), Ok(d("0.00001")));
    // Nothing was rounded away: 0 is a reduce-only order's "whole position".
    assert_eq!(d("0").floor_to_lot(5), Ok(d("0")));
}

#[test]
fn an_order_with_a_zero_price_is_never_signed_or_sent() {
    let mut client = ExchangeClient::new(FakeTransport::default(), signer(), Network::Testnet);
    for tif in [Tif::Alo, Tif::Gtc, Tif::Ioc] {
        for (sz, reduce_only) in [("1", false), ("1", true), ("0", false), ("0", true)] {
            let action = order("0", sz, reduce_only, tif);
            let got = client.send(&action, 1_700_000_000_001);
            assert!(
                matches!(got, Err(ClientError::Sign(SignError::ZeroPrice))),
                "{action:?}: {got:?}"
            );
        }
    }
    assert_eq!(client.transport().sent, Vec::<String>::new());
}

#[test]
fn a_zero_size_is_never_signed_or_sent_unless_reduce_only() {
    let mut client = ExchangeClient::new(FakeTransport::default(), signer(), Network::Testnet);
    for tif in [Tif::Alo, Tif::Gtc, Tif::Ioc] {
        let got = client.send(&order("30000", "0", false, tif), 1_700_000_000_001);
        assert!(
            matches!(got, Err(ClientError::Sign(SignError::ZeroSize))),
            "{tif:?}: {got:?}"
        );
    }
    assert_eq!(client.transport().sent, Vec::<String>::new());
}

#[test]
fn a_reduce_only_order_may_have_size_zero() {
    let mut client = ExchangeClient::new(FakeTransport::default(), signer(), Network::Testnet);
    for tif in [Tif::Alo, Tif::Gtc, Tif::Ioc] {
        client
            .send(&order("30000", "0", true, tif), 1_700_000_000_001)
            .expect("size 0, reduce-only");
    }
    let sent = &client.transport().sent;
    assert_eq!(sent.len(), 3);
    for body in sent {
        assert!(body.contains(r#""p":"30000","s":"0","r":true"#), "{body}");
    }
}

#[test]
fn the_errors_say_what_is_wrong() {
    assert_eq!(
        PxRuleError::ZeroPrice.to_string(),
        "price is 0 or rounds to 0"
    );
    assert_eq!(
        PxRuleError::BelowOneLot.to_string(),
        "size is below one lot and rounds to 0"
    );
    assert_eq!(SignError::ZeroPrice.to_string(), "order price is 0");
    assert_eq!(
        SignError::ZeroSize.to_string(),
        "order size is 0 and the order is not reduce-only"
    );
}
