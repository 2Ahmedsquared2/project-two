import test from 'node:test'; import assert from 'node:assert/strict';
import { MockSigner } from '../server/signer.js';
import { evaluate, toPrivyPolicy } from '../server/policy.js';
import { CONFIG, agentNames } from '../server/config.js';
import { approveBuilderFee, approveAgent, typedData } from '../server/typed.js';
import { doBuilderFee, doAgent } from '../server/onboard.js';
import { ethers } from 'ethers';
const A='0x1111111111111111111111111111111111111111';
test('network is testnet only', () => { assert.equal(CONFIG.network,'Testnet'); assert.match(CONFIG.hlApi,/testnet/); });
test('allows builder fee (ours, min fee)', () => assert.ok(evaluate(approveBuilderFee(1)).allow));
test('denies builder fee: other builder / higher fee / mainnet', () => {
  for (const patch of [{builder:A},{maxFeeRate:'0.01%'},{hyperliquidChain:'Mainnet'}]) {
    const td = approveBuilderFee(1); Object.assign(td.message, patch); assert.equal(evaluate(td).allow,false, JSON.stringify(patch)); }
});
test('allows agent with our naming; denies other names', () => {
  assert.ok(evaluate(approveAgent(A, agentNames()[0], 1)).allow);
  for (const n of ['evil','', 'p2-agent-99', 'p2-']) assert.equal(evaluate(approveAgent(A,n,1)).allow,false,n);
});
test('denies withdrawals/transfers and unknown types', () => {
  for (const p of ['UsdSend','Withdraw','SpotSend','SendAsset']) {
    const pt='HyperliquidTransaction:'+p; const td=typedData(pt,{hyperliquidChain:'Testnet',destination:A,amount:'1',time:1}); assert.equal(evaluate(td).allow,false,p); }
  assert.equal(evaluate(typedData('HyperliquidTransaction:ApproveBuilderFee',{...approveBuilderFee(1).message,extra:1})).allow,false);
  assert.equal(evaluate({domain:{},types:{},primaryType:'Foo',message:{}}).allow,false);
});
test('mock signer signs allowed, refuses denied; signature recovers to wallet', async () => {
  const s = new MockSigner(); const td = approveBuilderFee(5); const sig = await s.signTypedData(td);
  assert.equal(ethers.verifyTypedData(td.domain, td.types, td.message, sig), await s.getAddress());
  const bad = approveBuilderFee(5); bad.message.maxFeeRate='1%';
  await assert.rejects(s.signTypedData(bad), /policy denied/);
});
test('onboarding flow (dry-run) never exposes agent private key', async () => {
  const s = new MockSigner(), agents = new Map();
  const b = await doBuilderFee(s), a = await doAgent(s, agents);
  assert.equal(b.submitted,false); assert.ok(a.agentAddress);
  assert.ok(!JSON.stringify(a).includes(agents.get(a.agentAddress)));
});
test('privy policy JSON: default-deny shape, deny rules, constrained allow rules', () => {
  const p = toPrivyPolicy(); assert.equal(p.chain_type,'ethereum');
  const rules = p.rules.filter(r=>r.method==='eth_signTypedData_v4'); assert.equal(p.rules.length - rules.length, 1); // +1 = deposit rule (deposit.test.js)
  assert.equal(rules.filter(r=>r.action==='DENY').length,4);
  const allow = rules.filter(r=>r.action==='ALLOW'); assert.equal(allow.length,2);
  const fee = allow[0].conditions.find(c=>c.field==='maxFeeRate'); assert.equal(fee.value,'0.001%');
  assert.equal(allow[0].conditions.find(c=>c.field==='builder').value, CONFIG.builderAddress);
  assert.ok(allow[1].conditions.find(c=>c.field==='agentName').value.every(n=>n.startsWith('p2-')));
  assert.ok(allow.every(r=>r.conditions.find(c=>c.field==='hyperliquidChain'||c.field==='chainId')));
});

test('review fixes: non-canonical types/domain, case, missing field, name pool', async () => {
  const td = approveBuilderFee(1); td.types = { 'HyperliquidTransaction:ApproveBuilderFee': [{name:'builder',type:'string'}] }; assert.equal(evaluate(td).allow,false);
  const d2 = approveBuilderFee(1); d2.domain = {...d2.domain, version:'2'}; assert.equal(evaluate(d2).allow,false);
  const c = approveBuilderFee(1); c.message.hyperliquidChain='testnet'; assert.equal(evaluate(c).allow,false);
  const m = approveBuilderFee(1); delete m.message.nonce; assert.equal(evaluate(m).allow,false);
  const s = new MockSigner(), agents = new Map(); for (let i=0;i<CONFIG.agentNameCount;i++) await doAgent(s, agents);
  await assert.rejects(doAgent(s, agents), /exhausted/);
});
import { orderAction, signL1, l1Hash } from '../server/trade.js';
test('agent order: builder code attached at min fee, signature recovers to agent, testnet source', async () => {
  const w = ethers.Wallet.createRandom(); const a = orderAction(3, true, '50000', '0.00024');
  assert.deepEqual(a.builder, { b: CONFIG.builderAddress, f: 1 });
  const sig = await signL1(w, a, 123); const cid = l1Hash(a, 123);
  const rec = ethers.verifyTypedData({name:'Exchange',version:'1',chainId:1337,verifyingContract:ethers.ZeroAddress},{Agent:[{name:'source',type:'string'},{name:'connectionId',type:'bytes32'}]},{source:'b',connectionId:cid}, ethers.Signature.from(sig).serialized);
  assert.equal(rec, w.address); assert.equal(l1Hash(a,123), l1Hash(a,123)); assert.notEqual(l1Hash(a,124), cid);
});
