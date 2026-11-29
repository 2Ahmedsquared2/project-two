import { ethers } from 'ethers';
import { CONFIG, agentNames } from './config.js';
import { approveBuilderFee, approveAgent } from './typed.js';

const nonce = () => Date.now();
async function submit(action, signature, n) {
  if (!CONFIG.submit) return { submitted:false, note:'dry-run (HL_SUBMIT!=1): signed only' };
  const sig = ethers.Signature.from(signature);
  const r = await fetch(CONFIG.hlApi + '/exchange', { method:'POST', headers:{'content-type':'application/json'},
    body: JSON.stringify({ action, nonce:n, signature:{ r:sig.r, s:sig.s, v:sig.v } }) });
  return { submitted:true, http:r.status, response: await r.text() };
}
export async function doBuilderFee(signer) {
  const n = nonce(); const td = approveBuilderFee(n);
  const signature = await signer.signTypedData(td);
  const action = { type:'approveBuilderFee', hyperliquidChain:CONFIG.network, signatureChainId:'0x'+CONFIG.chainId.toString(16), maxFeeRate:CONFIG.maxFeeRate, builder:CONFIG.builderAddress, nonce:n };
  return { signature, ...(await submit(action, signature, n)) };
}
// Agent key is generated here; its private key stays in server memory only and is never logged or returned.
export async function doAgent(signer, agents) {
  if (agents.size >= CONFIG.agentNameCount) throw new Error('agent name pool exhausted (no wrap-around: re-approving a name would silently replace an agent)');
  const name = agentNames()[agents.size];
  const agent = ethers.Wallet.createRandom(); const n = nonce();
  const td = approveAgent(agent.address, name, n);
  const signature = await signer.signTypedData(td);
  const action = { type:'approveAgent', hyperliquidChain:CONFIG.network, signatureChainId:'0x'+CONFIG.chainId.toString(16), agentAddress:agent.address, agentName:name, nonce:n };
  const res = await submit(action, signature, n);
  agents.set(agent.address, agent.privateKey);
  return { agentAddress: agent.address, agentName: name, signature, ...res };
}
