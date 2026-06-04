# clispec-skills

Bundled, version-matched **agent skills** for [clispec](https://clispec.dev)-compliant
CLI tools. Embed a `skills/` directory in your binary and get a ready-made
`skills` subcommand (`list` / `get` / `path`) that AI agents can use to discover
how to drive your tool, in-band and always matched to the binary's version.

## Why

External skill docs (a `SKILL.md` in a repo or a marketplace listing) drift from
the binary and need separate publishing. Skills bundled in the binary cannot
drift: `mytool skills get mytool` is compiled from the same source tree as the
flags it documents, works offline, and needs no marketplace account or
credentials. The `SKILL.md` files are agentskills-compatible, so the same source
can still feed an external channel if you want both.

## Usage

Add this crate and `include_dir` (a direct dependency is required: the
`include_dir!` macro expands to code that names the `include_dir` crate, so it
cannot be invoked through a re-export):

```toml
[dependencies]
clispec-skills = "0.1"
include_dir = "0.7"
```

Create `skills/<name>/SKILL.md` files with YAML frontmatter:

```markdown
---
name: mytool
description: Use when ... (one-line trigger for agents)
---

# mytool

How to authenticate, the common workflows, gotchas, exit codes...
```

Wire it into your clap-derive CLI:

```rust
static SKILLS_DIR: include_dir::Dir<'_> =
    include_dir::include_dir!("$CARGO_MANIFEST_DIR/skills");

#[derive(clap::Subcommand)]
enum Command {
    // ...
    /// Bundled agent skills shipped with this binary
    Skills(clispec_skills::Skills),
}

// Dispatch BEFORE any auth/config that could fail, so agents can read skills
// with zero setup:
fn run_skills(skills: &clispec_skills::Skills, json: bool) -> Result<(), clispec_skills::SkillError> {
    let set = clispec_skills::SkillSet::from_dir("mytool", env!("CARGO_PKG_VERSION"), &SKILLS_DIR)?;
    skills.run(&set, json) // pass your EXPLICIT --json flag, not a TTY-derived value
}
```

Optionally splice the index into your `schema` output:

```rust
let skills = clispec_skills::SkillSet::from_dir("mytool", env!("CARGO_PKG_VERSION"), &SKILLS_DIR)
    .map(|s| s.index_json())
    .unwrap_or(serde_json::Value::Null);
```

## Behavior

- `mytool skills` / `skills list` - JSON when piped (or `--json`), an aligned
  table on a terminal.
- `mytool skills get <name>` - the raw `SKILL.md` markdown to stdout; `--json`
  wraps it as `{name, hash, content}`. Piping never corrupts the markdown.
- `mytool skills path [name]` - extracts the embedded skills to a
  content-addressed cache dir and prints the path.

Validation (missing/empty `name` or `description`, duplicate names, a 64 KB
per-file limit) happens when the set is built; errors carry a stable
[`SkillError::kind`] for mapping onto your tool's exit codes.

## License

[MIT](LICENSE)
