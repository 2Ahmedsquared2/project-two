import React, { useEffect, useState, useCallback } from 'react';
import { createRoot } from 'react-dom/client';
import { PrivyProvider, usePrivy, useLoginWithEmail, useLoginWithOAuth } from '@privy-io/react-auth';

const css = `body{font:15px system-ui;margin:0;background:#0f1115;color:#e6e6e6}main{max-width:680px;margin:32px auto;padding:0 16px}
.card{background:#181b22;border:1px solid #2a2f3a;border-radius:10px;padding:16px;margin:12px 0}button{background:#3b82f6;color:#fff;border:0;border-radius:6px;padding:8px 14px;cursor:pointer;margin-right:8px}button:disabled{opacity:.4}
code{background:#0b0d11;padding:2px 5px;border-radius:4px;word-break:break-all}.ok{color:#4ade80}input{background:#0b0d11;color:#e6e6e6;border:1px solid #2a2f3a;border-radius:6px;padding:8px 10px;margin-right:8px;width:240px}.brand{font-size:22px;font-weight:700;letter-spacing:.5px}.muted{color:#9aa3b2;font-size:13px}.bad{color:#f87171}.banner{background:#7c2d12;padding:8px 12px;border-radius:6px}`;

function Flow({ cfg, token, onLogout, user }) {
  const [st, setSt] = useState(null), [err, setErr] = useState(''), [w, setW] = useState(null), [busy,setBusy]=useState(false), [bal,setBal]=useState(null), [trade,setTrade]=useState(null);
  const api = useCallback(async (p, post) => {
    const r = await fetch('/api/'+p, { method: post?'POST':'GET', headers: token?{authorization:'Bearer '+await token()}:{} });
    const j = await r.json(); if (!r.ok) throw new Error(j.error); return j; }, [token]);
  const refresh = useCallback(() => api('status').then(setSt).catch(e=>setErr(e.message)), [api]);
  useEffect(() => { refresh(); }, [refresh]);
  const act = (p) => async () => { setBusy(true); setErr(''); try { const j = await api(p,true); if (p==='try-withdraw') setW(j); await refresh(); } catch(e){ setErr(e.message) } setBusy(false); };
  return <>
    <div className="card"><b>1. Logged in</b> {user && <span className="ok"> yes</span>}<div>Embedded wallet: <code>{st?.wallet||'…'}</code> <small>({st?.provider})</small></div><button onClick={onLogout}>Log out</button></div>
    <div className="card"><b>2. Approve builder fee</b><div>Builder <code>{cfg.builder}</code> (placeholder), max fee <code>{cfg.maxFeeRate}</code></div>
      <button disabled={busy} onClick={act('builder-fee')}>Approve builder fee</button>{st?.builderFee && <span className="ok">signed {st.builderFee.signature} · {st.builderFee.submitted?`HL http ${st.builderFee.http}`:'dry-run'}</span>}</div>
    <div className="card"><b>3. Approve agent key</b><div>Names allowed: <code>{cfg.agentNames[0]} … {cfg.agentNames.at(-1)}</code></div>
      <button disabled={busy} onClick={act('agent')}>Approve new agent</button>
      {st?.agents.map(a=><div key={a.agentAddress} className="ok">{a.agentName} → <code>{a.agentAddress}</code> {a.submitted?`HL http ${a.http}`:'(dry-run)'}</div>)}</div>
    <div className="card"><b>3b. Fund (testnet, Arbitrum Sepolia bridge)</b>
      <ol className="muted"><li>Get Arbitrum Sepolia ETH (gas) for <code>{st?.wallet}</code> from a Sepolia faucet.</li>
        <li>Get ≥5 testnet USDC (USDC2 <code>0x1baA…34d5</code>) on Arbitrum Sepolia for the same address (Hyperliquid testnet faucet / team wallet).</li>
        <li>Click Deposit: the wallet sends USDC2 to the HL testnet bridge <code>0x08cf…6f89</code>; it is credited on HL testnet in ~1 min. The policy allows only this transfer.</li></ol>
      <button disabled={busy} onClick={async()=>{setBusy(true);setErr('');try{setBal({...(await api('deposit-status')),...(await api('balance'))})}catch(e){setErr(e.message)}setBusy(false)}}>Check balances</button>
      <button disabled={busy||!bal?.canDeposit} onClick={async()=>{setBusy(true);setErr('');try{setBal({...bal,dep:await api('deposit',true)})}catch(e){setErr(e.message)}setBusy(false)}}>Deposit to HL testnet</button>
      {bal && <div>Arbitrum Sepolia: <code>{bal.sepoliaEth} ETH</code>, <code>{bal.usdc2} USDC2</code> · HL testnet account value <code>{bal.accountValue}</code>{bal.dep && <div className="ok">deposit tx <a style={{color:'#93c5fd'}} href={bal.dep.explorer} target="_blank">{bal.dep.hash}</a></div>}</div>}</div>
    <div className="card"><b>4. Place testnet order (agent-signed, builder code attached)</b><div>~$12 BTC buy resting at 50% of mid (cannot fill), then cancelled. Signed by the agent key via TradingClient, builder code attached. Needs funds + agent + builder fee.</div><button disabled={busy} onClick={async()=>{setBusy(true);try{setTrade(await api('trade',true))}catch(e){setErr(e.message)}setBusy(false)}}>Place + cancel test order</button>{trade && <pre style={{whiteSpace:'pre-wrap',wordBreak:'break-all'}}>{JSON.stringify(trade,null,1)}</pre>}</div>
    <div className="card"><b>Policy check</b><div>Try to sign a Withdraw (must be denied):</div><button disabled={busy} onClick={act('try-withdraw')}>Try withdraw</button>
      {w && <span className={w.denied?'ok':'bad'}>{w.denied?'DENIED: '+w.reason:'NOT DENIED (bug!)'}</span>}<div><a href="/api/policy" style={{color:'#93c5fd'}}>View Privy policy JSON</a></div></div>
    {err && <div className="card bad">{err}</div>}
  </>;
}
// Whitelabel login: our own screens on Privy's headless hooks. No Privy modal or branding.
function Login() {
  const [email, setEmail] = useState(''), [code, setCode] = useState(''), [err, setErr] = useState('');
  const { sendCode, loginWithCode, state } = useLoginWithEmail({ onError: (e) => setErr(String(e)) });
  const { initOAuth } = useLoginWithOAuth({ onError: (e) => setErr(String(e)) });
  const sent = state.status === 'awaiting-code-input' || state.status === 'submitting-code';
  return <div className="card"><div className="brand">Project Two</div><p className="muted">Sign in to create your trading wallet.</p>
    {!sent ? <form onSubmit={async e=>{e.preventDefault();setErr('');await sendCode({ email })}}>
        <input type="email" required placeholder="you@example.com" value={email} onChange={e=>setEmail(e.target.value)}/>
        <button disabled={state.status==='sending-code'}>{state.status==='sending-code'?'Sending…':'Email me a code'}</button></form>
      : <form onSubmit={async e=>{e.preventDefault();setErr('');await loginWithCode({ code })}}>
        <div className="muted">We sent a 6-digit code to {email}.</div>
        <input inputMode="numeric" autoFocus placeholder="123456" value={code} onChange={e=>setCode(e.target.value)}/>
        <button disabled={state.status==='submitting-code'}>Verify</button></form>}
    <p><button type="button" style={{background:'#2a2f3a'}} onClick={()=>initOAuth({ provider:'google' })}>Continue with Google</button>
      <span className="muted"> (Google shows its own account picker)</span></p>
    {err && <div className="bad">{err}</div>}</div>;
}
function PrivyApp({ cfg }) {
  const { ready, authenticated, logout, getAccessToken, user } = usePrivy();
  if (!ready) return <p>Loading…</p>;
  return authenticated ? <Flow cfg={cfg} token={getAccessToken} onLogout={logout} user={user}/> : <Login/>;
}
function MockApp({ cfg }) {
  const [in_, setIn] = useState(false);
  return in_ ? <Flow cfg={cfg} onLogout={()=>setIn(false)} user/> : <div className="card"><div className="banner">MOCK provider: no Privy credentials configured</div><p><button onClick={()=>setIn(true)}>Mock login (creates mock wallet)</button></p></div>;
}
function App() {
  const [cfg, setCfg] = useState(null);
  useEffect(() => { fetch('/api/config').then(r=>r.json()).then(setCfg); }, []);
  if (!cfg) return null;
  return <main><style>{css}</style><h2>Hyperliquid onboarding <small>({cfg.network} only · {cfg.mode})</small></h2><p className="banner">Testnet only. No real funds. Orders are testnet only.{!cfg.submit && ' Dry-run: signatures are not posted to Hyperliquid.'}</p>
    {cfg.mode==='privy' ? <PrivyProvider appId={cfg.appId} config={{ loginMethods:['email','google'], appearance:{ showWalletLoginFirst:false }, embeddedWallets:{ ethereum:{ createOnLogin:'off' } } }}><PrivyApp cfg={cfg}/></PrivyProvider> : <MockApp cfg={cfg}/>}</main>;
}
createRoot(document.getElementById('root')).render(<App/>);
