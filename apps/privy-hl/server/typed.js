import { CONFIG } from './config.js';
const domain = { name:'HyperliquidSignTransaction', version:'1', chainId: CONFIG.chainId, verifyingContract:'0x0000000000000000000000000000000000000000' };
const EIP712Domain = [{name:'name',type:'string'},{name:'version',type:'string'},{name:'chainId',type:'uint256'},{name:'verifyingContract',type:'address'}];
export const TYPES = {
  'HyperliquidTransaction:ApproveBuilderFee': [{name:'hyperliquidChain',type:'string'},{name:'maxFeeRate',type:'string'},{name:'builder',type:'address'},{name:'nonce',type:'uint64'}],
  'HyperliquidTransaction:ApproveAgent': [{name:'hyperliquidChain',type:'string'},{name:'agentAddress',type:'address'},{name:'agentName',type:'string'},{name:'nonce',type:'uint64'}],
  // Known money-moving types, listed for the explicit DENY rules:
  'HyperliquidTransaction:UsdSend': [{name:'hyperliquidChain',type:'string'},{name:'destination',type:'string'},{name:'amount',type:'string'},{name:'time',type:'uint64'}],
  'HyperliquidTransaction:Withdraw': [{name:'hyperliquidChain',type:'string'},{name:'destination',type:'string'},{name:'amount',type:'string'},{name:'time',type:'uint64'}],
  'HyperliquidTransaction:SpotSend': [{name:'hyperliquidChain',type:'string'},{name:'destination',type:'string'},{name:'token',type:'string'},{name:'amount',type:'string'},{name:'time',type:'uint64'}],
  'HyperliquidTransaction:SendAsset': [{name:'hyperliquidChain',type:'string'},{name:'destination',type:'string'},{name:'sourceDex',type:'string'},{name:'destinationDex',type:'string'},{name:'token',type:'string'},{name:'amount',type:'string'},{name:'fromSubAccount',type:'string'},{name:'nonce',type:'uint64'}],
};
export const DENIED_PRIMARY = ['UsdSend','Withdraw','SpotSend','SendAsset'].map(n=>'HyperliquidTransaction:'+n);
export function typedData(primaryType, message) {
  return { domain, types: { [primaryType]: TYPES[primaryType] }, primaryType, message };
}
export const approveBuilderFee = (nonce) => typedData('HyperliquidTransaction:ApproveBuilderFee',
  { hyperliquidChain: CONFIG.network, maxFeeRate: CONFIG.maxFeeRate, builder: CONFIG.builderAddress, nonce });
export const approveAgent = (agentAddress, agentName, nonce) => typedData('HyperliquidTransaction:ApproveAgent',
  { hyperliquidChain: CONFIG.network, agentAddress, agentName, nonce });
export { EIP712Domain };
