// PDF import parity (batch B4): invented PDF statements go through `import.analyzePdf`, the preview and the commit of the app's own
// dispatch (TypeScript: src/main/ipc.ts, src/main/pdf/open.ts, src/core/import.ts, pdf.js for the text) and through `kb-cli scenario`
// (Rust service: kb-service `import.analyzePdf`, which reads in the reader process, `kb_core::import_pdf`). Every op result (the
// preview with its rows, notes and reconciliation) and a dump of all tables (the committed transactions) must be equal.
//
// The TypeScript side reads with pdf.js in this process (`pdfReadMock`: the utility process of Electron is not there in a test); the
// Rust side starts its reader process for real (kb-cli is its own reader: `kb-cli --pdf-reader`).
//  1. Every PDF of the corpus (rust/parity/pdf/corpus.ts, the invented statements that need no python): analyze, preview, commit.
//  2. python3 with reportlab is optional: the PDFs of gen_py.py (embedded fonts, rotation, CID fonts) go through the same steps,
//     except the ones where pdf.js and the Rust reader are known to read differently (pdf.spec.ts).
//  3. Hostile PDFs (rust/parity/pdf/gen_hostile.py, when python3 is there): the same error codes on both sides.
//  4. The scenario files 340-359 (rust/parity/scenarios) are written from here: KB_WRITE_SCENARIOS=1 npx vitest run --config
//     rust/parity/vitest.config.ts rust/parity/pdf-import.spec.ts -t "write the scenario files". scenarios.spec.ts runs them.
// Needs: cargo build -p kb-cli (KB_CLI_BIN overrides the path).
import { spawnSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { afterAll, describe, expect, it, vi } from 'vitest'
import { makePdf } from '../../tests/helpers/make-pdf'
import { STATEMENT_PAGES } from '../../tests/helpers/statement-pdf'
import { comparer } from './compare'
import type { MockState } from './electron-mock'
import { cliText, tempDir } from './helpers'
import type { Scenario, Step } from './scenario-runner'
import { corpus, OTHER_IBAN, OWN_IBAN, type Sample } from './pdf/corpus'

process.env.TZ = 'UTC'
const state = vi.hoisted((): MockState => ({ userData: '', db: null, unlocked: true, languages: ['en'] }))
vi.mock('electron', async () => (await import('./electron-mock')).electronMock(state))
vi.mock('../../src/main/tray', () => ({ syncTray: vi.fn() }))
vi.mock('../../src/main/splash', () => ({ splashStep: vi.fn() }))
vi.mock('../../src/main/session', async () => (await import('./electron-mock')).sessionMock(state))
vi.mock('../../src/main/pdf/read', async () => (await import('./electron-mock')).pdfReadMock())

const tmp = tempDir('kb-pdfimp-files-')
const work = mkdtempSync(join(tmpdir(), 'kb-pdfimp-'))
afterAll(() => {
  tmp.remove()
  rmSync(work, { recursive: true, force: true })
})
const compare = comparer(state, tmp.dir)

const b64 = (bytes: Uint8Array | string): string => Buffer.from(bytes).toString('base64')
const step = (op: string, input?: unknown): Step => ({ op, input })
const account = (iban?: string | null, name = 'Checking'): Step =>
  step('accounts.create', { name, bank: 'Invented Bank', currency: 'EUR', openingBalanceCents: 100_000, ...(iban ? { iban } : {}) })
const analyzePdf = (name: string, bytes: Uint8Array | string, accountId = 1): Step => step('import.analyzePdf', { fileName: `${name}.pdf`, contentBase64: b64(bytes), accountId })
const scenario = (name: string, steps: Step[]): Scenario => ({ name, service: true, steps })

/** The steps every PDF goes through: the session it opens, its preview, the commit and what it wrote. */
const through = (name: string, bytes: Uint8Array, own: string | null | undefined): Scenario =>
  scenario(`pdf ${name}`, [
    account(own ?? null),
    analyzePdf(name, bytes),
    step('import.preview', { sessionId: '$session' }),
    step('import.commit', {}),
    step('import.batches'),
    step('transactions.list', { limit: 500 })
  ])

const pythonSamples = (): Sample[] => {
  const dir = join(work, 'py')
  mkdirSync(dir, { recursive: true })
  const r = spawnSync('python3', ['-I', join(import.meta.dirname, 'pdf/gen_py.py'), dir], { encoding: 'utf8' })
  if (r.status !== 0) return []
  return readdirSync(dir)
    .filter((f) => f.endsWith('.pdf'))
    .sort()
    .map((f) => ({ name: `py_${f.slice(0, -4)}`, bytes: new Uint8Array(readFileSync(join(dir, f))), own: null }))
}

/** Where pdf.js and the Rust reader read differently, known and explained (pdf.spec.ts): left out of the equal-preview check. */
const KNOWN_DIFFERENT = new Set(['py_rl_courier', 'py_raw_differences', 'py_raw_cid_no_tounicode'])

describe('PDF import: analyzePdf, preview and commit against the TypeScript', () => {
  const samples = corpus()
  it('has the corpus (at least 35 invented PDFs without python; the python ones come on top)', () => expect(samples.length).toBeGreaterThanOrEqual(35))

  it.each(samples.map((s) => [s.name, s] as const))('%s', async (_name, c) => {
    const outcome = await compare(through(c.name, c.bytes, c.own), false)
    const read = outcome.results[1] as { ok: boolean }
    // Guard against comparing two refusals: a statement of the corpus opens a session (the free text one has no table).
    expect(read.ok, c.name).toBe(true)
  })

  const python = pythonSamples().filter((s) => !KNOWN_DIFFERENT.has(s.name))
  describe.runIf(python.length > 0)('python3 with reportlab: embedded fonts, rotation, CID fonts', () => {
    it.each(python.map((s) => [s.name, s] as const))('%s', async (_name, c) => {
      await compare(through(c.name, c.bytes, c.own), false)
    })
  })
})

// ----------------------------------------------------------------------------------------------------- hostile files

/** The hostile files of gen_hostile.py (it needs the reportlab file of gen_py.py as its source), when python3 with reportlab is there. */
function hostileFiles(): { name: string; bytes: Uint8Array }[] {
  const source = join(work, 'py')
  const dir = join(work, 'hostile')
  mkdirSync(source, { recursive: true })
  if (spawnSync('python3', ['-I', join(import.meta.dirname, 'pdf/gen_py.py'), source], { encoding: 'utf8' }).status !== 0) return []
  if (spawnSync('python3', ['-I', join(import.meta.dirname, 'pdf/gen_hostile.py'), source, dir], { encoding: 'utf8' }).status !== 0) return []
  return readdirSync(dir)
    .filter((f) => f.endsWith('.pdf'))
    .sort()
    .map((f) => ({ name: f.slice(0, -4), bytes: new Uint8Array(readFileSync(join(dir, f))) }))
}

describe('PDF import: damaged and hostile files', () => {
  const hostile = hostileFiles()
  const mutants = (): { name: string; bytes: Uint8Array }[] => {
    const good = makePdf(STATEMENT_PAGES, { flate: true })
    let seed = 0x2545f491
    const next = (): number => ((seed = (Math.imul(seed, 1103515245) + 12345) >>> 0), seed)
    return Array.from({ length: 12 }, (_, i) => {
      const bytes = good.slice()
      for (let k = 0; k < 8; k++) bytes[9 + (next() % (bytes.length - 9))] = next() & 255
      return { name: `mutant_${i}`, bytes }
    })
  }
  const files = [
    { name: 'encrypted', bytes: makePdf(STATEMENT_PAGES, { encrypted: true }) },
    { name: 'scanned', bytes: makePdf([{ texts: [] }]) },
    { name: 'garbage', bytes: new TextEncoder().encode('%PDF-1.4\nthis is not a PDF') },
    { name: 'truncated', bytes: makePdf(STATEMENT_PAGES).slice(0, 300) },
    ...mutants(),
    ...hostile
  ]
  it.each(files.map((f) => [f.name, f] as const))('%s', async (name, f) => {
    // A password and a scan give the same code and text on both sides. A damaged file gives `import.pdf_broken` (or a scan, when nothing
    // of a page is left) with a text that depends on what pdf.js tripped over ("may be damaged" or "may be damaged or not a PDF"; the
    // Rust reader has the second one only), and a mutated or hostile file may still read on one side and not on the other (pdf.js
    // repairs a stream where the Rust reader gives up, and the other way round). So there the rule is that the Rust side answers with a
    // preview or one of the codes of the protocol, and never hangs or crashes (the scenario would not finish).
    if (['encrypted', 'scanned'].includes(name)) return void (await compare(through(name, f.bytes, OWN_IBAN), false))
    const file = join(work, `${name}.json`)
    writeFileSync(file, JSON.stringify(through(name, f.bytes, OWN_IBAN)))
    const rust = JSON.parse(cliText(['scenario', file])) as { results: { ok: boolean; error?: { code: string } }[] }
    const read = rust.results[1]!
    const code = read.ok ? 'ok' : read.error!.code
    // Refused before the read (no "%PDF-" at the start, or empty): the TypeScript refuses it with the same code.
    if (code === 'import.not_pdf' || code === 'op.invalid_input') return void (await compare(through(name, f.bytes, OWN_IBAN), false))
    expect(code).toMatch(/^(ok|import\.pdf_(broken|scanned|password|too_large))$/)
  })
})

// ----------------------------------------------------------------------------------------------------- scenario files

const statement = (): Uint8Array => makePdf(STATEMENT_PAGES)
const sample = (name: string): Sample => corpus().find((s) => s.name === name)!
const text = new TextEncoder()

const files: [string, Scenario][] = [
  [
    '340-pdf-statement-preview-commit',
    scenario('analyzePdf opens the session, preview and current show it, the commit writes the rows and the printed closing balance', [
      account(OWN_IBAN),
      analyzePdf('statement', statement()),
      step('import.preview', { sessionId: '$session' }),
      step('import.current'),
      step('import.commit', {}),
      step('import.batches'),
      step('balances.list', { accountId: 1 }),
      step('transactions.list', { limit: 100 })
    ])
  ],
  [
    '341-pdf-refusals-before-the-read',
    scenario('a file that is no PDF, an unknown account and bad input are refused before anything is read; Cancel with nothing to cancel is fine', [
      account(OWN_IBAN),
      analyzePdf('letter', text.encode('Date;Amount\n01/11/2026;-5,00\n')),
      analyzePdf('statement', statement(), 99),
      step('import.analyzePdf', { fileName: '', contentBase64: b64(statement()), accountId: 1 }),
      step('import.analyzePdf', { fileName: 'a.pdf', contentBase64: b64(statement()), accountId: 1, extra: true }),
      step('import.analyzePdf', { fileName: 'a.pdf', contentBase64: b64(statement()), accountId: '1' }),
      step('import.analyzePdf', {}),
      step('import.analyze', { fileName: 'a.csv', contentBase64: b64(statement()), accountId: 1 }),
      step('import.pdfCancel'),
      step('import.pdfCancel', {}),
      step('import.current')
    ])
  ],
  [
    '342-pdf-reader-error-codes',
    scenario('an encrypted file and a scan give the error codes and texts of the reader protocol; neither opens a session', [
      account(OWN_IBAN),
      analyzePdf('encrypted', makePdf(STATEMENT_PAGES, { encrypted: true })),
      analyzePdf('scanned', makePdf([{ texts: [] }])),
      analyzePdf('statement', statement()),
      step('import.discard', { sessionId: '$session' }),
      step('import.current')
    ])
  ],
  [
    '343-pdf-without-a-table',
    scenario('a letter without a table opens an empty session with its notes; nothing can be committed or mapped', [
      account(OWN_IBAN),
      analyzePdf('letter', sample('free_text_no_table').bytes),
      step('import.preview', { sessionId: '$session' }),
      step('import.commit', {}),
      step('import.raw', { from: 0, count: 5 }),
      step('import.discard', { sessionId: '$session' }),
      step('import.current')
    ])
  ],
  [
    '344-pdf-dates-without-year-and-another-account',
    scenario('a statement for another account number and dates without a year carry their notes; one session per account', [
      account(OWN_IBAN),
      account(OTHER_IBAN, 'Savings'),
      analyzePdf('other', sample('other_account_note').bytes, 1),
      analyzePdf('yearless', sample('yearless_period').bytes, 2),
      step('import.preview', { sessionId: '$session' }),
      step('import.current'),
      analyzePdf('yearless-year-above', sample('yearless_year_above').bytes, 1),
      step('import.commit', {})
    ])
  ],
  [
    '345-pdf-card-statement-flip',
    scenario('a card statement whose rows go the wrong way round: mismatch, then the signs are flipped in the mapping and the totals agree', [
      account(null),
      analyzePdf('card', sample('uk_card_flip').bytes),
      step('import.current'),
      step('import.remap', { sessionId: '$session', mapping: { headerRow: 0, delimiter: ',', dateOrder: 'DMY', decimal: '.', invertSign: true, columns: { bookingDate: 0, amount: 2, description: [1] } } }),
      step('import.commit', { saveProfile: false }),
      step('transactions.list', { limit: 100 })
    ])
  ],
  [
    '346-pdf-rows-edited-and-layout-saved',
    scenario('rows of a PDF are skipped and categorised, the layout is saved under the PDF kind, and the same statement again is all known', [
      account(OWN_IBAN),
      analyzePdf('statement', statement()),
      step('import.updateRows', { sessionId: '$session', changes: [{ index: 0, decided: 'skip' }, { index: 1, categoryId: 1 }] }),
      step('import.commit', { saveProfile: true }),
      analyzePdf('statement-again', statement()),
      step('import.current'),
      step('import.commit', {}),
      step('import.discard', { sessionId: '$session' }),
      step('import.batches'),
      step('transactions.list', { limit: 100 })
    ])
  ],
  [
    '347-pdf-running-balance-mismatch',
    scenario('a row whose running balance does not follow from the row before is flagged, and the statement does not add up', [
      account(OWN_IBAN),
      analyzePdf(
        'wrong-balance',
        makePdf([
          STATEMENT_PAGES[0]!,
          { texts: STATEMENT_PAGES[1]!.texts!.map((t) => (t.text === '2987.50' ? { ...t, text: '2900.00' } : t)) },
          STATEMENT_PAGES[2]!
        ])
      ),
      step('import.current'),
      step('import.commit', {})
    ])
  ],
  [
    '348-pdf-locked',
    scenario('analyzePdf and pdfCancel are refused while the app is locked and work again after the unlock', [
      account(OWN_IBAN),
      { op: '@lock' },
      analyzePdf('statement', statement()),
      step('import.pdfCancel'),
      { op: '@unlock' },
      analyzePdf('statement', statement()),
      step('import.current')
    ])
  ],
  [
    '349-pdf-and-csv-sessions',
    scenario('a PDF session and a CSV session of two accounts are open together; discarding the PDF leaves the CSV one', [
      account(OWN_IBAN),
      account(OTHER_IBAN, 'Savings'),
      analyzePdf('statement', statement(), 1),
      step('import.analyze', { fileName: 'a.csv', contentBase64: b64(text.encode('Date;Amount;Description\n02/11/2026;-5,00;OLD\n03/11/2026;-6,00;NEW\n')), accountId: 2 }),
      step('import.current'),
      step('import.commit', {})
    ])
  ]
]

describe.runIf(process.env.KB_WRITE_SCENARIOS === '1')('write the scenario files', () => {
  it('writes scenarios 340-349', () => {
    for (const [name, s] of files) writeFileSync(resolve(import.meta.dirname, 'scenarios', `${name}.json`), JSON.stringify(s, null, 1) + '\n')
  })
})
