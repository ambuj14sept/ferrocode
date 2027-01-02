// One-time owner setup. Keep both PEM files outside the repository.
import {generateKeyPairSync} from 'node:crypto';
import {mkdirSync, writeFileSync} from 'node:fs';
import {homedir} from 'node:os';
import {join} from 'node:path';

const dir = join(homedir(), '.ferrocode-beta-keys');
mkdirSync(dir, {mode:0o700}); // Never overwrite an existing signing identity.
const {privateKey, publicKey} = generateKeyPairSync('ed25519');
for (const [file, key, type] of [
  ['private.pem', privateKey, 'pkcs8'], ['public.pem', publicKey, 'spki'],
]) {
  writeFileSync(join(dir,file),key.export({format:'pem',type}),{mode:0o600,flag:'wx'});
}
console.log('Created beta signing keys in ' + dir + '. Keep private.pem secret.');
