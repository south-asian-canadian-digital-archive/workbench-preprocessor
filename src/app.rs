//! The default `organise` flow: load -> check -> review -> write bundle -> (ingest).

use anyhow::{bail, Context, Result};
use organise::sacda::bundle;
use organise::sacda::config::Config;
use organise::sacda::precheck::{Fix, Options, Session, Severity};
use organise::sacda::{doctor, source};
use organise::{tui, Cli, Command};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

pub fn main(cli: Cli) -> Result<()> {
    let g = cli.g.as_deref().map(Path::new);
    if cli.no_firewall_check {
        organise::sacda::run::SKIP_FIREWALL_CHECK.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if cli.skip_blocked {
        organise::sacda::run::SKIP_BLOCKED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    match cli.command {
        Some(Command::Doctor { site }) => {
            if !doctor::print(site.as_deref()) {
                std::process::exit(1);
            }
            return Ok(());
        }
        Some(Command::Ingest { bundle, check_only }) => {
            let cfg = Config::load(g)?;
            // The bundle names its site: one marked confirm = true (prod) needs
            // the same typed confirmation as opening a sheet for it.
            let m = bundle::Manifest::read(Path::new(&bundle))?;
            let (site_name, site_cfg) = cfg.site(Some(&m.site))?;
            if !check_only {
                print_plan(&m);
            }
            if site_cfg.confirm && !check_only && !cli.yes {
                confirm_typed(&site_name, &site_cfg.host)?;
            } else if !check_only && !cli.yes && std::io::stdin().is_terminal() {
                confirm_yes(&site_name)?;
            }
            return tui::ingest(&cfg, Path::new(&bundle), check_only);
        }
        Some(Command::RepairMedia { bundle }) => {
            let cfg = Config::load(g)?;
            use organise::sacda::run::Event;
            let out = organise::sacda::waf::repair(&cfg, Path::new(&bundle), &mut |e| match e {
                Event::Line(l) => println!("{l}"),
                Event::CantUpload { files, skip } if std::io::stdin().is_terminal() => {
                    println!("\nThese files can't get past the site firewall:");
                    for f in files {
                        println!("  {}: {} (support IDs {})", f.cell, f.why, if f.support_ids.is_empty() { "none given".into() } else { f.support_ids.join(", ") });
                    }
                    skip.set(ask_yes("Leave them out and repair the rest?").unwrap_or(false));
                }
                _ => {}
            })?;
            if let Some(out) = out {
                println!("\nTo add them: organise ingest \"{}\"", out.display());
            }
            return Ok(());
        }
        _ => {}
    }

    let cfg = Config::load(g)?;
    let interactive = !cli.plain && std::io::stdout().is_terminal() && std::io::stdin().is_terminal();

    if interactive {
        let outcome = tui::run(tui::Start {
            cfg,
            input: cli.input.clone(),
            site: cli.site.clone(),
            sheet: cli.sheet.clone(),
            access_dir: cli.access_dir.clone().map(PathBuf::from),
            out: cli.out.clone().map(PathBuf::from),
            collection_title: cli.collection_title.clone(),
            accept_suggestions: cli.accept_suggestions,
            files_by_identifier: cli.files_by_identifier,
            only: cli.only.clone(),
        })?;
        if let Some(tui::Outcome::Ingest { cfg, dir }) = outcome {
            return tui::ingest(&cfg, &dir, false);
        }
        return Ok(());
    }

    let Some(input) = cli.input.clone() else {
        bail!("give a spreadsheet: organise <sheet.xlsx | sheet.csv | Google Sheets link>");
    };
    let (site_name, site_cfg) = cfg.site(cli.site.as_deref())?;
    if site_cfg.confirm && !cli.offline && !cli.yes {
        confirm_typed(&site_name, &site_cfg.host)?;
    }

    let mut table = source::load_for(&input, cli.sheet.as_deref(), &cfg)
        .with_context(|| format!("reading {input}"))?;
    println!("Read {} row(s) from {input}", table.rows.len());
    if let Some(subset) = organise::sacda::subset::Subset::parse(cli.only.as_deref().unwrap_or(""))? {
        let items = subset.apply(&mut table)?;
        println!("Only {}: {items} item(s), {} row(s)", subset.describe(), table.rows.len());
    }
    let mut session = Session::new(
        cfg.clone(),
        &input,
        Options {
            site: Some(site_name.clone()),
            access_dir: cli.access_dir.clone().map(PathBuf::from),
            collection_title: cli.collection_title.clone(),
            offline: cli.offline,
            files_by_identifier: cli.files_by_identifier,
            update_columns: Vec::new(),
            replace_media: cli.replace_media,
        },
    )?;
    session.progress = true;
    session.authorities.progress = true;
    println!("Checking against {} ({}); files from {}", site_name, site_cfg.host, session.files.root.display());

    let (_, first, _) = session.settle(&table, &[], &[]);
    if let Some(list) = &cli.update {
        let can = bundle::updatable_columns(&cfg, &table, &first);
        let wanted: Vec<String> = list.split(',').map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
        session.opts.update_columns = if wanted.iter().any(|c| c == "all") {
            can
        } else {
            let unknown: Vec<&String> = wanted.iter().filter(|c| !can.contains(c)).collect();
            if !unknown.is_empty() {
                bail!("--update: {} can't be updated - the sheet's updatable columns are: {}", unknown.iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", "), can.join(", "));
            }
            wanted
        };
    }
    let mut accepted: Vec<Fix> = if cli.accept_suggestions {
        // Media for items already on the site is its own choice (--add-missing-media).
        first.findings.iter().filter(|f| !f.auto && f.fix != Some(Fix::AddMedia)).filter_map(|f| f.fix.clone()).collect()
    } else {
        Vec::new()
    };
    if cli.add_missing_media {
        accepted.push(Fix::AddMedia);
    }
    // Rows and files that don't pair up: left out (and listed in the bundle)
    // unless --keep-unpaired says to ingest them anyway.
    if !cli.keep_unpaired {
        for f in &first.findings {
            if let Some(fix @ Fix::FileGap(_)) = &f.fix {
                if !accepted.contains(fix) {
                    accepted.push(fix.clone());
                }
            }
        }
    }
    let (fixed, report, applied) = session.settle(&table, &accepted, &[]);

    println!("\n{}", bundle::report_text(&report, &applied, &table));
    if cli.accept_suggestions {
        let guesses: Vec<&str> = first.findings.iter().filter(|f| !f.auto && f.fix.is_some()).map(|f| f.message.as_str()).collect();
        if !guesses.is_empty() {
            println!("\nAccepted guesses (--accept-suggestions) - check these were right:");
            for g in guesses {
                println!("  {g}");
            }
        }
    }
    print_tree(&report);

    if report.blocked() {
        bail!("{} error(s) above - fix them in the sheet (or accept suggestions) and run again", report.count(Severity::Error));
    }
    if cli.offline {
        println!("Offline check only - no bundle written.");
        return Ok(());
    }
    let dir = cli
        .out
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(|| bundle::default_dir(&input, &report, &site_name));
    let written = bundle::write(&cfg, &site_name, &fixed, &report, &applied, &dir)?;
    println!("\nBundle written to {}", written.dir.display());
    for s in &written.manifest.steps {
        println!("  step: {}{}", s.name, if s.covers.is_empty() { String::new() } else { format!(" (+ {})", s.covers.join(", ")) });
    }
    if cli.ingest {
        tui::ingest(&cfg, &written.dir, false)?;
    } else {
        println!("\nTo ingest: organise ingest \"{}\"", written.dir.display());
    }
    Ok(())
}

/// What `organise ingest` is about to do, before it asks.
fn print_plan(m: &bundle::Manifest) {
    println!("Bundle written {} for {} ({}) from {}", bundle_age(&m.created), m.site, m.host, m.source);
    println!("  creates: {} collection(s)/series/file(s), {} item(s) with {} file(s), {} term(s)", m.components, m.items, m.files, m.new_terms);
    if m.updates > 0 || m.media > 0 {
        println!("  items already on the site: {} updated, {} given a file", m.updates, m.media);
    }
    println!("  (it checks the site first and stops if any of the new ones is there already - check the sheet again to start from what's on the site now)");
}

fn bundle_age(created: &str) -> String {
    let Some(secs) = created.strip_prefix("unix:").and_then(|s| s.parse::<u64>().ok()) else { return "at an unknown time".into() };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(secs);
    let mins = now.saturating_sub(secs) / 60;
    match mins {
        0..=1 => "just now".into(),
        2..=119 => format!("{mins} minutes ago"),
        120..=2879 => format!("{} hours ago", mins / 60),
        _ => format!("{} days ago", mins / 1440),
    }
}

fn ask_yes(question: &str) -> Result<bool> {
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "y" | "yes"))
}

fn confirm_yes(site: &str) -> Result<()> {
    if !ask_yes(&format!("Ingest into {site}?"))? {
        bail!("not started");
    }
    Ok(())
}

fn confirm_typed(site: &str, host: &str) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("{site} ({host}) needs confirmation - pass --yes");
    }
    print!("This writes to {site} ({host}). Type '{site}' to continue: ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    if line.trim() != site {
        bail!("not confirmed");
    }
    Ok(())
}

fn print_tree(report: &organise::sacda::precheck::Report) {
    use organise::sacda::tree::Kind;
    fn walk(report: &organise::sacda::precheck::Report, id: &str, depth: usize) {
        let n = &report.tree.nodes[id];
        let kids = report.tree.children(id);
        let items = kids.iter().filter(|k| k.kind == Kind::Item).count();
        let tag = match n.kind {
            Kind::Item => return,
            _ if report.attach.contains_key(id) => format!("on site, node {}", report.attach[id].nid),
            _ => n.level.clone(),
        };
        println!(
            "{}{} {} [{}]{}",
            "  ".repeat(depth),
            n.id,
            if n.title.is_empty() { "(untitled)" } else { &n.title },
            tag,
            if items > 0 { format!(" - {items} item(s)") } else { String::new() }
        );
        for k in kids.iter().filter(|k| k.kind != Kind::Item) {
            walk(report, &k.id, depth + 1);
        }
    }
    println!("Tree:");
    for r in report.tree.roots() {
        walk(report, &r.id, 1);
    }
}
