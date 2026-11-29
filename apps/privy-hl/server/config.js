// All values below are config, not decisions: Ahmed/Hyperliquid must confirm builder + naming.
export const CONFIG = {
  network: 'Testnet',                      // HARD-CODED: never mainnet
  hlApi: 'https://api.hyperliquid-testnet.xyz',
  chainId: 421614,                         // Arbitrum Sepolia, HL testnet signature chain
  builderAddress: (process.env.BUILDER_ADDRESS || '0xeA3E3e968bdC0CfC03Bece693de2cA4AFAE0D039').toLowerCase(), // generated TESTNET builder wallet (placeholder until Ahmed names the real one)
  maxFeeRate: '0.001%',                    // minimum builder fee (0.001% perps)
  agentPrefix: process.env.AGENT_PREFIX || 'p2-',
  agentNameCount: 20,                      // p2-agent-01 .. p2-agent-20
  submit: process.env.HL_SUBMIT !== '0',   // testnet only => submit by default; HL_SUBMIT=0 for dry-run
};
export const agentNames = () => Array.from({length: CONFIG.agentNameCount}, (_, i) => `${CONFIG.agentPrefix}agent-${String(i+1).padStart(2,'0')}`);
