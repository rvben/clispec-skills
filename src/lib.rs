//! Bundled, version-matched agent skills for clispec-compliant CLI tools.
//!
//! A host CLI embeds a `skills/` directory at compile time and exposes a
//! `skills` subcommand (`list`, `get <name>`, `path [name]`) so AI agents can
//! discover workflow guidance in-band, always matched to the binary version.
//!
//! The skill files are agentskills-compatible `SKILL.md` documents (YAML
//! frontmatter with `name` and `description`, then markdown), so the same
//! source can also feed an external marketplace channel.
//!
//! # Embedding in a host CLI
//!
//! Add `include_dir` as a direct dependency of the host crate (the
//! `include_dir!` macro expands to code that names the `include_dir` crate, so
//! it cannot be invoked through this crate's re-export), then:
//!
//! ```ignore
//! static SKILLS_DIR: include_dir::Dir<'_> =
//!     include_dir::include_dir!("$CARGO_MANIFEST_DIR/skills");
//!
//! // In your clap command enum:
//! //   Skills(clispec_skills::Skills),
//! // Dispatch (before any auth/config that could fail):
//! let set = clispec_skills::SkillSet::from_dir(
//!     "mytool", env!("CARGO_PKG_VERSION"), &SKILLS_DIR)?;
//! skills.run(&set, explicit_json_flag)?;
//! ```

#![deny(missing_docs)]

use std::collections::HashSet;
use std::path::PathBuf;

use serde::Serialize;

mod cli;
pub use cli::Skills;

/// Re-exported so hosts can name the type as `clispec_skills::include_dir::Dir`.
///
/// To embed a directory the host adds `include_dir` as its own dependency and
/// calls `include_dir::include_dir!("$CARGO_MANIFEST_DIR/skills")` (the macro
/// expansion references the `include_dir` crate by name, so it cannot be invoked
/// through this re-export), then passes the `&Dir` to [`SkillSet::from_dir`].
pub use include_dir;

/// Maximum size of a single embedded skill file. Keeps `skills get` output
/// bounded for agent context windows (clispec Principle 6).
pub const MAX_SKILL_BYTES: usize = 64 * 1024;

/// Errors with stable [`kind`](SkillError::kind) identifiers so host CLIs can
/// map them onto their own clispec structured errors / exit codes.
///
/// Non-exhaustive: future versions may add variants without a major bump.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SkillError {
    /// No skill with the requested name exists in the set.
    #[error("skill not found: {0}")]
    NotFound(
        /// The requested skill name.
        String,
    ),
    /// A `SKILL.md` could not be parsed (missing/empty `name` or `description`,
    /// or no frontmatter delimiters).
    #[error("invalid frontmatter in {path}: {reason}")]
    InvalidFrontmatter {
        /// Relative path of the offending file.
        path: String,
        /// Human-readable reason the frontmatter was rejected.
        reason: String,
    },
    /// Two skills declare the same `name`.
    #[error("duplicate skill name: {0}")]
    DuplicateName(
        /// The duplicated name.
        String,
    ),
    /// A skill file exceeds [`MAX_SKILL_BYTES`].
    #[error("skill {name} is {size} bytes, exceeds limit of {limit}")]
    TooLarge {
        /// Name (or path, if unparseable) of the oversized skill.
        name: String,
        /// Actual size in bytes.
        size: usize,
        /// The configured limit in bytes.
        limit: usize,
    },
    /// An I/O error while extracting skills to the on-disk cache.
    #[error("cache io error: {0}")]
    CacheIo(
        /// Underlying error description.
        String,
    ),
}

impl SkillError {
    /// Stable snake_case identifier for programmatic branching.
    pub fn kind(&self) -> &'static str {
        match self {
            SkillError::NotFound(_) => "not_found",
            SkillError::InvalidFrontmatter { .. } => "invalid_frontmatter",
            SkillError::DuplicateName(_) => "duplicate_name",
            SkillError::TooLarge { .. } => "too_large",
            SkillError::CacheIo(_) => "cache_io",
        }
    }
}

/// A single parsed skill.
#[derive(Debug, Clone)]
pub struct Skill {
    /// The skill's unique name (frontmatter `name`), used for `get <name>`.
    pub name: String,
    /// One-line trigger description (frontmatter `description`).
    pub description: String,
    /// Full raw `SKILL.md` content (frontmatter + body), emitted verbatim by `get`.
    pub content: String,
    /// First 12 hex chars (48 bits) of the SHA-256 of `content`.
    pub hash: String,
    /// Relative path within the skills dir, e.g. `unifi/SKILL.md`.
    pub path: String,
}

/// One entry in a [`SkillIndex`]: a skill's discoverable metadata.
#[derive(Debug, Clone, Serialize)]
pub struct SkillInfo {
    /// The skill's name.
    pub name: String,
    /// One-line trigger description.
    pub description: String,
    /// Content hash (see [`Skill::hash`]).
    pub hash: String,
}

/// Serializable index of a tool's bundled skills, for `skills list` and for
/// inclusion in the host's `schema` output.
#[derive(Debug, Clone, Serialize)]
pub struct SkillIndex {
    /// The host tool's invocation name.
    pub tool: String,
    /// The host tool's version (skills are matched to it).
    pub version: String,
    /// The available skills, sorted by name.
    pub skills: Vec<SkillInfo>,
}

/// First 12 hex chars of the SHA-256 of `s`.
///
/// 48 bits is ample for the handful of skills a tool bundles across its
/// versions; collision probability stays negligible at that scale.
fn short_hash(s: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(s.as_bytes());
    let mut hex = String::with_capacity(12);
    for byte in digest.iter().take(6) {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// Strip one matched pair of surrounding single or double quotes, mirroring how
/// a YAML parser would unquote a scalar.
fn strip_quotes(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        if (first == b'"' || first == b'\'') && bytes[bytes.len() - 1] == first {
            return &s[1..s.len() - 1];
        }
    }
    s
}

/// Parse a single `SKILL.md`: extract `name` + `description` from the leading
/// `---`-delimited frontmatter, validate they are present and non-empty, and
/// compute the content hash. Frontmatter is parsed line-by-line (split on the
/// first `key:`), so a colon in the value does not break parsing; surrounding
/// quotes on a value are stripped.
pub fn parse_skill(path: &str, raw: &str) -> Result<Skill, SkillError> {
    let invalid = |reason: &str| SkillError::InvalidFrontmatter {
        path: path.to_string(),
        reason: reason.to_string(),
    };

    let rest = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"))
        .ok_or_else(|| invalid("missing leading '---' frontmatter delimiter"))?;
    let end = rest
        .find("\n---")
        .ok_or_else(|| invalid("missing closing '---' delimiter"))?;
    let frontmatter = &rest[..end];

    let mut name = None;
    let mut description = None;
    for line in frontmatter.lines() {
        if let Some(v) = line.strip_prefix("name:") {
            name = Some(strip_quotes(v.trim()).to_string());
        } else if let Some(v) = line.strip_prefix("description:") {
            description = Some(strip_quotes(v.trim()).to_string());
        }
    }

    let name = name
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("missing or empty 'name'"))?;
    let description = description
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("missing or empty 'description'"))?;

    Ok(Skill {
        name,
        description,
        hash: short_hash(raw),
        content: raw.to_string(),
        path: path.to_string(),
    })
}

/// Recursively collect every `SKILL.md` in an embedded directory as
/// `(relative_path, content)` pairs.
fn collect_skill_files(dir: &include_dir::Dir, out: &mut Vec<(String, String)>) {
    for file in dir.files() {
        if file.path().file_name().and_then(|n| n.to_str()) == Some("SKILL.md")
            && let Some(content) = file.contents_utf8()
        {
            out.push((
                file.path().to_string_lossy().to_string(),
                content.to_string(),
            ));
        }
    }
    for sub in dir.dirs() {
        collect_skill_files(sub, out);
    }
}

/// A validated collection of skills for one tool/version.
#[derive(Debug, Clone)]
pub struct SkillSet {
    tool: String,
    version: String,
    skills: Vec<Skill>,
}

impl SkillSet {
    /// Build from `(relative_path, file_content)` pairs. Parses and validates:
    /// rejects malformed frontmatter, duplicate names, and oversized files.
    /// Skills are sorted by name.
    pub fn from_entries(
        tool: impl Into<String>,
        version: impl Into<String>,
        entries: Vec<(String, String)>,
    ) -> Result<Self, SkillError> {
        let mut skills = Vec::with_capacity(entries.len());
        let mut seen = HashSet::new();
        for (path, content) in entries {
            if content.len() > MAX_SKILL_BYTES {
                let name = parse_skill(&path, &content)
                    .map(|s| s.name)
                    .unwrap_or_else(|_| path.clone());
                return Err(SkillError::TooLarge {
                    name,
                    size: content.len(),
                    limit: MAX_SKILL_BYTES,
                });
            }
            let skill = parse_skill(&path, &content)?;
            if !seen.insert(skill.name.clone()) {
                return Err(SkillError::DuplicateName(skill.name));
            }
            skills.push(skill);
        }
        skills.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Self {
            tool: tool.into(),
            version: version.into(),
            skills,
        })
    }

    /// Build from an embedded `include_dir` directory, reading every `SKILL.md`
    /// (recursively) and ignoring all other files.
    pub fn from_dir(
        tool: impl Into<String>,
        version: impl Into<String>,
        dir: &include_dir::Dir,
    ) -> Result<Self, SkillError> {
        let mut entries = Vec::new();
        collect_skill_files(dir, &mut entries);
        Self::from_entries(tool, version, entries)
    }

    /// The host tool's invocation name.
    pub fn tool(&self) -> &str {
        &self.tool
    }

    /// The host tool's version.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The skills, sorted by name.
    pub fn list(&self) -> &[Skill] {
        &self.skills
    }

    /// Look up a skill by name.
    pub fn get(&self, name: &str) -> Result<&Skill, SkillError> {
        self.skills
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| SkillError::NotFound(name.to_string()))
    }

    /// Typed index of the set, for `skills list` and the host's `schema`.
    pub fn index(&self) -> SkillIndex {
        SkillIndex {
            tool: self.tool.clone(),
            version: self.version.clone(),
            skills: self
                .skills
                .iter()
                .map(|s| SkillInfo {
                    name: s.name.clone(),
                    description: s.description.clone(),
                    hash: s.hash.clone(),
                })
                .collect(),
        }
    }

    /// The [`index`](Self::index) as a JSON value (convenience for hosts that
    /// splice it into an existing `serde_json` document).
    pub fn index_json(&self) -> serde_json::Value {
        serde_json::to_value(self.index()).unwrap_or(serde_json::Value::Null)
    }

    /// Content hash over the whole set, for content-addressed cache paths.
    pub fn set_hash(&self) -> String {
        let mut parts: Vec<String> = self
            .skills
            .iter()
            .map(|s| format!("{}:{}", s.path, s.hash))
            .collect();
        parts.sort();
        short_hash(&parts.join("\n"))
    }
}

/// Content-addressed cache directory for extracted skills:
/// `{cache}/clispec-skills/{tool}/{version}-{set_hash}`.
pub fn cache_dir(tool: &str, version: &str, set_hash: &str) -> PathBuf {
    let base = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
    base.join("clispec-skills")
        .join(tool)
        .join(format!("{version}-{set_hash}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    static FIXTURE: include_dir::Dir<'_> =
        include_dir::include_dir!("$CARGO_MANIFEST_DIR/test-fixtures/skills");

    const VALID: &str = "---\nname: demo\ndescription: A demo skill.\n---\n\n# Demo\n\nbody\n";

    fn entries() -> Vec<(String, String)> {
        vec![
            (
                "unifi/SKILL.md".into(),
                "---\nname: unifi\ndescription: Core guide.\n---\nbody".into(),
            ),
            (
                "protect/SKILL.md".into(),
                "---\nname: protect\ndescription: Cameras.\n---\nbody2".into(),
            ),
        ]
    }

    #[test]
    fn parses_name_and_description() {
        let s = parse_skill("demo/SKILL.md", VALID).unwrap();
        assert_eq!(s.name, "demo");
        assert_eq!(s.description, "A demo skill.");
        assert_eq!(s.path, "demo/SKILL.md");
        assert_eq!(s.content, VALID);
        assert_eq!(s.hash.len(), 12);
    }

    #[test]
    fn description_may_contain_a_colon() {
        let raw = "---\nname: x\ndescription: Use when on a server: do a thing.\n---\nbody";
        let s = parse_skill("x/SKILL.md", raw).unwrap();
        assert_eq!(s.description, "Use when on a server: do a thing.");
    }

    #[test]
    fn quoted_values_are_unquoted() {
        let raw = "---\nname: \"deploy\"\ndescription: 'A: quoted desc'\n---\nbody";
        let s = parse_skill("d/SKILL.md", raw).unwrap();
        assert_eq!(s.name, "deploy");
        assert_eq!(s.description, "A: quoted desc");
    }

    #[test]
    fn crlf_frontmatter_parses() {
        let raw = "---\r\nname: x\r\ndescription: d\r\n---\r\nbody";
        let s = parse_skill("x/SKILL.md", raw).unwrap();
        assert_eq!(s.name, "x");
        assert_eq!(s.description, "d");
    }

    #[test]
    fn hash_is_stable_for_same_content() {
        assert_eq!(
            parse_skill("a/SKILL.md", VALID).unwrap().hash,
            parse_skill("b/SKILL.md", VALID).unwrap().hash
        );
    }

    #[test]
    fn missing_name_is_invalid_frontmatter() {
        let err = parse_skill("d/SKILL.md", "---\ndescription: x\n---\nbody").unwrap_err();
        assert_eq!(err.kind(), "invalid_frontmatter");
    }

    #[test]
    fn empty_name_value_is_invalid_frontmatter() {
        let err = parse_skill("d/SKILL.md", "---\nname: \ndescription: d\n---\nbody").unwrap_err();
        assert_eq!(err.kind(), "invalid_frontmatter");
    }

    #[test]
    fn missing_description_is_invalid_frontmatter() {
        let err = parse_skill("d/SKILL.md", "---\nname: x\n---\nbody").unwrap_err();
        assert_eq!(err.kind(), "invalid_frontmatter");
    }

    #[test]
    fn missing_closing_delimiter_is_invalid_frontmatter() {
        let err = parse_skill("d/SKILL.md", "---\nname: x\ndescription: d\n").unwrap_err();
        assert_eq!(err.kind(), "invalid_frontmatter");
        assert!(err.to_string().contains("closing"));
    }

    #[test]
    fn no_frontmatter_is_invalid() {
        let err = parse_skill("d/SKILL.md", "# just markdown").unwrap_err();
        assert_eq!(err.kind(), "invalid_frontmatter");
    }

    #[test]
    fn cache_io_kind_is_stable() {
        assert_eq!(SkillError::CacheIo("x".into()).kind(), "cache_io");
    }

    #[test]
    fn from_dir_collects_nested_skill_mds_and_ignores_non_skill_files() {
        let set = SkillSet::from_dir("fix", "0", &FIXTURE).unwrap();
        let names: Vec<_> = set.list().iter().map(|s| s.name.as_str()).collect();
        // alpha (depth 1) + beta (depth 2), sorted; README.md ignored.
        assert_eq!(names, vec!["alpha", "beta"]);
    }

    #[test]
    fn set_lists_skills_sorted_by_name() {
        let set = SkillSet::from_entries("unifi", "0.2.1", entries()).unwrap();
        let names: Vec<_> = set.list().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["protect", "unifi"]);
    }

    #[test]
    fn get_returns_skill() {
        let set = SkillSet::from_entries("unifi", "0.2.1", entries()).unwrap();
        assert_eq!(set.get("unifi").unwrap().description, "Core guide.");
    }

    #[test]
    fn get_unknown_is_not_found() {
        let set = SkillSet::from_entries("unifi", "0.2.1", entries()).unwrap();
        assert_eq!(set.get("nope").unwrap_err().kind(), "not_found");
    }

    #[test]
    fn duplicate_names_rejected() {
        let dup = vec![
            (
                "a/SKILL.md".into(),
                "---\nname: x\ndescription: a\n---\n".into(),
            ),
            (
                "b/SKILL.md".into(),
                "---\nname: x\ndescription: b\n---\n".into(),
            ),
        ];
        assert_eq!(
            SkillSet::from_entries("t", "1", dup).unwrap_err().kind(),
            "duplicate_name"
        );
    }

    #[test]
    fn oversized_skill_rejected_with_name() {
        let big = format!(
            "---\nname: big\ndescription: d\n---\n{}",
            "x".repeat(MAX_SKILL_BYTES + 1)
        );
        let err = SkillSet::from_entries("t", "1", vec![("big/SKILL.md".into(), big)]).unwrap_err();
        assert_eq!(err.kind(), "too_large");
        assert!(err.to_string().contains("big"));
    }

    #[test]
    fn index_is_typed_and_sorted() {
        let set = SkillSet::from_entries("unifi", "0.2.1", entries()).unwrap();
        let idx = set.index();
        assert_eq!(idx.tool, "unifi");
        assert_eq!(idx.version, "0.2.1");
        let names: Vec<_> = idx.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["protect", "unifi"]);
    }

    #[test]
    fn index_json_has_tool_version_and_skills() {
        let set = SkillSet::from_entries("unifi", "0.2.1", entries()).unwrap();
        let idx = set.index_json();
        assert_eq!(idx["tool"], "unifi");
        assert_eq!(idx["version"], "0.2.1");
        let skills = idx["skills"].as_array().unwrap();
        assert_eq!(skills.len(), 2);
        // sorted by name: protect before unifi, with exact field values.
        assert_eq!(skills[0]["name"], "protect");
        assert_eq!(skills[0]["description"], "Cameras.");
        assert!(skills[0]["hash"].is_string());
        assert_eq!(skills[1]["name"], "unifi");
    }

    #[test]
    fn cache_dir_is_content_addressed() {
        let p = cache_dir("unifi", "0.2.1", "abc123");
        let s = p.to_string_lossy().replace('\\', "/");
        assert!(s.contains("clispec-skills/unifi/"));
        assert!(s.ends_with("unifi/0.2.1-abc123"));
    }

    #[test]
    fn set_hash_changes_with_content() {
        let a = SkillSet::from_entries("t", "1", entries()).unwrap();
        let mut e2 = entries();
        e2[0].1.push_str("more");
        let b = SkillSet::from_entries("t", "1", e2).unwrap();
        assert_ne!(a.set_hash(), b.set_hash());
    }
}
