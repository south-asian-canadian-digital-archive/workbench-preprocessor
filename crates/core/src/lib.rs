//! The SACDA ingest standard: one spreadsheet in, a checked Workbench bundle out.
//!
//! - `config`     g/config/sacda.toml + schema.toml
//! - `input`      read a table or a Google Sheet in, clean its cells
//! - `source`     load and clean the sheet
//! - `tree`       collection -> component -> item tree from identifiers
//! - `precheck`   every check, findings and fixes
//! - `authority`  LCSH / LC name lookups for new terms
//! - `suggest`    "did you mean" for columns and terms
//! - `edtf`       EDTF validation and normalisation
//! - `site`       JSON:API client (reads; deletes terms only for a rollback)
//! - `bundle`     write CSVs + configs + manifest
//! - `run`        drive Workbench over a bundle
//! - `fixity`     keep the checksums Workbench logs for each uploaded file
//! - `rollback`   what an ingest created, and undoing it
//! - `doctor`     machine + site health check
//! - `sheets`     Google Sheets history + per-sheet settings (files folder)
//! - `progress`   progress + cancel handle for a check running elsewhere
//! - `scrub`      take the string a firewall rule trips on out of a JPEG, same pixels
//! - `waf`        find the JPEGs the site's firewall blocks, save them again so they pass

pub mod authority;
pub mod bundle;
pub mod config;
pub mod doctor;
pub mod edtf;
pub mod fixity;
pub mod input;
pub mod precheck;
pub mod progress;
pub mod rollback;
pub mod run;
pub mod sheets;
pub mod site;
pub mod source;
pub mod subset;
pub mod suggest;
pub mod tree;
pub mod scrub;
pub mod waf;

/// Write a file whole or not at all: to a temp file beside it, then renamed
/// over it. A crash, or two organise windows saving at once, can't leave half
/// a JSON file that the next start reads as empty.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map(|_| ()).map_err(|e| e.error)
}
