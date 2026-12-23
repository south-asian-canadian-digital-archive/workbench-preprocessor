# organise - the SACDA ingest tool

`organise` reads a SACDA spreadsheet and checks it against the archive site. Then it writes an [Islandora Workbench](https://github.com/mjordan/islandora_workbench) bundle and ingests it.

organise works only with the SACDA configuration (the `g/` folder). It is not a general Workbench tool.

The full manual is in the [wiki](https://github.com/south-asian-canadian-digital-archive/workbench-preprocessor/wiki). It describes every screen, key, option and file.

## Install

The SACDA setup script installs organise, Islandora Workbench and the `g/` configuration folder. Your computer probably has them already. To check, open a terminal and type `organise doctor`.

If the command is not found, run the setup script. Ask the SACDA admin for the credentials files.

<details>
<summary>How to run the setup script</summary>

The setup script also updates an existing install. You can run it again at any time.

**Windows** (PowerShell):

```powershell
$UpdateUrl = "https://sacda.ufv.ca/static/update.ps1"; irm $UpdateUrl | iex
```

**macOS / Linux** (Terminal):

```bash
curl -fsSL https://sacda.ufv.ca/static/update.sh | sh
```

The scripts are [update.ps1](https://sacda.ufv.ca/static/update.ps1) and [update.sh](https://sacda.ufv.ca/static/update.sh). Their source is in `scripts/` of the SACDA configuration repository (private).

The script does these steps:

1. It installs uv and Python.
2. It downloads Islandora Workbench and the `g/` configuration folder.
3. It installs `organise` and adds it to your PATH.
4. It runs `organise doctor`.

The credentials files (`credentials-*.yml`) are not in git. Get them from the SACDA admin and copy them into the `g/` folder. Then run `organise doctor` again. Each site that you use must show `ok`.

To install or update only organise, run the release installer:

```bash
curl -fsSL https://github.com/south-asian-canadian-digital-archive/workbench-preprocessor/releases/latest/download/install.sh | sh
```

```powershell
irm https://github.com/south-asian-canadian-digital-archive/workbench-preprocessor/releases/latest/download/install.ps1 | iex
```

More: [Install and update](https://github.com/south-asian-canadian-digital-archive/workbench-preprocessor/wiki/Install-and-update).

</details>

## Ingest a spreadsheet, start to finish

Do these steps for each batch. Ingest into **test** first. Ingest into **prod** only after you examine the result on test.

1. **Prepare the files.** Put the access files in a folder named `access` next to the spreadsheet. You can also use a different folder and select it in step 4.
2. **Open organise.** Open a terminal and type `organise`. The pick screen opens.

   <img src="docs/screenshots/01-pick.png" alt="01-pick" width="760">

3. **Select the sheet.**
   - For a file, use ↑ ↓ to select it.
   - For a Google Sheet, press `u` and paste the link. The sheet must be shared as "anyone with the link".
4. **Select the files folder.** Press `f`. Then do one of these:
   - Click **Browse…** (or press Ctrl+O) and select the folder in the window that opens.
   - Type the path. Press `Tab` to complete a folder name. The box lists the folders that match.
   - Drag the folder into the terminal window.

   The box shows the full path when the folder exists. Press Enter to use it. The panel then shows how many files the folder holds.

   <img src="docs/screenshots/02-files-folder.png" alt="02-files-folder" width="760">

5. **Select the site.** Use ← → to select `test` or `prod`.
6. **Start the check.** Press Enter. For prod, type `prod` and press Enter. organise reads the sheet and compares it with the site. This can take some minutes the first time.

   <img src="docs/screenshots/03-checking.png" alt="03-checking" width="760">

7. **Read the findings.** The review screen lists each problem. Each line with `[?]` needs a decision.
   - **Error:** change the value in the spreadsheet. Save the sheet, then press `r` to read it again.
   - **Suggestion:** press `y` to use the fix, or `n` to keep the value. Press `a` to use all suggestions.
   - **Rows without files, or files without rows:** press `y` to skip them, or `n` to ingest them.
   - Press `c` to check again after your decisions.

   <img src="docs/screenshots/04-review.png" alt="04-review" width="760">

   The detail pane tells you why organise suggests a change:

   <img src="docs/screenshots/05-term-suggestion.png" alt="05-term-suggestion" width="760">

8. **Look at the result.** Press `Tab` to see the tree of the collection and the new terms.

   <img src="docs/screenshots/06-tree.png" alt="06-tree" width="760">

9. **Write the bundle.** When no problems remain, the footer shows `w` and `i`. Press `i`. organise writes the bundle and shows the plan: what the ingest creates, and what is already on the site.

   <img src="docs/screenshots/08-ready.png" alt="08-ready" width="760">

   <img src="docs/screenshots/17-plan.png" alt="17-plan" width="760">

   Read the plan. Press `i` again to start the ingest, or Enter to stop.

10. **Wait for the ingest.** The ingest screen shows Workbench's output and a progress bar. Do not close the window. To stop the ingest, press `q`, then `y`.

    <img src="docs/screenshots/09-ingest-running.png" alt="09-ingest-running" width="760">

11. **Look at the result.** When the ingest ends, a stats panel shows what organise created. Press `o` to open the collection on the site.

    <img src="docs/screenshots/10-ingest-done.png" alt="10-ingest-done" width="760">

If the ingest fails, an error panel opens. Press `c` to copy a debug report. Send the report to the SACDA admin.

<img src="docs/screenshots/11-ingest-error.png" alt="11-ingest-error" width="760">

### Keys on the screen

**Pick screen**

| Key | Action |
|---|---|
| ↑ ↓ | Select a sheet. |
| ← → | Select a site. |
| Enter | Check the sheet. |
| `u` | Add a Google Sheets link. |
| `f` | Set the files folder. |
| `m` | Change the file name rule. |
| `s` | Select the rows. |
| `c` | Delete temporary files. |
| `q` | Quit. |

**Review screen**

| Key | Action |
|---|---|
| `y` / `n` | Use the fix / keep the value. |
| `a` | Use all suggestions. |
| `u` | Items already on the site: update their fields or replace their media. |
| `c` | Check again. |
| `w` / `i` | Write the bundle / write it and show the plan. On the plan, `i` starts the ingest. |
| `Tab`, `h` `l`, `1` `2` `3` | Change the view. |
| `?` | Show all the keys. |
| Esc | Go back. |

**Ingest screen**

| Key | Action |
|---|---|
| ↑ ↓ PgUp PgDn | Scroll. |
| End | Follow the output. |
| `q` | Stop the ingest. |
| `v` | Show or hide the stats or the error. |
| `o` | Open the collection. |
| `c` | Copy the error report. |
| `r` | Roll back what the ingest created. |

The footer of each screen shows the keys you can use now. Press `?` to see all the keys. You can also use the mouse.

### Run a sheet again

You can check the same sheet again after an ingest stops, or to add more items:

- organise skips the items that are already on the site.
- If an item on the site has no media and its file is in the files folder, organise asks to upload the file.
- To change items that are already on the site, press `u`. Select the fields to overwrite from the sheet, or select "Replace their media".
- The check says how many items are already on the site. organise never creates them again.
- Press `i` to see what the ingest creates and what it leaves alone. Press `i` again to start.
- Always check the sheet again before you ingest again. Do not run an old bundle again: `organise ingest` stops with "STOPPED - nothing was ingested" if anything that the bundle creates is on the site already.

<img src="docs/screenshots/16-already-on-site.png" alt="16-already-on-site" width="760">

### Undo an ingest

After an ingest stops, fails or ends, press `r` on the ingest screen. Select what to delete: new terms, collections and series, items. organise deletes items first, then their collections, then the terms.

### Files the site firewall blocks

The firewall in front of sacda.ufv.ca blocks some JPEGs (about 1 in 100-200). Before an ingest into prod, organise sends each JPEG to the site one time, without a login, to find the blocked JPEGs. The firewall mistakes some bytes of the image data for a Windows command (`;sc`). organise makes a copy of each blocked JPEG without those bytes in `reencoded/` in the bundle folder, and uploads that copy. The copy has the same pixels and the same metadata: only its compression codes are different. If the firewall also blocks that copy, organise saves the JPEG again at quality 95, 92 or 90. The original file does not change. `reencoded/manifest.csv` lists each copy.

If the firewall blocks all the copies, organise stops and asks before it ingests anything:

- Press `s` to leave out the items with these files and ingest the rest. A compound object is left out with all its parts.
- Press `q` to stop. Nothing is ingested.

`blocked-files.csv` in the bundle folder lists the files and their support IDs. Give the support IDs to UFV IT to ask for a firewall exclusion. To add the items later, check the sheet again. To leave the files out without a question, add `--skip-blocked`.

If an ingest ends with "Media for ... not created", run `organise repair-media <bundle-folder>`. It finds the failed files, checks them, and writes a small bundle that adds them to their items. Then run `organise ingest <bundle-folder>/repair-media`.

To skip the firewall check for one ingest (or for `repair-media`), add `--no-firewall-check`.

## Commands

```
organise                               open the screen
organise sheet.xlsx --site test        open the screen with this sheet
organise doctor                        check this computer and each site
organise ingest <bundle-folder>        show the plan of a bundle, ask y/N, then ingest it
organise repair-media <bundle-folder>  add media that failed to upload to its items
```

`organise --help` lists all options. The [Command line](https://github.com/south-asian-canadian-digital-archive/workbench-preprocessor/wiki/Command-line) page describes them.

## For developers

organise is a Rust workspace. `crates/core` holds the checks and the bundle writer. `crates/tui` holds the screen. The root package is the `organise` binary.

- Build: `cargo build --release`
- Test: `cargo test --workspace`
- Release: Actions → **Draft release (multi-platform)** → Run workflow

More: [For developers](https://github.com/south-asian-canadian-digital-archive/workbench-preprocessor/wiki/For-developers).

## License

MIT. See [LICENSE](LICENSE).
