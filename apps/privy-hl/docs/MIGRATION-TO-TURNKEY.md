# Migrating Privy -> Turnkey (note)

## Design
App code touches the wallet only via `WalletSigner` (`server/signer.js`): `getAddress()` and `signTypedData(typedData)`.
Policy lives in one provider-neutral spec (`server/policy.js` SPEC) plus `toPrivyPolicy()`. Turnkey = add `TurnkeySigner` and `toTurnkeyPolicy()` (Turnkey policy language, EIP-712 conditions); `onboard.js`, typed-data builders, HL submission and UI are unchanged.

## What moves
- Signer implementation + policy translation (new files, ~1 day).
- Login/auth: Privy React SDK + `verifyAuthToken` -> Turnkey auth (email/passkey/OAuth) and its session verification.
- Per-user wallet creation (Turnkey sub-organization per user, with root quorum = user).

## What users must redo
- Log in again (new auth provider).
- **New wallet = new address.** Hyperliquid accounts are keyed by address, and neither provider lets an embedded wallet be imported by the other without an explicit key export/import. Unless we export the private key from Privy and import it into Turnkey (possible only if the user is the key owner / export is enabled, and exposes the key during transit), users get a fresh address and must re-fund/re-onboard. Recommend: new address, user moves funds themselves (we have no withdraw power by design).
- Re-approve builder fee and re-approve agent keys (approvals are per user address).
- Existing agent keys on the old address stop being usable for the new account.

## Decide before production (Ahmed)
Key export policy; whether to support export->import migration; confirm both providers can express our rules (agent-name allowlist uses `in` on a fixed set).

## Added 2026-11-29
- Login is our own UI on Privy headless hooks (`useLoginWithEmail`, `useLoginWithOAuth`) — moving means re-pointing those two calls to Turnkey's email/OAuth auth; screens stay.
- Policy now has one on-chain ALLOW (testnet deposit: USDC2.transfer -> HL testnet bridge, chain 421614, value 0). Turnkey equivalent: `eth.tx.to == USDC2 && eth.tx.data` recipient check — needs re-testing there.
- `TradingClient` (agent-key signing) is provider-independent: unchanged by a migration, but agents must be re-approved for the new address.
