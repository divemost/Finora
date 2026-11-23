// The TypeScript side of the differential scenario harness. A scenario is JSON: a list of `{op, input}` steps, a fixed
// clock and optional prefs.json content. The steps run through the app's own `dispatch` (src/main/ipc.ts, with Electron and
// the session replaced by mocks), on a fresh encrypted database with invented data. `kb-cli scenario` runs the same
// scenario in Rust (rust/crates/kb-cli/src/scenario.rs), and scenarios.spec.ts diffs both outputs.
//
// Masked on both sides, because they are random or follow the wall clock: `uid` values (32 hex digits), every column named
// `at` or ending in `_at`, and the keys createdAt / updatedAt / committedAt and sessionId of results. A string `"$session"` in
// the input of a step stands for the sessionId the latest result had (the id of the open import).
//
// Desktop and network, served the same way by `kb-cli scenario` (scenario.rs documents the keys): `dialogs` answers the file
// dialogs in order (null cancels), `http` answers the requests of `net.fetch` in order (a request for another URL fails) and
// the requests seen are returned as `requests`, `readFiles` returns those files as `files`. `$tmp` in any string of the
// scenario is its temporary folder, and that folder in a result string is printed as `$tmp` again. `service` is for the Rust
// side only (the app's `dispatch` has the desktop operations itself). The step `@clock {at}` moves the fake clock (Date only), a
// `token` of a result is masked as `<token>`, and `session.secrets()` hands out an invented account (the export operations).
// A step with `quiet: true` has only its success compared (its answer depends on how far the assistant's turn has got).
// `@settle {until?}` waits until the assistant's answer is over, or waits for approval, or (until: 'text') has some text; `"$confirm"` in an input stands for the
// id of the change the chat waits on (the latest confirm message that was pending in a result), and the ids of the chat's messages are printed as `<id>`.
// A recorded answer with `hang: true` keeps its stream open until the request is aborted. The random id of a custom AI provider (`custom-` and 12 hex digits) is printed as `custom-<id>`, and `"$custom"` in an input stands
// for the latest one a result named in `aiProvider`.
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { vi } from 'vitest'
import type { Db, openDatabase } from '@core/database'
import type { fxChanged } from '@core/fx'
import type { resetImportedSettings } from '@core/settings'
import type { ExecEntry, HttpEntry, MockState } from './electron-mock'

/** An invented key that protects nothing (the same as scenario.rs). */
export const SCENARIO_KEY = '5a5a5a5a5a5a5a5a00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff'
export const DEFAULT_CLOCK = '2026-11-14T10:00:00Z'

export interface Step {
  op: string
  input?: unknown
  actor?: 'user' | 'assistant' | 'system'
  /** Only whether the step worked is compared: its answer depends on how far the assistant's turn has got by then. */
  quiet?: boolean
}
export interface Scenario {
  name: string
  clock?: string
  languages?: string[]
  prefs?: string | null
  steps: Step[]
  /** Rust side: run the steps through the service (service operations on job threads) instead of a bare core. */
  service?: boolean
  dialogs?: (string | null)[]
  http?: HttpEntry[]
  readFiles?: string[]
  /** Answers of the programs the MCP setup runs; also puts the scenario on an invented computer (see scenario.rs). */
  exec?: ExecEntry[]
  /** The system (`process.platform`) the scenario is for; the spec skips it elsewhere. */
  platform?: string
  /** The processor (`process.arch`) the scenario is for; the spec skips it elsewhere. */
  arch?: string
}
export interface Outcome {
  results: unknown[]
  dump: Record<string, { columns: string[]; rows: unknown[][] }>
  prefsFile: string | null
  requests?: { method: string; url: string; body: string | null }[]
  files?: Record<string, string | null>
  commands?: { file: string; args: string[] }[]
}

type Dispatch = (op: string, input: unknown, actor: 'user' | 'assistant' | 'system') => Promise<unknown>

/** Everything of the app the runner uses, from one module graph: the exchange-rate cache of src/core/fx.ts is module state, so
 *  the database, the operations and `fxChanged` must come from the same instance. */
export interface AppModules {
  dispatch: Dispatch
  openDatabase: typeof openDatabase
  fxChanged: typeof fxChanged
  resetImportedSettings: typeof resetImportedSettings
}

/** An invented account for `session.secrets()`: only what an export copies into its header and seals in its payload. The slots
 *  have the shape and length of real ones, so the size of a backup is the same on both sides. */
const SALT = '/9up7mRzONK2x7K9Maf6fw=='
const SEALED = { iv: 'XpgRGgrCuZ1IOegA', ct: '6VtuWfWMl4q5R0qh0A89qjuUIhZdjTCeV5C3z4b8pJ+XDZ3z75Xc2SJFDpJPIZvl' }
const PASSWORD_SLOT = { kdf: { name: 'argon2id', m: 64, t: 1, p: 1, salt: SALT }, sealed: SEALED }
const RECOVERY_SLOT = { kdf: { name: 'hkdf', salt: SALT }, sealed: SEALED }
export const scenarioSecrets = () => ({
  account: { version: 2, mode: 'password', createdAt: '2026-11-14T10:00:00.000Z', twoFactor: false, slots: { recovery: RECOVERY_SLOT, password: PASSWORD_SLOT }, vault: { iv: '', ct: '' }, attempts: { failed: 0, lastFailedAt: null } },
  master: Buffer.alloc(32, 1),
  vault: { dbKey: SCENARIO_KEY }
})

const isTimeColumn = (name: string): boolean => name === 'at' || name.endsWith('_at')
/** A custom AI provider's id is random (`custom-` and 12 hex digits): printed as `custom-<id>`. */
const maskCustom = (s: string): string => s.replace(/custom-[0-9a-f]{12}(?![0-9a-f])/g, 'custom-<id>')
/** The sync tables and the secrets hold this computer's random id (16 hex digits) and the sync key (64): masked there (the same as scenario.rs `mask_sync`). */
const maskSync = (s: string): string => s.replace(/(?<![0-9a-f])[0-9a-f]{16}(?![0-9a-f])/g, '<device>').replace(/(?<![0-9a-f])[0-9a-f]{64}(?![0-9a-f])/g, '<key>')
const maskUid = (s: string): string => maskCustom(s.replace(/(?<![0-9a-f])[0-9a-f]{32}(?![0-9a-f])/g, '<uid>'))

function cell(value: unknown, column: string): unknown {
  if (value === null || value === undefined) return null
  if (isTimeColumn(column)) return '<time>'
  if (Buffer.isBuffer(value)) return value.toString('hex')
  if (typeof value === 'string') return maskUid(value)
  return value
}

function maskResult(value: unknown): unknown {
  if (typeof value === 'string') return /^[0-9a-f]{16}$/.test(value) ? '<device>' : maskCustom(value)
  if (Array.isArray(value)) return value.map(maskResult)
  if (value && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value).map(([k, v]) => [
        maskCustom(k),
        k === 'id' && typeof v === 'string' && typeof (value as { role?: unknown }).role === 'string'
          ? '<id>'
          : (k === 'createdAt' || k === 'updatedAt' || k === 'committedAt') && typeof v === 'string' ? '<time>' : k === 'sessionId' && typeof v === 'string' ? '<session>' : k === 'token' && typeof v === 'string' ? '<token>' : maskResult(v)
      ])
    )
  }
  return value
}

/** The variables and the property of the process that tell the app where its home folder and its resources are. */
const COMPUTER_ENV = ['HOME', 'USERPROFILE', 'XDG_CONFIG_HOME', 'PATH', 'APPDATA', 'LOCALAPPDATA'] as const

/** `exec` of a scenario puts the app on an invented computer: the home folder is `dir/home`, no PATH, the helper program in
 *  `dir/resources`, and the app counts as installed. Returns what puts the real one back. */
function inventedComputer(dir: string, state: MockState, exec: ExecEntry[]): () => void {
  const saved = Object.fromEntries(COMPUTER_ENV.map((k) => [k, process.env[k]]))
  const proc = process as unknown as { resourcesPath?: string }
  const resources = proc.resourcesPath
  process.env.HOME = process.env.USERPROFILE = join(dir, 'home')
  delete process.env.XDG_CONFIG_HOME
  process.env.PATH = ''
  state.exec = [...exec]
  state.commands = []
  state.packaged = true
  proc.resourcesPath = join(dir, 'resources')
  return () => {
    for (const k of COMPUTER_ENV) if (saved[k] === undefined) delete process.env[k]
    else process.env[k] = saved[k]
    proc.resourcesPath = resources
    state.exec = undefined
    state.commands = undefined
    state.packaged = false
  }
}

/** Replaces `$tmp` in every string by `dir`, or (reverse) `dir` by `$tmp`. */
function mapStrings(value: unknown, f: (s: string) => string): unknown {
  if (typeof value === 'string') return f(value)
  if (Array.isArray(value)) return value.map((v) => mapStrings(v, f))
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, mapStrings(v, f)]))
  return value
}

/** The spellings of the scenario folder a result may hold: as given and resolved (on Windows the temporary folder may be spelled
 *  with 8.3 short names, `RUNNER~1`, and the resolved form is the long one), each with `\\` as is, as `/` and doubled (a path
 *  inside a JSON text, such as a settings value). The same as scenario.rs `tmp_roots`. */
function tmpRoots(dir: string): string[] {
  const named = [...new Set([dir, realpathSync.native(dir)])]
  const roots = named.flatMap((n) => [n.replaceAll('\\', '/'), n.replaceAll('\\', '\\\\'), n])
  return [...new Set(roots)].sort((a, b) => b.length - a.length || (a < b ? -1 : 1))
}

/** The scenario folder in a result string printed as `$tmp`. On Windows the paths compare without regard to case, the app joins
 *  them with `\\` and Rust keeps the `/` a scenario wrote, so there the separators of the path after `$tmp` (`\\`, a doubled `\\` or
 *  `/`) are all printed as `/` (kb-cli does the same, scenario.rs `mask_dir`). */
function maskDir(s: string, roots: string[]): string {
  const escape = (r: string): string => r.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  if (process.platform !== 'win32') return roots.reduce((text, root) => text.replaceAll(root, '$tmp'), s)
  const pattern = new RegExp(`(?:${roots.map(escape).join('|')})((?:(?:\\\\\\\\|\\\\|/)[^\\\\/\\s"'<>|:*?]+)*)`, 'gi')
  return s.replace(pattern, (_, tail: string) => '$tmp' + tail.replaceAll('\\\\', '/').replaceAll('\\', '/'))
}

/** Replaces the string "$custom" anywhere in an input by the id of the latest custom AI provider a result named (its `aiProvider`). */
function withCustom(value: unknown, id: string | null): unknown {
  if (value === '$custom') return id
  if (Array.isArray(value)) return value.map((v) => withCustom(v, id))
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, withCustom(v, id)]))
  return value
}

/** Replaces the string "$confirm" anywhere in an input by the id of the change the assistant's chat waits on. */
function withConfirm(value: unknown, id: string | null): unknown {
  if (value === '$confirm') return id
  if (Array.isArray(value)) return value.map((v) => withConfirm(v, id))
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, withConfirm(v, id)]))
  return value
}

/** `@settle`: waits (at most 10 seconds) until the assistant's answer is over, waits for the person's approval, or, with `until: 'text'`, has some text. */
async function settle(dispatch: Dispatch, until: string | undefined): Promise<void> {
  type Status = { busy: boolean; activity: { kind: string } | null; messages: { role: string; text?: string }[] }
  for (let i = 0; i < 400; i++) {
    const status = ((await dispatch('assistant.status', {}, 'user')) as { data?: Status }).data
    const hasText = !!status?.messages.some((m) => m.role === 'assistant' && m.text)
    if (!status?.busy || status.activity?.kind === 'approval' || (until === 'text' && hasText)) return
    await new Promise((resolve) => setTimeout(resolve, 25))
  }
  throw new Error('@settle: the assistant did not settle')
}

/** Replaces the string "$session" anywhere in an input by the id of the import that is open. */
function withSession(value: unknown, id: string | null): unknown {
  if (value === '$session') return id
  if (Array.isArray(value)) return value.map((v) => withSession(v, id))
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, withSession(v, id)]))
  return value
}

export function dump(db: Db): Outcome['dump'] {
  const names = (db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name").all() as { name: string }[]).map((r) => r.name)
  const out: Outcome['dump'] = {}
  for (const name of names) {
    const stmt = db.prepare(`SELECT * FROM "${name}" ORDER BY rowid`)
    const columns = stmt.columns().map((c) => c.name)
    const pairs = new Map<string, string>()
    const pairColumn = columns.indexOf('transfer_pair')
    out[name] = {
      columns,
      rows: (stmt.raw().all() as unknown[][]).map((row) =>
        row.map((v, i) => {
          if (name === 'transactions' && i === pairColumn && typeof v === 'string') {
            if (!pairs.has(v)) pairs.set(v, `<pair ${pairs.size + 1}>`)
            return pairs.get(v)
          }
          const masked = cell(v, columns[i]!)
          return typeof masked === 'string' && (name === 'secrets' || name.startsWith('sync_')) ? maskSync(masked) : masked
        })
      )
    }
  }
  return out
}

export interface RunnerEnv {
  state: MockState
  /** The app's modules, loaded again (fresh module state, so a fresh prefs cache) for every scenario. */
  load: () => Promise<AppModules>
}

export async function runScenario(original: Scenario, env: RunnerEnv): Promise<Outcome> {
  const dir = mkdtempSync(join(process.env.KB_PARITY_TMP ?? tmpdir(), 'kb-scn-'))
  const scenario = mapStrings(original, (s) => s.replaceAll('$tmp', dir)) as Scenario
  const roots = tmpRoots(dir)
  const unTmp = (v: unknown): unknown => mapStrings(v, (s) => maskDir(s, roots))
  const { state } = env
  state.dialogs = [...(scenario.dialogs ?? [])]
  state.http = [...(scenario.http ?? [])]
  const requests: NonNullable<Outcome['requests']> = []
  state.requests = requests
  state.userData = dir
  state.languages = scenario.languages ?? ['en']
  state.unlocked = true
  state.secrets = scenarioSecrets()
  const restoreComputer = scenario.exec ? inventedComputer(dir, state, scenario.exec) : () => {}
  const app = await env.load()
  const { dispatch, fxChanged, resetImportedSettings } = app
  const db = app.openDatabase(join(dir, 'kasboek.db'), SCENARIO_KEY)
  state.db = db
  if (typeof scenario.prefs === 'string') writeFileSync(join(dir, 'prefs.json'), scenario.prefs)
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(new Date(scenario.clock ?? DEFAULT_CLOCK))
  try {
    const results: unknown[] = []
    let session: string | null = null
    let custom: string | null = null
    let confirm: string | null = null
    for (const step of scenario.steps) {
      let result: unknown
      switch (step.op) {
        case '@lock':
          state.unlocked = false
          result = { ok: true, data: null }
          break
        case '@unlock':
          state.unlocked = true
          result = { ok: true, data: null }
          break
        case '@clock':
          vi.setSystemTime(new Date((step.input as { at: string }).at))
          result = { ok: true, data: null }
          break
        case '@writeFile':
          {
            const { path, text } = step.input as { path: string; text: string | null }
            if (text === null) rmSync(path)
            else {
              mkdirSync(dirname(path), { recursive: true })
              writeFileSync(path, text)
            }
            result = { ok: true, data: null }
          }
          break
        case '@settle':
          await settle(dispatch, (step.input as { until?: string } | undefined)?.until)
          result = { ok: true, data: null }
          break
        case '@sql':
          db.exec((step.input as { sql: string }).sql)
          result = { ok: true, data: null }
          break
        case '@fxReload':
          fxChanged(db)
          result = { ok: true, data: null }
          break
        case '@resetImportedSettings':
          {
            const opts = (step.input ?? {}) as { keepSyncKey?: boolean; assistantOff?: boolean }
            result = { ok: true, data: resetImportedSettings(db, { keepSyncKey: opts.keepSyncKey ?? false, assistantOff: opts.assistantOff ?? false }) }
          }
          break
        default:
          result = await dispatch(step.op, step.input === undefined ? null : withConfirm(withCustom(withSession(step.input, session), custom), confirm), step.actor ?? 'user')
      }
      const found = (result as { ok?: boolean; data?: { sessionId?: unknown } } | undefined)?.data?.sessionId
      if (typeof found === 'string') session = found
      const provider = (result as { data?: { aiProvider?: unknown } } | undefined)?.data?.aiProvider
      if (typeof provider === 'string' && /^custom-[0-9a-f]{12}$/.test(provider)) custom = provider
      const shown = (result as { data?: { messages?: { id: string; role: string; state?: string }[] } } | undefined)?.data?.messages
      const waiting = shown?.filter((m) => m.role === 'confirm' && m.state === 'pending').at(-1)
      if (waiting) confirm = waiting.id
      if (step.quiet && (result as { ok?: boolean } | undefined)?.ok) result = { ok: true, data: '<quiet>' }
      results.push(unTmp(maskResult(JSON.parse(JSON.stringify(result)))))
    }
    let prefsFile: string | null = null
    try {
      prefsFile = readFileSync(join(dir, 'prefs.json'), 'utf8')
    } catch {
      prefsFile = null
    }
    const outcome: Outcome = { results, dump: unTmp(dump(db)) as Outcome['dump'], prefsFile }
    if (requests.length > 0) outcome.requests = unTmp(requests) as typeof requests
    if (state.commands && state.commands.length > 0) outcome.commands = unTmp(state.commands) as NonNullable<Outcome['commands']>
    if (scenario.readFiles) {
      outcome.files = Object.fromEntries(
        scenario.readFiles.map((path, i) => {
          try {
            return [original.readFiles![i]!, unTmp(readFileSync(path, 'utf8'))]
          } catch {
            return [original.readFiles![i]!, null]
          }
        })
      )
    }
    return outcome
  } finally {
    vi.useRealTimers()
    restoreComputer()
    db.close()
    rmSync(dir, { recursive: true, force: true })
  }
}
