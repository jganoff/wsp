pub mod add;
pub mod cd;
pub mod cfg;
pub mod completers;
pub mod completion;
pub mod delete;
pub mod describe;
pub mod diff;
pub mod doctor;
pub mod exec;
pub mod fetch;
pub mod help;
pub mod init;
pub mod list;
pub mod log;
pub mod new;
pub mod recover;
pub mod registry;
pub mod registry_mv;
pub mod remove;
pub mod rename;
pub mod repo;
pub mod repo_list;
pub mod repo_setup;
pub mod repo_setup_commands;
pub mod schema;
pub mod setup;
pub mod skill;
pub mod status;
pub mod sync;
pub mod template;
pub mod whatsnew;

use clap::{Arg, ArgMatches, Command};

use wsp_core::output::Output;

/// Command categories for `--help` output. Each entry is (heading, [command_names]).
/// Command categories for `--help`, ordered by workflow stage.
const HELP_CATEGORIES: &[(&str, &[&str])] = &[
    (
        "Workspace",
        &[
            "new", "repo", "cd", "ls", "rename", "describe", "rm", "recover",
        ],
    ),
    ("Workflow", &["st", "diff", "log", "sync", "exec"]),
    (
        "Admin",
        &[
            "setup",
            "init",
            "registry",
            "template",
            "config",
            "doctor",
            "whatsnew",
            "skill",
            "completion",
            "help",
        ],
    ),
];

pub fn build_cli() -> Command {
    let repo_ws = Command::new("repo")
        // `repo rm` deletes a repo directory, so the wrapper steps out before
        // running the binary and returns afterwards. Which subcommand ran does
        // not matter to the wrapper: it goes back to where it was if that still
        // exists, and otherwise to whatever destination the binary reported.
        .add(crate::shellnav::ShellNav::vacates_and_follows())
        .about("Manage repos in the current workspace")
        .long_about(
            "Manage repos in the current workspace.\n\n\
             Add, remove, list, and fetch repos within the current workspace. Must be run \
             from inside a workspace directory.",
        )
        .subcommand(add::cmd())
        .subcommand(remove::cmd())
        .subcommand(fetch::cmd())
        .subcommand(repo_list::cmd())
        .subcommand(repo_setup::cmd())
        .subcommand(repo_setup_commands::cmd());

    #[allow(unused_mut)]
    let mut cli = Command::new("wsp")
        .disable_help_subcommand(true)
        .about("Multi-repo workspace manager")
        .long_about(
            "Multi-repo workspace manager.\n\n\
             wsp creates workspaces that span multiple git repositories, sharing a single \
             branch name across repos. Each repo is cloned from a local bare mirror, so \
             bootstrapping is fast and works offline once mirrors are populated.\n\n\
             Workspaces live in ~/dev/workspaces/<name>/ with a .wsp.yaml metadata file. \
             Inside a workspace, each repo is a normal git clone — no wsp-specific remotes \
             or config leak into .git/.",
        )
        .version(env!("WSP_VERSION_STRING"))
        .arg(
            Arg::new("json")
                .long("json")
                .global(true)
                .action(clap::ArgAction::SetTrue)
                .help("Output as JSON"),
        )
        .arg(
            Arg::new("git-progress")
                .long("git-progress")
                .global(true)
                .value_parser(wsp_core::git_policy::Mode::VALUES)
                .add(clap_complete::engine::ArgValueCandidates::new(|| {
                    wsp_core::git_policy::Mode::VALUES
                        .into_iter()
                        .map(clap_complete::CompletionCandidate::new)
                        .collect::<Vec<_>>()
                }))
                .help("Git progress: parallel captured rows or serial native interaction"),
        )
        .arg(
            Arg::new("paginate")
                .long("paginate")
                .global(true)
                .action(clap::ArgAction::SetTrue)
                .conflicts_with("no-pager")
                .help("Page help, diffs, logs, lists, status, release notes, and dry runs"),
        )
        .arg(
            Arg::new("no-pager")
                .long("no-pager")
                .global(true)
                .action(clap::ArgAction::SetTrue)
                .help("Do not page output"),
        )
        // Workspace commands
        .subcommand(new::cmd())
        .subcommand(delete::cmd())
        .subcommand(list::cmd())
        .subcommand(status::cmd())
        .subcommand(diff::cmd())
        .subcommand(log::cmd())
        .subcommand(sync::cmd())
        .subcommand(exec::cmd())
        .subcommand(cd::cmd())
        .subcommand(recover::cmd())
        .subcommand(rename::cmd())
        .subcommand(describe::cmd())
        // Workspace-scoped repo commands
        .subcommand(repo_ws)
        // Admin commands
        .subcommand(setup::cmd())
        .subcommand(init::cmd())
        .subcommand(registry::cmd())
        .subcommand(template::cmd())
        .subcommand(cfg::cmd())
        .subcommand(doctor::cmd())
        .subcommand(completion::cmd())
        .subcommand(whatsnew::cmd())
        .subcommand(skill::cmd())
        // Help with topic support
        .subcommand(help::cmd());

    #[cfg(feature = "codegen")]
    {
        cli = cli.subcommand(skill::generate_cmd().hide(true));
    }

    let cli = schema::attach(cli);

    // Build categorized help from the command definitions, then set
    // a custom help_template that replaces clap's flat subcommand list.
    let categorized = build_categorized_help(&cli);
    cli.help_template("{about-with-newline}\n{usage-heading} {usage}\n\n{options}\n{after-help}")
        .after_help(categorized)
}

/// Build categorized help text by introspecting subcommand about strings.
fn build_categorized_help(cli: &Command) -> String {
    use std::fmt::Write;

    let mut out = String::new();

    for (heading, names) in HELP_CATEGORIES {
        writeln!(out, "{}:", heading).unwrap();
        for name in *names {
            if let Some(sub) = cli.find_subcommand(name) {
                let about = sub.get_about().map(|a| a.to_string()).unwrap_or_default();
                let aliases: Vec<&str> = sub.get_visible_aliases().collect();
                let alias_suffix = if aliases.is_empty() {
                    String::new()
                } else {
                    format!(" [aliases: {}]", aliases.join(", "))
                };
                writeln!(out, "  {:12}{}{}", name, about, alias_suffix).unwrap();
            }
        }
        out.push('\n');
    }

    // Trim trailing newline
    while out.ends_with('\n') {
        out.pop();
    }

    out
}

pub fn dispatch(
    matches: &ArgMatches,
    context: &crate::context::InvocationContext,
) -> anyhow::Result<Output> {
    let host = || context.require_host_paths();
    match matches.subcommand() {
        // --- Workspace-scoped repo commands ---
        Some(("repo", sub)) => match sub.subcommand() {
            Some(("add", m)) => add::run(m, context),
            Some(("rm", m)) => remove::run_context(m, context),
            Some(("fetch", m)) => fetch::run_context(m, context),
            Some(("ls", m)) => repo_list::run_context(m, context),
            Some(("setup", m)) => repo_setup::run(m, host()?),
            Some(("setup-commands", m)) => repo_setup_commands::run(m, host()?),
            None => repo_list::run_context(sub, context),
            _ => unreachable!(),
        },

        // --- Workspace commands ---
        Some(("new", m)) => new::run(m, host()?),
        Some(("rm", m)) => delete::run(m, host()?),
        Some(("cd", m)) => cd::run(m, host()?),
        Some(("ls", m)) => list::run(m, host()?),
        Some(("st", m)) => status::run_context(m, context),
        Some(("diff", m)) => diff::run_context(m, context),
        Some(("log", m)) => log::run_context(m, context),
        Some(("sync", m)) => sync::run_context(m, context),
        Some(("exec", m)) => exec::run_context(m, context),
        Some(("recover", m)) => recover::run(m, host()?),
        Some(("rename", m)) => rename::run(m, host()?),
        Some(("describe", m)) => describe::run_context(m, context),

        // --- Admin commands (promoted from setup) ---
        Some(("registry", sub)) => registry::dispatch(sub, host()?),
        Some(("template", sub)) => template::dispatch(sub, host()?),
        Some(("config", sub)) => cfg::dispatch(sub, host()?),
        Some(("doctor", m)) => doctor::run_context(m, context),
        Some(("completion", m)) => completion::run(m),
        Some(("setup", m)) => setup::run(m, host()?),
        Some(("init", m)) => init::run(m, host()?),
        Some(("whatsnew", m)) => whatsnew::run(m),
        Some(("skill", m)) => skill::run(m),

        // --- Dev-only codegen ---
        #[cfg(feature = "codegen")]
        Some(("generate", m)) => skill::run_generate(m),
        // --- No subcommand: default behavior ---
        None => {
            if context.workspace.is_some() {
                status::run_context(matches, context)
            } else {
                let paths = host()?;
                let mut output = list::run(matches, paths)?;
                if let Output::WorkspaceList(ref mut wl) = output {
                    let is_first_run =
                        context.config.branch_prefix.is_none() && context.config.repos.is_empty();
                    // Do not clobber a footer `list::run` already set. It
                    // reports workspaces that are recoverable but expiring,
                    // which outranks navigation advice: the advice is always
                    // re-derivable, the deadline is not. Bare `wsp` is the
                    // likely next keystroke after `wsp rm`, since the wrapper
                    // has just moved you out of the workspace.
                    if wl.hint.is_none() {
                        wl.hint = Some(if is_first_run {
                            "New to wsp? Run `wsp setup` to get started.".to_string()
                        } else if wl.workspaces.is_empty() {
                            // Nothing to cd into, so don't suggest it.
                            "No workspaces yet. Run `wsp new <name>` to make one.".to_string()
                        } else {
                            "Not in a workspace. Use `wsp cd <name>` to enter one.".to_string()
                        });
                    }
                }
                Ok(output)
            }
        }
        _ => unreachable!(),
    }
}

/// The `--json` contract table, shared with `tests/json_contract.rs`.
#[cfg(test)]
#[path = "../../tests/json_contract/table.rs"]
mod json_table;

#[cfg(test)]
mod tests {
    use super::*;

    /// Commands where a required workspace positional is intentional.
    ///
    /// cd: navigates TO a named workspace; CWD detection is not meaningful.
    const WORKSPACE_REQUIRED_ALLOWLIST: &[&str] = &["cd"];

    /// Every command with a `workspace` positional arg must make it optional
    /// (CWD detection fallback) unless explicitly allowlisted.
    ///
    /// See design-tenets.md "Workspace from context" tenet.
    ///
    /// For multi-positional commands (e.g. `describe [workspace] <text>`),
    /// the first positional may be clap-required since at least one arg is
    /// needed, but the runtime treats the single-arg case as
    /// "workspace from CWD + arg is payload." Those are verified separately
    /// Commands ask where the *user* is, not where this process is.
    ///
    /// The wrapper steps the shell out of the way before running commands that
    /// delete or move the directory it is standing in, and forwards the original
    /// location in `WSP_PWD`. A command reading `std::env::current_dir()`
    /// therefore sees the wrapper's scratch stop instead of the user, and
    /// workspace detection silently resolves to the wrong place or fails.
    ///
    /// Which wrapper cases vacate changes over time, so this is not scoped to
    /// today's set: `shellcd::invocation_dir()` reads `WSP_PWD` and falls back
    /// to the process cwd, so it is correct everywhere and costs nothing.
    #[test]
    fn the_cli_asks_where_the_user_is() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/cli");
        let mut offenders = Vec::new();
        for entry in std::fs::read_dir(dir).expect("read cli dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let src = std::fs::read_to_string(&path).expect("read source");
            // Split so this line does not match itself, and skip comments so
            // prose about the rule is not mistaken for a breach of it.
            let needle = concat!("std::env::", "current_dir()");
            for (n, line) in src.lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                if line.contains(needle) {
                    offenders.push(format!(
                        "{}:{}",
                        path.file_name().unwrap().to_string_lossy(),
                        n + 1
                    ));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "these read the process cwd instead of the user's directory: {offenders:?}\n  \
             Use `crate::shellcd::invocation_dir()`, which honours WSP_PWD and \
             falls back to the process cwd when it is unset."
        );
    }

    /// in `test_multi_positional_workspace_parses_without_name`.
    #[test]
    fn test_workspace_arg_is_optional() {
        let cli = build_cli();
        check_subcommands(cli.get_subcommands(), &[]);
    }

    fn check_subcommands<'a>(commands: impl Iterator<Item = &'a Command>, parent_path: &[&str]) {
        for sub in commands {
            let name = sub.get_name();
            let mut path = parent_path.to_vec();
            path.push(name);
            let full_name = path.join(" ");

            for arg in sub.get_arguments() {
                if arg.get_id() != "workspace" || !arg.is_positional() {
                    continue;
                }

                // Multi-positional commands handle the optional workspace via
                // runtime dispatch, so clap may still mark the first positional
                // as required. Skip the introspection check for those and rely
                // on the parse-based test below.
                let has_other_positionals = sub
                    .get_arguments()
                    .any(|a| a.is_positional() && a.get_id() != "workspace");

                if arg.is_required_set() && !has_other_positionals {
                    assert!(
                        WORKSPACE_REQUIRED_ALLOWLIST.contains(&name),
                        "command '{}' has a required workspace positional with no \
                         other positionals; workspace should be optional with CWD \
                         fallback (see design-tenets.md 'Workspace from context'). \
                         If requiring it is intentional, add '{}' to \
                         WORKSPACE_REQUIRED_ALLOWLIST in cli/mod.rs with a comment.",
                        full_name,
                        name,
                    );
                }
            }

            check_subcommands(sub.get_subcommands(), &path);
        }
    }

    /// Multi-positional commands must parse successfully with just the
    /// non-workspace arg(s), proving workspace is truly optional at the
    /// parsing level.
    #[test]
    fn test_multi_positional_workspace_parses_without_name() {
        let cases: &[(&str, &[&str])] = &[
            ("describe", &["some description"]),
            ("rename", &["new-name"]),
            ("exec", &["--", "echo", "hello"]),
        ];

        for (name, args) in cases {
            let mut argv = vec!["wsp", name];
            argv.extend_from_slice(args);
            let result = build_cli().try_get_matches_from(argv);
            assert!(
                result.is_ok(),
                "command '{}' should parse with workspace omitted (error: {})",
                name,
                result.unwrap_err(),
            );
        }
    }

    /// Every non-hidden leaf command has a `--json` row or an exemption.
    ///
    /// `tests/json_contract.rs` runs each row against the real binary; this
    /// compares the table with the clap tree. Equality both ways, so a command
    /// without a row fails and so does a row for a command that is gone.
    #[test]
    fn test_every_command_has_a_json_row_or_an_exemption() {
        fn leaves(command: &Command, path: &[&str], out: &mut std::collections::BTreeSet<String>) {
            let children: Vec<&Command> = command
                .get_subcommands()
                .filter(|sub| !sub.is_hide_set())
                .collect();
            if children.is_empty() {
                out.insert(path.join(" "));
            }
            for child in children {
                let mut next = path.to_vec();
                next.push(child.get_name());
                leaves(child, &next, out);
            }
        }
        let cli = build_cli();
        let mut found = std::collections::BTreeSet::new();
        for top in cli.get_subcommands().filter(|sub| !sub.is_hide_set()) {
            leaves(top, &[top.get_name()], &mut found);
        }
        assert!(found.len() > 40, "walked only {found:?}");

        let rows: std::collections::BTreeSet<String> = json_table::ROWS
            .iter()
            .map(|row| row.path.to_string())
            .collect();
        let exempt: std::collections::BTreeSet<String> = json_table::EXEMPT
            .iter()
            .map(|(path, reason)| {
                assert!(!reason.is_empty(), "{path}: an exemption needs a reason");
                path.to_string()
            })
            .collect();
        assert_eq!(rows.len(), json_table::ROWS.len(), "duplicate row paths");
        assert!(
            rows.is_disjoint(&exempt),
            "both a row and exempt: {:?}",
            rows.intersection(&exempt).collect::<Vec<_>>()
        );
        let covered: std::collections::BTreeSet<String> = rows.union(&exempt).cloned().collect();
        let missing: Vec<&String> = found.difference(&covered).collect();
        let stale: Vec<&String> = covered.difference(&found).collect();
        assert!(
            missing.is_empty() && stale.is_empty(),
            "the CLI and crates/wsp/tests/json_contract/table.rs disagree.\n  \
             commands with no row and no exemption: {missing:?}\n  \
             entries for commands that no longer exist: {stale:?}\n  \
             Give each new command a row in ROWS (a success invocation and an \
             error invocation, both under --json) or an EXEMPT entry with a \
             reason; delete entries for removed commands."
        );
    }

    /// Agents learn the command surface from the quick reference in
    /// `skills/wsp-manage/SKILL.md`, so a command missing there is one they do
    /// not know to try. Read from the committed file, which CI keeps fresh, so
    /// this runs without the `codegen` feature.
    #[test]
    fn test_every_json_command_is_in_the_agent_quick_reference() {
        let skill = include_str!("../../../../skills/wsp-manage/SKILL.md");
        let reference = skill
            .split_once("## Quick Reference")
            .and_then(|(_, rest)| rest.split_once("## JSON Output"))
            .map(|(reference, _)| reference)
            .expect("SKILL.md has a quick reference before its JSON section");
        let missing: Vec<&str> = json_table::ROWS
            .iter()
            .map(|row| row.path)
            .filter(|path| {
                let usage = format!("wsp {path} ");
                !reference.lines().any(|line| line.starts_with(&usage))
            })
            .collect();
        assert!(
            missing.is_empty(),
            "the SKILL.md quick reference does not list: {missing:?}\n  \
             Add each command to a section in `run_generate` (cli/skill.rs) and \
             run `just skill`."
        );
    }

    /// `--schema` covers exactly the commands with a `--json` row: a row
    /// without a schema leaves agents guessing, and a schema for an exempt
    /// command describes output it does not print.
    #[test]
    fn test_every_json_row_has_a_schema_and_no_exemption_does() {
        fn find<'a>(cli: &'a Command, path: &str) -> &'a Command {
            path.split(' ').fold(cli, |cmd, name| {
                cmd.find_subcommand(name)
                    .unwrap_or_else(|| panic!("no command `{path}`"))
            })
        }
        let has_flag = |cmd: &Command| cmd.get_arguments().any(|a| a.get_id() == schema::FLAG);

        let rows: std::collections::BTreeSet<&str> =
            json_table::ROWS.iter().map(|row| row.path).collect();
        let schemas: std::collections::BTreeSet<&str> =
            schema::SCHEMAS.iter().map(|(path, _)| *path).collect();
        assert_eq!(
            schemas.len(),
            schema::SCHEMAS.len(),
            "duplicate schema paths"
        );
        assert_eq!(
            rows,
            schemas,
            "cli/schema.rs SCHEMAS and tests/json_contract/table.rs ROWS disagree.\n  \
             rows with no schema: {:?}\n  schemas with no row: {:?}",
            rows.difference(&schemas).collect::<Vec<_>>(),
            schemas.difference(&rows).collect::<Vec<_>>()
        );

        let cli = build_cli();
        for path in &rows {
            assert!(has_flag(find(&cli, path)), "wsp {path} has no --schema");
            assert!(schema::for_command(path).is_some(), "wsp {path}: no schema");
        }
        for (path, _) in json_table::EXEMPT {
            assert!(
                !has_flag(find(&cli, path)),
                "exempt wsp {path} has --schema"
            );
            assert!(schema::for_command(path).is_none(), "exempt wsp {path}");
        }
    }

    #[test]
    fn test_new_command_accepts_create_alias() {
        let matches = build_cli()
            .try_get_matches_from(["wsp", "create", "my-workspace"])
            .expect("create alias should parse");

        assert_eq!(matches.subcommand_name(), Some("new"));
    }

    #[test]
    fn config_global_flag_accepts_both_positions_and_settings_alias() {
        for name in ["config", "settings"] {
            for args in [
                vec!["wsp", name, "--global", "set", "sync-strategy", "merge"],
                vec!["wsp", name, "set", "--global", "sync-strategy", "merge"],
            ] {
                let matches = build_cli().try_get_matches_from(args).unwrap();
                assert_eq!(matches.subcommand_name(), Some("config"));
                let set = matches
                    .subcommand_matches("config")
                    .unwrap()
                    .subcommand_matches("set")
                    .unwrap();
                assert!(set.get_flag("global"));
                assert_eq!(set.get_one::<String>("key").unwrap(), "sync-strategy");
            }
        }
    }

    #[test]
    fn paginate_help_describes_the_eligible_output_contract() {
        let cli = build_cli();
        let paginate = cli
            .get_arguments()
            .find(|arg| arg.get_id() == "paginate")
            .expect("global --paginate argument");
        assert_eq!(
            paginate.get_help().map(ToString::to_string).as_deref(),
            Some("Page help, diffs, logs, lists, status, release notes, and dry runs")
        );
    }
}
