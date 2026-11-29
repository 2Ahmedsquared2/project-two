// Single policy spec -> (a) Privy policy JSON, (b) local evaluator used by the mock signer & tests.
// Semantics match Privy: a request is allowed only if an ALLOW rule matches and no DENY rule matches.
import { CONFIG, agentNames } from './config.js';
import { BRIDGE, USDC2, ARB_SEPOLIA, ERC20_TRANSFER_ABI } from './deposit.js';
import { TYPES, DENIED_PRIMARY, EIP712Domain, typedData } from './typed.js';
const ptypes = (pt) => ({ EIP712Domain, [pt]: TYPES[pt] }); // Privy requires EIP712Domain in condition types (verified live)

const allowedAgentNames = () => agentNames();
export const SPEC = () => ({
  allow: [
    { name:'Allow approveBuilderFee (our builder, min fee)', primaryType:'HyperliquidTransaction:ApproveBuilderFee',
      eq:{ hyperliquidChain: CONFIG.network, maxFeeRate: CONFIG.maxFeeRate, builder: CONFIG.builderAddress } },
    { name:'Allow approveAgent (testnet, allowlisted name)', primaryType:'HyperliquidTransaction:ApproveAgent',
      eq:{ hyperliquidChain: CONFIG.network }, in:{ agentName: allowedAgentNames() } },
  ],
  deny: DENIED_PRIMARY.map(p => ({ name:'Deny '+p.split(':')[1], primaryType:p })),
});

// ---- Privy JSON (POST /v1/policies). Field names per Privy docs; UNVERIFIED against live API (no creds). ----
const cond = (primaryType, field, operator, value) => ({
  field_source:'ethereum_typed_data_message', field, operator, value,
  typed_data:{ types: ptypes(primaryType), primary_type: primaryType },
});
const domainCond = (primaryType) => ({ field_source:'ethereum_typed_data_domain', field:'chainId', operator:'eq', value:String(CONFIG.chainId),
  typed_data:{ types: ptypes(primaryType), primary_type: primaryType } });
const domainField = (pt, field, value) => ({ field_source:'ethereum_typed_data_domain', field, operator:'eq', value, typed_data:{ types: ptypes(pt), primary_type: pt } });
export function toPrivyPolicy(name='hl-testnet-onboarding') {
  const s = SPEC();
  const rules = [
    ...s.deny.map(d => ({ name:d.name, action:'DENY', conditions:[ cond(d.primaryType,'hyperliquidChain','in',['Testnet','Mainnet']) ] })),
    ...s.allow.map(a => ({ name:a.name, action:'ALLOW', conditions:[
      domainCond(a.primaryType), domainField(a.primaryType,'verifyingContract','0x0000000000000000000000000000000000000000'),
      ...Object.entries(a.eq).map(([f,v]) => cond(a.primaryType,f,'eq',String(v))),
      ...Object.entries(a.in||{}).map(([f,v]) => cond(a.primaryType,f,'in',v)),
    ]})),
  ];
  // Privy format: top-level rules[], each with method+conditions+action. No matching rule => default DENY.
  // Only on-chain tx allowed: testnet USDC2.transfer(recipient = HL testnet bridge) on Arbitrum Sepolia, value 0 (= deposit).
  const depositRule = { name:'Allow testnet deposit (USDC2 -> HL testnet bridge)', method:'eth_sendTransaction', action:'ALLOW', conditions:[
    { field_source:'ethereum_transaction', field:'chain_id', operator:'eq', value:String(ARB_SEPOLIA.chainId) },
    { field_source:'ethereum_transaction', field:'to', operator:'eq', value:USDC2 },
    { field_source:'ethereum_transaction', field:'value', operator:'eq', value:'0' },
    { field_source:'ethereum_calldata', field:'transfer.recipient', abi:ERC20_TRANSFER_ABI, operator:'eq', value:BRIDGE },
  ]};
  return { version:'1.0', name, chain_type:'ethereum',
    rules: [...rules.map(r => ({ ...r, method:'eth_signTypedData_v4' })), depositRule] };
}

// ---- local evaluator (defence in depth; also the mock signer's gate) ----
export function canonical(td) { // rebuild what is actually signed from pinned types+domain, so evaluated == signed
  const pt = td.primaryType; if (!TYPES[pt]) throw new Error('policy denied: unknown type');
  return typedData(pt, td.message);
}
export function evaluate(td) {
  const s = SPEC(); const m = td.message ?? {}; const pt = td.primaryType;
  if (td.domain?.chainId !== CONFIG.chainId || td.domain?.name !== 'HyperliquidSignTransaction') return { allow:false, reason:'bad domain' };
  if (s.deny.some(d => d.primaryType === pt)) return { allow:false, reason:'denied: '+pt };
  const lower = (v) => typeof v === 'string' && /^0x[0-9a-fA-F]{40}$/.test(v) ? v.toLowerCase() : v; // addresses only; other fields case-sensitive
  if (JSON.stringify(td.types?.[pt]) !== JSON.stringify(TYPES[pt]) || JSON.stringify(td.domain) !== JSON.stringify(typedData(pt,{}).domain)) return { allow:false, reason:'types/domain not canonical' };
  for (const a of s.allow) {
    if (a.primaryType !== pt) continue;
    if (!Object.entries(a.eq).every(([f,v]) => lower(m[f]) === lower(v))) return { allow:false, reason:'condition failed on '+pt };
    if (!Object.entries(a.in||{}).every(([f,v]) => v.includes(m[f]))) return { allow:false, reason:'value not allowlisted' };
    if (TYPES[pt].some(t => m[t.name] === undefined)) return { allow:false, reason:'missing field' };
    if (Object.keys(m).some(k => !TYPES[pt].some(t=>t.name===k))) return { allow:false, reason:'extra fields' };
    return { allow:true };
  }
  return { allow:false, reason:'default deny' };
}
