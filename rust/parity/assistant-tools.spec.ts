// The privacy guard on every tool result (batch A1): `compactResult` of src/main/assistant/tools.ts against the Rust
// `kb_assistant::tools::compact_result` (through `kb-cli assistant-compact`) on invented results: identical text, character for
// character. All data here is invented (the IBANs are the published example numbers of the IBAN standard).
import { describe, expect, it, vi } from 'vitest'
import { cli } from './helpers'
import type { MockState } from './electron-mock'

const state = vi.hoisted((): MockState => ({ userData: '', db: null, unlocked: true, languages: ['en'] }))
vi.mock('electron', async () => (await import('./electron-mock')).electronMock(state))
vi.mock('../../src/main/session', async () => (await import('./electron-mock')).sessionMock(state))

const { compactResult } = await import('../../src/main/assistant/tools')

const CARD = '5412 7512 3412 3456'
const IBAN = 'NL91ABNA0417164300'
const SPACED = 'NL91 ABNA 0417 1643 00'
const MAIL = 'ilse.vermeulen@example.test'
const PHONE = '+32 475 12 34 56'
const tx = (i: number, extra: Record<string, unknown> = {}) => ({
  id: i, bookingDate: '2026-10-01', valueDate: '2026-10-02', amountCents: -1234 - i, currency: 'EUR', counterpartyName: `Shop ${i} ${MAIL}`, counterpartyIban: SPACED, iban: IBAN,
  description: `Payment ${CARD} ref ${i} call ${PHONE} ${'long text '.repeat(i % 30)}`, notes: i % 3 ? null : 'a note', categoryId: i % 4 ? i : null, uid: 'a'.repeat(32), fingerprint: 'f'.repeat(20), createdAt: '2026-10-01T10:00:00Z', ...extra
})

const preview = (n: number) => ({
  fileName: 'x.csv', accountName: `Main ${IBAN}`, layout: 'ing', fileKind: 'csv', mappingSource: 'saved', headers: ['Date', 'Name', `Memo ${MAIL}`], mapping: { date: 0, name: 1 },
  stats: { ready: n }, notes: [{ code: 'x', text: `see ${CARD}` }], check: null, pdf: null,
  rows: Array.from({ length: n }, (_, i) => ({ index: i, status: i % 5 ? 'ready' : 'duplicate', bookingDate: '2026-10-01', amountCents: -100 * i, counterpartyName: `Row ${i} ${MAIL}`, description: `d${i} ${CARD} ${'z'.repeat(120)}`, categoryId: i % 2 ? null : 3, issues: i % 7 ? [] : ['odd'] }))
})

// Not here on purpose: recurring.list and recurring.hide. The Rust side leaves out the `transactionIds` of their items (Rust-only, the
// Electron app is frozen), so the two texts differ there by design. tests/tools.rs of kb-assistant covers them.
const cases: [string, unknown, unknown?][] = [
  ['accounts.list', [{ id: 1, name: `Main ${IBAN}`, iban: IBAN, balanceCents: 123456, bank: 'Invented Bank', note: `mail ${MAIL}` }, { id: 2, name: 'Savings', iban: '123-4567890-12', balanceCents: -5 }]],
  ['accounts.list', []],
  ['rules.list', [{ id: 1, field: 'iban', pattern: IBAN, match: 'contains', categoryId: 2 }, { id: 2, field: 'counterparty', pattern: `Shop ${MAIL}`, match: 'word', categoryId: 3 }]],
  ['settings.get', { currency: 'EUR', hideAccountNumbers: true, autoBackupFolder: '/home/ilse/backups', aiBaseUrl: 'http://192.168.1.9:1234/v1', aiProvider: 'custom-abc', aiProviders: { 'custom-abc': { name: 'Home', baseUrl: 'http://x' } }, permissions: { mode: 'trust', rules: {}, mcpAlwaysAsk: false }, assistantEnabled: true, mcpEnabled: true, memoryEnabled: true, chatModel: 'claude-sonnet-5-5', note: `mail ${MAIL}`, nested: [{ aiProvider: 'x', keep: 1 }] }],
  ['transactions.list', { items: [tx(1), tx(2), tx(3, { description: 'x'.repeat(500) })], total: 3, totalSpendingCents: 5, page: 1 }, { offset: 40 }],
  ['transactions.list', { items: [tx(1)], total: 1 }],
  ['transactions.list', { items: Array.from({ length: 300 }, (_, i) => tx(i)), total: 300 }, { offset: 0 }],
  ['transactions.list', { items: Array.from({ length: 300 }, (_, i) => tx(i)), total: 300, offset: 7 }, { offset: 'x' }],
  ['categories.list', Array.from({ length: 6000 }, (_, i) => ({ id: i, name: `Category number ${i} with a long enough name`, kind: 'expense', archived: false }))],
  ['summary.month', { month: '2026-10', byCategory: Array.from({ length: 4000 }, (_, i) => ({ categoryId: i, name: `c${i}`, cents: -i })), huge: { a: 'x'.repeat(70_000) } }],
  ['summary.month', { text: 'y'.repeat(70_000) }],
  ['memory.list', [{ id: 1, text: `Remember ${PHONE} and ${MAIL}`, source: 'person' }]],
  ['import.preview', preview(30)],
  ['import.current', preview(300)],
  ['import.commit', { imported: 3, fileName: MAIL, skipped: [`${CARD}`] }],
  ['import.raw', { rows: [['a', CARD]], note: `${IBAN}` }],
  ['import.preview', { ...preview(3), pdf: { tableFound: true, readBy: 'kasboek', reconciliation: { differenceCents: 0 }, extra: 1 }, check: { rules: Array.from({ length: 60 }, (_, i) => ({ i })), existing: Array.from({ length: 50 }, (_, i) => ({ i })), done: true } }],
  ['import.preview', { rows: [{ index: 0, status: 'ready', bookingDate: '2026-10-01', amountCents: 1, counterpartyName: null, description: 'd', categoryId: null, issues: [] }], headers: [] }],
  ['fx.status', { uid: '0123456789abcdef0123456789abcdef', sessionId: 'not-masked-1234567890123', fingerprint: 'fp 4111 1111 1111 1111', text: '4111 1111 1111 1111' }],
  ['x.y', { a: { b: { c: [{ d: `${IBAN} ${MAIL}` }] } }, list: [`${CARD}`, 5, null, true, [`${PHONE}`]] }],
  ['x.y', { iban: 'NL…4300', counterpartyIban: 'nl91 abna 0417 1643 00', other: { iban: '123-4567890-12' }, short: { iban: '12 3' }, pattern: IBAN, rule: { field: 'iban', pattern: SPACED }, rule2: { field: 'description', pattern: SPACED }, local: { counterpartyIban: 'AB-1234-5678-9' }, text: { iban: `x${IBAN}y${MAIL}` } }],
  ['x.y', 'just a text with ' + MAIL],
  ['x.y', null],
  ['x.y', 42],
  ['x.y', [1, 2, 3]],
  ['x.y', { s: 'é'.repeat(2500), t: `${'a'.repeat(1990)} ${CARD} ${'b'.repeat(500)}`, u: '😀'.repeat(1200) }],
  ['x.y', JSON.parse(`${'{"x":'.repeat(35)}"${MAIL}"${'}'.repeat(35)}`)],
  ['x.y', { items: Array.from({ length: 5000 }, (_, i) => ({ id: i, description: 'q'.repeat(300), valueDate: 'v', notes: null })), offset: 3 }]
]

describe('compactResult against kb-assistant::tools::compact_result', () => {
  for (const [i, [op, data, input]] of cases.entries()) {
    it(`${i}: ${op}`, () => {
      const rust = cli<{ text: string }>(['assistant-compact', op], { data, input }).text
      expect(rust).toBe(compactResult(op as never, data, input))
    })
  }
})
