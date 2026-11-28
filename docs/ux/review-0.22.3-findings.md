# UX review of Electron 0.22.3 (applies to the Rust app too)
Source: ux-designer review. Items marked [R] matter for the native app; check them while building each page.

P1
- [R] Narrow window: at 960 px with the 340 px assistant panel open the content column is ~306 px. Panel open by default and never remembered. Remember open/closed, default closed when no assistant is configured; below ~720 px content width show the panel as overlay drawer; tables scroll sideways or reflow; headers wrap; Settings tabs scroll.
- [R] Recovery key dialog must not be dismissible (Esc/X) while the new key is shown; only "Continue" after confirming.
- [R] Errors inside dialogs must be shown inline in the dialog (not toasts hidden behind the backdrop); error text also reachable by screen readers.
- Overview uncategorised banner button said "Review with Claude" even with the assistant off: use "Add categories".

P2
- Own confirm dialog (named action, e.g. "Delete 12 transactions") instead of OS boxes; Undo for deletes (rules, saved searches, bank-balance entries, exchange rates, memory items, API key removal).
- Import review: ask before Cancel discards edits; sticky bottom bar with Cancel and "Import N" for long lists. Transaction edit dialog: ask before Esc discards edits.
- All error texts through translation (backup, sync, update errors), main process errors as codes.
- Budgets inline amount: show saved/invalid state under the row.
- Dialog basics: accessible name, focus trap, focus restored on close; focus the page title on page change; visible focus ring on inputs; tabs/menus with arrow keys; charts need text alternatives; progress meters need readable value text ("€123.45 of €200, 62%"); row checkboxes named with payee and date; Welcome steps announce "Step 2 of 6" and move focus.
- Amount examples follow the chosen decimal separator. New transaction: Money out / Money in toggle with unsigned amount (default out).
- Review prompt must not appear verbatim as the user's chat bubble ("Review March 2026" shown, instructions hidden).
- "Still due this month" neutral colour, red only for late. Import page: one-line file-type note + "More about file types". Welcome: MCP/Claude Desktop step only when found. Import-from-file/sync/WebDAV as three stacked choice cards. Disabled Touch ID/Hello note outside the faded button at full contrast. Assistant settings: Chat model visible, other model/effort rows under "Advanced".
- Locales: de mixes du/Sie (~16 strings), fr mixes vous/tu in the consent dialog; one word per idea (nl verrichting vs transactie vs boeking, fr opération vs transaction): use the navigation word everywhere.

P3
- Toasts: close button, errors stay until dismissed. Consent stats use the chosen number format and avoid jargon ("tokens"). Year arrow stops at current year. Settings tidying (version own row, Suggestions header, "Hide account numbers" under Security, "Close" instead of Cancel in sync conflicts). Lock screen: countdown for "Wait 30 seconds", hint for recovery-key length, role alert. Placeholder/muted text contrast >= 4.5:1 (was ~2.9:1). Typographic apostrophes consistently. Release notes label "(English)".

Good already (keep): consent dialogs show exactly what is sent, undo patterns, discard prompts, hold-to-reveal secrets, open-failure screen, live format samples, import review features, no colour-only status, reduced motion, masked account numbers in labels.
