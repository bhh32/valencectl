//! `valencectl journal`: a manager's event journal, a unit's output, or the kernel's log, as
//! the manager keeps them (systemd: `journalctl`, `-u`, `-k`, `-n`, `-f`).

use atomyx_abi::valence::{JOURNAL, ManagerScope, PERSISTENT_LOGS, UserLogs, VOLATILE_LOGS};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    thread,
    time::Duration,
};

/// The unit that keeps the kernel's log, its output the system manager's to keep.
const KERNEL_LOG: &str = "kernel-log.service";
/// How long a follow waits between looks at the end of the log.
const FOLLOW_INTERVAL: Duration = Duration::from_millis(250);

/// Which log is asked for.
pub enum Which<'a> {
    /// The manager's event journal.
    Manager,
    /// A unit's output, `.service` taken when no suffix is given.
    Unit(&'a str),
    /// The kernel's log.
    Kernel,
}

/// The directory `scope`'s manager keeps its logs in: the persistent one while its journal is
/// there, the volatile one otherwise.
fn directory(scope: ManagerScope) -> PathBuf {
    match scope {
        ManagerScope::User(uid) => PathBuf::from(UserLogs(uid).to_string()),
        ManagerScope::System => {
            let persistent = PathBuf::from(PERSISTENT_LOGS);
            match persistent.join(JOURNAL).exists() {
                true => persistent,
                false => PathBuf::from(VOLATILE_LOGS),
            }
        }
    }
}

/// The file `which` names under `scope`'s manager.
fn path(scope: ManagerScope, which: &Which<'_>) -> PathBuf {
    match which {
        Which::Manager => directory(scope).join(JOURNAL),
        Which::Unit(unit) => {
            let named = match unit.contains('.') {
                true => (*unit).to_owned(),
                false => format!("{unit}.service"),
            };
            directory(scope).join(format!("{named}.log"))
        }
        Which::Kernel => directory(ManagerScope::System).join(format!("{KERNEL_LOG}.log")),
    }
}

/// A writer that passes a log's printable UTF-8 and shows the rest as `\xNN`, byte by byte:
/// every C0 control but tab and newline, DEL, every C1 control, and every byte that is not
/// UTF-8. A program's log is its own text, and a terminal takes control characters as
/// commands.
struct Escaping<'a, W: Write> {
    output: &'a mut W,
    /// The start of a character the next write may finish, three bytes at most.
    pending: Vec<u8>,
}

/// `\xNN` for each of `bytes`.
fn escaped(bytes: &[u8], into: &mut Vec<u8>) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &byte in bytes {
        let high = HEX.get(usize::from(byte >> 4)).copied().unwrap_or(b'0');
        let low = HEX.get(usize::from(byte & 0xF)).copied().unwrap_or(b'0');
        into.extend_from_slice(&[b'\\', b'x', high, low]);
    }
}

/// `text`'s characters into `into`, the control characters escaped.
fn shown_text(text: &str, into: &mut Vec<u8>) {
    let mut encoded = [0u8; 4];
    for character in text.chars() {
        let bytes = character.encode_utf8(&mut encoded).as_bytes();
        match character {
            '\t' | '\n' => into.extend_from_slice(bytes),
            control if control.is_control() => escaped(bytes, into),
            _ => into.extend_from_slice(bytes),
        }
    }
}

impl<'a, W: Write> Escaping<'a, W> {
    fn new(output: &'a mut W) -> Self {
        Self {
            output,
            pending: Vec::new(),
        }
    }

    /// Writes a character the log ended inside of, escaped.
    fn finish(&mut self) -> io::Result<()> {
        let mut shown = Vec::new();
        escaped(&core::mem::take(&mut self.pending), &mut shown);
        self.output.write_all(&shown)
    }
}

impl<W: Write> Write for Escaping<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut rest = core::mem::take(&mut self.pending);
        rest.extend_from_slice(bytes);
        let mut shown = Vec::with_capacity(rest.len());
        let mut from = 0;
        while let Some(left) = rest.get(from..).filter(|left| !left.is_empty()) {
            match str::from_utf8(left) {
                Ok(text) => {
                    shown_text(text, &mut shown);
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    let (text, after) = left.split_at(valid);
                    shown_text(str::from_utf8(text).unwrap_or_default(), &mut shown);
                    match error.error_len() {
                        // A character the next write may finish.
                        None => {
                            self.pending.extend_from_slice(after);
                            break;
                        }
                        Some(invalid) => {
                            escaped(after.get(..invalid).unwrap_or(after), &mut shown);
                            from = from.saturating_add(valid).saturating_add(invalid);
                        }
                    }
                }
            }
        }
        match self.output.write_all(&shown) {
            Ok(()) => Ok(bytes.len()),
            Err(error) => Err(error),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

/// Writes the last `count` lines `reader` holds to `output`, a last line without its newline
/// among them.
///
/// # Errors
///
/// Failed reads and writes.
fn tail(reader: &mut impl BufRead, count: usize, output: &mut impl Write) -> io::Result<()> {
    let mut kept: VecDeque<Vec<u8>> = VecDeque::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? != 0 {
        if kept.len() == count {
            kept.pop_front();
        }
        if count != 0 {
            kept.push_back(core::mem::take(&mut line));
        }
        line.clear();
    }
    kept.iter().try_for_each(|line| output.write_all(line))
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;

/// Writes the log `which` names to `output`: its last `lines` lines, or all of it, then with
/// `follow` each line added after, until writing fails.
///
/// # Errors
///
/// A log that does not open or read, naming its path, and failed writes.
pub fn show(
    scope: ManagerScope,
    which: &Which<'_>,
    lines: Option<usize>,
    follow: bool,
    output: &mut impl Write,
) -> io::Result<()> {
    let path = path(scope, which);
    let named =
        |error: io::Error| io::Error::new(error.kind(), format!("{}: {error}", path.display()));
    let mut file = File::open(&path).map_err(named)?;
    let mut reader = BufReader::new(&mut file);
    let output = &mut Escaping::new(output);
    match lines {
        Some(count) => tail(&mut reader, count, output).map_err(named)?,
        None => {
            io::copy(&mut reader, output)?;
        }
    }
    if !follow {
        output.finish()?;
        return output.flush();
    }
    output.flush()?;
    let mut at = file.stream_position().map_err(named)?;
    loop {
        thread::sleep(FOLLOW_INTERVAL);
        let length = file.metadata().map_err(named)?.len();
        // A log started again from empty is read from its start.
        if length < at {
            at = 0;
        }
        if let Some(added) = length.checked_sub(at).filter(|added| *added != 0) {
            file.seek(SeekFrom::Start(at)).map_err(named)?;
            let copied = io::copy(&mut (&mut file).take(added), output)?;
            at = at.saturating_add(copied);
            output.flush()?;
        }
    }
}
