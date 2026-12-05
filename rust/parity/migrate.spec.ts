// The converter, end to end. The TypeScript app (the reference, which writes Kasboek's file format) exports; `finora-migrate`
// turns the file into a Finora export with a new password and a new recovery key; kb-cli and the Rust service open and import
// it. What arrives must equal what left: the bytes of the database, its dump, the vault (the 2FA secret too), and, through the whole
// service, every table. The Rust move (`transfer.movePick` / `transfer.move`) reads the same Kasboek files without the converter. Covers schema 1 and 15, a password, a password with 2FA (a fixed clock), the recovery key, a device-mode
// file, an old scrypt slot and a backup. The refusals of the tool are tested in its own crate (rust/apps/finora-migrate).
// All secrets are invented.
// Needs: cargo build -p kb-cli, and cargo build -p finora-migrate --features test-clock (the binaries in rust/target/{release,debug},
// or KB_CLI_BIN and KB_MIGRATE_BIN).
import { createHash, scryptSync } from 'node:crypto'
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import { createAccount, setPasswordless, setTwoFactor, type AccountData, type Vault } from '@core/account'
import { seal, setPasswordKdfForTests } from '@core/crypto'
import { encodeTransfer } from '@core/transfer-format'
import { totpAt } from '@core/totp'
import { load } from './compare'
import { KEY_HEX, SCHEMA_VERSION, cli, cliText, openAtSchema, seed, tempDir } from './helpers'
import { migrate } from './migrate-tool'
import type { MockState } from './electron-mock'
import { dump, SCENARIO_KEY, type Outcome } from './scenario-runner'

process.env.TZ = 'UTC'
const state = vi.hoisted((): MockState => ({ userData: '', db: null, unlocked: true, languages: ['en'] }))
const adopted = vi.hoisted(() => ({ calls: [] as unknown[][] }))
vi.mock('electron', async () => (await import('./electron-mock')).electronMock(state))
vi.mock('../../src/main/tray', () => ({ syncTray: vi.fn() }))
vi.mock('../../src/main/splash', () => ({ splashStep: vi.fn() }))
vi.mock('../../src/main/session', async () => ({
  ...(await import('./electron-mock')).sessionMock(state),
  adopt: vi.fn(async (...args: unknown[]) => void adopted.calls.push(args)),
  // The real one closes the database before the import renames the staged file over kasboek.db; Windows cannot replace an open file.
  closeForReplace: vi.fn(() => {
    state.db?.close()
    state.db = null
  })
}))

const PW = 'violet-Harbor-83-lantern'
const NEW_PW = 'amber-Falcon-52-orchard'
const CLOCK = '2026-11-14T10:00:00Z'
const tmp = tempDir('kb-transfer-')
afterAll(() => tmp.remove())

/** The tables an import must reproduce. `settings` is reset by an import and `audit_log` gets its own entries. */
const moved = (d: Outcome['dump']): Outcome['dump'] => Object.fromEntries(Object.entries(d).filter(([name]) => name !== 'settings' && name !== 'audit_log'))

function rust(scenario: object): Outcome {
  const file = join(tmp.dir, `scenario-${Math.random().toString(36).slice(2)}.json`)
  writeFileSync(file, JSON.stringify({ name: 'transfer parity', service: true, clock: CLOCK, ...scenario }))
  return JSON.parse(cliText(['scenario', file])) as Outcome
}

const ok = (o: Outcome, i: number): any => {
  const r = o.results[i] as { ok: boolean; data?: unknown; error?: unknown }
  expect(r.ok, JSON.stringify(r)).toBe(true)
  return r.data
}
const failed = (o: Outcome, i: number): { code: string; message: string } => {
  const r = o.results[i] as { ok: boolean; error?: { code: string; message: string } }
  expect(r.ok).toBe(false)
  return r.error!
}

interface Ts {
  dispatch: (op: string, input: unknown, actor: string) => Promise<any>
  db: Awaited<ReturnType<Awaited<ReturnType<typeof load>>['openDatabase']>>
  dir: string
  service: typeof import('../../src/main/transfer/service')
  secrets: { account: AccountData; master: Buffer; vault: Vault; recoveryKey: string }
}

/** A TypeScript app with an invented account and data. `totp` makes it a 2FA account. */
async function tsApp(opts: { totp?: string } = {}): Promise<Ts> {
  const app = await load()
  const crypto = await import('@core/crypto')
  crypto.setPasswordKdfForTests({ m: 64, t: 1, p: 1 })
  const account = await import('@core/account')
  const dir = join(tmp.dir, `ts-${Math.random().toString(36).slice(2)}`)
  const { mkdirSync } = await import('node:fs')
  mkdirSync(dir)
  state.userData = dir
  state.languages = ['en']
  state.unlocked = true
  const db = app.openDatabase(join(dir, 'kasboek.db'), SCENARIO_KEY)
  state.db = db
  const created = await account.createAccount({ mode: 'password', password: PW, dbKey: SCENARIO_KEY })
  let { account: acc, vault } = created
  if (opts.totp) ({ account: acc, vault } = account.setTwoFactor(acc, created.master, vault, { secret: opts.totp, lastStep: -1 }))
  state.secrets = { account: acc, master: created.master, vault }
  const dispatch = app.dispatch as unknown as Ts['dispatch']
  const must = async (op: string, input: unknown): Promise<any> => {
    const r = await dispatch(op, input, 'user')
    expect(r.ok, JSON.stringify(r)).toBe(true)
    return r.data
  }
  const a = await must('accounts.create', { name: 'Checking', bank: 'Invented Bank', iban: 'BE68 5390 0754 7034', openingBalanceCents: 120000 })
  const b = await must('accounts.create', { name: 'Savings', bank: 'Invented Bank', iban: 'BE71 0961 2345 6769', openingBalanceCents: 500000 })
  for (const [i, desc] of ['Groceries', 'Rent', 'Coffee'].entries()) {
    await must('transactions.create', { accountId: i === 1 ? b.id : a.id, bookingDate: `2026-11-0${i + 1}`, amountCents: -(1000 + i * 2500), description: desc })
  }
  const service = await import('../../src/main/transfer/service')
  return { dispatch, db, dir, service, secrets: { account: acc, master: created.master, vault, recoveryKey: created.recoveryKey } }
}

async function tsExport(ts: Ts, file: string): Promise<void> {
  state.dialogs = [file]
  const r = await ts.dispatch('transfer.export', {}, 'user')
  expect(r).toEqual({ ok: true, data: { file } })
}

/** The old file through the converter: a new password and a new recovery key; the result opens only as a Finora file. */
function convert(oldFile: string, old: { password?: string; code?: string; recoveryKey?: string }): { file: string; recoveryKey: string } {
  const file = oldFile.replace(/\.kasboek$/, '.finora')
  const r = migrate(oldFile, file, { ...old, newPassword: NEW_PW, nowMs: Date.parse(CLOCK) })
  expect(r.status, r.stdout + r.stderr).toBe(0)
  expect(r.recoveryKey).toMatch(/^([A-Z2-7]{4}-){7}[A-Z2-7]{4}$/)
  expect(existsSync(file)).toBe(true)
  return { file, recoveryKey: r.recoveryKey! }
}

beforeAll(() => {
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(new Date(CLOCK))
})

describe('TypeScript exports, the converter converts, Rust imports', () => {
  const variants: { name: string; old: (ts: Ts, code?: string) => object; totp?: string; recovery?: boolean }[] = [
    { name: 'with the password', old: () => ({ password: PW }) },
    { name: 'with the recovery key as typed', old: (ts) => ({ recoveryKey: ts.secrets.recoveryKey.toLowerCase().replaceAll('-', ' ') }), recovery: true },
    { name: 'with the password and a 2FA code', old: (_ts, code) => ({ password: PW, code }), totp: 'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ' },
    { name: 'with the recovery key of a 2FA account (no code)', old: (ts) => ({ recoveryKey: ts.secrets.recoveryKey }), totp: 'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ', recovery: true }
  ]
  for (const v of variants) {
    it(`moves the data ${v.name}`, async () => {
      const ts = await tsApp({ totp: v.totp })
      const exported = join(tmp.dir, `ts-export-${Math.random().toString(36).slice(2)}.kasboek`)
      await tsExport(ts, exported)
      const code = v.totp ? totpAt(v.totp, Date.parse(CLOCK) / 1000) : undefined
      const converted = convert(exported, v.old(ts, code))
      // The converted file opens with the NEW password (the same 2FA code still works) or the NEW recovery key.
      const credentials = v.recovery ? { recoveryKey: converted.recoveryKey } : { password: NEW_PW, ...(code ? { code } : {}) }
      const out = rust({
        dialogs: [converted.file],
        steps: [{ op: 'transfer.pick' }, { op: 'transfer.import', input: { token: '$token', ...credentials } }, { op: 'accounts.list' }]
      })
      const picked = ok(out, 0)
      expect(picked).toMatchObject({ kind: 'export', mode: 'password', hasPassword: true, twoFactor: !!v.totp, needsNewPassword: false })
      const done = ok(out, 1)
      expect(done.status).toMatchObject({ state: 'unlocked', recovered: !!v.recovery })
      expect(ok(out, 2).map((a: { name: string }) => a.name)).toEqual(['Checking', 'Savings'])
      expect(moved(out.dump)).toEqual(moved(dump(ts.db)))
    })
  }

  for (const v of variants) {
    it(`the Rust move takes the Kasboek file itself ${v.name}`, async () => {
      const ts = await tsApp({ totp: v.totp })
      const exported = join(tmp.dir, `ts-export-${Math.random().toString(36).slice(2)}.kasboek`)
      await tsExport(ts, exported)
      const code = v.totp ? totpAt(v.totp, Date.parse(CLOCK) / 1000) : undefined
      const opened = v.recovery ? { recoveryKey: v.old(ts).recoveryKey, newPassword: NEW_PW } : { password: PW, ...(code ? { code } : {}) }
      const out = rust({
        dialogs: [exported],
        steps: [{ op: 'transfer.movePick' }, { op: 'transfer.move', input: { token: '$token', ...opened } }, { op: 'accounts.list' }]
      })
      expect(ok(out, 0)).toMatchObject({ format: 'legacy', kind: 'export', mode: 'password', hasPassword: true, twoFactor: !!v.totp, needsNewPassword: false })
      expect(ok(out, 0)).not.toHaveProperty('appVersion')
      const done = ok(out, 1)
      expect(done.status).toMatchObject({ state: 'unlocked', recovered: false, twoFactor: !!v.totp })
      expect(done.counts).toEqual({ transactions: 3, accounts: 2 })
      expect(done.recoveryKey).toMatch(/^([A-Z2-7]{4}-){7}[A-Z2-7]{4}$/)
      expect(done.recoveryKey).not.toBe(ts.secrets.recoveryKey)
      expect(ok(out, 2).map((a: { name: string }) => a.name)).toEqual(['Checking', 'Savings'])
      // What arrives is what left: every table but the ones an import resets or writes itself.
      expect(moved(out.dump)).toEqual(moved(dump(ts.db)))
    })
  }

  it('resets what a file from elsewhere must not bring, and never switches the assistant on, the way the TypeScript import does', async () => {
    const a = await tsApp()
    state.dialogs = ['/somewhere/else']
    for (const [op, input] of [
      ['settings.update', { hideAccountNumbers: false, assistantEnabled: true }],
      ['backup.chooseFolder', {}],
      ['backup.configureAuto', { enabled: true, keep: 3 }]
    ] as const) {
      expect((await a.dispatch(op, input, 'user')).ok).toBe(true)
    }
    const file = join(tmp.dir, 'untrusted.kasboek')
    await tsExport(a, file)

    // The TypeScript import, on a computer where the assistant is off.
    const b = await tsApp()
    expect((await b.dispatch('settings.update', { assistantEnabled: false }, 'user')).ok).toBe(true)
    const picked = await b.service.describeTransfer(file)
    adopted.calls.length = 0
    const tsReset = await b.service.importTransfer({ token: picked.token, password: PW })
    const vault = (adopted.calls[0] as [AccountData, Buffer, Vault, boolean])[2]
    b.db.close()
    const imported = (await load()).openDatabase(join(b.dir, 'kasboek.db'), vault.dbKey)
    state.db = imported
    state.unlocked = true
    const tsSettings = (await ((await load()).dispatch as unknown as Ts['dispatch'])('settings.get', {}, 'user')).data
    imported.close()

    const converted = convert(file, { password: PW })
    const out = rust({
      dialogs: [converted.file],
      steps: [
        { op: 'settings.update', input: { assistantEnabled: false } },
        { op: 'transfer.pick' },
        { op: 'transfer.import', input: { token: '$token', password: NEW_PW } },
        { op: 'settings.get' }
      ]
    })
    expect(ok(out, 2).reset).toEqual(tsReset)
    expect(tsReset).toContain('autoBackup')
    expect(ok(out, 3)).toEqual(tsSettings)
    expect(tsSettings).toMatchObject({ assistantEnabled: false, hideAccountNumbers: true, autoBackupEnabled: false, autoBackupFolder: null })
  })
})

describe('every kind of Kasboek file through the converter, opened by kb-cli', () => {
  const NOW_MS = Date.parse(CLOCK)
  const TOTP_SECRET = 'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ'
  const sha = (b: Buffer): string => createHash('sha256').update(b).digest('hex')
  const dbPath = (schema: number): string => join(tmp.dir, `payload-${schema}.db`)
  const dbFiles = new Map<number, Buffer>()

  beforeAll(() => {
    for (const schema of [1, SCHEMA_VERSION]) {
      const db = openAtSchema(dbPath(schema), KEY_HEX, schema)
      seed(db, schema)
      db.close()
      dbFiles.set(schema, readFileSync(dbPath(schema)))
    }
  })

  /** A slot an early version made: scrypt in place of Argon2id, sealed with the label of the reference. */
  const scryptSlot = (master: Buffer): AccountData['slots']['password'] => {
    const salt = Buffer.from('a0a1a2a3a4a5a6a7a8a9aaabacadaeaf', 'hex')
    const key = scryptSync(PW.normalize('NFKC'), salt, 32, { N: 16384, r: 8, p: 1, maxmem: 256 * 1024 * 1024 })
    return { kdf: { name: 'scrypt', N: 16384, r: 8, p: 1, salt: salt.toString('base64') }, sealed: seal(key, master, 'kasboek:slot:password') }
  }

  const cases: { name: string; schema: number; kind?: 'export' | 'backup'; device?: boolean; totp?: boolean; scrypt?: boolean }[] = [
    { name: 'schema 1, password', schema: 1 },
    { name: 'schema 15, password', schema: SCHEMA_VERSION },
    { name: 'schema 15, password and 2FA', schema: SCHEMA_VERSION, totp: true },
    { name: 'schema 15, a backup', schema: SCHEMA_VERSION, kind: 'backup' },
    { name: 'schema 1, an old scrypt slot', schema: 1, scrypt: true },
    { name: 'schema 15, device mode (opened with the recovery key)', schema: SCHEMA_VERSION, device: true },
    { name: 'schema 15, device mode with 2FA', schema: SCHEMA_VERSION, device: true, totp: true }
  ]
  type Case = (typeof cases)[number]
  /** A Kasboek file of this kind, as the TypeScript app writes it, and what opens it. */
  async function oldFileOf(c: Case): Promise<{ old: string; created: Awaited<ReturnType<typeof createAccount>>; master: Buffer; dbFile: Buffer }> {
    setPasswordKdfForTests({ m: 64, t: 1, p: 1 })
    const created = await createAccount({ mode: 'password', password: PW, dbKey: KEY_HEX })
    setPasswordKdfForTests(null)
    let { account, vault } = created
    const { master } = created
    if (c.scrypt) account = { ...account, slots: { ...account.slots, password: scryptSlot(master) } }
    if (c.totp) ({ account, vault } = setTwoFactor(account, master, vault, { secret: TOTP_SECRET, lastStep: -1 }))
    if (c.device) account = setPasswordless(account, master)
    const dbFile = dbFiles.get(c.schema)!
    const old = join(tmp.dir, `old-${Math.random().toString(36).slice(2)}.kasboek`)
    writeFileSync(old, encodeTransfer({ kind: c.kind ?? 'export', account, master, vault, dbFile, appVersion: '0.22.2', schemaVersion: c.schema }))
    return { old, created, master, dbFile }
  }

  for (const c of cases) {
    it(`the Rust move takes it too: ${c.name}`, async () => {
      const { old, created, dbFile } = await oldFileOf(c)
      const code = c.totp ? totpAt(TOTP_SECRET, NOW_MS / 1000) : undefined
      const opened = c.device ? { recoveryKey: created.recoveryKey, newPassword: NEW_PW } : { password: PW, ...(code ? { code } : {}) }
      const out = rust({ dialogs: [old], steps: [{ op: 'transfer.movePick' }, { op: 'transfer.move', input: { token: '$token', ...opened } }] })
      expect(ok(out, 0)).toMatchObject({ format: 'legacy', kind: c.kind ?? 'export', mode: c.device ? 'device' : 'password', twoFactor: !!c.totp })
      const done = ok(out, 1)
      expect(done.status).toMatchObject({ state: 'unlocked', mode: 'password', twoFactor: !!c.totp })
      expect(done.counts.accounts).toBeGreaterThan(0)
      // The whole schema-15 database arrives as it left (the older one is migrated, so there only the move's own counts are checked).
      if (c.schema === SCHEMA_VERSION) {
        const copy = join(tmp.dir, `compare-${Math.random().toString(36).slice(2)}.db`)
        writeFileSync(copy, dbFile)
        const db = (await load()).openDatabase(copy, KEY_HEX, { migrate: false })
        const expected = dump(db)
        db.close()
        expect(moved(out.dump)).toEqual(moved(expected))
      }
    })
  }

  for (const c of cases) {
    it(c.name, async () => {
      const { old, created, master, dbFile } = await oldFileOf(c)
      const code = c.totp ? totpAt(TOTP_SECRET, NOW_MS / 1000) : undefined
      const converted = convert(old, c.device ? { recoveryKey: created.recoveryKey } : { password: PW, ...(code ? { code } : {}) })

      // With the new password (and the same 2FA code, still good) ...
      const out = join(tmp.dir, `out-${Math.random().toString(36).slice(2)}.db`)
      const byPassword = cli(['transfer-open', converted.file, out, String(NOW_MS / 1000), 'password', NEW_PW, ...(code ? [code] : [])])
      expect(byPassword.header).toMatchObject({ format: 2, kind: 'export', mode: 'password', schemaVersion: c.schema, twoFactor: !!c.totp })
      expect(byPassword.usedRecovery).toBe(false)
      expect(byPassword.dbSha256).toBe(sha(dbFile))
      expect(sha(readFileSync(out))).toBe(sha(dbFile))
      expect(byPassword.vault.dbKey).toBe(KEY_HEX)
      if (c.totp) expect(byPassword.vault.totp.secret).toBe(TOTP_SECRET)
      else expect(byPassword.vault.totp).toBeUndefined()
      // ... the master key is a new one, and the new recovery key opens it too.
      expect(byPassword.master).not.toBe(master.toString('hex'))
      const byRecovery = cli(['transfer-open', converted.file, out + '.2', String(NOW_MS / 1000), 'recovery', converted.recoveryKey])
      expect(byRecovery.usedRecovery).toBe(true)
      expect(byRecovery.master).toBe(byPassword.master)
      // The data is what the TypeScript side made: the same dump of the database.
      expect(cliText(['db-dump', out, KEY_HEX])).toBe(cliText(['db-dump', dbPath(c.schema), KEY_HEX]))
      // The old file and its secrets are no Finora export, and the old recovery key does not open the new one.
      expect(() => cli(['transfer-open', old, out + '.3', String(NOW_MS / 1000), 'password', PW])).toThrow(/transfer\.not_finora/)
      expect(() => cli(['transfer-open', converted.file, out + '.4', String(NOW_MS / 1000), 'recovery', created.recoveryKey])).toThrow(/transfer\.wrong_credentials/)
      expect(() => cli(['transfer-open', converted.file, out + '.5', String(NOW_MS / 1000), 'password', PW, ...(code ? [code] : [])])).toThrow(/transfer\.wrong_credentials/)
    })
  }
})
