// TradingClient: the only API a Mastra trading agent calls. Agent-key signed (L1 action), builder code ALWAYS attached.
// TESTNET ONLY: hlApi and signature source are fixed by config; there is no mainnet switch.
import { ethers } from 'ethers';
import { CONFIG } from './config.js';
import { signL1 } from './trade.js';

const post = async (path, body) => {
  const r = await fetch(CONFIG.hlApi + path, { method:'POST', headers:{'content-type':'application/json'}, body:JSON.stringify(body) });
  const t = await r.text(); let j; try { j = JSON.parse(t); } catch { j = t; } return { http:r.status, body:j };
};
export const info = async (body) => (await post('/info', body)).body;

let metaCache = null;
async function assetOf(coin) {
  metaCache ??= await info({ type:'meta' });
  const i = metaCache.universe.findIndex(u => u.name === coin);
  if (i < 0) throw new Error('unknown perp coin: ' + coin);
  return { idx:i, szDecimals:metaCache.universe[i].szDecimals };
}
// HL rules: price <=5 significant figures and <= (6 - szDecimals) decimals; size rounded to szDecimals.
export function fmtPx(px, szDecimals) {
  const sig = Number(Number(px).toPrecision(5)); const dec = Math.max(0, 6 - szDecimals);
  return String(Number(sig.toFixed(dec)));
}
export const fmtSz = (sz, szDecimals) => String(Number(Number(sz).toFixed(szDecimals)));

export class TradingClient {
  /** @param {{agentKey:string, masterAddress:string, builder?:string, builderFeeTenthsBps?:number, nonce?:()=>number}} o */
  constructor({ agentKey, masterAddress, builder = CONFIG.builderAddress, builderFeeTenthsBps = 1, nonce }) {
    if (!agentKey || !masterAddress) throw new Error('agentKey and masterAddress required');
    if (!(builderFeeTenthsBps >= 0 && builderFeeTenthsBps <= 1)) throw new Error('builder fee above approved minimum (0.001%)');
    this.agent = new ethers.Wallet(agentKey); this.master = masterAddress.toLowerCase();
    this.builder = { b: builder.toLowerCase(), f: builderFeeTenthsBps };
    let last = 0; this.nonce = nonce ?? (() => (last = Math.max(Date.now(), last + 1)));
  }
  get agentAddress() { return this.agent.address; }
  async #send(action) {
    const nonce = this.nonce(); const signature = await signL1(this.agent, action, nonce);
    const r = await post('/exchange', { action, nonce, signature });
    const ok = r.http === 200 && r.body?.status === 'ok';
    const statuses = r.body?.response?.data?.statuses ?? [];
    const err = !ok ? (r.body?.response ?? r.body) : statuses.find(s => s?.error)?.error;
    return { ok: ok && !err, error: err ?? null, statuses, http: r.http };
  }
  /** Limit order. tif: 'Gtc' | 'Ioc' | 'Alo'. Returns {ok, oid, filled, error}. */
  async placeOrder({ coin, side, px, sz, tif = 'Gtc', reduceOnly = false, cloid }) {
    if (!['buy','sell'].includes(side)) throw new Error("side must be 'buy' or 'sell'");
    const { idx, szDecimals } = await assetOf(coin);
    const order = { a:idx, b: side === 'buy', p: fmtPx(px, szDecimals), s: fmtSz(sz, szDecimals), r: !!reduceOnly, t:{ limit:{ tif } } };
    if (Number(order.s) <= 0) throw new Error('size rounds to 0');
    if (cloid) order.c = cloid;
    const action = { type:'order', orders:[order], grouping:'na', builder: this.builder };
    const r = await this.#send(action); const st = r.statuses[0] ?? {};
    return { ...r, request:{ coin, side, px:order.p, sz:order.s, tif, builder:this.builder },
      oid: st.resting?.oid ?? st.filled?.oid ?? null, filled: st.filled ?? null };
  }
  async cancel({ coin, oid }) { const { idx } = await assetOf(coin); return this.#send({ type:'cancel', cancels:[{ a:idx, o:oid }] }); }
  openOrders() { return info({ type:'openOrders', user:this.master }); }
  account() { return info({ type:'clearinghouseState', user:this.master }); }
  async mid(coin) { return Number((await info({ type:'allMids' }))[coin]); }
}
