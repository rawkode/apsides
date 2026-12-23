#!/usr/bin/env bun
// Run from any working directory. All generated evidence is kept out of Git.
import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { closeSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { replay } from './replay.mjs'

const root = fileURLToPath(new URL('.', import.meta.url))
const quint = [process.execPath, '--no-env-file', '--no-install', join(root, 'node_modules/.bin/quint')]
const version = '0.62.4'
const sha256 = '8ac8488422c30d552735bae11b92a2d014d8e02e8608702acc08f9a2d8a9abb2'
const seed = '0xa551de5'
// [safe depth, deliberate fault depth, initial states]
const bounds = {
  profile: [6, 3, 'init'],
  waves: [5, 1, 'boundedInit'],
  recovery: [8, 1, 'init'],
  custody: [7, 2, 'init'],
  occurrence: [8, 5, 'boundedInit'],
  routing: [8, 1, 'init'],
  failover: [8, 1, 'init'],
  snapshot: [6, 3, 'init']
}
const args = process.argv.slice(2)
const models = args.filter(arg => arg !== '--simulate')
for (const name of models) assert(Object.hasOwn(bounds, name), `Unknown model ${name}`)
const evidence = join(root, 'evidence')
mkdirSync(evidence, { recursive: true })
const run = mkdtempSync(join(evidence, 'run-'))
console.log(`Evidence: ${run}`)

function execute(cwd, file, command, expected = 0, timeout = 300_000) {
  // Quint emits large JSON modules. Use real files to avoid pipe truncation.
  const log = join(cwd, file)
  const out = openSync(log, 'w')
  const err = openSync(log + '.stderr', 'w')
  let result
  try {
    result = spawnSync(command[0], command.slice(1), {
      cwd, stdio: ['ignore', out, err], timeout
    })
  } finally {
    closeSync(out)
    closeSync(err)
  }
  const output = readFileSync(log, 'utf8')
  if (result.error) throw result.error
  if (result.status !== expected) {
    console.error(output.slice(-1600), readFileSync(log + '.stderr', 'utf8'))
    throw new Error(`${command[0]} returned ${result.status ?? result.signal} (wanted ${expected}). See ${cwd}/${file}`)
  }
  return output
}

function install(dir) {
  const archive = process.env.APALACHE_TGZ ? resolve(process.env.APALACHE_TGZ) : join(dir, 'apalache.tgz')
  if (!process.env.APALACHE_TGZ) {
    execute(dir, 'fetch.log', ['curl', '--fail', '--location', '--silent', '--show-error',
      '--retry', '3', '--proto', '=https', '--output', archive,
      `https://github.com/apalache-mc/apalache/releases/download/v${version}/apalache.tgz`])
  }
  assert.equal(createHash('sha256').update(readFileSync(archive)).digest('hex'), sha256)
  execute(dir, 'extract.log', ['tar', '-xzf', archive])
  const checker = join(dir, 'apalache/bin/apalache-mc')
  assert.equal(execute(run, 'apalache-version.log', [checker, 'version']).trim(), version)
  return checker
}

function verify(cwd, name, checker) {
  const [depth, faultDepth, initial] = bounds[name]
  const input = name + '.qnt.json'
  // Direct JSON handoff uses no gRPC server or ambient daemon.
  execute(cwd, input, [...quint, 'compile', join(root, name + '.qnt'), '--target=json'])
  // A bounded check issues many individually timed SMT queries, especially
  // for the last state of waves. Keep the per-query budget independent.
  const check = (step, limit, code) => execute(cwd, step + '.log', [
    checker, 'check', '--init=' + initial, '--next=' + step, '--inv=safe',
    '--length=' + limit, '--timeout-smt=300', input
  ], code, 7_200_000)
  const valid = check('step', depth, 0)
  // Apalache can exit zero and report the requested length on SmtTimeout.
  const outcomes = [...valid.matchAll(/The outcome is: (\w+)/g)].map(match => match[1])
  assert.deepEqual(outcomes, ['NoError'], `${name} inconclusive at depth ${depth}. See ${cwd}/step.log`)
  assert(valid.includes('Checker reports no error up to computation length ' + depth))
  const faults = [['mutantStep', faultDepth]]
  if (name === 'waves') faults.push(['mutantRefresh', 3], ['mutantExpiry', 4], ['mutantService', 2],
    ['mutantRetention', 2], ['mutantReadback', 2], ['mutantDrain', 3])
  if (name === 'recovery') faults.push(['mutantApproval', 3], ['mutantRevision', 3],
    ['mutantExpiry', 3], ['mutantClaim', 5])
  if (name === 'custody') faults.push(['mutantWindow', 2], ['mutantTicket', 3],
    ['mutantExpiry', 5], ['mutantBaseline', 4], ['mutantPin', 4])
  for (const [mutation, limit] of faults) {
    const broken = check(mutation, limit, 12)
    assert.match(broken, /state invariant [0-9]+ violated/)
    const trace = join(broken.match(/^Output directory: (.+)$/m)[1], 'violation.itf.json')
    const states = JSON.parse(readFileSync(trace)).states
    assert(states.length > 1)
    if (mutation !== 'mutantStep') assert.equal(states.length, limit + 1)
    console.log(`${name} caught ${mutation} at depth ${states.length - 1}.`)
  }
  console.log(`${name} passed depth ${depth}. Detected guard mutation by depth ${faultDepth}.`)
}

const work = mkdtempSync(join(tmpdir(), 'apsides-checker-'))
try {
  assert.equal(execute(run, 'quint-version.log', [...quint, '--version']).trim(), '0.35.0')
  const checker = args.includes('--simulate') ? undefined : install(work)
  for (const name of models.length ? models : Object.keys(bounds)) {
    const cwd = join(run, name)
    mkdirSync(cwd)
    const tests = execute(cwd, 'tests.log', [...quint, 'test', replay(name, cwd),
      '--backend=typescript', '--seed=' + seed, '--out-itf={test}.itf.json'])
    assert.match(tests, /[1-9][0-9]* passing/)
    const random = execute(cwd, 'simulation.log', [...quint, 'run', join(root, name + '.qnt'),
      '--backend=typescript', '--seed=' + seed, '--max-samples=500', '--max-steps=30',
      '--init=' + bounds[name][2], '--invariant=safe', '--verbosity=1'])
    assert.match(random, /No violation found/)
    console.log(`${name} ${tests.match(/[0-9]+ passing/)[0]}, 500 simulations passed.`)
    if (checker) verify(cwd, name, checker)
  }
} finally {
  rmSync(work, { recursive: true, force: true })
}
