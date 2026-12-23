//! Runs a bundle's steps through Islandora Workbench. New-term jobs are checked
//! and run first, because the component and item checks look those terms up;
//! then every other step is checked, then run. A failed check stops what comes
//! after it, but terms created before it stay on the site (their rollback
//! files are in g/rollback/).

use super::bundle::{Manifest, Step};
use super::config::Config;
use anyhow::{bail, Context, Result};
use std::path::Path;
use std::process::{Command, Stdio};

/// What a run reports as it goes, so a screen can show progress. Plain
/// `run_bundle` just prints the lines.
pub enum Event<'a> {
    /// A Workbench run starts: what it is, which step of how many, and how
    /// many records it should get through (0 = not known, e.g. a check).
    Stage { label: &'a str, index: usize, of: usize, total: usize, checking: bool },
    /// A line of output (organise's or Workbench's).
    Line(&'a str),
    /// Workbench finished one record: created, skipped as already there, or failed.
    Record,
    /// What a Workbench job created, for a rollback (sent also when it stopped partway).
    Created(&'a crate::rollback::Created),
    /// Workbench waited this many seconds because the site answered slowly
    /// (its `adaptive_pause`). It says so only in its log, read as it runs.
    Paused { seconds: u64 },
    /// A run's file checksums were saved: how many matched Drupal's, how many didn't.
    Checksums { matched: usize, mismatched: usize, algorithm: &'a str, file: &'a Path },
    /// Nothing is ingested yet, and these files can't get past the site's
    /// firewall. Set `skip` to leave their items out and go on; left as it is,
    /// the run stops.
    CantUpload { files: &'a [crate::waf::CantUpload], skip: &'a std::cell::Cell<bool> },
    /// Items were taken out because of such files.
    LeftOut(&'a crate::waf::LeftOut),
}

/// The firewall check's `Stage` label. It sends nothing Drupal keeps.
pub const FIREWALL_STEP: &str = "firewall check";

/// Replace a bundle CSV in one go: a stop halfway never leaves half a file.
pub(crate) fn replace_csv(p: &Path, h: &csv::StringRecord, rows: &[&csv::StringRecord]) -> Result<()> {
    let tmp = p.with_extension("csv.organise-tmp");
    let mut w = csv::Writer::from_path(&tmp)?;
    w.write_record(h)?;
    for r in rows {
        w.write_record(*r)?;
    }
    w.flush()?;
    drop(w);
    std::fs::rename(&tmp, p)?;
    Ok(())
}

/// The identifiers a bundle's create jobs would make (components and items,
/// compound parts included): field_identifier, or the row's id where that's
/// blank. Fails if a create job's config, CSV or id column can't be read - the
/// duplicate check must never pass by seeing nothing.
pub fn identifiers_to_create(dir: &Path, m: &Manifest) -> Result<Vec<String>> {
    use crate::rollback::yaml_value;
    let mut out = Vec::new();
    for step in &m.steps {
        for config in std::iter::once(step.config.clone()).chain(step.covers.iter().map(|c| format!("{c}.config.yml"))) {
            let text = std::fs::read_to_string(dir.join(&config)).with_context(|| format!("can't read {config} in the bundle"))?;
            if yaml_value(&text, "task").as_deref() != Some("create") {
                continue;
            }
            let input = yaml_value(&text, "input_csv").with_context(|| format!("{config} names no input_csv"))?;
            let id_field = yaml_value(&text, "id_field").unwrap_or_else(|| "id".into());
            let mut r = csv::ReaderBuilder::new()
                .flexible(true)
                .from_path(dir.join(&input))
                .with_context(|| format!("can't read {input} in the bundle"))?;
            let h: Vec<String> = r.headers()?.iter().map(|c| c.trim_start_matches('\u{feff}').trim().to_string()).collect();
            let ident = h.iter().position(|c| c == "field_identifier");
            let id = h.iter().position(|c| *c == id_field);
            if ident.is_none() && id.is_none() {
                bail!("{input} has neither field_identifier nor {id_field} - can't check it for duplicates");
            }
            for rec in r.records() {
                let rec = rec.with_context(|| format!("a row of {input} can't be read"))?;
                let get = |c: Option<usize>| c.and_then(|c| rec.get(c)).map(str::trim).filter(|v| !v.is_empty());
                if let Some(v) = get(ident).or_else(|| get(id)) {
                    out.push(v.to_string());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// Stop before anything is created if the site already has a node with any
/// identifier the bundle would create - running an old bundle again, or a
/// check that missed them, would otherwise make duplicates. Fails closed: if
/// the site can't be read, nothing runs.
fn guard_duplicates(cfg: &Config, dir: &Path, m: &Manifest, ev: &mut dyn FnMut(Event)) -> Result<()> {
    let ids = identifiers_to_create(dir, m)?;
    if ids.is_empty() {
        return Ok(());
    }
    ev(Event::Line(&format!("Checking that none of the {} new collection(s)/series/item(s) is on {} already ...", ids.len(), m.site)));
    let site = crate::site::Site::new(cfg, Some(&m.site))?;
    if !site.has_login() {
        bail!("no login for {} ({}) - organise can't see every node on the site, so it can't make sure this bundle adds no duplicates. Nothing was ingested", m.site, site.cfg.credentials);
    }
    let mut roots: Vec<String> = ids.iter().map(|i| i.split('_').take(crate::tree::COLLECTION_SEGMENTS).collect::<Vec<_>>().join("_")).collect();
    roots.sort();
    roots.dedup();
    let mut on_site: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for root in &roots {
        if crate::progress::cancelled_here() {
            bail!("stopped before the ingest started");
        }
        let found = site.nodes_under(root).with_context(|| {
            format!("couldn't read what's on {} under {root}, so this bundle can't be checked for duplicates - nothing was ingested; try again", m.site)
        })?;
        // Drupal compares identifiers without case: so does this.
        on_site.extend(found.into_iter().map(|(id, n)| (id.to_lowercase(), n.nid)));
    }
    let dupes: Vec<String> = ids.iter().filter_map(|i| on_site.get(&i.to_lowercase()).map(|nid| format!("{i} (node {nid})"))).collect();
    if !dupes.is_empty() {
        let shown: Vec<&str> = dupes.iter().take(8).map(String::as_str).collect();
        bail!(
            "STOPPED - nothing was ingested: {} of the {} collection(s)/series/item(s) this bundle would create are already on {} ({}{}). Running it would make duplicates. This bundle is out of date (it was written before an earlier ingest). Check the sheet again instead (also after an ingest that stopped partway): organise leaves out what's on the site, and offers to upload files to items that have none. For media that failed in an earlier run: organise repair-media \"{}\"",
            dupes.len(),
            ids.len(),
            m.site,
            shown.join(", "),
            if dupes.len() > shown.len() { format!(", +{} more", dupes.len() - shown.len()) } else { String::new() },
            dir.display()
        );
    }
    ev(Event::Line("  none of them is on the site yet"));
    Ok(())
}

/// Items an add-media step uploads to that have media by now (another run,
/// another machine) are taken out of its CSV, so no second copy is uploaded;
/// the rest go ahead. In a bundle that replaces media, the media it deletes
/// (delete-old-media.csv) are expected: only media other than those count,
/// and a node left out keeps its old media too (nothing is deleted for an
/// item that gets no new file). Fails closed: a node whose media can't be
/// read stops the run. Returns the steps left with nothing to do.
fn guard_media(cfg: &Config, dir: &Path, m: &Manifest, steps: &[&Step], ev: &mut dyn FnMut(Event)) -> Result<Vec<String>> {
    use std::collections::{BTreeMap, HashSet};
    let mut per_step: Vec<(String, csv::StringRecord, Vec<csv::StringRecord>, usize)> = Vec::new();
    for s in steps.iter().filter(|s| s.name.starts_with("add-media-")) {
        let p = dir.join(format!("{}.csv", s.name));
        let mut r = csv::ReaderBuilder::new().flexible(true).from_path(&p).with_context(|| format!("can't read {}", p.display()))?;
        let h = r.headers()?.clone();
        let col = h.iter().position(|c| c.trim_start_matches('\u{feff}') == "node_id").with_context(|| format!("{} has no node_id column", p.display()))?;
        let rows: Vec<csv::StringRecord> = r.records().collect::<std::result::Result<_, _>>()?;
        per_step.push((s.name.clone(), h, rows, col));
    }
    let deletes = steps.iter().any(|s| s.name == crate::bundle::DELETE_OLD_MEDIA);
    let delete_csv = dir.join(format!("{}.csv", crate::bundle::DELETE_OLD_MEDIA));
    let replacing: Vec<String> = if deletes {
        let mut r = csv::ReaderBuilder::new().flexible(true).from_path(&delete_csv).with_context(|| format!("can't read {}", delete_csv.display()))?;
        let col = r.headers()?.iter().position(|c| c.trim_start_matches('\u{feff}') == "media_id").with_context(|| format!("{} has no media_id column", delete_csv.display()))?;
        let mut v = Vec::new();
        for rec in r.records() {
            let rec = rec?;
            if let Some(x) = rec.get(col).map(str::trim).filter(|x| !x.is_empty()) {
                v.push(x.to_string());
            }
        }
        v
    } else {
        Vec::new()
    };
    let replacing_set: HashSet<&str> = replacing.iter().map(String::as_str).collect();
    let mut nids: Vec<String> = per_step.iter().flat_map(|(_, _, rows, col)| rows.iter().filter_map(|r| r.get(*col).map(|v| v.trim().to_string()))).filter(|v| !v.is_empty()).collect();
    nids.sort();
    nids.dedup();
    // Emptied by an earlier run of this bundle: Workbench has nothing to do there.
    let mut empty: Vec<String> = per_step.iter().filter(|(_, _, rows, _)| rows.is_empty()).map(|(name, ..)| name.clone()).collect();
    if deletes && replacing.is_empty() {
        empty.push(crate::bundle::DELETE_OLD_MEDIA.to_string());
    }
    if nids.is_empty() {
        return Ok(empty);
    }
    ev(Event::Line(&format!(
        "Checking that the {} item(s) getting a file have no media {}...",
        nids.len(),
        if deletes { "other than the media this bundle replaces " } else { "" }
    )));
    let site = crate::site::Site::new(cfg, Some(&m.site))?;
    // node -> its media that this bundle doesn't replace
    let mut has: BTreeMap<String, usize> = Default::default();
    // media of a left-out node that would otherwise be deleted
    let mut keep_old: HashSet<String> = HashSet::new();
    for nid in &nids {
        if crate::progress::cancelled_here() {
            bail!("stopped before the ingest started");
        }
        let media = site
            .media_ids(nid)
            .with_context(|| format!("couldn't read the media of node {nid}, so organise can't make sure it doesn't upload a second copy - nothing was ingested; try again"))?;
        let other = media.iter().filter(|x| !replacing_set.contains(x.as_str())).count();
        if other > 0 {
            has.insert(nid.clone(), other);
            keep_old.extend(media.into_iter().filter(|x| replacing_set.contains(x.as_str())));
        }
    }
    if has.is_empty() {
        ev(Event::Line(if deletes { "  none of them has other media" } else { "  none of them has media yet" }));
        return Ok(empty);
    }
    let shown: Vec<String> = has.iter().take(8).map(|(n, k)| format!("node {n} ({k} media)")).collect();
    ev(Event::Line(&format!(
        "  {} of them have {}media now - left out, so no second copy is uploaded: {}{}",
        has.len(),
        if deletes { "other " } else { "" },
        shown.join(", "),
        if has.len() > shown.len() { format!(", +{} more", has.len() - shown.len()) } else { String::new() }
    )));
    for (name, h, rows, col) in per_step {
        let keep: Vec<&csv::StringRecord> = rows.iter().filter(|r| !r.get(col).is_some_and(|v| has.contains_key(v.trim()))).collect();
        if keep.len() == rows.len() {
            continue;
        }
        replace_csv(&dir.join(format!("{name}.csv")), &h, &keep)?;
        if keep.is_empty() {
            empty.push(name);
        }
    }
    if !keep_old.is_empty() {
        let left: Vec<csv::StringRecord> = replacing.iter().filter(|x| !keep_old.contains(*x)).map(|x| csv::StringRecord::from(vec![x.as_str()])).collect();
        let refs: Vec<&csv::StringRecord> = left.iter().collect();
        replace_csv(&delete_csv, &csv::StringRecord::from(vec!["media_id"]), &refs)?;
        ev(Event::Line(&format!("  their old media ({}) is kept: nothing is deleted for an item that gets no new file", keep_old.len())));
        if left.is_empty() {
            empty.push(crate::bundle::DELETE_OLD_MEDIA.to_string());
        }
    }
    Ok(empty)
}

/// `--no-firewall-check`: skip the JPEG firewall check for this run.
pub static SKIP_FIREWALL_CHECK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `--skip-blocked`: leave out items whose file can't get past the firewall, without asking.
pub static SKIP_BLOCKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Lines Workbench prints once per record.
fn is_record(line: &str) -> bool {
    let t = line.trim_start().trim_start_matches(['+', '-', ' ']);
    let t = t.strip_prefix("Error: ").unwrap_or(t);
    (t.starts_with("Node for ") && (t.contains(" created at ") || t.contains(" not created")))
        || (t.starts_with("Term \"") && (t.ends_with(" created.") || t.contains(" not created") || t.contains(" already exists")))
        || t.contains("skipping it.")
        // update, add_media, delete_media_by_node
        || (t.starts_with("Node ") && t.contains("/node/") && (t.contains(" updated") || t.contains(" not updated")))
        || (t.starts_with("Media for \"") && t.contains(" created and added to "))
        || (t.starts_with("Media for ") && t.contains(" not created"))
        || (t.starts_with("Media ") && t.contains("/media/") && t.contains(" deleted."))
}

/// Rows a step's CSVs hold (its own, plus those of the tasks it covers).
fn rows_in(dir: &Path, step: &Step) -> usize {
    let csv_of = |config: &str| -> Option<String> {
        let text = std::fs::read_to_string(dir.join(config)).ok()?;
        text.lines().find_map(|l| l.strip_prefix("input_csv:")).map(|v| v.trim().trim_matches('"').to_string())
    };
    let count = |csv: String| -> usize {
        csv::Reader::from_path(dir.join(csv)).map(|mut r| r.records().count()).unwrap_or(0)
    };
    let mut n = csv_of(&step.config).map(count).unwrap_or(0);
    for c in &step.covers {
        n += csv_of(&format!("{c}.config.yml")).map(count).unwrap_or(0);
    }
    n
}

/// `uv run --project <workbench> python workbench --config <cfg> [--check]`,
/// from the workbench folder, handing each line of its output (stdout and
/// stderr, in the order they land) to `line`. Returns whether it exited 0.
/// If the job this thread works for is cancelled (the ingest screen's stop),
/// Workbench is killed and this returns an error.
/// What a Workbench run gives back as it goes.
enum Out {
    Line(String),
    Paused(u64),
}

/// "HTTP requests paused for 3 seconds because ..." in a Workbench log.
fn pause_secs(line: &str) -> Option<u64> {
    const AT: &str = "HTTP requests paused for ";
    line[line.find(AT)? + AT.len()..].split_whitespace().next()?.parse().ok()
}

/// Follows Workbench logs from where they were when the run started, for
/// what it writes only there (its adaptive pauses).
struct LogTail {
    files: Vec<(std::path::PathBuf, u64)>,
    last: std::time::Instant,
}

impl LogTail {
    fn new(files: &[(std::path::PathBuf, u64)]) -> Self {
        Self { files: files.to_vec(), last: std::time::Instant::now() }
    }

    /// Pauses logged since the last look (at most every half second unless `now`).
    fn poll(&mut self, now: bool) -> Vec<u64> {
        use std::io::{Read, Seek, SeekFrom};
        if !now && self.last.elapsed() < std::time::Duration::from_millis(500) {
            return vec![];
        }
        self.last = std::time::Instant::now();
        let mut out = Vec::new();
        for (path, pos) in &mut self.files {
            let Ok(mut f) = std::fs::File::open(&*path) else { continue };
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            if len < *pos {
                *pos = 0; // started again
            }
            if len == *pos || f.seek(SeekFrom::Start(*pos)).is_err() {
                continue;
            }
            let mut buf = Vec::new();
            if f.take(len - *pos).read_to_end(&mut buf).is_err() {
                continue;
            }
            // Whole lines only: the rest is read next time.
            let end = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
            *pos += end as u64;
            out.extend(String::from_utf8_lossy(&buf[..end]).lines().filter_map(pause_secs));
        }
        out
    }
}

/// Run Workbench on `config`, passing on its output line by line and the
/// pauses in `watch` (its log files, from these offsets).
fn spawn_workbench(cfg: &Config, config: &Path, check: bool, watch: &[(std::path::PathBuf, u64)], out: &mut dyn FnMut(Out)) -> Result<bool> {
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc::RecvTimeoutError;
    let root = cfg.workbench_root();
    if !root.join("workbench").is_file() {
        bail!("no Islandora Workbench at {} (expected the `workbench` script there)", root.display());
    }
    let mut cmd = Command::new("uv");
    cmd.arg("run").arg("--project").arg(&root).arg("python").arg("workbench").arg("--config").arg(config);
    if check {
        cmd.arg("--check");
    }
    // Under a screen that can stop it, Workbench gets a process group of its
    // own, so stopping reaches Python under `uv` too. Not in plain mode:
    // there Ctrl-C must still reach it with the terminal's own group.
    #[cfg(unix)]
    if crate::progress::has_job() {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .current_dir(&root)
        // Piped, Python holds output back in big blocks: no live progress.
        .env("PYTHONUNBUFFERED", "1")
        // Piped on Windows, Python writes the ANSI code page; ask for UTF-8.
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        // Nothing to type into: a Workbench prompt gets end-of-input and says
        // so, instead of waiting unseen under the ingest screen.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // Piped too: Python's tracebacks and warnings would otherwise print
        // over the screen and be missing from the error count.
        .stderr(Stdio::piped())
        .spawn()
        .context("couldn't start `uv` - is it installed? (run `organise doctor`)")?;
    // Both pipes are read to the end on their own threads, whatever the
    // bytes are: one left unread fills up, Workbench blocks writing to it, and
    // `wait` below never returns.
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let pump = |pipe: Box<dyn std::io::Read + Send>, tx: std::sync::mpsc::Sender<String>| {
        std::thread::spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
                let line = String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']).to_string();
                if tx.send(line).is_err() {
                    break;
                }
            }
        })
    };
    let mut pumps = Vec::new();
    if let Some(out) = child.stdout.take() {
        pumps.push(pump(Box::new(out), tx.clone()));
    }
    if let Some(err) = child.stderr.take() {
        pumps.push(pump(Box::new(err), tx.clone()));
    }
    drop(tx);
    let mut tail = LogTail::new(watch);
    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(200)) {
            Ok(l) => out(Out::Line(l)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        for s in tail.poll(false) {
            out(Out::Paused(s));
        }
        if crate::progress::cancelled_here() {
            kill_tree(&mut child);
            bail!("Workbench was stopped partway through; what it had already created stays on the site (rollback files are in g/rollback/)");
        }
    }
    for p in pumps {
        let _ = p.join();
    }
    for s in tail.poll(true) {
        out(Out::Paused(s));
    }
    Ok(child.wait()?.success())
}

/// Stop `uv` and everything it started (Python running Workbench): killing
/// only `uv` would leave Workbench running on, still creating nodes.
fn kill_tree(child: &mut std::process::Child) {
    let pid = child.id().to_string();
    #[cfg(unix)]
    {
        // The group's id is uv's pid (process_group(0) above). A polite stop
        // first, so Python can finish writing its log line; then for good.
        let group = format!("-{pid}");
        let _ = Command::new("kill").args(["-TERM", "--", &group]).stderr(Stdio::null()).status();
        for _ in 0..30 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = Command::new("kill").args(["-KILL", "--", &group]).stderr(Stdio::null()).status();
    }
    #[cfg(windows)]
    {
        // /T: the whole tree under uv.
        let _ = Command::new("taskkill").args(["/PID", &pid, "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn is_error_line(line: &str) -> bool {
    let t = line.trim_start().trim_start_matches("- ");
    t.starts_with("ERROR") || t.starts_with("Error:") || t.contains("Traceback")
}

/// A Workbench run, streamed. Workbench exits 0 even when a node or media
/// fails, so its `ERROR` lines are counted and returned too.
fn workbench(cfg: &Config, config: &Path, watch: &[(std::path::PathBuf, u64)], ev: &mut dyn FnMut(Event)) -> Result<(bool, Vec<String>)> {
    let mut errors = Vec::new();
    let ok = spawn_workbench(cfg, config, false, watch, &mut |out| match out {
        Out::Line(line) => {
            ev(Event::Line(&line));
            if is_record(&line) {
                ev(Event::Record);
            }
            if is_error_line(&line) {
                errors.push(line);
            }
        }
        Out::Paused(seconds) => {
            ev(Event::Line(&format!("(Workbench paused {seconds}s: the site answered slowly - adaptive_pause)")));
            ev(Event::Paused { seconds });
        }
    })?;
    Ok((ok, errors))
}

/// What a step's Workbench run created: its terms (from the log) or its
/// nodes (from the rollback files Workbench wrote), per config.
fn created_by(step: &Step, configs: &[std::path::PathBuf], marks: &[(std::path::PathBuf, std::path::PathBuf, u64)], since: std::time::SystemTime) -> Vec<crate::rollback::Created> {
    use crate::rollback::{logged_terms, rollback_file, rollback_nodes, yaml_value, Created, Kind};
    if let Some(vocab) = step.name.strip_prefix("terms-") {
        let terms: Vec<_> = marks.iter().flat_map(|(_, log, from)| logged_terms(log, *from)).collect();
        return if terms.is_empty() { vec![] } else { vec![Created { kind: Kind::Terms(vocab.to_string()), rollback: None, entries: terms }] };
    }
    configs
        .iter()
        .filter_map(|c| {
            let text = std::fs::read_to_string(c).ok()?;
            let file = rollback_file(Path::new(&yaml_value(&text, "rollback_config_file_path")?), since)?;
            let entries = rollback_nodes(&file);
            let items = c.file_name().is_some_and(|n| n.to_string_lossy().starts_with("items"));
            (!entries.is_empty()).then_some(Created { kind: if items { Kind::Items } else { Kind::Components }, rollback: Some(file), entries })
        })
        .collect()
}

/// Undo what an ingest created: the chosen groups, items first, then
/// components, then terms. Nodes go through Workbench (their rollback config,
/// media and files included); terms through the site's REST API.
pub fn rollback(cfg: &Config, site: &str, bundle: &str, groups: &[crate::rollback::Created], ev: &mut dyn FnMut(Event)) -> Result<()> {
    use crate::rollback::Kind;
    let mut groups: Vec<&crate::rollback::Created> = groups.iter().collect();
    groups.sort_by_key(|g| g.kind.order());
    let of = groups.len();
    let log = cfg.g_root.join("logs/organise").join(format!("{bundle}-rollback.log"));
    let mut left_alone = 0;
    for (i, g) in groups.iter().enumerate() {
        // Per group: a failure stops the groups after it, which depend on this one.
        let mut failed = 0;
        let label = format!("roll back {}", match &g.kind {
            Kind::Items => "items".to_string(),
            Kind::Components => "components".to_string(),
            Kind::Terms(v) => format!("{v} terms"),
        });
        ev(Event::Line(&format!("\n== {label} ({}) ==", g.entries.len())));
        ev(Event::Stage { label: &label, index: i + 1, of, total: g.entries.len(), checking: false });
        match &g.kind {
            Kind::Terms(_) => {
                let s = crate::site::Site::new(cfg, Some(site))?;
                for (tid, name) in &g.entries {
                    if crate::progress::cancelled_here() {
                        bail!("rollback stopped partway");
                    }
                    let vocab = match &g.kind {
                        Kind::Terms(v) => v.as_str(),
                        _ => "",
                    };
                    match s.delete_term(tid, vocab, name) {
                        Ok(true) => ev(Event::Line(&format!("Term {tid} (\"{name}\") deleted."))),
                        Ok(false) => {
                            left_alone += 1;
                            ev(Event::Line(&format!("Term {tid} isn't \"{name}\" in {vocab} any more - left alone")))
                        }
                        Err(e) => {
                            failed += 1;
                            ev(Event::Line(&format!("ERROR: term {tid} (\"{name}\") not deleted: {e:#}")));
                        }
                    }
                    ev(Event::Record);
                }
            }
            _ => {
                let Some(file) = &g.rollback else { continue };
                let config = crate::rollback::runnable_config(file, &log).with_context(|| format!("can't read {}", file.display()))?;
                // organise's copies (config, reversed CSV) go once it has run.
                struct Tidy(Vec<std::path::PathBuf>);
                impl Drop for Tidy {
                    fn drop(&mut self) {
                        for p in &self.0 {
                            let _ = std::fs::remove_file(p);
                        }
                    }
                }
                let reversed = std::fs::read_to_string(&config).ok().and_then(|t| crate::rollback::yaml_value(&t, "input_csv")).map(std::path::PathBuf::from);
                let _tidy = Tidy(std::iter::once(config.clone()).chain(reversed.filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("organise-")))).collect());
                let ok = spawn_workbench(cfg, &config, false, &[], &mut |out| {
                    if let Out::Line(l) = out {
                        let t = l.trim_start();
                        if t.starts_with("Node ") && (t.contains(" deleted") || t.contains("skipping delete")) {
                            ev(Event::Line(&l));
                            ev(Event::Record);
                        } else {
                            if is_error_line(&l) {
                                failed += 1;
                            }
                            ev(Event::Line(&l));
                        }
                    }
                })?;
                if !ok {
                    bail!("Workbench stopped while deleting {label} - see {}", log.display());
                }
            }
        }
        if failed > 0 {
            let rest: Vec<String> = groups[i + 1..].iter().map(|g| g.kind.describe(g.entries.len())).collect();
            bail!(
                "{label}: {failed} error(s) - stopped here{}. Roll back again to retry (what's already gone is skipped)",
                if rest.is_empty() { String::new() } else { format!(", so these are left as they are: {}", rest.join("; ")) }
            );
        }
    }
    if left_alone > 0 {
        ev(Event::Line(&format!("\nRollback finished - {left_alone} term(s) left alone (renamed or moved since the ingest).")));
    } else {
        ev(Event::Line("\nRollback finished."));
    }
    Ok(())
}

/// Workbench `--check` exits 0 even when it lists problems, so its output is
/// what tells us. Captured, and only shown if it failed.
fn workbench_check(cfg: &Config, config: &Path) -> Result<(bool, String)> {
    let mut text = String::new();
    let mut failed = false;
    let ok = spawn_workbench(cfg, config, true, &[], &mut |out| {
        if let Out::Line(line) = out {
            let l = line.trim_start();
            failed |= l.starts_with("Error:") || l.starts_with("ERROR") || l.contains("Traceback");
            text.push_str(&line);
            text.push('\n');
        }
    })?;
    Ok((ok && !failed, text))
}

pub fn run_bundle(cfg: &Config, dir: &Path, check_only: bool) -> Result<()> {
    run_bundle_with(cfg, dir, check_only, &mut |e| {
        if let Event::Line(l) = e {
            println!("{l}");
        }
    })
}

pub fn run_bundle_with(cfg: &Config, dir: &Path, check_only: bool, ev: &mut dyn FnMut(Event)) -> Result<()> {
    // Workbench runs in its own folder, so a relative bundle path
    // ("organise ingest ingest-x-dev") would point it at the wrong place.
    let abs = dunce::canonicalize(dir).with_context(|| format!("no bundle folder at {}", dir.display()))?;
    let dir = abs.as_path();
    let m = Manifest::read(dir)?;
    let say = |ev: &mut dyn FnMut(Event), s: String| ev(Event::Line(&s));
    let mut extra = String::new();
    if m.updates > 0 {
        extra.push_str(&format!(", {} item(s) on the site updated", m.updates));
    }
    if m.media > 0 {
        extra.push_str(&format!(", {} file(s) added to items on the site", m.media));
    }
    say(ev, format!("Bundle for {} ({}): {} component(s), {} item(s), {} new term(s){extra}", m.site, m.host, m.components, m.items, m.new_terms));

    // Every Workbench run, in order, for the "step n of N" count.
    let (terms, mut rest): (Vec<_>, Vec<_>) = m.steps.iter().partition(|s| s.name.starts_with("terms-"));
    // The firewall check (JPEGs only), before anything reaches the site.
    let waf = cfg.waf_reencode(&m.site);
    let skip = SKIP_FIREWALL_CHECK.load(std::sync::atomic::Ordering::Relaxed);
    // Before anything else reaches the site: no duplicates.
    if !check_only {
        guard_duplicates(cfg, dir, &m, ev)?;
        // Files for items already on the site: if one has media now that this
        // bundle doesn't replace (an earlier run, another machine), leave it
        // out - another upload would be a second copy.
        let empty = guard_media(cfg, dir, &m, &rest, ev)?;
        rest.retain(|s| !empty.contains(&s.name));
        if terms.is_empty() && rest.is_empty() {
            say(ev, "\nNothing left to do - every item that was to get a file has media already.".into());
            return Ok(());
        }
    }
    // Counted after the guards: rows they left out aren't checked.
    let jpegs = if check_only || skip || waf == crate::config::WafReencode::Off {
        0
    } else {
        crate::waf::uploads(cfg, dir, &m)?.1.iter().filter(|u| crate::waf::is_jpeg(&u.path)).count()
    };
    if waf != crate::config::WafReencode::Off {
        if check_only {
            say(ev, "(the firewall check of the JPEGs runs with the ingest, not with --check-only)".into());
        } else if skip {
            say(ev, "(firewall check skipped for this run: --no-firewall-check)".into());
        }
    }
    let runs = usize::from(jpegs > 0) + if check_only { terms.len() + rest.len() } else { 2 * (terms.len() + rest.len()) };
    let mut n = 0;
    let mut waf_summary = None;
    let mut left_out = None;
    if jpegs > 0 {
        n += 1;
        ev(Event::Stage { label: FIREWALL_STEP, index: n, of: runs, total: jpegs, checking: false });
        let checked = crate::waf::prepare(cfg, dir, &m, waf, crate::waf::Scope::Jpegs, ev)?;
        waf_summary = checked.summary();
        if let Some(left) = checked.left_out {
            rest.retain(|s| !left.empty.contains(&s.name));
            if rest.is_empty() {
                say(ev, "\nNothing left to ingest - every item has a file that can't be uploaded.".into());
                return Ok(());
            }
            left_out = Some(left.summary());
        }
    }
    // Again: steps with nothing left are gone.
    let runs = usize::from(jpegs > 0) + if check_only { terms.len() + rest.len() } else { 2 * (terms.len() + rest.len()) };
    let check = |ev: &mut dyn FnMut(Event), step: &Step, n: &mut usize| -> Result<()> {
        *n += 1;
        let label = format!("check {}", step.name);
        ev(Event::Stage { label: &label, index: *n, of: runs, total: 0, checking: true });
        check_step(cfg, dir, &step.config, &step.name, ev)
    };

    say(ev, "\n== Workbench --check ==".into());
    // Terms checks can only pass once the terms exist, and component/item
    // checks look terms up - so check terms jobs alone first, then run them,
    // then check the rest.
    for step in &terms {
        check(ev, step, &mut n)?;
    }
    if check_only && !terms.is_empty() {
        say(ev, "(skipping the ingest checks: they need the new terms, which a check-only run doesn't create)".into());
        return Ok(());
    }
    let run = |ev: &mut dyn FnMut(Event), step: &Step, n: &mut usize| -> Result<(bool, Vec<String>)> {
        *n += 1;
        let label = if step.covers.is_empty() { step.name.clone() } else { format!("{} (+ {})", step.name, step.covers.join(", ")) };
        ev(Event::Line(&format!("\n== {label} ==")));
        ev(Event::Stage { label: &label, index: *n, of: runs, total: rows_in(dir, step), checking: false });
        // Workbench logs each upload's checksums (main task and secondary tasks
        // alike, each to its own log); keep this run's.
        let configs: Vec<_> = std::iter::once(step.config.clone())
            .chain(step.covers.iter().map(|c| format!("{c}.config.yml")))
            .map(|c| dir.join(c))
            .collect();
        let marks = crate::fixity::mark(&configs);
        let watch: Vec<_> = marks.iter().map(|(_, log, len)| (log.clone(), *len)).collect();
        // Some filesystems keep modification times to the second or two.
        let since = std::time::SystemTime::now() - std::time::Duration::from_secs(2);
        // Files added to items already on the site, counted from Workbench's
        // own lines: it skips a node it can't reach without calling it an error.
        let mut added = 0usize;
        let mut deleted = 0usize;
        let result = workbench(cfg, &dir.join(&step.config), &watch, &mut |e| {
            if let Event::Line(l) = &e {
                let t = l.trim_start();
                if t.starts_with("Media for \"") && t.contains(" created and added to ") {
                    added += 1;
                } else if t.starts_with("Media ") && t.contains("/media/") && t.ends_with(" deleted.") {
                    deleted += 1;
                }
            }
            ev(e)
        });
        // What it created, also when it failed or was stopped: a rollback needs it most then.
        for c in created_by(step, &configs, &marks, since) {
            ev(Event::Created(&c));
        }
        let (ok, mut errors) = result?;
        if step.name.starts_with("add-media-") {
            let wanted = rows_in(dir, step);
            if added < wanted {
                let m = format!("ERROR: only {added} of {wanted} file(s) were added to the items already on the site");
                ev(Event::Line(&m));
                errors.push(m);
            }
        } else if step.name == crate::bundle::DELETE_OLD_MEDIA {
            let wanted = rows_in(dir, step);
            if deleted < wanted {
                ev(Event::Line(&format!(
                    "Warning: {deleted} of {wanted} replaced media deleted - the rest may still be on the site (Workbench doesn't report a failed delete)"
                )));
            }
        }
        let sums = crate::fixity::collect(dir, &marks);
        if !sums.is_empty() {
            let bundle = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "bundle".into());
            let out = cfg.g_root.join("logs/organise").join(format!("{bundle}-checksums.csv"));
            let bad: Vec<_> = sums.iter().filter(|c| !c.matched).collect();
            for c in &bad {
                let m = format!(
                    "ERROR: checksum mismatch for {} ({}): local {} {}, Drupal {} - the upload may be damaged",
                    c.file, c.identifier, c.algorithm, c.local, c.drupal
                );
                ev(Event::Line(&m));
                errors.push(m);
            }
            match crate::fixity::save(&out, &sums) {
                Ok(()) => {
                    ev(Event::Line(&format!(
                        "Checksums: {} file(s) checked ({}), {} matched Drupal's, {} didn't - saved to {}",
                        sums.len(),
                        sums[0].algorithm,
                        sums.len() - bad.len(),
                        bad.len(),
                        out.display()
                    )));
                    ev(Event::Checksums { matched: sums.len() - bad.len(), mismatched: bad.len(), algorithm: &sums[0].algorithm, file: &out });
                }
                Err(e) => ev(Event::Line(&format!("ERROR: couldn't save the checksums to {}: {e:#}", out.display()))),
            }
        }
        Ok((ok, errors))
    };
    if !check_only {
        for step in &terms {
            let (ok, errors) = run(ev, step, &mut n)?;
            if !ok || !errors.is_empty() {
                bail!("{} failed ({} error line(s)) - see the log under g/logs/organise/. Nothing after it ran.", step.name, errors.len());
            }
        }
    }
    for step in &rest {
        let checked = check(ev, step, &mut n);
        if !check_only && !terms.is_empty() {
            checked.map_err(|e| {
                anyhow::anyhow!("{e:#} - but the new terms were already created on the site (rollback files for them are in g/rollback/)")
            })?;
        } else {
            checked?;
        }
    }
    if check_only {
        say(ev, "\nAll checks passed. Run without --check-only to ingest.".into());
        return Ok(());
    }
    let mut problems: Vec<String> = Vec::new();
    for step in &rest {
        if step.name == crate::bundle::DELETE_OLD_MEDIA && !problems.is_empty() {
            bail!(
                "{} error(s) before deleting the replaced media - the old media was left in place (log: g/logs/organise/); \
                 fix the errors and run again",
                problems.len()
            );
        }
        let (ok, errors) = run(ev, step, &mut n)?;
        if !ok {
            bail!("{} failed - see the log under g/logs/organise/. Rollback files are in g/rollback/.", step.name);
        }
        problems.extend(errors.into_iter().map(|e| format!("{}: {e}", step.name)));
    }
    if !problems.is_empty() {
        say(ev, format!("\nIngest finished WITH {} ERROR(S) - those nodes/media need fixing (log: g/logs/organise/):", problems.len()));
        for p in &problems {
            say(ev, format!("  {p}"));
        }
        for s in waf_summary.iter().chain(&left_out) {
            say(ev, s.clone());
        }
        if problems.iter().any(|p| p.contains("Media for ") && p.contains(" not created")) {
            say(ev, format!("Media that failed can be added to its nodes with: organise repair-media \"{}\"", dir.display()));
        }
        bail!("{} Workbench error(s) during the ingest", problems.len());
    }
    say(ev, "\nIngest finished. Derivatives (thumbnails, OCR) keep generating on the site for a while.".into());
    for s in waf_summary.into_iter().chain(left_out) {
        say(ev, s);
    }
    Ok(())
}

fn check_step(cfg: &Config, dir: &Path, config: &str, name: &str, ev: &mut dyn FnMut(Event)) -> Result<()> {
    let (ok, text) = workbench_check(cfg, &dir.join(config))?;
    if ok {
        ev(Event::Line(&format!("  {name}: ok")));
        Ok(())
    } else {
        ev(Event::Line(&format!("  {name}: FAILED")));
        for l in text.lines() {
            ev(Event::Line(l));
        }
        bail!("Workbench's check failed for {name}; nothing from it or after it was ingested")
    }
}

#[cfg(test)]
mod pause_tests {
    use super::*;

    #[test]
    fn lists_what_a_bundle_would_create() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        std::fs::write(d.join("components.config.yml"), "task: create
input_csv: components.csv
id_field: id
").unwrap();
        std::fs::write(d.join("components.csv"), "id,parent_id,field_identifier
2024_19,,2024_19
2024_19_1,2024_19,2024_19_1
").unwrap();
        std::fs::write(d.join("items.config.yml"), "task: create
input_csv: items.csv
id_field: id
").unwrap();
        std::fs::write(d.join("items.csv"), "id,field_identifier,file
2024_19_1_001,2024_19_1_001,a.jpg
2024_19_1_002-01,2024_19_1_002-01,b.jpg
").unwrap();
        std::fs::write(d.join("add-media-image.config.yml"), "task: add_media
input_csv: add-media-image.csv
").unwrap();
        std::fs::write(d.join("add-media-image.csv"), "node_id,file
12,c.jpg
").unwrap();
        let m: Manifest = toml::from_str(
            "site='dev'
host='h'
source='s'
created='unix:1'
collections=[]
components=2
items=2
files=2
new_terms=0
             [[steps]]
name='components'
config='components.config.yml'
covers=['items']
             [[steps]]
name='add-media-image'
config='add-media-image.config.yml'
",
        )
        .unwrap();
        assert_eq!(identifiers_to_create(d, &m).unwrap(), ["2024_19", "2024_19_1", "2024_19_1_001", "2024_19_1_002-01"]);
    }

    #[test]
    fn reads_pauses_from_the_log_as_it_grows() {
        let t = tempfile::tempdir().unwrap();
        let log = t.path().join("wb.log");
        std::fs::write(&log, "24-Nov-26 10:50:24 - INFO - HTTP requests paused for 3 seconds because request in next log entry exceeded adaptive threshold of 2.\n").unwrap();
        // Only what's written after the run starts counts.
        let mut tail = LogTail::new(&[(log.clone(), std::fs::metadata(&log).unwrap().len())]);
        assert!(tail.poll(true).is_empty());
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        write!(f, "x - INFO - Node created\nx - INFO - HTTP requests paused for 5 seconds because ...\nx - INFO - HTTP requests paused for 3 sec").unwrap();
        assert_eq!(tail.poll(true), vec![5]);
        // The half-written line is read once it's whole.
        writeln!(f, "onds because ...").unwrap();
        assert_eq!(tail.poll(true), vec![3]);
        assert_eq!(pause_secs("nothing here"), None);
    }
}

#[cfg(all(test, unix))]
mod kill_tests {
    use super::*;

    /// A grandchild (like Python under uv) is stopped along with the child.
    #[test]
    fn stopping_reaches_the_grandchild() {
        use std::os::unix::process::CommandExt;
        let d = tempfile::tempdir().unwrap();
        let pidfile = d.path().join("pid");
        let script = format!("sleep 60 & echo $! > {}; wait", pidfile.display());
        let mut child = Command::new("sh").arg("-c").arg(script).process_group(0).spawn().unwrap();
        let mut grandchild = String::new();
        for _ in 0..50 {
            grandchild = std::fs::read_to_string(&pidfile).unwrap_or_default().trim().to_string();
            if !grandchild.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!grandchild.is_empty());
        kill_tree(&mut child);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let alive = Command::new("kill").args(["-0", &grandchild]).stderr(Stdio::null()).status().unwrap().success();
        assert!(!alive, "the grandchild {grandchild} is still running");
    }
}

#[cfg(test)]
mod guard_media_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    /// A fake site answering /node/<nid>/media?_format=json from `media`.
    fn fake(media: Vec<(&'static str, Vec<u32>)>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut first = String::new();
                r.read_line(&mut first).unwrap();
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                }
                let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
                let nid = path.trim_start_matches("/node/").split('/').next().unwrap_or("").to_string();
                let ids = media.iter().find(|(n, _)| *n == nid).map(|(_, v)| v.clone()).unwrap_or_default();
                let body = format!("[{}]", ids.iter().map(|i| format!("{{\"mid\":[{{\"value\":{i}}}]}}")).collect::<Vec<_>>().join(","));
                let mut s = s;
                let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            }
        });
        host
    }

    fn rows(p: &Path) -> Vec<String> {
        std::fs::read_to_string(p).unwrap().lines().skip(1).map(str::to_string).collect()
    }

    #[test]
    fn leaves_out_items_with_media_and_keeps_replacements_that_are_expected() {
        // node 10: no media (gets its file); 11: media from another run (left out);
        // 12: only the media being replaced (goes ahead); 13: the old media plus a
        // new one (left out, and its old media isn't deleted).
        let host = fake(vec![("10", vec![]), ("11", vec![500]), ("12", vec![600, 601]), ("13", vec![700, 799])]);
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        let cfg = Config::for_tests(&d.join("g"), &host);
        std::fs::write(d.join("add-media-image.csv"), "node_id,file\n10,a.jpg\n11,b.jpg\n12,c.jpg\n13,d.jpg\n").unwrap();
        std::fs::write(d.join("delete-old-media.csv"), "media_id\n600\n601\n700\n").unwrap();
        let m = Manifest {
            site: "dev".into(), host: String::new(), source: String::new(), created: String::new(), collections: vec![],
            components: 0, items: 0, files: 4, new_terms: 0, skipped_rows: 0, unmatched_files: 0, updates: 0, media: 4,
            steps: vec![],
        };
        let add = crate::bundle::Step { name: "add-media-image".into(), config: String::new(), covers: vec![] };
        let del = crate::bundle::Step { name: crate::bundle::DELETE_OLD_MEDIA.into(), config: String::new(), covers: vec![] };

        // Without a replacement: any media at all leaves the item out.
        let empty = guard_media(&cfg, d, &m, &[&add], &mut |_| {}).unwrap();
        assert!(empty.is_empty());
        assert_eq!(rows(&d.join("add-media-image.csv")), ["10,a.jpg"]);

        // With one: only media the bundle doesn't replace counts.
        std::fs::write(d.join("add-media-image.csv"), "node_id,file\n10,a.jpg\n11,b.jpg\n12,c.jpg\n13,d.jpg\n").unwrap();
        let empty = guard_media(&cfg, d, &m, &[&add, &del], &mut |_| {}).unwrap();
        assert!(empty.is_empty());
        assert_eq!(rows(&d.join("add-media-image.csv")), ["10,a.jpg", "12,c.jpg"]);
        assert_eq!(rows(&d.join("delete-old-media.csv")), ["600", "601"]);

        // Every item left out: both steps have nothing left.
        std::fs::write(d.join("add-media-image.csv"), "node_id,file\n13,d.jpg\n").unwrap();
        std::fs::write(d.join("delete-old-media.csv"), "media_id\n700\n").unwrap();
        let mut empty = guard_media(&cfg, d, &m, &[&add, &del], &mut |_| {}).unwrap();
        empty.sort();
        assert_eq!(empty, ["add-media-image", crate::bundle::DELETE_OLD_MEDIA]);
        // The same bundle again: those steps are still empty, so still not run.
        let mut again = guard_media(&cfg, d, &m, &[&add, &del], &mut |_| {}).unwrap();
        again.sort();
        assert_eq!(again, empty);
    }
}
