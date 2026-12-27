//! Command-line arguments. Produces plain values; it knows no other module.

use std::path::PathBuf;

use clap::Parser;

/// Static call-graph explorer for C++20, Rust and Python projects.
///
/// Modules are the project's directories (C++), Rust modules (with a
/// Cargo.toml in the root) or Python packages (directories with an
/// __init__.py). The overview shows which modules call which; each module
/// opens into its public interface, its internal functions and the calls that
/// leave it. Calls through function pointers, member pointers, std::function,
/// closures, dyn Fn, generic parameters, Python callbacks and lambdas are
/// resolved by tracking where function values flow.
#[derive(Debug, Parser)]
#[command(name = "ruscal", version)]
pub struct Args {
    /// Project root (defaults to the current directory).
    pub root: Option<PathBuf>,

    /// compile_commands.json to use (default: the one in <root>, in <root>/build, or in another build directory at the root such as build_sa).
    #[arg(long, value_name = "FILE")]
    pub compile_commands: Option<PathBuf>,

    /// Extra argument passed to clang for every file (repeatable), e.g. --extra-arg=-DNDEBUG.
    #[arg(long = "extra-arg", value_name = "ARG", allow_hyphen_values = true)]
    pub extra_args: Vec<String>,

    /// Directory name to skip when scanning for sources (repeatable).
    #[arg(long, value_name = "DIR")]
    pub exclude: Vec<String>,

    /// How many threads parse C++ files, resolve Rust names and types, and
    /// parse Python files (default: one per core).
    #[arg(long, value_name = "N", default_value_t = 0, hide_default_value = true)]
    pub jobs: usize,

    /// Read the library headers again for every C++ file, function bodies
    /// included, instead of once with the bodies skipped. Slower; for a
    /// project whose files configure a library header with macros that the
    /// shared reading misses.
    #[arg(long)]
    pub no_shared_headers: bool,

    /// Leave a function out of every view and of --report, with the
    /// lambdas written inside it and the calls to and from it (repeatable).
    /// NAME is the short name or the qualified name; * stands for any run of
    /// characters, e.g. --exclude-function to_json --exclude-function
    /// from_json, or --exclude-function "app::detail::*".
    #[arg(long = "exclude-function", value_name = "NAME")]
    pub exclude_functions: Vec<String>,

    /// Language to analyse: cpp, rust or python (repeatable). C++ and Rust
    /// are analysed together, Python on its own. Needed by --report and
    /// --export for a directory with Python and C++ or Rust; the window asks.
    #[arg(long = "language", value_name = "LANG")]
    pub languages: Vec<String>,

    /// View to start in: "modules", "module:<dir>[#<qualified function>]" or
    /// "pointers[#<file:line>]", e.g. --open "module:core#krn::core::Scheduler::tick".
    #[arg(long, value_name = "VIEW")]
    pub open: Option<String>,

    /// Write the view chosen with --open as a draw.io diagram to FILE and
    /// exit. FILE ending in .svg gives a .drawio.svg, .png a .drawio.png.
    #[arg(long, value_name = "FILE")]
    pub export: Option<PathBuf>,

    /// Treat a module that is called from almost everywhere (such as
    /// logging) as a utility: its callers carry a tag with its name instead
    /// of an arrow, and it sits in the corner. The modules below its
    /// directory are part of it; a directory that holds modules but no files
    /// of its own works too. Repeatable; the path as shown in the overview
    /// or the sidebar, e.g. --utility logging --utility util/text.
    #[arg(long, value_name = "MODULE")]
    pub utility: Vec<String>,

    /// Start with the functions that have no arrow to or from them hidden in
    /// a module's view, as the window's Hide unconnected button does. Also
    /// applies to --export.
    #[arg(long)]
    pub hide_unconnected: bool,

    /// Which libraries appear as tags on their callers (and in the corner):
    /// none, added (CMake packages, include directories, Rust crates, Python
    /// packages) or all (also std and libc, and Python's standard library).
    #[arg(long, value_name = "WHICH", default_value = "added")]
    pub libraries: String,

    /// Where the window's Export menu writes files (default: current directory).
    #[arg(long, value_name = "DIR")]
    pub export_dir: Option<PathBuf>,

    /// Print a text report and exit instead of opening the window.
    #[arg(long)]
    pub report: bool,

    /// Poll for file changes instead of using inotify. Chosen automatically
    /// for Windows drives under /mnt on WSL, where inotify misses changes.
    #[arg(long)]
    pub poll: bool,

    /// Command that opens a source location; {file}, {line} and {column} are
    /// replaced. Default: "code -g {file}:{line}:{column}" when `code` is installed.
    #[arg(long, value_name = "COMMAND")]
    pub editor: Option<String>,

    /// Log level: debug, info, warn or error.
    #[arg(long, default_value = "info")]
    pub log_level: String,

    /// Also write the log to this file.
    #[arg(long, value_name = "FILE")]
    pub log_file: Option<PathBuf>,
}

pub fn parse() -> Args {
    Args::parse()
}
