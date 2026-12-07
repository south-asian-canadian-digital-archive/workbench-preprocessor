# CLAUDE.md - organise (workbench-preprocessor)

Instructions for coding agents that work in this repository. This repository is PUBLIC: never commit credentials, tokens, personal names, email addresses or private hostnames.

## What this is

`organise` turns a SACDA metadata spreadsheet (xlsx, csv or a Google Sheets link) into an Islandora Workbench bundle, checks it against a live Drupal/Islandora site, and runs the ingest. It is used inside the `g/` folder (islandora-workbench-ops) of an Islandora Workbench checkout; that repository holds the site configs (`config/sacda.toml`, `config/schema.toml`) and the credentials files.

- `src/` - the `organise` binary: CLI (`cli.rs`) and the plain, non-TUI flow (`app.rs`).
- `crates/core` (sacda-core) - no UI: sheet reading, precheck, bundle writing, Workbench runs, rollback, the firewall check (`waf.rs`), the site client (`site.rs`).
- `crates/tui` (sacda-tui) - the ratatui screens: pick, review, ingest, rollback.
- `docs/screenshots/` - images used by the README and the wiki.
- The user manual is the GitHub wiki (a separate repo: `workbench-preprocessor.wiki.git`). Update it with any user-visible change.

## Build and test

```
cargo build
cargo test --workspace          # all crates; plain `cargo test` runs only the root package
cargo clippy --all-targets      # keep it clean
```

- Tests must not write outside a temp dir: point `cfg.g_root` at a scratch folder.
- Network tests use a fake server on 127.0.0.1. Live checks are opt-in through env vars (for example `ORGANISE_WAF_LIVE=1`).

## Safety rules (the code depends on these)

- Never write to the production site. Read-only GETs only, and only a few. Test ingests go to dev with throwaway `2099_*` identifiers and are rolled back.
- Fail closed: a lookup that fails must never be read as "nothing there". That applies to the duplicate check (`run.rs` `guard_duplicates` / `guard_media`), media lookups and node lookups. A failure stops the ingest.
- Never create an item that is already on the site, and never upload a second copy of a file.
- The firewall check never sends credentials, never changes or uploads an original file (copies go to `<bundle>/reencoded/`), keeps metadata, and re-encodes only files that are blocked.
- Credentials stay in the gitignored `credentials-*.yml` files in `g/`. Never print a password, and never put one in a log or a debug report.

## Conventions

- Commit straight to `main`; no PR for each fix. Never force-push.
- No AI attribution lines (Co-Authored-By etc.) in commits or release notes.
- User-facing text (messages, README, wiki) is short, plain, simplified technical English: one idea for each sentence, imperative for steps, and message texts quoted exactly as the code prints them.
- Comments explain why, not what.

## Releases

1. Bump `[workspace.package] version` in `Cargo.toml`, commit ("Version X") and push. Wait for CI.
2. `gh workflow run draft-release.yml -f tag=vX`. If a platform job is cancelled (runner queue), run `gh run rerun --failed`.
3. Download the assets and verify them with `shasum -a 256 -c SHASUMS256.txt`.
4. Publish: the title is the tag only, and the notes start with a "What changed" section. Use `gh release edit vX --title vX --notes-file ... --draft=false --latest`.
5. Copy the darwin-aarch64 binary to `bin/organise` here (a local, untracked copy). Check `bin/organise --version`. If the `g/` repo still tracks this repo as a submodule, bump its pointer there too.
