//! `valencectl sys`: every kernel setting in valence's `sys.d` directories written to
//! `/proc/sys`, a file in an earlier directory hiding the rest, the `.conf` files in name
//! order.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

/// Where settings are read from, the first hiding the rest.
const DIRECTORIES: [&str; 3] = [
    "/etc/valence/sys.d",
    "/run/valence/sys.d",
    "/usr/lib/valence/sys.d",
];
/// What a settings file's name ends in.
const SUFFIX: &str = ".conf";
/// Where every setting is written, below and nowhere else.
const SYS: &str = "/proc/sys";

/// One setting: its path under `/proc/sys`, its value, and whether a failure is quiet.
#[derive(Debug, PartialEq, Eq)]
struct Setting {
    path: PathBuf,
    value: String,
    quiet: bool,
}

/// A line of a settings file that is neither a setting, a comment nor blank.
#[derive(Debug, PartialEq, Eq)]
struct Unread(String);

/// The settings of `text`, a file's lines, each line that is no setting given back as it is.
fn settings(text: &str) -> Vec<Result<Setting, Unread>> {
    text.lines().filter_map(setting).collect()
}

/// The setting `line` holds, `None` for a comment or a blank line.
fn setting(line: &str) -> Option<Result<Setting, Unread>> {
    let line = line.trim();
    if line.is_empty() || line.starts_with(['#', ';']) {
        return None;
    }
    let unread = || Unread(line.to_owned());
    let Some((key, value)) = line.split_once('=') else {
        return Some(Err(unread()));
    };
    let key = key.trim();
    let (quiet, key) = match key.strip_prefix('-') {
        Some(key) => (true, key.trim_start()),
        None => (false, key),
    };
    // Dots and slashes both separate the path's names, so no name climbs out of `/proc/sys`.
    let relative: PathBuf = key
        .split(['.', '/'])
        .filter(|name| !name.is_empty())
        .collect();
    if relative.as_os_str().is_empty() {
        return Some(Err(unread()));
    }
    Some(Ok(Setting {
        path: Path::new(SYS).join(relative),
        value: value.trim().to_owned(),
        quiet,
    }))
}

/// The files to read, by name, each from the first directory that has it, in name order.
///
/// # Errors
///
/// A directory that is there and does not read.
fn files() -> io::Result<Vec<PathBuf>> {
    let directories = DIRECTORIES.map(Path::new);
    files_in(&directories)
}

/// The files in `directories`, by name, each from the first directory that has it, in name
/// order; a directory that is not there is skipped.
///
/// # Errors
///
/// A directory that is there and does not read.
fn files_in(directories: &[&Path]) -> io::Result<Vec<PathBuf>> {
    let mut found: BTreeMap<OsString, PathBuf> = BTreeMap::new();
    for directory in directories {
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_str().is_some_and(|name| name.ends_with(SUFFIX)) {
                found.entry(name).or_insert_with(|| entry.path());
            }
        }
    }
    Ok(found.into_values().collect())
}

#[cfg(test)]
#[path = "sys_tests.rs"]
mod tests;

/// Writes every setting; a failure not marked quiet is reported to `io::stderr()` and the rest
/// go on. The exit status is failure when any was.
///
/// # Errors
///
/// A directory that does not read, and a failed write of a report.
pub fn apply() -> io::Result<ExitCode> {
    let mut failed = false;
    let mut report = io::stderr().lock();
    for file in files()? {
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) => {
                writeln!(report, "valencectl: {}: {error}", file.display())?;
                failed = true;
                continue;
            }
        };
        for read in settings(&text) {
            match read {
                Ok(setting) => {
                    let written = fs::write(&setting.path, format!("{}\n", setting.value));
                    if let Err(error) = written
                        && !setting.quiet
                    {
                        writeln!(
                            report,
                            "valencectl: {}: {} = {}: {error}",
                            file.display(),
                            setting.path.display(),
                            setting.value
                        )?;
                        failed = true;
                    }
                }
                Err(Unread(line)) => {
                    writeln!(
                        report,
                        "valencectl: {}: not a setting: {line}",
                        file.display()
                    )?;
                    failed = true;
                }
            }
        }
    }
    Ok(match failed {
        true => ExitCode::FAILURE,
        false => ExitCode::SUCCESS,
    })
}
