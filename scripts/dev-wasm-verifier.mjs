// This file is the harness of the browser verifier's dev scenario, which `scripts/dev-wasm-verifier.sh` runs. It checks
// each attestation fixture and each `engine-wire` vector with the WebAssembly package and with the `engine` CLI. It
// fails unless every verdict and message matches, and unless each case ends as its fixture or vector records.
//
// A response and the frames of a connection verify under the attested hybrid identity, which is an address and an
// ML-DSA-65 key. Each frame is checked at its recorded arrival. A v2 vector names the history that it comes from. The
// harness checks such a vector in the way that a client that asked for v2 checks it.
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

// Compares two verdicts. Each side reports a verdict as `{ ok: <the CLI's success line> }` or `{ err: <message> }`.
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

// Runs the CLI and returns its verdict. The CLI's error is the report of the `anyhow` crate, which is `Error: a`
// followed by each cause. This function joins the parts with ": ". The result reads in the same way as the `{:#}`
// chain that the package throws.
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

// Records a comparison. The argument `expected` says whether the case must verify.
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
for (const c of cases) {
  const verdict = wasmVerdict(() => {
    const v = wasm.verifyAttestation(
      text(fixtures, c.attestation),
      c.releases.map((release) => text(fixtures, release)),
      text(fixtures, c.collateral),
      Date.now(),
      text(fixtures, root),
    );
    if (v.mock) throw new Error('verifyAttestation reported a mock');
    if (c.attestation === 'attestation.json') {
      attested ??= v.enclaveAddress;
      attestedPq ??= v.pqPublicKey;
      attestedPqId ??= v.pqKeyId;
    }
    return `verified: release ${v.releaseName}, enclave ${v.enclaveAddress} and ML-DSA key ${v.pqKeyId}, config ${v.configName}`;
  });
  // The CLI accepts one release. When a case lists several, the CLI runs once for each release, and the verdict to
  // compare is the first that verifies. A case in which the CLI rejects every one of several releases has no CLI
  // message to compare, so the harness records that as a failure.
  const runs = c.releases.map((release) =>
    cli(['verify-attestation', '--attestation', join(fixtures, c.attestation), '--release', join(fixtures, release),
      '--processor', processor, '--root', join(fixtures, root), '--collateral', join(fixtures, c.collateral)]));
  const native = runs.length === 1 ? runs[0] : runs.find((run) => 'ok' in run);
  if (native === undefined) {
    failures.push(`attestation: ${c.name}: every release refuses, so the CLI gives no message to compare`);
    continue;
  }
  check(`attestation: ${c.name}`, native, verdict, c.verifies);
}

// 2. Signed answers, under the identity that the attestation verified.
const vectors = JSON.parse(readFileSync(vectorsPath, 'utf8'));
if (attested !== vectors.signer.toLowerCase() || attestedPq !== vectors.pq_public_key) {
  failures.push(`the attested enclave ${attested} and its ML-DSA key are not the vectors' signer ${vectors.signer}`);
}
const bytes = (s) => new TextEncoder().encode(s);
const answerArgs = (signer, v) =>
  ['--signer', signer, '--chain-id', String(v.chain_id), '--vault', v.vault, '--challenge', v.challenge];
const unattested = '0x' + '11'.repeat(20);
// An ML-DSA-65 key that nothing signed with. It is 1,952 bytes of 0x5e, the stand-in key of the attestation fixtures.
const unattestedPq = Buffer.alloc(1952, 0x5e).toString('base64');

// Formats the history that a v2 answer or frame names, and its inner hash, in the way that the CLI prints them.
const history = (h, inner) =>
  `signer epoch ${h.epoch}, turn ${h.turn} position ${h.position}, prefix ${h.prefix} at seq ${h.seq}, inner ${inner}`;
const versionArgs = (v) => (v.head || v.path_and_query.includes('version=2') ? ['--answer-version', '2'] : []);

// Checks the response vector `v` under the address `signer` and the ML-DSA key `pq`. A v2 vector is checked in the way
// that a v2 client checks it.
function response(name, v, signer, pq) {
  const dir = join(work, `response-${compared}`);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, 'request'), v.request_body);
  writeFileSync(join(dir, 'body'), v.body);
  const pqHeader = v.pq_signature === null ? '' : `x-engine-signature-pq: ${v.pq_signature}\r\n`;
  const h = v.head;
  const v2Headers = h === undefined ? '' : `x-engine-version: 2\r\nx-engine-epoch: ${h.epoch}\r\nx-engine-turn: ${h.turn}\r\n`
    + `x-engine-position: ${h.position}\r\nx-engine-history-seq: ${h.seq}\r\nx-engine-prefix: ${h.prefix}\r\n`;
  writeFileSync(join(dir, 'headers'), `HTTP/1.1 ${v.status} X\r\nx-engine-signature: ${v.signature}\r\n${pqHeader}`
    + `x-engine-time: ${v.time_ms}\r\nx-engine-seq: ${v.head_seq}\r\nx-engine-challenge: ${v.challenge}\r\n${v2Headers}\r\n`);
  writeFileSync(join(dir, 'pq-key'), pq);
  const native = cli(['verify-response', ...answerArgs(signer, v), ...versionArgs(v), '--pq-key', join(dir, 'pq-key'), '--method', v.method,
    '--path', v.path_and_query, '--request-body', join(dir, 'request'), '--headers', join(dir, 'headers'),
    '--body', join(dir, 'body')]);
  const browser = wasmVerdict(() => {
    const expected = new wasm.ExpectedSigner(signer, pq, BigInt(v.chain_id), v.vault, v.challenge);
    const r = h === undefined
      ? wasm.verifyResponse(expected, v.method, v.path_and_query, bytes(v.request_body), v.status,
        v.signature, v.pq_signature, String(v.time_ms), String(v.head_seq), v.challenge, bytes(v.body))
      : wasm.verifyResponseV2(expected, v.method, v.path_and_query, bytes(v.request_body), v.status, v.signature,
        v.pq_signature, String(v.time_ms), String(v.head_seq), v.challenge, String(h.epoch), String(h.turn),
        String(h.position), String(h.seq), h.prefix, bytes(v.body));
    const named = h === undefined ? '' : `, naming ${history(r.history, r.inner)}`;
    return `verified: status ${r.status}, signed by ${signer} and ML-DSA key ${attestedPqId} at ${r.timeMs} ms, log head seq ${r.headSeq}${named}`;
  });
  check(name, native, browser, signer === attested && pq === attestedPq && v.error === null);
}

// Checks the connection vector `v` under the address `signer` and the ML-DSA key `pq`. Each frame is checked at its
// recorded arrival, as if the server had the vector's heartbeat interval.
function connection(name, v, signer, pq) {
  const dir = join(work, `connection-${compared}`);
  mkdirSync(dir, { recursive: true });
  const lines = v.frames.map((frame) => JSON.stringify(frame));
  // A bare chain point follows the frames on a line of its own. The server sends such a point when its trusted time
  // halts.
  const point = v.point ? [JSON.stringify(v.point)] : [];
  const arrivals = v.point ? [...v.arrivals, v.point_arrival] : v.arrivals;
  writeFileSync(join(dir, 'frames'), [...lines, ...point].join('\n') + '\n');
  writeFileSync(join(dir, 'arrivals'), arrivals.join('\n') + '\n');
  writeFileSync(join(dir, 'pq-key'), pq);
  const native = cli(['verify-frames', ...answerArgs(signer, v), ...versionArgs(v), '--pq-key', join(dir, 'pq-key'), '--path', v.path_and_query,
    '--frames', join(dir, 'frames'), '--arrivals', join(dir, 'arrivals'),
    '--heartbeat-interval-ms', String(v.heartbeat_interval_ms)]);
  const browser = wasmVerdict(() => {
    const signed = new wasm.ExpectedSigner(signer, pq, BigInt(v.chain_id), v.vault, v.challenge);
    const v2 = versionArgs(v).length > 0;
    const frames = v2 ? wasm.FrameVerifier.newV2(signed, v.path_and_query, v.heartbeat_interval_ms)
      : new wasm.FrameVerifier(signed, v.path_and_query, v.heartbeat_interval_ms);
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
    const by = `ML-DSA key ${attestedPqId}`;
    const confirmed = frames.confirmed === undefined ? 'none confirmed' : `confirmed through n ${frames.confirmed}`;
    const unconfirmed = frames.unconfirmedFrom === undefined ? '' : `, n ${frames.unconfirmedFrom} to ${last} unconfirmed`;
    const named = v2 ? `; the last names ${history(frames.history, frames.inner)}` : '';
    return `verified: ${lines.length} frames, n 0 to ${last}, signed by ${signer} and ${by}; ${confirmed}${unconfirmed}${named}`;
  });
  check(name, native, browser, signer === attested && pq === attestedPq && v.error === null);
}

for (const v of vectors.responses) response(`response: ${v.name}`, v, attested, attestedPq);
for (const v of vectors.connections) connection(`connection: ${v.name}`, v, attested, attestedPq);
for (const v of vectors.responses_v2) response(`v2 response: ${v.name}`, v, attested, attestedPq);
for (const v of vectors.connections_v2) connection(`v2 connection: ${v.name}`, v, attested, attestedPq);
const valid = (list) => list.find((v) => v.error === null);
response('response: an unattested signer', valid(vectors.responses), unattested, attestedPq);
response('response: an unattested ML-DSA key', valid(vectors.responses), attested, unattestedPq);
connection('connection: an unattested signer', valid(vectors.connections), unattested, attestedPq);
connection('connection: an unattested ML-DSA key', valid(vectors.connections), attested, unattestedPq);
response('v2 response: an unattested signer', valid(vectors.responses_v2), unattested, attestedPq);
connection('v2 connection: an unattested ML-DSA key', valid(vectors.connections_v2), attested, unattestedPq);

// 3. The development entry point reads a mock attestation and says that it is a mock. A hardware quote does not
// read through this entry point.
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
