// WalletSigner: the ONLY thing the app knows about the wallet provider. Turnkey = new implementation of this.
import { ethers } from 'ethers';
import { evaluate, canonical, toPrivyPolicy } from './policy.js';

/** @typedef {{getAddress():Promise<string>, signTypedData(td:object):Promise<string>, providerName:string}} WalletSigner */

export class MockSigner {
  providerName = 'mock';
  constructor() { this.w = ethers.Wallet.createRandom(); }
  async getAddress() { return this.w.address; }
  async signTypedData(td) {
    const d = evaluate(td); if (!d.allow) throw new Error('policy denied: ' + d.reason);
    const c = canonical(td); return this.w.signTypedData(c.domain, c.types, c.message);
  }
  async sendTransaction() { throw new Error('mock signer: no on-chain sends'); }
}

// Privy REST (server wallets owned by user). UNVERIFIED without credentials.
export class PrivySigner {
  providerName = 'privy';
  constructor({ appId, appSecret, walletId, address }) { Object.assign(this, { appId, appSecret, walletId, address }); }
  async getAddress() { return this.address; }
  static headers(appId, secret) {
    return { 'content-type':'application/json', 'privy-app-id':appId, authorization:'Basic '+Buffer.from(`${appId}:${secret}`).toString('base64') };
  }
  static async createPolicy(appId, secret) {
    const r = await fetch('https://api.privy.io/v1/policies', { method:'POST', headers:PrivySigner.headers(appId,secret), body:JSON.stringify(toPrivyPolicy()) });
    if (!r.ok) throw new Error('privy policy create failed: '+r.status+' '+await r.text()); return (await r.json()).id;
  }
  static async createWallet(appId, secret, policyId, userId) {
    const r = await fetch('https://api.privy.io/v1/wallets', { method:'POST', headers:PrivySigner.headers(appId,secret),
      body:JSON.stringify({ chain_type:'ethereum', policy_ids:[policyId], ...(userId?{owner:{user_id:userId}}:{}) }) });
    if (!r.ok) throw new Error('privy wallet create failed: '+r.status+' '+await r.text()); const j = await r.json();
    return new PrivySigner({ appId, appSecret:secret, walletId:j.id, address:j.address });
  }
  async signTypedData(td) {
    const d = evaluate(td); if (!d.allow) throw new Error('local pre-check denied: ' + d.reason); // Privy re-checks server-side
    td = canonical(td);
    const r = await fetch(`https://api.privy.io/v1/wallets/${this.walletId}/rpc`, { method:'POST', headers:PrivySigner.headers(this.appId,this.appSecret),
      body:JSON.stringify({ method:'eth_signTypedData_v4', params:{ typed_data:{ domain:td.domain, types:{ EIP712Domain:[
        {name:'name',type:'string'},{name:'version',type:'string'},{name:'chainId',type:'uint256'},{name:'verifyingContract',type:'address'}], ...td.types }, primary_type:td.primaryType, message:td.message } } }) });
    if (!r.ok) throw new Error('privy sign failed: '+r.status+' '+await r.text());
    return (await r.json()).data.signature;
  }
  // On-chain tx (only the testnet deposit is allowed by policy). Privy fills nonce/gas and broadcasts.
  async sendTransaction(tx) {
    const r = await fetch(`https://api.privy.io/v1/wallets/${this.walletId}/rpc`, { method:'POST', headers:PrivySigner.headers(this.appId,this.appSecret),
      body:JSON.stringify({ method:'eth_sendTransaction', caip2:'eip155:'+tx.chainId, params:{ transaction:{ to:tx.to, data:tx.data, value:tx.value, chain_id:tx.chainId } } }) });
    if (!r.ok) throw new Error('privy send failed: '+r.status+' '+await r.text());
    return (await r.json()).data.hash;
  }
}
