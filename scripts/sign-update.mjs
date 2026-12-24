// Offline Ed25519 release signing. Only this step receives the PKCS#8 key.
import { createPrivateKey, createPublicKey, sign, verify, createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { join, dirname, basename } from 'node:path';

const path = process.argv[2];
const manifest = JSON.parse(readFileSync(path, 'utf8'));
const key = createPrivateKey({key: Buffer.from(process.env.ODDLYVOICE_SIGNING_KEY || '', 'base64'), type: 'pkcs8', format: 'der'});
if (key.asymmetricKeyType !== 'ed25519') throw Error('Expected an Ed25519 key');
const pub = createPublicKey(key);
const hex = pub.export({format: 'der', type: 'spki'}).subarray(-32).toString('hex');
const pins = (process.env.ODDLYVOICE_UPDATE_PUBLIC_KEYS || '').split(',').map(s => s.trim().toLowerCase());
if (!pins.includes(hex)) throw Error('The signing key does not match the embedded public keys');
for (const [platform, asset] of Object.entries(manifest.platforms)) {
  const binary = readFileSync(join(dirname(path), basename(new URL(asset.url).pathname)));
  if (binary.length !== asset.size || createHash('sha256').update(binary).digest('hex') !== asset.sha256) throw Error('Release binary mismatch');
  const message = Buffer.from(['OddlyVoice update v1', manifest.version, platform, asset.url, String(asset.size), asset.sha256, ''].join('\n'));
  const signature = sign(null, message, key);
  if (!verify(null, message, pub, signature)) throw Error('Signing self-check failed');
  asset.signature = signature.toString('hex');
}
writeFileSync(path, JSON.stringify(manifest, null, 2)+'\n', 'utf8');
