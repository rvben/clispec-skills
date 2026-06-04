//! Proves the public contract a host CLI relies on: `Skills` nests into a host's
//! own clap-derive command enum and parses, and `run` executes against a set.

use clap::Parser;
use clispec_skills::{SkillSet, Skills};

#[derive(Parser)]
struct Host {
    #[command(subcommand)]
    cmd: HostCmd,
}

#[derive(clap::Subcommand)]
enum HostCmd {
    Skills(Skills),
}

#[test]
fn skills_nests_into_a_host_clap_parser() {
    for args in [
        vec!["app", "skills"],
        vec!["app", "skills", "list"],
        vec!["app", "skills", "get", "x"],
        vec!["app", "skills", "path"],
        vec!["app", "skills", "path", "x"],
    ] {
        let parsed = Host::try_parse_from(args.iter().copied());
        assert!(
            parsed.is_ok(),
            "failed to parse {args:?}: {:?}",
            parsed.err()
        );
    }
}

#[test]
fn nested_skills_runs_against_a_set() {
    let set = SkillSet::from_entries(
        "host",
        "9.9",
        vec![(
            "x/SKILL.md".into(),
            "---\nname: x\ndescription: X.\n---\nbody".into(),
        )],
    )
    .unwrap();

    let Ok(host) = Host::try_parse_from(["app", "skills", "list"]) else {
        panic!("parse failed");
    };
    let HostCmd::Skills(skills) = host.cmd;
    // explicit_json=true keeps output deterministic regardless of test TTY.
    skills.run(&set, true).unwrap();
}
