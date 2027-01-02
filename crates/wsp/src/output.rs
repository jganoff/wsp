use std::io::{IsTerminal, Write};

use anyhow::{Result, bail};
use owo_colors::{OwoColorize, Stream::Stderr};
use tabwriter::TabWriter;
use terminal_size::{Width, terminal_size};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use serde::Serialize;
// Wildcard re-export: this module is the binary rendering layer and deliberately
// has access to every output type from wsp-core. Types are not re-exported
// publicly from this module — the glob stays internal to crates/wsp.
use wsp_core::output::*;

// ---------------------------------------------------------------------------
// GC warning printer (owo-colors belongs in the binary crate)
// ---------------------------------------------------------------------------

/// Print a gc workspace warning to stderr with bold+yellow ANSI styling.
pub fn print_gc_warning(warning: &str) {
    wsp_core::progress::eprintln!(
        "{}",
        warning
            .if_supports_color(Stderr, |t| t.bold())
            .if_supports_color(Stderr, |t| t.yellow())
    );
}

// ---------------------------------------------------------------------------
// Table helper
// ---------------------------------------------------------------------------

pub struct Table {
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    max_width: Option<usize>,
}

impl Table {
    pub fn new(headers: Vec<String>) -> Self {
        Table {
            headers,
            rows: Vec::new(),
            max_width: None,
        }
    }

    /// Soft-wrap the final column so the table fits within `width` display cells.
    pub fn wrap_last_column_to(&mut self, width: usize) {
        self.max_width = Some(width);
    }

    pub fn add_row(&mut self, columns: Vec<String>) -> Result<()> {
        if columns.len() != self.headers.len() {
            bail!(
                "row has {} columns, expected {}",
                columns.len(),
                self.headers.len()
            );
        }
        self.rows.push(columns);
        Ok(())
    }

    pub fn render(&mut self, dest: &mut impl Write) -> Result<()> {
        if self.headers.is_empty() {
            return Ok(());
        }

        let buf = render_buf(&self.headers, &self.rows, self.max_width)?;
        dest.write_all(&buf)?;
        Ok(())
    }
}

fn render_buf(
    headers: &[String],
    rows: &[Vec<String>],
    max_width: Option<usize>,
) -> Result<Vec<u8>> {
    if headers.is_empty() {
        return Ok(Vec::new());
    }

    let headers: Vec<String> = headers.iter().map(|h| h.to_uppercase()).collect();
    let mut rows: Vec<Vec<Vec<String>>> = rows
        .iter()
        .map(|row| row.iter().map(|cell| hard_lines(cell)).collect())
        .collect();
    let last = headers.len() - 1;
    let mut widths: Vec<usize> = headers.iter().map(|h| display_width(h)).collect();

    for row in &rows {
        for (column, lines) in row.iter().enumerate().take(last) {
            widths[column] = widths[column].max(
                lines
                    .iter()
                    .map(|line| display_width(line))
                    .max()
                    .unwrap_or(0),
            );
        }
    }

    if let Some(max_width) = max_width {
        let description_start = widths[..last].iter().sum::<usize>() + 2 * last;
        let available = max_width.saturating_sub(description_start);
        const MIN_LAST_COLUMN_WIDTH: usize = 20;
        if available >= MIN_LAST_COLUMN_WIDTH {
            for row in &mut rows {
                row[last] = row[last]
                    .iter()
                    .flat_map(|line| soft_wrap(line, available))
                    .collect();
            }
        }
    }

    for row in &rows {
        for (column, lines) in row.iter().enumerate() {
            widths[column] = widths[column].max(
                lines
                    .iter()
                    .map(|line| display_width(line))
                    .max()
                    .unwrap_or(0),
            );
        }
    }

    let mut out = Vec::new();
    write_physical_row(&mut out, &headers, &widths)?;
    for row in rows {
        let height = row.iter().map(Vec::len).max().unwrap_or(1);
        for line_index in 0..height {
            let physical: Vec<&str> = row
                .iter()
                .map(|cell| cell.get(line_index).map_or("", String::as_str))
                .collect();
            write_physical_row(&mut out, &physical, &widths)?;
        }
    }
    Ok(out)
}

fn display_width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

fn hard_lines(cell: &str) -> Vec<String> {
    let cell = cell.trim_end_matches(['\r', '\n']);
    if cell.is_empty() {
        return vec![String::new()];
    }
    cell.split('\n')
        .map(|line| {
            line.strip_suffix('\r')
                .unwrap_or(line)
                .replace('\t', "    ")
        })
        .collect()
}

fn soft_wrap(line: &str, width: usize) -> Vec<String> {
    if line.is_empty() || display_width(line) <= width {
        return vec![line.to_string()];
    }

    let mut lines = Vec::new();
    let mut current = String::new();
    for word in line.split_whitespace() {
        let separator = usize::from(!current.is_empty());
        if display_width(&current) + separator + display_width(word) <= width {
            if separator == 1 {
                current.push(' ');
            }
            current.push_str(word);
            continue;
        }
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
        }
        for ch in word.chars() {
            let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
            if !current.is_empty() && display_width(&current) + ch_width > width {
                lines.push(std::mem::take(&mut current));
            }
            current.push(ch);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn write_physical_row(
    out: &mut Vec<u8>,
    columns: &[impl AsRef<str>],
    widths: &[usize],
) -> Result<()> {
    for (index, column) in columns.iter().enumerate() {
        let column = column.as_ref();
        write!(out, "{}", column)?;
        if index + 1 < columns.len() {
            let padding = widths[index].saturating_sub(display_width(column)) + 2;
            write!(out, "{}", " ".repeat(padding))?;
        }
    }
    writeln!(out)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Central render function + exit_code
// ---------------------------------------------------------------------------

pub fn render(output: Output, json: bool, pager_policy: crate::pager::Policy) -> Result<()> {
    if json {
        let _handoff = wsp_core::progress::suspend();
        return match output {
            Output::None => Ok(()),
            Output::RepoList(v) => print_json(&v),
            Output::TemplateList(v) => print_json(&v),
            Output::TemplateShow(v) => print_json(&v),
            Output::WorkspaceList(v) => print_json(&v),
            Output::WorkspaceNames(_) => unreachable!("wsp ls --quiet conflicts with --json"),
            Output::WorkspaceRepoList(v) => print_json(&v),
            Output::Status(v) => print_json(&v),
            Output::Diff(v) => print_json(&v),
            Output::Log(v) => print_json(&v),
            Output::Exec(v) => print_json(&v),
            Output::Fetch(v) => print_json(&v),
            Output::Sync(v) => print_json(&v),
            Output::SyncAbort(v) => print_json(&v),
            Output::ConfigList(v) => print_json(&v),
            Output::ConfigGet(v) => print_json(&v),
            Output::Mutation(v) => print_json(&v),
            Output::WorkspaceRemove(v) => print_json(&v),
            Output::Import(v) => print_json(&v),
            Output::RegistryMove(v) => print_json(&v),
            Output::Path(v) => print_json(&v),
            Output::Doctor(v) => print_json(&v),
            Output::SetupCommands(v) => print_json(&v),
        };
    }
    if pager_policy == crate::pager::Policy::Always && is_standard_pageable(&output) {
        let mut buf = Vec::new();
        let mut stderr = std::io::stderr();
        render_text(output, pager_policy, &mut buf, &mut stderr)?;
        return crate::pager::write(&buf, pager_policy, crate::pager::Config::Standard);
    }
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    if matches!(output, Output::Diff(_) | Output::Log(_)) {
        // Keep pager preparation visible until the pager takes over the terminal.
        render_text(output, pager_policy, &mut stdout, &mut stderr)
    } else {
        let _handoff = wsp_core::progress::suspend();
        render_text(output, pager_policy, &mut stdout, &mut stderr)
    }
}

fn is_standard_pageable(output: &Output) -> bool {
    match output {
        Output::RepoList(_)
        | Output::TemplateList(_)
        | Output::TemplateShow(_)
        | Output::WorkspaceList(_)
        | Output::WorkspaceNames(_)
        | Output::WorkspaceRepoList(_)
        | Output::Status(_)
        | Output::ConfigList(_)
        | Output::SetupCommands(_) => true,
        Output::Sync(v) => v.dry_run,
        Output::None
        | Output::Diff(_)
        | Output::Log(_)
        | Output::Exec(_)
        | Output::Fetch(_)
        | Output::SyncAbort(_)
        | Output::ConfigGet(_)
        | Output::Mutation(_)
        | Output::WorkspaceRemove(_)
        | Output::Import(_)
        | Output::RegistryMove(_)
        | Output::Path(_)
        | Output::Doctor(_) => false,
    }
}

fn render_text(
    output: Output,
    pager_policy: crate::pager::Policy,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<()> {
    match output {
        Output::None => Ok(()),
        Output::RepoList(v) => render_repo_list_table(v, out),
        Output::TemplateList(v) => render_template_list_table(v, out),
        Output::TemplateShow(v) => render_template_show_text(v, out),
        Output::WorkspaceList(v) => render_workspace_list_table(v, out),
        Output::WorkspaceNames(v) => render_workspace_names(v, out),
        Output::WorkspaceRepoList(v) => render_workspace_repo_list_table(v, out),
        Output::Status(v) => render_status_table(v, out),
        Output::Diff(v) => render_diff_text(v, pager_policy),
        Output::Log(v) => render_log_text(v, pager_policy),
        Output::Exec(_) => Ok(()), // text output handled inline during execution
        Output::Fetch(v) => render_fetch_text(v),
        Output::Sync(v) => render_sync_text(v, out),
        Output::SyncAbort(v) => render_sync_abort_text(v),
        Output::ConfigList(v) => render_config_list_text(v, out),
        Output::ConfigGet(v) => render_config_get_text(v),
        Output::Mutation(v) => render_mutation_text(v),
        Output::WorkspaceRemove(v) => render_workspace_remove_text(v, out, err),
        Output::Import(v) => render_import_text(v),
        Output::RegistryMove(v) => render_registry_move_text(v),
        Output::Path(v) => render_path_text(v),
        Output::Doctor(_) => Ok(()), // text output handled inline during run
        Output::SetupCommands(v) => render_setup_commands_text(v, out),
    }
}

/// Returns non-zero exit code for batch outputs with failures.
pub fn exit_code(output: &Output) -> i32 {
    match output {
        Output::Mutation(v) if !v.ok => 1,
        Output::Exec(v) if v.repos.iter().any(|r| !r.ok) => 1,
        Output::Fetch(v) if v.repos.iter().any(|r| !r.ok) => 1,
        Output::Sync(v)
            if v.repos
                .iter()
                .any(|r| matches!(r.status, SyncRepoStatus::Paused)) =>
        {
            2
        }
        Output::Sync(v)
            if v.repos
                .iter()
                .any(|r| matches!(r.status, SyncRepoStatus::Failed)) =>
        {
            1
        }
        Output::SyncAbort(v) if v.repos.iter().any(|r| !r.ok) => 1,
        Output::WorkspaceRemove(v) if v.removals.iter().any(|r| !r.ok) => 1,
        Output::Import(v) if !v.failed.is_empty() => 1,
        Output::RegistryMove(v) if !v.failed.is_empty() => 1,
        Output::Doctor(v) => crate::cli::doctor::exit_code(v),
        _ => 0,
    }
}

fn print_json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

// ---------------------------------------------------------------------------
// Text/table renderers
// ---------------------------------------------------------------------------

fn render_repo_list_table(v: RepoListOutput, out: &mut impl Write) -> Result<()> {
    if v.repos.is_empty() {
        writeln!(out, "No repos registered.")?;
        return Ok(());
    }
    let mut table = Table::new(vec![
        "Identity".to_string(),
        "Shortname".to_string(),
        "URL".to_string(),
    ]);
    for r in &v.repos {
        table.add_row(vec![r.identity.clone(), r.shortname.clone(), r.url.clone()])?;
    }
    table.render(out)
}

fn render_template_list_table(v: TemplateListOutput, out: &mut impl Write) -> Result<()> {
    if v.templates.is_empty() {
        writeln!(out, "No templates defined.")?;
        return Ok(());
    }
    let mut table = Table::new(vec!["Name".to_string(), "Repos".to_string()]);
    for t in &v.templates {
        table.add_row(vec![t.name.clone(), t.repo_count.to_string()])?;
    }
    table.render(out)
}

fn render_template_show_text(v: TemplateShowOutput, out: &mut impl Write) -> Result<()> {
    writeln!(out, "Template {:?}:", v.name)?;
    for r in &v.repos {
        writeln!(
            out,
            "  {} ({})",
            wsp_core::giturl::display_identity(&r.identity),
            r.url
        )?;
    }
    Ok(())
}

fn render_workspace_list_table(v: WorkspaceListOutput, out: &mut impl Write) -> Result<()> {
    let removed = match v.state {
        ListState::Removed => true,
        ListState::Active => false,
    };
    if v.workspaces.is_empty() {
        writeln!(
            out,
            "{}",
            if removed {
                "No removed workspaces."
            } else {
                "No workspaces."
            }
        )?;
        // Still print the footer: removing your only workspace is exactly when
        // you most need to hear that it is recoverable.
        if let Some(hint) = &v.hint {
            writeln!(out, "\n{}", hint)?;
        }
        return Ok(());
    }
    // The last two columns differ by set: an active workspace has a creation
    // date and a description, a removed one has neither -- what matters is when
    // it went and how long is left.
    // The column appears only when something measured a size, so the default
    // table is unchanged and `--size` is the only thing that widens it.
    let sized = v.workspaces.iter().any(|w| w.size_bytes.is_some());
    let mut headers = vec![
        "Name".to_string(),
        "Branch".to_string(),
        "Repos".to_string(),
    ];
    if sized {
        headers.push("Size".to_string());
    }
    headers.extend(
        if removed {
            ["Removed", "Expires"]
        } else {
            ["Created", "Description"]
        }
        .map(String::from),
    );
    let mut table = Table::new(headers);
    if std::io::stdout().is_terminal()
        && let Some((Width(width), _)) = terminal_size()
    {
        table.wrap_last_column_to(width.into());
    }

    let now = chrono::Utc::now().timestamp();
    for ws in &v.workspaces {
        let mut row = vec![
            ws.name.clone(),
            ws.branch.clone(),
            ws.repo_count.to_string(),
        ];
        if sized {
            row.push(ws.size_bytes.map(format_bytes).unwrap_or_default());
        }
        if removed {
            // Both are present on every removed entry, except `expires_at` when
            // retention is disabled -- then nothing expires.
            row.push(
                rfc3339(ws.removed_at.as_deref())
                    .map_or_else(String::new, |t| format_relative_time(t.timestamp(), now)),
            );
            row.push(format_expiry(rfc3339(ws.expires_at.as_deref())));
        } else {
            row.push(
                rfc3339(Some(&ws.created))
                    .map_or_else(String::new, |t| format_relative_time(t.timestamp(), now)),
            );
            row.push(ws.description.as_deref().unwrap_or("").to_string());
        }
        table.add_row(row)?;
    }
    table.render(out)?;
    if let Some(hint) = &v.hint {
        writeln!(out, "\n{}", hint)?;
    }
    Ok(())
}

fn render_workspace_names(names: Vec<String>, out: &mut impl Write) -> Result<()> {
    for name in names {
        writeln!(out, "{name}")?;
    }
    Ok(())
}

fn render_workspace_repo_list_table(
    v: WorkspaceRepoListOutput,
    out: &mut impl Write,
) -> Result<()> {
    if v.repos.is_empty() {
        writeln!(out, "No repos in workspace.")?;
        return Ok(());
    }
    let mut table = Table::new(vec![
        "Identity".to_string(),
        "Shortname".to_string(),
        "Dir".to_string(),
    ]);
    for r in &v.repos {
        table.add_row(vec![
            r.identity.clone(),
            r.shortname.clone(),
            r.dir_name.clone(),
        ])?;
    }
    table.render(out)
}

/// Replace control characters (ANSI escapes, carriage returns, etc.) with the
/// Unicode replacement character so user-controlled strings from external forges
/// cannot manipulate the terminal.
fn sanitize_for_terminal(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                '\u{FFFD}'
            } else {
                c
            }
        })
        .collect()
}

fn pr_state_label(pr: &PrInfo) -> &str {
    match pr.state.as_str() {
        "OPEN" if pr.is_draft => "draft",
        "OPEN" => "open",
        "MERGED" => "merged",
        "CLOSED" => "closed",
        other => other,
    }
}

fn format_pr_cell(pr: &PrInfo) -> String {
    format!("#{} {}", pr.number, pr_state_label(pr))
}

fn render_status_table(v: StatusOutput, out: &mut impl Write) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let created_age = format_relative_time(v.created.timestamp(), now);

    let desc_display = v.description.as_deref().unwrap_or("(none)").to_string();
    let fields: &[(&str, &str)] = &[
        ("Workspace", &v.workspace),
        ("Branch", &v.branch),
        (
            "Created",
            &format!("{} ({})", v.created.format("%Y-%m-%d %H:%M"), created_age),
        ),
        ("Description", &desc_display),
    ];
    let label_width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0) + 1;
    for (label, value) in fields {
        writeln!(
            out,
            "{:<width$} {}",
            format!("{}:", label),
            value,
            width = label_width
        )?;
    }
    writeln!(out)?;

    let mut headers = vec![
        "Repository".to_string(),
        "Branch".to_string(),
        "Status".to_string(),
    ];
    if v.pr_enabled {
        headers.push("PR".to_string());
    }

    let mut table = Table::new(headers);
    for rs in &v.repos {
        let status = if let Some(ref e) = rs.error {
            format_error(e)
        } else {
            format_repo_status(
                rs.ahead,
                rs.behind,
                rs.changed,
                rs.has_upstream,
                &rs.expected_branch,
            )
        };
        let mut row = vec![rs.shortname.clone(), rs.branch.clone(), status];
        if v.pr_enabled {
            row.push(match rs.pr {
                Some(ref pr) => format_pr_cell(pr),
                None => "-".into(),
            });
        }
        table.add_row(row)?;
    }
    if !v.root.is_empty() {
        let root_status = format!("{} untracked", v.root.len());
        let mut row = vec!["(workspace root)".into(), "-".into(), root_status];
        if v.pr_enabled {
            row.push("-".into());
        }
        table.add_row(row)?;
    }
    table.render(out)?;

    let has_file_detail = v.repos.iter().any(|r| !r.files.is_empty()) || !v.root.is_empty();
    let has_pr_detail = v.repos.iter().any(|r| r.pr.is_some());

    if v.verbose {
        for rs in &v.repos {
            let has_files = rs.error.is_none() && !rs.files.is_empty();
            let has_pr = rs.pr.is_some();
            if !has_files && !has_pr {
                continue;
            }
            writeln!(out, "\n==> [{}]", rs.shortname)?;
            if let Some(ref pr) = rs.pr {
                writeln!(
                    out,
                    "  PR #{}: {} ({})",
                    pr.number,
                    sanitize_for_terminal(&pr.title),
                    pr_state_label(pr),
                )?;
                writeln!(out, "  {}", sanitize_for_terminal(&pr.url))?;
            }
            for f in &rs.files {
                writeln!(out, "  {}", f)?;
            }
        }
        if !v.root.is_empty() {
            writeln!(out, "\n==> [workspace root]")?;
            for item in &v.root {
                writeln!(out, "  {}", item)?;
            }
        }
    } else if has_file_detail || has_pr_detail {
        writeln!(out, "\nUse `wsp st -v` to see details.")?;
    }

    if !v.root.is_empty() {
        wsp_core::progress::eprintln!("\nhint: suppress with wspignore (see `wsp help wspignore`)");
    }

    Ok(())
}

fn render_diff_text(v: DiffOutput, policy: crate::pager::Policy) -> Result<()> {
    let mut buf = Vec::new();
    let mut first = true;
    for entry in &v.repos {
        if let Some(ref e) = entry.error {
            wsp_core::progress::eprintln!("[{}] error: {}", entry.shortname, e);
            continue;
        }
        if entry.diff.is_empty() {
            continue;
        }
        if !first {
            writeln!(buf)?;
        }
        writeln!(buf, "==> [{}]", entry.shortname)?;
        writeln!(buf, "{}", entry.diff)?;
        first = false;
    }
    crate::pager::write(&buf, policy, crate::pager::Config::Git { command: "diff" })
}

fn render_fetch_text(v: FetchOutput) -> Result<()> {
    let total = v.repos.len();
    let failed = v.repos.iter().filter(|r| !r.ok).count();
    if failed == 0 {
        println!("Fetched {} repo(s)", total);
    } else {
        println!("Fetched {} repo(s), {} failed", total - failed, failed);
    }
    Ok(())
}

fn render_sync_text(v: SyncOutput, out: &mut impl Write) -> Result<()> {
    if v.dry_run {
        writeln!(
            out,
            "Workspace: {}  Branch: {}  (dry run)\n",
            v.workspace, v.branch
        )?;
    } else {
        writeln!(out, "Workspace: {}  Branch: {}\n", v.workspace, v.branch)?;
    }

    let mut table = Table::new(vec![
        "Repository".to_string(),
        "Action".to_string(),
        "Result".to_string(),
    ]);
    for r in &v.repos {
        let result = if let Some(ref e) = r.error {
            format!("ERROR — {}", e)
        } else {
            r.detail.clone().unwrap_or_default()
        };
        table.add_row(vec![r.shortname.clone(), r.action.clone(), result])?;
    }
    table.render(out)?;

    // Show actionable footer for repos with unresolved conflicts (status: Paused).
    let paused: Vec<&SyncRepoResult> = v
        .repos
        .iter()
        .filter(|r| matches!(r.status, SyncRepoStatus::Paused))
        .collect();
    if !paused.is_empty() {
        wsp_core::progress::eprintln!("\n{} repo(s) have unresolved conflicts:", paused.len());
        for r in &paused {
            wsp_core::progress::eprintln!(
                "  {}: cd {} && git {} --continue",
                r.shortname,
                r.repo_dir.display(),
                r.strategy
            );
        }
        wsp_core::progress::eprintln!();
        wsp_core::progress::eprintln!("Next steps:");
        wsp_core::progress::eprintln!(
            "  wsp sync          resolve conflicts, then run again to resume"
        );
        wsp_core::progress::eprintln!("  wsp sync --abort  cancel all in-progress operations");
    }

    Ok(())
}

fn render_sync_abort_text(v: SyncAbortOutput) -> Result<()> {
    let mut table = Table::new(vec![
        "Repository".to_string(),
        "Action".to_string(),
        "Result".to_string(),
    ]);
    for r in &v.repos {
        let result = if let Some(ref e) = r.error {
            format!("ERROR — {}", e)
        } else {
            "ok".into()
        };
        table.add_row(vec![r.shortname.clone(), r.action.clone(), result])?;
    }
    table.render(&mut std::io::stdout())?;
    Ok(())
}

fn render_config_list_text(v: ConfigListOutput, out: &mut impl Write) -> Result<()> {
    if v.entries.is_empty() {
        writeln!(out, "No config values set.")?;
        return Ok(());
    }
    let has_source = v.entries.iter().any(|e| e.source.is_some());
    if has_source {
        let mut table = Table::new(vec![
            "Key".to_string(),
            "Value".to_string(),
            "Source".to_string(),
        ]);
        for e in &v.entries {
            let source = e
                .source
                .as_ref()
                .map(|s| format!("({})", s))
                .unwrap_or_default();
            let value = if e.experimental {
                format!("{} [experimental]", e.value)
            } else {
                e.value.clone()
            };
            table.add_row(vec![e.key.clone(), value, source])?;
        }
        table.render(out)
    } else {
        let mut table = Table::new(vec!["Key".to_string(), "Value".to_string()]);
        for e in &v.entries {
            let value = if e.experimental {
                format!("{} [experimental]", e.value)
            } else {
                e.value.clone()
            };
            table.add_row(vec![e.key.clone(), value])?;
        }
        table.render(out)
    }
}

fn render_config_get_text(v: ConfigGetOutput) -> Result<()> {
    match &v.value {
        Some(val) => println!("{}", val),
        None => println!("(not set)"),
    }
    Ok(())
}

fn render_mutation_text(v: MutationOutput) -> Result<()> {
    for repo in &v.repos {
        println!(
            "  {}: {} ({})",
            wsp_core::giturl::display_identity(&repo.identity),
            repo.clone,
            repo.path
        );
        if let Some(error) = &repo.error {
            println!("    {}", error);
        } else if repo.setup == "skipped" {
            println!("    setup skipped: {}", repo.setup_reason);
        }
    }
    match v.duration_ms {
        Some(ms) => println!("{} ({:.1}s)", v.message, ms as f64 / 1000.0),
        None => println!("{}", v.message),
    }
    if let Some(hint) = &v.hint {
        println!("  {}", hint);
    }
    Ok(())
}

fn render_workspace_remove_text(
    v: WorkspaceRemoveOutput,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<()> {
    let batch = v.removals.len() > 1;
    let mut has_recoverable = false;
    for removal in v.removals {
        if removal.ok {
            if batch {
                if let Some(window) = batch_recovery_window(&removal) {
                    writeln!(
                        out,
                        "Workspace {:?} removed, {}.",
                        removal.workspace, window
                    )?;
                    has_recoverable = true;
                } else if let Some(message) = removal.message {
                    writeln!(out, "{}", message)?;
                    if let Some(hint) = removal.hint {
                        writeln!(out, "  {}", hint)?;
                    }
                }
            } else {
                if let Some(message) = removal.message {
                    writeln!(out, "{}", message)?;
                }
                if let Some(hint) = removal.hint {
                    writeln!(out, "  {}", hint)?;
                }
            }
        } else {
            let error = removal.error.as_deref().unwrap_or("unknown error");
            writeln!(
                err,
                "Failed to remove workspace {:?}: {}",
                removal.workspace, error
            )?;
        }
    }
    if batch && has_recoverable {
        writeln!(out)?;
        writeln!(
            out,
            "Restore one with `wsp recover <name>`; `wsp ls --removed` lists all recoverable workspaces."
        )?;
    }
    Ok(())
}

fn batch_recovery_window(removal: &WorkspaceRemoveResult) -> Option<&str> {
    let hint = removal.hint.as_deref()?;
    let instructions = format!(
        " {} `wsp recover {}` restores it, `wsp ls --removed` lists all",
        '\u{2014}', removal.workspace,
    );
    hint.strip_suffix(&instructions)
}

fn render_setup_commands_text(v: SetupCommandsOutput, out: &mut impl Write) -> Result<()> {
    if v.commands.is_empty() {
        writeln!(out, "No setup commands for {}.", v.repo)?;
        return Ok(());
    }
    let max_label = v.commands.iter().map(|e| e.source.len()).max().unwrap_or(0);
    writeln!(out, "Setup commands for {}:", v.repo)?;
    for entry in &v.commands {
        writeln!(
            out,
            "  [{:<width$}]  {}",
            entry.source,
            entry.command,
            width = max_label
        )?;
    }
    Ok(())
}

fn render_import_text(v: ImportOutput) -> Result<()> {
    if !v.registered.is_empty() {
        println!("Registered {} repo(s):", v.registered.len());
        for id in &v.registered {
            println!("  {}", id);
        }
    }
    if !v.skipped.is_empty() {
        println!("Skipped {} (already registered):", v.skipped.len());
        for id in &v.skipped {
            println!("  {}", id);
        }
    }
    if !v.failed.is_empty() {
        wsp_core::progress::eprintln!("Failed {}:", v.failed.len());
        for f in &v.failed {
            wsp_core::progress::eprintln!("  {}: {}", f.name, f.error);
        }
    }
    if v.registered.is_empty() && v.failed.is_empty() {
        println!("No new repos to register.");
    }
    Ok(())
}

fn render_registry_move_text(v: RegistryMoveOutput) -> Result<()> {
    println!(
        "Moved {} to {}",
        wsp_core::giturl::display_identity(&v.from),
        v.url
    );
    for (label, names) in [("workspaces", &v.workspaces), ("templates", &v.templates)] {
        if !names.is_empty() {
            println!("  {label}: {}", names.join(", "));
        }
    }
    for f in &v.failed {
        wsp_core::progress::eprintln!(
            "warning: {} {} still uses the old address: {}",
            f.kind,
            f.name,
            f.error
        );
    }
    if v.failed.iter().any(|f| f.kind == "workspace") {
        wsp_core::progress::eprintln!(
            "To finish a workspace by hand, run `git remote set-url origin {}` in its clone, \
             then `wsp doctor --fix` in the workspace.",
            v.url
        );
    }
    Ok(())
}

fn render_path_text(v: PathOutput) -> Result<()> {
    println!("{}", v.path);
    Ok(())
}

/// Parse a timestamp this crate serialized. Absent or unparseable both mean
/// "no timestamp to show", which the callers render as blank or "never".
fn rfc3339(s: Option<&str>) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s?)
        .ok()
        .map(|t| t.with_timezone(&chrono::Utc))
}

/// A byte count for humans: "1.5 KB", "50.0 MB".
pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_073_741_824 {
        format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
    } else if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1_024 {
        format!("{:.1} KB", bytes as f64 / 1_024.0)
    } else {
        format!("{} bytes", bytes)
    }
}

/// How long is left before a removed workspace expires: "in 5d", "soon", or
/// "never" when retention is disabled. Takes `gc::expires_at`'s output.
pub fn format_expiry(deadline: Option<chrono::DateTime<chrono::Utc>>) -> String {
    let Some(deadline) = deadline else {
        return "never".into();
    };
    let remaining = deadline - chrono::Utc::now();
    if remaining.num_seconds() <= 0 {
        "soon".into()
    } else if remaining.num_hours() >= 24 {
        // Rounded, not floored. A workspace removed seconds ago has 6d23h59m
        // left under the 7-day default, and flooring reports "in 6d" while
        // `wsp rm` has just printed an absolute date 7 days out -- the two
        // views of one deadline contradict each other on the commonest case.
        // Sub-day remainders fall to the branches below, so rounding up can
        // never claim a day for something with hours left.
        format!(
            "in {}d",
            (remaining.num_hours() as f64 / 24.0).round() as i64
        )
    } else if remaining.num_hours() > 0 {
        format!("in {}h", remaining.num_hours())
    } else {
        format!("in {}m", remaining.num_minutes())
    }
}

fn render_log_text(v: LogOutput, policy: crate::pager::Policy) -> Result<()> {
    let mut buf = Vec::new();
    if v.oneline {
        render_log_oneline(&v.repos, &mut buf)?;
    } else {
        render_log_grouped(&v.repos, &mut buf, &mut std::io::stderr())?;
    }
    crate::pager::write(&buf, policy, crate::pager::Config::Git { command: "log" })
}

fn render_log_grouped(
    repos: &[RepoLogEntry],
    out: &mut impl Write,
    errors: &mut impl Write,
) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let mut first = true;
    for entry in repos {
        if let Some(ref e) = entry.error {
            writeln!(errors, "[{}] error: {}", entry.shortname, e)?;
            continue;
        }
        if !first {
            writeln!(out)?;
        }
        writeln!(out, "==> [{}]", entry.shortname)?;

        if let Some(ref raw) = entry.raw {
            if raw.is_empty() {
                writeln!(out, "  (no output)")?;
            } else {
                writeln!(out, "{}", raw)?;
            }
            first = false;
            continue;
        }

        if entry.commits.is_empty() {
            writeln!(out, "  (no commits on workspace branch)")?;
        } else {
            for c in &entry.commits {
                writeln!(
                    out,
                    "  {}  {}  ({})",
                    &c.hash[..7.min(c.hash.len())],
                    c.subject,
                    format_relative_time(c.timestamp, now)
                )?;
            }
        }
        first = false;
    }
    Ok(())
}

fn render_log_oneline(repos: &[RepoLogEntry], out: &mut impl Write) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let mut all: Vec<(&str, &LogCommit)> = Vec::new();
    for entry in repos {
        if entry.error.is_some() {
            wsp_core::progress::eprintln!(
                "[{}] error: {}",
                entry.shortname,
                entry.error.as_deref().unwrap_or("")
            );
            continue;
        }
        if let Some(ref raw) = entry.raw {
            if !raw.is_empty() {
                writeln!(out, "==> [{}]", entry.shortname)?;
                writeln!(out, "{}", raw)?;
            }
            continue;
        }
        for c in &entry.commits {
            all.push((&entry.shortname, c));
        }
    }

    all.sort_by(|a, b| b.1.timestamp.cmp(&a.1.timestamp).then_with(|| a.0.cmp(b.0)));

    if all.is_empty() {
        return Ok(());
    }

    let mut tw = TabWriter::new(out).minwidth(0).padding(2);
    for (repo, c) in &all {
        writeln!(
            tw,
            "{}\t{}\t{}\t{}",
            repo,
            &c.hash[..7.min(c.hash.len())],
            c.subject,
            format_relative_time(c.timestamp, now)
        )?;
    }
    tw.flush()?;
    Ok(())
}

pub fn format_relative_time(ts: i64, now: i64) -> String {
    let delta = now.saturating_sub(ts);
    if delta < 0 {
        return "in the future".to_string();
    }
    let delta = delta as u64;
    match delta {
        0..=59 => format!("{}s ago", delta),
        60..=3599 => format!("{}m ago", delta / 60),
        3600..=86399 => format!("{}h ago", delta / 3600),
        86400..=604799 => format!("{}d ago", delta / 86400),
        _ => format!("{}w ago", delta / 604800),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use std::path::PathBuf;

    fn normalize_whitespace(s: &str) -> String {
        s.lines()
            .map(|line| line.trim_end())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render_to_string(headers: &[String], rows: &[Vec<String>]) -> String {
        if headers.is_empty() {
            return String::new();
        }
        let buf = render_buf(headers, rows, None).unwrap();
        String::from_utf8(buf).unwrap()
    }

    fn render_to_string_at_width(headers: &[String], rows: &[Vec<String>], width: usize) -> String {
        let buf = render_buf(headers, rows, Some(width)).unwrap();
        String::from_utf8(buf).unwrap()
    }

    /// (name, headers, rows, expected)
    type TableCase<'a> = (&'a str, Vec<&'a str>, Vec<Vec<&'a str>>, &'a str);

    /// (name, ahead, behind, modified, has_upstream, expected_branch, want)
    type RepoStatusCase<'a> = (&'a str, u32, u32, u32, bool, &'a Option<String>, &'a str);

    #[test]
    fn test_table() {
        let cases: Vec<TableCase<'_>> = vec![
            (
                "single column",
                vec!["Name"],
                vec![vec!["Alice"], vec!["Bob"]],
                "NAME\nAlice\nBob\n",
            ),
            (
                "two columns aligned",
                vec!["Name", "Status"],
                vec![
                    vec!["api-gateway", "clean"],
                    vec!["user-service", "2 modified"],
                ],
                "NAME          STATUS\napi-gateway   clean\nuser-service  2 modified\n",
            ),
            (
                "three columns",
                vec!["Repository", "Branch", "Status"],
                vec![
                    vec!["api-gateway", "main", "clean"],
                    vec!["user-service", "feature-branch", "2 modified"],
                ],
                "REPOSITORY    BRANCH          STATUS\napi-gateway   main            clean\nuser-service  feature-branch  2 modified\n",
            ),
            (
                "headers only no rows",
                vec!["Name", "Age"],
                vec![],
                "NAME  AGE\n",
            ),
            ("no headers", vec![], vec![], ""),
            (
                "multiline cell keeps global alignment",
                vec!["Name", "Branch", "Description"],
                vec![
                    vec![
                        "wsp-prune",
                        "jganoff/wsp-prune",
                        "almost done\nfinish quickly\n",
                    ],
                    vec!["wsp-rebase-fix", "jganoff/wsp-rebase-fix", ""],
                ],
                concat!(
                    "NAME            BRANCH                  DESCRIPTION\n",
                    "wsp-prune       jganoff/wsp-prune       almost done\n",
                    "                                        finish quickly\n",
                    "wsp-rebase-fix  jganoff/wsp-rebase-fix\n",
                ),
            ),
        ];
        for (name, headers, rows, want) in cases {
            let headers_owned: Vec<String> = headers.iter().map(|s| s.to_string()).collect();
            let rows_owned: Vec<Vec<String>> = rows
                .iter()
                .map(|r| r.iter().map(|s| s.to_string()).collect())
                .collect();
            let output = render_to_string(&headers_owned, &rows_owned);
            assert_eq!(
                normalize_whitespace(&output),
                normalize_whitespace(want),
                "{}",
                name
            );
        }
    }

    #[test]
    fn test_table_wraps_last_column_to_available_width() {
        let headers = ["Name", "Description"].map(String::from);
        let rows = vec![vec![
            "wsp-prune".into(),
            "almost done finish quickly".into(),
        ]];

        let output = render_to_string_at_width(&headers, &rows, 31);

        assert_eq!(
            output,
            concat!(
                "NAME       DESCRIPTION\n",
                "wsp-prune  almost done finish\n",
                "           quickly\n",
            )
        );
        let description_column = output.lines().next().unwrap().find("DESCRIPTION").unwrap();
        assert_eq!(
            output.lines().nth(2).unwrap().find("quickly").unwrap(),
            description_column
        );
    }

    #[test]
    fn test_table_preserves_internal_blank_lines_without_splitting_alignment() {
        let headers = ["Name", "Description"].map(String::from);
        let rows = vec![
            vec!["long-name".into(), "first\n\nthird".into()],
            vec!["x".into(), "after".into()],
        ];

        assert_eq!(
            render_to_string(&headers, &rows),
            concat!(
                "NAME       DESCRIPTION\n",
                "long-name  first\n",
                "           \n",
                "           third\n",
                "x          after\n",
            )
        );
    }

    #[test]
    fn test_table_column_mismatch() {
        let mut table = Table::new(vec!["Name".into(), "Age".into()]);

        let err = table.add_row(vec!["Alice".into(), "30".into(), "extra".into()]);
        assert!(err.is_err());
        assert!(
            err.unwrap_err()
                .to_string()
                .contains("3 columns, expected 2")
        );

        let err = table.add_row(vec!["Bob".into()]);
        assert!(err.is_err());
        assert!(
            err.unwrap_err()
                .to_string()
                .contains("1 columns, expected 2")
        );
    }

    #[test]
    fn test_format_repo_status() {
        let none: Option<String> = None;
        let cases: Vec<RepoStatusCase<'_>> = vec![
            ("clean", 0, 0, 0, true, &none, "clean"),
            ("clean no upstream", 0, 0, 0, false, &none, "clean"),
            ("modified only", 0, 0, 5, true, &none, "5 modified"),
            ("ahead with upstream", 3, 0, 0, true, &none, "3 ahead"),
            (
                "ahead no upstream",
                3,
                0,
                0,
                false,
                &none,
                "3 ahead (no upstream)",
            ),
            ("behind only", 0, 5, 0, true, &none, "5 behind"),
            (
                "ahead and behind",
                2,
                3,
                0,
                true,
                &none,
                "2 ahead, 3 behind",
            ),
            (
                "all three",
                2,
                3,
                4,
                true,
                &none,
                "2 ahead, 3 behind, 4 modified",
            ),
            (
                "both with upstream",
                2,
                0,
                4,
                true,
                &none,
                "2 ahead, 4 modified",
            ),
            (
                "both no upstream",
                2,
                0,
                4,
                false,
                &none,
                "2 ahead (no upstream), 4 modified",
            ),
            ("one each", 1, 0, 1, true, &none, "1 ahead, 1 modified"),
        ];
        for (name, ahead, behind, modified, has_upstream, expected_branch, want) in cases {
            assert_eq!(
                format_repo_status(ahead, behind, modified, has_upstream, expected_branch),
                want,
                "{}",
                name
            );
        }
    }

    #[test]
    fn test_format_pr_cell() {
        let cases: Vec<(&str, PrInfo, &str)> = vec![
            (
                "open",
                PrInfo {
                    number: 42,
                    url: "https://github.com/acme/dash/pull/42".into(),
                    state: "OPEN".into(),
                    title: "add feature".into(),
                    is_draft: false,
                },
                "#42 open",
            ),
            (
                "draft",
                PrInfo {
                    number: 7,
                    url: "https://github.com/acme/dash/pull/7".into(),
                    state: "OPEN".into(),
                    title: "wip: draft thing".into(),
                    is_draft: true,
                },
                "#7 draft",
            ),
            (
                "merged",
                PrInfo {
                    number: 108,
                    url: "https://github.com/acme/dash/pull/108".into(),
                    state: "MERGED".into(),
                    title: "ship it".into(),
                    is_draft: false,
                },
                "#108 merged",
            ),
            (
                "closed",
                PrInfo {
                    number: 999,
                    url: "https://github.com/acme/dash/pull/999".into(),
                    state: "CLOSED".into(),
                    title: "nope".into(),
                    is_draft: false,
                },
                "#999 closed",
            ),
        ];
        for (name, pr, want) in cases {
            assert_eq!(format_pr_cell(&pr), want, "{}", name);
        }
    }

    #[test]
    fn test_sanitize_for_terminal() {
        let cases: Vec<(&str, &str, &str)> = vec![
            ("passthrough", "normal title", "normal title"),
            ("tabs preserved", "col1\tcol2", "col1\tcol2"),
            ("newlines preserved", "line1\nline2", "line1\nline2"),
            (
                "ansi escape stripped",
                "clean \x1b[2J\x1b[Hpwned",
                "clean \u{FFFD}[2J\u{FFFD}[Hpwned",
            ),
            (
                "carriage return stripped",
                "visible\rinvisible",
                "visible\u{FFFD}invisible",
            ),
            (
                "null byte stripped",
                "before\x00after",
                "before\u{FFFD}after",
            ),
        ];
        for (name, input, want) in cases {
            assert_eq!(sanitize_for_terminal(input), want, "{}", name);
        }
    }

    #[test]
    fn test_format_repo_status_expected_branch() {
        let wb = Some("jganoff/my-feature".to_string());
        assert_eq!(
            format_repo_status(0, 0, 0, true, &wb),
            "not on workspace branch (jganoff/my-feature)"
        );
        assert_eq!(
            format_repo_status(2, 0, 1, true, &wb),
            "not on workspace branch (jganoff/my-feature), 2 ahead, 1 modified"
        );
    }

    #[test]
    fn test_format_error() {
        assert_eq!(format_error(&"something broke"), "ERROR: something broke");
    }

    #[test]
    fn test_json_repo_list() {
        let output = RepoListOutput {
            repos: vec![RepoListEntry {
                identity: "github.com/user/repo".into(),
                shortname: "repo".into(),
                url: "git@github.com:user/repo.git".into(),
            }],
        };
        let val = serde_json::to_value(&output).unwrap();
        assert!(val["repos"].is_array());
        assert_eq!(val["repos"][0]["identity"], "github.com/user/repo");
        assert_eq!(val["repos"][0]["shortname"], "repo");
        assert_eq!(val["repos"][0]["url"], "git@github.com:user/repo.git");
    }

    #[test]
    fn test_json_repo_list_empty() {
        let output = RepoListOutput { repos: vec![] };
        let val = serde_json::to_value(&output).unwrap();
        assert_eq!(val["repos"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn test_json_workspace_list() {
        let output = WorkspaceListOutput {
            hint: None,
            state: ListState::Active,
            workspaces: vec![WorkspaceListEntry {
                name: "my-ws".into(),
                branch: "my-ws".into(),
                repo_count: 2,
                repos: vec!["github.com/acme/api".into()],
                path: "/home/user/dev/workspaces/my-ws".into(),
                removed_at: None,
                expires_at: None,
                description: Some("test workspace".into()),
                created: "2026-03-01T10:00:00+00:00".into(),
                size_bytes: None,
                last_used: None,
                created_from: None,
            }],
        };
        let val = serde_json::to_value(&output).unwrap();
        assert_eq!(val["state"], "active");
        assert_eq!(val["workspaces"][0]["name"], "my-ws");
        assert_eq!(val["workspaces"][0]["repo_count"], 2);
        assert_eq!(val["workspaces"][0]["description"], "test workspace");
        assert_eq!(val["workspaces"][0]["created"], "2026-03-01T10:00:00+00:00");
        assert!(val["workspaces"][0].get("last_used").is_none());
    }

    #[test]
    fn workspace_names_print_only_names() {
        let mut rendered = Vec::new();

        render_workspace_names(vec!["alpha".into(), "beta".into()], &mut rendered).unwrap();

        let rendered = String::from_utf8(rendered).unwrap();
        assert_eq!(rendered, "alpha\nbeta\n");
    }

    #[test]
    fn test_json_workspace_repo_list() {
        let cases: Vec<(&str, WorkspaceRepoListOutput, serde_json::Value)> = vec![
            (
                "two repos",
                WorkspaceRepoListOutput {
                    workspace: "ws".into(),
                    branch: "ws".into(),
                    workspace_dir: PathBuf::from("/tmp/ws"),
                    context: None,
                    repos: vec![
                        WorkspaceRepoListEntry {
                            identity: "github.com/user/repo-a".into(),
                            shortname: "repo-a".into(),
                            dir_name: "repo-a".into(),
                        },
                        WorkspaceRepoListEntry {
                            identity: "github.com/user/repo-b".into(),
                            shortname: "repo-b".into(),
                            dir_name: "repo-b".into(),
                        },
                    ],
                },
                serde_json::json!({
                    "workspace": "ws",
                    "branch": "ws",
                    "workspace_dir": "/tmp/ws",
                    "repos": [
                        {
                            "identity": "github.com/user/repo-a",
                            "shortname": "repo-a",
                            "dir_name": "repo-a"
                        },
                        {
                            "identity": "github.com/user/repo-b",
                            "shortname": "repo-b",
                            "dir_name": "repo-b"
                        }
                    ]
                }),
            ),
            (
                "empty",
                WorkspaceRepoListOutput {
                    workspace: "ws".into(),
                    branch: "ws".into(),
                    workspace_dir: PathBuf::from("/tmp/ws"),
                    context: None,
                    repos: vec![],
                },
                serde_json::json!({ "workspace": "ws", "branch": "ws", "workspace_dir": "/tmp/ws", "repos": [] }),
            ),
        ];
        for (name, output, want) in cases {
            let val = serde_json::to_value(&output).unwrap();
            assert_eq!(val, want, "{}", name);
        }
    }

    #[test]
    fn test_json_status() {
        let output = StatusOutput {
            workspace: "my-ws".into(),
            branch: "my-ws".into(),
            workspace_dir: PathBuf::from("/tmp/workspaces/my-ws"),
            context: None,
            description: None,
            created: "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap(),
            repos: vec![
                RepoStatusEntry {
                    identity: "github.com/user/repo-a".into(),
                    shortname: "repo-a".into(),
                    path: "/tmp/workspaces/my-ws/repo-a".into(),
                    branch: "my-ws".into(),
                    ahead: 1,
                    behind: 3,
                    changed: 2,
                    has_upstream: true,
                    role: "active".into(),
                    files: vec![" M src/main.rs".into(), "?? new.txt".into()],
                    error: None,
                    expected_branch: None,
                    pr: None,
                },
                RepoStatusEntry {
                    identity: "github.com/user/repo-b".into(),
                    shortname: "repo-b".into(),
                    path: String::new(),
                    branch: String::new(),
                    ahead: 0,
                    behind: 0,
                    changed: 0,
                    has_upstream: false,
                    role: "active".into(),
                    files: vec![],
                    error: Some("parse error".into()),
                    expected_branch: None,
                    pr: None,
                },
            ],
            root: vec![],
            verbose: false,
            pr_enabled: false,
        };
        let val = serde_json::to_value(&output).unwrap();
        assert_eq!(val["workspace"], "my-ws");
        assert_eq!(val["workspace_dir"], "/tmp/workspaces/my-ws");
        assert_eq!(val["repos"][0]["ahead"], 1);
        assert_eq!(val["repos"][0]["behind"], 3);
        assert_eq!(val["repos"][0]["changed"], 2);
        assert_eq!(val["repos"][0]["has_upstream"], true);
        assert_eq!(val["repos"][0]["role"], "active");
        assert_eq!(val["repos"][0]["files"][0], " M src/main.rs");
        assert_eq!(val["repos"][0]["files"][1], "?? new.txt");
        assert!(val["repos"][0].get("error").is_none());
        assert!(val["repos"][0].get("expected_branch").is_none());
        // repo-b has empty files → omitted
        assert!(val["repos"][1].get("files").is_none());
        assert_eq!(val["repos"][1]["has_upstream"], false);
        assert_eq!(val["repos"][1]["role"], "active");
        assert_eq!(val["repos"][1]["error"], "parse error");
        // root is empty → omitted
        assert!(val.get("root").is_none());
    }

    #[test]
    fn test_json_status_with_root() {
        let output = StatusOutput {
            workspace: "my-ws".into(),
            branch: "my-ws".into(),
            workspace_dir: PathBuf::from("/tmp/workspaces/my-ws"),
            context: None,
            description: None,
            created: "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap(),
            repos: vec![],
            root: vec!["?? notes.md".into(), "?? my-stuff/".into()],
            verbose: true,
            pr_enabled: false,
        };
        let val = serde_json::to_value(&output).unwrap();
        assert_eq!(val["root"][0], "?? notes.md");
        assert_eq!(val["root"][1], "?? my-stuff/");
        assert_eq!(val["root"].as_array().unwrap().len(), 2);
        // verbose and pr_enabled are #[serde(skip)] → not serialized
        assert!(val.get("verbose").is_none());
        assert!(val.get("pr_enabled").is_none());
    }

    #[test]
    fn test_json_diff() {
        let output = DiffOutput {
            workspace: "ws".into(),
            branch: "ws".into(),
            workspace_dir: PathBuf::from("/tmp/ws"),
            context: None,
            repos: vec![
                RepoDiffEntry {
                    identity: "github.com/user/repo-a".into(),
                    shortname: "repo-a".into(),
                    path: "/tmp/ws/repo-a".into(),
                    diff: "--- a/file\n+++ b/file".into(),
                    error: None,
                },
                RepoDiffEntry {
                    identity: "github.com/user/repo-b".into(),
                    shortname: "repo-b".into(),
                    path: String::new(),
                    diff: String::new(),
                    error: Some("not found".into()),
                },
            ],
        };
        let val = serde_json::to_value(&output).unwrap();
        assert_eq!(val["repos"][0]["diff"], "--- a/file\n+++ b/file");
        assert!(val["repos"][0].get("error").is_none());
        assert_eq!(val["repos"][1]["error"], "not found");
    }

    #[test]
    fn test_json_config_get() {
        let cases = vec![
            (
                "with value",
                ConfigGetOutput {
                    key: "branch-prefix".into(),
                    value: Some("myname".into()),
                },
            ),
            (
                "no value",
                ConfigGetOutput {
                    key: "branch-prefix".into(),
                    value: None,
                },
            ),
        ];
        for (name, output) in cases {
            let val = serde_json::to_value(&output).unwrap();
            assert_eq!(val["key"], "branch-prefix", "{}", name);
        }
    }

    #[test]
    fn test_json_mutation() {
        let output = MutationOutput::new("Registered repo");
        let val = serde_json::to_value(&output).unwrap();
        assert_eq!(val["ok"], true);
        assert_eq!(val["message"], "Registered repo");
        assert!(val.get("hint").is_none()); // omitted when None
    }

    #[test]
    fn test_json_mutation_with_hint() {
        let output = MutationOutput::new("experimental.shell-prompt = true")
            .with_hint("re-source your shell to activate");
        let val = serde_json::to_value(&output).unwrap();
        assert_eq!(val["ok"], true);
        assert_eq!(val["hint"], "re-source your shell to activate");
    }

    #[test]
    fn workspace_remove_json_keeps_each_result() {
        let output = WorkspaceRemoveOutput {
            removals: vec![
                WorkspaceRemoveResult {
                    workspace: "first".into(),
                    ok: true,
                    message: Some("Workspace \"first\" removed.".into()),
                    hint: Some(
                        "recoverable until 2026-01-08 \u{2014} `wsp recover first` restores it, \
                         `wsp ls --removed` lists all"
                            .into(),
                    ),
                    error: None,
                },
                WorkspaceRemoveResult {
                    workspace: "second".into(),
                    ok: false,
                    message: None,
                    hint: None,
                    error: Some("workspace \"second\" has unsaved work".into()),
                },
            ],
        };
        let val = serde_json::to_value(&output).unwrap();

        assert_eq!(val["removals"][0]["workspace"], "first");
        assert_eq!(val["removals"][0]["ok"], true);
        assert_eq!(
            val["removals"][0]["message"],
            "Workspace \"first\" removed."
        );
        assert!(val["removals"][0].get("recovery_window").is_none());
        assert_eq!(val["removals"][1]["workspace"], "second");
        assert_eq!(val["removals"][1]["ok"], false);
        assert_eq!(
            val["removals"][1]["error"],
            "workspace \"second\" has unsaved work"
        );
    }

    #[test]
    fn workspace_remove_text_prints_each_result() {
        let output = WorkspaceRemoveOutput {
            removals: vec![
                WorkspaceRemoveResult {
                    workspace: "first".into(),
                    ok: true,
                    message: Some("Workspace \"first\" removed.".into()),
                    hint: Some(
                        "recoverable until 2026-01-08 \u{2014} `wsp recover first` restores it, \
                         `wsp ls --removed` lists all"
                            .into(),
                    ),
                    error: None,
                },
                WorkspaceRemoveResult {
                    workspace: "second".into(),
                    ok: false,
                    message: None,
                    hint: None,
                    error: Some("workspace \"second\" has unsaved work".into()),
                },
            ],
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();

        render_workspace_remove_text(output, &mut stdout, &mut stderr).unwrap();

        assert_eq!(
            String::from_utf8(stdout).unwrap(),
            concat!(
                "Workspace \"first\" removed, recoverable until 2026-01-08.\n",
                "\n",
                "Restore one with `wsp recover <name>`; `wsp ls --removed` lists all recoverable workspaces.\n"
            )
        );
        assert_eq!(
            String::from_utf8(stderr).unwrap(),
            "Failed to remove workspace \"second\": workspace \"second\" has unsaved work\n"
        );
    }

    #[test]
    fn workspace_remove_exit_code_reflects_a_failed_item() {
        let successful = Output::WorkspaceRemove(WorkspaceRemoveOutput {
            removals: vec![WorkspaceRemoveResult {
                workspace: "first".into(),
                ok: true,
                message: Some("Workspace \"first\" removed.".into()),
                hint: None,
                error: None,
            }],
        });
        let failed = Output::WorkspaceRemove(WorkspaceRemoveOutput {
            removals: vec![WorkspaceRemoveResult {
                workspace: "second".into(),
                ok: false,
                message: None,
                hint: None,
                error: Some("workspace \"second\" has unsaved work".into()),
            }],
        });

        assert_eq!(exit_code(&successful), 0);
        assert_eq!(exit_code(&failed), 1);
    }

    #[test]
    fn test_json_error() {
        let output = ErrorOutput {
            error: "something went wrong".into(),
        };
        let val = serde_json::to_value(&output).unwrap();
        assert_eq!(val["error"], "something went wrong");
    }

    #[test]
    fn test_json_log() {
        let cases: Vec<(&str, LogOutput, serde_json::Value)> = vec![
            (
                "structured commits",
                LogOutput {
                    workspace: "ws".into(),
                    branch: "ws".into(),
                    workspace_dir: PathBuf::from("/tmp/ws"),
                    context: None,
                    oneline: false,
                    repos: vec![RepoLogEntry {
                        identity: "github.com/acme/api-gateway".into(),
                        shortname: "api-gateway".into(),
                        path: "/tmp/ws/api-gateway".into(),
                        commits: vec![LogCommit {
                            hash: "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2".into(),
                            authored_at: "2023-11-14T22:13:20+00:00".into(),
                            timestamp: 1700000000,
                            subject: "feat: add billing".into(),
                        }],
                        raw: None,
                        error: None,
                    }],
                },
                serde_json::json!({
                    "workspace": "ws",
                    "branch": "ws",
                    "workspace_dir": "/tmp/ws",
                    "repos": [{
                        "identity": "github.com/acme/api-gateway",
                        "shortname": "api-gateway",
                        "path": "/tmp/ws/api-gateway",
                        "commits": [{
                            "hash": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
                            "authored_at": "2023-11-14T22:13:20+00:00",
                            "subject": "feat: add billing"
                        }]
                    }]
                }),
            ),
            (
                "raw passthrough",
                LogOutput {
                    workspace: "ws".into(),
                    branch: "ws".into(),
                    workspace_dir: PathBuf::from("/tmp/ws"),
                    context: None,
                    oneline: false,
                    repos: vec![RepoLogEntry {
                        identity: "github.com/acme/api-gateway".into(),
                        shortname: "api-gateway".into(),
                        path: "/tmp/ws/api-gateway".into(),
                        commits: vec![],
                        raw: Some("a1b2c3d feat: add billing\n".into()),
                        error: None,
                    }],
                },
                serde_json::json!({
                    "workspace": "ws",
                    "branch": "ws",
                    "workspace_dir": "/tmp/ws",
                    "repos": [{
                        "identity": "github.com/acme/api-gateway",
                        "shortname": "api-gateway",
                        "path": "/tmp/ws/api-gateway",
                        "commits": [],
                        "raw": "a1b2c3d feat: add billing\n"
                    }]
                }),
            ),
            (
                "error entry",
                LogOutput {
                    workspace: "ws".into(),
                    branch: "ws".into(),
                    workspace_dir: PathBuf::from("/tmp/ws"),
                    context: None,
                    oneline: false,
                    repos: vec![RepoLogEntry {
                        identity: "github.com/acme/broken".into(),
                        shortname: "broken".into(),
                        path: String::new(),
                        commits: vec![],
                        raw: None,
                        error: Some("repo not found".into()),
                    }],
                },
                serde_json::json!({
                    "workspace": "ws",
                    "branch": "ws",
                    "workspace_dir": "/tmp/ws",
                    "repos": [{
                        "identity": "github.com/acme/broken",
                        "shortname": "broken",
                        "path": "",
                        "commits": [],
                        "error": "repo not found"
                    }]
                }),
            ),
            (
                "empty repos",
                LogOutput {
                    workspace: "ws".into(),
                    branch: "ws".into(),
                    workspace_dir: PathBuf::from("/tmp/ws"),
                    context: None,
                    oneline: true,
                    repos: vec![],
                },
                serde_json::json!({ "workspace": "ws", "branch": "ws", "workspace_dir": "/tmp/ws", "repos": [] }),
            ),
        ];
        for (name, output, want) in cases {
            let val = serde_json::to_value(&output).unwrap();
            assert_eq!(val, want, "{}", name);
        }
    }

    #[test]
    fn grouped_log_omits_headings_for_errors_reported_on_stderr() {
        let repos = vec![RepoLogEntry {
            identity: "test.local/owner/broken".into(),
            shortname: "broken".into(),
            path: String::new(),
            commits: Vec::new(),
            raw: None,
            error: Some("unreadable repository".into()),
        }];
        let mut output = Vec::new();
        let mut errors = Vec::new();

        render_log_grouped(&repos, &mut output, &mut errors).unwrap();

        assert!(output.is_empty(), "unexpected pager document: {output:?}");
        assert_eq!(
            String::from_utf8(errors).unwrap(),
            "[broken] error: unreadable repository\n"
        );
    }

    #[test]
    fn test_json_sync() {
        let cases: Vec<(&str, SyncOutput, serde_json::Value)> = vec![
            (
                "basic sync",
                SyncOutput {
                    workspace: "my-ws".into(),
                    branch: "my-ws".into(),
                    dry_run: false,
                    context: None,
                    repos: vec![SyncRepoResult {
                        identity: "github.com/acme/api-gateway".into(),
                        shortname: "api-gateway".into(),
                        path: "/tmp/ws/api-gateway".into(),
                        action: "rebase onto origin/main".into(),
                        status: SyncRepoStatus::Ok,
                        detail: Some("2 commit(s) rebased".into()),
                        error: None,
                        transport: "none".into(),
                        fallback_reason: None,
                        repo_dir: PathBuf::from("/tmp/ws/api-gateway"),
                        target: "origin/main".into(),
                        strategy: "rebase".into(),
                    }],
                },
                serde_json::json!({
                    "workspace": "my-ws",
                    "branch": "my-ws",
                    "dry_run": false,
                    "repos": [{
                        "identity": "github.com/acme/api-gateway",
                        "shortname": "api-gateway",
                        "path": "/tmp/ws/api-gateway",
                        "action": "rebase onto origin/main",
                        "status": "ok",
                        "ok": true,
                        "detail": "2 commit(s) rebased",
                        "transport": "none"
                    }]
                }),
            ),
            (
                "dry run",
                SyncOutput {
                    workspace: "my-ws".into(),
                    branch: "my-ws".into(),
                    dry_run: true,
                    context: None,
                    repos: vec![SyncRepoResult {
                        identity: "github.com/acme/api-gateway".into(),
                        shortname: "api-gateway".into(),
                        path: "/tmp/ws/api-gateway".into(),
                        action: "rebase onto origin/main".into(),
                        status: SyncRepoStatus::Ok,
                        detail: Some("1 behind, 2 ahead".into()),
                        error: None,
                        transport: "none".into(),
                        fallback_reason: None,
                        repo_dir: PathBuf::from("/tmp/ws/api-gateway"),
                        target: "origin/main".into(),
                        strategy: "rebase".into(),
                    }],
                },
                serde_json::json!({
                    "workspace": "my-ws",
                    "branch": "my-ws",
                    "dry_run": true,
                    "repos": [{
                        "identity": "github.com/acme/api-gateway",
                        "shortname": "api-gateway",
                        "path": "/tmp/ws/api-gateway",
                        "action": "rebase onto origin/main",
                        "status": "ok",
                        "ok": true,
                        "detail": "1 behind, 2 ahead",
                        "transport": "none"
                    }]
                }),
            ),
            (
                "error entry",
                SyncOutput {
                    workspace: "my-ws".into(),
                    branch: "my-ws".into(),
                    dry_run: false,
                    context: None,
                    repos: vec![SyncRepoResult {
                        identity: "github.com/acme/shared-lib".into(),
                        shortname: "shared-lib".into(),
                        path: "/tmp/ws/shared-lib".into(),
                        action: "rebase onto origin/main".into(),
                        status: SyncRepoStatus::Failed,
                        detail: None,
                        error: Some("aborted, repo unchanged".into()),
                        transport: "none".into(),
                        fallback_reason: None,
                        repo_dir: PathBuf::from("/tmp/ws/shared-lib"),
                        target: "origin/main".into(),
                        strategy: "rebase".into(),
                    }],
                },
                serde_json::json!({
                    "workspace": "my-ws",
                    "branch": "my-ws",
                    "dry_run": false,
                    "repos": [{
                        "identity": "github.com/acme/shared-lib",
                        "shortname": "shared-lib",
                        "path": "/tmp/ws/shared-lib",
                        "action": "rebase onto origin/main",
                        "status": "failed",
                        "ok": false,
                        "error": "aborted, repo unchanged",
                        "transport": "none"
                    }]
                }),
            ),
            (
                "paused (conflict)",
                SyncOutput {
                    workspace: "my-ws".into(),
                    branch: "my-ws".into(),
                    dry_run: false,
                    context: None,
                    repos: vec![SyncRepoResult {
                        identity: "github.com/acme/api-gateway".into(),
                        shortname: "api-gateway".into(),
                        path: "/tmp/ws/api-gateway".into(),
                        action: "rebase onto origin/main".into(),
                        status: SyncRepoStatus::Paused,
                        detail: None,
                        error: Some("conflict — resolve and run `wsp sync` again".into()),
                        transport: "none".into(),
                        fallback_reason: None,
                        repo_dir: PathBuf::from("/tmp/ws/api-gateway"),
                        target: "origin/main".into(),
                        strategy: "rebase".into(),
                    }],
                },
                serde_json::json!({
                    "workspace": "my-ws",
                    "branch": "my-ws",
                    "dry_run": false,
                    "repos": [{
                        "identity": "github.com/acme/api-gateway",
                        "shortname": "api-gateway",
                        "path": "/tmp/ws/api-gateway",
                        "action": "rebase onto origin/main",
                        "status": "paused",
                        "ok": false,
                        "error": "conflict — resolve and run `wsp sync` again",
                        "transport": "none"
                    }]
                }),
            ),
        ];
        for (name, output, want) in cases {
            let val = serde_json::to_value(&output).unwrap();
            assert_eq!(val, want, "{}", name);
        }
    }

    #[test]
    fn test_json_exec() {
        let cases: Vec<(&str, ExecOutput, serde_json::Value)> = vec![
            (
                "success with captured output",
                ExecOutput {
                    workspace: "ws".into(),
                    repos: vec![ExecRepoResult {
                        identity: "github.com/acme/api-gateway".into(),
                        shortname: "api-gateway".into(),
                        path: "/tmp/ws/api-gateway".into(),
                        directory: "api-gateway".into(),
                        exit_code: 0,
                        signal: None,
                        ok: true,
                        stdout: Some("hello\n".into()),
                        stderr: Some(String::new()),
                        error: None,
                    }],
                },
                serde_json::json!({
                    "workspace": "ws",
                    "repos": [{
                        "identity": "github.com/acme/api-gateway",
                        "shortname": "api-gateway",
                        "path": "/tmp/ws/api-gateway",
                        "directory": "api-gateway",
                        "exit_code": 0,
                        "ok": true,
                        "stdout": "hello\n",
                        "stderr": ""
                    }]
                }),
            ),
            (
                "failure without capture",
                ExecOutput {
                    workspace: "ws".into(),
                    repos: vec![ExecRepoResult {
                        identity: "github.com/acme/api-gateway".into(),
                        shortname: "api-gateway".into(),
                        path: "/tmp/ws/api-gateway".into(),
                        directory: "api-gateway".into(),
                        exit_code: 1,
                        signal: None,
                        ok: false,
                        stdout: None,
                        stderr: None,
                        error: None,
                    }],
                },
                serde_json::json!({
                    "workspace": "ws",
                    "repos": [{
                        "identity": "github.com/acme/api-gateway",
                        "shortname": "api-gateway",
                        "path": "/tmp/ws/api-gateway",
                        "directory": "api-gateway",
                        "exit_code": 1,
                        "ok": false
                    }]
                }),
            ),
            (
                "spawn error",
                ExecOutput {
                    workspace: "ws".into(),
                    repos: vec![ExecRepoResult {
                        identity: "github.com/acme/api-gateway".into(),
                        shortname: "api-gateway".into(),
                        path: String::new(),
                        directory: String::new(),
                        exit_code: -1,
                        signal: None,
                        ok: false,
                        stdout: None,
                        stderr: None,
                        error: Some("No such file or directory".into()),
                    }],
                },
                serde_json::json!({
                    "workspace": "ws",
                    "repos": [{
                        "identity": "github.com/acme/api-gateway",
                        "shortname": "api-gateway",
                        "path": "",
                        "directory": "",
                        "exit_code": -1,
                        "ok": false,
                        "error": "No such file or directory"
                    }]
                }),
            ),
        ];
        for (name, output, want) in cases {
            let val = serde_json::to_value(&output).unwrap();
            assert_eq!(val, want, "{}", name);
        }
    }

    #[test]
    fn test_exit_code_exec() {
        let cases: Vec<(&str, ExecOutput, i32)> = vec![
            (
                "all ok",
                ExecOutput {
                    workspace: "ws".into(),
                    repos: vec![ExecRepoResult {
                        identity: "r".into(),
                        shortname: "r".into(),
                        path: String::new(),
                        directory: "r".into(),
                        exit_code: 0,
                        signal: None,
                        ok: true,
                        stdout: None,
                        stderr: None,
                        error: None,
                    }],
                },
                0,
            ),
            (
                "one failure",
                ExecOutput {
                    workspace: "ws".into(),
                    repos: vec![
                        ExecRepoResult {
                            identity: "a".into(),
                            shortname: "a".into(),
                            path: String::new(),
                            directory: "a".into(),
                            exit_code: 0,
                            signal: None,
                            ok: true,
                            stdout: None,
                            stderr: None,
                            error: None,
                        },
                        ExecRepoResult {
                            identity: "b".into(),
                            shortname: "b".into(),
                            path: String::new(),
                            directory: "b".into(),
                            exit_code: 1,
                            signal: None,
                            ok: false,
                            stdout: None,
                            stderr: None,
                            error: None,
                        },
                    ],
                },
                1,
            ),
            (
                "empty repos",
                ExecOutput {
                    workspace: "ws".into(),
                    repos: vec![],
                },
                0,
            ),
        ];
        for (name, output, want) in cases {
            assert_eq!(exit_code(&Output::Exec(output)), want, "{}", name);
        }
    }

    #[test]
    fn test_exit_code_sync_abort() {
        let cases: Vec<(&str, SyncAbortOutput, i32)> = vec![
            (
                "all ok",
                SyncAbortOutput {
                    workspace: "ws".into(),
                    repos: vec![SyncAbortRepoResult {
                        identity: "r".into(),
                        shortname: "r".into(),
                        path: String::new(),
                        action: "skip".into(),
                        ok: true,
                        error: None,
                    }],
                },
                0,
            ),
            (
                "one failure",
                SyncAbortOutput {
                    workspace: "ws".into(),
                    repos: vec![
                        SyncAbortRepoResult {
                            identity: "a".into(),
                            shortname: "a".into(),
                            path: String::new(),
                            action: "rebase aborted".into(),
                            ok: true,
                            error: None,
                        },
                        SyncAbortRepoResult {
                            identity: "b".into(),
                            shortname: "b".into(),
                            path: String::new(),
                            action: "rebase aborted".into(),
                            ok: false,
                            error: Some("abort failed".into()),
                        },
                    ],
                },
                1,
            ),
            (
                "empty repos",
                SyncAbortOutput {
                    workspace: "ws".into(),
                    repos: vec![],
                },
                0,
            ),
        ];
        for (name, output, want) in cases {
            assert_eq!(exit_code(&Output::SyncAbort(output)), want, "{}", name);
        }
    }

    fn make_sync_repo_result(status: SyncRepoStatus) -> SyncRepoResult {
        SyncRepoResult {
            identity: "github.com/acme/repo".into(),
            shortname: "repo".into(),
            path: "/tmp/ws/repo".into(),
            action: "rebase onto origin/main".into(),
            status,
            detail: None,
            error: None,
            transport: "none".into(),
            fallback_reason: None,
            repo_dir: PathBuf::from("/tmp/ws/repo"),
            target: "origin/main".into(),
            strategy: "rebase".into(),
        }
    }

    #[test]
    fn test_exit_code_paused() {
        let output = SyncOutput {
            workspace: "ws".into(),
            branch: "ws".into(),
            dry_run: false,
            context: None,
            repos: vec![make_sync_repo_result(SyncRepoStatus::Paused)],
        };
        assert_eq!(exit_code(&Output::Sync(output)), 2);
    }

    #[test]
    fn test_exit_code_failed_not_paused() {
        let output = SyncOutput {
            workspace: "ws".into(),
            branch: "ws".into(),
            dry_run: false,
            context: None,
            repos: vec![make_sync_repo_result(SyncRepoStatus::Failed)],
        };
        assert_eq!(exit_code(&Output::Sync(output)), 1);
    }

    #[test]
    fn test_exit_code_all_ok() {
        let output = SyncOutput {
            workspace: "ws".into(),
            branch: "ws".into(),
            dry_run: false,
            context: None,
            repos: vec![make_sync_repo_result(SyncRepoStatus::Ok)],
        };
        assert_eq!(exit_code(&Output::Sync(output)), 0);
    }

    #[test]
    fn test_exit_code_paused_wins_over_failed() {
        let output = SyncOutput {
            workspace: "ws".into(),
            branch: "ws".into(),
            dry_run: false,
            context: None,
            repos: vec![
                make_sync_repo_result(SyncRepoStatus::Paused),
                make_sync_repo_result(SyncRepoStatus::Failed),
            ],
        };
        assert_eq!(exit_code(&Output::Sync(output)), 2);
    }

    #[test]
    fn test_format_relative_time() {
        let now = 1700000000i64;
        let cases = vec![
            ("just now", now, "0s ago"),
            ("30 seconds", now - 30, "30s ago"),
            ("1 minute", now - 60, "1m ago"),
            ("5 minutes", now - 300, "5m ago"),
            ("1 hour", now - 3600, "1h ago"),
            ("3 hours", now - 10800, "3h ago"),
            ("1 day", now - 86400, "1d ago"),
            ("6 days", now - 518400, "6d ago"),
            ("1 week", now - 604800, "1w ago"),
            ("3 weeks", now - 1814400, "3w ago"),
            ("future", now + 100, "in the future"),
        ];
        for (name, ts, want) in cases {
            assert_eq!(format_relative_time(ts, now), want, "{}", name);
        }
    }

    /// A freshly removed workspace must report the full retention window, not
    /// one day less, so it agrees with the absolute date `wsp rm` prints.
    #[test]
    fn test_format_expiry_agrees_with_the_removal_hint() {
        let trashed_at = chrono::Utc::now();
        for days in [2, 7, 30, 90] {
            let deadline = wsp_core::gc::expires_at(&trashed_at, days).unwrap();
            assert_eq!(
                format_expiry(Some(deadline)),
                format!("in {}d", days),
                "retention of {} day(s) must not lose a day to rounding",
                days
            );
        }
        // A one-day window is reported in hours, which is more use than "in 1d"
        // when there are 23 of them left.
        let deadline = wsp_core::gc::expires_at(&trashed_at, 1).unwrap();
        assert_eq!(format_expiry(Some(deadline)), "in 23h");
    }

    #[test]
    fn test_format_expiry() {
        let now = chrono::Utc::now();
        assert_eq!(format_expiry(None), "never");
        assert_eq!(
            format_expiry(Some(now - chrono::Duration::hours(1))),
            "soon"
        );
        assert_eq!(
            format_expiry(Some(
                now + chrono::Duration::days(5) + chrono::Duration::minutes(1)
            )),
            "in 5d"
        );
        assert_eq!(
            format_expiry(Some(
                now + chrono::Duration::hours(3) + chrono::Duration::minutes(1)
            )),
            "in 3h"
        );
        assert_eq!(
            format_expiry(Some(
                now + chrono::Duration::minutes(30) + chrono::Duration::seconds(1)
            )),
            "in 30m"
        );
    }
}
