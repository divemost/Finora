// An independent writer and reader of the bytes Finora's formats are made of: key slots, the sealed vault and the export file. It is
// written here with plain node:crypto and hash-wasm and shares no code with the Rust side, so that `fixtures/kat.json` and the files
// made from it check kb-crypto against something that did not come from it.
//
// The reference TypeScript (src/core) writes the same formats with Kasboek's names; the magic and the labels fed into the key
// derivations are the only things that differ. They are the one `Ids` below, so the code that follows is the reference's code
// with those names (src/core/crypto.ts, account.ts, transfer-format.ts). The types and the pure helpers (recovery keys, TOTP)
// come from the reference as they are.
import { createCipheriv, createDecipheriv, hkdfSync, randomBytes, scryptSync, timingSafeEqual } from 'node:crypto'
import { argon2id } from 'hash-wasm'
import type { AccountData, AuthMode, Vault } from '@core/account'
import type { Kdf, Sealed, Slot } from '@core/crypto'
import { AppError } from '@core/errors'
import { newRecoveryKey, normalizeRecoveryKey, verifyTotp } from '@core/totp'

/** The magic of an export and the labels of the key derivations and of the associated data. */
export interface Ids {
  magic: string
  fileInfo: string
  slotHkdf: string
  slotPassword: string
  slotRecovery: string
  vault: string
}

export const FINORA: Ids = {
  magic: 'FINORA02',
  fileInfo: 'finora:file:v2',
  slotHkdf: 'finora:slot',
  slotPassword: 'finora:slot:password',
  slotRecovery: 'finora:slot:recovery',
  vault: 'finora:vault'
}

export type { Slot, Sealed }

/** The cost the app uses, and the cheap one of the tests. */
export const PASSWORD_COST = { m: 128 * 1024, t: 3, p: 4 }
export const CHEAP_COST = { m: 64, t: 1, p: 1 }

/* ---------- AES-GCM and HKDF ---------- */

export function seal(key: Buffer, plain: Buffer, label: string): Sealed {
  const iv = randomBytes(12)
  const c = createCipheriv('aes-256-gcm', key, iv)
  c.setAAD(Buffer.from(label, 'utf8'))
  const ct = Buffer.concat([c.update(plain), c.final(), c.getAuthTag()])
  return { iv: iv.toString('base64'), ct: ct.toString('base64') }
}

export function unseal(key: Buffer, sealed: Sealed, label: string): Buffer | null {
  try {
    const buf = Buffer.from(sealed.ct, 'base64')
    const d = createDecipheriv('aes-256-gcm', key, Buffer.from(sealed.iv, 'base64'))
    d.setAAD(Buffer.from(label, 'utf8'))
    d.setAuthTag(buf.subarray(buf.length - 16))
    return Buffer.concat([d.update(buf.subarray(0, buf.length - 16)), d.final()])
  } catch {
    return null
  }
}

export const hkdf = (key: Buffer, salt: Buffer, info: string): Buffer => Buffer.from(hkdfSync('sha256', key, salt, Buffer.from(info, 'utf8'), 32))

/* ---------- Slots ---------- */

export async function deriveSlotKey(secret: string, kdf: Kdf, ids: Ids = FINORA): Promise<Buffer> {
  const salt = Buffer.from(kdf.salt, 'base64')
  if (kdf.name === 'hkdf') return hkdf(Buffer.from(secret, 'utf8'), salt, ids.slotHkdf)
  if (kdf.name === 'argon2id') {
    if (kdf.m > 1024 * 1024 || kdf.t > 10 || kdf.p > 16 || kdf.m < 8 * kdf.p) throw new AppError('crypto.unsupported', 'These key settings are not supported.')
    const out = await argon2id({ password: secret.normalize('NFKC'), salt, parallelism: kdf.p, iterations: kdf.t, memorySize: kdf.m, hashLength: 32, outputType: 'binary' })
    return Buffer.from(out)
  }
  if (kdf.N > 2 ** 20 || kdf.r > 16 || kdf.p > 4) throw new AppError('crypto.unsupported', 'These key settings are not supported.')
  return scryptSync(secret.normalize('NFKC'), salt, 32, { N: kdf.N, r: kdf.r, p: kdf.p, maxmem: 256 * 1024 * 1024 })
}

const slotLabel = (ids: Ids, kind: 'password' | 'recovery'): string => (kind === 'password' ? ids.slotPassword : ids.slotRecovery)

export async function makeSlot(master: Buffer, secret: string, kind: 'password' | 'recovery', cost = PASSWORD_COST, ids: Ids = FINORA): Promise<Slot> {
  const salt = randomBytes(16).toString('base64')
  const kdf: Kdf = kind === 'password' ? { name: 'argon2id', ...cost, salt } : { name: 'hkdf', salt }
  return { kdf, sealed: seal(await deriveSlotKey(secret, kdf, ids), master, slotLabel(ids, kind)) }
}

export async function openSlot(slot: Slot, secret: string, kind: 'password' | 'recovery', ids: Ids = FINORA): Promise<Buffer | null> {
  return unseal(await deriveSlotKey(secret, slot.kdf, ids), slot.sealed, slotLabel(ids, kind))
}

/* ---------- Vault and account ---------- */

export const sealVault = (master: Buffer, vault: Vault, ids: Ids = FINORA): Sealed => seal(master, Buffer.from(JSON.stringify(vault), 'utf8'), ids.vault)

export function openVault(master: Buffer, sealed: Sealed, ids: Ids = FINORA): Vault {
  const plain = unseal(master, sealed, ids.vault)
  if (!plain) throw new AppError('auth.corrupt', 'The account data is damaged.')
  return JSON.parse(plain.toString('utf8')) as Vault
}

export async function createAccount(input: {
  mode: AuthMode
  password?: string
  dbKey: string
  cost?: typeof PASSWORD_COST
}): Promise<{ account: AccountData; master: Buffer; vault: Vault; recoveryKey: string }> {
  const master = randomBytes(32)
  const recoveryKey = newRecoveryKey()
  const vault: Vault = { dbKey: input.dbKey }
  const account: AccountData = {
    version: 2,
    mode: input.mode,
    createdAt: new Date().toISOString(),
    twoFactor: false,
    slots: {
      recovery: await makeSlot(master, normalizeRecoveryKey(recoveryKey), 'recovery'),
      ...(input.mode === 'password' ? { password: await makeSlot(master, input.password!, 'password', input.cost) } : { device: master.toString('base64') })
    },
    vault: sealVault(master, vault),
    attempts: { failed: 0, lastFailedAt: null }
  }
  return { account, master, vault, recoveryKey }
}

export function setPasswordless(account: AccountData, master: Buffer): AccountData {
  const { password: _password, ...rest } = account.slots
  const { remember2fa: _r, ...plain } = account
  return { ...plain, mode: 'device', slots: { ...rest, device: master.toString('base64') } }
}

export function setTwoFactor(account: AccountData, master: Buffer, vault: Vault, totp: Vault['totp'] | null): { account: AccountData; vault: Vault } {
  const next: Vault = { ...vault }
  if (totp) next.totp = totp
  else delete next.totp
  const { remember2fa: _r, ...plain } = account
  return { vault: next, account: { ...plain, twoFactor: !!totp, vault: sealVault(master, next) } }
}

/* ---------- The export file ---------- */

const MAX_HEADER = 64 * 1024

export interface TransferHeader {
  format: 2
  kind: 'export' | 'backup'
  createdAt: string
  appVersion: string
  schemaVersion: number
  mode: AuthMode
  twoFactor: boolean
  slots: { password?: Slot; recovery: Slot }
  salt: string
  iv: string
}

export interface TransferContents {
  header: TransferHeader
  master: Buffer
  vault: Vault
  dbFile: Buffer
  usedRecovery: boolean
}

export function encodeTransfer(
  input: { kind: TransferHeader['kind']; account: AccountData; master: Buffer; vault: Vault; dbFile: Buffer; appVersion: string; schemaVersion: number },
  ids: Ids = FINORA
): Buffer {
  const header: TransferHeader = {
    format: 2,
    kind: input.kind,
    createdAt: new Date().toISOString(),
    appVersion: input.appVersion,
    schemaVersion: input.schemaVersion,
    mode: input.account.mode,
    twoFactor: input.account.twoFactor,
    slots: { recovery: input.account.slots.recovery, ...(input.account.slots.password ? { password: input.account.slots.password } : {}) },
    salt: randomBytes(16).toString('base64'),
    iv: randomBytes(12).toString('base64')
  }
  const magic = Buffer.from(ids.magic, 'ascii')
  const headerBytes = Buffer.from(JSON.stringify(header), 'utf8')
  const prefix = Buffer.alloc(magic.length + 4)
  magic.copy(prefix)
  prefix.writeUInt32BE(headerBytes.length, magic.length)
  const aad = Buffer.concat([prefix, headerBytes])
  const vaultBytes = Buffer.from(JSON.stringify(input.vault), 'utf8')
  const len = Buffer.alloc(4)
  len.writeUInt32BE(vaultBytes.length)
  const key = hkdf(input.master, Buffer.from(header.salt, 'base64'), ids.fileInfo)
  const c = createCipheriv('aes-256-gcm', key, Buffer.from(header.iv, 'base64'))
  c.setAAD(aad)
  const body = Buffer.concat([c.update(len), c.update(vaultBytes), c.update(input.dbFile), c.final()])
  return Buffer.concat([aad, body, c.getAuthTag()])
}

function split(file: Buffer, ids: Ids) {
  const magic = Buffer.from(ids.magic, 'ascii')
  if (file.length < magic.length + 4 || !timingSafeEqual(file.subarray(0, magic.length), magic)) throw new AppError('transfer.not_finora', 'This file is not a Finora export.')
  const headerLen = file.readUInt32BE(magic.length)
  const end = magic.length + 4 + headerLen
  if (headerLen === 0 || headerLen > MAX_HEADER || file.length < end + 16) throw new AppError('transfer.corrupt', 'This file is damaged.')
  let header: TransferHeader
  try {
    header = JSON.parse(file.subarray(magic.length + 4, end).toString('utf8'))
  } catch {
    throw new AppError('transfer.corrupt', 'This file is damaged.')
  }
  if (header.format !== 2) throw new AppError('transfer.unsupported', 'This file was made by a newer version of Finora.')
  return { header, aad: file.subarray(0, end), body: file.subarray(end, file.length - 16), tag: file.subarray(file.length - 16) }
}

export const readTransferHeader = (file: Buffer, ids: Ids = FINORA): TransferHeader => split(file, ids).header

export async function openTransfer(file: Buffer, credential: { password: string; code?: string } | { recoveryKey: string }, ids: Ids = FINORA): Promise<TransferContents> {
  const { header, aad, body, tag } = split(file, ids)
  const fail = (): never => {
    throw new AppError('transfer.wrong_credentials', 'The login details don’t match this file.')
  }
  let master: Buffer | null = null
  const usedRecovery = 'recoveryKey' in credential
  if ('recoveryKey' in credential) {
    master = await openSlot(header.slots.recovery, normalizeRecoveryKey(credential.recoveryKey), 'recovery', ids)
  } else if (header.slots.password) {
    master = await openSlot(header.slots.password, credential.password, 'password', ids)
  } else {
    throw new AppError('transfer.needs_recovery', 'This export comes from a passwordless account. Use your recovery key.')
  }
  if (!master) return fail()
  const key = hkdf(master, Buffer.from(header.salt, 'base64'), ids.fileInfo)
  let plain: Buffer
  try {
    const d = createDecipheriv('aes-256-gcm', key, Buffer.from(header.iv, 'base64'))
    d.setAAD(aad)
    d.setAuthTag(tag)
    plain = Buffer.concat([d.update(body), d.final()])
  } catch {
    throw new AppError('transfer.corrupt', 'This file is damaged or has been changed.')
  }
  const vaultLen = plain.readUInt32BE(0)
  let vault = JSON.parse(plain.subarray(4, 4 + vaultLen).toString('utf8')) as Vault
  const dbFile = plain.subarray(4 + vaultLen)
  if (!usedRecovery && header.twoFactor) {
    const code = 'code' in credential ? credential.code : undefined
    const step = vault.totp && code ? verifyTotp(vault.totp.secret, code, -1) : null
    if (step === null) return fail()
    vault = { ...vault, totp: { ...vault.totp!, lastStep: step } }
  }
  return { header, master, vault, dbFile, usedRecovery }
}
