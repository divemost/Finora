// The name layer between the two sides of the parity specs. The app under test is Finora; the TypeScript reference (Electron,
// frozen) still says Kasboek in every text, file name, key and URL it writes. Scenarios and expectations are written in Finora
// terms: `toTs` turns what goes to the TypeScript side into its own words, and `fromTs` turns what comes back into Finora's, so
// that the two sides are compared like with like. Case is kept (Finora/finora/FINORA).
//
// What is not renamed yet, because the Rust side still uses the old bytes of the file formats: the extension `.kasboek` and the
// error code `transfer.not_kasboek`. They are kept as they are in both directions.
const OLD = 'Kasboek'
const KEEP = [new RegExp(`\\.${OLD.toLowerCase()}(?![\\w-])`, 'g'), new RegExp(`not_${OLD.toLowerCase()}`, 'g')]

const VARIANTS: [string, string][] = [
  ['Finora', OLD],
  ['finora', OLD.toLowerCase()],
  ['FINORA', OLD.toUpperCase()]
]

function swap(text: string, forward: boolean): string {
  const kept: string[] = []
  let out = text
  for (const re of KEEP) out = out.replace(re, (m) => `\u0001${kept.push(m) - 1}\u0001`)
  for (const [finora, old] of VARIANTS) out = out.split(forward ? finora : old).join(forward ? old : finora)
  return out.replace(/\u0001(\d+)\u0001/g, (_, i) => kept[Number(i)]!)
}

function map<T>(value: T, forward: boolean): T {
  if (typeof value === 'string') return swap(value, forward) as T
  if (Array.isArray(value)) return value.map((v) => map(v, forward)) as T
  if (value && typeof value === 'object' && !Buffer.isBuffer(value)) {
    return Object.fromEntries(Object.entries(value).map(([k, v]) => [swap(k, forward), map(v, forward)])) as T
  }
  return value
}

/** What goes to the TypeScript side: Finora's words become Kasboek's. */
export const toTs = <T>(value: T): T => map(value, true)
/** What comes back from the TypeScript side: Kasboek's words become Finora's. */
export const fromTs = <T>(value: T): T => map(value, false)
