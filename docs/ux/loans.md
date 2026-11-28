# Loans: UX spec

Builds on the Accounts page from `docs/ux/get-started-and-accounts-spec.md` section B. That must be built first: the current Rust Accounts page still says "Net worth" and has no Edit.

Context files:
- `rust/apps/finora/ui/pages/networth.slint`
- `rust/apps/finora/ui/pages/networth/balance.slint`
- `rust/apps/finora/ui/pages/settings/accounts.slint`
- `rust/apps/finora/ui/pages/goals.slint`
- `rust/crates/kb-ui/ui/progress.slint`

Account type "Loan or mortgage" exists (`Kind::Loan`, `accountKind.loan`) and counts toward "You owe" and Debts.

## Decisions (2026-11-28)

1. Loans live inside Accounts, in the Debts group. No own sidebar item.
2. Net worth, "You owe" and month-end history use the estimated loan balance between checks, labelled "estimate".
3. No loan line on the Overview in v1. Keep pages quiet.
4. v2 (not v1): optionally confirm each month's payment from a matching Fixed costs item.

## 1. Where

Inside Accounts, Debts group.

Reason: a loan is already an account and counts in "You owe". A separate page would double-count or drift. Fixed costs is detected from transactions, not entered. The loan row gets a repayment plan (monthly, months left, payoff date, progress bar).

## 2. What the user enters

New account of type "Loan or mortgage": the "Balance at your bank (optional)" block is replaced by a "Repayments" block, in this order:

1. **Still to pay** (required) and **At the end of** (date, default today, must be today or earlier; reuse `balance.onDate`). Typed positive, stored as a negative bank balance like other debts.
2. **Monthly payment** (required) and **Paid on day** (1–31, default 1).
3. **Interest per year** (optional, %).
4. **Amount borrowed** (optional).

Other fields unchanged. Name placeholder: `loans.namePlaceholder`.

Edit: the Repayments block has no "Still to pay" field. The owed amount changes only via Check balance.

Bottom-left of the form, next to "Archive account": a quiet ghost button "Remove repayments" with a hint. No confirm dialog. Show a toast with Undo.

## 3. How payments are counted

v1: automatic, corrected by hand.

- Starting point = newest checked balance (date, owed).
- For each payment day after the starting point, up to today:
  - owed = round_cent(owed × (1 + rate/12)) − monthly
  - rate is 0 if empty
  - days 29–31 fall on the last day of shorter months
  - stop at 0 (the last payment is the remainder)
- If the loan account has transactions after the starting point (imported statements or paired transfers), use the normal ledger balance for today and only predict forward.
- Check balance on a loan sets a new starting point. This handles extra or missed payments and statements. The dialog uses `loans.balanceLabel` and `loans.balanceHelp`. The amount is typed positive.
- Changing monthly or interest recalculates from the newest starting point.
- Not in v1: linking to transactions or Fixed costs (see Decision 4).

Months left: simulate forward from today and count payment days until owed reaches 0. Cap at 600 payments, then show `loans.moreThan50`.
End date = month of the last payment.

Progress:
- Total = amount borrowed, else the first "still to pay" ever recorded.
- Paid = total − owed now.
- % = floor(paid / total × 100), clamped to 0–100. 100% only when truly paid off.

Architect: net worth, "You owe" and month-end history use the same estimate (`rust/crates/kb-core/src/wealth.rs`), so no two numbers disagree.
Plan data: a new per-account record (monthly, payment day, rate, amount borrowed). No new dependency.

## 4. Row (Debts card)

Top to bottom:

- **Line 1:** name, and amount owed on the right (Lato numeric). If estimated, muted `loans.estimate` under the amount, where "≈" goes for other currencies.
- **Line 2** (12 px, muted): `loans.perMonth`, then `loans.monthsLeft`, then the usual "Checked on {date}".
- **Progress bar:** full width, 6 px. Use `Meter` with the new `plain: true` property: accent colour only. No warning above 85%, no negative switch. Fill vs track ≥3:1 in light and dark.
- **Under the bar** (12 px): left, muted `loans.paidOf` (with amount borrowed) or `loans.paidSince` (without). Right, `loans.payoff`. Below about 520 px content width, the right text wraps under the left.
- **Actions:** "Check balance" and "Edit", each described by the account name.

States:
- Loading and error: the page's existing card.
- No accounts: the existing empty state.
- Accounts but no loan: one quiet line at the page bottom, `loans.hintNoLoan`, with ghost button `loans.addLoan` (opens the account form with type Loan). Disappears once a loan exists.
- Loan without plan: line 2 shows `loans.needPlan` and a small ghost button `loans.addPlan` (opens Edit, focus on Monthly payment). No bar.
- Payment does not cover interest: no bar. Show `loans.notCovered` in the warning colour. The full sentence carries the meaning, not colour alone.
- Paid off (owed ≤ 0): amount shows 0, text badge `loans.paidOff`, line 2 shows `loans.paidOffOn`. Check balance is replaced by a small ghost button `loans.archive` (existing archive flow and toast). No confetti, no extra colour.

## 5. Validation

Inline under the field. Use a polite live region. Save is disabled while any field fails.

- Still to pay and Monthly must be > 0: `loans.errAmount`. A monthly payment above the owed amount is allowed (it means 1 month left).
- Date must be today or earlier: `loans.errFuture`.
- Day must be an integer 1–31: `loans.errDay`.
- Interest is empty or 0–30, at most 3 decimals, using the user's decimal separator: `loans.errRate`.
- Amount borrowed is empty or ≥ still to pay: `loans.errOriginal`.
- Monthly ≤ first month's interest: `loans.errNotCovered`, shown under Monthly payment.

## 6. Copy

English (en) is the source. New keys go in `rust/crates/kb-i18n/locales/extra.<lang>.json`. Translate into en, nl, de, fr, es and pt-PT. Add es-419 and pt-BR only where they differ.

| Key | en |
|---|---|
| loans.section | Repayments |
| loans.sectionHint | Enter what you still owe and what you pay each month. Payments are counted each month by themselves. When your lender sends a statement, use Check balance. |
| loans.namePlaceholder | e.g. Mortgage or Car loan |
| loans.stillToPay | Still to pay |
| loans.monthly | Monthly payment |
| loans.paymentDay | Paid on day |
| loans.paymentDayHint | Day of the month. 29 to 31 means the last day in shorter months. |
| loans.rate | Interest per year (optional) |
| loans.rateHint | As on your loan papers. Without it, the end date comes out too early. |
| loans.original | Amount borrowed (optional) |
| loans.originalHint | To show how much you have paid off in total. |
| loans.perMonth | {{amount}} a month |
| loans.monthsLeft_one | {{count}} month left |
| loans.monthsLeft_other | {{count}} months left |
| loans.moreThan50 | More than 50 years left |
| loans.payoff | Paid off around {{month}} |
| loans.paidOf | {{paid}} of {{total}} paid · {{pct}}% |
| loans.paidSince | {{paid}} paid since {{month}} · {{pct}}% |
| loans.estimate | estimate |
| loans.meterLabel | {{name}}: {{paid}} of {{total}} paid, {{pct}}% |
| loans.needPlan | Add the monthly payment to see when it’s paid off. |
| loans.addPlan | Add monthly payment |
| loans.notCovered | The monthly payment doesn’t cover the interest, so this loan never ends. |
| loans.paidOff | Paid off |
| loans.paidOffOn | Paid off in {{month}}. You can archive it now. |
| loans.archive | Archive |
| loans.hintNoLoan | Paying off a loan or mortgage? Add it to see when it’s paid off. |
| loans.addLoan | Add a loan |
| loans.removePlan | Remove repayments |
| loans.removePlanHint | The loan stays. Only the monthly payment and interest are removed. |
| loans.planRemoved | Repayments of {{name}} removed. |
| loans.balanceLabel | Still to pay ({{currency}}) |
| loans.balanceHelp | Enter what you still owe, as your lender shows it. Payments after that day are counted from there. |
| loans.errAmount | Enter an amount above 0. |
| loans.errFuture | Pick today or an earlier day. |
| loans.errDay | Enter a day from 1 to 31. |
| loans.errRate | Enter a rate from 0 to 30, or leave it empty. |
| loans.errOriginal | This can’t be less than what you still owe. |
| loans.errNotCovered | {{amount}} a month doesn’t cover the interest. Enter a higher amount. |

Months appear as "August 2028" using the existing date formats. Amounts use the account's currency and the user's number format.

## 7. Type, accessibility, keyboard

- No new titles. All loan text is Lato. Serif only for titles of 22 px or more. Small headings such as "Repayments" are Lato 600.
- Numbers are Lato numeric.
- No new icons or ornaments.
- The row stays a list item. Reading order: name, line 2, amount (plus estimate), bar, text under the bar, buttons.
- The bar's accessible name is `loans.meterLabel`. The badge is text.
- Tab moves through the row buttons in visual order.
- Dialog: focus goes to the first field, or to Monthly payment when opened from `loans.addPlan`. Enter saves. Esc asks before discarding (FormDialog dirty state). Errors appear in the dialog and are announced.
- Muted text ≥4.5:1. Bar and focus ring ≥3:1.
- No animation.

## 8. Assistant (read only)

- `accounts.list` and `networth.summary` add a `loan` object to each loan that has a plan. It contains numbers only:
  - `monthlyCents`
  - `paymentDay`
  - `annualRatePct` (or null)
  - `borrowedCents` (or null)
  - `owedCents`
  - `estimated` (bool)
  - `monthsLeft` (or null)
  - `payoffMonth` ("YYYY-MM" or null)
  - `paidOff` (bool)
- No free text. Names are masked as today.
- Every operation that creates, changes or removes a plan is `assistant: false`.
- Plan fields are not accepted by `accounts.create`, which the assistant can call. They go through their own operation.
- Nothing leaves the device beyond the existing assistant consent.
