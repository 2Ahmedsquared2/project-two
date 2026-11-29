import http from 'node:http'; import fs from 'node:fs'; import path from 'node:path'; import { fileURLToPath } from 'node:url';
import { CONFIG, agentNames } from './config.js';
import { MockSigner, PrivySigner } from './signer.js';
import { doBuilderFee, doAgent } from './onboard.js';
import { toPrivyPolicy } from './policy.js';
import { balance } from './trade.js';
import { TradingClient } from './tradingClient.js';
import { depositStatus, buildDepositTx } from './deposit.js';

const APP_ID = process.env.PRIVY_APP_ID || 'cmwwts63p00y50hkw5utstd7n', SECRET = process.env.PRIVY_APP_SECRET;
const LIVE = !!(APP_ID && SECRET);
const dist = path.join(path.dirname(fileURLToPath(import.meta.url)), '../client/dist');
const sessions = new Map(); // sid -> {signer, agents, status}
const DB = path.join(path.dirname(fileURLToPath(import.meta.url)), '../data.json'); // ids/addresses only, no secrets
const db = fs.existsSync(DB) ? JSON.parse(fs.readFileSync(DB,'utf8')) : { wallets:{} };
const save = () => fs.writeFileSync(DB, JSON.stringify(db));

async function verifyUser(req) { // live: verify Privy access token. mock: session cookie-less id header
  const tok = (req.headers.authorization||'').replace('Bearer ','');
  if (!LIVE) return { userId: 'mock-user' };
  const { PrivyClient } = await import('@privy-io/server-auth');
  const c = new PrivyClient(APP_ID, SECRET); const claims = await c.verifyAuthToken(tok); return { userId: claims.userId };
}
async function getSession(req) {
  const { userId } = await verifyUser(req);
  if (!sessions.has(userId)) {
    let signer;
    if (LIVE) {
      const w = db.wallets[userId];
      if (w) signer = new PrivySigner({ appId:APP_ID, appSecret:SECRET, walletId:w.id, address:w.address });
      else if (db.reserved) { const r = db.reserved; delete db.reserved; // pre-created wallet Ahmed funds before first login
        signer = new PrivySigner({ appId:APP_ID, appSecret:SECRET, walletId:r.id, address:r.address }); db.wallets[userId] = r; save(); }
      else { db.policyId ??= await PrivySigner.createPolicy(APP_ID, SECRET); signer = await PrivySigner.createWallet(APP_ID, SECRET, db.policyId); // app-owned wallet, policy attached
        db.wallets[userId] = { id:signer.walletId, address:signer.address }; save(); }
    }
    else signer = new MockSigner();
    sessions.set(userId, { signer, agents:new Map(), status:{ builderFee:null, agents:[] } });
  }
  return sessions.get(userId);
}
const send = (res, code, obj) => { res.writeHead(code, {'content-type':'application/json'}); res.end(JSON.stringify(obj)); };
const strip = (r) => ({ response:r.response, submitted:r.submitted, note:r.note, http:r.http, response:r.response, signature:r.signature?.slice(0,12)+'…' });

http.createServer(async (req, res) => {
  try {
    const u = new URL(req.url, 'http://x');
    if (u.pathname === '/api/config') return send(res,200,{ mode: LIVE?'privy':'mock', appId: LIVE?APP_ID:null, network:CONFIG.network, builder:CONFIG.builderAddress, maxFeeRate:CONFIG.maxFeeRate, agentNames:agentNames(), submit:CONFIG.submit });
    if (u.pathname === '/api/policy') return send(res,200,toPrivyPolicy());
    if (u.pathname.startsWith('/api/')) {
      const s = await getSession(req);
      const wallet = await s.signer.getAddress();
      if (u.pathname === '/api/status') return send(res,200,{ provider:s.signer.providerName, wallet, ...s.status });
      if (u.pathname === '/api/balance') return send(res,200,{ wallet, ...(await balance(wallet)), faucet:'https://app.hyperliquid-testnet.xyz/drip', steps:[
        'Testnet faucet (1000 mock USDC) requires the address to have made a mainnet deposit before; if this wallet has not, it is refused.',
        'Alternative: send testnet USDC to this address from another funded testnet account (Perps > Send / usdSend on app.hyperliquid-testnet.xyz), or deposit via the testnet bridge (Arbitrum Sepolia USDC).',
        'Then click Refresh balance; trading needs accountValue >= ~$12 plus the builder address needs its own balance for the builder code to be accepted.'] });
      if (u.pathname === '/api/deposit-status') return send(res,200,await depositStatus(wallet));
      if (req.method !== 'POST') return send(res,405,{error:'POST'});
      if (u.pathname === '/api/builder-fee') { s.status.builderFee = strip(await doBuilderFee(s.signer)); return send(res,200,s.status.builderFee); }
      if (u.pathname === '/api/agent') { const a = await doAgent(s.signer, s.agents); s.status.agents.push({ agentAddress:a.agentAddress, agentName:a.agentName, ...strip(a) }); return send(res,200,s.status.agents.at(-1)); }
      if (u.pathname === '/api/deposit') { const st = await depositStatus(wallet); if (!st.canDeposit) return send(res,400,{error:`need >= 5 testnet USDC2 and some Sepolia ETH on Arbitrum Sepolia (have ${st.usdc2} USDC2, ${st.sepoliaEth} ETH)`});
        const hash = await s.signer.sendTransaction(buildDepositTx(Math.floor(st.usdc2), st.decimals)); return send(res,200,{ hash, explorer:'https://sepolia.arbiscan.io/tx/'+hash }); }
      if (u.pathname === '/api/trade') { const k = [...s.agents.values()].at(-1); if (!k) return send(res,400,{error:'approve an agent first'});
        const tc = new TradingClient({ agentKey:k, masterAddress:wallet }); const mid = await tc.mid('BTC');
        const order = await tc.placeOrder({ coin:'BTC', side:'buy', px: mid*0.5, sz: 12/(mid*0.5) }); // ~$12 resting buy at 50% of mid: will not fill
        const cancel = order.oid ? await tc.cancel({ coin:'BTC', oid:order.oid }) : null; return send(res,200,{ order, cancel }); }
      if (u.pathname === '/api/try-withdraw') { // demo: proves policy denies money movement
        const { typedData } = await import('./typed.js');
        try { await s.signer.signTypedData(typedData('HyperliquidTransaction:Withdraw',{hyperliquidChain:'Testnet',destination:'0x1111111111111111111111111111111111111111',amount:'1',time:Date.now()})); return send(res,200,{denied:false}); }
        catch (e) { return send(res,200,{denied:true, reason:e.message}); }
      }
      return send(res,404,{error:'not found'});
    }
    let f = path.join(dist, u.pathname === '/' ? 'index.html' : u.pathname);
    if (!f.startsWith(dist) || !fs.existsSync(f)) f = path.join(dist,'index.html');
    const ext = path.extname(f); res.writeHead(200,{'content-type':{'.html':'text/html','.js':'text/javascript','.css':'text/css'}[ext]||'application/octet-stream'}); res.end(fs.readFileSync(f));
  } catch (e) { send(res,500,{error:e.message}); } // never include secrets in errors
}).listen(process.env.PORT||5174, () => console.log(`privy-hl ${LIVE?'LIVE-PRIVY':'MOCK'} ${CONFIG.network} on :${process.env.PORT||5174}`));
