//! Finds what to analyse: the translation units of the C++ part and the
//! compiler arguments to parse each of them with, the Cargo manifest of the
//! Rust part, and the source files of the Python part. [`detect`] says which
//! of the three a directory holds.
//!
//! C++ arguments come from a `compile_commands.json` when one is given or
//! found (in the root or in `build/`); one written in a dev container, with
//! paths under `/workspaces/<folder>`, is read as if that folder were the
//! root. Otherwise every source file under the
//! root is parsed with `-std=c++20 -I<root>` plus any extra arguments. In a
//! split layout the public `include/` directory and the private `include/`
//! directories next to each source (`src/devices/include`) are added too, and
//! what vcpkg installed into the project with `-isystem`. A `Cargo.toml` in
//! the root makes the project (also) a Rust project.
//!
//! A Python project is one with a Python manifest in the root
//! (`pyproject.toml`, `uv.lock`, `setup.py`, …) or a package, a directory
//! with `__init__.py`. Without C++ or Rust, any `.py` file makes one.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use super::cmake;
use super::facts::{BuildLibrary, TuSpec, is_header};
use crate::model::Language;

/// C++ source extensions, matched without regard to case. Only `.C` is
/// matched exactly, since `.c` is a C file.
const SOURCE_EXTENSIONS: &[&str] = &["cpp", "cc", "cxx", "c++", "cp", "C"];
/// Directory names never scanned (in addition to hidden directories and
/// [`PACKAGE_DIRS`]).
const SKIPPED_DIRS: &[&str] = &["build", "out", "target", "CMakeFiles", "__pycache__"];
/// Directories a package manager fills with other projects' code: a vcpkg
/// checkout (`vcpkg/installed`, `vcpkg/buildtrees`), vcpkg's manifest-mode
/// install tree, CMake's `FetchContent` sources. What lies below them is a
/// library, even inside the project root.
const PACKAGE_DIRS: &[&str] = &[
    "vcpkg",
    "vcpkg_installed",
    "_deps",
    "node_modules",
    "site-packages",
    "dist-packages",
    "__pypackages__",
];
/// Files in the root that make the directory a Python project.
const PYTHON_MANIFESTS: &[&str] = &[
    "pyproject.toml",
    "uv.lock",
    "uv.toml",
    "setup.py",
    "setup.cfg",
    "requirements.txt",
    "Pipfile",
];
/// Dependency files the Python analysis reads.
pub const PYTHON_DEPENDENCY_FILES: &[&str] = &["pyproject.toml", "uv.lock", "uv.toml"];
/// Where a dev container mounts the project: `/workspaces/<folder>`.
const CONTAINER_WORKSPACES: &str = "/workspaces";
/// Compiler flags followed by an include directory.
const INCLUDE_FLAGS: &[&str] = &["-I", "-isystem", "-iquote", "-idirafter"];

#[derive(Debug, Clone)]
pub struct Project {
    pub root: PathBuf,
    pub units: Vec<TuSpec>,
    /// The compilation database used, if any.
    pub database: Option<PathBuf>,
    /// `Cargo.toml` in the root, if any.
    pub cargo_manifest: Option<PathBuf>,
    /// Why the compilation database was not used, if it was found but
    /// listed no file under the root.
    pub database_ignored: Option<String>,
    /// The dev container the compilation database was written in, when its
    /// paths are read as under the root.
    pub container: Option<Container>,
    /// Libraries the project's CMake files link or find, linked ones first.
    pub libraries: Vec<BuildLibrary>,
}

/// A compilation database written in a dev container, which mounts the
/// project at `/workspaces/<folder>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    /// The project's directory in the container, read as the root.
    pub workspace: PathBuf,
    /// Include directories the database names that this machine lacks, such
    /// as those of a library installed only in the container.
    pub missing_includes: Vec<PathBuf>,
}

pub fn is_source(path: &Path) -> bool {
    has_extension(path, SOURCE_EXTENSIONS)
}

/// Python sources. Stubs (`.pyi`) only describe what a source defines.
pub fn is_python(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "py")
}

/// Whether a change to this file can change the analysis result.
pub fn is_relevant(path: &Path) -> bool {
    is_source(path)
        || is_header(path)
        || has_extension(path, &["rs"])
        || is_python(path)
        || path.file_name().is_some_and(|n| {
            let name = n.to_string_lossy();
            n == "compile_commands.json"
                || n == "Cargo.toml"
                || is_cmake_file(&name)
                || PYTHON_DEPENDENCY_FILES.contains(&name.as_ref())
        })
}

/// The languages of the project at `root`: C++ when there are C++ sources,
/// Rust with a `Cargo.toml` in the root, Python with a Python manifest in the
/// root or a package anywhere, or with `.py` files and nothing else.
pub fn detect(root: &Path, exclude: &[String]) -> Vec<Language> {
    let mut cpp = false;
    let mut package = false;
    let mut python_files = false;
    walk_files(root, exclude, &mut |path| {
        if is_source(path) {
            cpp = true;
        } else if is_python(path) {
            python_files = true;
            package |= path.file_name().is_some_and(|n| n == "__init__.py");
        }
    });
    let rust = root.join("Cargo.toml").is_file();
    let manifest = PYTHON_MANIFESTS.iter().any(|m| root.join(m).is_file());
    let python = manifest || package || (python_files && !cpp && !rust);
    [
        (cpp, Language::Cpp),
        (rust, Language::Rust),
        (python, Language::Python),
    ]
    .into_iter()
    .filter_map(|(found, language)| found.then_some(language))
    .collect()
}

/// The sets of languages that can be analysed, of those found: all of them,
/// or Python on its own and the others together.
pub fn choices(found: &[Language]) -> Vec<Vec<Language>> {
    let others: Vec<Language> = found
        .iter()
        .copied()
        .filter(|l| *l != Language::Python)
        .collect();
    if found.contains(&Language::Python) && !others.is_empty() {
        vec![vec![Language::Python], others]
    } else if found.is_empty() {
        Vec::new()
    } else {
        vec![found.to_vec()]
    }
}

/// Every Python source below the root, sorted, outside build directories,
/// virtual environments and package managers' directories.
pub fn python_files(root: &Path, exclude: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk_files(root, exclude, &mut |path| {
        if is_python(path) {
            out.push(path.to_path_buf());
        }
    });
    out.sort();
    out
}

/// `CMakeLists.txt` or a `*.cmake` file.
fn is_cmake_file(name: &str) -> bool {
    name == "CMakeLists.txt" || name.ends_with(".cmake")
}

/// Whether a directory (by name) is skipped when scanning for sources.
pub fn is_skipped_dir(name: &str, extra: &[String]) -> bool {
    name.starts_with('.')
        || name.starts_with("cmake-build")
        || name.ends_with(".egg-info")
        || SKIPPED_DIRS.contains(&name)
        || PACKAGE_DIRS.contains(&name)
        || extra.iter().any(|e| e == name)
}

/// Whether a path relative to the root lies in a package manager's
/// directory ([`PACKAGE_DIRS`]): `vcpkg_installed/x64-linux/include/…`.
pub fn in_package_dir(relative: &str) -> bool {
    let mut dirs: Vec<&str> = relative.split(['/', '\\']).collect();
    dirs.pop();
    dirs.iter().any(|d| PACKAGE_DIRS.contains(d))
}

/// The `include` directories of what vcpkg installed for the project: in
/// manifest mode `vcpkg_installed/<triplet>/include` at the root or in a
/// build directory (`build/`, `out/build/<preset>/`), in classic mode with
/// vcpkg checked out into the project `vcpkg/installed/<triplet>/include`.
/// Linux triplets come first.
pub fn vcpkg_include_dirs(root: &Path) -> Vec<PathBuf> {
    const DEPTH: usize = 4;
    const MAX_DIRS: usize = 4000;
    let mut installed = Vec::new();
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), 0)]);
    let mut seen = 0;
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "vcpkg_installed" {
                installed.push(path);
            } else if name == "vcpkg" {
                installed.push(path.join("installed"));
            } else if depth + 1 < DEPTH
                && seen < MAX_DIRS
                && !name.starts_with('.')
                && !matches!(name.as_str(), "_deps" | "node_modules" | "CMakeFiles")
            {
                seen += 1;
                queue.push_back((path, depth + 1));
            }
        }
    }
    let mut dirs: Vec<PathBuf> = installed
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flat_map(|entries| entries.flatten().map(|e| e.path().join("include")))
        .filter(|include| include.is_dir())
        .collect();
    dirs.sort_by_key(|dir| {
        let triplet = dir
            .parent()
            .and_then(|t| t.file_name())
            .map(|t| t.to_string_lossy().to_string())
            .unwrap_or_default();
        (!triplet.contains("linux"), dir.clone())
    });
    dirs
}

/// Builds the list of translation units to analyse.
pub fn discover(
    root: &Path,
    database: Option<&Path>,
    extra_args: &[String],
    exclude: &[String],
) -> Result<Project, String> {
    let root = root
        .canonicalize()
        .map_err(|e| format!("cannot open project root {}: {e}", root.display()))?;
    let database = match database {
        Some(path) => Some(path.to_path_buf()),
        None => find_database(&root),
    };
    let mut database_ignored = None;
    let mut container = None;
    let units = match &database {
        Some(db) => {
            let (units, listed, workspace) = from_database(&root, db, extra_args, exclude)?;
            if units.is_empty() {
                // A database from another machine, a container or an old
                // checkout: its paths point elsewhere. Scan the directory.
                let hint = workspace.map_or(String::new(), |w| {
                    format!(
                        " (it was written in a dev container, where the project is {}: \
                         run ruscal inside the container to use it)",
                        w.display()
                    )
                });
                database_ignored = Some(format!(
                    "{} lists {listed} files, none of them under {}{hint}; scanning the directory instead",
                    db.display(),
                    root.display()
                ));
                from_directory(&root, extra_args, exclude)
            } else {
                container = workspace.map(|workspace| Container {
                    workspace,
                    missing_includes: missing_include_dirs(&units),
                });
                units
            }
        }
        None => from_directory(&root, extra_args, exclude),
    };
    let database = database.filter(|_| database_ignored.is_none());
    let cargo_manifest = Some(root.join("Cargo.toml")).filter(|p| p.is_file());
    let libraries = cmake_libraries(&root, exclude);
    Ok(Project {
        root,
        units,
        database,
        cargo_manifest,
        database_ignored,
        container,
        libraries,
    })
}

/// What the `CMakeLists.txt` and `*.cmake` files under the root link and
/// find, read with the root's `CMakeLists.txt` first.
fn cmake_libraries(root: &Path, exclude: &[String]) -> Vec<BuildLibrary> {
    let mut files: Vec<(String, String)> = Vec::new();
    walk_files(root, exclude, &mut |path| {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if is_cmake_file(&name)
            && let Ok(relative) = path.strip_prefix(root)
        {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            files.push((relative.to_string_lossy().replace('\\', "/"), text));
        }
    });
    files.sort_by(|a, b| (a.0 != "CMakeLists.txt", &a.0).cmp(&(b.0 != "CMakeLists.txt", &b.0)));
    cmake::libraries(&files)
}

fn from_directory(root: &Path, extra_args: &[String], exclude: &[String]) -> Vec<TuSpec> {
    let mut files = Vec::new();
    collect_sources(root, exclude, &mut files);
    files.sort();
    let mut args = vec![
        "-x".to_string(),
        "c++".to_string(),
        "-std=c++20".to_string(),
    ];
    args.push(format!("-I{}", root.display()));
    for dir in INCLUDE_DIRS {
        let public = root.join(dir);
        if public.is_dir() {
            args.push(format!("-I{}", public.display()));
        }
    }
    args.extend(extra_args.iter().cloned());
    // Libraries vcpkg installed into the project, as its CMake toolchain
    // would pass them.
    for dir in vcpkg_include_dirs(root) {
        args.push("-isystem".to_string());
        args.push(dir.display().to_string());
    }
    files
        .into_iter()
        .map(|file| {
            let mut args = args.clone();
            args.extend(private_include_dirs(root, &file).map(|d| format!("-I{}", d.display())));
            TuSpec { file, args }
        })
        .collect()
}

/// Every header below the root, relative to it, for [`include_dir_for`].
pub fn headers(root: &Path, exclude: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk_files(root, exclude, &mut |path| {
        if is_header(path)
            && let Ok(relative) = path.strip_prefix(root)
        {
            out.push(relative.to_path_buf());
        }
    });
    out.sort();
    out
}

/// For an `#include "rules/engine.hpp"` that the compiler did not find: the
/// project directory that holds `rules/engine.hpp`, nearest to `file` when
/// several do.
pub fn include_dir_for(
    root: &Path,
    headers: &[PathBuf],
    missing: &str,
    file: &Path,
) -> Option<PathBuf> {
    let missing = Path::new(missing);
    if missing.is_absolute() || missing.components().any(|c| c.as_os_str() == "..") {
        return None;
    }
    let relative_file = file.strip_prefix(root).unwrap_or(file);
    headers
        .iter()
        .filter(|h| h.ends_with(missing))
        .map(|h| {
            let depth = missing.components().count();
            let components: Vec<_> = h.components().collect();
            let base: PathBuf = components[..components.len() - depth].iter().collect();
            let near = base
                .components()
                .zip(relative_file.components())
                .take_while(|(a, b)| a == b)
                .count();
            (near, std::cmp::Reverse(base.components().count()), base)
        })
        .max()
        .map(|(_, _, base)| root.join(base))
}

/// Directory names that hold headers: `include/` at the root holds a split
/// layout's public headers, inside a module its private ones.
const INCLUDE_DIRS: &[&str] = &["include", "inc"];

/// The `include/` directories next to a source file and next to each of its
/// parent directories below the root, nearest first.
fn private_include_dirs<'a>(root: &'a Path, file: &'a Path) -> impl Iterator<Item = PathBuf> + 'a {
    file.ancestors()
        .skip(1)
        .take_while(move |dir| *dir != root && dir.starts_with(root))
        .flat_map(|dir| INCLUDE_DIRS.iter().map(move |name| dir.join(name)))
        .filter(|dir| dir.is_dir())
}

fn collect_sources(dir: &Path, exclude: &[String], out: &mut Vec<PathBuf>) {
    walk_files(dir, exclude, &mut |path| {
        if is_source(path) {
            out.push(path.to_path_buf());
        }
    });
}

/// Calls `visit` for every file below `dir`, skipping excluded directories.
/// Follows symlinked directories but enters each real directory once, so a
/// symlink loop ends.
fn walk_files(dir: &Path, exclude: &[String], visit: &mut dyn FnMut(&Path)) {
    let mut visited = std::collections::HashSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if !visited.insert(dir.canonicalize().unwrap_or_else(|_| dir.clone())) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if !is_skipped_dir(&entry.file_name().to_string_lossy(), exclude)
                    && !is_build_dir(&path)
                {
                    stack.push(path);
                }
            } else {
                visit(&path);
            }
        }
    }
}

/// `compile_commands.json` in the root, in `build/`, or else in another build
/// directory at the root (`build-debug`, `cmake-build-release`, a linter's
/// `build_sa`), preferring names that start with `build`. A vendored project
/// with a database of its own is no build directory and is passed over.
fn find_database(root: &Path) -> Option<PathBuf> {
    let preferred = [
        root.join("compile_commands.json"),
        root.join("build/compile_commands.json"),
    ];
    if let Some(found) = preferred.into_iter().find(|p| p.is_file()) {
        return Some(found);
    }
    let looks_like_build = |dir: &Path| {
        let name = dir
            .file_name()
            .map_or(String::new(), |n| n.to_string_lossy().to_lowercase());
        ["build", "out", "cmake-build"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || dir.join("CMakeCache.txt").is_file()
            || dir.join("build.ninja").is_file()
    };
    let mut others: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|dir| looks_like_build(dir))
        .map(|dir| dir.join("compile_commands.json"))
        .filter(|p| p.is_file())
        .collect();
    others.sort_by_key(|p| {
        let name = p
            .parent()
            .and_then(|d| d.file_name())
            .map(|n| n.to_string_lossy().to_string());
        (
            !name.as_deref().is_some_and(|n| n.starts_with("build")),
            name,
        )
    });
    others.into_iter().next()
}

/// Whether a directory is a build directory, whatever it is called: CMake or
/// Ninja output, or a compilation database that is a file of its own (not a
/// symlink to one elsewhere) beside no `CMakeLists.txt`. A Python virtual
/// environment (`venv/`, with its `pyvenv.cfg`) is skipped the same way.
fn is_build_dir(dir: &Path) -> bool {
    if dir.join("pyvenv.cfg").is_file() {
        return true;
    }
    let database = dir.join("compile_commands.json");
    let own_database = database
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_file())
        && !dir.join("CMakeLists.txt").exists();
    own_database
        || ["CMakeCache.txt", "build.ninja"]
            .iter()
            .any(|m| dir.join(m).is_file())
}

/// A dev container's workspace and the root it stands for: a path below
/// the first is the same path below the second.
type Rebase<'a> = Option<(&'a Path, &'a Path)>;

/// The units a compilation database lists under the root, how many entries
/// it has in all, and the dev container's workspace when its paths are
/// there, as `/workspaces/<folder>/src/main.cc`. Then that folder is the
/// root, whatever the root is called here.
fn from_database(
    root: &Path,
    db: &Path,
    extra_args: &[String],
    exclude: &[String],
) -> Result<(Vec<TuSpec>, usize, Option<PathBuf>), String> {
    let text =
        std::fs::read_to_string(db).map_err(|e| format!("cannot read {}: {e}", db.display()))?;
    let entries: Vec<Value> = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not a compilation database: {e}", db.display()))?;
    let units = database_units(root, db, &entries, None, extra_args, exclude);
    let workspace = container_workspace(&entries).filter(|_| units.is_empty());
    let units = match &workspace {
        Some(workspace) => database_units(
            root,
            db,
            &entries,
            Some((workspace, root)),
            extra_args,
            exclude,
        ),
        None => units,
    };
    Ok((units, entries.len(), workspace))
}

/// `/workspaces/<folder>` when the first entry's paths are below it.
fn container_workspace(entries: &[Value]) -> Option<PathBuf> {
    let entry = entries.first()?;
    [&entry["file"], &entry["directory"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find_map(|path| {
            let rest = Path::new(path).strip_prefix(CONTAINER_WORKSPACES).ok()?;
            match rest.components().next()? {
                Component::Normal(folder) => Some(Path::new(CONTAINER_WORKSPACES).join(folder)),
                _ => None,
            }
        })
}

/// `path`, with the dev container's workspace replaced by the root.
fn rebased(path: PathBuf, rebase: Rebase) -> PathBuf {
    match rebase
        .and_then(|(workspace, root)| path.strip_prefix(workspace).ok().map(|r| root.join(r)))
    {
        Some(local) => local,
        None => path,
    }
}

/// Include directories in the units' arguments that do not exist.
fn missing_include_dirs(units: &[TuSpec]) -> Vec<PathBuf> {
    let mut missing = BTreeSet::new();
    for unit in units {
        let mut args = unit.args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            let dir = if INCLUDE_FLAGS.contains(&arg) {
                args.next()
            } else {
                arg.strip_prefix("-I")
            };
            if let Some(dir) = dir.filter(|d| !d.is_empty() && !Path::new(d).is_dir()) {
                missing.insert(PathBuf::from(dir));
            }
        }
    }
    missing.into_iter().collect()
}

/// The units the entries list under the root, their paths read through
/// `rebase`.
fn database_units(
    root: &Path,
    db: &Path,
    entries: &[Value],
    rebase: Rebase,
    extra_args: &[String],
    exclude: &[String],
) -> Vec<TuSpec> {
    let mut units: Vec<TuSpec> = Vec::new();
    // A relative "directory" is relative to the database itself.
    let db_dir = db.parent().unwrap_or(Path::new("."));
    for entry in entries {
        let directory = rebased(
            absolute(db_dir, entry["directory"].as_str().unwrap_or(".")),
            rebase,
        );
        let Some(file) = entry["file"].as_str() else {
            continue;
        };
        let file = rebased(absolute(&directory, file), rebase);
        let file = file.canonicalize().unwrap_or(file);
        if !inside_root(root, &file, exclude) || units.iter().any(|u| u.file == file) {
            continue;
        }
        let raw: Vec<String> = if let Some(list) = entry["arguments"].as_array() {
            list.iter()
                .filter_map(|a| a.as_str().map(str::to_string))
                .collect()
        } else if let Some(command) = entry["command"].as_str() {
            shlex::split(command).unwrap_or_default()
        } else {
            continue;
        };
        let mut args = clean_arguments(&raw, &directory, &file, rebase);
        args.extend(extra_args.iter().cloned());
        units.push(TuSpec { file, args });
    }
    units.sort_by(|a, b| a.file.cmp(&b.file));
    units
}

fn inside_root(root: &Path, file: &Path, exclude: &[String]) -> bool {
    let Ok(relative) = file.strip_prefix(root) else {
        return false;
    };
    let mut components: Vec<String> = relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    components.pop(); // the file name itself
    !components.iter().any(|dir| is_skipped_dir(dir, exclude))
}

/// Drops the compiler, output and input from a compile command and makes
/// include paths absolute, read through `rebase`.
fn clean_arguments(raw: &[String], directory: &Path, file: &Path, rebase: Rebase) -> Vec<String> {
    const WITH_VALUE: &[&str] = &["-o", "-MF", "-MT", "-MQ", "-Xclang"];
    const PATH_FLAGS: &[&str] = &["-I", "-isystem", "-iquote", "-idirafter", "-include"];
    let place = |path: &str| rebased(absolute(directory, path), rebase);
    let mut out = Vec::new();
    let mut i = 1; // skip the compiler
    while i < raw.len() {
        let arg = raw[i].as_str();
        if WITH_VALUE.contains(&arg) {
            i += 2;
            continue;
        }
        if PATH_FLAGS.contains(&arg) && i + 1 < raw.len() {
            out.push(arg.to_string());
            out.push(place(&raw[i + 1]).display().to_string());
            i += 2;
            continue;
        }
        if let Some(rest) = arg.strip_prefix("-I") {
            out.push(format!("-I{}", place(rest).display()));
        } else if matches!(
            arg,
            "-c" | "-S" | "-E" | "-MD" | "-MMD" | "-M" | "-MM" | "--"
        ) || (arg.starts_with("-o") && arg.len() > 2)
        {
            // dropped
        } else if !arg.starts_with('-') && place(arg) == file {
            // the input file itself
        } else if !arg.starts_with('-') && place(arg).canonicalize().ok().as_deref() == Some(file) {
            // the input file, spelled differently
        } else {
            out.push(arg.to_string());
        }
        i += 1;
    }
    out
}

fn absolute(directory: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        directory.join(path)
    }
}

fn has_extension(path: &Path, list: &[&str]) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        list.contains(&e) || (e.len() > 1 && list.contains(&e.to_ascii_lowercase().as_str()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A project in a fresh temporary directory: `files` are (path, text).
    fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("ruscal-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().expect("has a parent")).expect("writable");
            std::fs::write(path, text).expect("writable");
        }
        root
    }

    #[test]
    fn a_database_from_elsewhere_falls_back_to_scanning() {
        // Built on Windows, then opened in WSL: no entry points into the root.
        let database = r#"[{"directory": "C:/work/app/build",
                            "command": "cl.exe /c C:/work/app/src/main.cc",
                            "file": "C:/work/app/src/main.cc"}]"#;
        let root = project(
            "stale-db",
            &[
                ("build/compile_commands.json", database),
                ("src/main.cc", "int main() { return 0; }\n"),
                ("src/UTIL.CPP", "int util() { return 1; }\n"),
            ],
        );
        let found = discover(&root, None, &[], &[]).expect("discovered");
        let _ = std::fs::remove_dir_all(&root);
        let names: Vec<String> = found
            .units
            .iter()
            .map(|u| u.file.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["UTIL.CPP", "main.cc"]);
        assert!(found.database.is_none());
        let reason = found.database_ignored.expect("says why");
        assert!(
            reason.contains("lists 1 files, none of them under"),
            "{reason}"
        );
    }

    #[test]
    fn a_database_from_a_dev_container_is_read_under_the_root() {
        // Built in a dev container, which mounts the project at
        // /workspaces/app, then opened outside it in a folder of another name.
        let database = r#"[
            {"directory": "/workspaces/app/build",
             "command": "/usr/bin/c++ -I/workspaces/app/include -isystem /workspaces/app/build/vcpkg_installed/x64-linux/include -isystem /opt/ruscal-test-container-only/include -std=c++20 -o main.o -c /workspaces/app/src/main.cc",
             "file": "/workspaces/app/src/main.cc"},
            {"directory": "/workspaces/app/build",
             "command": "/usr/bin/c++ -c ../src/util.cc",
             "file": "../src/util.cc"}]"#;
        let root = project(
            "dev-container",
            &[
                ("build/compile_commands.json", database),
                ("build/vcpkg_installed/x64-linux/include/fmt/core.h", ""),
                ("include/app.h", ""),
                ("src/main.cc", "int main() { return 0; }\n"),
                ("src/util.cc", "int util() { return 1; }\n"),
                ("src/unlisted.cc", "int unlisted() { return 2; }\n"),
            ],
        );
        let found = discover(&root, None, &[], &[]).expect("discovered");
        let _ = std::fs::remove_dir_all(&root);
        let local = |path: &str| found.root.join(path).display().to_string();
        assert!(found.database.is_some() && found.database_ignored.is_none());
        let names: Vec<String> = found
            .units
            .iter()
            .map(|u| u.file.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["main.cc", "util.cc"]);
        assert_eq!(
            found.units[0].args,
            vec![
                format!("-I{}", local("include")),
                "-isystem".to_string(),
                local("build/vcpkg_installed/x64-linux/include"),
                "-isystem".to_string(),
                "/opt/ruscal-test-container-only/include".to_string(),
                "-std=c++20".to_string(),
            ]
        );
        assert_eq!(
            found.container,
            Some(Container {
                workspace: PathBuf::from("/workspaces/app"),
                missing_includes: vec![PathBuf::from("/opt/ruscal-test-container-only/include")],
            })
        );

        // A container database whose files are not here is ignored, saying
        // where to run ruscal instead.
        let database = r#"[{"directory": "/workspaces/other/build",
                            "command": "/usr/bin/c++ -c ../src/gone.cc",
                            "file": "../src/gone.cc"}]"#;
        let root = project(
            "other-container",
            &[
                ("build/compile_commands.json", database),
                ("src/main.cc", "int main() { return 0; }\n"),
            ],
        );
        let found = discover(&root, None, &[], &[]).expect("discovered");
        let _ = std::fs::remove_dir_all(&root);
        assert!(found.container.is_none() && found.database.is_none());
        let reason = found.database_ignored.expect("says why");
        assert!(
            reason.contains("dev container, where the project is /workspaces/other"),
            "{reason}"
        );
    }

    #[test]
    fn build_directories_are_found_and_skipped_whatever_their_name() {
        let entry = |dir: &str| {
            format!(
                r#"[{{"directory": "{dir}", "command": "c++ -c ../src/a.cc", "file": "../src/a.cc"}}]"#
            )
        };
        let root = project(
            "build-dirs",
            &[
                ("src/a.cc", "int a() { return 0; }\n"),
                ("build_tools/gen.cc", "int gen() { return 0; }\n"),
                // A linter's build directory with a generated source.
                ("build_sa/compile_commands.json", &entry(".")),
                ("build_sa/generated.cc", "int g() { return 0; }\n"),
                ("build-debug/CMakeCache.txt", ""),
                ("build-debug/moc_x.cc", "int m() { return 0; }\n"),
                // A vendored project with a database of its own.
                ("extern/CMakeLists.txt", ""),
                ("extern/compile_commands.json", &entry(".")),
                ("extern/lib.cc", "int lib() { return 0; }\n"),
            ],
        );
        // Scanning skips build directories but keeps `build_tools` and the
        // vendored project.
        let scanned: Vec<String> = from_directory(&root, &[], &[])
            .iter()
            .map(|u| u.file.strip_prefix(&root).unwrap().display().to_string())
            .collect();
        assert_eq!(
            scanned,
            vec!["build_tools/gen.cc", "extern/lib.cc", "src/a.cc"]
        );
        // The vendored project's database is not taken for the project's.
        let vendored = project(
            "vendored-db",
            &[
                ("src/a.cc", "int a() { return 0; }\n"),
                ("extern/CMakeLists.txt", ""),
                ("extern/compile_commands.json", &entry(".")),
            ],
        );
        let found = find_database(&vendored);
        let _ = std::fs::remove_dir_all(&vendored);
        assert_eq!(found, None);
        // The linter's database is found, and its relative "directory" is
        // relative to the database, not to where ruscal runs.
        let found = discover(&root, None, &[], &[]).expect("discovered");
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            found
                .database
                .is_some_and(|d| d.ends_with("build_sa/compile_commands.json"))
        );
        assert_eq!(found.units.len(), 1);
        assert!(found.units[0].file.ends_with("src/a.cc"));
    }

    #[test]
    fn package_manager_directories_are_libraries() {
        let root = project(
            "packages",
            &[
                ("src/a.cc", "int a() { return 0; }\n"),
                // vcpkg checked out into the project, with a port's sources.
                ("vcpkg/.vcpkg-root", ""),
                (
                    "vcpkg/buildtrees/zlib/src/zlib.cc",
                    "int z() { return 0; }\n",
                ),
                ("vcpkg/installed/x64-windows/include/zlib.h", ""),
                // Manifest mode, at the root and in a Visual Studio build.
                ("vcpkg_installed/x64-linux/include/fmt/core.h", ""),
                ("vcpkg_installed/vcpkg/status", ""),
                (
                    "out/build/x64-debug/vcpkg_installed/x64-windows/include/spdlog/spdlog.h",
                    "",
                ),
                (
                    "out/build/x64-debug/_deps/json-src/json.cc",
                    "int j() { return 0; }\n",
                ),
            ],
        );
        let scanned: Vec<String> = from_directory(&root, &[], &[])
            .iter()
            .map(|u| u.file.strip_prefix(&root).unwrap().display().to_string())
            .collect();
        assert_eq!(scanned, vec!["src/a.cc"]);
        let includes: Vec<String> = vcpkg_include_dirs(&root)
            .iter()
            .map(|d| d.strip_prefix(&root).unwrap().display().to_string())
            .collect();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            includes,
            vec![
                "vcpkg_installed/x64-linux/include",
                "out/build/x64-debug/vcpkg_installed/x64-windows/include",
                "vcpkg/installed/x64-windows/include",
            ]
        );
        assert!(in_package_dir(
            "vcpkg_installed/x64-linux/include/fmt/core.h"
        ));
        assert!(in_package_dir("build/_deps/fmt-src/include/fmt/core.h"));
        assert!(!in_package_dir("src/vcpkg.cpp"));
        assert!(!in_package_dir("src/deps/a.hpp"));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_directories_are_scanned_once() {
        let root = project("symlinks", &[("real/a.cc", "int a() { return 0; }\n")]);
        std::os::unix::fs::symlink(root.join("real"), root.join("linked")).expect("symlink");
        std::os::unix::fs::symlink(&root, root.join("real/loop")).expect("symlink");
        let found = discover(&root, None, &[], &[]).expect("discovered");
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(found.units.len(), 1, "{:?}", found.units);
    }

    #[test]
    fn missing_includes_are_found_in_the_project() {
        let root = Path::new("/p");
        let headers: Vec<PathBuf> = [
            "a/rules/engine.hpp",
            "b/rules/engine.hpp",
            "b/util/text.hpp",
            "include/fmt/core.h",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let find =
            |missing: &str, file: &str| include_dir_for(root, &headers, missing, Path::new(file));
        assert_eq!(
            find("rules/engine.hpp", "/p/b/rules/engine.cpp"),
            Some(PathBuf::from("/p/b"))
        );
        assert_eq!(
            find("rules/engine.hpp", "/p/a/main.cpp"),
            Some(PathBuf::from("/p/a"))
        );
        assert_eq!(
            find("text.hpp", "/p/a/main.cpp"),
            Some(PathBuf::from("/p/b/util"))
        );
        assert_eq!(
            find("fmt/core.h", "/p/src/x.cc"),
            Some(PathBuf::from("/p/include"))
        );
        assert_eq!(find("vector", "/p/a/main.cpp"), None);
        assert_eq!(find("../x.hpp", "/p/a/main.cpp"), None);
    }

    #[test]
    fn cleans_compile_command() {
        let raw: Vec<String> = [
            "/usr/bin/c++",
            "-Iinc",
            "-I",
            "/abs",
            "-std=c++20",
            "-o",
            "x.o",
            "-c",
            "/p/a.cpp",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let args = clean_arguments(&raw, Path::new("/p/build"), Path::new("/p/a.cpp"), None);
        assert_eq!(args, vec!["-I/p/build/inc", "-I", "/abs", "-std=c++20"]);
    }

    #[test]
    fn classifies_files() {
        assert!(is_source(Path::new("a/b.cpp")));
        assert!(is_header(Path::new("a/b.hpp")));
        assert!(is_source(Path::new("a/b.cc")));
        assert!(is_header(Path::new("a/b.h")));
        // Case does not matter, except that `.c` is C and `.C` is C++.
        assert!(is_source(Path::new("A/B.CPP")) && is_source(Path::new("a/b.Cc")));
        assert!(is_header(Path::new("A/B.H")) && is_header(Path::new("a/b.HPP")));
        assert!(is_source(Path::new("a/b.C")) && !is_source(Path::new("a/b.c")));
        assert!(is_relevant(Path::new("a/b.cc")) && is_relevant(Path::new("a/b.h")));
        assert!(!is_relevant(Path::new("a/b.txt")));
        assert!(is_relevant(Path::new("build/compile_commands.json")));
        assert!(is_relevant(Path::new("CMakeLists.txt")));
        assert!(is_relevant(Path::new("cmake/deps.cmake")));
        assert!(is_skipped_dir(".git", &[]));
        assert!(is_skipped_dir("cmake-build-debug", &[]));
        assert!(!is_skipped_dir("core", &[]));
    }
}
