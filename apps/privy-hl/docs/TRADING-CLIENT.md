# TradingClient (for the Mastra trading agent) — TESTNET ONLY

`server/tradingClient.js`. Signs with the **agent key** (never the user's Privy wallet), always attaches our builder code at 0.001% (`builder:{b, f:1}`), talks only to `api.hyperliquid-testnet.xyz`.

```js
const tc = new TradingClient({ agentKey, masterAddress });      // agentKey stays server-side
await tc.placeOrder({ coin:'BTC', side:'buy', px:60000, sz:0.001, tif:'Gtc' }); // -> {ok, oid, filled, error, request}
await tc.cancel({ coin:'BTC', oid });                             // -> {ok, error}
await tc.openOrders(); await tc.account(); await tc.mid('BTC');
```
Prices/sizes are rounded to HL tick/lot rules. Fee above 0.001% is refused in the constructor.

Mastra tool wrapper (sketch):
```ts
createTool({ id:'place_order', inputSchema: z.object({ coin:z.string(), side:z.enum(['buy','sell']), px:z.number(), sz:z.number() }),
  execute: async ({ context }) => tc.placeOrder(context) })
```
Guardrails still owed before any real use: max notional / position limits, kill switch, per-agent rate limit. These are not in the client (CTO: risk limits must not sit in a cheap or LLM path).
