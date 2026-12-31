use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::Paths;

/// Detect a cross-device rename failure.
///
/// Uses `ErrorKind::CrossesDevices` (stabilized Rust 1.82 / edition 2024) for
/// portability across macOS, Linux, and Windows. The old `raw_os_error() == 18`
/// approach was macOS/Linux-only; Windows uses a different errno for the same
/// condition.
fn is_cross_device(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::CrossesDevices
}

const GC_META_FILE: &str = ".wsp-gc.yaml";
pub const DEFAULT_RETENTION_DAYS: u32 = 7;
const GC_COOLDOWN_SECS: u64 = 3600; // 1 hour between auto-gc runs

/// A removed workspace: the metadata stored inside its gc directory, plus what
/// can only be known by reading that directory.
///
/// The last two fields are deliberately not persisted. `gc_path` *is* the
/// location of the file this was read from, and `repos` lives in the
/// workspace's own `.wsp.yaml`; writing either into `.wsp-gc.yaml` would be a
/// second copy of the truth that could disagree with the first. [`list`] fills
/// them in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcEntry {
    pub name: String,
    pub branch: String,
    pub trashed_at: DateTime<Utc>,
    pub original_path: String,
    /// Where the files sit now. `original_path` is where a restore puts them
    /// back.
    #[serde(skip)]
    pub gc_path: String,
    /// Repos in the removed workspace. Reading them is what produces a count
    /// anyway, and it is the detail `wsp recover show` existed to provide
    /// before `wsp ls --removed` absorbed it.
    #[serde(skip)]
    pub repos: Vec<String>,
    /// Disk usage, measured once when the workspace was removed.
    ///
    /// Persisted, unlike the two above, because nothing writes to a gc'd
    /// workspace after it lands here: the number cannot go stale, so listing it
    /// costs a metadata read instead of a walk over every file.
    ///
    /// `None` means nobody recorded it, which a reader answers by measuring.
    /// Distinct from `Some(0)`, which means the workspace really was empty.
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

/// Copy `src` to `dest` recursively, then delete `src`.
///
/// This is the cross-filesystem fallback used by `move_dir`. Extracted as
/// `pub(crate)` so it can be tested independently of the EXDEV trigger.
///
/// If the copy fails, any partial `dest` is cleaned up before the error
/// propagates. If the copy succeeds but deleting `src` fails, `dest` is left
/// intact and the error is returned.
pub(crate) fn copy_then_delete(src: &Path, dest: &Path) -> Result<()> {
    let progress = crate::progress::Progress::start(format!("Copying {}", src.display()));
    copy_dir_with_progress(src, dest, &progress).inspect_err(|_| {
        // Clean up partial copy before propagating the error
        let _ = fs::remove_dir_all(dest);
    })?;
    progress.update(format!("Deleting copied source {}", src.display()));
    fs::remove_dir_all(src).map_err(Into::into)
}

fn copy_dir_with_progress(
    src: &Path,
    dest: &Path,
    progress: &crate::progress::Progress,
) -> Result<()> {
    copy_dir_recursive(src, dest, &mut 0, &mut 0, &mut |files, bytes| {
        progress.update(format!(
            "Copying {}: {files} files, {bytes} bytes",
            src.display()
        ));
    })
}

/// Move a directory, falling back to recursive copy + delete if rename
/// fails with EXDEV (cross-filesystem). An incomplete copy is cleaned up
/// on failure so the gc area doesn't accumulate garbage.
fn move_dir(src: &Path, dest: &Path) -> Result<()> {
    let _progress = crate::progress::Progress::start(format!("Moving {}", src.display()));
    match fs::rename(src, dest) {
        Ok(()) => Ok(()),
        Err(e) if is_cross_device(&e) => copy_then_delete(src, dest),
        Err(e) => Err(e.into()),
    }
}

fn copy_dir_recursive(
    src: &Path,
    dest: &Path,
    files: &mut u64,
    bytes: &mut u64,
    update: &mut impl FnMut(u64, u64),
) -> Result<()> {
    fs::create_dir_all(dest)?;
    for item in fs::read_dir(src)? {
        let item = item?;
        let ft = item.file_type()?;
        let src_path = item.path();
        let dest_path = dest.join(item.file_name());
        if ft.is_symlink() {
            let target = fs::read_link(&src_path)?;
            let res: std::io::Result<()> = {
                #[cfg(unix)]
                {
                    std::os::unix::fs::symlink(&target, &dest_path)
                }
                #[cfg(windows)]
                {
                    // Windows needs the file/dir variant chosen up front. Stat
                    // src_path (follows the link at its actual location, not
                    // &target which may resolve wrongly against the CWD).
                    if std::fs::metadata(&src_path)
                        .map(|m| m.is_dir())
                        .unwrap_or(false)
                    {
                        std::os::windows::fs::symlink_dir(&target, &dest_path)
                    } else {
                        std::os::windows::fs::symlink_file(&target, &dest_path)
                    }
                }
            };
            if let Err(e) = res {
                // Windows without Developer Mode can't create symlinks; skip this
                // entry rather than aborting the whole GC copy.
                if !crate::symlink::is_dev_mode_error(&e) {
                    return Err(e.into());
                }
            }
        } else if ft.is_dir() {
            copy_dir_recursive(&src_path, &dest_path, files, bytes, update)?;
        } else {
            *bytes += fs::copy(&src_path, &dest_path)?;
            *files += 1;
            update(*files, *bytes);
        }
    }
    Ok(())
}

/// Load gc metadata from a workspace directory, if present.
/// Returns `Some(GcEntry)` when the workspace has been garbage-collected.
pub fn load_entry(ws_dir: &Path) -> Option<GcEntry> {
    let meta_path = ws_dir.join(GC_META_FILE);
    let data = crate::util::read_yaml_file(&meta_path).ok()?;
    serde_yaml_ng::from_str(&data).ok()
}

/// Reconstruct GC metadata from the workspace metadata and GC directory name.
///
/// These sources are written before and during removal, respectively. Refuse
/// to guess when either is invalid or when their workspace names disagree.
pub fn reconstruct_entry(paths: &Paths, gc_path: &Path) -> Result<GcEntry> {
    let dir_name = gc_path
        .file_name()
        .and_then(|name| name.to_str())
        .context("gc entry path has no UTF-8 directory name")?;
    let (name, timestamp) = dir_name
        .rsplit_once("__")
        .context("gc directory name has no removal timestamp")?;
    let trashed_at = NaiveDateTime::parse_from_str(timestamp, "%Y%m%dT%H%M%S%.3f")
        .context("gc directory name has an invalid removal timestamp")?
        .and_utc();
    let metadata = crate::workspace::load_metadata(gc_path)
        .context("workspace metadata is missing or invalid")?;
    if metadata.name != name {
        bail!(
            "workspace metadata names {:?}, but the gc directory names {:?}",
            metadata.name,
            name
        );
    }

    Ok(GcEntry {
        name: metadata.name.clone(),
        branch: metadata.branch,
        trashed_at,
        original_path: crate::workspace::dir(&paths.workspaces_dir, &metadata.name)
            .display()
            .to_string(),
        gc_path: gc_path.display().to_string(),
        repos: read_repo_identities(gc_path),
        size_bytes: Some(crate::dir_size(gc_path)),
    })
}

/// Atomically replace missing or invalid metadata for a reconstructable entry.
pub fn repair_entry(gc_path: &Path, entry: &GcEntry) -> Result<()> {
    let data = serde_yaml_ng::to_string(&entry)?;
    let mut tmp = tempfile::NamedTempFile::new_in(gc_path)
        .context("creating temp file for atomic gc metadata repair")?;
    tmp.write_all(data.as_bytes())
        .context("writing repaired gc metadata")?;
    tmp.persist(gc_path.join(GC_META_FILE))
        .context("installing repaired gc metadata")?;
    Ok(())
}

/// Restore metadata if a failed purge removed it before stopping.
#[cfg(any(test, not(unix)))]
fn restore_entry_metadata_after_failed_purge(gc_path: &Path, entry: &GcEntry) -> Result<bool> {
    if !gc_path.is_dir() || load_entry(gc_path).is_some() {
        return Ok(false);
    }

    repair_entry(gc_path, entry).with_context(|| {
        format!(
            "restoring gc metadata for the partial entry at {}",
            gc_path.display()
        )
    })?;
    Ok(true)
}

/// Check the permissions needed to unlink expired entry directories without
/// allocating temporary files on a potentially full filesystem.
#[cfg(unix)]
fn check_gc_parent_permissions(
    gc_dir: &Path,
    entries: &[(std::path::PathBuf, GcEntry, fs::Metadata)],
) -> Result<()> {
    let paths = entries
        .iter()
        .map(|(path, _, _)| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    rustix::fs::accessat(
        rustix::fs::CWD,
        gc_dir,
        rustix::fs::Access::WRITE_OK | rustix::fs::Access::EXEC_OK,
        rustix::fs::AtFlags::EACCESS,
    )
    .with_context(|| {
        format!(
            "checking removal permissions for expired gc entries [{paths}] in {}",
            gc_dir.display()
        )
    })
}

/// Remove an expired entry through directory handles so read-only directories
/// can be made writable without changing symlink targets.
#[cfg(unix)]
fn remove_expired_entry(path: &Path, selected: &fs::Metadata, gc_entry: &GcEntry) -> Result<()> {
    use rustix::fs::{AtFlags, CWD, Mode, OFlags, fstat, openat, statat, unlinkat};
    use std::os::unix::fs::MetadataExt;

    let parent_path = path.parent().context("gc entry has no parent")?;
    let name = path.file_name().context("gc entry has no name")?;
    let parent = openat(
        CWD,
        parent_path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let entry = openat(
        &parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let expected = directory_identity(fstat(&entry)?);
    if expected != (selected.dev(), selected.ino()) {
        bail!("gc entry changed since selection; retained replacement");
    }
    if expected.0 != directory_identity(fstat(&parent)?).0 {
        bail!("gc entry crosses a filesystem boundary; retained entry");
    }
    let progress =
        crate::progress::Progress::start(format!("Deleting removed workspace {}", gc_entry.name));
    let mut removed = 0;
    remove_expired_contents(
        &entry,
        true,
        expected.0,
        &mut removed,
        &progress.reporter(),
        &gc_entry.name,
    )
    .context("the remaining workspace contents may be incomplete")?;
    if directory_identity(statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW)?) != expected {
        bail!("gc entry changed during purge; retained replacement");
    }
    unlinkat(&entry, GC_META_FILE, AtFlags::empty())?;
    if let Err(error) = unlinkat(&parent, name, AtFlags::REMOVEDIR) {
        return Err(restore_gc_metadata_in_open_entry(
            &entry,
            gc_entry,
            error.into(),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn restore_gc_metadata_in_open_entry(
    dir: &std::os::fd::OwnedFd,
    gc_entry: &GcEntry,
    error: anyhow::Error,
) -> anyhow::Error {
    match write_gc_metadata_in_open_entry(dir, gc_entry) {
        Ok(()) => error.context("restored gc metadata; the remaining workspace contents may be incomplete"),
        Err(repair_error) => error.context(format!(
            "failed to restore gc metadata ({repair_error:#}); the remaining workspace contents may be incomplete"
        )),
    }
}

#[cfg(unix)]
fn write_gc_metadata_in_open_entry(dir: &std::os::fd::OwnedFd, entry: &GcEntry) -> Result<()> {
    use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat, unlinkat};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let data = serde_yaml_ng::to_string(entry)?;
    let name = format!(
        ".wsp-gc.yaml.tmp.{}.{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    );
    let tmp = openat(
        dir,
        name.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?;
    let mut file = fs::File::from(tmp);
    let result = file
        .write_all(data.as_bytes())
        .and_then(|_| file.sync_all());
    drop(file);
    if let Err(error) = result {
        let _ = unlinkat(dir, name.as_str(), AtFlags::empty());
        return Err(error.into());
    }
    if let Err(error) = renameat(dir, name.as_str(), dir, GC_META_FILE) {
        let _ = unlinkat(dir, name.as_str(), AtFlags::empty());
        return Err(error.into());
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn directory_identity(stat: rustix::fs::Stat) -> (u64, u64) {
    (stat.st_dev, stat.st_ino)
}

#[cfg(target_os = "macos")]
fn directory_identity(stat: rustix::fs::Stat) -> (u64, u64) {
    (stat.st_dev as u64, stat.st_ino)
}

#[cfg(unix)]
fn remove_expired_contents(
    dir: &std::os::fd::OwnedFd,
    keep_gc_metadata: bool,
    expected_device: u64,
    removed: &mut u64,
    reporter: &crate::progress::Reporter,
    workspace_name: &str,
) -> Result<()> {
    use rustix::fs::{
        Access, AtFlags, Dir, Mode, OFlags, accessat, fchmod, fstat, openat, statat, unlinkat,
    };
    use rustix::io::Errno;

    let stat = fstat(dir)?;
    let mode = Mode::from_bits_retain(stat.st_mode as _);
    if directory_identity(stat).0 != expected_device {
        bail!("gc directory crosses a filesystem boundary; retained directory");
    }
    match accessat(
        dir,
        ".",
        Access::READ_OK | Access::WRITE_OK | Access::EXEC_OK,
        AtFlags::EACCESS,
    ) {
        Ok(()) => {}
        Err(Errno::ACCESS) => fchmod(dir, mode | Mode::RUSR | Mode::WUSR | Mode::XUSR)?,
        Err(error) => return Err(error.into()),
    }

    let mut entries = Dir::read_from(dir)?;
    while let Some(entry) = entries.next() {
        let entry = entry?;
        let name = entry.file_name().to_owned();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        if keep_gc_metadata && name.to_bytes() == GC_META_FILE.as_bytes() {
            continue;
        }
        let child = {
            let parent = entries.fd()?;
            openat(
                parent,
                &name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
        };
        match child {
            Ok(child) => {
                let expected = directory_identity(fstat(&child)?);
                remove_expired_contents(
                    &child,
                    false,
                    expected_device,
                    removed,
                    reporter,
                    workspace_name,
                )?;
                let parent = entries.fd()?;
                if directory_identity(statat(parent, &name, AtFlags::SYMLINK_NOFOLLOW)?) != expected
                {
                    bail!("gc directory entry changed during purge; retained replacement");
                }
                unlinkat(parent, &name, AtFlags::REMOVEDIR)?;
            }
            Err(error) if error == Errno::NOTDIR || error == Errno::LOOP => {
                unlinkat(entries.fd()?, &name, AtFlags::empty())?;
                *removed += 1;
                if (*removed).is_multiple_of(128) {
                    reporter.update(format!(
                        "Deleting removed workspace {workspace_name}: {} files",
                        *removed
                    ));
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn remove_expired_entry(path: &Path, _selected: &fs::Metadata, _gc_entry: &GcEntry) -> Result<()> {
    let _progress =
        crate::progress::Progress::start(format!("Deleting removed workspace {}", path.display()));
    fs::remove_dir_all(path).map_err(Into::into)
}

/// Check whether a workspace directory is gc'd and handle accordingly.
///
/// - `read_only = true`: returns `Ok(Some(warning))` — caller should display the warning
/// - `read_only = false`: returns an error (blocks mutating commands)
/// - No gc entry: returns `Ok(None)`
pub fn check_workspace(ws_dir: &Path, read_only: bool) -> Result<Option<String>> {
    if let Some(entry) = load_entry(ws_dir) {
        let date = entry.trashed_at.format("%Y-%m-%d %H:%M UTC");
        if read_only {
            Ok(Some(gc_workspace_warning(&entry.name, &date.to_string())))
        } else {
            anyhow::bail!(
                "this workspace was removed on {}. Use `wsp recover {}` to restore it.",
                date,
                entry.name
            );
        }
    } else {
        Ok(None)
    }
}

/// Build a prominent multi-line banner warning the user that the current
/// workspace has been moved to the GC area. Returns the warning as a plain
/// string; the caller is responsible for any ANSI styling.
pub fn gc_workspace_warning(name: &str, date: &str) -> String {
    // Inner width (between the ║ chars). Long enough for all fixed content plus
    // a workspace name up to ~30 chars before wrapping looks odd.
    const W: usize = 58;

    // Pad `content` with trailing spaces to fill the inner width, then wrap in ║…║.
    let row = |content: &str| -> String {
        let inner = format!(" {content}");
        let pad = W.saturating_sub(inner.chars().count());
        format!("║{}{}║", inner, " ".repeat(pad))
    };

    let mut lines = Vec::new();
    lines.push("╔══════════════════════════════════════════════════════════╗".to_string());
    lines.push(row(""));
    lines.push(row("  ⚠  WORKSPACE REMOVED"));
    lines.push(row(""));
    lines.push("╠══════════════════════════════════════════════════════════╣".to_string());
    lines.push(row(&format!("  Removed:  {date}")));
    lines.push(row(&format!("  Recover:  wsp recover {name}")));
    lines.push("╚══════════════════════════════════════════════════════════╝".to_string());
    lines.push(String::new());
    lines.join("\n")
}

/// Move a workspace directory to the gc area for deferred deletion.
///
/// Writes metadata inside the workspace dir first, then moves the whole
/// directory. Uses rename when possible, falls back to copy+delete for
/// cross-filesystem moves.
///
/// **Always use this function (not hand-written YAML) to create gc entries.**
/// `GcEntry` has no `#[serde(default)]` fields — missing fields cause silent
/// deserialization failure, so `check_workspace` returns `None` with no error.
pub fn move_to_gc(paths: &Paths, name: &str, branch: &str) -> Result<GcEntry> {
    let _progress =
        crate::progress::Progress::start(format!("Preserving removed workspace {name}"));
    // Returns the entry so callers can report the removal deadline from the
    // timestamp that was actually written, rather than calling `now()` again
    // and getting a different answer either side of local midnight.
    let ws_dir = crate::workspace::dir(&paths.workspaces_dir, name);
    // Capture once so the directory name and GcEntry.trashed_at are identical.
    let now = Utc::now();
    let timestamp = now.format("%Y%m%dT%H%M%S%.3f").to_string();
    let gc_name = format!("{}__{}", name, timestamp);
    let dest = paths.gc_dir.join(&gc_name);

    fs::create_dir_all(&paths.gc_dir)?;

    let mut entry = GcEntry {
        name: name.to_string(),
        branch: branch.to_string(),
        trashed_at: now,
        original_path: ws_dir.display().to_string(),
        gc_path: dest.display().to_string(),
        repos: read_repo_identities(&ws_dir),
        // Measured here, while the tree is still in one place and we are already
        // about to move every file in it, so the walk is marginal against the
        // removal itself. Doing it later would mean walking on every listing.
        size_bytes: Some(crate::dir_size(&ws_dir)),
    };
    let yaml = serde_yaml_ng::to_string(&entry)?;
    fs::write(ws_dir.join(GC_META_FILE), yaml)?;

    move_dir(&ws_dir, &dest)?;
    entry.gc_path = dest.display().to_string();
    Ok(entry)
}

/// Every recoverable workspace, with its repos and gc location.
///
/// Sorted by name, matching `wsp ls`: one command with one flag should not
/// change its default order depending on the flag. A name can appear more than
/// once (removed, recreated, removed again), so ties break by removal time,
/// newest first -- putting the entry `restore` would actually pick at the top
/// of its group.
///
/// Callers wanting "what expires next" must ask for it (`min_by_key`) rather
/// than read the first element. There is deliberately only one listing
/// function: a leaner variant that skipped the per-entry `.wsp.yaml` read
/// existed alongside this one and sorted the opposite way, so "the first entry"
/// meant different things depending on which a caller reached for. The saving
/// was a handful of small local reads.
pub fn list(gc_dir: &Path) -> Result<Vec<GcEntry>> {
    if !gc_dir.exists() {
        return Ok(vec![]);
    }

    let mut entries = Vec::new();
    for item in fs::read_dir(gc_dir)? {
        let item = item?;
        let path = item.path();
        if !path.is_dir() {
            continue;
        }
        if let Some(entry) = read_entry(&path) {
            entries.push(entry);
        }
    }

    entries.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| b.trashed_at.cmp(&a.trashed_at))
    });
    Ok(entries)
}

/// Read one gc'd workspace's metadata, filling in what only its location knows.
///
/// `None` if the directory has no readable `.wsp-gc.yaml` -- something else's
/// directory, or a half-written one.
fn read_entry(dir: &Path) -> Option<GcEntry> {
    let data = crate::util::read_yaml_file(&dir.join(GC_META_FILE)).ok()?;
    let mut entry = serde_yaml_ng::from_str::<GcEntry>(&data).ok()?;
    entry.gc_path = dir.display().to_string();
    entry.repos = read_repo_identities(dir);
    // `size_bytes` is deliberately not recomputed: it was measured at removal
    // and a gc'd workspace does not change.
    Some(entry)
}

/// When a workspace removed at `trashed_at` expires, or `None` if it never
/// will because retention is disabled or reaches past the last representable
/// date.
///
/// The one place the deadline is computed. Formatting it is
/// `wsp::output::format_expiry`.
pub fn expires_at(trashed_at: &DateTime<Utc>, retention_days: u32) -> Option<DateTime<Utc>> {
    if retention_days == 0 {
        return None;
    }
    trashed_at.checked_add_signed(chrono::Duration::days(retention_days as i64))
}

/// Entries removed before this instant are past `retention_days`.
///
/// Saturates at the earliest representable date, so a window longer than
/// history expires nothing.
pub fn expiry_cutoff(retention_days: u32) -> DateTime<Utc> {
    Utc::now()
        .checked_sub_signed(chrono::Duration::days(retention_days as i64))
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
}

/// The retention window in effect for `paths`, in days; 0 means never expire.
pub fn retention_days(paths: &Paths) -> u32 {
    crate::config::Config::load_from(&paths.config_path)
        .unwrap_or_default()
        .retention_days()
}

/// Read repo identities from a gc'd workspace's .wsp.yaml.
fn read_repo_identities(ws_dir: &Path) -> Vec<String> {
    let meta_path = ws_dir.join(".wsp.yaml");
    let data = match crate::util::read_yaml_file(&meta_path) {
        Ok(d) => d,
        Err(_) => return vec![],
    };
    match serde_yaml_ng::from_str::<crate::workspace::Metadata>(&data) {
        Ok(meta) => meta.repos.keys().cloned().collect(),
        Err(_) => vec![],
    }
}

/// Restore a workspace from the gc area back to the workspaces directory.
pub fn restore(paths: &Paths, name: &str) -> Result<()> {
    let _progress = crate::progress::Progress::start(format!("Restoring workspace {name}"));
    let entries = find_entries(&paths.gc_dir, name)?;
    if entries.is_empty() {
        anyhow::bail!("no recoverable workspace named {:?}", name);
    }

    // Use the most recent entry
    let (gc_name, entry) = &entries[0];

    // Validate the deserialized name to prevent path traversal from tampered metadata
    crate::workspace::validate_name(&entry.name)?;

    let dest = crate::workspace::dir(&paths.workspaces_dir, &entry.name);
    clear_restore_target(&dest, &entry.name)?;

    let src = paths.gc_dir.join(gc_name);
    match fs::rename(&src, &dest) {
        Ok(()) => {}
        Err(e) if is_cross_device(&e) => restore_by_copy(&src, &dest)?,
        Err(e) => return Err(e.into()),
    }

    // Clean up gc metadata from the restored workspace
    let _ = fs::remove_file(dest.join(GC_META_FILE));

    Ok(())
}

/// Make sure nothing is at `dest`, removing it only if it is an empty directory.
///
/// A directory without `.wsp.yaml` may be what an interrupted `wsp new` left
/// behind, or it may be the user's own files. Nothing on disk tells the two
/// apart, so any contents mean refusing.
fn clear_restore_target(dest: &Path, name: &str) -> Result<()> {
    if dest.join(crate::workspace::METADATA_FILE).exists() {
        bail!(
            "workspace {:?} already exists; remove or rename it first",
            name
        );
    }

    let occupied = match fs::symlink_metadata(dest) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => bail!("checking {}: {e}", dest.display()),
        // `remove_dir` on a directory symlink deletes the link on Windows.
        Ok(meta) if !meta.is_dir() => true,
        Ok(_) => match fs::remove_dir(dest) {
            Ok(()) => false,
            Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty => true,
            Err(e) => bail!("removing empty directory {}: {e}", dest.display()),
        },
    };
    if occupied {
        bail!(
            "{} already exists and is not an empty directory; \
             move or rename it, then run `wsp recover {}` again",
            dest.display(),
            name
        );
    }
    Ok(())
}

/// Restore across filesystems, publishing `dest` only once it is complete.
///
/// Copying straight to `dest` would leave an interrupted restore looking like
/// the user's own directory, which blocks the retry. The copy is one level down
/// in the staging directory so that `.wsp.yaml` never sits where
/// `workspace::list_all` would take the staging directory for a workspace.
fn restore_by_copy(src: &Path, dest: &Path) -> Result<()> {
    let progress = crate::progress::Progress::start(format!("Copying {}", src.display()));
    let parent = dest.parent().context("workspace path has no parent")?;
    let staging = tempfile::Builder::new()
        .prefix(".wsp-recover-")
        .tempdir_in(parent)?;
    let staged = staging.path().join("workspace");
    copy_dir_with_progress(src, &staged, &progress)?;
    // Gone before publishing, so that a kill while `src` is being deleted leaves
    // a workspace every command accepts, not one still marked as removed.
    let _ = fs::remove_file(staged.join(GC_META_FILE));
    fs::rename(&staged, dest)?;
    progress.update(format!("Deleting copied source {}", src.display()));
    fs::remove_dir_all(src).map_err(Into::into)
}

/// Purge gc entries older than the retention period.
/// A `retention_days` of 0 means "never purge" — all entries are kept indefinitely.
/// Permanently delete gc entries past the retention window.
///
/// Returns the names removed rather than a count, so callers can say *what*
/// they deleted. A purge that reports only a number cannot be audited by the
/// person whose work it deleted.
pub fn purge(gc_dir: &Path, retention_days: u32) -> Result<Vec<String>> {
    let _progress = crate::progress::Progress::start("Finding expired removed workspaces");
    if retention_days == 0 || !gc_dir.exists() {
        return Ok(Vec::new());
    }

    let cutoff = expiry_cutoff(retention_days);
    let mut removed = Vec::new();
    let mut expired = Vec::new();

    for item in fs::read_dir(gc_dir)? {
        let item = item?;
        let path = item.path();
        let selected = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if !selected.is_dir() {
            continue;
        }

        let meta_path = path.join(GC_META_FILE);
        let data = match crate::util::read_yaml_file(&meta_path) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let entry = match serde_yaml_ng::from_str::<GcEntry>(&data) {
            Ok(e) => e,
            Err(_) => continue,
        };

        if entry.trashed_at < cutoff {
            expired.push((path, entry, selected));
        }
    }

    let total = expired.len();
    #[cfg(unix)]
    if total > 0 {
        // remove_dir_all can delete an entry's contents before failing to
        // remove the entry directory from gc_dir. Check the parent's unlink
        // permissions before touching recoverable workspace data. This does
        // not allocate space, so GC can still run when the disk is full.
        check_gc_parent_permissions(gc_dir, &expired)?;
    }

    let mut failures = Vec::new();
    for (index, (path, entry, selected)) in expired.into_iter().enumerate() {
        let _entry_progress = crate::progress::Progress::start(format!(
            "Purging removed workspace {} ({}/{})",
            entry.name,
            index + 1,
            total
        ));
        // Best-effort: continue purging others if one fails.
        if let Err(e) = remove_expired_entry(&path, &selected, &entry) {
            let path_context = format!("removing gc entry at {}", path.display());
            let failure = e.context(path_context);
            #[cfg(not(unix))]
            let failure = match restore_entry_metadata_after_failed_purge(&path, &entry) {
                Ok(true) => failure.context(
                    "restored gc metadata; the remaining workspace contents may be incomplete",
                ),
                Ok(false) => failure,
                Err(repair_error) => {
                    failure.context(format!("could not restore gc metadata: {repair_error:#}"))
                }
            };
            crate::progress::eprintln!(
                "  warning: gc purge failed for {} at {}: {failure:#}",
                entry.name,
                path.display()
            );
            failures.push(format!("{}: {failure:#}", path.display()));
        } else {
            removed.push(entry.name.clone());
        }
    }

    if !failures.is_empty() {
        anyhow::bail!(
            "purged [{}]; failed to purge {} of {total} expired gc entries: {}",
            removed.join(", "),
            failures.len(),
            failures.join("; ")
        );
    }

    Ok(removed)
}

/// Run gc if enough time has passed since the last run.
/// Called opportunistically from hot paths (new, rm, sync, ls).
pub fn maybe_run(paths: &Paths, retention_days: u32) {
    let marker = paths.gc_dir.join(".gc-last");

    // Skip if gc dir doesn't exist (nothing to gc)
    if !paths.gc_dir.exists() {
        return;
    }

    // Skip if we ran recently
    if let Ok(meta) = fs::metadata(&marker)
        && let Ok(modified) = meta.modified()
        && modified.elapsed().unwrap_or(Duration::ZERO) < Duration::from_secs(GC_COOLDOWN_SECS)
    {
        return;
    }

    if retention_days == 0 {
        return; // never purge
    }
    // Say what was deleted. git is not silent about auto-gc either, and unlike
    // git's — which mostly repacks — every byte this does is destructive, so
    // silence would leave no record that recoverable work is gone.
    match purge(&paths.gc_dir, retention_days) {
        Ok(removed) if !removed.is_empty() => {
            crate::progress::eprintln!(
                "gc: purged {} expired workspace{} ({})",
                removed.len(),
                if removed.len() == 1 { "" } else { "s" },
                removed.join(", ")
            );
        }
        Ok(_) => {}
        Err(e) => crate::progress::eprintln!("  warning: gc failed: {e:#}"),
    }

    // Touch the marker file
    let _ = fs::write(&marker, "");
}

/// Find gc entries matching a workspace name, most recent first.
fn find_entries(gc_dir: &Path, name: &str) -> Result<Vec<(String, GcEntry)>> {
    if !gc_dir.exists() {
        return Ok(vec![]);
    }

    let mut matches = Vec::new();
    for item in fs::read_dir(gc_dir)? {
        let item = item?;
        let path = item.path();
        if !path.is_dir() {
            continue;
        }

        let meta_path = path.join(GC_META_FILE);
        let data = match crate::util::read_yaml_file(&meta_path) {
            Ok(d) => d,
            Err(_) => continue,
        };
        if let Ok(entry) = serde_yaml_ng::from_str::<GcEntry>(&data)
            && entry.name == name
        {
            let gc_name = path.file_name().unwrap().to_string_lossy().to_string();
            matches.push((gc_name, entry));
        }
    }

    matches.sort_by_key(|m| std::cmp::Reverse(m.1.trashed_at));
    Ok(matches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;

    fn test_paths(tmp: &Path) -> Paths {
        Paths::from_dirs(tmp, &tmp.join("workspaces"))
    }

    fn create_workspace(paths: &Paths, name: &str) {
        let ws_dir = paths.workspaces_dir.join(name);
        fs::create_dir_all(&ws_dir).unwrap();
        let meta = crate::workspace::Metadata {
            version: 0,
            name: name.to_string(),
            branch: format!("test/{}", name),
            repos: std::collections::BTreeMap::new(),
            registry_urls: std::collections::BTreeMap::new(),
            created: Utc::now(),
            description: None,
            last_used: None,
            created_from: None,
            dirs: std::collections::BTreeMap::new(),
            config: None,
            setup_commands: std::collections::BTreeMap::new(),
            extra: Default::default(),
        };
        let yaml = serde_yaml_ng::to_string(&meta).unwrap();
        fs::write(ws_dir.join(".wsp.yaml"), yaml).unwrap();
    }

    #[test]
    fn test_move_and_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "my-feature");

        assert!(paths.workspaces_dir.join("my-feature").exists());

        move_to_gc(&paths, "my-feature", "test/my-feature").unwrap();
        assert!(!paths.workspaces_dir.join("my-feature").exists());

        let entries = list(&paths.gc_dir).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "my-feature");
        assert_eq!(entries[0].branch, "test/my-feature");

        restore(&paths, "my-feature").unwrap();
        assert!(paths.workspaces_dir.join("my-feature").exists());
        // gc metadata should be cleaned up after restore
        assert!(
            !paths
                .workspaces_dir
                .join("my-feature")
                .join(GC_META_FILE)
                .exists()
        );

        let entries = list(&paths.gc_dir).unwrap();
        assert_eq!(entries.len(), 0);
    }

    #[test]
    fn test_purge_expired() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "old-ws");

        move_to_gc(&paths, "old-ws", "test/old-ws").unwrap();

        // Backdate the entry to 10 days ago
        backdate_gc_entries(&paths.gc_dir, 10);

        let removed = purge(&paths.gc_dir, 7).unwrap();
        assert_eq!(removed.len(), 1);

        let entries = list(&paths.gc_dir).unwrap();
        assert_eq!(entries.len(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn test_purge_expired_with_read_only_directories_and_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        for read_only_root in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let paths = test_paths(tmp.path());
            create_workspace(&paths, "old-ws");
            move_to_gc(&paths, "old-ws", "test/old-ws").unwrap();
            backdate_gc_entries(&paths.gc_dir, 10);
            let gc_path = fs::read_dir(&paths.gc_dir)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();

            let external = tmp.path().join("external");
            fs::create_dir(&external).unwrap();
            fs::write(external.join("keep"), "untouched").unwrap();
            fs::set_permissions(&external, fs::Permissions::from_mode(0o555)).unwrap();
            let external_mode = fs::metadata(&external).unwrap().permissions().mode();

            let nested = gc_path.join("repo/vendor/module");
            fs::create_dir_all(&nested).unwrap();
            fs::write(nested.join("file"), "module cache").unwrap();
            symlink(&external, nested.join("external-link")).unwrap();
            symlink("missing-target", nested.join("dangling-link")).unwrap();
            fs::set_permissions(&nested, fs::Permissions::from_mode(0o555)).unwrap();
            if read_only_root {
                fs::set_permissions(&gc_path, fs::Permissions::from_mode(0o555)).unwrap();
            }

            assert_eq!(purge(&paths.gc_dir, 7).unwrap(), vec!["old-ws"]);
            assert!(!gc_path.exists());
            assert_eq!(
                fs::read_to_string(external.join("keep")).unwrap(),
                "untouched"
            );
            let mode_after = fs::metadata(&external).unwrap().permissions().mode();
            fs::set_permissions(&external, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(mode_after, external_mode);
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_purge_traversal_failure_preserves_metadata_and_retries() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "blocked-ws");
        move_to_gc(&paths, "blocked-ws", "test/blocked-ws").unwrap();
        backdate_gc_entries(&paths.gc_dir, 10);
        let entry = list(&paths.gc_dir).unwrap().remove(0);
        let gc_path = Path::new(&entry.gc_path);
        let blocked = gc_path.join("unreadable-module");
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("keep"), "retry me").unwrap();
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();

        let result = purge(&paths.gc_dir, 7);
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o555)).unwrap();
        let error = result.unwrap_err();
        assert!(format!("{error:#}").contains("contents may be incomplete"));
        assert!(
            load_entry(gc_path).is_some(),
            "failed entry must remain discoverable"
        );
        assert_eq!(
            fs::read_to_string(blocked.join("keep")).unwrap(),
            "retry me"
        );
        assert_eq!(purge(&paths.gc_dir, 7).unwrap(), vec!["blocked-ws"]);
        assert!(!gc_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn test_purge_keeps_read_only_contents_and_modes_when_not_expired() {
        use std::os::unix::fs::PermissionsExt;

        for (retention, age) in [(0, 10), (7, 0)] {
            let tmp = tempfile::tempdir().unwrap();
            let paths = test_paths(tmp.path());
            create_workspace(&paths, "keep-ws");
            move_to_gc(&paths, "keep-ws", "test/keep-ws").unwrap();
            backdate_gc_entries(&paths.gc_dir, age);
            let entry = list(&paths.gc_dir).unwrap().remove(0);
            let module = Path::new(&entry.gc_path).join("module");
            fs::create_dir(&module).unwrap();
            fs::write(module.join("keep"), "retained").unwrap();
            fs::set_permissions(&module, fs::Permissions::from_mode(0o555)).unwrap();

            let result = purge(&paths.gc_dir, retention);
            let mode_after = fs::metadata(&module).unwrap().permissions().mode() & 0o777;
            fs::set_permissions(&module, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(result.unwrap().is_empty(), "retention={retention}");
            assert_eq!(fs::read_to_string(module.join("keep")).unwrap(), "retained");
            assert_eq!(mode_after, 0o555, "retention={retention}");
            assert!(load_entry(Path::new(&entry.gc_path)).is_some());
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_purge_expired_through_symlinked_gc_directory() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "old-ws");
        move_to_gc(&paths, "old-ws", "test/old-ws").unwrap();
        backdate_gc_entries(&paths.gc_dir, 10);

        let gc_alias = tmp.path().join("gc-alias");
        symlink(&paths.gc_dir, &gc_alias).unwrap();
        assert_eq!(purge(&gc_alias, 7).unwrap(), vec!["old-ws"]);
        assert!(list(&paths.gc_dir).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn test_purge_rejects_replaced_entry_without_writing_outside_gc() {
        use std::os::unix::fs::symlink;

        for replace_with_symlink in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let paths = test_paths(tmp.path());
            create_workspace(&paths, "old-ws");
            move_to_gc(&paths, "old-ws", "test/old-ws").unwrap();
            let gc_path = fs::read_dir(&paths.gc_dir)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let selected = fs::symlink_metadata(&gc_path).unwrap();
            let gc_entry = load_entry(&gc_path).unwrap();
            let moved = tmp.path().join("moved");
            fs::rename(&gc_path, &moved).unwrap();
            let external = tmp.path().join("external");
            fs::create_dir(&external).unwrap();
            fs::write(external.join("keep"), "untouched").unwrap();
            if replace_with_symlink {
                symlink(&external, &gc_path).unwrap();
            } else {
                fs::create_dir(&gc_path).unwrap();
                fs::write(gc_path.join("keep"), "replacement").unwrap();
            }

            assert!(remove_expired_entry(&gc_path, &selected, &gc_entry).is_err());
            assert_eq!(
                fs::read_to_string(external.join("keep")).unwrap(),
                "untouched"
            );
            assert!(moved.join(GC_META_FILE).exists());
            if !replace_with_symlink {
                assert_eq!(
                    fs::read_to_string(gc_path.join("keep")).unwrap(),
                    "replacement"
                );
                assert!(!gc_path.join(GC_META_FILE).exists());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_gc_metadata_repair_stays_with_open_entry() {
        use rustix::fs::{CWD, Mode, OFlags, openat};
        use std::os::unix::fs::symlink;

        for replace_with_symlink in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let paths = test_paths(tmp.path());
            create_workspace(&paths, "old-ws");
            move_to_gc(&paths, "old-ws", "test/old-ws").unwrap();
            let gc_path = fs::read_dir(&paths.gc_dir)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let gc_entry = load_entry(&gc_path).unwrap();
            let original = openat(
                CWD,
                &gc_path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
                Mode::empty(),
            )
            .unwrap();
            fs::remove_file(gc_path.join(GC_META_FILE)).unwrap();
            let moved = tmp.path().join("moved");
            fs::rename(&gc_path, &moved).unwrap();
            let external = tmp.path().join("external");
            fs::create_dir(&external).unwrap();
            fs::write(external.join("keep"), "untouched").unwrap();
            if replace_with_symlink {
                symlink(&external, &gc_path).unwrap();
            } else {
                fs::create_dir(&gc_path).unwrap();
                fs::write(gc_path.join("keep"), "replacement").unwrap();
            }

            write_gc_metadata_in_open_entry(&original, &gc_entry).unwrap();
            assert!(load_entry(&moved).is_some());
            assert!(!gc_path.join(GC_META_FILE).exists());
            assert_eq!(
                fs::read_to_string(external.join("keep")).unwrap(),
                "untouched"
            );
            if !replace_with_symlink {
                assert_eq!(
                    fs::read_to_string(gc_path.join("keep")).unwrap(),
                    "replacement"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_purge_rejects_other_device_before_changing_permissions() {
        use rustix::fs::{CWD, Mode, OFlags, fstat, openat};
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("readonly");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("keep"), "untouched").unwrap();
        fs::set_permissions(&nested, fs::Permissions::from_mode(0o555)).unwrap();
        let dir = openat(
            CWD,
            &nested,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .unwrap();
        let other_device = directory_identity(fstat(&dir).unwrap()).0 ^ 1;

        assert!(
            remove_expired_contents(
                &dir,
                false,
                other_device,
                &mut 0,
                &crate::progress::Progress::start("Test deletion").reporter(),
                "test"
            )
            .is_err()
        );
        assert_eq!(
            fs::metadata(&nested).unwrap().permissions().mode() & 0o777,
            0o555
        );
        assert_eq!(
            fs::read_to_string(nested.join("keep")).unwrap(),
            "untouched"
        );
    }

    #[test]
    fn test_purge_keeps_recent() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "new-ws");

        move_to_gc(&paths, "new-ws", "test/new-ws").unwrap();

        let removed = purge(&paths.gc_dir, 7).unwrap();
        assert_eq!(removed.len(), 0);

        let entries = list(&paths.gc_dir).unwrap();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn test_restore_conflict() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "conflict");

        move_to_gc(&paths, "conflict", "test/conflict").unwrap();
        create_workspace(&paths, "conflict"); // recreate

        let err = restore(&paths, "conflict").unwrap_err();
        assert!(err.to_string().contains("already exists"));
    }

    #[test]
    fn test_restore_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());

        let err = restore(&paths, "nonexistent").unwrap_err();
        assert!(err.to_string().contains("no recoverable workspace"));
    }

    #[test]
    fn test_maybe_run_cooldown() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        fs::create_dir_all(&paths.gc_dir).unwrap();

        // First run should touch the marker
        maybe_run(&paths, 7);
        assert!(paths.gc_dir.join(".gc-last").exists());

        // Create and gc an entry, then backdate it
        create_workspace(&paths, "ws1");
        move_to_gc(&paths, "ws1", "test/ws1").unwrap();
        backdate_gc_entries(&paths.gc_dir, 10);

        // Second run within cooldown should skip gc
        maybe_run(&paths, 7);
        assert_eq!(
            list(&paths.gc_dir).unwrap().len(),
            1,
            "gc should be skipped within cooldown"
        );
    }

    #[test]
    fn test_maybe_run_after_cooldown_expiry() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        fs::create_dir_all(&paths.gc_dir).unwrap();

        // Create and gc a workspace, then backdate it past retention
        create_workspace(&paths, "ws-expired");
        move_to_gc(&paths, "ws-expired", "test/ws-expired").unwrap();
        backdate_gc_entries(&paths.gc_dir, 10); // 10 days old, retention is 7

        // Simulate cooldown expiry: no marker means elapsed check fails → GC runs
        let marker = paths.gc_dir.join(".gc-last");
        let _ = fs::remove_file(&marker);

        // maybe_run should now run gc and purge the expired entry
        maybe_run(&paths, 7);

        assert_eq!(
            list(&paths.gc_dir).unwrap().len(),
            0,
            "expired gc entry should be removed after cooldown expires"
        );
    }

    #[test]
    fn test_soft_delete_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "soft-del");

        crate::workspace::remove(&paths, "soft-del", true).unwrap();
        assert!(!paths.workspaces_dir.join("soft-del").exists());

        let entries = list(&paths.gc_dir).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "soft-del");

        // restore should bring it back
        restore(&paths, "soft-del").unwrap();
        assert!(paths.workspaces_dir.join("soft-del").exists());
    }

    #[test]
    fn test_load_entry_present() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "gc-test");

        move_to_gc(&paths, "gc-test", "test/gc-test").unwrap();

        // Find the gc'd directory
        let gc_dirs: Vec<_> = fs::read_dir(&paths.gc_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .collect();
        assert_eq!(gc_dirs.len(), 1);

        let entry = load_entry(&gc_dirs[0].path());
        assert!(entry.is_some());
        let entry = entry.unwrap();
        assert_eq!(entry.name, "gc-test");
        assert_eq!(entry.branch, "test/gc-test");
    }

    #[test]
    fn test_load_entry_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "normal-ws");

        let ws_dir = paths.workspaces_dir.join("normal-ws");
        assert!(load_entry(&ws_dir).is_none());
    }

    #[test]
    fn test_restore_entry_metadata_after_failed_partial_purge() {
        for corrupt in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let paths = test_paths(tmp.path());
            create_workspace(&paths, "partial-purge");
            move_to_gc(&paths, "partial-purge", "test/partial-purge").unwrap();

            let entry = list(&paths.gc_dir).unwrap().remove(0);
            let gc_path = Path::new(&entry.gc_path);
            let metadata = gc_path.join(GC_META_FILE);
            if corrupt {
                fs::write(&metadata, "invalid yaml: [").unwrap();
            } else {
                fs::remove_file(&metadata).unwrap();
            }

            assert!(restore_entry_metadata_after_failed_purge(gc_path, &entry).unwrap());
            let listed = list(&paths.gc_dir).unwrap();
            assert_eq!(listed.len(), 1, "corrupt={corrupt}: entry stayed hidden");
            assert_eq!(listed[0].name, entry.name);
            assert_eq!(listed[0].branch, entry.branch);
            assert_eq!(listed[0].original_path, entry.original_path);
        }
    }

    #[test]
    fn test_check_workspace_read_only_warns() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "warn-test");
        move_to_gc(&paths, "warn-test", "test/warn-test").unwrap();

        let gc_dirs: Vec<_> = fs::read_dir(&paths.gc_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .collect();

        // Read-only check should succeed and return a warning
        let result = check_workspace(&gc_dirs[0].path(), true).unwrap();
        assert!(result.is_some());
        let warning = result.unwrap();
        assert!(warning.contains("WORKSPACE REMOVED"));
        assert!(warning.contains("warn-test"));
    }

    #[test]
    fn test_check_workspace_mutating_blocks() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "block-test");
        move_to_gc(&paths, "block-test", "test/block-test").unwrap();

        let gc_dirs: Vec<_> = fs::read_dir(&paths.gc_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .collect();

        // Mutating check should fail
        let err = check_workspace(&gc_dirs[0].path(), false).unwrap_err();
        assert!(err.to_string().contains("was removed on"));
        assert!(err.to_string().contains("wsp recover"));
    }

    #[test]
    fn test_check_workspace_normal_passes() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "normal");

        let ws_dir = paths.workspaces_dir.join("normal");
        assert!(check_workspace(&ws_dir, true).unwrap().is_none());
        assert!(check_workspace(&ws_dir, false).unwrap().is_none());
    }

    #[test]
    #[cfg(unix)]
    fn test_copy_dir_recursive_preserves_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&src).unwrap();

        // Regular file
        fs::write(src.join("file.txt"), "hello").unwrap();

        // Relative symlink
        std::os::unix::fs::symlink("file.txt", src.join("link.txt")).unwrap();

        // Subdirectory with a file
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/nested.txt"), "nested").unwrap();

        copy_dir_recursive(&src, &dest, &mut 0, &mut 0, &mut |_, _| {}).unwrap();

        // Regular file copied
        assert_eq!(fs::read_to_string(dest.join("file.txt")).unwrap(), "hello");

        // Symlink preserved (not resolved to regular file)
        let link_meta = dest.join("link.txt").symlink_metadata().unwrap();
        assert!(link_meta.file_type().is_symlink());
        assert_eq!(
            fs::read_link(dest.join("link.txt"))
                .unwrap()
                .to_str()
                .unwrap(),
            "file.txt"
        );

        // Subdirectory recursed
        assert_eq!(
            fs::read_to_string(dest.join("sub/nested.txt")).unwrap(),
            "nested"
        );
    }

    /// Helper: create a workspace with repos in its metadata.
    fn create_workspace_with_repos(paths: &Paths, name: &str, repos: &[&str]) {
        let ws_dir = paths.workspaces_dir.join(name);
        fs::create_dir_all(&ws_dir).unwrap();
        let mut repo_map = std::collections::BTreeMap::new();
        for r in repos {
            repo_map.insert(r.to_string(), None);
        }
        let meta = crate::workspace::Metadata {
            version: 0,
            name: name.to_string(),
            branch: format!("test/{}", name),
            repos: repo_map,
            registry_urls: std::collections::BTreeMap::new(),
            created: Utc::now(),
            description: None,
            last_used: None,
            created_from: None,
            dirs: std::collections::BTreeMap::new(),
            config: None,
            setup_commands: std::collections::BTreeMap::new(),
            extra: Default::default(),
        };
        let yaml = serde_yaml_ng::to_string(&meta).unwrap();
        fs::write(ws_dir.join(".wsp.yaml"), yaml).unwrap();
    }

    #[test]
    fn test_purge_zero_retention_never_purges() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "keep-forever");

        move_to_gc(&paths, "keep-forever", "test/keep-forever").unwrap();
        backdate_gc_entries(&paths.gc_dir, 365); // backdate to a year ago

        let removed = purge(&paths.gc_dir, 0).unwrap();
        assert!(removed.is_empty(), "retention_days=0 should never purge");

        let entries = list(&paths.gc_dir).unwrap();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn test_maybe_run_zero_retention_skips() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "keep-me");
        move_to_gc(&paths, "keep-me", "test/keep-me").unwrap();
        backdate_gc_entries(&paths.gc_dir, 365);

        maybe_run(&paths, 0);

        let entries = list(&paths.gc_dir).unwrap();
        assert_eq!(
            entries.len(),
            1,
            "maybe_run with 0 retention should skip gc"
        );
    }

    #[test]
    fn test_list_carries_repos_and_gc_path() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());

        create_workspace_with_repos(
            &paths,
            "multi-repo",
            &["github.com/acme/api", "github.com/acme/web"],
        );
        move_to_gc(&paths, "multi-repo", "test/multi-repo").unwrap();

        create_workspace(&paths, "empty-ws");
        move_to_gc(&paths, "empty-ws", "test/empty-ws").unwrap();

        let entries = list(&paths.gc_dir).unwrap();
        assert_eq!(entries.len(), 2);

        // Find by name rather than index: the sort is not this test's subject.
        let multi = entries.iter().find(|e| e.name == "multi-repo").unwrap();
        let empty = entries.iter().find(|e| e.name == "empty-ws").unwrap();

        assert_eq!(multi.repos.len(), 2);
        assert!(multi.repos.contains(&"github.com/acme/api".to_string()));
        assert!(multi.repos.contains(&"github.com/acme/web".to_string()));
        assert_eq!(multi.branch, "test/multi-repo");
        // Points at the gc copy, not where it came from.
        assert!(multi.gc_path.contains("multi-repo"));
        assert!(Path::new(&multi.gc_path).is_dir());
        assert_ne!(multi.gc_path, multi.original_path);

        assert!(empty.repos.is_empty());
    }

    #[test]
    fn test_expires_at_none_when_retention_disabled() {
        let trashed_at: DateTime<Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
        assert_eq!(expires_at(&trashed_at, 0), None);
        assert_eq!(
            expires_at(&trashed_at, 7),
            Some("2026-01-08T00:00:00Z".parse::<DateTime<Utc>>().unwrap())
        );
    }

    #[test]
    fn test_move_dir_rename_path() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("file.txt"), "data").unwrap();

        move_dir(&src, &dest).unwrap();

        assert!(!src.exists(), "src should be gone after rename");
        assert_eq!(fs::read_to_string(dest.join("file.txt")).unwrap(), "data");
    }

    #[test]
    fn recursive_copy_reports_files_and_bytes_before_it_finishes() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        fs::create_dir_all(src.join("nested")).unwrap();
        fs::write(src.join("one"), [0u8; 3]).unwrap();
        fs::write(src.join("nested/two"), [0u8; 5]).unwrap();
        let mut updates = Vec::new();
        copy_dir_recursive(&src, &dest, &mut 0, &mut 0, &mut |files, bytes| {
            assert!(
                src.exists(),
                "copy phase must finish before deleting the source"
            );
            updates.push((files, bytes));
        })
        .unwrap();
        assert_eq!(
            updates.len(),
            2,
            "each copied file must publish measured progress"
        );
        assert_eq!(updates[0].0, 1);
        assert_eq!(updates[1], (2, 8));
        assert_eq!(fs::read(dest.join("nested/two")).unwrap(), [0u8; 5]);
    }

    #[test]
    fn test_copy_then_delete_moves_content() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), "hello").unwrap();
        fs::write(src.join("sub/b.txt"), "world").unwrap();

        copy_then_delete(&src, &dest).unwrap();

        assert!(
            !src.exists(),
            "src should be deleted after copy_then_delete"
        );
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "hello");
        assert_eq!(fs::read_to_string(dest.join("sub/b.txt")).unwrap(), "world");
    }

    /// When the copy step fails, any partial dest must be cleaned up.
    #[test]
    #[cfg(unix)]
    fn test_copy_then_delete_cleans_up_dest_on_copy_failure() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("file.txt"), "data").unwrap();

        // Make src unreadable so copy_dir_recursive fails on read_dir(src).
        fs::set_permissions(&src, fs::Permissions::from_mode(0o000)).unwrap();

        let result = copy_then_delete(&src, &dest);

        // Restore permissions so tempdir cleanup succeeds.
        fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(result.is_err(), "should fail when src is unreadable");
        assert!(!dest.exists(), "partial dest must be cleaned up on failure");
    }

    /// When the copy succeeds but deleting `src` fails, `dest` must be intact.
    #[test]
    #[cfg(unix)]
    fn test_copy_then_delete_preserves_dest_when_src_delete_fails() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        // Use a subdirectory as the "parent" so we can chmod just it.
        let parent = tmp.path().join("parent");
        fs::create_dir_all(&parent).unwrap();
        let src = parent.join("src");
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("file.txt"), "data").unwrap();

        // Remove write permission from parent so fs::remove_dir_all(src) fails.
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o555)).unwrap();

        let result = copy_then_delete(&src, &dest);

        // Restore before assertions so tempdir cleanup succeeds.
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(result.is_err(), "should fail when src cannot be deleted");
        assert!(
            dest.exists(),
            "dest should be intact when only the delete step fails"
        );
        assert_eq!(fs::read_to_string(dest.join("file.txt")).unwrap(), "data");
    }

    #[test]
    fn restore_refuses_to_replace_anything_but_an_empty_directory() {
        type Setup = fn(&Path);
        let cases: &[(&str, Setup, &str)] = &[
            (
                "user files",
                |dest| {
                    fs::create_dir(dest).unwrap();
                    fs::write(dest.join("notes"), "mine").unwrap();
                },
                "notes",
            ),
            (
                "only an empty subdirectory",
                |dest| fs::create_dir_all(dest.join("sub")).unwrap(),
                "sub",
            ),
            ("a file", |dest| fs::write(dest, "mine").unwrap(), ""),
            #[cfg(unix)]
            (
                "a symlink to an empty directory",
                |dest| {
                    let target = dest.with_file_name("elsewhere");
                    fs::create_dir(&target).unwrap();
                    std::os::unix::fs::symlink(&target, dest).unwrap();
                },
                "",
            ),
        ];

        for (case, setup, survivor) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let paths = test_paths(tmp.path());
            create_workspace(&paths, "taken");
            move_to_gc(&paths, "taken", "test/taken").unwrap();
            let dest = paths.workspaces_dir.join("taken");
            setup(&dest);

            let err = restore(&paths, "taken")
                .expect_err(&format!("{case}: restore replaced it"))
                .to_string();
            assert!(
                err.contains(&dest.display().to_string()) && err.contains("move or rename it"),
                "{case}: {err}"
            );
            let kept = match *survivor {
                "" => dest.clone(),
                inside => dest.join(inside),
            };
            assert!(
                kept.symlink_metadata().is_ok(),
                "{case}: contents were deleted"
            );
            assert_eq!(list(&paths.gc_dir).unwrap().len(), 1, "{case}");

            // Following the advice has to work.
            fs::rename(&dest, tmp.path().join("moved")).unwrap();
            restore(&paths, "taken").unwrap();
            assert!(dest.join(crate::workspace::METADATA_FILE).exists());
        }
    }

    #[test]
    fn restore_replaces_an_empty_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        create_workspace(&paths, "empty-dest");
        move_to_gc(&paths, "empty-dest", "test/empty-dest").unwrap();
        let dest = paths.workspaces_dir.join("empty-dest");
        fs::create_dir(&dest).unwrap();

        restore(&paths, "empty-dest").unwrap();

        assert!(dest.join(crate::workspace::METADATA_FILE).exists());
        assert!(list(&paths.gc_dir).unwrap().is_empty());
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn restore_by_copy_moves_content_and_leaves_no_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/file"), "data").unwrap();
        fs::write(src.join(GC_META_FILE), "").unwrap();

        restore_by_copy(&src, &dest).unwrap();

        assert_eq!(fs::read_to_string(dest.join("sub/file")).unwrap(), "data");
        assert_eq!(names_in(&dest), ["sub"], "still marked as removed");
        assert_eq!(names_in(tmp.path()), ["dest"]);
    }

    #[test]
    fn restore_by_copy_keeps_both_sides_when_dest_appears_during_the_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("file"), "removed workspace").unwrap();
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("notes"), "mine").unwrap();

        restore_by_copy(&src, &dest).unwrap_err();

        assert_eq!(names_in(&dest), ["notes"]);
        assert_eq!(names_in(&src), ["file"]);
        assert_eq!(names_in(tmp.path()), ["dest", "src"]);
    }

    #[test]
    #[cfg(unix)]
    fn restore_by_copy_publishes_nothing_when_the_copy_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("file"), "data").unwrap();
        // A socket cannot be opened for reading, even by root.
        std::os::unix::net::UnixListener::bind(src.join("socket")).unwrap();

        restore_by_copy(&src, &dest).unwrap_err();

        assert_eq!(names_in(tmp.path()), ["src"]);
        assert_eq!(names_in(&src), ["file", "socket"]);
    }

    /// Backdate all gc entries by the given number of days.
    fn backdate_gc_entries(gc_dir: &Path, days: i64) {
        for item in fs::read_dir(gc_dir).unwrap() {
            let path = item.unwrap().path();
            if !path.is_dir() {
                continue;
            }
            let meta_path = path.join(GC_META_FILE);
            if let Ok(data) = fs::read_to_string(&meta_path) {
                let mut entry: GcEntry = serde_yaml_ng::from_str(&data).unwrap();
                entry.trashed_at = Utc::now() - chrono::Duration::days(days);
                fs::write(&meta_path, serde_yaml_ng::to_string(&entry).unwrap()).unwrap();
            }
        }
    }
}
