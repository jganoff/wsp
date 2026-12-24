---
type: code
title: The --json contract and --schema
description: How --json output is typed, documented, published as JSON Schema and tested
resource:
  - crates/wsp-core/src/output.rs
  - crates/wsp/src/cli/schema.rs
  - crates/wsp/src/cli/skill.rs
  - crates/wsp/tests/json_contract.rs
  - crates/wsp/tests/json_contract/table.rs
  - crates/wsp/tests/agent_contract.rs
---
- `output.rs` holds every struct a command serializes under `--json`. Each one
  derives `Serialize` and `JsonSchema`, and every struct and field carries a
  doc comment, which becomes its schema `description`.
- `schema.rs` `SCHEMAS` maps each command path to the output types it can
  print. `attach` adds `--schema` to exactly those commands. `for_command`
  builds a 2020-12 schema whose root is a `oneOf` of the success shape and
  `ErrorOutput`. `requested` / `requested_despite_error` answer `--schema` even
  when required arguments are missing.
- `table.rs` lists one `ROWS` entry per command, plus `EXEMPT` commands with
  reasons. `json_contract.rs` runs every row and validates each output against
  the command's `--schema`, with undeclared fields forbidden.
- `skill.rs` generates `skills/wsp-manage/SKILL.md` (`just skill`), with one
  sample per output type. `agent_contract.rs` fails when a serialized field
  appears in no sample.
