---
type: code
title: Templates
description: Saved, shareable workspace definitions
resource:
  - crates/wsp-core/src/template.rs
  - crates/wsp/src/cli/template.rs
---
- `Template` (in `crates/wsp-core/src/template.rs`) lists `TemplateRepo` URLs
  plus optional `TemplateConfig` overrides, agent-md content and setup
  commands. `save`, `load`, `list`, `rename` and `delete` manage one YAML file
  per template. Names pass `validate_name`.
- Running wsp new with a template creates a workspace from one.
  `cli/template.rs` implements the template subcommands (new, import, export,
  show, repo, config, agent-md, setup-commands). Adding or removing a template
  repo answers with the template's new contents (`TemplateShowOutput`).
