//! Queries supervisor units, reports processes, manages the system hostname, and applies the
//! kernel settings files.

mod journal;
mod sys;

use atomyx_abi::{
    Uid,
    valence::{ManagerScope, Request},
};
use clap::{Parser, Subcommand};
use common::{
    system,
    valence::{query_scope, state_scope},
};
use journal::Which;
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};
use valence::unit::verify;

const PROC: &str = "/proc";
const HOSTNAME: &str = "/etc/hostname";
const LONGEST_NAME: usize = 63;

#[derive(Parser)]
#[command(
    name = "valencectl",
    version,
    about = "Ask the supervisor what it is running"
)]
struct Asked {
    /// Control the current user's manager.
    #[arg(long, global = true)]
    user: bool,
    #[command(subcommand)]
    what: What,
}

#[derive(Subcommand)]
enum What {
    /// Rescan unit definitions while retaining running processes.
    Reload,
    /// Check files without installing or starting units.
    Verify {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// List loaded units and their lifecycle states.
    ListUnits,
    Start {
        unit: String,
    },
    Stop {
        unit: String,
    },
    Restart {
        unit: String,
    },
    Enable {
        unit: String,
    },
    Disable {
        unit: String,
    },
    /// Refuse every start of a unit, by hand or by another unit, until unmasked.
    Mask {
        unit: String,
    },
    /// Let a masked unit start again.
    Unmask {
        unit: String,
    },
    ResetFailed {
        unit: String,
    },
    IsActive {
        unit: String,
    },
    IsEnabled {
        unit: String,
    },
    /// List supervised programs.
    List {
        /// Include processes outside PID 1's direct children.
        #[arg(short, long)]
        all: bool,
    },
    /// Report a program by number or name.
    Status {
        which: String,
    },
    /// Report or set the hostname.
    Hostname {
        name: Option<String>,
    },
    /// Show the manager's journal, a unit's output, or the kernel's log.
    Journal {
        /// The unit whose output to show.
        #[arg(short, long, conflicts_with = "kernel")]
        unit: Option<String>,
        /// Show the kernel's log.
        #[arg(short, long)]
        kernel: bool,
        /// Show the last LINES lines.
        #[arg(short = 'n', long)]
        lines: Option<usize>,
        /// Keep showing lines as they are added.
        #[arg(short, long)]
        follow: bool,
    },
    /// Write the kernel settings in valence's sys.d directories to /proc/sys.
    Sys,
    /// Show the environment the manager gives the units it starts.
    ShowEnvironment,
    /// Set NAME=VALUE in the environment the manager gives the units it starts.
    SetEnvironment {
        #[arg(required = true)]
        assignments: Vec<String>,
    },
    /// Give the manager these variables as this program's environment holds them; a name it
    /// does not hold is passed over.
    ImportEnvironment {
        #[arg(required = true)]
        names: Vec<String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ProgramNumber(u64);

struct Program {
    number: ProgramNumber,
    uid: String,
    name: String,
    state: String,
    parent: ProgramNumber,
}

fn field(number: ProgramNumber, name: &str) -> io::Result<String> {
    fs::read_to_string(format!("{PROC}/{}/{name}", number.0)).map(|text| text.trim().into())
}

fn programs(all: bool) -> io::Result<Vec<Program>> {
    let mut result = Vec::new();
    for entry in fs::read_dir(PROC)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let number = ProgramNumber(name.parse().map_err(io::Error::other)?);
        let held: io::Result<Program> = (|| {
            let stat = field(number, "stat")?;
            let (_name, tail) = stat
                .rsplit_once(')')
                .ok_or_else(|| io::Error::other("process stat name absent"))?;
            let mut fields = tail.split_whitespace();
            let state = fields
                .next()
                .ok_or_else(|| io::Error::other("state absent"))?;
            let parent = ProgramNumber(
                fields
                    .next()
                    .ok_or_else(|| io::Error::other("parent absent"))?
                    .parse()
                    .map_err(io::Error::other)?,
            );
            let status = field(number, "status")?;
            let uid = status
                .lines()
                .find_map(|line| line.strip_prefix("Uid:"))
                .and_then(|line| line.split_whitespace().next())
                .ok_or_else(|| io::Error::other("process UID absent"))?;
            Ok(Program {
                number,
                uid: uid.into(),
                name: field(number, "comm")?,
                state: state.into(),
                parent,
            })
        })();
        match held {
            Ok(program) if all || program.number.0 == 1 || program.parent.0 == 1 => {
                result.push(program)
            }
            Ok(_outside_supervisor) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    result.sort_by_key(|program| program.number);
    Ok(result)
}

fn named(uid: &str) -> io::Result<String> {
    let number = uid.parse::<u32>().map_err(io::Error::other)?;
    let users = identity::users().map_err(io::Error::other)?;
    Ok(users
        .into_iter()
        .find(|user| user.uid == number)
        .map_or_else(|| uid.into(), |user| user.name))
}

fn run(asked: Asked, output: &mut impl Write) -> io::Result<ExitCode> {
    let scope = scope(asked.user);
    let query = |request, output: &mut _| query_scope(scope, request, output);
    let done = match asked.what {
        What::Sys => return sys::apply(),
        What::Reload => query(Request::Reload, output),
        What::ShowEnvironment => query(Request::ShowEnvironment, output),
        What::SetEnvironment { assignments } => assignments.iter().try_for_each(|assignment| {
            query_scope(scope, Request::SetEnvironment(assignment), output)
        }),
        What::ImportEnvironment { names } => names
            .iter()
            .filter_map(|name| env::var(name).ok().map(|value| format!("{name}={value}")))
            .try_for_each(|assignment| {
                query_scope(scope, Request::SetEnvironment(&assignment), output)
            }),
        What::Journal {
            unit,
            kernel,
            lines,
            follow,
        } => {
            let which = match (kernel, unit.as_deref()) {
                (true, _) => Which::Kernel,
                (false, Some(unit)) => Which::Unit(unit),
                (false, None) => Which::Manager,
            };
            journal::show(scope, &which, lines, follow, output)
        }
        What::Verify { files } => {
            if verify(&files, output)? {
                Ok(())
            } else {
                Err(io::Error::other("unit verification failed"))
            }
        }
        What::Start { unit } => query(Request::Start(&unit), output),
        What::Stop { unit } => query(Request::Stop(&unit), output),
        What::Restart { unit } => query(Request::Restart(&unit), output),
        What::Enable { unit } => query(Request::Enable(&unit), output),
        What::Disable { unit } => query(Request::Disable(&unit), output),
        What::Mask { unit } => query(Request::Mask(&unit), output),
        What::Unmask { unit } => query(Request::Unmask(&unit), output),
        What::ResetFailed { unit } => query(Request::ResetFailed(&unit), output),
        What::IsActive { unit } => query(Request::IsActive(&unit), output),
        What::IsEnabled { unit } => query(Request::IsEnabled(&unit), output),
        What::ListUnits | What::List { all: false } => query(Request::ListUnits, output),
        What::Hostname { name: Some(name) } => {
            let name = name.trim();
            if name.is_empty()
                || name.len() > LONGEST_NAME
                || !name.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '-' | '.')
                })
            {
                return Err(io::Error::other("invalid hostname"));
            }
            system::set_host_name(name)?;
            fs::write(HOSTNAME, format!("{name}\n"))
        }
        What::Hostname { name: None } => {
            let names = system::names()?;
            writeln!(output, "   Static hostname: {}", names.nodename)?;
            writeln!(
                output,
                "  Operating System: {} {}",
                names.sysname, names.release
            )?;
            writeln!(
                output,
                "            Kernel: {} {}",
                names.sysname, names.release
            )?;
            writeln!(output, "      Architecture: {}", names.machine)
        }
        What::List { all } => {
            writeln!(
                output,
                "{:>5}  {:<10}  {:<8}  PROGRAM",
                "SLOT", "USER", "STATE"
            )?;
            for program in programs(all)? {
                writeln!(
                    output,
                    "{:>5}  {:<10}  {:<8}  {}",
                    program.number.0,
                    named(&program.uid)?,
                    program.state,
                    program.name
                )?;
            }
            Ok(())
        }
        What::Status { which } => {
            if which != "valence" && !which.bytes().all(|byte| byte.is_ascii_digit()) {
                return query(Request::Status(&which), output).map(|()| ExitCode::SUCCESS);
            }
            let programs = programs(true)?;
            let found = programs
                .iter()
                .rev()
                .find(|program| {
                    program.number.0.to_string() == which
                        || program.name == which
                        || Path::new(&program.name)
                            .file_name()
                            .is_some_and(|name| name == which.as_str())
                })
                .ok_or_else(|| io::Error::other(format!("unknown program {which}")))?;
            writeln!(
                output,
                "{}\n  slot     {}\n  user     {} ({})",
                found.name,
                found.number.0,
                named(&found.uid)?,
                found.uid
            )?;
            writeln!(
                output,
                "  state    {}\n  parent   {}",
                found.state, found.parent.0
            )?;
            writeln!(output, "{}", field(found.number, "status")?)
        }
    };
    done.map(|()| ExitCode::SUCCESS)
}

fn main() -> io::Result<ExitCode> {
    let asked: Asked = common::parsed();
    let scope = scope(asked.user);
    let result = match &asked.what {
        What::IsActive { unit } => {
            state_scope(scope, Request::IsActive(unit), &mut io::stdout().lock()).map(|active| {
                if active {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(3)
                }
            })
        }
        What::IsEnabled { unit } => {
            state_scope(scope, Request::IsEnabled(unit), &mut io::stdout().lock()).map(|enabled| {
                if enabled {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            })
        }
        _verb => run(asked, &mut io::stdout().lock()),
    };
    match result {
        Ok(code) => Ok(code),
        Err(error) => {
            writeln!(io::stderr().lock(), "valencectl: {error}")?;
            Ok(ExitCode::FAILURE)
        }
    }
}

fn scope(user: bool) -> ManagerScope {
    if user {
        // SAFETY: geteuid takes no arguments.
        ManagerScope::User(Uid::new(unsafe { libc::geteuid() }))
    } else {
        ManagerScope::System
    }
}
