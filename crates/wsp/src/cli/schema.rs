//! `wsp <command> --schema`: the JSON Schema of a command's `--json` output.
//!
//! The schema is generated from the same structs that serialize the output,
//! so it cannot drift from what the command prints. It is answered before
//! config, workspace detection or anything else is touched: an agent can ask
//! from any directory, with a broken config, and nothing runs.
//!
//! [`SCHEMAS`] says which output types each command can answer with. The flag
//! is attached to exactly those commands, and a test holds the list equal to
//! the rows of the `--json` contract table.

use clap::{Arg, ArgMatches, Command};
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde_json::Value;
use wsp_core::output::{
    ConfigGetOutput, ConfigListOutput, DiffOutput, DoctorOutput, ErrorOutput, ExecOutput,
    FetchOutput, ImportOutput, LogOutput, MutationOutput, PathOutput, RegistryMoveOutput,
    RepoListOutput, SetupCommandsOutput, StatusOutput, SyncAbortOutput, SyncOutput,
    TemplateListOutput, TemplateShowOutput, WorkspaceListOutput, WorkspaceRemoveOutput,
    WorkspaceRepoListOutput,
};

/// The flag's id and long name.
pub const FLAG: &str = "schema";

/// Adds one output type's schema to the generator and returns a reference to it.
type Output = fn(&mut SchemaGenerator) -> Schema;

fn of<T: JsonSchema>(generator: &mut SchemaGenerator) -> Schema {
    generator.subschema_for::<T>()
}

const MUTATION: &[Output] = &[of::<MutationOutput>];
const CONFIG_GET: &[Output] = &[of::<ConfigGetOutput>];
const SETUP_COMMANDS: &[Output] = &[of::<SetupCommandsOutput>];

/// Every command that answers `--json`, by space-separated path, and the
/// success types it can print. More than one means the arguments choose:
/// `sync --abort` answers differently from `sync`.
#[rustfmt::skip]
pub const SCHEMAS: &[(&str, &[Output])] = &[
    ("new", MUTATION),
    ("cd", &[of::<PathOutput>]),
    ("ls", &[of::<WorkspaceListOutput>]),
    ("rename", MUTATION),
    ("describe", MUTATION),
    ("rm", &[of::<WorkspaceRemoveOutput>]),
    ("recover", MUTATION),
    ("repo add", MUTATION),
    ("repo ls", &[of::<WorkspaceRepoListOutput>]),
    ("repo fetch", &[of::<FetchOutput>]),
    ("repo setup", MUTATION),
    ("repo setup-commands add", MUTATION),
    ("repo setup-commands ls", SETUP_COMMANDS),
    ("repo setup-commands rm", MUTATION),
    ("repo setup-commands clear", MUTATION),
    ("repo rm", MUTATION),
    ("st", &[of::<StatusOutput>]),
    ("diff", &[of::<DiffOutput>]),
    ("log", &[of::<LogOutput>]),
    ("sync", &[of::<SyncOutput>, of::<SyncAbortOutput>]),
    ("exec", &[of::<ExecOutput>]),
    ("registry add", &[of::<MutationOutput>, of::<ImportOutput>]),
    ("registry ls", &[of::<RepoListOutput>]),
    ("registry mv", &[of::<RegistryMoveOutput>]),
    ("registry rm", MUTATION),
    ("template new", MUTATION),
    ("template ls", &[of::<TemplateListOutput>]),
    ("template show", &[of::<TemplateShowOutput>]),
    ("template export", MUTATION),
    ("template import", MUTATION),
    ("template rename", MUTATION),
    ("template rm", MUTATION),
    ("template repo add", &[of::<TemplateShowOutput>]),
    ("template repo rm", &[of::<TemplateShowOutput>]),
    ("template config set", MUTATION),
    ("template config get", CONFIG_GET),
    ("template config unset", MUTATION),
    ("template agent-md set", MUTATION),
    ("template agent-md unset", MUTATION),
    ("template setup-commands add", MUTATION),
    ("template setup-commands ls", SETUP_COMMANDS),
    ("template setup-commands rm", MUTATION),
    ("template setup-commands clear", MUTATION),
    ("config ls", &[of::<ConfigListOutput>]),
    ("config get", CONFIG_GET),
    ("config set", MUTATION),
    ("config unset", MUTATION),
    ("doctor", &[of::<DoctorOutput>]),
    ("skill show", &[of::<crate::cli::skill::SkillOutput>]),
];

fn flag() -> Arg {
    Arg::new(FLAG)
        .long(FLAG)
        .action(clap::ArgAction::SetTrue)
        .help("[read-only] Print the JSON Schema of this command's --json output and exit")
        .long_help(
            "[read-only] Print the JSON Schema of this command's --json output and exit.\n\n\
             The schema (JSON Schema 2020-12) is generated from the types that produce the \
             output, so it always matches this binary. Every field carries a description. \
             The top level is a oneOf: the success shape, or {\"error\": \"...\"} on failure. \
             Nothing else runs: no config is read and no workspace is needed.",
        )
}

/// Attach `--schema` to every command in [`SCHEMAS`].
///
/// Panics if a path names no command, which the CLI unit tests catch.
pub fn attach(cli: Command) -> Command {
    // `mut_subcommands` rather than `mut_subcommand`, which moves the edited
    // subcommand to the end and so reorders `--help`.
    fn at(cmd: Command, path: &[&str]) -> Command {
        match path.split_first() {
            None => cmd.arg(flag()),
            Some((name, rest)) => {
                assert!(
                    cmd.find_subcommand(name).is_some(),
                    "--schema table names `{name}`, which `{}` does not have",
                    cmd.get_name()
                );
                cmd.mut_subcommands(|sub| {
                    if sub.get_name() == *name {
                        at(sub, rest)
                    } else {
                        sub
                    }
                })
            }
        }
    }
    SCHEMAS.iter().fold(cli, |cli, (path, _)| {
        let path: Vec<&str> = path.split(' ').collect();
        at(cli, &path)
    })
}

/// The schema asked for by arguments that failed to parse, if they asked.
///
/// The schema does not depend on a command's arguments, so `--schema` must
/// not need them: `wsp template show --schema` has no template name, and clap
/// rejects it. Parsing again with errors ignored still records which command
/// and flags were given, and clap stays the one that decides what was typed.
/// Relaxing the definitions instead (`required_unless_present`, group
/// membership) would print required arguments as optional in `--help`, and
/// `Arg::exclusive` rejects a global flag after the subcommand, as in
/// `wsp st --schema --json`.
pub fn requested_despite_error(args: &[std::ffi::OsString]) -> Option<Value> {
    let matches = super::build_cli()
        .ignore_errors(true)
        .try_get_matches_from(args)
        .ok()?;
    requested(&matches)
}

/// The schema for the command these matches select, if `--schema` was given.
pub fn requested(matches: &ArgMatches) -> Option<Value> {
    let mut path = Vec::new();
    let mut leaf = matches;
    while let Some((name, sub)) = leaf.subcommand() {
        path.push(name);
        leaf = sub;
    }
    let asked = leaf
        .try_get_one::<bool>(FLAG)
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false);
    if !asked {
        return None;
    }
    for_command(&path.join(" "))
}

/// The JSON Schema of `wsp <path> --json`, or `None` for a command that has
/// no JSON output.
pub fn for_command(path: &str) -> Option<Value> {
    let (_, outputs) = SCHEMAS.iter().find(|(p, _)| *p == path)?;
    let mut generator = SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator();

    let mut success: Vec<Schema> = outputs
        .iter()
        .map(|output| output(&mut generator))
        .collect();
    let success = if success.len() == 1 {
        success.remove(0)
    } else {
        json_schema!({
            "description": "The success shape. Which one depends on the arguments.",
            "anyOf": success,
        })
    };
    let error = generator.subschema_for::<ErrorOutput>();
    let meta = generator.settings().meta_schema.clone();
    let definitions = generator.take_definitions(true);

    let mut root = json_schema!({
        "title": format!("wsp {path} --json"),
        "description": "Stdout of this command under --json: exactly one JSON value. \
            The first shape is the success, printed with exit code 0, or 1 when the \
            command completed but a repo inside it failed. The second is every failure, \
            usage errors included.",
        "oneOf": [success, error],
        "$defs": definitions,
    });
    if let Some(meta) = meta {
        root.insert("$schema".into(), Value::from(meta.into_owned()));
    }
    Some(root.to_value())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every property and definition in `value` that lacks a `description`,
    /// as JSON pointers.
    fn undescribed(value: &Value, at: &str, missing: &mut Vec<String>) {
        let Value::Object(object) = value else {
            if let Value::Array(items) = value {
                for (i, item) in items.iter().enumerate() {
                    undescribed(item, &format!("{at}/{i}"), missing);
                }
            }
            return;
        };
        for (key, child) in object {
            let here = format!("{at}/{key}");
            if key == "properties" || key == "$defs" {
                for (name, schema) in child.as_object().into_iter().flatten() {
                    if schema.get("description").and_then(Value::as_str).is_none() {
                        missing.push(format!("{here}/{name}"));
                    }
                }
            }
            undescribed(child, &here, missing);
        }
    }

    #[test]
    fn every_field_and_type_has_a_description() {
        let mut missing = Vec::new();
        for (path, _) in SCHEMAS {
            let schema = for_command(path).unwrap();
            assert!(
                schema.get("description").is_some(),
                "{path}: no root description"
            );
            undescribed(&schema, &format!("wsp {path} --schema#"), &mut missing);
        }
        missing.sort();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "these have no description; give the struct or field a doc comment:\n  {}",
            missing.join("\n  ")
        );
    }

    #[test]
    fn schemas_are_valid_json_schema() {
        for (path, _) in SCHEMAS {
            let schema = for_command(path).unwrap();
            jsonschema::meta::validate(&schema)
                .unwrap_or_else(|e| panic!("wsp {path} --schema is not valid JSON Schema: {e}"));
            assert_eq!(
                schema["$schema"], "https://json-schema.org/draft/2020-12/schema",
                "{path}"
            );
        }
    }

    #[test]
    fn a_command_without_json_output_has_no_schema() {
        assert!(for_command("whatsnew").is_none());
        assert!(for_command("no such command").is_none());
    }
}
