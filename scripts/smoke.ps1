#!/usr/bin/env pwsh
# Smoke-test a wsp build end to end.
#
# Runs against a real binary, in a sandboxed data directory, so it never
# touches your registry, mirrors, or workspaces.
#
#   ./scripts/smoke.ps1 -Wsp C:\path\to\wsp.exe -ExpectVersion 0.19.0-rc.1
#   ./scripts/smoke.ps1 -Wsp ./wsp.exe -Offline      # skip network steps
#
# Exits non-zero if any check fails.

param(
    [Parameter(Mandatory = $true)][string]$Wsp,
    [string]$ExpectVersion = "",
    [switch]$Offline
)

$ErrorActionPreference = "Continue"
# -match/-notmatch take regexes. Fixed literals below are written plain; any
# pattern built from a variable goes through [regex]::Escape, because generated
# names and paths carry characters a regex would read as syntax.
$failures = New-Object System.Collections.ArrayList

function Ok($msg) { Write-Host "  ok    $msg" }
function Bad($msg) { Write-Host "  FAIL  $msg" -ForegroundColor Red; [void]$failures.Add($msg) }

# Run wsp, capturing stdout+stderr. Returns the output; sets $global:LastRc.
function Wsp {
    $out = & $Wsp @args 2>&1 | Out-String
    $global:LastRc = $LASTEXITCODE
    return $out
}

# Split `wsp ls -q` output into the workspace-name arguments it represents.
# `Out-String` leaves a trailing newline, so normalize before exact membership
# checks or expanding the list into `wsp rm`.
function WorkspaceNames([string]$output) {
    $output -split '\r?\n' |
        ForEach-Object { $_.Trim() } |
        Where-Object { $_.Length -gt 0 }
}

# Resolve to an absolute path before any Push-Location changes the CWD.
$Wsp = (Resolve-Path $Wsp -ErrorAction Stop).Path

# --- sandbox -------------------------------------------------------------
# XDG_DATA_HOME is honoured on every platform, so this isolates config,
# mirrors, gc and templates. workspaces-dir is separate and set below.
$sandbox = Join-Path ([System.IO.Path]::GetTempPath()) ("wsp-smoke-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
New-Item -ItemType Directory -Force -Path $sandbox | Out-Null
$oldXdg = $env:XDG_DATA_HOME
$env:XDG_DATA_HOME = Join-Path $sandbox "data"
$workspaces = Join-Path $sandbox "workspaces"
New-Item -ItemType Directory -Force -Path $workspaces | Out-Null

# Point git at a minimal config so that user-level url.insteadOf rewrites
# (e.g. https://github.com/ -> git@github.com:) don't redirect the test
# clones to SSH, where the agent may not be available.
#
# gpgsign is off because the network section commits: a signing key the runner
# does not have would fail the commit rather than the check under test.
$gitConfig = Join-Path $sandbox "gitconfig"
@"
[user]
    email = smoke@test.local
    name = Smoke Test
[commit]
    gpgsign = false
"@ | Set-Content -Path $gitConfig -Encoding utf8
$oldGitConfigGlobal = $env:GIT_CONFIG_GLOBAL
$env:GIT_CONFIG_GLOBAL = $gitConfig
# GIT_CONFIG_GLOBAL does not shadow the system config, so a system-level
# core.hooksPath or url.insteadOf would still reach the fixture commits.
$oldGitConfigNoSystem = $env:GIT_CONFIG_NOSYSTEM
$env:GIT_CONFIG_NOSYSTEM = '1'

# Commands detect the workspace from the working directory, which
# XDG_DATA_HOME does not isolate. Run from inside a real workspace and doctor
# will happily inspect *that* one. Move somewhere neutral.
Push-Location $sandbox

Write-Host "sandbox: $sandbox"
Write-Host ""

try {
    # --- offline checks --------------------------------------------------
    Write-Host "offline"

    $v = (Wsp --version).Trim()
    if ($global:LastRc -ne 0) { Bad "--version exited $($global:LastRc)" }
    elseif ($ExpectVersion -and ($v -notmatch [regex]::Escape($ExpectVersion))) {
        Bad "--version says '$v', expected to contain '$ExpectVersion'"
    } else { Ok "--version: $v" }

    $h = Wsp --help
    if ($global:LastRc -ne 0) { Bad "--help exited $($global:LastRc)" } else { Ok "--help" }

    $oldPager = $env:PAGER
    $pagerOut = Join-Path $sandbox "pager-output"
    $pagerOutForSh = $pagerOut -replace '\\', '/'
    $env:PAGER = "cat > '$pagerOutForSh'"
    [void](Wsp --paginate whatsnew)
    if (($global:LastRc -eq 0) -and (Test-Path $pagerOut) -and ((Get-Content -Raw $pagerOut) -match "What's new in wsp")) {
        Ok "pager controls"
    } else { Bad "--paginate did not route whatsnew through PAGER" }

    $env:PAGER = "exit 23"
    $noPagerOut = (Wsp --no-pager whatsnew) -join "`n"
    if (($global:LastRc -eq 0) -and ($noPagerOut -match "What's new in wsp")) { Ok "no-pager override" }
    else { Bad "--no-pager invoked PAGER or lost direct output" }
    $env:PAGER = $oldPager

    $syncHelp = (Wsp sync --help) -join "`n"
    if (($global:LastRc -ne 0) -or ($syncHelp -notmatch [regex]::Escape("--yes"))) {
        Bad "sync --help does not expose --yes: $syncHelp"
    } else { Ok "sync --abort offers --yes" }
    if (($global:LastRc -ne 0) -or ($syncHelp -match [regex]::Escape("--no-discover"))) {
        Bad "sync --help exposes --no-discover: $syncHelp"
    } else { Ok "sync does not offer template discovery" }
    $skillsServe = $true
    foreach ($skill in 'wsp-manage', 'wsp-report', 'wsp-new-feature') {
        $skillText = Wsp skill show $skill
        if (($global:LastRc -ne 0) -or ($skillText.Trim().Length -eq 0) -or
            $skillText.Contains('is served by the installed')) { $skillsServe = $false }
    }
    $null = Wsp skill show no-such-skill
    $unknownRc = $global:LastRc
    $skillJson = Wsp skill show wsp-report --json
    if ($skillsServe -and ($unknownRc -ne 0) -and ($global:LastRc -eq 0) -and
        $skillJson.Contains('"name": "wsp-report"')) {
        Ok "skill show serves each bundled skill and rejects an unknown name"
    } else {
        Bad "skill show did not serve every bundled skill, or accepted an unknown name"
    }

    # The headline feature of this release: PowerShell integration must emit
    # a usable wrapper, not an empty file or an error.
    $c = Wsp completion powershell
    if ($global:LastRc -ne 0) { Bad "completion powershell exited $($global:LastRc)" }
    elseif ($c -notmatch "function wsp") { Bad "completion powershell has no 'function wsp'" }
    else { Ok "completion powershell" }

    # It must also parse as PowerShell, which is the part a string check misses.
    $errs = $null
    [void][System.Management.Automation.Language.Parser]::ParseInput($c, [ref]$null, [ref]$errs)
    if ($errs -and $errs.Count -gt 0) { Bad "completion output does not parse: $($errs[0].Message)" }
    else { Ok "completion output parses as PowerShell" }

    # Configure the sandbox's global defaults. branch-prefix is set so
    # doctor has nothing left to warn about, which lets the check below assert
    # a clean bill of health rather than merely "it ran".
    Wsp config set workspaces-dir $workspaces --global | Out-Null
    if ($global:LastRc -ne 0) { throw "config set workspaces-dir exited $($global:LastRc)" }
    $configuredWorkspaces = (Wsp config get workspaces-dir).Trim()
    if ($global:LastRc -ne 0 -or $configuredWorkspaces -cne $workspaces) {
        throw "config get workspaces-dir did not confirm the smoke directory"
    }
    Ok "config set workspaces-dir"
    Wsp config set branch-prefix smoke --global | Out-Null
    if ($global:LastRc -ne 0) { Bad "config set branch-prefix exited $($global:LastRc)" }

    # Exercise persisted policy and invocation overrides without network work.
    foreach ($mode in @("native", "parallel")) {
        $setOut = Wsp config set progress.mode $mode --global
        $setRc = $global:LastRc
        $modeOut = (Wsp config get progress.mode).Trim()
        if ($setRc -eq 0 -and $global:LastRc -eq 0 -and $modeOut -ceq $mode) {
            Ok "git progress mode round-trip $mode"
        } else { Bad "git progress mode round-trip ${mode}: $setOut $modeOut" }
        $modeOut = (Wsp --git-progress $mode config get progress.mode).Trim()
        if ($global:LastRc -eq 0 -and $modeOut -ceq $mode) {
            Ok "git progress flag accepts $mode"
        } else { Bad "git progress flag ${mode}: $modeOut" }
    }
    $progressConfigPath = Join-Path $env:XDG_DATA_HOME "wsp/config.yaml"
    $progressConfigBefore = Get-Content -Raw $progressConfigPath
    $modeOut = Wsp config set progress.mode automatic --global
    if ($global:LastRc -eq 0) { Bad "git progress accepted an invalid config mode" }
    elseif ($modeOut.Contains("progress mode must be 'parallel' or 'native'") -and
            (Get-Content -Raw $progressConfigPath) -ceq $progressConfigBefore) {
        Ok "git progress rejects invalid config without mutation"
    } else { Bad "git progress invalid config failed incorrectly or mutated config: $modeOut" }
    $modeOut = Wsp --git-progress automatic config set progress.mode native --global
    if ($global:LastRc -eq 0) { Bad "git progress accepted an invalid flag" }
    elseif ($modeOut.Contains("invalid value") -and $modeOut.Contains("--git-progress") -and
            $modeOut.Contains("parallel") -and $modeOut.Contains("native") -and
            (Get-Content -Raw $progressConfigPath) -ceq $progressConfigBefore) {
        Ok "git progress rejects invalid flag before work"
    } else { Bad "git progress invalid flag failed incorrectly or mutated config: $modeOut" }
    $setOut = Wsp config set progress.mode native --global
    $setRc = $global:LastRc
    $unsetOut = Wsp config unset progress.mode --global
    $unsetRc = $global:LastRc
    $modeOut = (Wsp config get progress.mode).Trim()
    if ($setRc -eq 0 -and $unsetRc -eq 0 -and $global:LastRc -eq 0 -and $modeOut -ceq "parallel") {
        Ok "git progress unset restores default"
    } else { Bad "git progress unset did not restore parallel: $setOut $unsetOut $modeOut" }

    # doctor exits non-zero on warnings, not just errors. On failure, report what
    # it objected to: "doctor reported problems" alone means instrumenting this
    # script to find out, and the answer is usually a check above having left
    # state behind.
    $dout = (Wsp doctor) -notmatch '✓'
    if ($global:LastRc -ne 0) {
        Bad "doctor in a fresh sandbox: $($dout -join '|')"
    } else { Ok "doctor (clean)" }

    Wsp ls | Out-Null
    if ($global:LastRc -ne 0) { Bad "ls exited $($global:LastRc)" } else { Ok "ls" }

    # A usage error is still an answer in JSON: the object on stdout, clap's exit
    # status 2, and nothing on stderr for a consumer that merges the streams.
    $usageOutPath = Join-Path $sandbox "usage-json.stdout"
    $usageErrPath = Join-Path $sandbox "usage-json.stderr"
    & $Wsp --json no-such-command 1> $usageOutPath 2> $usageErrPath
    $usageRc = $LASTEXITCODE
    $usageOut = Get-Content -Raw $usageOutPath
    if ($usageRc -eq 2 -and (Get-Item $usageErrPath).Length -eq 0 -and
        $usageOut -match '"error"' -and $usageOut -match 'unrecognized subcommand') {
        Ok "usage error under --json is JSON with exit 2"
    } else {
        Bad "usage error under --json: rc=$usageRc stdout=$usageOut stderr=$(Get-Content -Raw $usageErrPath)"
    }

    # `--schema` describes a command's --json output without running it: no
    # required arguments, no readable config, and nothing written. The data dir
    # here holds a config that does not parse, which every real command refuses.
    $brokenData = Join-Path $sandbox "broken-data"
    New-Item -ItemType Directory -Force -Path (Join-Path $brokenData "wsp") | Out-Null
    Set-Content -Path (Join-Path $brokenData "wsp/config.yaml") -Value "not: [valid yaml"
    $schemaOutPath = Join-Path $sandbox "schema.stdout"
    $schemaErrPath = Join-Path $sandbox "schema.stderr"
    $savedXdg = $env:XDG_DATA_HOME
    $env:XDG_DATA_HOME = $brokenData
    try {
        & $Wsp template show --schema --json 1> $schemaOutPath 2> $schemaErrPath
        $schemaRc = $LASTEXITCODE
    } finally { $env:XDG_DATA_HOME = $savedXdg }
    $schemaOut = Get-Content -Raw $schemaOutPath
    $schema = $null
    try { $schema = $schemaOut | ConvertFrom-Json } catch { }
    $left = @(Get-ChildItem -Name (Join-Path $brokenData "wsp"))
    if ($schemaRc -eq 0 -and (Get-Item $schemaErrPath).Length -eq 0 -and $null -ne $schema -and
        @($schema.oneOf).Count -eq 2 -and
        $schema.'$defs'.TemplateShowOutput.properties.repos.description -and
        $left.Count -eq 1 -and $left[0] -eq "config.yaml") {
        Ok "--schema answers without arguments or a readable config"
    } else {
        Bad "template show --schema: rc=$schemaRc stderr=$(Get-Content -Raw $schemaErrPath) left=$($left -join ',')"
    }
    & $Wsp whatsnew --schema 1> $null 2> $null
    if ($LASTEXITCODE -eq 2) {
        Ok "--schema is refused by a command with no JSON output"
    } else { Bad "whatsnew --schema exited $LASTEXITCODE, expected a usage error" }

    # Exercise guidance generation, repair, and removal through the shipped binary.
    $agentws = "smoke-agent-import-$((Get-Date).ToString('HHmmss'))"
    $agentdir = Join-Path $workspaces $agentws
    $agentsPath = Join-Path $agentdir 'AGENTS.md'
    $claudePath = Join-Path $agentdir 'CLAUDE.md'
    $agentOut = Wsp new $agentws --empty
    $agentCreated = $global:LastRc -eq 0
    if ($agentCreated -and (Test-Path $agentsPath -PathType Leaf) -and
        (Test-Path $claudePath -PathType Leaf) -and
        (Get-Item $claudePath).LinkType -eq $null -and
        [IO.File]::ReadAllText($claudePath) -ceq "@AGENTS.md`n" -and
        [IO.File]::ReadAllText($agentsPath).Contains('<!-- wsp:begin -->')) {
        Ok "new generates CLAUDE.md as a regular AGENTS.md import"
        $skillsMatch = $true
        foreach ($skill in 'wsp-manage', 'wsp-report', 'wsp-new-feature') {
            $claudeSkill = Join-Path $agentdir ".claude/skills/$skill/SKILL.md"
            $agentsSkill = Join-Path $agentdir ".agents/skills/$skill/SKILL.md"
            if (-not ((Test-Path $agentsSkill -PathType Leaf) -and (Test-Path $claudeSkill -PathType Leaf) -and
                ([IO.File]::ReadAllText($agentsSkill) -ceq [IO.File]::ReadAllText($claudeSkill)) -and
                ([IO.File]::ReadAllText($agentsSkill).Contains("wsp skill show $skill")))) { $skillsMatch = $false }
        }
        if ($skillsMatch) {
            Ok "new installs skills under .claude/skills and .agents/skills that point at wsp skill show"
        } else {
            Bad "new did not install identical skills under .claude/skills and .agents/skills that point at wsp skill show"
        }
        $agentsBefore = [IO.File]::ReadAllText($agentsPath)
        Remove-Item $claudePath
        Push-Location $agentdir
        try { $agentOut = Wsp doctor --fix; $agentDoctorRc = $global:LastRc }
        finally { Pop-Location }
        if ($agentDoctorRc -eq 0 -and (Test-Path $claudePath -PathType Leaf) -and
            (Get-Item $claudePath).LinkType -eq $null -and
            [IO.File]::ReadAllText($claudePath) -ceq "@AGENTS.md`n" -and
            [IO.File]::ReadAllText($agentsPath) -ceq $agentsBefore) {
            Ok "doctor repairs CLAUDE.md import without changing AGENTS.md"
        } else {
            Bad "doctor did not restore the regular import or changed AGENTS.md: $agentOut"
        }
        # A workspace from an older wsp: full skill text under .claude, nothing
        # under .agents. A skill the user added must survive the repair.
        $skillPath = { param($harness, $skill) Join-Path $agentdir "$harness/skills/$skill/SKILL.md" }
        $fullText = & $Wsp skill show wsp-manage | Out-String
        [IO.File]::WriteAllText((& $skillPath '.claude' 'wsp-manage'), $fullText)
        Remove-Item -Recurse (Join-Path $agentdir '.agents/skills/wsp-report')
        $userSkill = Join-Path $agentdir '.agents/skills/my-skill/SKILL.md'
        New-Item -ItemType Directory -Force -Path (Split-Path $userSkill) | Out-Null
        [IO.File]::WriteAllText($userSkill, "mine`n")
        Push-Location $agentdir
        try { $skillDoctor = (& $Wsp doctor --json 2>$null | Out-String | ConvertFrom-Json) }
        finally { Pop-Location }
        $skillWarn = @($skillDoctor.checks | Where-Object {
            $_.check -eq 'skill-files' -and $_.status -eq 'warn' -and $_.fixable -and
            (@($_.details.not_stub) -join ',') -ceq '.claude/skills/wsp-manage/SKILL.md' -and
            (@($_.details.missing) -join ',') -ceq '.agents/skills/wsp-report/SKILL.md' })
        if ($skillWarn.Count -eq 1 -and
            [IO.File]::ReadAllText((& $skillPath '.claude' 'wsp-manage')) -ceq $fullText) {
            Ok "doctor reports full-text and missing skill files without rewriting them"
        } else {
            Bad "doctor did not report the full-text and missing skill files: $($skillDoctor.checks | Where-Object check -eq 'skill-files' | ConvertTo-Json -Compress)"
        }
        Push-Location $agentdir
        try { $agentOut = Wsp doctor --fix; $skillFixRc = $global:LastRc }
        finally { Pop-Location }
        $stubsMatch = $true
        foreach ($skill in 'wsp-manage', 'wsp-report') {
            $claudeSkill = & $skillPath '.claude' $skill
            $agentsSkill = & $skillPath '.agents' $skill
            if (-not ((Test-Path $agentsSkill -PathType Leaf) -and
                ([IO.File]::ReadAllText($claudeSkill) -ceq [IO.File]::ReadAllText($agentsSkill)) -and
                ([IO.File]::ReadAllText($claudeSkill).Contains("wsp skill show $skill")))) { $stubsMatch = $false }
        }
        if ($skillFixRc -eq 0 -and $stubsMatch -and [IO.File]::ReadAllText($userSkill) -ceq "mine`n") {
            Ok "doctor --fix rewrites skill files as stubs and keeps user skills"
        } else {
            Bad "doctor --fix did not restore the skill stubs, or touched a user skill: $agentOut"
        }
        Remove-Item -Recurse (Split-Path $userSkill)
        $agentOut = '' | & $Wsp rm $agentws --json 2>&1 | Out-String
        $agentRmRc = $LASTEXITCODE
        if ($agentRmRc -eq 0 -and $agentOut.Contains('"ok": true') -and
            -not (Test-Path $agentdir)) {
            Ok "rm accepts generated CLAUDE.md import without force"
        } else {
            Bad "rm refused a workspace with generated imports: $agentOut"
        }
    } else {
        Bad "new did not generate AGENTS.md and a regular CLAUDE.md import: $agentOut"
    }
    # Keep later checks independent if guidance generation or repair failed.
    if (Test-Path $agentdir) { Wsp rm $agentws --force | Out-Null }

    # Quiet mode is for command substitution, so it must contain precisely the
    # workspace names: no table header, metadata, or recoverable-workspace footer.
    $quietws = "smoke-quiet-$((Get-Date).ToString('HHmmss'))"
    Wsp new $quietws --empty | Out-Null
    $quiet = @(WorkspaceNames (Wsp ls --quiet))
    if ($global:LastRc -ne 0) { Bad "ls --quiet exited $($global:LastRc)" }
    elseif ($quiet.Count -eq 1 -and $quiet[0] -ceq $quietws) { Ok "ls --quiet prints workspace names" }
    else { Bad "ls --quiet printed '$($quiet -join "`n")', expected '$quietws'" }
    Wsp rm $quietws --force | Out-Null

    # Quiet output becomes positional arguments in a caller, so no malformed
    # workspace directory may emit a flag that changes the removal of its victim.
    $victim = "smoke-quiet-victim-$((Get-Date).ToString('HHmmss'))"
    $malformed = Join-Path $workspaces "--force"
    $quietOutPath = Join-Path $sandbox "quiet-invalid.stdout"
    $quietErrPath = Join-Path $sandbox "quiet-invalid.stderr"
    Wsp new $victim --empty | Out-Null
    New-Item -ItemType File -Path (Join-Path $workspaces "$victim/user-file") | Out-Null
    New-Item -ItemType Directory -Path $malformed | Out-Null
    Copy-Item (Join-Path $workspaces "$victim/.wsp.yaml") (Join-Path $malformed ".wsp.yaml")
    & $Wsp ls -q 1> $quietOutPath 2> $quietErrPath
    $quietRc = $LASTEXITCODE
    $quietBytes = (Get-Item $quietOutPath).Length
    $names = @(& $Wsp ls -q 2> $null)
    & $Wsp rm $names --yes *> $null
    $forceRc = $LASTEXITCODE
    if ($quietRc -eq 0) { Bad "ls --quiet accepted an invalid workspace name" }
    elseif ($quietBytes -ne 0) { Bad "ls --quiet emitted names before rejecting an invalid workspace name" }
    elseif ($forceRc -eq 0) { Bad "invalid ls --quiet output allowed a forced victim removal" }
    elseif (Test-Path (Join-Path $workspaces $victim)) { Ok "ls --quiet rejects invalid workspace names" }
    else { Bad "invalid ls --quiet output removed its protected victim" }
    Remove-Item -Recurse -Force $malformed
    Wsp rm $victim --force | Out-Null

    # --size measures disk usage. For a removed workspace the number comes from
    # the gc metadata, written when it was removed, so it costs a metadata read
    # rather than a walk. Asserted by removing the payload and checking it holds.
    $sizews = "smoke-du-$((Get-Date).ToString('HHmmss'))"
    Wsp new $sizews --empty | Out-Null
    # Anchored on the header row and case-sensitive (`-cmatch`): `-match` ignores
    # case, so a workspace named "...size..." satisfied a bare search.
    if (((Wsp ls --size) -join "`n") -cnotmatch '(?m)^NAME.*SIZE') { Bad "ls --size printed no SIZE column" }
    else { Ok "ls --size adds a size column" }
    if (((Wsp ls) -join "`n") -cmatch '(?m)^NAME.*SIZE') { Bad "ls without --size printed a SIZE column" }
    else { Ok "ls without --size leaves the table alone" }

    Wsp rm $sizews --force | Out-Null
    # Read the row for this workspace by name, and empty only this entry:
    # reaching across the whole gc directory would target another check's
    # fixture the moment this block moves.
    function Reported($name) {
        (Wsp ls --removed --size) -split "`n" |
            Where-Object { $_ -match "^$([regex]::Escape($name))\s" } |
            ForEach-Object {
                # The SIZE cell is the fourth and fifth whitespace-delimited
                # columns. The later "0s ago" cell is a rendering of the
                # current time and must not affect this metadata-persistence
                # assertion.
                $columns = $_ -split '\s+'
                if ($columns.Count -ge 5) { "$($columns[3]) $($columns[4])" }
            } |
            Select-Object -First 1
    }
    $gcdir = Get-ChildItem -Path (Join-Path $env:XDG_DATA_HOME "wsp/gc") -Directory |
        Where-Object { $_.Name -like "$sizews`__*" } | Select-Object -First 1
    $before = Reported $sizews
    Get-ChildItem -Path $gcdir.FullName -Recurse -File |
        Where-Object { $_.Name -ne '.wsp-gc.yaml' } | Remove-Item -Force -ErrorAction SilentlyContinue
    $after = Reported $sizews
    if ($before -and $before -eq $after) {
        Ok "ls --removed --size reads the size recorded at removal"
    } else {
        Bad "removed size changed when the files went ($before -> $after), so it was recomputed"
    }
    Remove-Item -Recurse -Force $gcdir.FullName -ErrorAction SilentlyContinue

    # Explicit workspace names are processed in order in one invocation.
    $batchone = "smoke-batch-one-$((Get-Date).ToString('HHmmss'))"
    $batchtwo = "smoke-batch-two-$((Get-Date).ToString('HHmmss'))"
    Wsp new $batchone --empty | Out-Null
    Wsp new $batchtwo --empty | Out-Null
    $batchOut = (Wsp rm --force --json -- $batchone $batchtwo) -join ([Environment]::NewLine)
    $rmBatchRc = $global:LastRc
    $remaining = @(WorkspaceNames (Wsp ls -q))
    if ($rmBatchRc -ne 0) { Bad "rm multiple workspace names exited $rmBatchRc" }
    elseif ($batchOut -notmatch '"removals"') { Bad "rm multiple workspace names did not return batch JSON" }
    elseif ([regex]::Matches($batchOut, '"ok": true').Count -ne 2) { Bad "rm multiple workspace names did not report both successes" }
    elseif ($remaining.Count -eq 0) { Ok "rm removes multiple explicitly named workspaces" }
    else { Bad "rm multiple workspace names left '$($remaining -join ', ')" }

    # Successful text batches show one deadline per workspace and shared
    # recovery instructions once for the whole batch.
    $textbatchone = "smoke-rm-text-batch-one-$((Get-Date).ToString('HHmmss'))"
    $textbatchtwo = "smoke-rm-text-batch-two-$((Get-Date).ToString('HHmmss'))"
    $textbatchthree = "smoke-rm-text-batch-three-$((Get-Date).ToString('HHmmss'))"
    $textBatchSetupOk = $true
    foreach ($textBatchName in @($textbatchone, $textbatchtwo, $textbatchthree)) {
        Wsp new $textBatchName --empty | Out-Null
        if ($global:LastRc -ne 0) { $textBatchSetupOk = $false }
    }
    if (-not $textBatchSetupOk) {
        Bad "rm text batch fixture creation failed; did not force-remove workspaces"
    } else {
        $textBatchStdoutPath = Join-Path $sandbox "rm-text-batch.stdout"
        $textBatchStderrPath = Join-Path $sandbox "rm-text-batch.stderr"
        & $Wsp rm --force -- $textbatchone $textbatchtwo $textbatchthree 1> $textBatchStdoutPath 2> $textBatchStderrPath
        $textBatchRc = $LASTEXITCODE
        $textBatchOut = Get-Content -Raw $textBatchStdoutPath
        $textBatchErr = Get-Content -Raw $textBatchStderrPath
        $textBatchRecoveryCount = [regex]::Matches($textBatchOut, 'wsp recover ').Count
        $textBatchDeadlineCount = [regex]::Matches($textBatchOut, 'recoverable until ').Count
        $textBatchListingCount = [regex]::Matches($textBatchOut, 'lists all recoverable workspaces\.').Count
        $textBatchExpectedGuidance = 'Restore one with `wsp recover <name>`; `wsp ls --removed` lists all recoverable workspaces.'
        $textBatchHasAllRows = $textBatchOut.Contains('Workspace "' + $textbatchone + '" removed, recoverable until ') `
            -and $textBatchOut.Contains('Workspace "' + $textbatchtwo + '" removed, recoverable until ') `
            -and $textBatchOut.Contains('Workspace "' + $textbatchthree + '" removed, recoverable until ')
        if ($textBatchRc -ne 0) { Bad "rm successful text batch exited $textBatchRc" }
        elseif ($textBatchRecoveryCount -ne 1) { Bad "rm text batch printed recovery guidance $textBatchRecoveryCount times" }
        elseif ($textBatchDeadlineCount -ne 3) { Bad "rm text batch printed $textBatchDeadlineCount recovery deadlines, expected 3" }
        elseif ($textBatchListingCount -ne 1) { Bad "rm text batch printed the removed-workspace listing guidance $textBatchListingCount times" }
        elseif (-not $textBatchOut.Contains($textBatchExpectedGuidance)) { Bad "rm text batch omitted the exact recovery instructions" }
        elseif (-not $textBatchHasAllRows) { Bad "rm text batch omitted a workspace recovery deadline" }
        elseif ($textBatchErr -and $textBatchErr.Contains([string][char]27)) { Bad "rm successful text batch wrote terminal escapes to redirected stderr: $textBatchErr" }
        else { Ok "rm text batch shows deadlines per workspace and recovery guidance once" }
    }

    # A batch may finish one workspace before the next needs confirmation.
    # Non-interactive callers must get the current name and stop at that item.
    $confirmfirst = "smoke-rm-confirm-first-$((Get-Date).ToString('HHmmss'))"
    $confirmpartial = "smoke-rm-confirm-partial-$((Get-Date).ToString('HHmmss'))"
    $confirmlater = "smoke-rm-confirm-later-$((Get-Date).ToString('HHmmss'))"
    Wsp new $confirmfirst --empty | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $workspaces $confirmpartial) | Out-Null
    Wsp new $confirmlater --empty | Out-Null
    $confirmStdoutPath = Join-Path $sandbox "rm-confirm.stdout"
    $confirmStderrPath = Join-Path $sandbox "rm-confirm.stderr"
    '' | & $Wsp rm $confirmfirst $confirmpartial $confirmlater 1> $confirmStdoutPath 2> $confirmStderrPath
    $confirmRc = $LASTEXITCODE
    $confirmErr = Get-Content -Raw $confirmStderrPath
    if ($confirmRc -eq 0) { Bad "rm batch unexpectedly confirmed a partial workspace without a TTY" }
    elseif (-not $confirmErr.Contains('pass --yes to confirm: wsp rm "' + $confirmpartial + '" --yes')) {
        Bad "rm batch non-TTY error did not name the current workspace: $confirmErr"
    }
    elseif ((Test-Path (Join-Path $workspaces $confirmfirst)) -or
        -not (Test-Path (Join-Path $workspaces $confirmpartial)) -or
        -not (Test-Path (Join-Path $workspaces $confirmlater))) {
        Bad "rm batch non-TTY error did not stop at the current workspace"
    } else { Ok "rm batch non-TTY error names current workspace" }
    Wsp rm $confirmpartial --yes | Out-Null
    Wsp rm $confirmlater --force | Out-Null

    # Without .wsp.yaml nothing can vouch for the contents, so --yes must not
    # remove them. --force may, and the files must come back.
    $nometa = "smoke-rm-no-metadata-$((Get-Date).ToString('HHmmss'))"
    $nometaDir = Join-Path $workspaces $nometa
    $nometaFile = Join-Path $nometaDir "user-file"
    Wsp new $nometa --empty | Out-Null
    Set-Content -Path $nometaFile -Value "keep"
    Remove-Item -Force (Join-Path $nometaDir ".wsp.yaml")
    $nometaStderrPath = Join-Path $sandbox "rm-no-metadata.stderr"
    & $Wsp rm $nometa --yes 1> $null 2> $nometaStderrPath
    $nometaRc = $LASTEXITCODE
    $nometaErr = Get-Content -Raw $nometaStderrPath
    if ($nometaRc -eq 0) { Bad "rm --yes removed a workspace with contents and no .wsp.yaml" }
    elseif ($nometaErr -and $nometaErr.Contains('workspace "' + $nometa + '" has no .wsp.yaml') -and
        $nometaErr.Contains('--force') -and (Test-Path $nometaFile)) {
        Ok "rm --yes refuses contents without .wsp.yaml"
    } else { Bad "rm without .wsp.yaml failed for another reason: $nometaErr" }
    Wsp rm $nometa --force | Out-Null
    $nometaGone = -not (Test-Path $nometaDir)
    Wsp recover $nometa | Out-Null
    if ($nometaGone -and (Test-Path $nometaFile) -and (Get-Content $nometaFile) -eq "keep") {
        Ok "rm --force without .wsp.yaml is recoverable"
    } else { Bad "rm --force without .wsp.yaml was not recoverable (removed: $nometaGone)" }
    Wsp rm $nometa --force | Out-Null

    # A batch reports completed work and its first failure. The final workspace
    # must be untouched so users can fix the error and rerun it explicitly.
    $failfirst = "smoke-rm-first-$((Get-Date).ToString('HHmmss'))"
    $faillater = "smoke-rm-later-$((Get-Date).ToString('HHmmss'))"
    $failmissing = "smoke-rm-missing-$((Get-Date).ToString('HHmmss'))"
    Wsp new $failfirst --empty | Out-Null
    Wsp new $faillater --empty | Out-Null
    $jsonStdoutPath = Join-Path $sandbox "rm-batch-json.stdout"
    $jsonStderrPath = Join-Path $sandbox "rm-batch-json.stderr"
    & $Wsp rm $failfirst $failmissing $faillater --yes --json 1> $jsonStdoutPath 2> $jsonStderrPath
    $failRc = $LASTEXITCODE
    $failOut = Get-Content -Raw $jsonStdoutPath
    $failErr = [string](Get-Content -Raw $jsonStderrPath)
    $remaining = @(WorkspaceNames (Wsp ls -q))
    $firstField = '"workspace": "' + $failfirst + '"'
    $missingField = '"workspace": "' + $failmissing + '"'
    if ($failRc -eq 0) { Bad "rm batch unexpectedly succeeded after a missing workspace" }
    elseif ($failOut -notmatch '"removals"') { Bad "rm batch failure did not return batch JSON" }
    elseif (-not $failOut.Contains($firstField)) { Bad "rm batch failure omitted the completed workspace" }
    elseif (-not $failOut.Contains($missingField)) { Bad "rm batch failure omitted the failed workspace" }
    elseif ($failOut -notmatch '"ok": false') { Bad "rm batch failure did not report failure" }
    elseif ($failErr -and $failErr.Contains('Failed to remove workspace "' + $failmissing + '"')) { Bad "rm JSON batch duplicated the failure on stderr" }
    elseif ($remaining -notcontains $faillater -or $remaining -contains $failfirst) { Bad "rm batch did not stop at the first failure" }
    else { Ok "rm reports and stops at first batch failure" }
    Wsp rm $faillater --force | Out-Null

    # In text mode, completed removals remain pipeable while the failed removal
    # is diagnostic output. The process still reports failure after rendering both.
    $textfirst = "smoke-rm-text-first-$((Get-Date).ToString('HHmmss'))"
    $textlater = "smoke-rm-text-later-$((Get-Date).ToString('HHmmss'))"
    $textmissing = "smoke-rm-text-missing-$((Get-Date).ToString('HHmmss'))"
    $textStdoutPath = Join-Path $sandbox "rm-batch.stdout"
    $textStderrPath = Join-Path $sandbox "rm-batch.stderr"
    Wsp new $textfirst --empty | Out-Null
    Wsp new $textlater --empty | Out-Null
    & $Wsp rm $textfirst $textmissing $textlater --yes 1> $textStdoutPath 2> $textStderrPath
    $textRc = $LASTEXITCODE
    $textOut = Get-Content -Raw $textStdoutPath
    $textErr = Get-Content -Raw $textStderrPath
    $textSuccess = 'Workspace "' + $textfirst + '" removed, recoverable until '
    $textFailure = 'Failed to remove workspace "' + $textmissing + '"'
    $remaining = @(WorkspaceNames (Wsp ls -q))
    if ($textRc -eq 0) { Bad "rm text batch unexpectedly succeeded after a missing workspace" }
    elseif (-not $textOut.Contains($textSuccess)) { Bad "rm text batch omitted the completed workspace" }
    elseif ($textOut.Contains($textFailure)) { Bad "rm text batch printed the failure on stdout" }
    elseif (-not $textErr.Contains($textFailure)) { Bad "rm text batch omitted the failure from stderr" }
    elseif ($remaining -notcontains $textlater) { Bad "rm text batch did not stop at the first failure" }
    else { Ok "rm text sends batch failures to stderr" }
    Wsp rm $textlater --force | Out-Null

    # Non-interactive setup prints the manual guide instead of prompting, and
    # omits the branch-prefix line when one is already configured -- which the
    # check above did. Asserting that absence makes this a statement about real
    # config rather than "the command ran". The empty-string pipe forces a
    # non-TTY stdin, so it cannot prompt and cannot hang a run from a terminal.
    $setupOut = ('' | & $Wsp setup 2>&1) -join "`n"
    if (($setupOut -match [regex]::Escape("requires an interactive terminal")) -and
        ($setupOut -notmatch [regex]::Escape("config set branch-prefix"))) {
        Ok "setup declines non-interactively and reflects config"
    } else { Bad "setup did not print the expected non-interactive guide: $setupOut" }

    # Exercise real Git access in the sandbox, including failure after its
    # remote disappears. stdout alone must remain a parseable DoctorOutput.
    $accessSource = Join-Path $sandbox "access-source"
    $accessUrl = "https://github.com/smoke/access"
    $accessTrace = Join-Path $sandbox "access-trace"
    $accessStderr = Join-Path $sandbox "access-stderr"
    $accessOldTrace = $env:GIT_TRACE2_EVENT
    try {
        & git init -q --initial-branch=main $accessSource 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "access fixture git init failed" }
        & git -C $accessSource commit -q --allow-empty -m initial 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "access fixture git commit failed" }
        $accessPath = $accessSource.Replace('\', '/')
        if ($accessPath -match '^[A-Za-z]:') { $accessPath = '/' + $accessPath }
        & git config --file $gitConfig "url.file://$accessPath.insteadOf" $accessUrl
        if ($LASTEXITCODE -ne 0) { throw "access fixture rewrite failed" }
        [void](Wsp registry add $accessUrl)
        if ($global:LastRc -ne 0) { throw "access fixture registration failed" }
        $accessBefore = Get-Content -Raw (Join-Path $env:XDG_DATA_HOME 'wsp/config.yaml')
        $env:GIT_TRACE2_EVENT = $accessTrace.Replace('\', '/')
        [System.IO.File]::WriteAllText($accessTrace, '')
        $accessPlain = (& $Wsp doctor --json 2> $accessStderr | Out-String) | ConvertFrom-Json
        $plainChecks = @($accessPlain.checks | Where-Object { $_.check -eq 'git-access' })
        $plainTrace = [string](Get-Content -Raw $accessTrace)
        if ($plainChecks.Count -eq 0 -and $plainTrace -notmatch '"ls-remote"') {
            Ok "doctor keeps remote access opt-in"
        } else { Bad "plain doctor checked remote access" }
        foreach ($accessCommand in @('setup', 'doctor')) {
            [System.IO.File]::WriteAllText($accessTrace, '')
            $accessResult = ('' | & $Wsp $accessCommand --check-access --git-progress native --json 2> $accessStderr | Out-String)
            $accessRc = $LASTEXITCODE
            $accessParsed = $accessResult | ConvertFrom-Json
            $accessChecks = @($accessParsed.checks | Where-Object { $_.check -eq 'git-access' })
            $accessAfter = Get-Content -Raw (Join-Path $env:XDG_DATA_HOME 'wsp/config.yaml')
            if ($accessRc -eq 0 -and $accessChecks.Count -eq 1 -and
                $accessChecks[0].details.result -eq 'succeeded' -and
                $accessChecks[0].details.mode -eq 'parallel' -and
                (Get-Content -Raw $accessTrace) -match '"ls-remote"' -and $accessBefore -ceq $accessAfter) {
                Ok "$accessCommand --check-access observes real access without changing config"
            } else { Bad "$accessCommand --check-access failed or returned invalid JSON: $accessResult" }
        }
        Move-Item $accessSource (Join-Path $sandbox 'access-source-offline')
        [System.IO.File]::WriteAllText($accessTrace, '')
        $accessResult = ('' | & $Wsp setup --check-access --json 2> $accessStderr | Out-String)
        $accessRc = $LASTEXITCODE
        $accessParsed = $accessResult | ConvertFrom-Json
        $accessChecks = @($accessParsed.checks | Where-Object { $_.check -eq 'git-access' })
        $accessStarts = @(Get-Content $accessTrace | ForEach-Object { $_ | ConvertFrom-Json } |
            Where-Object { $_.event -eq 'start' -and $_.argv -contains 'ls-remote' })
        $accessAfter = Get-Content -Raw (Join-Path $env:XDG_DATA_HOME 'wsp/config.yaml')
        if ($accessRc -ne 0 -and $accessChecks.Count -eq 1 -and
            $accessChecks[0].details.result -eq 'failed' -and $accessChecks[0].details.cause -eq 'unknown' -and
            $accessChecks[0].message.Contains('--git-progress native') -and $accessStarts.Count -eq 1 -and
            $accessBefore -ceq $accessAfter) {
            Ok "access failure offers native mode without retry or config mutation"
        } else { Bad "access failure lost its structured result or retried: $accessResult" }
        [void](Wsp registry rm access)
        if ($global:LastRc -ne 0) { Bad "access fixture cleanup failed" }
    } catch { Bad "access fixture: $($_.Exception.Message)" }
    finally {
        if ($null -eq $accessOldTrace) { Remove-Item Env:\GIT_TRACE2_EVENT -ErrorAction SilentlyContinue }
        else { $env:GIT_TRACE2_EVENT = $accessOldTrace }
    }

    # Local repositories: a directory on this machine registers by its path, every
    # spelling of it is one repository, the workspace clone looks like a plain
    # clone of that path, and a source that moves is reported rather than guessed
    # at. Windows is where drive letters, backslashes and the \\?\ prefix reach
    # the resolver.
    function GitQuiet { & git @args 2>&1 | Out-Null; return ($LASTEXITCODE -eq 0) }
    $lrSrc = Join-Path $sandbox "local-src"
    $lrBare = Join-Path $sandbox "local-demo.git"
    $lrws = "smoke-local-" + (Get-Date).ToString('HHmmss')
    if ((GitQuiet init -q --initial-branch=main $lrSrc) -and
        (GitQuiet -C $lrSrc commit -q --allow-empty -m one) -and
        (GitQuiet clone -q --bare $lrSrc $lrBare) -and
        (GitQuiet -C $lrSrc remote add origin $lrBare)) {
        [void](Wsp registry add $lrBare)
        $lrAddRc = $global:LastRc
        $lrRepos = @((& $Wsp registry ls --json 2>$null | Out-String | ConvertFrom-Json).repos |
            Where-Object { $_.identity -like 'local/*' })
        if ($lrAddRc -eq 0 -and $lrRepos.Count -eq 1 -and $lrRepos[0].identity -match '^local/[0-9a-f]{12}/local-demo$') {
            Ok "registry add accepts a local path"
        } else { Bad "registry add of a local path gave: $($lrRepos | ConvertTo-Json -Compress)" }
        $lrId = $lrRepos[0].identity
        $lrUrl = $lrRepos[0].url

        $lrSame = $true
        $lrOut = ''
        $lrFilePath = $lrBare.Replace('\', '/')
        if ($lrFilePath -notmatch '^/') { $lrFilePath = '/' + $lrFilePath }
        $lrSpellings = @(
            "./local-demo.git",
            ($lrBare + [System.IO.Path]::DirectorySeparatorChar),
            ("file://" + $lrFilePath),
            (Join-Path $sandbox ("../" + (Split-Path -Leaf $sandbox) + "/local-demo.git"))
        )
        foreach ($spelling in $lrSpellings) {
            $lrOut = Wsp registry add $spelling
            if ($global:LastRc -eq 0 -or -not $lrOut.Contains("repo local-demo (local) already registered")) { $lrSame = $false }
        }
        $lrCount = @((& $Wsp registry ls --json 2>$null | Out-String | ConvertFrom-Json).repos).Count
        if ($lrSame -and $lrCount -eq 1) { Ok "every spelling of a local path is one repository" }
        else { Bad "a spelling of the local path registered a second repository: $lrOut" }

        [void](Wsp new $lrws local-demo)
        $lrClone = Join-Path (Join-Path $workspaces $lrws) "local-demo"
        $lrRemotes = (& git -C $lrClone remote 2>&1 | Out-String).Trim()
        $lrOrigin = (& git -C $lrClone remote get-url origin 2>&1 | Out-String).Trim()
        if ($lrRemotes -eq 'origin' -and $lrOrigin -eq $lrUrl) { Ok "local repository clones with its path as origin" }
        else { Bad "workspace clone of the local repository has remotes '$lrRemotes' and origin '$lrOrigin', want '$lrUrl'" }

        [void](GitQuiet -C $lrSrc commit -q --allow-empty -m two)
        [void](GitQuiet -C $lrSrc push -q origin main)
        $lrSync = Wsp sync $lrws
        if ($global:LastRc -eq 0 -and $lrSync.Contains('fast-forwarded')) { Ok "sync fast-forwards from a local repository" }
        else { Bad "sync did not fast-forward from the local repository: $lrSync" }

        Move-Item -LiteralPath $lrBare -Destination ($lrBare + ".moved")
        [void](Wsp sync $lrws)
        $lrSyncRc = $global:LastRc
        $lrDoctor = (& $Wsp doctor --json 2>$null | Out-String | ConvertFrom-Json)
        $lrMissing = @($lrDoctor.checks | Where-Object {
            $_.check -eq 'local-repo-missing' -and $_.status -eq 'warn' -and $_.message.Contains($lrId) })
        if ($lrSyncRc -ne 0 -and $lrMissing.Count -eq 1) { Ok "a moved local repository fails closed and doctor names it" }
        else { Bad "moved local repository: sync exited $lrSyncRc, doctor reported $($lrMissing.Count) check(s)" }
        $lrText = (& $Wsp doctor 2>&1 | Out-String)
        if ($lrText.Contains("local-demo (local): local repo path missing") -and
            $lrText.Contains("wsp registry rm $lrId") -and
            -not $lrText.Contains("$lrId`: local repo path missing")) {
            Ok "doctor names a local repository without its hash"
        } else { Bad "doctor did not name the local repository plainly: $lrText" }
        $lrMv = Wsp registry mv $lrId ($lrBare + ".moved")
        $lrMvRc = $global:LastRc
        $lrOrigin = (& git -C $lrClone remote get-url origin 2>&1 | Out-String).Trim()
        [void](Wsp sync $lrws)
        if ($lrMvRc -eq 0 -and $lrOrigin -eq ($lrUrl + ".moved") -and $global:LastRc -eq 0) {
            Ok "registry mv follows a moved repository into its workspaces"
        } else { Bad "registry mv did not follow the moved repository: origin '$lrOrigin': $lrMv" }
        $lrId = @((& $Wsp registry ls --json 2>$null | Out-String | ConvertFrom-Json).repos |
            Where-Object { $_.identity -like 'local/*' })[0].identity
        [void](Wsp rm $lrws --force)
        if ($global:LastRc -ne 0) { Bad "local repository fixture workspace cleanup failed" }
        [void](Wsp registry rm $lrId)
        if ($global:LastRc -ne 0) { Bad "local repository fixture cleanup failed" }
    } else { Bad "local repository fixture setup failed" }

    # Removal and recovery, end to end. Worth smoking rather than trusting to
    # unit tests: this is the one path where a bug loses a user's work, and an
    # --empty workspace exercises all of it without network. On Windows it also
    # covers the rename/delete-while-cwd restriction, which no unit test can.
    $gcws = "smoke-gc-$((Get-Date).ToString('HHmmss'))"
    Wsp new $gcws --empty | Out-Null
    if ($global:LastRc -ne 0) { Bad "new --empty exited $($global:LastRc)" } else { Ok "new --empty" }

    Wsp rm $gcws --force | Out-Null
    if ($global:LastRc -ne 0) { Bad "rm --force exited $($global:LastRc)" } else { Ok "rm --force" }

    $rem = Wsp ls --removed
    if ($rem -notmatch [regex]::Escape($gcws)) { Bad "ls --removed does not list $gcws" }
    else { Ok "ls --removed shows the removed workspace" }

    $act = Wsp ls
    if ($act -notmatch "recoverable") {
        Bad "ls does not mention that something is recoverable"
    } else { Ok "ls footer points at the removed workspace" }

    # Bare `wsp` runs the same listing through a different path, which used to
    # overwrite the footer with navigation advice.
    $bare = Wsp
    if ($bare -notmatch "recoverable") { Bad "bare wsp dropped the recoverable footer" }
    else { Ok "bare wsp keeps the recoverable footer" }

    # Bare `recover` must refuse rather than list: an argumentless mutation is
    # what made the command's name mean two things. Non-zero exit is the contract.
    Wsp recover | Out-Null
    if ($global:LastRc -eq 0) { Bad "bare recover succeeded; it must ask for a workspace name" }
    else { Ok "bare recover refuses without a name" }

    Wsp recover $gcws | Out-Null
    if ($global:LastRc -ne 0) { Bad "recover exited $($global:LastRc)" } else { Ok "recover <name>" }

    $act = Wsp ls
    if ($act -notmatch [regex]::Escape($gcws)) { Bad "$gcws missing from ls after recover" }
    else { Ok "recovered workspace is back in ls" }

    Wsp rm $gcws --force | Out-Null

    # Backdate only the expired fixture, without waiting or changing retention.
    $purgews = "smoke-gc-readonly-$PID"
    Wsp new $purgews --empty | Out-Null
    if ($global:LastRc -ne 0) { throw "gc read-only workspace creation failed" }
    Wsp rm $purgews --force | Out-Null
    if ($global:LastRc -ne 0) { throw "gc read-only workspace removal failed" }
    $expiredDirs = @(Get-ChildItem -LiteralPath (Join-Path $env:XDG_DATA_HOME 'wsp/gc') -Directory |
        Where-Object { $_.Name.StartsWith("${purgews}__") })
    $recentDirs = @(Get-ChildItem -LiteralPath (Join-Path $env:XDG_DATA_HOME 'wsp/gc') -Directory |
        Where-Object { $_.Name.StartsWith("${gcws}__") })
    if ($expiredDirs.Count -ne 1 -or $recentDirs.Count -ne 1) { throw "gc fixture paths are ambiguous" }
    $expired = $expiredDirs[0].FullName
    $nested = Join-Path $expired 'cache/module'
    $recent = Join-Path $recentDirs[0].FullName 'module'
    $outside = Join-Path $sandbox 'external-module'
    New-Item -ItemType Directory -Force -Path $nested, $recent, $outside | Out-Null
    'expired module' | Set-Content -LiteralPath (Join-Path $nested 'source.go')
    'recent module' | Set-Content -LiteralPath (Join-Path $recent 'source.go')
    'external module' | Set-Content -LiteralPath (Join-Path $outside 'source.go')
    $linkType = if ($IsWindows) { 'Junction' } else { 'SymbolicLink' }
    New-Item -ItemType $linkType -Path (Join-Path $nested 'external-link') -Value $outside -ErrorAction Stop | Out-Null
    $meta = Join-Path $expired '.wsp-gc.yaml'
    $aged = (Get-Content -LiteralPath $meta -Raw) -replace '(?m)^trashed_at:.*$', 'trashed_at: 2000-01-01T00:00:00Z'
    Set-Content -LiteralPath $meta -Value $aged
    try {
        if (-not $IsWindows) {
            New-Item -ItemType SymbolicLink -Path (Join-Path $nested 'dangling-link') -Value 'missing' -ErrorAction Stop | Out-Null
            & chmod 555 $nested $expired $recent $outside
            if ($LASTEXITCODE -ne 0) { throw "gc read-only permissions setup failed" }
            $recentMode = [System.IO.File]::GetUnixFileMode($recent)
            $outsideMode = [System.IO.File]::GetUnixFileMode($outside)
        } else {
            # Windows attributes do not implement Unix mode 0555. This branch
            # covers the shared retention and junction contract without ACL changes.
            $recentMode = (Get-Item -LiteralPath $recent).Attributes
            $outsideMode = (Get-Item -LiteralPath $outside).Attributes
        }
        $purgeOut = & $Wsp doctor --fix --json 2> (Join-Path $sandbox 'gc-stderr') | Out-String
        $purgeRc = $LASTEXITCODE
        $purgeOut | & jq -e '.checks[] | select(.check == "gc-stale-entries") | .message == "purged 1 stale gc entries"' | Out-Null
        if ($purgeRc -eq 0 -and $LASTEXITCODE -eq 0 -and -not (Test-Path -LiteralPath $expired)) {
            Ok "gc purges expired read-only directories"
        } else { Bad "gc failed to purge read-only fixture: $purgeOut" }
        $recentAfter = if ($IsWindows) { (Get-Item -LiteralPath $recent).Attributes } else { [System.IO.File]::GetUnixFileMode($recent) }
        if ((Get-Content -LiteralPath (Join-Path $recent 'source.go') -Raw).Trim() -eq 'recent module' -and $recentAfter -eq $recentMode) {
            Ok "gc preserves recent contents and permissions"
        } else { Bad "gc changed the recent module fixture" }
        $outsideAfter = if ($IsWindows) { (Get-Item -LiteralPath $outside).Attributes } else { [System.IO.File]::GetUnixFileMode($outside) }
        if ((Get-Content -LiteralPath (Join-Path $outside 'source.go') -Raw).Trim() -eq 'external module' -and $outsideAfter -eq $outsideMode) {
            Ok "gc preserves external link target contents and permissions"
        } else { Bad "gc changed the external link target" }
    } finally {
        if (-not $IsWindows) { & chmod -R u+w $expired $recent $outside 2>$null }
    }

    # Guides are compiled into the binary, so a build that lost them still
    # passes every unit test. Assert on the body, not just the exit code.
    $g = Wsp help gc
    if ($g -notmatch "retention-days") { Bad "help gc did not print the gc guide" }
    else { Ok "help gc prints the guide" }

    # The only non-interactive path through init. The sample is what a user
    # pastes into a repo, so it has to contain the key it is a sample of.
    $sample = Wsp init --print-sample
    if ($sample -notmatch "setup_commands") { Bad "init --print-sample printed no setup_commands key" }
    else { Ok "init --print-sample" }

    # Templates round-trip entirely offline: an unregistered URL is stored
    # verbatim and never cloned.
    $tmpl = "smoke-tmpl-$((Get-Date).ToString('HHmmss'))"
    Wsp template new $tmpl 'git@test.local:user/repo.git' | Out-Null
    if ((Wsp template ls) -notmatch [regex]::Escape($tmpl)) { Bad "$tmpl missing from template ls" }
    else { Ok "template new shows up in template ls" }

    # A second template, so removing the first asserts a presence as well as an
    # absence. Absence alone is satisfied by a binary that does nothing at all.
    Wsp template new "$tmpl-keep" 'git@test.local:user/other.git' | Out-Null
    Wsp template rm $tmpl | Out-Null
    $remaining = (Wsp template ls) -join "`n"
    if (($remaining -match [regex]::Escape("$tmpl-keep")) -and
        ($remaining -notmatch [regex]::Escape("$tmpl "))) {
        Ok "template rm removes one and keeps the other"
    } else { Bad "template rm left the wrong set: $remaining" }
    # Leave nothing behind: its repo is not in the registry, so `wsp doctor` in
    # the network half would warn and exit non-zero on a template this check
    # created.
    Wsp template rm "$tmpl-keep" | Out-Null

    # One local workspace covers the commands that need a workspace but no
    # network. Left behind for the sandbox teardown to collect.
    $lws = "smoke-local-$((Get-Date).ToString('HHmmss'))"
    Wsp new $lws --empty | Out-Null

    # -- collects the trailing tokens, so a description needs no shell quoting.
    # It has to reach the listing, which is the only place a user ever sees it.
    # Quoted so PowerShell passes it along instead of eating it as its own
    # end-of-parameters marker.
    Wsp describe $lws '--' described by smoke | Out-Null
    if ((Wsp ls) -notmatch "described by smoke") {
        Bad "the description set by describe is missing from ls"
    } else { Ok "describe reaches the ls listing" }

    # Without shell integration cd prints the destination instead of moving.
    # Read stdout alone -- the "integration not active" hints go to stderr, and
    # the Wsp helper merges the two.
    $dest = (& $Wsp cd $lws 2>$null | Out-String).Trim()
    # Compare against the workspace asked for: "is a workspace" would accept
    # the wrong one. Windows can hand back an 8.3 short path, so resolve both
    # sides before comparing rather than trusting the spelling.
    $want = (Resolve-Path (Join-Path $workspaces $lws) -ErrorAction SilentlyContinue).Path
    $got = if ($dest) { (Resolve-Path $dest -ErrorAction SilentlyContinue).Path } else { $null }
    if (-not $got -or $got -ne $want) {
        Bad "cd printed '$dest', expected '$want'"
    } else { Ok "cd prints the workspace path" }

    # Navigation must not invoke Git when a populated mirror has newer refs.
    # Check Trace2 with a positive control before using it to assert no Git ran.
    $cdws = "smoke-cd-$PID"
    $cdDir = Join-Path $workspaces $cdws
    $cdSource = Join-Path $sandbox "cd-source"
    $cdClone = Join-Path $cdDir "widgets"
    $cdMirror = Join-Path $env:XDG_DATA_HOME "wsp/mirrors/github.com/smoke/widgets.git"
    $cdTrace = Join-Path $sandbox "cd-git-trace"
    $oldTrace = $env:GIT_TRACE2_EVENT
    $oldShell = $env:WSP_SHELL
    function CdFixtureGit {
        $output = & git @args 2>&1
        if ($LASTEXITCODE -ne 0) { throw "Git fixture failed: $output" }
        return $output
    }
    try {
        New-Item -ItemType Directory -Force -Path $cdDir, (Split-Path $cdMirror) | Out-Null
        CdFixtureGit init -q --initial-branch=main $cdSource | Out-Null
        CdFixtureGit -C $cdSource commit -q --allow-empty -m initial | Out-Null
        CdFixtureGit clone -q $cdSource $cdClone | Out-Null
        $cdBefore = (CdFixtureGit -C $cdClone rev-parse origin/main | Out-String).Trim()
        CdFixtureGit -C $cdSource commit -q --allow-empty -m newer | Out-Null
        CdFixtureGit clone -q --bare $cdSource $cdMirror | Out-Null
        CdFixtureGit -C $cdMirror update-ref refs/remotes/origin/main HEAD | Out-Null
        $cdNewer = (CdFixtureGit -C $cdMirror rev-parse refs/remotes/origin/main | Out-String).Trim()
        if ($cdBefore -eq $cdNewer) { throw "mirror must be newer than clone" }
        # Git requires an absolute path with forward slashes for Trace2 on Windows.
        $env:GIT_TRACE2_EVENT = $cdTrace.Replace('\', '/')
        CdFixtureGit -C $cdClone rev-parse HEAD | Out-Null
        if (-not (Test-Path $cdTrace) -or (Get-Item $cdTrace).Length -eq 0) {
            throw "Git trace positive control failed"
        }
        @"
name: $cdws
branch: smoke/$cdws
repos:
  github.com/smoke/widgets: null
created: 2026-01-01T00:00:00Z
"@ | Set-Content -Path (Join-Path $cdDir ".wsp.yaml") -Encoding utf8
        $fetchHead = Join-Path $cdClone ".git/FETCH_HEAD"
        [System.IO.File]::WriteAllText($fetchHead, "navigation canary")
        [System.IO.File]::WriteAllText($cdTrace, "")
        $env:WSP_SHELL = '1'
        try {
            $cdOut = (& $Wsp cd $cdws 2>(Join-Path $sandbox "cd.stderr") | Out-String).Trim()
            $cdRc = $LASTEXITCODE
        } finally {
            $env:GIT_TRACE2_EVENT = $oldTrace
            $env:WSP_SHELL = $oldShell
        }
        $cdAfter = (CdFixtureGit -C $cdClone rev-parse origin/main | Out-String).Trim()
        $cdGot = if ($cdOut) { (Resolve-Path $cdOut -ErrorAction SilentlyContinue).Path } else { $null }
        if ($cdRc -eq 0 -and $cdGot -eq (Resolve-Path $cdDir).Path -and
            (Get-Item $cdTrace).Length -eq 0 -and $cdAfter -eq $cdBefore -and
            [System.IO.File]::ReadAllText($fetchHead) -ceq "navigation canary") {
            Ok "cd leaves git untouched"
        } else { Bad "cd invoked git, changed refs/FETCH_HEAD, or returned the wrong path: $cdOut" }
    } catch {
        Bad "cd read-only fixture or check failed: $_"
    } finally {
        $env:GIT_TRACE2_EVENT = $oldTrace
        $env:WSP_SHELL = $oldShell
        Remove-Item -Recurse -Force $cdDir, $cdMirror -ErrorAction SilentlyContinue
    }

    # A clone whose origin was pointed at another repository is recorded under
    # the identity origin now names. Report-only doctor must leave .wsp.yaml
    # alone, and neither run may touch the clone.
    $rbws = "smoke-rebind-$((Get-Date).ToString('HHmmss'))"
    $rbDir = Join-Path $workspaces $rbws
    $rbClone = Join-Path $rbDir 'widgets'
    $rbYaml = Join-Path $rbDir '.wsp.yaml'
    function RebindFixtureGit {
        $output = & git @args 2>&1
        if ($LASTEXITCODE -ne 0) { throw "Git fixture failed: $output" }
        return $output
    }
    try {
        New-Item -ItemType Directory -Force -Path $rbDir | Out-Null
        RebindFixtureGit init -q --initial-branch=main $rbClone | Out-Null
        RebindFixtureGit -C $rbClone commit -q --allow-empty -m initial | Out-Null
        RebindFixtureGit -C $rbClone remote add origin https://github.com/smoke/gadgets.git | Out-Null
        $rbHead = (RebindFixtureGit -C $rbClone rev-parse HEAD | Out-String).Trim()
        @"
name: $rbws
branch: smoke/$rbws
repos:
  github.com/smoke/widgets: null
created: 2026-01-01T00:00:00Z
"@ | Set-Content -Path $rbYaml -Encoding utf8
        # doctor exits non-zero on warnings, so the outcome is read from the files.
        Push-Location $rbDir
        try {
            Wsp doctor | Out-Null
            $rbPlain = [IO.File]::ReadAllText($rbYaml)
            if ($rbPlain.Contains('github.com/smoke/widgets')) {
                Wsp doctor --fix | Out-Null
            }
        } finally { Pop-Location }
        $rbFixed = [IO.File]::ReadAllText($rbYaml)
        $rbOrigin = (RebindFixtureGit -C $rbClone remote get-url origin | Out-String).Trim()
        $rbAfter = (RebindFixtureGit -C $rbClone rev-parse HEAD | Out-String).Trim()
        if (-not $rbPlain.Contains('github.com/smoke/widgets')) {
            Bad "doctor without --fix rewrote .wsp.yaml"
        } elseif ($rbFixed.Contains('github.com/smoke/gadgets: null') -and
            $rbFixed.Contains('github.com/smoke/gadgets: widgets') -and
            -not $rbFixed.Contains('github.com/smoke/widgets') -and
            $rbAfter -eq $rbHead -and
            $rbOrigin -eq 'https://github.com/smoke/gadgets.git') {
            Ok "doctor --fix records the identity a changed origin names"
        } else { Bad "doctor --fix did not re-key the member or touched the clone: $rbFixed" }
    } catch {
        Bad "rebind fixture or check failed: $_"
    } finally {
        Remove-Item -Recurse -Force $rbDir -ErrorAction SilentlyContinue
    }

    # rename moves the directory on disk, which is the half that only a real
    # filesystem can check -- and the half Windows can refuse outright.
    Wsp rename $lws "${lws}-renamed" | Out-Null
    if ((Test-Path (Join-Path $workspaces "${lws}-renamed")) -and
        -not (Test-Path (Join-Path $workspaces $lws))) {
        Ok "rename moved the workspace directory"
    } else { Bad "rename did not move $lws to ${lws}-renamed on disk" }

    if ($ExpectVersion) {
        $w = Wsp whatsnew
        if ($w -notmatch [regex]::Escape($ExpectVersion)) {
            Bad "whatsnew does not mention $ExpectVersion (are the release notes in the build?)"
        } else { Ok "whatsnew shows the expected version" }
    }

    # --- network checks --------------------------------------------------
    # These steps clone real remotes, so they need connectivity.
    if ($Offline) {
        Write-Host ""
        Write-Host "network: skipped (-Offline)"
    } else {
        Write-Host ""
        Write-Host "network"

        $repo1 = "https://github.com/octocat/Hello-World.git"
        $repo2 = "https://github.com/octocat/Spoon-Knife.git"

        Wsp registry add $repo1 | Out-Null
        if ($global:LastRc -ne 0) { Bad "registry add exited $($global:LastRc)" } else { Ok "registry add" }

        $ws = "smoke-$((Get-Date).ToString('HHmmss'))"
        Wsp new $ws github.com/octocat/Hello-World | Out-Null
        if ($global:LastRc -ne 0) { Bad "new exited $($global:LastRc)" } else { Ok "new $ws" }

        $wsDir = Join-Path $workspaces $ws
        if (-not (Test-Path (Join-Path $wsDir "Hello-World"))) { Bad "clone directory missing in $wsDir" }
        else { Ok "repo cloned into the workspace" }

        Push-Location $wsDir
        try {
            Wsp st | Out-Null
            if ($global:LastRc -ne 0) { Bad "st exited $($global:LastRc)" } else { Ok "st" }

            # Add directly from a workspace whose HOME and wsp data directory do
            # not exist. Spoon-Knife stays absent from the host registry, proving
            # that a portable agent clones through origin without host state.
            $isolatedData = Join-Path $sandbox "isolated-data"
            $oldHome = $env:HOME
            $oldUserProfile = $env:USERPROFILE
            $oldIsolatedXdg = $env:XDG_DATA_HOME
            $oldIsolatedGitConfig = $env:GIT_CONFIG_GLOBAL
            try {
                $env:HOME = Join-Path $sandbox "isolated-home"
                $env:USERPROFILE = $env:HOME
                $env:XDG_DATA_HOME = $isolatedData
                Remove-Item Env:\GIT_CONFIG_GLOBAL -ErrorAction SilentlyContinue
                Wsp repo add https://github.com/octocat/Spoon-Knife.git | Out-Null
                $isolatedRc = $global:LastRc
            } finally {
                if ($null -eq $oldHome) { Remove-Item Env:\HOME -ErrorAction SilentlyContinue } else { $env:HOME = $oldHome }
                if ($null -eq $oldUserProfile) { Remove-Item Env:\USERPROFILE -ErrorAction SilentlyContinue } else { $env:USERPROFILE = $oldUserProfile }
                $env:XDG_DATA_HOME = $oldIsolatedXdg
                if ($null -eq $oldIsolatedGitConfig) { Remove-Item Env:\GIT_CONFIG_GLOBAL -ErrorAction SilentlyContinue } else { $env:GIT_CONFIG_GLOBAL = $oldIsolatedGitConfig }
            }
            if ($isolatedRc -ne 0) { Bad "isolated repo add exited $isolatedRc" }
            elseif (-not (Test-Path (Join-Path $wsDir "Spoon-Knife"))) { Bad "isolated repo add did not clone Spoon-Knife" }
            elseif (Test-Path $isolatedData) { Bad "isolated repo add created global state" }
            else { Ok "repo add works from an isolated workspace" }

            # A host retry sees durable workspace membership before registry
            # registration, mirror creation, or any clone mutation.
            $spoonOrigin = (& git -C (Join-Path $wsDir "Spoon-Knife") remote get-url origin).Trim()
            $retry = Wsp repo add https://github.com/octocat/Spoon-Knife.git
            $retryRc = $global:LastRc
            $registered = (Wsp registry ls) -match [regex]::Escape("Spoon-Knife")
            $originChanged = ((& git -C (Join-Path $wsDir "Spoon-Knife") remote get-url origin).Trim() -ne $spoonOrigin)
            $mirrorCreated = @(Get-ChildItem -Path (Join-Path $env:XDG_DATA_HOME "wsp/mirrors") -Directory -Recurse -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -eq "Spoon-Knife.git" }).Count -gt 0
            if (($retryRc -ne 0) -or (($retry -join "`n") -notmatch "(?i)already") -or $registered -or $originChanged -or $mirrorCreated) {
                Bad "host retry registered or failed to recognize isolated repo: $($retry -join '|')"
            } else { Ok "host retry keeps isolated repo workspace-local" }

            $d2 = (Wsp doctor) -notmatch '✓'
            if ($global:LastRc -ne 0) {
                Bad "doctor after isolated add: $($d2 -join '|')"
            } else { Ok "doctor accepts an unregistered workspace repo" }

            # One unpushed commit is the fixture for the rest of this section:
            # diff bases on the merge-base with upstream, log lists what is
            # unpushed, and rm must refuse to throw it away. Needs a real clone
            # with a real upstream, which is why it lives here and not in the
            # offline half.
            $repoDir = Join-Path $wsDir "Hello-World"
            Set-Content -Path (Join-Path $repoDir "smoke.txt") -Value "smoke"
            & git -C $repoDir add smoke.txt 2>&1 | Out-Null
            $addRc = $LASTEXITCODE
            & git -C $repoDir commit --no-verify -m "smoke fixture commit" 2>&1 | Out-Null
            if ($addRc -ne 0 -or $LASTEXITCODE -ne 0) {
                Bad "fixture commit failed; the checks below will fail for the wrong reason"
            } else { Ok "fixture commit" }

            if ((Wsp diff $ws) -notmatch [regex]::Escape("smoke.txt")) {
                Bad "diff does not mention smoke.txt"
            } else { Ok "diff shows the change" }

            if ((Wsp log $ws) -notmatch [regex]::Escape("smoke fixture commit")) {
                Bad "log does not mention the commit that is ahead of upstream"
            } else { Ok "log shows the unpushed commit" }

            # Proves the command ran inside each clone, not just that exec
            # exited 0. '--' is quoted so PowerShell passes it along instead of
            # eating it as its own end-of-parameters marker.
            if ((Wsp exec $ws '--' git rev-parse --abbrev-ref HEAD) -notmatch [regex]::Escape("smoke/$ws")) {
                Bad "exec did not report the workspace branch from the clones"
            } else { Ok "exec runs git in each clone" }

            # Rewind a branch behind upstream so sync has something to do. A
            # branch that is ahead takes sync's no-op path and reports "already
            # up to date" without moving anything, so asserting that string
            # proves only that the fetch did not fail. Rewind Spoon-Knife, not
            # Hello-World: the latter carries the commit the rm check needs.
            & git -C (Join-Path $wsDir "Spoon-Knife") reset --hard HEAD~1 2>&1 | Out-Null
            $sy = (Wsp sync $ws) -join "`n"
            # "fast-forwarded", not "rebase": the latter is the ACTION column,
            # printed whether or not anything moved.
            if (($sy -notmatch "fast-forwarded") -or ($sy -match "fetch failed")) {
                Bad "sync did not move a behind branch: $sy"
            } else { Ok "sync brings a behind branch up to upstream" }
        } finally { Pop-Location }

        # An unmerged branch must block a plain rm. That guard is the difference
        # between a recoverable mistake and a lost afternoon, and --force is the
        # documented way past it. Assert the reason, not just the exit status:
        # any unrelated failure of rm would satisfy "did not succeed".
        $rmOut = (Wsp rm $ws --yes) -join "`n"
        if ($global:LastRc -eq 0) {
            Bad "rm removed $ws despite unsaved work; --force should be required"
        } elseif ($rmOut -match [regex]::Escape("unsaved work")) {
            Ok "rm refuses a workspace with unsaved work"
        } else { Bad "rm failed but not because of unsaved work: $rmOut" }

        Wsp rm $ws --force | Out-Null
        if ($global:LastRc -ne 0) { Bad "rm --force exited $($global:LastRc)" } else { Ok "rm --force $ws" }
    }
} catch {
    # Without this, a *terminating* error -- a cmdlet refusing an empty
    # argument, a Push-Location into a directory a failed clone never made --
    # unwinds straight past every remaining check to `finally`, and the script
    # then prints "all checks passed" and exits 0. This gate blocks release
    # tags, so silence is the one failure it must not have.
    Bad "unexpected error: $($_.Exception.Message) at $($_.InvocationInfo.PositionMessage)"
} finally {
    # --- cleanup ---------------------------------------------------------
    Pop-Location -ErrorAction SilentlyContinue
    if ($null -eq $oldXdg) { Remove-Item Env:\XDG_DATA_HOME -ErrorAction SilentlyContinue }
    else { $env:XDG_DATA_HOME = $oldXdg }
    if ($null -eq $oldGitConfigGlobal) { Remove-Item Env:\GIT_CONFIG_GLOBAL -ErrorAction SilentlyContinue }
    else { $env:GIT_CONFIG_GLOBAL = $oldGitConfigGlobal }
    if ($null -eq $oldGitConfigNoSystem) { Remove-Item Env:\GIT_CONFIG_NOSYSTEM -ErrorAction SilentlyContinue }
    else { $env:GIT_CONFIG_NOSYSTEM = $oldGitConfigNoSystem }
    Remove-Item -Recurse -Force $sandbox -ErrorAction SilentlyContinue
}

Write-Host ""
if ($failures.Count -gt 0) {
    Write-Host "$($failures.Count) check(s) failed" -ForegroundColor Red
    exit 1
}
Write-Host "all checks passed"
exit 0
