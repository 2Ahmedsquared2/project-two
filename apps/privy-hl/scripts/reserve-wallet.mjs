// One-off: create policy (current CONFIG builder) + one app-owned wallet, reserve it for the first login. Prints address only.
import fs from 'node:fs'; import { PrivySigner } from '../server/signer.js';
const APP_ID = process.env.PRIVY_APP_ID || 'cmwwts63p00y50hkw5utstd7n', SECRET = process.env.PRIVY_APP_SECRET;
const db = fs.existsSync('data.json') ? JSON.parse(fs.readFileSync('data.json','utf8')) : { wallets:{} };
db.policyId = await PrivySigner.createPolicy(APP_ID, SECRET);
const s = await PrivySigner.createWallet(APP_ID, SECRET, db.policyId);
db.reserved = { id:s.walletId, address:s.address }; fs.writeFileSync('data.json', JSON.stringify(db));
console.log('policy', db.policyId, 'wallet', s.walletId, s.address);
