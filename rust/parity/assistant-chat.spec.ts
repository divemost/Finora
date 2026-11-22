// The privacy promises of the assistant's chat (batch A2), on top of the scenarios 400-419 (scenarios/, run the same on both sides): an
// API key lives only in the `secrets` table and in no result, request body or table; nothing private (account and card numbers, e-mail
// addresses, phone numbers) is in a request to a provider; and the assistant's own configuration is never in what it reads.
import { readdirSync, readFileSync } from 'node:fs'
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
const tmp = tempDir('kb-scn-assistant-chat-')
afterAll(() => tmp.remove())
const compare = comparer(state, tmp.dir)

/** The invented keys and numbers the scenarios use. */
const KEYS = ['sk-ant-api03-Qm4ZtR8vLx2NcB7yWd9HfKe1', 'mk-5d1f9a3c7e20b84a6d13']
const PRIVATE = ['4539 1488 0343 6467', '4539148803436467', '1488 0343', 'NL91 ABNA 0417 1643 00', 'NL91ABNA0417164300', 'ABNA 0417', '0417164300', 'jan.jansen@example.org', 'example.org', '+31 6 12345678', '6 12345678']
/** What the assistant may not know of its own configuration, as the settings name it. */
const OWN_SETTINGS = ['permissions', 'aiProvider', 'aiProviders', 'assistantEnabled', 'chatModel', 'mcpEnabled', 'pageContextEnabled', 'memoryEnabled']

const files = readdirSync(DIR).filter((f) => /^4[01]\d-chat-/.test(f) && f.endsWith('.json')).sort()

describe('what the chat sends and shows stays private', () => {
  it('has the twenty scenarios', () => expect(files.length).toBe(20))
  for (const file of files) {
    it(file.replace(/\.json$/, ''), async () => {
      const outcome = await compare(JSON.parse(readFileSync(join(DIR, file), 'utf8')) as Scenario)
      const printed = JSON.stringify({ results: outcome.results, requests: outcome.requests, prefs: outcome.prefsFile })
      const tables = Object.entries(outcome.dump).filter(([table]) => table !== 'secrets')
      for (const key of KEYS) {
        expect(printed).not.toContain(key)
        expect(JSON.stringify(tables)).not.toContain(key)
        expect(printed).not.toContain(key.slice(0, 20))
      }
      // Whatever the person typed or the database holds, no request to a provider carries it.
      const bodies = (outcome.requests ?? []).map((r) => r.body ?? '').join('\n')
      for (const secret of PRIVATE) expect(bodies).not.toContain(secret)
      // The tool results hold nothing of the assistant's own setup: its settings are not in what it reads as `settings_get`.
      for (const request of outcome.requests ?? []) {
        for (const name of OWN_SETTINGS) expect(request.body ?? '').not.toContain(`\\"${name}\\"`)
      }
      // A request to a provider goes to its own address, as a POST with a body.
      for (const r of outcome.requests ?? []) {
        expect(r.method).toBe('POST')
        expect(r.url).toMatch(/^(https:\/\/api\.anthropic\.com\/v1\/messages|https:\/\/api\.mistral\.ai\/v1\/chat\/completions|http:\/\/localhost:11434\/v1\/chat\/completions)$/)
      }
    })
  }
})
