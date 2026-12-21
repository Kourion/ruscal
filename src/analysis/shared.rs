//! Library headers shared between translation units.
//!
//! The units of a project include much the same standard and library
//! headers, and clang reads each of them, function bodies and all, once per
//! unit. ruscal needs only their declarations: a call into a library is a
//! library call, and a function value handed to one is tracked where it is
//! handed over. So the headers the project includes with `<…>` from outside
//! its own directories are precompiled once per set of arguments, with
//! function bodies skipped, and every unit with those arguments is parsed on
//! top of that ([`super::extract::Extractor::precompile`]).
//!
//! This module decides what to precompile, keeps the files and knows no
//! libclang.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::facts::TuSpec;
use super::project;

/// Fewer units than this gain nothing: building a shared header costs about
/// as much as parsing one unit.
pub const MIN_UNITS: usize = 2;

/// Flags followed by an include directory, joined or as the next argument.
const INCLUDE_FLAGS: &[&str] = &["-I", "-isystem", "-iquote", "-idirafter"];
/// Flags that put a file in front of the unit, where the shared header goes.
const FORCED_INCLUDES: &[&str] = &["-include", "-imacros"];

/// Units that can share one header.
#[derive(Debug, PartialEq)]
pub struct Group {
    /// The arguments to precompile with: the units' arguments without the
    /// include directories that hold project files.
    pub args: Vec<String>,
    /// Indexes of the units, into the list given to [`groups`].
    pub units: Vec<usize>,
}

/// Groups `units` by the arguments a shared header would be built with.
/// Units that put their own file in front (`-include`) are in no group.
pub fn groups(root: &Path, units: &[&TuSpec]) -> Vec<Group> {
    let mut by_args: BTreeMap<Vec<String>, Vec<usize>> = BTreeMap::new();
    for (i, unit) in units.iter().enumerate() {
        if let Some(args) = shared_args(root, &unit.args) {
            by_args.entry(args).or_default().push(i);
        }
    }
    by_args
        .into_iter()
        .map(|(args, units)| Group { args, units })
        .collect()
}

/// `args` without the include directories that hold project files, which
/// must never end up in a shared header; `None` for a unit that forces an
/// include of its own.
fn shared_args(root: &Path, args: &[String]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if FORCED_INCLUDES.iter().any(|flag| arg.starts_with(flag)) {
            return None;
        }
        if let Some(flag) = INCLUDE_FLAGS.iter().find(|flag| arg.starts_with(**flag)) {
            let (dir, width) = if arg.len() == flag.len() {
                (args.get(i + 1).map(String::as_str).unwrap_or_default(), 2)
            } else {
                (&arg[flag.len()..], 1)
            };
            if !in_project(root, Path::new(dir)) {
                out.extend(args[i..(i + width).min(args.len())].iter().cloned());
            }
            i += width;
            continue;
        }
        out.push(args[i].clone());
        i += 1;
    }
    Some(out)
}

/// Whether `path` is a project file or directory: below the root and
/// outside the package managers' directories, as the extractor tells
/// project files.
pub fn in_project(root: &Path, path: &Path) -> bool {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    path.strip_prefix(root).is_ok_and(|relative| {
        !project::in_package_dir(&relative.to_string_lossy().replace('\\', "/"))
    })
}

/// The headers that `files` include with `<…>`, in the order first seen,
/// except the project's own (`project_headers`, relative to the root). A
/// header included after a `#define` or `#undef` in the same file is left
/// out too: the file may be configuring it, and the shared header is read
/// before the file.
pub fn library_headers(files: &[PathBuf], project_headers: &[PathBuf]) -> Vec<String> {
    let mut seen = Vec::new();
    let mut configured = HashSet::new();
    for file in files {
        if let Ok(text) = std::fs::read_to_string(file) {
            scan(&text, &mut seen, &mut configured);
        }
    }
    let mut kept = HashSet::new();
    seen.into_iter()
        .filter(|name| {
            let path = Path::new(name.as_str());
            !configured.contains(name)
                && !path.is_absolute()
                && !path.components().any(|c| c.as_os_str() == "..")
                && !project_headers.iter().any(|h| h.ends_with(path))
                && kept.insert(name.clone())
        })
        .collect()
}

/// Adds the `<…>` includes of `text` to `seen`, and to `configured` those
/// that follow a macro definition other than an include guard.
fn scan(text: &str, seen: &mut Vec<String>, configured: &mut HashSet<String>) {
    let mut defines = false;
    let mut previous: (&str, &str) = ("", "");
    let mut here = HashSet::new();
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix('#') else {
            continue;
        };
        let rest = rest.trim_start();
        let directive_len = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let (directive, operand) = rest.split_at(directive_len);
        let operand = operand.trim();
        let name = operand
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()
            .unwrap_or_default();
        match directive {
            "include" => {
                if let Some(header) = operand
                    .strip_prefix('<')
                    .and_then(|r| r.split_once('>'))
                    .map(|(header, _)| header.trim())
                    .filter(|header| !header.is_empty())
                {
                    // Included before the definition, it is not configured.
                    if here.insert(header) && defines {
                        configured.insert(header.to_string());
                    }
                    if !seen.iter().any(|s| s == header) {
                        seen.push(header.to_string());
                    }
                }
            }
            "define" => {
                let guard = match previous {
                    ("ifndef", guarded) => guarded == name,
                    ("if", condition) => condition.contains("defined") && condition.contains(name),
                    _ => false,
                };
                defines |= !guard;
            }
            "undef" => defines = true,
            _ => {}
        }
        previous = (directive, if directive == "if" { operand } else { name });
    }
}

/// The text of a header that includes `headers`, each only where clang
/// finds it with the group's arguments.
pub fn header_text(headers: &[String]) -> String {
    let mut text = String::from("// Library headers ruscal reads once for every file.\n");
    for header in headers {
        text.push_str(&format!(
            "#if __has_include(<{header}>)\n#include <{header}>\n#endif\n"
        ));
    }
    text
}

/// One shared header to build.
pub struct Job {
    pub args: Vec<String>,
    pub headers: Vec<String>,
    /// Where the header's text goes.
    pub source: PathBuf,
    /// Where the precompiled header goes.
    pub output: PathBuf,
}

impl Job {
    fn remove(&self) {
        let _ = std::fs::remove_file(&self.source);
        let _ = std::fs::remove_file(&self.output);
    }
}

/// Precompiles a header: `(source, args, output)`.
pub type Precompile<'a> = dyn FnMut(&Path, &[String], &Path) -> Result<(), String> + 'a;

/// Builds `job` with `precompile(source, args, output)`. When the headers
/// do not precompile together, leaves out those that fail, found by
/// halving the list. Returns the headers in the precompiled header, if any.
pub fn build(job: &Job, precompile: &mut Precompile<'_>) -> Option<Vec<String>> {
    let written: std::cell::RefCell<Option<Vec<String>>> = std::cell::RefCell::new(None);
    let mut attempt = |headers: &[String]| -> bool {
        let ok = std::fs::write(&job.source, header_text(headers)).is_ok()
            && match precompile(&job.source, &job.args, &job.output) {
                Ok(()) => true,
                Err(error) => {
                    crate::debug!("library headers do not precompile: {error}");
                    false
                }
            };
        if ok {
            *written.borrow_mut() = Some(headers.to_vec());
        }
        ok
    };
    let kept = usable(&job.headers, &mut attempt);
    if kept.is_empty() {
        return None;
    }
    let current = written.borrow().as_ref() == Some(&kept);
    if !current && !attempt(&kept) {
        return None;
    }
    if kept.len() < job.headers.len() {
        let left_out: Vec<&String> = job.headers.iter().filter(|h| !kept.contains(h)).collect();
        crate::debug!(
            "left out of the shared header, as they do not precompile: {}",
            left_out
                .iter()
                .map(|h| format!("<{h}>"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Some(kept)
}

/// The largest part of `headers` that `works` accepts, found by halving:
/// all of them if it accepts them together, else the parts of either half,
/// as long as it accepts those together.
fn usable(headers: &[String], works: &mut dyn FnMut(&[String]) -> bool) -> Vec<String> {
    if headers.is_empty() || works(headers) {
        return headers.to_vec();
    }
    if headers.len() == 1 {
        return Vec::new();
    }
    let (first, second) = headers.split_at(headers.len() / 2);
    let mut kept = usable(first, works);
    let rest = usable(second, works);
    if kept.is_empty() {
        return rest;
    }
    if rest.is_empty() {
        return kept;
    }
    kept.extend(rest);
    if works(&kept) { kept } else { Vec::new() }
}

/// The shared headers of one analysis session, in a directory of its own
/// that goes when the session does.
pub struct Store {
    dir: PathBuf,
    /// Per set of arguments: the headers asked for and the precompiled
    /// header, or `None` where it could not be built.
    built: HashMap<Vec<String>, (Vec<String>, Option<Job>)>,
    files: usize,
}

impl Store {
    pub fn new() -> Self {
        static SESSIONS: AtomicUsize = AtomicUsize::new(0);
        let n = SESSIONS.fetch_add(1, Ordering::Relaxed);
        Store {
            dir: std::env::temp_dir().join(format!("ruscal-shared-{}-{n}", std::process::id())),
            built: HashMap::new(),
            files: 0,
        }
    }

    /// The precompiled header for units with `args`.
    pub fn get(&self, args: &[String]) -> Option<&Path> {
        self.built
            .get(args)
            .and_then(|(_, job)| job.as_ref())
            .map(|job| job.output.as_path())
    }

    /// A job for `args` and `headers`, unless one was built or tried for
    /// them already.
    pub fn job(&mut self, args: &[String], headers: &[String]) -> Option<Job> {
        if self
            .built
            .get(args)
            .is_some_and(|(asked, _)| asked == headers)
        {
            return None;
        }
        std::fs::create_dir_all(&self.dir).ok()?;
        self.files += 1;
        Some(Job {
            args: args.to_vec(),
            headers: headers.to_vec(),
            source: self.dir.join(format!("shared-{}.hpp", self.files)),
            output: self.dir.join(format!("shared-{}.pch", self.files)),
        })
    }

    /// Records the outcome of `job`; the header it replaces goes. clang
    /// checks the header's text whenever it reads the precompiled header,
    /// so that stays as long as the precompiled header does.
    pub fn finish(&mut self, job: Job, built: bool) {
        let asked = job.headers.clone();
        let (args, kept) = if built {
            (job.args.clone(), Some(job))
        } else {
            job.remove();
            (job.args, None)
        };
        if let Some((_, Some(old))) = self.built.insert(args, (asked, kept)) {
            old.remove();
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn project_include_directories_stay_out_of_the_shared_arguments() {
        let root =
            std::env::temp_dir().join(format!("ruscal-test-shared-args-{}", std::process::id()));
        std::fs::create_dir_all(root.join("include")).unwrap();
        std::fs::create_dir_all(root.join("vcpkg_installed/x64-linux/include")).unwrap();
        let root = root.canonicalize().unwrap();
        let r = root.display();
        let args = vec![
            "-std=c++20".to_string(),
            format!("-I{r}/include"),
            "-isystem".to_string(),
            format!("{r}/vcpkg_installed/x64-linux/include"),
            "-isystem".to_string(),
            format!("{r}/include"),
            "-I/opt/lib/include".to_string(),
            "-DNDEBUG".to_string(),
        ];
        assert_eq!(
            shared_args(&root, &args).unwrap(),
            vec![
                "-std=c++20".to_string(),
                "-isystem".to_string(),
                format!("{r}/vcpkg_installed/x64-linux/include"),
                "-I/opt/lib/include".to_string(),
                "-DNDEBUG".to_string(),
            ]
        );
        assert_eq!(shared_args(&root, &strings(&["-include", "pch.hpp"])), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn units_group_by_their_shared_arguments() {
        let root = Path::new("/nonexistent-ruscal-root");
        let unit = |file: &str, args: &[&str]| TuSpec {
            file: PathBuf::from(file),
            args: strings(args),
        };
        let a = unit("/r/a.cpp", &["-std=c++20", "-I/nonexistent-ruscal-root/a"]);
        let b = unit("/r/b.cpp", &["-std=c++20", "-I/nonexistent-ruscal-root/b"]);
        let c = unit("/r/c.cpp", &["-std=c++17"]);
        let d = unit("/r/d.cpp", &["-std=c++20", "-includeforced.hpp"]);
        assert_eq!(
            groups(root, &[&a, &b, &c, &d]),
            vec![
                Group {
                    args: strings(&["-std=c++17"]),
                    units: vec![2]
                },
                Group {
                    args: strings(&["-std=c++20"]),
                    units: vec![0, 1]
                },
            ]
        );
    }

    #[test]
    fn library_headers_leave_out_project_and_configured_headers() {
        let mut seen = Vec::new();
        let mut configured = HashSet::new();
        scan(
            "#ifndef APP_H\n#define APP_H\n#include <vector>\n#  include <net/socket.hpp>\n\
             #include \"local.hpp\"\n#include_next <stdio.h>\n#define JSON_DIAGNOSTICS 1\n\
             #include <nlohmann/json.hpp>\n#include <vector>\n#endif\n",
            &mut seen,
            &mut configured,
        );
        assert_eq!(
            seen,
            strings(&["vector", "net/socket.hpp", "nlohmann/json.hpp"])
        );
        assert_eq!(configured, HashSet::from(["nlohmann/json.hpp".to_string()]));

        let dir =
            std::env::temp_dir().join(format!("ruscal-test-shared-scan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.cpp");
        std::fs::write(
            &file,
            "#if !defined(A_H)\n#define A_H\n#include <map>\n#include <app/net/socket.hpp>\n\
             #include <../x.h>\n#endif\n",
        )
        .unwrap();
        let headers = library_headers(&[file], &[PathBuf::from("include/app/net/socket.hpp")]);
        assert_eq!(headers, strings(&["map"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headers_that_do_not_precompile_are_left_out() {
        let headers = strings(&["a", "bad", "c", "d", "e"]);
        let mut tried = 0;
        let mut works = |set: &[String]| {
            tried += 1;
            !set.iter().any(|h| h == "bad")
        };
        assert_eq!(usable(&headers, &mut works), strings(&["a", "c", "d", "e"]));
        assert!(tried <= 8, "{tried} attempts");

        // Two headers that fail only together: neither half alone fails,
        // so the combination is tried and refused.
        let mut clash =
            |set: &[String]| !(set.contains(&"a".to_string()) && set.contains(&"e".to_string()));
        assert_eq!(usable(&headers, &mut clash), Vec::<String>::new());
    }

    #[test]
    fn a_build_keeps_the_headers_that_precompile() {
        let dir =
            std::env::temp_dir().join(format!("ruscal-test-shared-build-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let job = Job {
            args: strings(&["-std=c++20"]),
            headers: strings(&["vector", "broken.h", "map"]),
            source: dir.join("s.hpp"),
            output: dir.join("s.pch"),
        };
        let mut last = String::new();
        let kept = build(&job, &mut |source, _, output| {
            last = std::fs::read_to_string(source).unwrap();
            if last.contains("broken.h") {
                Err("broken".into())
            } else {
                std::fs::write(output, "pch").map_err(|e| e.to_string())
            }
        });
        assert_eq!(kept, Some(strings(&["vector", "map"])));
        assert!(
            last.contains("<vector>") && last.contains("<map>"),
            "{last}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
