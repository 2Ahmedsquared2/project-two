// Arbitrum Sepolia -> Hyperliquid TESTNET deposit: ERC-20 transfer of testnet USDC ("USDC2") to the testnet bridge.
// Credited to the SENDER's HL testnet account in ~1 min. Minimum 5 USDC (less is lost). Testnet tokens only.
import { ethers } from 'ethers';
export const ARB_SEPOLIA = { chainId: 421614, rpc: process.env.ARB_SEPOLIA_RPC || 'https://sepolia-rollup.arbitrum.io/rpc' };
export const USDC2 = '0x1baAbB04529D43a73232B713C0FE471f7c7334d5';   // HL docs: testnet USDC on Arbitrum Sepolia
export const BRIDGE = '0x08cfc1B6b2dCF36A1480b99353A354AA8AC56f89';  // HL docs: testnet Bridge2
export const MIN_DEPOSIT = 5;
const erc20 = new ethers.Interface(['function transfer(address recipient,uint256 amount) returns (bool)','function balanceOf(address) view returns (uint256)','function decimals() view returns (uint8)']);
const provider = () => new ethers.JsonRpcProvider(ARB_SEPOLIA.rpc, ARB_SEPOLIA.chainId, { staticNetwork: true });

export async function depositStatus(address) {
  const p = provider(); const c = new ethers.Contract(USDC2, erc20, p);
  const [eth, raw, dec] = await Promise.all([p.getBalance(address), c.balanceOf(address), c.decimals()]);
  const usdc = Number(ethers.formatUnits(raw, dec));
  return { chain:'Arbitrum Sepolia (421614)', address, sepoliaEth: ethers.formatEther(eth), usdc2: usdc, decimals: Number(dec),
    canDeposit: usdc >= MIN_DEPOSIT && eth > 0n, bridge: BRIDGE, token: USDC2 };
}
/** Unsigned tx for the wallet provider (Privy eth_sendTransaction). Refuses below the minimum. */
export function buildDepositTx(amountUsdc, decimals) {
  if (!(amountUsdc >= MIN_DEPOSIT)) throw new Error(`deposit must be >= ${MIN_DEPOSIT} USDC (smaller deposits are lost)`);
  return { to: USDC2, chainId: ARB_SEPOLIA.chainId, value: '0x0',
    data: erc20.encodeFunctionData('transfer', [BRIDGE, ethers.parseUnits(String(amountUsdc), decimals)]) };
}
export const ERC20_TRANSFER_ABI = [JSON.parse(erc20.getFunction('transfer').format('json'))];
