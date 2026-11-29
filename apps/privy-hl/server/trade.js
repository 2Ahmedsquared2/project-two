// Agent-key-signed order on Hyperliquid TESTNET with our builder code attached. Uses L1-action signing (phantom agent).
import { ethers } from 'ethers';
import { encode } from '@msgpack/msgpack';
import { CONFIG } from './config.js';

const info = async (body) => (await fetch(CONFIG.hlApi + '/info', { method:'POST', headers:{'content-type':'application/json'}, body:JSON.stringify(body) })).json();
export const balance = async (address) => { const s = await info({ type:'clearinghouseState', user:address }); return { accountValue: s?.marginSummary?.accountValue ?? '0', withdrawable: s?.withdrawable ?? '0' }; };
const fmtPx = (x) => { let s = Number(x.toPrecision(5)).toString(); return s.includes('e') ? Number(s).toFixed(2) : s; };

export function l1Hash(action, nonce) {
  const n = new Uint8Array(8); new DataView(n.buffer).setBigUint64(0, BigInt(nonce));
  return ethers.keccak256(ethers.concat([encode(action), n, new Uint8Array([0])]));
}
export async function signL1(agentWallet, action, nonce) {
  const connectionId = l1Hash(action, nonce);
  const sig = await agentWallet.signTypedData(
    { name:'Exchange', version:'1', chainId:1337, verifyingContract:'0x0000000000000000000000000000000000000000' },
    { Agent:[{name:'source',type:'string'},{name:'connectionId',type:'bytes32'}] },
    { source: CONFIG.network === 'Testnet' ? 'b' : 'a', connectionId });  // network is hard-wired to Testnet
  const s = ethers.Signature.from(sig); return { r:s.r, s:s.s, v:s.v };
}
export function orderAction(assetIdx, isBuy, px, sz) {
  return { type:'order', orders:[{ a:assetIdx, b:isBuy, p:px, s:sz, r:false, t:{ limit:{ tif:'Gtc' } } }], grouping:'na',
           builder:{ b: CONFIG.builderAddress, f: 1 } };   // f in tenths of a bp: 1 = 0.001%
}
// Tiny resting limit buy at 50% of mid (will not fill). Needs: funded testnet account + approved agent + approved builder fee.
export async function placeTestOrder(agentPrivateKey, masterAddress) {
  const mids = await info({ type:'allMids' }); const px = fmtPx(parseFloat(mids.BTC) * 0.5);
  const meta = await info({ type:'meta' }); const idx = meta.universe.findIndex(u => u.name === 'BTC');
  const sz = (12 / parseFloat(px)).toFixed(5);  // ~ $12 notional (exchange min is $10)
  const action = orderAction(idx, true, px, sz); const nonce = Date.now();
  const signature = await signL1(new ethers.Wallet(agentPrivateKey), action, nonce);
  const r = await fetch(CONFIG.hlApi + '/exchange', { method:'POST', headers:{'content-type':'application/json'}, body:JSON.stringify({ action, nonce, signature }) });
  return { sentFor: masterAddress, order:{ coin:'BTC', side:'buy', px, sz, builder:action.builder }, http:r.status, response: await r.text() };
}
