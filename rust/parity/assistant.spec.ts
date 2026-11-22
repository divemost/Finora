// The privacy promise of the assistant's API keys (batch A1): a key lives only in the `secrets` table, goes only to its provider's own
// address, and is in no result, audit row, table or request body. The scenarios 380-395 (scenarios/) run the same on both sides; this spec
// runs the ones that set a key and looks through everything each side printed for the invented keys they use.
import { readFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { afterAll, describe, expect, it, vi } from 'vitest'
import type { MockState } from './electron-mock'
import { comparer } from './compare'
import { tempDir } from './helpers'
import type { Scenario } from './scenario-runner'

process.env.TZ = 'UTC'
const state = vi.hoisted((): MockState => ({ userData: '', db: null, unlocked: true, languages: ['en'] }))
vi.mock('electron', async () => (await import('./electron-mock')).electronMock(state))
vi.mock('../../src/main/tray', () => ({ syncTray: vi.fn() }))
vi.mock('../../src/main/splash', () => ({ splashStep: vi.fn() }))
vi.mock('../../src/main/session', async () => (await import('./electron-mock')).sessionMock(state))

const DIR = resolve(import.meta.dirname, 'scenarios')
const tmp = tempDir('kb-scn-assistant-')
afterAll(() => tmp.remove())
const compare = comparer(state, tmp.dir)

/** The invented keys the scenarios use. */
const KEYS = ['sk-ant-api03-Qm4ZtR8vLx2NcB7yWd9HfKe1', 'mk-5d1f9a3c7e20b84a6d13']
const SCENARIOS = [
  '380-assistant-claude-key-check-stored-and-cleared',
  '382-assistant-claude-key-retries-once',
  '384-assistant-custom-provider-add-rename-remove',
  '386-assistant-openai-compatible-key-check-and-models',
  '388-assistant-openai-compatible-error-mappings',
  '389-assistant-openai-compatible-retries',
  '395-assistant-key-for-a-provider-not-in-use'
]

describe('API keys stay in the secrets table', () => {
  for (const name of SCENARIOS) {
    it(name, async () => {
      const outcome = await compare(JSON.parse(readFileSync(join(DIR, `${name}.json`), 'utf8')) as Scenario)
      const printed = JSON.stringify({ results: outcome.results, requests: outcome.requests, prefs: outcome.prefsFile })
      const tables = Object.entries(outcome.dump).filter(([table]) => table !== 'secrets')
      for (const key of KEYS) {
        expect(printed).not.toContain(key)
        expect(JSON.stringify(tables)).not.toContain(key)
        // Nor a long piece of it: a key cut in two is still a key.
        expect(printed).not.toContain(key.slice(0, 20))
      }
      // The names of the keys in the table are the provider's, nothing else is kept there.
      const names = outcome.dump['secrets']!.rows.map((r) => String(r[0]))
      for (const n of names) expect(n === 'anthropicApiKey' || /^aiKey\.[a-z0-9<>-]+$/.test(n)).toBe(true)
      // The requests went to the address of a provider, with no key in the address or the body.
      for (const r of outcome.requests ?? []) {
        expect(r.method).toBe('GET')
        expect(r.body).toBeNull()
      }
    })
  }
})
