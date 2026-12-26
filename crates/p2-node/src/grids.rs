//! The `--grids` file, built from saved answers of Hyperliquid's public info
//! endpoint. Nothing is guessed: an answer that is missing is an error, so no
//! asset the native books use can silently lack a grid.
//!
//! Rules, from Hyperliquid's public docs:
//! - asset ids: <https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/asset-ids>
//!   (perp = index in `meta.universe`; spot = `10000 + spotMeta.universe[].index`;
//!   builder-deployed perp = `100000 + perp_dex_index * 10000 + index_in_meta`).
//! - price decimals: <https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/tick-and-lot-size>
//!   (`MAX_DECIMALS - szDecimals`, `MAX_DECIMALS` 6 for perps and 8 for spot).
//! - info bodies: <https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint/perpetuals>
//!   (`meta` with an optional `dex`, `perpDexs`) and `spotMeta`.
//!
//! The answers to save, sent as POST bodies to the info endpoint:
//! 1. `{"type":"meta"}` (first perp dex)
//! 2. `{"type":"spotMeta"}`
//! 3. `{"type":"perpDexs"}` (first element `null`, then one object per dex)
//! 4. for every dex named in 3: `{"type":"meta","dex":"<name>"}`
//!
//! Coin names: perps as in `meta`; spot as `spotMeta.universe[].name`
//! (`PURR/USDC`, `@107`); builder perps `dex:COIN`. The index of a dex is its
//! position in the `perpDexs` answer (the `null` first dex is 0).

use serde::Deserialize;

use crate::hl_exec_engine::{validate_grids, AssetGrid};

#[derive(Deserialize)]
struct Meta {
    universe: Vec<PerpAsset>,
}

#[derive(Deserialize)]
struct PerpAsset {
    name: String,
    #[serde(rename = "szDecimals")]
    sz_decimals: u32,
}

#[derive(Deserialize)]
struct SpotMeta {
    universe: Vec<SpotPair>,
    tokens: Vec<SpotToken>,
}

#[derive(Deserialize)]
struct SpotPair {
    name: String,
    index: u32,
    tokens: Vec<u32>,
}

#[derive(Deserialize)]
struct SpotToken {
    index: u32,
    #[serde(rename = "szDecimals")]
    sz_decimals: u32,
}

#[derive(Deserialize)]
struct Dex {
    name: String,
}

fn px_decimals(coin: &str, max: u32, sz: u32) -> Result<u32, String> {
    max.checked_sub(sz)
        .ok_or_else(|| format!("{coin}: szDecimals {sz} is above {max}, no price decimals left"))
}

/// Every grid, perps then spot then each builder dex in `perpDexs` order.
/// `dex_metas` holds (dex name, `meta` answer for that dex).
///
/// # Errors
/// A malformed answer; a dex in `perp_dexs` with no entry in `dex_metas`, or an
/// entry for a dex that is not listed; a spot pair whose token is not in
/// `spotMeta.tokens`; `szDecimals` above the price budget; duplicates.
pub fn build(
    meta: &str,
    spot_meta: &str,
    perp_dexs: &str,
    dex_metas: &[(String, String)],
) -> Result<Vec<AssetGrid>, String> {
    let mut out = Vec::new();
    let perps: Meta = serde_json::from_str(meta).map_err(|e| format!("meta: {e}"))?;
    for (i, p) in perps.universe.iter().enumerate() {
        out.push(AssetGrid {
            asset: u32::try_from(i).map_err(|_| "meta: too many assets".to_owned())?,
            coin: p.name.clone(),
            px_decimals: px_decimals(&p.name, 6, p.sz_decimals)?,
            sz_decimals: p.sz_decimals,
            usdc_quote: false,
        });
    }
    let spot: SpotMeta = serde_json::from_str(spot_meta).map_err(|e| format!("spotMeta: {e}"))?;
    for pair in &spot.universe {
        let base = pair
            .tokens
            .first()
            .ok_or_else(|| format!("spot {}: no tokens", pair.name))?;
        let token = spot
            .tokens
            .iter()
            .find(|t| t.index == *base)
            .ok_or_else(|| format!("spot {}: token {base} is not in spotMeta.tokens", pair.name))?;
        out.push(AssetGrid {
            asset: pair
                .index
                .checked_add(10_000)
                .ok_or_else(|| format!("spot {}: index overflow", pair.name))?,
            coin: pair.name.clone(),
            px_decimals: px_decimals(&pair.name, 8, token.sz_decimals)?,
            sz_decimals: token.sz_decimals,
            // Token 0 is USDC.
            usdc_quote: pair.tokens.get(1) == Some(&0),
        });
    }
    let dexs: Vec<Option<Dex>> =
        serde_json::from_str(perp_dexs).map_err(|e| format!("perpDexs: {e}"))?;
    if !matches!(dexs.first(), Some(None)) {
        return Err("perpDexs: the first element must be null (the first perp dex)".to_owned());
    }
    let mut named = Vec::new();
    for (idx, d) in dexs.iter().enumerate().skip(1) {
        let Some(d) = d else {
            return Err(format!("perpDexs: element {idx} is null"));
        };
        named.push((idx, d.name.as_str()));
    }
    for (given, _) in dex_metas {
        if !named.iter().any(|(_, n)| n == given) {
            return Err(format!("--dex-meta {given}: not a dex in perpDexs"));
        }
    }
    for (idx, name) in named {
        let text = dex_metas
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, t)| t)
            .ok_or_else(|| {
                format!("perpDexs lists dex {name} but no meta answer was saved for it (--dex-meta {name}=FILE)")
            })?;
        let m: Meta = serde_json::from_str(text).map_err(|e| format!("meta dex {name}: {e}"))?;
        for (i, p) in m.universe.iter().enumerate() {
            let coin = if p.name.starts_with(&format!("{name}:")) {
                p.name.clone()
            } else {
                format!("{name}:{}", p.name)
            };
            let asset = u32::try_from(idx * 10_000 + i)
                .ok()
                .and_then(|x| x.checked_add(100_000))
                .ok_or_else(|| format!("{coin}: asset id overflow"))?;
            out.push(AssetGrid {
                asset,
                px_decimals: px_decimals(&coin, 6, p.sz_decimals)?,
                coin,
                sz_decimals: p.sz_decimals,
                usdc_quote: false,
            });
        }
    }
    validate_grids(&out)?;
    Ok(out)
}

/// The coins of `books` (an l4 snapshot) that have no grid.
#[must_use]
pub fn missing<'a>(grids: &[AssetGrid], coins: impl Iterator<Item = &'a str>) -> Vec<String> {
    coins
        .filter(|c| !grids.iter().any(|g| g.coin == *c))
        .map(str::to_owned)
        .collect()
}
