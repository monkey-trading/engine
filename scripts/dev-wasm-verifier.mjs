// The browser verifier's dev scenario harness, run by scripts/dev-wasm-verifier.sh: checks each
// attestation fixture and each engine-wire vector with the WebAssembly package and with the
// `engine` CLI, and fails unless every verdict and message matches and each ends as recorded. A
// response and a connection's frames verify under the attested hybrid identity, its address and
// ML-DSA-65 key, the frames each at its recorded arrival.
//
// Usage: node dev-wasm-verifier.mjs <package-dir> <engine binary> <fixtures-dir> <vectors.json> <work-dir>

import { spawnSync } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const [packageDir, engine, fixtures, vectorsPath, work] = process.argv.slice(2);
const wasm = await import(pathToFileURL(join(resolve(packageDir), 'engine_verify.js')).href);
await wasm.default({ module_or_path: readFileSync(join(packageDir, 'engine_verify_bg.wasm')) });
mkdirSync(work, { recursive: true });

let compared = 0;
const failures = [];

const text = (dir, name) => readFileSync(join(dir, name), 'utf8');

// A verdict as both sides report it: `{ ok: <the CLI's success line> }` or `{ err: <message> }`.
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

// Runs the CLI. Its error is anyhow's report, `Error: a` then each cause; joined with ": " it
// reads as the `{:#}` chain the package throws.
function cli(args) {
  const run = spawnSync(engine, args, { encoding: 'utf8' });
  if (run.status === 0) return { ok: run.stdout.trim().split('\n').pop() };
  const [head, causes = ''] = run.stderr.trim().replace(/^Error: /, '').split('\n\nCaused by:\n');
  const chain = [head, ...causes.split('\n').map((line) => line.trim().replace(/^\d+: /, ''))];
  return { err: chain.filter(Boolean).join(': ') };
}

function wasmVerdict(run) {
  try {
    return { ok: run() };
  } catch (error) {
    return { err: String(error) };
  }
}

// Records a comparison; `expected` is whether the case must verify.
function check(name, native, browser, expected) {
  compared += 1;
  const verified = 'ok' in browser;
  if (!same(native, browser)) failures.push(`${name}: CLI ${JSON.stringify(native)}, wasm ${JSON.stringify(browser)}`);
  else if (verified !== expected) failures.push(`${name}: ${verified ? 'verified' : 'refused'}, expected otherwise`);
  console.log(`${verified ? 'verified' : 'refused '}  ${name}: ${browser.ok ?? browser.err}`);
}

// 1. Attestations.
const { processor, root, cases } = JSON.parse(text(fixtures, 'cases.json'));
let attested;
let attestedPq;
let attestedPqId;
const keyOf = (v) => (v.pqKeyId === undefined ? 'no ML-DSA key (bundle v1)' : `ML-DSA key ${v.pqKeyId}`);
for (const c of cases) {
  const verdict = wasmVerdict(() => {
    const v = wasm.verifyAttestation(
      text(fixtures, c.attestation),
      c.releases.map((release) => text(fixtures, release)),
      text(fixtures, c.collateral),
      Date.now(),
      text(fixtures, root),
      c.classical === true,
    );
    if (v.mock) throw new Error('verifyAttestation reported a mock');
    if (c.attestation === 'attestation.json') {
      attested ??= v.enclaveAddress;
      attestedPq ??= v.pqPublicKey;
      attestedPqId ??= v.pqKeyId;
    }
    return `verified: release ${v.releaseName}, enclave ${v.enclaveAddress} and ${keyOf(v)}, config ${v.configName}`;
  });
  // A v1 bundle's refusal names each side's own setting for the alpha: the package's argument, the CLI's flag.
  const browser = 'err' in verdict ? { err: verdict.err.replace('with alphaClassical,', 'with --classical-only,') } : verdict;
  // The CLI takes one release: with several, the first it verifies against is the one to name.
  // A case where the CLI refuses every release of several has no CLI message to compare.
  const runs = c.releases.map((release) =>
    cli(['verify-attestation', '--attestation', join(fixtures, c.attestation), '--release', join(fixtures, release),
      '--processor', processor, '--root', join(fixtures, root), '--collateral', join(fixtures, c.collateral),
      ...(c.classical === true ? ['--classical-only'] : [])]));
  const native = runs.length === 1 ? runs[0] : runs.find((run) => 'ok' in run);
  if (native === undefined) {
    failures.push(`attestation: ${c.name}: every release refuses, so the CLI gives no message to compare`);
    continue;
  }
  check(`attestation: ${c.name}`, native, browser, c.verifies);
}

// 2. Signed answers, under the identity the attestation verified to.
const vectors = JSON.parse(readFileSync(vectorsPath, 'utf8'));
if (attested !== vectors.signer.toLowerCase() || attestedPq !== vectors.pq_public_key) {
  failures.push(`the attested enclave ${attested} and its ML-DSA key are not the vectors' signer ${vectors.signer}`);
}
const bytes = (s) => new TextEncoder().encode(s);
const answerArgs = (signer, v) =>
  ['--signer', signer, '--chain-id', String(v.chain_id), '--vault', v.vault, '--challenge', v.challenge];
const unattested = '0x' + '11'.repeat(20);
// An ML-DSA-65 key nothing signed with: 1,952 bytes of 0x5e, the attestation fixtures' stand-in.
const unattestedPq = Buffer.alloc(1952, 0x5e).toString('base64');

// Checks response vector `v` under `signer` and the ML-DSA key `pq`, or ECDSA alone when `pq` is null.
function response(name, v, signer, pq, expected) {
  const dir = join(work, `response-${compared}`);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, 'request'), v.request_body);
  writeFileSync(join(dir, 'body'), v.body);
  const pqHeader = v.pq_signature === null ? '' : `x-engine-signature-pq: ${v.pq_signature}\r\n`;
  writeFileSync(join(dir, 'headers'), `HTTP/1.1 ${v.status} X\r\nx-engine-signature: ${v.signature}\r\n${pqHeader}`
    + `x-engine-time: ${v.time_ms}\r\nx-engine-seq: ${v.head_seq}\r\nx-engine-challenge: ${v.challenge}\r\n\r\n`);
  writeFileSync(join(dir, 'pq-key'), pq ?? '');
  const key = pq === null ? ['--classical-only'] : ['--pq-key', join(dir, 'pq-key')];
  const native = cli(['verify-response', ...answerArgs(signer, v), ...key, '--method', v.method,
    '--path', v.path_and_query, '--request-body', join(dir, 'request'), '--headers', join(dir, 'headers'),
    '--body', join(dir, 'body')]);
  const browser = wasmVerdict(() => {
    const expected = pq === null
      ? wasm.ExpectedSigner.classicalOnly(signer, BigInt(v.chain_id), v.vault, v.challenge)
      : new wasm.ExpectedSigner(signer, pq, BigInt(v.chain_id), v.vault, v.challenge);
    const r = wasm.verifyResponse(expected, v.method, v.path_and_query, bytes(v.request_body), v.status,
      v.signature, v.pq_signature, String(v.time_ms), String(v.head_seq), v.challenge, bytes(v.body));
    const by = pq === null ? 'ECDSA alone' : `ML-DSA key ${attestedPqId}`;
    return `verified: status ${r.status}, signed by ${signer} and ${by} at ${r.timeMs} ms, log head seq ${r.headSeq}`;
  });
  check(name, native, browser, expected ?? (signer === attested && pq === attestedPq && v.error === null));
}

// Checks connection vector `v` under `signer` and the ML-DSA key `pq`, or ECDSA alone when `pq` is null,
// each frame at its recorded arrival from a server of the vector's heartbeat interval.
function connection(name, v, signer, pq, expected) {
  const dir = join(work, `connection-${compared}`);
  mkdirSync(dir, { recursive: true });
  const lines = v.frames.map((frame) => JSON.stringify(frame));
  // A bare chain point, as the server's trusted time halts, follows the frames on its own line.
  const point = v.point ? [JSON.stringify(v.point)] : [];
  const arrivals = v.point ? [...v.arrivals, v.point_arrival] : v.arrivals;
  writeFileSync(join(dir, 'frames'), [...lines, ...point].join('\n') + '\n');
  writeFileSync(join(dir, 'arrivals'), arrivals.join('\n') + '\n');
  writeFileSync(join(dir, 'pq-key'), pq ?? '');
  const key = pq === null ? ['--classical-only'] : ['--pq-key', join(dir, 'pq-key')];
  const native = cli(['verify-frames', ...answerArgs(signer, v), ...key, '--path', v.path_and_query,
    '--frames', join(dir, 'frames'), '--arrivals', join(dir, 'arrivals'),
    '--heartbeat-interval-ms', String(v.heartbeat_interval_ms)]);
  const browser = wasmVerdict(() => {
    const signed = pq === null
      ? wasm.ExpectedSigner.classicalOnly(signer, BigInt(v.chain_id), v.vault, v.challenge)
      : new wasm.ExpectedSigner(signer, pq, BigInt(v.chain_id), v.vault, v.challenge);
    const frames = new wasm.FrameVerifier(signed, v.path_and_query, v.heartbeat_interval_ms);
    lines.forEach((line, index) => {
      try {
        if (frames.verifyFrame(line, v.arrivals[index]) !== v.frames[index].msg) {
          throw 'the verified message differs from the frame';
        }
      } catch (error) {
        throw `line ${index + 1}: ${error}`;
      }
    });
    point.forEach((line) => {
      try {
        frames.confirmPoint(line, v.point_arrival);
      } catch (error) {
        throw `line ${lines.length + 1}: ${error}`;
      }
    });
    const last = lines.length - 1;
    const by = pq === null ? 'ECDSA alone' : `ML-DSA key ${attestedPqId}`;
    const confirmed = frames.confirmed === undefined ? 'none confirmed' : `confirmed through n ${frames.confirmed}`;
    const unconfirmed = frames.unconfirmedFrom === undefined ? '' : `, n ${frames.unconfirmedFrom} to ${last} unconfirmed`;
    return `verified: ${lines.length} frames, n 0 to ${last}, signed by ${signer} and ${by}; ${confirmed}${unconfirmed}`;
  });
  check(name, native, browser, expected ?? (signer === attested && pq === attestedPq && v.error === null));
}

for (const v of vectors.responses) response(`response: ${v.name}`, v, attested, attestedPq);
for (const v of vectors.connections) connection(`connection: ${v.name}`, v, attested, attestedPq);
const valid = (list) => list.find((v) => v.error === null);
response('response: an unattested signer', valid(vectors.responses), unattested, attestedPq);
response('response: an unattested ML-DSA key', valid(vectors.responses), attested, unattestedPq);
// The legacy path, named by the caller, reads a response without its ML-DSA signature.
const stripped = vectors.responses.find((v) => v.error === 'missing_pq_signature');
response('response: a classical-only signer, named', stripped, attested, null, true);
connection('connection: an unattested signer', valid(vectors.connections), unattested, attestedPq);
connection('connection: an unattested ML-DSA key', valid(vectors.connections), attested, unattestedPq);
// The legacy path, named by the caller, reads frames whose points were removed, and needs none.
const unpointed = vectors.connections.find((v) => v.name === 'a point stripped past its deadline');
connection('connection: a classical-only signer, named', unpointed, attested, null, true);

// 3. The development entry point reads a mock attestation and says so; nothing else reads through it.
const mock = wasmVerdict(() => wasm.verifyMockAttestation(text(fixtures, 'mock.json')));
if (!mock.ok?.mock || mock.ok.enclaveAddress !== attested || mock.ok.pqPublicKey !== attestedPq
  || mock.ok.releaseName !== undefined) {
  failures.push(`the mock attestation did not read as a mock of ${attested}: ${mock.err ?? 'wrong fields'}`);
}
if ('ok' in wasmVerdict(() => wasm.verifyMockAttestation(text(fixtures, 'attestation.json')))) {
  failures.push('the development entry point read a hardware quote as a mock');
}
console.log('mock      the development entry point reads the mock attestation and reports mock');

if (failures.length > 0) {
  console.error(failures.map((failure) => `FAIL: ${failure}`).join('\n'));
  process.exit(1);
}
console.log(`PASS: wasm and native verdicts match on ${compared} fixtures`);
