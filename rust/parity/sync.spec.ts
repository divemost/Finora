// The mixed fleet: one computer running the Electron app's code (src/main/sync/service.ts on its real account code, with Electron and
// the session mocked) and one running the Rust service (`kb-cli service-repl`) sync through ONE store, alternating edits, deletions and
// clashes, until both hold the same rows and the same sync bookkeeping. Once over a shared folder and once over a WebDAV server written
// in this file (it reads whole requests, binds 127.0.0.1:0 and runs on every system). The Rust computer joins through `sync.pickJoin`
// and `transfer.import` of the snapshot the TypeScript computer wrote. All secrets and data are invented.
// Needs: cargo build -p kb-cli (rust/target/{release,debug}/kb-cli, or KB_CLI_BIN).
import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process'
import { createServer, type Server } from 'node:http'
import { mkdirSync } from 'node:fs'
import type { AddressInfo } from 'node:net'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import { SYNC_TABLES } from '@core/sync-schema'
import { load } from './compare'
import { CLI, tempDir } from './helpers'
import type { MockState } from './electron-mock'
import { SCENARIO_KEY } from './scenario-runner'

process.env.TZ = 'UTC'
const state = vi.hoisted((): MockState => ({ userData: '', db: null, unlocked: true, languages: ['en'] }))
vi.mock('electron', async () => (await import('./electron-mock')).electronMock(state))
vi.mock('../../src/main/tray', () => ({ syncTray: vi.fn() }))
vi.mock('../../src/main/splash', () => ({ splashStep: vi.fn() }))
vi.mock('../../src/main/session', async () => ({
  ...(await import('./electron-mock')).sessionMock(state),
  adopt: vi.fn(),
  closeForReplace: vi.fn()
}))

const PW = 'violet-Harbor-83-lantern'
const DAV_USER = 'me'
const DAV_PASSWORD = 'invented-dav-password-1'
const T0 = Date.parse('2026-11-14T10:00:00Z')
const tmp = tempDir('kb-sync-fleet-')
afterAll(() => tmp.remove())

/* ---------- The Rust computer: one service, driven line by line ---------- */

interface Answer {
  ok: boolean
  data?: any
  error?: { code: string; message: string }
}

class RustComputer {
  private child: ChildProcessWithoutNullStreams
  private lines: string[] = []
  private waiting: ((line: string) => void)[] = []

  constructor(dir: string) {
    // A proxy in the environment must not stand between the service and a server on this computer.
    const env = { ...process.env }
    for (const k of ['HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'http_proxy', 'https_proxy', 'all_proxy']) delete env[k]
    this.child = spawn(CLI, ['service-repl', dir], { env })
    createInterface({ input: this.child.stdout }).on('line', (line) => {
      const next = this.waiting.shift()
      if (next) next(line)
      else this.lines.push(line)
    })
    this.child.stderr.resume()
  }

  call(op: string, input?: unknown): Promise<Answer> {
    return new Promise((resolve) => {
      const take = (line: string): void => resolve(JSON.parse(line) as Answer)
      const buffered = this.lines.shift()
      if (buffered !== undefined) take(buffered)
      else this.waiting.push(take)
      this.child.stdin.write(JSON.stringify({ op, input }) + '\n')
    })
  }

  async must(op: string, input?: unknown): Promise<any> {
    const a = await this.call(op, input)
    expect(a.ok, `${op}: ${JSON.stringify(a)}`).toBe(true)
    return a.data
  }

  close(): void {
    this.child.stdin.end()
    this.child.kill()
  }
}

/* ---------- The TypeScript computer ---------- */

type Dispatch = (op: string, input: unknown, actor: string) => Promise<any>
interface Ts {
  dispatch: Dispatch
  db: any
}

async function tsComputer(): Promise<Ts> {
  const app = await load()
  const crypto = await import('@core/crypto')
  crypto.setPasswordKdfForTests({ m: 64, t: 1, p: 1 })
  const account = await import('@core/account')
  const dir = join(tmp.dir, `ts-${Math.random().toString(36).slice(2)}`)
  mkdirSync(dir)
  state.userData = dir
  state.unlocked = true
  const db = app.openDatabase(join(dir, 'kasboek.db'), SCENARIO_KEY)
  state.db = db
  const created = await account.createAccount({ mode: 'password', password: PW, dbKey: SCENARIO_KEY })
  state.secrets = { account: created.account, master: created.master, vault: created.vault }
  const dispatch = app.dispatch as unknown as Dispatch
  const ts = { dispatch, db }
  await must(ts, 'accounts.create', { name: 'Checking', bank: 'Invented Bank', iban: 'BE68 5390 0754 7034', openingBalanceCents: 120000 })
  for (const [i, desc] of ['Groceries', 'Rent', 'Coffee'].entries()) {
    await must(ts, 'transactions.create', { accountId: 1, bookingDate: `2026-11-0${i + 1}`, amountCents: -(1000 + i * 2500), description: desc })
  }
  return ts
}

async function must(ts: Ts, op: string, input: unknown): Promise<any> {
  const r = await ts.dispatch(op, input, 'user')
  expect(r.ok, `${op}: ${JSON.stringify(r)}`).toBe(true)
  return r.data
}

/* ---------- A WebDAV server in memory ---------- */

interface Dav {
  url: string
  close: () => Promise<void>
}

function davServer(): Promise<Dav> {
  const files = new Map<string, { body: Buffer; mtime: number }>()
  const dirs = new Set<string>(['/dav'])
  let clock = Date.parse('2026-11-14T10:00:00Z')
  const expected = 'Basic ' + Buffer.from(`${DAV_USER}:${DAV_PASSWORD}`).toString('base64')
  const clean = (p: string): string => decodeURIComponent(p).replace(/\/+$/, '')
  const parent = (p: string): string => p.slice(0, p.lastIndexOf('/'))
  const server: Server = createServer((req, res) => {
    const chunks: Buffer[] = []
    // The whole request is read before anything is answered: closing a connection with unread data resets it on Windows.
    req.on('data', (c: Buffer) => chunks.push(c))
    req.on('end', () => {
      const body = Buffer.concat(chunks)
      const send = (status: number, text?: Buffer | string, type = 'text/plain'): void => {
        res.writeHead(status, { 'Content-Type': type, 'Content-Length': text === undefined ? 0 : Buffer.byteLength(text) })
        res.end(text)
      }
      if (req.headers.authorization !== expected) return send(401)
      const path = clean(new URL(req.url ?? '/', 'http://x').pathname)
      switch (req.method) {
        case 'MKCOL':
          if (dirs.has(path) || files.has(path)) return send(405)
          if (!dirs.has(parent(path))) return send(409)
          dirs.add(path)
          return send(201)
        case 'PUT':
          if (!dirs.has(parent(path))) return send(409)
          files.set(path, { body, mtime: (clock += 1000) })
          return send(201)
        case 'GET': {
          const f = files.get(path)
          return f ? send(200, f.body, 'application/octet-stream') : send(404)
        }
        case 'DELETE':
          return files.delete(path) ? send(204) : send(404)
        case 'MOVE': {
          const f = files.get(path)
          const to = clean(new URL(String(req.headers.destination)).pathname)
          if (!f) return send(404)
          files.delete(path)
          files.set(to, { ...f, mtime: (clock += 1000) })
          return send(201)
        }
        case 'PROPFIND': {
          if (!dirs.has(path)) return send(404)
          const entry = (p: string, dir: boolean, mtime: number): string =>
            `<d:response><d:href>${encodeURI(p)}${dir ? '/' : ''}</d:href><d:propstat><d:prop><d:getlastmodified>${new Date(mtime).toUTCString()}</d:getlastmodified><d:resourcetype>${dir ? '<d:collection/>' : ''}</d:resourcetype></d:prop></d:propstat></d:response>`
          const children = [
            ...[...dirs].filter((d) => d !== path && parent(d) === path).map((d) => entry(d, true, clock)),
            ...[...files].filter(([f]) => parent(f) === path).map(([f, v]) => entry(f, false, v.mtime))
          ]
          return send(207, `<?xml version="1.0"?><d:multistatus xmlns:d="DAV:">${entry(path, true, clock)}${children.join('')}</d:multistatus>`, 'application/xml')
        }
        default:
          return send(405)
      }
    })
  })
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const port = (server.address() as AddressInfo).port
      resolve({ url: `http://127.0.0.1:${port}/dav/`, close: () => new Promise((done) => { server.closeAllConnections(); server.close(() => done()) }) })
    })
  })
}

/* ---------- What both computers must agree on ---------- */

type Tables = Record<string, { columns: string[]; rows: unknown[][] }>

function tsTables(db: any): Tables {
  const names = (db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'").all() as { name: string }[]).map((r) => r.name)
  return Object.fromEntries(
    names.map((name) => {
      const stmt = db.prepare(`SELECT * FROM "${name}" ORDER BY rowid`)
      return [name, { columns: stmt.columns().map((c: { name: string }) => c.name), rows: stmt.raw().all() as unknown[][] }]
    })
  )
}

const objects = (t: Tables, name: string): Record<string, any>[] => t[name]!.rows.map((r) => Object.fromEntries(t[name]!.columns.map((c, i) => [c, r[i]])))

/** The synced rows of a computer, by their global id, with foreign keys as global ids: the same on both when they agree. */
function records(t: Tables): Record<string, unknown[]> {
  const uid = (table: string, id: unknown): unknown => (id === null ? null : (objects(t, table).find((r) => r.id === id)?.uid ?? 'missing'))
  const out: Record<string, unknown[]> = {}
  for (const s of SYNC_TABLES) {
    const rows = objects(t, s.table).filter((r) => (s.table === 'fx_rates' ? r.source === 'manual' : s.table === 'settings' ? r.key === 'currency' : true))
    out[s.table] = rows
      .map((r) => ({ uid: r.uid, ...Object.fromEntries(s.cols.map((c) => [c, s.fks[c] ? uid(s.fks[c]!, r[c]) : r[c]])) }))
      // The same category made on two computers: each keeps its own name and gives the other's one a number, so only the number differs.
      .map((r: any) => (s.table === 'categories' ? { ...r, name: String(r.name).replace(/ \(\d+\)$/, '') } : r))
      .sort((a, b) => (a.uid < b.uid ? -1 : 1))
  }
  return out
}

/** `sync_rows` of a computer. What a deleted row held is its own business: an edit that was made here and arrives there after the deletion is dropped there. */
const bookkeeping = (t: Tables): unknown[] => t.sync_rows!.rows.map((r) => (r[4] === null ? r.slice() : [r[0], r[1], null, null, r[4]])).sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b)))

/* ---------- The fleet ---------- */

function fleet(kind: 'folder' | 'webdav'): void {
  describe(`one TypeScript and one Rust computer over a ${kind} store`, () => {
    let dav: Dav | null = null
    let rust: RustComputer
    let ts: Ts
    const shared = join(tmp.dir, `shared-${kind}`)
    let minute = 0

    /** Both clocks move together, so both write times in the same order. */
    const at = async (seconds: number): Promise<void> => {
      vi.setSystemTime(new Date(T0 + seconds * 1000))
      await rust.must('@clock', { ms: T0 + seconds * 1000 })
    }
    const place = (): object => (dav ? { webdav: { url: dav.url, user: DAV_USER, password: DAV_PASSWORD } } : {})
    const tsNow = async (): Promise<any> => {
      const status = await must(ts, 'sync.now', {})
      expect(status.error, JSON.stringify(status)).toBeNull()
      return status
    }
    const rustNow = async (): Promise<any> => {
      const status = await rust.must('sync.now', {})
      expect(status.error, JSON.stringify(status)).toBeNull()
      return status
    }
    const rustTables = async (): Promise<Tables> => (await rust.must('@dump')) as Tables
    const rustId = async (table: string, field: string, value: string): Promise<number> => {
      const row = objects(await rustTables(), table).find((r) => r[field] === value)
      expect(row, `${table} ${field}=${value} on the Rust computer`).toBeTruthy()
      return row!.id
    }
    const tsId = (table: string, field: string, value: string): number => {
      const row = objects(tsTables(ts.db), table).find((r) => r[field] === value)
      expect(row, `${table} ${field}=${value} on the TypeScript computer`).toBeTruthy()
      return row!.id
    }

    beforeAll(async () => {
      vi.useFakeTimers({ toFake: ['Date'] })
      vi.setSystemTime(new Date(T0))
      if (kind === 'webdav') {
        // The TypeScript side uses the real `fetch` here: the electron mock stubs it for the recorded answers of the scenarios.
        vi.unstubAllGlobals()
        dav = await davServer()
      }
      mkdirSync(shared, { recursive: true })
      ts = await tsComputer()
      const dir = join(tmp.dir, `rust-${kind}`)
      mkdirSync(dir)
      rust = new RustComputer(dir)
      await rust.must('@clock', { ms: T0 })
    })

    afterAll(async () => {
      rust?.close()
      await dav?.close()
      vi.useRealTimers()
    })

    it('the TypeScript computer starts, the Rust computer joins through the snapshot', async () => {
      state.dialogs = [shared]
      const started = await must(ts, 'sync.start', place())
      expect(started).toMatchObject({ state: 'on', kind, error: null })
      await rust.must('@dialogs', [shared])
      const picked = await rust.must('sync.pickJoin', place())
      expect(picked.fileName).toMatch(/\.kasboek$/)
      await rust.must('transfer.import', { token: picked.token, password: PW })
      const status = await rust.must('sync.status', {})
      expect(status).toMatchObject({ state: 'on', kind })
      expect(JSON.stringify(status)).not.toContain(DAV_PASSWORD)
      // Same data to start with: the snapshot.
      expect(records(await rustTables())).toEqual(records(tsTables(ts.db)))
    })

    it('edits, deletions and clashes alternate until both computers hold the same data', async () => {
      // 1. The TypeScript computer adds and edits: whole and fractional numbers, a category, a budget, a manual rate.
      await at((minute += 60))
      await must(ts, 'transactions.create', { accountId: 1, bookingDate: '2026-11-05', amountCents: -1250, description: 'TS lunch' })
      await must(ts, 'transactions.create', { accountId: 1, bookingDate: '2026-11-06', amountCents: 3_000_000_000, description: 'TS big' })
      await must(ts, 'categories.create', { name: 'Twice', kind: 'expense' })
      await must(ts, 'budgets.set', { categoryId: 3, month: '2026-11', amountCents: 40000 })
      await must(ts, 'fx.setRate', { currency: 'USD', date: '2026-11-01', perEur: 1.25 })
      await must(ts, 'fx.setRate', { currency: 'GBP', date: '2026-11-01', perEur: 2 })
      await must(ts, 'transactions.update', { id: 2, notes: 'rent notes from TS' })
      // The Rust computer makes the same category before it has heard of the other: the same thing made on two computers.
      await rust.must('categories.create', { name: 'Twice', kind: 'expense' })
      await tsNow()
      await rustNow()
      await tsNow()

      // 2. The Rust computer adds and deletes a row the other made.
      await at((minute += 60))
      await rust.must('transactions.create', { accountId: 1, bookingDate: '2026-11-07', amountCents: -990, description: 'Rust dinner' })
      await rust.must('transactions.delete', { ids: [await rustId('transactions', 'description', 'TS lunch')] })
      await rust.must('budgets.set', { categoryId: 3, month: '2026-11', amountCents: 25000 })
      await rustNow()
      await tsNow()

      // 3. A real clash: both change the same field before either has heard of the other. And an edit against a deletion.
      await at((minute += 60))
      await must(ts, 'transactions.update', { id: 1, description: 'Clash from TS' })
      await must(ts, 'transactions.delete', { ids: [3] })
      await rust.must('transactions.update', { id: 1, description: 'Clash from Rust' })
      await rust.must('transactions.update', { id: 3, notes: 'edited after the deletion elsewhere' })
      await rust.must('transactions.update', { id: await rustId('transactions', 'description', 'TS big'), notes: 'Rust note' })
      // A change is stamped when it goes out, so the clocks say who is later: the TypeScript computer sends at +1 s, the Rust one at +2 s.
      await at(minute + 1)
      await tsNow()
      await at(minute + 2)
      for (const round of [rustNow, tsNow, rustNow]) await round()

      // 4. Quiet rounds change nothing.
      const before = bookkeeping(await rustTables())
      await at((minute += 60))
      await tsNow()
      await rustNow()
      expect(bookkeeping(await rustTables())).toEqual(before)

      const [mine, theirs] = [tsTables(ts.db), await rustTables()]
      expect(records(theirs)).toEqual(records(mine))
      expect(bookkeeping(theirs)).toEqual(bookkeeping(mine))
      // The clash went to the later change, on both.
      expect(objects(mine, 'transactions').find((r) => r.id === 1)!.description).toBe('Clash from Rust')
      expect(objects(theirs, 'transactions').find((r) => r.id === 1)!.description).toBe('Clash from Rust')
      // The deletion won over the edit; the category made twice exists twice; the whole real is stored whole.
      expect(objects(mine, 'transactions').some((r) => r.id === 3)).toBe(false)
      expect(objects(mine, 'categories').filter((r) => String(r.name).startsWith('Twice')).length).toBe(2)
      expect(objects(theirs, 'fx_rates').find((r) => r.currency === 'GBP')!.per_eur).toBe(2)
      expect(tsId('transactions', 'description', 'Rust dinner')).toBeGreaterThan(0)
      // Both saw the other, and neither is left with changes that wait for a row.
      for (const t of [mine, theirs]) expect(t.sync_pending!.rows.length).toBe(0)
      const conflicts = [...objects(mine, 'sync_conflicts'), ...objects(theirs, 'sync_conflicts')].map((c) => String(c.summary))
      expect(conflicts.length).toBeGreaterThan(0)
      expect(conflicts.some((c) => c.includes('description was changed on two computers'))).toBe(true)
      expect(conflicts.some((c) => c.includes('was deleted on another computer, after it was changed here'))).toBe(true)
    })

    it('stopping on the Rust computer leaves the other computer syncing', async () => {
      const stopped = await rust.must('sync.stop', {})
      expect(stopped.state).toBe('off')
      await at((minute += 60))
      await must(ts, 'transactions.create', { accountId: 1, bookingDate: '2026-11-08', amountCents: -100, description: 'after stop' })
      expect((await tsNow()).state).toBe('on')
    })
  })
}

fleet('folder')
fleet('webdav')
