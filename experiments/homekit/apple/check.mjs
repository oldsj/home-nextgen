// Runs Apple's own HomeKit protocol code against a pretend bridge on this Mac. See README.md.
//
//   node check.mjs <port> <setup code> [-- <command that starts the bridge>]
import { execFileSync, spawn } from 'node:child_process';
import { generateKeyPairSync } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const [port, code, dashes, ...given] = process.argv.slice(2);
if (!/^\d+$/.test(port ?? '') || !/^\d{3}-\d\d-\d{3}$/.test(code ?? '') || (dashes && (dashes !== '--' || !given.length))) {
  console.error('usage: node check.mjs <port> <setup code> [-- <command that starts the bridge>]');
  process.exit(2);
}
const work = mkdtempSync(join(tmpdir(), 'homekit-check-'));
const command = given.length ? given : [process.execPath, join(here, 'bridge.mjs'), port, join(work, 'state')];
const env = { ...process.env, DEVELOPER_DIR: process.env.DEVELOPER_DIR ?? '/Applications/Xcode.app/Contents/Developer' };
const xcrun = (...args) => execFileSync('xcrun', args, { env, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] });
const say = (step, fields = {}) => console.log(JSON.stringify({ ...fields, step }));

let bridge, device, client;

// Starts the bridge and answers with its first TXT record.
function startBridge() {
  const child = spawn(command[0], command.slice(1), { stdio: ['ignore', 'pipe', 'inherit'] });
  bridge = child;
  return new Promise((ready, fail) => {
    child.on('error', fail);
    child.on('exit', (status, signal) => fail(new Error(`the bridge stopped (${status ?? signal})`)));
    setTimeout(fail, 30_000, new Error('the bridge printed no TXT line in 30 seconds')).unref();
    createInterface({ input: child.stdout }).on('line', (line) => {
      if (!line.startsWith('TXT ')) return;
      const txt = JSON.parse(line.slice(4));
      say('bridge-record', { sf: txt.sf, 'c#': txt['c#'] });
      ready(txt);
    });
  });
}

async function restartBridge() {
  const stopped = new Promise((done) => bridge.once('exit', done));
  bridge.kill();
  await stopped;
  await startBridge();
}

function cleanUp() {
  client?.kill();
  bridge?.kill();
  if (device) xcrun('simctl', 'delete', device);
  device = undefined;
  rmSync(work, { recursive: true, force: true });
}
for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => { cleanUp(); process.exit(130); });

let ok = false;
try {
  const program = join(work, 'client');
  xcrun('--sdk', 'iphonesimulator', 'clang', '-fobjc-arc', '-Wall', '-target', 'arm64-apple-ios18.0-simulator',
    '-framework', 'Foundation', join(here, 'client.m'), '-o', program);
  // Any iPhone will do. It is never booted, so no home daemon runs and there is no window.
  const { devicetypes } = JSON.parse(xcrun('simctl', 'list', 'devicetypes', '-j'));
  const { runtimes } = JSON.parse(xcrun('simctl', 'list', 'runtimes', '-j'));
  const phone = devicetypes.filter((type) => type.productFamily === 'iPhone').at(0);
  const ios = runtimes.filter((runtime) => runtime.platform === 'iOS' && runtime.isAvailable).at(-1);
  if (!ios) throw new Error('Xcode has no iOS simulator runtime');
  device = xcrun('simctl', 'create', 'homekit-check', phone.identifier, ios.identifier).trim();

  const txt = await startBridge();
  // The controller's own key pair, made up for this run.
  const jwk = generateKeyPairSync('ed25519').privateKey.export({ format: 'jwk' });
  const hex = (text) => Buffer.from(text, 'base64url').toString('hex');
  const childEnv = { ...env, ...(process.env.WIRE && { SIMCTL_CHILD_WIRE: '1' }) };
  client = spawn('xcrun', ['simctl', 'spawn', '--standalone', device, program, port, code, JSON.stringify(txt), hex(jwk.x), hex(jwk.d)],
    { env: childEnv, stdio: ['pipe', 'pipe', 'inherit'] });
  const limit = setTimeout(() => { say('timeout'); client.kill(); }, 180_000);
  for await (const line of createInterface({ input: client.stdout })) {
    console.log(line);
    const { step, ok: passed } = line.startsWith('{') ? JSON.parse(line) : {};
    if (step === 'done') ok = passed;
    if (step === 'restart-the-bridge') {
      await restartBridge();
      client.stdin.write('go\n');
    }
  }
  clearTimeout(limit);
} catch (error) {
  console.error(error.message);
} finally {
  cleanUp();
}
process.exit(ok ? 0 : 1);
