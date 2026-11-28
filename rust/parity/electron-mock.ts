// What the specs that import the app's own `src/main/ipc.ts` replace: Electron itself, the tray, the splash window and the
// session. Used through `vi.mock(..., () => ...)` factories in the spec files (a vi.mock call must sit in the spec).
import { vi } from 'vitest'

export interface MockState {
  /** The folder Electron's `app.getPath('userData')` returns (prefs.json lives there). */
  userData: string
  /** The database `session.db()` hands out; null while there is none. */
  db: unknown
  unlocked: boolean
  languages: string[]
  /** The answers of the file dialogs in the order they open (null: cancelled); set by the scenario runner from `dialogs`. */
  dialogs?: (string | null)[]
  /** The recorded network answers in order (`http` of a scenario); set by the scenario runner. */
  http?: HttpEntry[]
  /** The requests `net.fetch` saw; the scenario runner prints them. */
  requests?: { method: string; url: string; body: string | null }[]
  /** What `session.secrets()` hands out (invented account, master key and vault); set by the scenario runner. */
  secrets?: unknown
  /** The answers of the programs the MCP setup runs (`exec` of a scenario), in order; undefined runs the real ones. */
  exec?: ExecEntry[]
  /** The programs run; the scenario runner prints them as `commands`. */
  commands?: { file: string; args: string[] }[]
  /** Whether the app counts as installed (`app.isPackaged`): the helper program is then in `process.resourcesPath`. */
  packaged?: boolean
}
export interface ExecEntry {
  ok?: boolean
  out?: string
  err?: string
}
export interface HttpEntry {
  url: string
  status?: number
  body?: string
  /** Event data strings, served as `data: <text>` lines each followed by a blank line (the same as the Rust FakeHttp). */
  sse?: string[]
  /** A binary body (a ZIP), as base64. */
  bodyBase64?: string
  /** The answer's stream stays open after its text, until the request is aborted (an answer stopped half way). */
  hang?: boolean
}

const nextDialog = (state: MockState): string | null => state.dialogs?.shift() ?? null

async function fakeFetch(state: MockState, url: unknown, init?: { method?: string; body?: unknown; signal?: AbortSignal | null }): Promise<Response> {
  const text = String(url)
  const body = init?.body
  state.requests?.push({ method: init?.method ?? 'GET', url: text, body: typeof body === 'string' ? body : body instanceof Uint8Array ? Buffer.from(body).toString('utf8') : null })
  const next = state.http?.shift()
  if (!next || next.url !== text) throw new Error(`unexpected request ${text}`)
  const served = next.bodyBase64 !== undefined ? Buffer.from(next.bodyBase64, 'base64') : next.sse ? next.sse.map((e) => `data: ${e}\n\n`).join('') : (next.body ?? '')
  if (next.hang) {
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new TextEncoder().encode(String(served)))
        const stop = (): void => controller.error(new DOMException('Aborted', 'AbortError'))
        if (init?.signal?.aborted) stop()
        else init?.signal?.addEventListener('abort', stop, { once: true })
      }
    })
    return new Response(body, { status: next.status ?? 200 })
  }
  return new Response(served, { status: next.status ?? 200 })
}

/** Electron's `net.fetch` on the recorded answers. The Anthropic SDK (the key check of `assistant.setKey`) calls the global fetch instead: the same answers serve it. */
function netFetch(state: MockState) {
  const fetch = vi.fn((url: unknown, init?: { method?: string; body?: unknown; signal?: AbortSignal | null }) => fakeFetch(state, url, init))
  vi.stubGlobal('fetch', fetch)
  return fetch
}

export const electronMock = (state: MockState) => ({
  net: { fetch: netFetch(state) },
  app: { getPath: () => state.userData, getName: () => 'Kasboek', getVersion: () => '0.0.0', get isPackaged() { return state.packaged ?? false }, getPreferredSystemLanguages: () => state.languages },
  BrowserWindow: { getAllWindows: () => [], getFocusedWindow: () => undefined },
  dialog: {
    // `showOpenDialog(win, opts)` or `showOpenDialog(opts)`; the folder picker is an open dialog too.
    showOpenDialog: async () => {
      const path = nextDialog(state)
      return { canceled: path === null, filePaths: path === null ? [] : [path] }
    },
    showSaveDialog: async () => {
      const path = nextDialog(state)
      return { canceled: path === null, filePath: path ?? undefined }
    }
  },
  ipcMain: { handle: vi.fn() },
  shell: { openPath: async () => '', openExternal: async () => undefined },
  powerMonitor: { on: vi.fn() },
  nativeTheme: {}
})

/** `node:child_process` whose `execFile` answers from `state.exec` when a scenario has one (what `fakeExec` of kb-cli does). */
export const childProcessMock = (state: MockState, actual: typeof import('node:child_process')) => ({
  ...actual,
  execFile: (file: string, args: string[], opts: unknown, cb: (err: Error | null, stdout: string, stderr: string) => void) => {
    if (!state.exec) return (actual.execFile as (...a: unknown[]) => unknown)(file, args, opts, cb)
    state.commands?.push({ file, args })
    const next = state.exec.shift()
    setImmediate(() => cb(next?.ok ? null : new Error('failed'), next?.out ?? '', next?.err ?? ''))
    return undefined
  }
})

export const sessionMock = (state: MockState) => ({
  db: () => state.db,
  isUnlocked: () => state.unlocked,
  whenSessionReady: () => Promise.resolve(),
  broadcast: vi.fn(),
  onLock: vi.fn(),
  status: vi.fn(async () => ({ state: state.unlocked ? 'unlocked' : 'locked' })),
  secrets: () => state.secrets
})

/** `src/main/pdf/read.ts` without the utility process: pdf.js reads in this process, and a failure is told as reader-process.ts tells
 *  it (the four codes of the protocol, any other error as `import.pdf_broken`). */
export const pdfReadMock = () => ({
  readPdf: async (bytes: Uint8Array, opts: { signal?: AbortSignal } = {}) => {
    const { AppError } = await import('@core/errors')
    const { extractText } = await import('@core/pdf/extract')
    if (opts.signal?.aborted) throw new AppError('import.pdf_cancelled', 'Reading the PDF was cancelled.')
    try {
      return await extractText(bytes)
    } catch (err) {
      const known = err instanceof AppError && ['import.pdf_password', 'import.pdf_broken', 'import.pdf_too_large', 'import.pdf_scanned'].includes(err.code)
      throw new AppError(known ? err.code : 'import.pdf_broken', known ? err.message : 'This PDF could not be read. The file may be damaged or not a PDF.')
    }
  }
})
