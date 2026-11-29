import test from 'node:test'; import assert from 'node:assert/strict';
import { ethers } from 'ethers';
import { TradingClient, fmtPx, fmtSz } from '../server/tradingClient.js';
import { signL1 } from '../server/trade.js';
import { CONFIG } from '../server/config.js';
const key = '0x' + '11'.repeat(32);
test('price/size formatting follows HL tick rules', () => {
  assert.equal(fmtPx(43123.456, 5), '43123'); assert.equal(fmtPx(0.0123456, 0), '0.012346');
  assert.equal(fmtPx(3001.37, 4), '3001.4'); assert.equal(fmtSz(0.000123456, 5), '0.00012');
});
test('rejects builder fee above approved minimum', () => {
  assert.throws(() => new TradingClient({ agentKey:key, masterAddress:'0x'+'22'.repeat(20), builderFeeTenthsBps:2 }));
});
test('nonces strictly increase', () => { const c = new TradingClient({ agentKey:key, masterAddress:'0x'+'22'.repeat(20) });
  const a = c.nonce(), b = c.nonce(); assert.ok(b > a); });
test('agent L1 signature matches official hyperliquid-python-sdk (testnet)', async () => {
  // vector: hyperliquid-python-sdk sign_l1_action(Account(0x11..11), action, None, 1700000000000, None, is_mainnet=False)
  const action = { type:'order', orders:[{ a:3, b:true, p:'43123', s:'0.0003', r:false, t:{ limit:{ tif:'Gtc' } } }], grouping:'na',
    builder:{ b:'0xea3e3e968bdc0cfc03bece693de2ca4afae0d039', f:1 } };
  const sig = await signL1(new ethers.Wallet(key), action, 1700000000000);
  assert.deepEqual(sig, { r:'0x67527de076f486cdccd21dd5956512df8fd0d0822910690dcf37bce6acc9f773', s:'0x4229513ef34825b8bd0efa98f216729a178a648b0e6af44130e8bb2bb119acdb', v:28 });
});
test('testnet only', () => assert.match(CONFIG.hlApi, /testnet/));
