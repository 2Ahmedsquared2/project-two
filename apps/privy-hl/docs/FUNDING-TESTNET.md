# Funding a wallet on Hyperliquid TESTNET (Arbitrum Sepolia bridge)
Testnet tokens only, no real funds.
1. Copy the wallet address shown in the app (Privy embedded wallet).
2. Send it a little **Arbitrum Sepolia ETH** for gas (any Arbitrum Sepolia faucet; needs a human/captcha).
3. Send it **≥ 5 testnet USDC** = `USDC2` `0x1baAbB04529D43a73232B713C0FE471f7c7334d5` on Arbitrum Sepolia (from the HL testnet faucet flow or a team wallet that holds USDC2). Less than 5 is lost by the bridge.
4. In the app click **Check balances**, then **Deposit to HL testnet**: the wallet calls `USDC2.transfer(0x08cfc1B6b2dCF36A1480b99353A354AA8AC56f89, amount)`. Credited to the same address on HL testnet in ~1 min.
5. Then: Approve builder fee -> Approve agent -> Place + cancel test order.

Shortcut: any funded HL testnet account can `usdSend` testnet USDC straight to the address on app.hyperliquid-testnet.xyz (no bridge). Note the HL faucet (`/drip`) only pays addresses that once deposited on mainnet.
The builder address (placeholder, fresh testnet wallet `0xeA3E…D039`) may also need an HL testnet balance for the builder code to be accepted; HL requires builders to hold ≥100 USDC in perps on mainnet.
Privy policy: the deposit transfer is the ONLY on-chain transaction the wallet may send (chain 421614, to USDC2, value 0, recipient = bridge).
