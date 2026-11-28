// Runs `finora-migrate` (rust/apps/finora-migrate) the way a person does, with the secrets as lines on stdin. The 2FA check needs
// a binary built with the cargo feature `test-clock` (`--now-ms`): cargo build -p finora-migrate --features test-clock, or KB_MIGRATE_BIN.
import { spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { resolve } from 'node:path'

const exe = process.platform === 'win32' ? '.exe' : ''
const candidates = ['release', 'debug'].map((p) => resolve(import.meta.dirname, `../target/${p}/finora-migrate${exe}`))
export const MIGRATE = process.env.KB_MIGRATE_BIN ?? candidates.find((c) => existsSync(c)) ?? candidates[0]!

export interface MigrateOptions {
  /** The old file is opened with this password (and code), or with this recovery key. */
  password?: string
  code?: string
  recoveryKey?: string
  newPassword: string
  /** The clock of the 2FA check, in milliseconds. */
  nowMs: number
}

export interface Migrated {
  status: number | null
  stdout: string
  stderr: string
  /** The new recovery key the tool printed once. */
  recoveryKey: string | null
}

/** Converts `oldFile` into `newFile` (a name that does not exist yet). */
export function migrate(oldFile: string, newFile: string, o: MigrateOptions): Migrated {
  const lines = o.recoveryKey !== undefined ? [o.recoveryKey] : [o.password!, ...(o.code === undefined ? [] : [o.code])]
  const input = [...lines, o.newPassword, o.newPassword].join('\n') + '\n'
  const args = ['--stdin', '--now-ms', String(o.nowMs), ...(o.recoveryKey !== undefined ? ['--recovery-key'] : []), oldFile, newFile]
  const r = spawnSync(MIGRATE, args, { input, encoding: 'utf8' })
  const shown = r.stdout.split('\n')
  const at = shown.findIndex((l) => l.includes('shown only this once'))
  return { status: r.status, stdout: r.stdout, stderr: r.stderr, recoveryKey: at >= 0 ? (shown[at + 1] ?? null) : null }
}
