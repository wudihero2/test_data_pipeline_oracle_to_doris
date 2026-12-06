# AGENTS.md

Instructions for coding agents (Claude Code, Codex, etc.) working in this repo.

## Projects

| Directory | What |
|---|---|
| `ora2doris/` | Rust: Oracle → Doris loader (OCI, Instant Client loaded at run time) |
| `oradq/` | Rust: data-quality checks between Oracle and Doris |
| `cdc-console/` | Rust (axum + askama): "Doris Loader" web console for the CDC runner's table list, stored in Doris or PostgreSQL 18 |
| `tools/paste_bundle.py` | packs each project into a copy-pasteable script: `dist/ora2doris.sh`, `dist/oradq.sh`, `dist/cdc-console.sh` |
| `bench/`, `results/`, `run_bench.sh` | benchmarks and their output |

## Before every push: regenerate the bundles in `dist/`

`dist/ora2doris.sh`, `dist/oradq.sh` and `dist/cdc-console.sh` must always match the code on
`main`: they are how the code reaches machines that cannot `git clone`. Never push code changes
without regenerating them. oradq and cdc-console build against `../ora2doris`, so people extract
`ora2doris.sh` next to them.

1. Commit the code changes (new files must be committed, or at least `git add`ed: the bundle only
   packs files git tracks).
2. Regenerate all three bundles on the clean tree. Each header records the commit, and says
   "+ uncommitted changes" if the tree is dirty:
   ```sh
   python3 tools/paste_bundle.py
   ```
3. Commit them separately: `git add dist && git commit -m "dist: regenerate bundles"`.
4. Then push: `git push origin main`.

When you add a new project directory, add it to `BUNDLES` in `tools/paste_bundle.py` (with the
projects it needs next to it), and add its test-only paths to `TEST_PREFIXES`.

## Git

- Personal project: commit directly to `main`, with no feature branch and no PR.
- Commit or push only when the user asks.
- Never commit secrets (`.env`, passwords, Oracle Instant Client zips under `cdc-console/docker/`).

## cdc-console checks

Run these before saying a change works:

```sh
cd cdc-console
cargo test --features oracle,pg
cargo clippy --features oracle,pg          # must be clean
# end to end, against a running server on 127.0.0.1:18080 (truncates its sync_table / audit_log)
bash scripts/e2e.sh                        # Doris backend
BACKEND=pg bash scripts/e2e.sh             # PostgreSQL backend
# the page rules in a real browser (playwright-core + Chrome; adds one table UI.T<random>)
NODE_PATH=<dir with playwright-core>/node_modules node scripts/e2e_ui.js
```

PostgreSQL is the main backend from now on, so design new features for PG first. The Doris
backend runs as a single replica only.

### cdc-console page design (the user's rules)

- Few words: no intro paragraphs, banners or explanatory side cards. Details people rarely need
  (diffs, format examples) stay collapsed behind a visible `▶` toggle.
- Every action is a visible **button**. Never make plain text clickable: no links on table names,
  request numbers, summaries, user names or the logo. Put a button in the row's last column
  instead (e.g. 編輯 / 停用 / 變更歷史, 審核 / 檢視, 還原成這一版), and do not hide actions in
  "⋯" menus or inside collapsed sections. Standard controls stay as they are: the sidebar menu,
  breadcrumbs, sortable column headers, filter chips and the language switch.
- Explanations live in the page tour, not on the page: every page's buttons and sections carry
  `data-tour="<order>" data-tour-text="{{ t.tour_... }}"` (texts in `src/i18n.rs`), and the
  header's 導覽 button walks through them (`static/app.js`). When you add a button or section,
  add its tour step too.
- One way to each thing is enough: do not add a second link to a page that a button already opens.
- A button that does not go to another page of the sidebar opens in a **dialog** over the current
  page (edit, new, change history, import, a change request's review / view): mark the link
  `data-modal`. POST forms on sidebar pages carry `data-modal` too, so their result (the change
  request) shows in a dialog. Inside the dialog, forms and `data-modal` links stay in it, with a
  ← 返回 button; closing it after a change reloads the page underneath.
- Never the browser's own popups (`confirm()`, `alert()`, `prompt()`): questions use our dialog,
  `data-confirm="..."` on a form or `data-confirm-click="..."` on a button (`data-danger` makes
  the OK button red). Any other popup is a `<dialog class="cc-dialog">` too.

These rules are tests, so every front-end change is checked automatically:
`tests/ui_rules.rs` (part of `cargo test`) reads the templates and `static/app.js`, and
`scripts/e2e_ui.js` clicks through the pages in Chrome. When the user names something else they
dislike on the pages, add it to the rules above and a check to `tests/ui_rules.rs`.

Docs for users (README, page texts) are written in Traditional Chinese, with English page texts in
`src/i18n.rs`.
