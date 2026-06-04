use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use crate::{SkillError, SkillSet};

/// The `skills` subcommand: discover and read bundled, version-matched skills.
///
/// Nest this into a host CLI's own command enum:
/// `Skills(clispec_skills::Skills)`, then call [`Skills::run`].
#[derive(clap::Args)]
pub struct Skills {
    #[command(subcommand)]
    action: Option<SkillsAction>,
}

#[derive(clap::Subcommand)]
enum SkillsAction {
    /// List available skills.
    List,
    /// Print a skill's full SKILL.md to stdout (raw markdown; --json wraps it).
    Get {
        /// Skill name (see `skills list`).
        name: String,
    },
    /// Print the on-disk path to extracted skills (extracts on first use).
    Path {
        /// Optional skill name; omit for the whole skills directory.
        name: Option<String>,
    },
}

impl Skills {
    /// Run the subcommand.
    ///
    /// `explicit_json` is the host's *explicit* `--json` flag, NOT a
    /// TTY-derived value, so piping `skills get` never corrupts the raw
    /// markdown. `skills list` still auto-structures when stdout is not a TTY.
    pub fn run(&self, set: &SkillSet, explicit_json: bool) -> Result<(), SkillError> {
        match self.action.as_ref().unwrap_or(&SkillsAction::List) {
            SkillsAction::List => {
                let structured = explicit_json || !std::io::stdout().is_terminal();
                let out = render_list(set, structured)?;
                if !out.is_empty() {
                    println!("{out}");
                }
            }
            SkillsAction::Get { name } => {
                let out = render_get(set, name, explicit_json)?;
                print!("{out}");
                if !out.ends_with('\n') {
                    println!();
                }
            }
            SkillsAction::Path { name } => {
                let base = crate::cache_dir(set.tool(), set.version(), &set.set_hash());
                let target = resolve_path(set, name.as_deref(), &base)?;
                println!("{}", target.display());
            }
        }
        Ok(())
    }
}

/// Render `skills list`: pretty JSON when `json`, else an aligned name/description
/// table (empty string when there are no skills).
fn render_list(set: &SkillSet, json: bool) -> Result<String, SkillError> {
    if json {
        return serde_json::to_string_pretty(&set.index())
            .map_err(|e| SkillError::CacheIo(e.to_string()));
    }
    if set.list().is_empty() {
        return Ok(String::new());
    }
    let width = set.list().iter().map(|s| s.name.len()).max().unwrap_or(0);
    let mut lines = Vec::with_capacity(set.list().len());
    for s in set.list() {
        lines.push(format!(
            "{:<width$}  {}",
            s.name,
            s.description,
            width = width
        ));
    }
    Ok(lines.join("\n"))
}

/// Render `skills get`: raw `SKILL.md` markdown, or a JSON `{name, hash, content}`
/// envelope when `json`.
fn render_get(set: &SkillSet, name: &str, json: bool) -> Result<String, SkillError> {
    let skill = set.get(name)?;
    if json {
        let v = serde_json::json!({
            "name": skill.name,
            "hash": skill.hash,
            "content": skill.content,
        });
        serde_json::to_string_pretty(&v).map_err(|e| SkillError::CacheIo(e.to_string()))
    } else {
        Ok(skill.content.clone())
    }
}

/// Extract the set into `base` and return the path to the whole dir (`name`
/// `None`) or a specific skill file (`Some`).
fn resolve_path(set: &SkillSet, name: Option<&str>, base: &Path) -> Result<PathBuf, SkillError> {
    extract(set, base)?;
    Ok(match name {
        Some(n) => base.join(&set.get(n)?.path),
        None => base.to_path_buf(),
    })
}

/// Extract the skill set to `dir`. The directory name is content-addressed
/// (`{version}-{set_hash}`), so an existing `dir` already holds the exact
/// content and extraction is skipped. Writes to a per-process staging dir then
/// renames into place, tolerating a concurrent extractor that wins the race.
fn extract(set: &SkillSet, dir: &Path) -> Result<(), SkillError> {
    fn io_err(e: std::io::Error) -> SkillError {
        SkillError::CacheIo(e.to_string())
    }

    if dir.exists() {
        return Ok(());
    }
    let parent = dir
        .parent()
        .ok_or_else(|| SkillError::CacheIo("cache dir has no parent".into()))?;
    fs::create_dir_all(parent).map_err(io_err)?;

    let leaf = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| SkillError::CacheIo("cache dir has no name".into()))?;
    let staging = parent.join(format!(".{leaf}.staging.{}", std::process::id()));
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(io_err)?;
    }

    for skill in set.list() {
        let target = staging.join(&skill.path);
        if let Some(p) = target.parent() {
            fs::create_dir_all(p).map_err(io_err)?;
        }
        fs::write(&target, &skill.content).map_err(io_err)?;
    }

    match fs::rename(&staging, dir) {
        Ok(()) => Ok(()),
        // A concurrent extractor created `dir` first; its content is identical
        // (the path is content-addressed), so discard our staging copy.
        Err(_) if dir.exists() => {
            let _ = fs::remove_dir_all(&staging);
            Ok(())
        }
        // Any other failure (e.g. cross-device EXDEV): clean up staging so a
        // retry does not accumulate orphaned directories.
        Err(e) => {
            let _ = fs::remove_dir_all(&staging);
            Err(io_err(e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set() -> SkillSet {
        SkillSet::from_entries(
            "t",
            "1",
            vec![
                (
                    "a/SKILL.md".into(),
                    "---\nname: a\ndescription: A.\n---\nbody-a".into(),
                ),
                (
                    "b/SKILL.md".into(),
                    "---\nname: b\ndescription: B.\n---\nbody-b".into(),
                ),
            ],
        )
        .unwrap()
    }

    #[test]
    fn render_list_json_is_valid_and_sorted() {
        let json = render_list(&set(), true).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["tool"], "t");
        let names: Vec<_> = v["skills"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names, vec!["a", "b"]);
    }

    #[test]
    fn render_list_table_aligns_and_lists_all() {
        let table = render_list(&set(), false).unwrap();
        // exact alignment + content, not loose substring matches.
        assert_eq!(table.lines().collect::<Vec<_>>(), vec!["a  A.", "b  B."]);
    }

    #[test]
    fn render_list_table_empty_is_blank() {
        let empty = SkillSet::from_entries("t", "1", vec![]).unwrap();
        assert_eq!(render_list(&empty, false).unwrap(), "");
    }

    #[test]
    fn render_get_raw_is_verbatim() {
        assert_eq!(
            render_get(&set(), "a", false).unwrap(),
            "---\nname: a\ndescription: A.\n---\nbody-a"
        );
    }

    #[test]
    fn render_get_json_has_expected_keys() {
        let json = render_get(&set(), "a", true).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["name"], "a");
        assert!(v["hash"].is_string());
        assert!(v["content"].as_str().unwrap().contains("body-a"));
    }

    #[test]
    fn render_get_unknown_is_not_found() {
        assert_eq!(
            render_get(&set(), "nope", false).unwrap_err().kind(),
            "not_found"
        );
    }

    #[test]
    fn resolve_path_none_returns_extracted_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("1-hash");
        let p = resolve_path(&set(), None, &base).unwrap();
        assert_eq!(p, base);
        assert!(base.join("a/SKILL.md").exists());
        assert!(base.join("b/SKILL.md").exists());
    }

    #[test]
    fn resolve_path_named_returns_skill_file() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("1-hash");
        let p = resolve_path(&set(), Some("a"), &base).unwrap();
        assert!(p.ends_with("a/SKILL.md"));
        assert!(p.exists());
    }

    #[test]
    fn resolve_path_unknown_name_is_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("1-hash");
        assert_eq!(
            resolve_path(&set(), Some("nope"), &base)
                .unwrap_err()
                .kind(),
            "not_found"
        );
    }

    #[test]
    fn extract_writes_all_skill_files_verbatim() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("1-hash");
        extract(&set(), &dir).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("a/SKILL.md")).unwrap(),
            "---\nname: a\ndescription: A.\n---\nbody-a"
        );
        assert!(dir.join("b/SKILL.md").exists());
    }

    #[test]
    fn extract_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("1-hash");
        extract(&set(), &dir).unwrap();
        extract(&set(), &dir).unwrap();
        assert!(dir.join("a/SKILL.md").exists());
    }

    #[test]
    fn extract_tolerates_preexisting_dir() {
        // Simulates a concurrent extractor that already created the target dir.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("1-hash");
        fs::create_dir_all(&dir).unwrap();
        extract(&set(), &dir).unwrap();
    }
}
