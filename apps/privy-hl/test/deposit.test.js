import test from 'node:test'; import assert from 'node:assert/strict';
import { ethers } from 'ethers';
import { buildDepositTx, BRIDGE, USDC2, ARB_SEPOLIA } from '../server/deposit.js';
import { toPrivyPolicy } from '../server/policy.js';
test('deposit tx = USDC2.transfer(testnet bridge, amount) on Arbitrum Sepolia', () => {
  const t = buildDepositTx(5, 6); assert.equal(t.to, USDC2); assert.equal(t.chainId, 421614); assert.equal(t.value, '0x0');
  const [to, amt] = new ethers.Interface(['function transfer(address,uint256)']).decodeFunctionData('transfer', t.data);
  assert.equal(to, BRIDGE); assert.equal(amt, 5_000_000n);
});
test('deposit below 5 USDC refused (would be lost)', () => assert.throws(() => buildDepositTx(4.99, 6)));
test('policy: only on-chain rule is the testnet deposit, pinned to chain/token/bridge/value 0', () => {
  const tx = toPrivyPolicy().rules.filter(r => r.method !== 'eth_signTypedData_v4');
  assert.equal(tx.length, 1); assert.equal(tx[0].action, 'ALLOW'); const c = Object.fromEntries(tx[0].conditions.map(x => [x.field, x.value]));
  assert.deepEqual(c, { chain_id:String(ARB_SEPOLIA.chainId), to:USDC2, value:'0', 'transfer.recipient':BRIDGE });
});
