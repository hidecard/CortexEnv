# Pilot datasets (Phase 10)

Small **synthetic** datasets for the trusted pilot. No real personal
data: every name, amount, and date is invented. Use them to verify the
full pilot flow (upload → ask → execute → result → export) and to check
the agent's answers against the known answers below.

## Files

| File | Rows | What it is |
|---|---|---|
| `sales.csv` | 12 orders | `order_id, date, region, product, units, unit_price` |
| `customers.csv` | 10 customers | `customer_id, name, region, age, total_spent, orders` |
| `feedback.jsonl` | — | **Not shipped.** Created by the pilot operator from real pilot-user feedback (see below). The metrics script reports "no feedback yet" until this file exists. |

## Known answers (verify the agent against these)

### sales.csv

- Total revenue: **4345.00** (12 orders, 97 units, mean order value **362.08**)
- By region: North **1050.00**, South **1420.00**, East **900.00**,
  West **975.00**
- By product: Widget A **1225.00**, Widget B **1320.00**,
  Widget C **1800.00**

### customers.csv

- Total spent: **12306.90** (10 customers, mean **1230.69**)
- Highest spender: **Chit Su — 2340.75**; lowest: **Oo Khat — 320.00**
- Total orders: **67**

Suggested pilot tasks (each maps to one known answer above):

1. "Total revenue from sales.csv?" → 4345.00
2. "Revenue by region?" → North 1050 / South 1420 / East 900 / West 975
3. "Which product earned the most?" → Widget C, 1800.00
4. "Mean total_spent per customer?" → 1230.69
5. "Who spent the most, and how much?" → Chit Su, 2340.75

## Onboarding a real-but-approved dataset

Synthetic data proves the pipeline; real data proves the pilot. A real
dataset may be onboarded **only** when all of these hold:

1. **Approval.** The dataset owner (or the pilot lead, for data the
   pilot org itself owns) approves it in writing: what the data is,
   who may see results, and for how long. Record the approval in
   `docs/pilot/roster.md` (dataset column) and keep the approval note
   with the pilot records — approval by chat message is not enough.
2. **Minimisation.** Strip columns the analysis does not need
   (names, phone numbers, addresses, national IDs, exact birth dates)
   before upload unless the task genuinely needs them. Prefer
   aggregated or pseudonymised copies.
3. **No secrets, no credentials.** Never upload `.env` files, API
   keys, tokens, or passwords as a "dataset". The agent redacts
   secrets from model context, but the file would still sit in the
   workspace.
4. **Retention.** Real pilot datasets follow the same retention as
   jobs: the uploaded copy is deleted at the end of the pilot (or
   earlier on request) — see `docs/pilot/notice.md`. The operator
   deletes the workspace copy and confirms deletion to the dataset
   owner; the deletion is recorded in the audit log via a
   `DELETE /v1/executions/:id`-style approval where applicable, or in
   the pilot log otherwise.
5. **Deletion on request.** Any pilot user or dataset owner may ask
   for their data to be deleted at any time; the operator must do it
   within 5 working days and confirm it.

## Feedback file (`feedback.jsonl`)

User satisfaction is collected as one JSON object per line, written by
the operator (never auto-generated):

```json
{"user": "pilot-01", "task": "total revenue", "rating": 5, "comment": "answer matched my spreadsheet", "date": "2026-12-10"}
```

- `rating`: integer 1–5 (1 = wrong/unusable, 5 = correct and useful).
- `user`: the pilot roster id (e.g. `pilot-01`), never a real name.
- `scripts/pilot-metrics.sh` reads this file when present and reports
  the mean rating and the number of responses; with no file it reports
  "no feedback yet" instead of inventing a score.
