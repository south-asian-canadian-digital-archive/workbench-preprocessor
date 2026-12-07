//! The non-vocabulary checks: site, columns, structure, files, dates.

use super::{Finding, Fix, Gap, Report, Session, Severity::*};
use crate::edtf;
use crate::site::{Login, JSONAPI_HELP};
use crate::source::Table;
use crate::suggest;
use crate::tree::{media_for_extension, parent_of, valid_identifier, Kind, ID_COLUMNS};

/// Columns organise itself understands; not Drupal fields.
pub const RESERVED: &[&str] = &[
    "accessIdentifier",
    "id",
    "title",
    "file",
    "file_extension",
    "fileTitle",
    "parent_id",
    "field_identifier",
    "field_model",
    "field_archival_level",
    "field_member_of",
    "# of items",
];

pub fn site(s: &mut Session, report: &mut Report) {
    if let Some((cached, ok)) = &s.site_findings {
        report.findings.extend(cached.iter().cloned());
        report.site_ok = *ok;
        return;
    }
    let mut out = Vec::new();
    let mut ok = false;
    match &s.site {
        None => out.push(Finding::new(
            Warning,
            "site",
            "offline: vocabularies, existing collections and logins weren't checked",
        )),
        Some(site) => {
            let host = site.host().to_string();
            if let Err(e) = site.reachable() {
                // "... is down: it answered 530": the site, not this computer's connection.
                let e = format!("{e:#}");
                let hint = if e.contains(" is down: ") { "" } else { ". Check the internet connection." };
                out.push(Finding::new(Error, "site", format!("{e}{hint}")));
            } else {
                let api = site.jsonapi_enabled();
                match &api {
                    Ok(true) => ok = true,
                    Ok(false) => out.push(Finding::new(Error, "site", format!("{host}: {JSONAPI_HELP}"))),
                    Err(e) => out.push(Finding::new(Error, "site", format!("{e:#}"))),
                }
                // A site that just failed (down) isn't asked again for the login.
                let login = if api.is_err() { None } else { Some(site.login()) };
                match login {
                    None => {}
                    Some(Login::Ok) => out.push(Finding::new(Info, "site", format!("signed in to {host} ({})", s.site_name))),
                    Some(Login::NoCredentials(f)) => out.push(Finding::new(
                        Error,
                        "site",
                        format!("no credentials for {} - put {f} in the g/ folder (ask the SACDA admin)", s.site_name),
                    )),
                    Some(Login::BadPassword) => out.push(Finding::new(
                        Error,
                        "site",
                        format!("{host} didn't accept the username/password in {}", site.cfg.credentials),
                    )),
                    Some(Login::Down(why)) => out.push(Finding::new(
                        Error,
                        "site",
                        format!("{host} didn't answer the login ({why}) - the site looks down; try again later"),
                    )),
                    Some(Login::Locked) => out.push(Finding::new(
                        Error,
                        "site",
                        format!(
                            "{host} refused the login (403). If the password is right, the account is probably \
                             locked by Drupal's flood control after failed attempts - an admin can clear it with \
                             `drush sql:query \"DELETE FROM flood\"`, or wait an hour."
                        ),
                    )),
                }
            }
        }
    }
    // The new standard only ever creates archival_component collections.
    if ok {
        match s.vocabulary("archival_levels") {
            Ok(levels) if levels.iter().any(|t| t.name == "Collection") => {}
            Ok(_) => out.push(Finding::new(
                Error,
                "site",
                "this site has no 'Collection' archival level yet - it still uses the old collection \
                 content type. Run the collection conversion on it first.",
            )),
            Err(e) => out.push(Finding::new(Error, "site", format!("can't read archival_levels: {e}"))),
        }
    }
    s.site_findings = Some((out.clone(), ok));
    report.findings.extend(out);
    report.site_ok = ok;
}

pub fn columns(s: &mut Session, table: &Table, report: &mut Report) {
    if !table.renamed.is_empty() {
        let pairs: Vec<String> = table.renamed.iter().map(|(f, t)| format!("{f} -> {t}")).collect();
        report.findings.push(Finding::new(
            Info,
            "columns",
            format!("{} sheet column(s) mapped to site fields: {}", pairs.len(), pairs.join(", ")),
        ));
    }
    for (warn, line, msg) in &table.notes {
        let f = Finding::new(if *warn { Warning } else { Info }, "columns", msg.clone());
        report.findings.push(if *line > 0 { f.at(*line, String::new()) } else { f });
    }
    if !ID_COLUMNS.iter().any(|c| table.col(c).is_some()) {
        let fix = table
            .headers
            .iter()
            .find_map(|h| suggest::closest(h, ID_COLUMNS.iter().copied()).map(|to| (h.clone(), to)));
        let mut f = Finding::new(Error, "columns", "no accessIdentifier column, so nothing can be placed");
        if let Some((from, to)) = fix {
            f.message = format!("no accessIdentifier column - did you mean '{from}'?");
            f = f.with_fix(Fix::RenameColumn { from, to: to.to_string() }, false);
        }
        report.findings.push(f);
    }
    if table.col("title").is_none() {
        report.findings.push(Finding::new(Error, "columns", "no title column - every node needs a title"));
    }

    let item_fields = s.cfg.schema.fields("islandora_object");
    let comp_fields = s.cfg.schema.fields("archival_component");
    let known: Vec<&str> = RESERVED
        .iter()
        .copied()
        .chain(item_fields.keys().map(String::as_str))
        .chain(comp_fields.keys().map(String::as_str))
        .collect();
    for h in &table.headers {
        if h.is_empty() || known.contains(&h.as_str()) || *h == s.cfg.sacda.sheet.collection_title_column {
            continue;
        }
        let used = table.rows.iter().any(|r| !table.get(r, h).is_empty());
        match suggest::closest(h, known.iter().copied()) {
            Some(to) if table.col(to).is_none() => report.findings.push(
                Finding::new(
                    Warning,
                    "columns",
                    format!("unknown column '{h}' - did you mean '{to}'? It's left out until renamed."),
                )
                .with_fix(Fix::RenameColumn { from: h.clone(), to: to.to_string() }, false),
            ),
            _ => {
                report.dropped_columns.push(h.clone());
                if used {
                    report.findings.push(Finding::new(
                        Warning,
                        "columns",
                        format!("unknown column '{h}' isn't a field on the site - it's left out"),
                    ));
                }
            }
        }
    }
}

/// The most common value of the collection-title column (e.g.
/// fondsCollectionTitle) on rows under `root`, and a note on any variants.
fn collection_title_from_sheet(s: &Session, table: &Table, root: &str) -> Option<(String, String)> {
    let col = &s.cfg.sacda.sheet.collection_title_column;
    table.col(col)?;
    let idc = ID_COLUMNS.iter().find(|c| table.col(c).is_some())?;
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for r in &table.rows {
        let id = table.get(r, idc);
        if id == root || id.starts_with(&format!("{root}_")) {
            let v = table.get(r, col).trim();
            if !v.is_empty() {
                *counts.entry(v.to_string()).or_default() += 1;
            }
        }
    }
    let (best, _) = counts.iter().max_by_key(|(_, n)| **n)?;
    let others: Vec<&String> = counts.keys().filter(|k| *k != best).collect();
    let how = if others.is_empty() {
        format!(" (from {col})")
    } else {
        format!(
            " (most common {col}; the sheet also says {})",
            others.iter().map(|o| format!("\"{o}\"")).collect::<Vec<_>>().join(", ")
        )
    };
    Some((best.clone(), how))
}

pub fn structure(s: &mut Session, table: &Table, report: &mut Report) {
    for (i, reason) in report.tree.rejected.clone() {
        let row = &table.rows[i];
        let id = report
            .tree
            .id_column
            .as_deref()
            .map(|c| table.get(row, c).to_string())
            .unwrap_or_default();
        report.findings.push(Finding::new(Error, "structure", reason).at(row.line, id));
    }

    // Roots: in the sheet, on the site, or neither.
    let roots: Vec<(String, bool, String)> = report
        .tree
        .roots()
        .iter()
        .map(|n| (n.id.clone(), n.row.is_some(), n.title.clone()))
        .collect();
    for (id, described, title) in roots {
        if described {
            if s.site.is_some() {
                // Already there (an earlier batch, or an earlier subset of
                // this sheet): add to it. Its row isn't ingested again, so
                // edits to the collection's own metadata don't reach the site.
                if let Some(existing) = s.find_node(&id) {
                    report.findings.push(Finding::new(
                        Info,
                        "structure",
                        format!(
                            "collection {id} is already on the site (node {}, \"{}\") - adding to it; its row isn't \
                             ingested again (edit the collection on the site to change it)",
                            existing.nid, existing.title
                        ),
                    ));
                    report.attach.insert(id.clone(), existing);
                }
            }
            continue;
        }
        match s.find_node(&id) {
            Some(node) => {
                report.findings.push(Finding::new(
                    Info,
                    "structure",
                    format!("collection {id} isn't in the sheet - adding to the one on the site (node {}, \"{}\")", node.nid, node.title),
                ));
                report.attach.insert(id.clone(), node);
            }
            None if !title.is_empty() => report.findings.push(Finding::new(
                Info,
                "structure",
                format!("collection {id} isn't in the sheet or on the site - it will be created as \"{title}\""),
            )),
            None => {
                let mut f = Finding::new(
                    Error,
                    "structure",
                    format!("collection {id} isn't in the sheet or on the site - add a row for it, or give it a title (press t, or --collection-title)"),
                );
                let from_sheet = || collection_title_from_sheet(s, table, &id);
                if let Some((t, how)) = s.opts.collection_title.clone().map(|t| (t, String::new())).or_else(from_sheet) {
                    f = Finding::new(Info, "structure", format!("collection {id} will be created as \"{t}\"{how}"))
                        .with_fix(Fix::SetTitle { id: id.clone(), title: t }, true);
                }
                report.findings.push(f);
            }
        }
    }

    // Components that are already on the site would be created twice.
    let attached_roots: Vec<String> = report.attach.keys().cloned().collect();
    let containers: Vec<(String, Option<usize>, String, Kind)> = report
        .tree
        .containers_in_order()
        .iter()
        .map(|n| (n.id.clone(), n.row, n.title.clone(), n.kind))
        .collect();
    for (id, row, title, kind) in containers {
        if kind == Kind::Component && attached_roots.iter().any(|r| id.starts_with(&format!("{r}_"))) {
            if let Some(existing) = s.find_node(&id) {
                report.findings.push(Finding::new(
                    Info,
                    "structure",
                    format!("{id} is already on the site (node {}) - new items go into it", existing.nid),
                ));
                report.attach.insert(id.clone(), existing);
                continue;
            }
        }
        if title.is_empty() && kind == Kind::Component {
            let line = row.map(|r| table.rows[r].line);
            let mut f = Finding::new(
                Warning,
                "structure",
                format!("component {id} has no title (no row for it and no fileTitle) - it will be titled \"{id}\""),
            )
            .with_fix(Fix::SetTitle { id: id.clone(), title: id.clone() }, true);
            if let Some(l) = line {
                f = f.at(l, id.clone());
            }
            report.findings.push(f);
        }
    }

    let items: Vec<(String, Option<usize>, String)> = report
        .tree
        .of_kind(Kind::Item)
        .map(|n| (n.id.clone(), n.row, n.title.clone()))
        .collect();
    for (id, row, title) in items {
        let line = row.map(|r| table.rows[r].line).unwrap_or(0);
        // Access identifiers are unique: one already on the site (an earlier
        // batch or subset) is left out, never created twice.
        let existing = if s.site.is_some() && report.attach.keys().any(|r| id.starts_with(&format!("{r}_"))) { s.find_node(&id) } else { None };
        if let Some(node) = existing {
            report.findings.push(
                Finding::new(Info, "structure", format!("item is already on the site (node {}) - left out (identifiers are unique)", node.nid))
                    .at(line, id.clone()),
            );
            report.on_site_nids.insert(id.clone(), node.nid);
            report.on_site_items.insert(id);
            continue;
        }
        if title.is_empty() {
            report
                .findings
                .push(Finding::new(Error, "structure", "item has no title").at(line, id.clone()));
        }
    }
    existing_items(s, report);
    // How many are on the site, said once and plainly: they're left out.
    if !report.on_site_items.is_empty() {
        let total = report.tree.of_kind(Kind::Item).count();
        let n = report.on_site_items.len();
        let mut changes = Vec::new();
        if !report.missing_media.is_empty() {
            changes.push(format!("{} of them have no media (see files)", report.missing_media.len()));
        }
        if !report.update_columns.is_empty() {
            changes.push(format!("their fields {} get overwritten", report.update_columns.join(", ")));
        }
        if report.replace_media {
            changes.push("their media gets replaced".to_string());
        }
        report.findings.push(Finding::new(
            Warning,
            "structure",
            format!(
                "{n} of the {total} item(s) are ALREADY ON THE SITE (an earlier ingest) - they are skipped, never created again; {} will be created{}",
                total.saturating_sub(n),
                if changes.is_empty() { " (u: update their fields or media instead)".to_string() } else { format!(" ({})", changes.join("; ")) }
            ),
        ));
    }
    // Nothing to do: every item picked is on the site already.
    let new_items = report.tree.of_kind(Kind::Item).filter(|n| !report.on_site_items.contains(&n.id)).count();
    let other_work = !report.missing_media.is_empty() || !report.update_columns.is_empty() || report.replace_media;
    if new_items == 0 && !report.on_site_items.is_empty() && !other_work {
        report.findings.push(Finding::new(
            Error,
            "structure",
            format!(
                "nothing new to ingest - all {} item(s){} are already on the site (to change them, update their fields or media: u on the screen, --update / --replace-media otherwise)",
                report.on_site_items.len(),
                table.subset.as_ref().map(|s| format!(" in {s}")).unwrap_or_default()
            ),
        ));
    }
    for i in report.tree.extra_file_rows.clone() {
        let row = &table.rows[i];
        let id = report.tree.id_column.as_deref().map(|c| table.get(row, c)).unwrap_or("");
        report.findings.push(
            Finding::new(Info, "structure", "repeated identifier - this row's file is another part of the same item")
                .at(row.line, id),
        );
    }
}

/// "row 12 (2024_19_1_001), row 14 (...)" - every one, so the screen shows
/// exactly which. Line 0 = not a row (a file name on its own).
fn row_list(items: &[(usize, String)]) -> String {
    const MAX: usize = 60;
    let mut v: Vec<String> = items
        .iter()
        .take(MAX)
        .map(|(l, what)| if *l == 0 { what.clone() } else { format!("row {l} ({what})") })
        .collect();
    if items.len() > MAX {
        v.push(format!("and {} more", items.len() - MAX));
    }
    v.join(", ")
}

/// Names that look like derivatives Islandora makes itself.
fn looks_like_derivative(name: &str) -> bool {
    let n = name.to_lowercase();
    ["_tn.", "-tn.", "thumbnail", "_service.", "servicefile", ".hocr", "_ocr.", "fits.xml"]
        .iter()
        .any(|m| n.contains(m))
}

pub fn files(s: &mut Session, table: &Table, report: &mut Report) {
    if !s.files.exists && report.tree.of_kind(Kind::Item).any(|n| !n.files.is_empty()) {
        report.findings.push(Finding::new(
            Error,
            "files",
            format!(
                "the access folder {} doesn't exist - stage the files there, or pick the folder (f on the screen, --access-dir otherwise)",
                s.files.root.display()
            ),
        ));
        return;
    }
    let mut out = Vec::new();
    let line_of = |n: &crate::tree::Node| n.row.map(|r| table.rows[r].line).unwrap_or(0);

    // Item rows with no file at all.
    let bare: Vec<(usize, String)> = report
        .tree
        .of_kind(Kind::Item)
        .filter(|n| n.files.is_empty() && !report.on_site_items.contains(&n.id))
        .map(|n| (line_of(n), n.id.clone()))
        .collect();
    if !bare.is_empty() {
        let where_ = if s.files.exists {
            format!("in {}", s.files.root.display())
        } else {
            format!("- the access folder {} doesn't exist", s.files.root.display())
        };
        out.push(
            Finding::new(
                Warning,
                "files",
                format!(
                    "{} row(s) have no file {where_} (looked up by the `file` column, or <identifier>.<ext>): {}. \
                     Leave them out (y - listed in {} in the bundle to sort out later), or ingest them without media \
                     (n - model {}).",
                    bare.len(),
                    row_list(&bare),
                    Gap::NoFile.csv(),
                    s.cfg.sacda.ingest.no_file_model,
                ),
            )
            .with_fix(Fix::FileGap(Gap::NoFile), false),
        );
    }

    // Rows that name a file the folder doesn't have.
    let missing: Vec<(usize, String)> = report
        .tree
        .of_kind(Kind::Item)
        .filter(|n| !report.on_site_items.contains(&n.id))
        .flat_map(|n| n.files.iter().filter(|f| f.path.is_none()).map(move |f| (table.rows[f.row].line, format!("{} wants '{}'", n.id, f.wanted))))
        .collect();
    if s.files.exists && !missing.is_empty() {
        out.push(
            Finding::new(
                Warning,
                "files",
                format!(
                    "{} row(s) name a file that isn't in {}: {}. Leave those rows out (y - listed in {} in the bundle), \
                     or ingest them without the missing file (n).",
                    missing.len(),
                    s.files.root.display(),
                    row_list(&missing),
                    Gap::MissingFile.csv(),
                ),
            )
            .with_fix(Fix::FileGap(Gap::MissingFile), false),
        );
    }

    // Files no row uses. Not for part of a sheet: the rest of the sheet's
    // files are in the folder too.
    if s.files.exists && table.subset.is_some() {
        out.push(Finding::new(
            Info,
            "files",
            "only part of the sheet is used, so files no row uses aren't looked for".to_string(),
        ));
    } else if s.files.exists {
        let used: std::collections::HashSet<&std::path::Path> = report
            .tree
            .of_kind(Kind::Item)
            .flat_map(|n| n.files.iter().filter_map(|f| f.path.as_deref()))
            .collect();
        let unmatched: Vec<std::path::PathBuf> =
            s.files.all().into_iter().filter(|p| !used.contains(p.as_path()) && !p.file_name().is_some_and(|n| looks_like_derivative(&n.to_string_lossy()))).collect();
        if !unmatched.is_empty() {
            // They can be items of their own when each is named after an
            // identifier whose parent the sheet or the site already has.
            let stubs: Vec<(String, String)> = unmatched
                .iter()
                .filter_map(|p| {
                    let id = p.file_stem()?.to_string_lossy().to_string();
                    let parent = parent_of(&id)?;
                    let known = report.tree.nodes.get(&parent).is_some_and(|n| n.kind != Kind::Item) || report.attach.contains_key(&parent);
                    (valid_identifier(&id) && known && !report.tree.nodes.contains_key(&id)).then_some((id, parent))
                })
                .collect();
            let can_add = stubs.len() == unmatched.len();
            let root = dunce::canonicalize(&s.files.root).unwrap_or(s.files.root.clone());
            let names: Vec<(usize, String)> = unmatched
                .iter()
                .map(|p| (0, p.strip_prefix(&root).unwrap_or(p).to_string_lossy().to_string()))
                .collect();
            let mut f = Finding::new(
                Warning,
                "files",
                format!(
                    "{} file(s) in the folder aren't used by any row: {}. {}",
                    unmatched.len(),
                    row_list(&names),
                    if can_add {
                        format!(
                            "Leave them out (y - listed in {}), or add each as an item titled by its identifier (n).",
                            Gap::Unmatched.csv()
                        )
                    } else {
                        format!("They're left out and listed in {} in the bundle.", Gap::Unmatched.csv())
                    }
                ),
            );
            if can_add {
                f = f.with_fix(Fix::FileGap(Gap::Unmatched), false);
                report.stub_items = stubs;
            }
            out.push(f);
            report.unmatched_files = unmatched;
        }
    }

    for node in report.tree.of_kind(Kind::Item).filter(|n| !report.on_site_items.contains(&n.id)) {
        for f in &node.files {
            let line = table.rows[f.row].line;
            if f.path.is_none() {
                if !s.files.exists {
                    out.push(
                        Finding::new(Error, "files", format!("file '{}' isn't in the access folder", f.wanted))
                            .at(line, node.id.clone()),
                    );
                }
                continue;
            }
            let limit = s
                .cfg
                .sacda
                .sites
                .get(&s.site_name)
                .and_then(|x| x.max_upload_mb)
                .unwrap_or(s.cfg.sacda.ingest.max_upload_mb);
            if limit > 0 {
                if let Some(size) = f.path.as_ref().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()) {
                    if size > limit * 1_000_000 {
                        out.push(
                            Finding::new(
                                Error,
                                "files",
                                format!(
                                    "'{}' is {} MB - {} only takes uploads up to {limit} MB (it answers 413). Upload a smaller access copy (e.g. a compressed TIFF or a JPEG 2000)",
                                    f.wanted,
                                    size / 1_000_000,
                                    s.site_name
                                ),
                            )
                            .at(line, node.id.clone()),
                        );
                    }
                }
            }
            if f.extension.is_empty() {
                out.push(
                    Finding::new(Error, "files", format!("file '{}' has no extension and no file_extension", f.wanted))
                        .at(line, node.id.clone()),
                );
            } else if media_for_extension(&s.cfg, &f.extension).is_none() {
                let all: Vec<&str> = s
                    .cfg
                    .schema
                    .media_types
                    .values()
                    .flat_map(|m| m.extensions.iter().map(String::as_str))
                    .collect();
                let hint = suggest::closest(&f.extension, all.iter().copied())
                    .map(|e| format!(" (did you mean .{e}?)"))
                    .unwrap_or_else(|| " - convert it (e.g. to tif, jpg, pdf, mp3 or mp4) first".into());
                out.push(
                    Finding::new(Error, "files", format!("the site doesn't accept .{} files{hint}", f.extension))
                        .at(line, node.id.clone()),
                );
            }
            if looks_like_derivative(&f.wanted) {
                out.push(
                    Finding::new(
                        Warning,
                        "files",
                        format!("'{}' looks like a derivative (thumbnail/service/OCR) - the site makes those itself", f.wanted),
                    )
                    .at(line, node.id.clone()),
                );
            }
        }
    }
    report.findings.extend(out);
}

/// List fields (field_ocr: always / never) take only their allowed values.
/// A difference in case or spacing is fixed; anything else is an error.
pub fn lists(s: &mut Session, table: &Table, report: &mut Report) {
    let id_col = report.tree.id_column.clone().unwrap_or_default();
    let subdelim = s.cfg.sacda.ingest.subdelimiter.clone();
    for col in &table.headers {
        let Some(def) = ["islandora_object", "archival_component"]
            .iter()
            .find_map(|b| s.cfg.schema.fields(b).get(col.as_str()).filter(|f| !f.allowed_values.is_empty()))
        else {
            continue;
        };
        for (i, row) in table.rows.iter().enumerate() {
            let cell = table.get(row, col);
            if cell.is_empty() {
                continue;
            }
            let id = table.get(row, &id_col).to_string();
            let mut fixed = Vec::new();
            let mut bad = Vec::new();
            for v in cell.split(subdelim.as_str()).map(str::trim) {
                match def.allowed_values.iter().find(|a| a.eq_ignore_ascii_case(v)) {
                    Some(a) => fixed.push(a.clone()),
                    None => bad.push(v.to_string()),
                }
            }
            if !bad.is_empty() {
                report.findings.push(
                    Finding::new(
                        Error,
                        "columns",
                        format!(
                            "{col}: \"{}\" isn't one of {} ({})",
                            bad.join("\", \""),
                            def.label,
                            def.allowed_values.join(" / ")
                        ),
                    )
                    .at(row.line, id),
                );
            } else {
                let value = fixed.join(&subdelim);
                if value != cell {
                    report.findings.push(
                        Finding::new(Info, "columns", format!("{col}: \"{cell}\" -> \"{value}\""))
                            .at(row.line, id)
                            .with_fix(Fix::SetCell { row: i, column: col.clone(), value }, true),
                    );
                }
            }
        }
    }
}

pub fn dates(s: &mut Session, table: &Table, report: &mut Report) {
    let edtf_cols: Vec<String> = table
        .headers
        .iter()
        .filter(|h| {
            ["islandora_object", "archival_component"]
                .iter()
                .any(|b| s.cfg.schema.fields(b).get(h.as_str()).is_some_and(|f| f.kind == "edtf"))
        })
        .cloned()
        .collect();
    let id_col = report.tree.id_column.clone().unwrap_or_default();
    let subdelim = s.cfg.sacda.ingest.subdelimiter.clone();
    for col in &edtf_cols {
        for (i, row) in table.rows.iter().enumerate() {
            let v = table.get(row, col);
            if v.is_empty() {
                continue;
            }
            let parts: Vec<&str> = v.split(subdelim.as_str()).map(str::trim).collect();
            if parts.iter().all(|p| edtf::is_valid(p)) {
                continue;
            }
            let fixed: Option<Vec<String>> = parts
                .iter()
                .map(|p| if edtf::is_valid(p) { Some(p.to_string()) } else { edtf::normalize(p) })
                .collect();
            let id = table.get(row, &id_col);
            match fixed {
                Some(f) => {
                    let new = f.into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(&subdelim);
                    report.findings.push(
                        Finding::new(Warning, "dates", format!("{col} '{v}' isn't EDTF - using '{new}'"))
                            .at(row.line, id)
                            .with_fix(Fix::SetCell { row: i, column: col.clone(), value: new }, true),
                    );
                }
                None => report.findings.push(
                    Finding::new(
                        Error,
                        "dates",
                        format!("{col} '{v}' isn't an EDTF date (e.g. 1978, 1978-05, 1978-05-17, 1975/1982, 197X, 1978~)"),
                    )
                    .at(row.line, id),
                ),
            }
        }
    }
}

/// Items already on the site: which have lost their media (or never got
/// it) while their file is here, and what the chosen update will do.
fn existing_items(s: &mut Session, report: &mut Report) {
    report.update_columns = s.opts.update_columns.clone();
    report.replace_media = s.opts.replace_media;
    let n = report.on_site_items.len();
    if n == 0 {
        return;
    }
    let nid_of = |i: &crate::tree::Node| report.on_site_nids.get(&i.id).cloned();
    let on_site: Vec<&crate::tree::Node> = report.tree.of_kind(Kind::Item).filter(|i| report.on_site_items.contains(&i.id)).collect();
    // One file, and it's here: the only case a file can be added without guessing.
    let with_file: Vec<(String, String)> = on_site
        .iter()
        .filter(|i| i.files.len() == 1 && i.files[0].path.is_some())
        .filter_map(|i| Some((i.id.clone(), nid_of(i)?)))
        .collect();
    let several = on_site.iter().filter(|i| i.files.len() > 1).count();
    let all_nids: Vec<String> = on_site.iter().filter_map(|i| nid_of(i)).collect();
    if !with_file.is_empty() {
        let media = s.media_of(&with_file.iter().map(|(_, nid)| nid.clone()).collect::<Vec<_>>());
        let failed = with_file.iter().filter(|(_, nid)| media.get(nid).is_some_and(Option::is_none)).count();
        if failed > 0 {
            report.findings.push(Finding::new(
                Warning,
                "files",
                format!("couldn't look up the media of {failed} item(s) already on the site - r reads the site again"),
            ));
        }
        if report.replace_media {
            report.old_media = with_file.iter().filter_map(|(_, nid)| Some((nid.clone(), media.get(nid)?.clone()?))).collect();
        } else {
            let mut missing: Vec<String> = with_file
                .iter()
                .filter(|(_, nid)| media.get(nid).is_some_and(|m| m.as_ref().is_some_and(Vec::is_empty)))
                .map(|(id, _)| id.clone())
                .collect();
            missing.sort();
            if !missing.is_empty() {
                let shown: Vec<&str> = missing.iter().take(5).map(String::as_str).collect();
                let more = if missing.len() > 5 { format!(", +{} more", missing.len() - 5) } else { String::new() };
                report.findings.push(
                    Finding::new(
                        Warning,
                        "files",
                        format!(
                            "{} of the {} item(s) already on the site have no media at all, and their file is in the files folder ({}{more}) - upload it to them? (items that have media are left alone)",
                            missing.len(),
                            n,
                            shown.join(", ")
                        ),
                    )
                    .with_fix(Fix::AddMedia, false),
                );
                report.missing_media = missing;
            }
        }
    }
    if several > 0 && (report.replace_media || !report.missing_media.is_empty()) {
        report.findings.push(Finding::new(
            Info,
            "files",
            format!("{several} item(s) already on the site have several files (compound) - their media is left as it is"),
        ));
    }
    if !report.update_columns.is_empty() {
        // The values being overwritten, saved first: an update has no undo.
        let now = s.node_values(&all_nids);
        let failed = all_nids.iter().filter(|nid| now.get(*nid).is_none_or(Option::is_none)).count();
        if failed > 0 {
            report.findings.push(Finding::new(
                Error,
                "structure",
                format!("couldn't read the current values of {failed} item(s) being updated (they're saved before an update) - r reads the site again"),
            ));
        }
        report.backup = all_nids
            .iter()
            .filter_map(|nid| {
                let v = now.get(nid)?.as_ref()?;
                Some((nid.clone(), report.update_columns.iter().map(|c| (c.clone(), workbench_cell(v.get(c), &s.cfg.sacda.ingest.subdelimiter))).collect()))
            })
            .collect();
    }
    let mut what = Vec::new();
    if !report.update_columns.is_empty() {
        what.push(format!(
            "their {} overwritten from the sheet (the current values are saved to g/logs/organise/<bundle>-update-backup-<time>.csv; an update can't be rolled back)",
            report.update_columns.join(", ")
        ));
    }
    if report.replace_media {
        what.push(format!(
            "the media of the {} with their one file here replaced (the new file goes in first; the old media and its derivatives are deleted only if every upload worked)",
            report.old_media.len()
        ));
    }
    report.findings.push(Finding::new(
        if what.is_empty() { Info } else { Warning },
        "structure",
        if what.is_empty() {
            format!("{n} item(s) are already on the site and left out - to change them instead, choose what to update (u on the screen, --update / --replace-media otherwise)")
        } else {
            format!("{n} item(s) already on the site: {}", what.join("; "))
        },
    ));
}

/// A field from Drupal's REST JSON as a Workbench CSV cell, so a backup can be
/// fed back to an update: each value's `value` (or `target_id` for a
/// reference; `rel_type:target_id` for a typed relation), joined by the
/// subdelimiter.
fn workbench_cell(field: Option<&serde_json::Value>, subdelim: &str) -> String {
    let Some(list) = field.and_then(|f| f.as_array()) else { return String::new() };
    let text = |v: &serde_json::Value| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
    list.iter()
        .filter_map(|item| {
            if let Some(v) = item.get("value").filter(|v| !v.is_null()) {
                return Some(text(v));
            }
            let id = text(item.get("target_id")?);
            Some(match item.get("rel_type").and_then(|r| r.as_str()) {
                Some(rel) => format!("{rel}:{id}"),
                None => id,
            })
        })
        .collect::<Vec<_>>()
        .join(subdelim)
}

#[cfg(test)]
mod backup_tests {
    #[test]
    fn rest_values_become_workbench_cells() {
        let v: serde_json::Value = serde_json::json!({
            "title": [{"value": "Wedding photograph"}],
            "field_subject": [{"target_id": 12, "target_type": "taxonomy_term"}, {"target_id": 40}],
            "field_linked_agent": [{"target_id": 7, "rel_type": "relators:cre"}],
            "field_empty": []
        });
        assert_eq!(super::workbench_cell(v.get("title"), "|"), "Wedding photograph");
        assert_eq!(super::workbench_cell(v.get("field_subject"), "|"), "12|40");
        assert_eq!(super::workbench_cell(v.get("field_linked_agent"), "|"), "relators:cre:7");
        assert_eq!(super::workbench_cell(v.get("field_empty"), "|"), "");
        assert_eq!(super::workbench_cell(None, "|"), "");
    }
}
