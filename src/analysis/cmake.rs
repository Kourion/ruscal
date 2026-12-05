//! Reads which libraries a CMake build uses, without running CMake: the
//! packages it finds (`find_package`, `pkg_check_modules`) and the libraries
//! it links (`target_link_libraries`, `link_libraries`).
//!
//! Variables set with `set` and `list(APPEND)`, `${PROJECT_NAME}`,
//! `${CMAKE_DL_LIBS}` and `${CMAKE_THREAD_LIBS_INIT}` are expanded, and an
//! unknown `${Foo_LIBRARIES}` stands for the package `Foo`. A generator
//! expression is read as its value, so `$<$<CONFIG:Debug>:foo>` links `foo`.
//! Conditions are not evaluated: every branch of an `if` counts. The
//! project's own targets (`add_library`, `add_executable`, and aliases of
//! them) are not libraries.
//!
//! Linked names are grouped into the libraries ruscal shows: `OpenSSL::SSL`
//! and `OpenSSL::Crypto` are both `OpenSSL`, `spdlog::spdlog` is `spdlog`,
//! and a name spelled like a `find_package` name takes that spelling.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::facts::BuildLibrary;

/// Arguments of `target_link_libraries` that are keywords, not libraries.
const LINK_KEYWORDS: &[&str] = &[
    "PRIVATE",
    "PUBLIC",
    "INTERFACE",
    "LINK_PRIVATE",
    "LINK_PUBLIC",
    "LINK_INTERFACE_LIBRARIES",
    "debug",
    "optimized",
    "general",
];

/// Namespaces that only say how a library was found, not which one it is:
/// `PkgConfig::GTK3` is `GTK3`, vcpkg's `unofficial::sqlite3::sqlite3` is
/// `sqlite3`.
const GENERIC_NAMESPACES: &[&str] = &["PkgConfig", "unofficial"];

/// Generator expressions whose value names no library to link.
const NOT_LINKED: &[&str] = &[
    "TARGET_OBJECTS",
    "TARGET_FILE",
    "TARGET_FILE_DIR",
    "TARGET_FILE_NAME",
    "TARGET_LINKER_FILE",
    "TARGET_SONAME_FILE",
    "TARGET_PDB_FILE",
    "TARGET_PROPERTY",
    "INSTALL_INTERFACE",
];

/// The libraries named by CMake files, given as (path relative to the root,
/// text) with the root's `CMakeLists.txt` first: linked libraries first, by
/// name, then packages found but never linked.
pub fn libraries(files: &[(String, String)]) -> Vec<BuildLibrary> {
    let mut build = Build::default();
    let mut globals: HashMap<String, String> = HashMap::from([
        ("CMAKE_DL_LIBS".to_string(), "dl".to_string()),
        ("CMAKE_THREAD_LIBS_INIT".to_string(), "Threads".to_string()),
    ]);
    for (k, (_, text)) in files.iter().enumerate() {
        let mut vars = globals.clone();
        build.read(text, &mut vars);
        // The root file's variables reach every subdirectory.
        if k == 0 {
            globals = vars;
        }
    }
    build.finish()
}

#[derive(Default)]
struct Build {
    packages: Vec<String>,
    /// Targets the project defines.
    own: BTreeSet<String>,
    /// `add_library(alias ALIAS target)`: alias → target.
    aliases: BTreeMap<String, String>,
    /// Library items as written, after expansion, in order.
    linked: Vec<String>,
}

impl Build {
    fn read(&mut self, text: &str, vars: &mut HashMap<String, String>) {
        for command in commands(text) {
            let args = &command.args;
            let first = || args.first().map(|a| expand(a, vars));
            match command.name.as_str() {
                "set" => {
                    let Some(name) = first() else { continue };
                    let mut values: Vec<&String> = args[1..].iter().collect();
                    if let Some(at) = values.iter().position(|a| *a == "CACHE") {
                        values.truncate(at);
                    }
                    values.retain(|a| *a != "PARENT_SCOPE");
                    let value = values
                        .iter()
                        .map(|a| expand(a, vars))
                        .collect::<Vec<_>>()
                        .join(";");
                    vars.insert(name, value);
                }
                "list" if args.len() > 2 && args[0] == "APPEND" => {
                    let name = expand(&args[1], vars);
                    let mut items: Vec<String> = vars
                        .get(&name)
                        .filter(|v| !v.is_empty())
                        .map(|v| vec![v.clone()])
                        .unwrap_or_default();
                    items.extend(args[2..].iter().map(|a| expand(a, vars)));
                    vars.insert(name, items.join(";"));
                }
                "project" => {
                    if let Some(name) = first() {
                        vars.entry("CMAKE_PROJECT_NAME".to_string())
                            .or_insert_with(|| name.clone());
                        vars.insert("PROJECT_NAME".to_string(), name);
                    }
                }
                "find_package" | "pkg_check_modules" | "pkg_search_module" => {
                    if let Some(name) = first().filter(|n| !n.is_empty()) {
                        self.packages.push(name);
                    }
                }
                "add_library" | "add_executable" => {
                    let Some(name) = first().filter(|n| !n.is_empty()) else {
                        continue;
                    };
                    if args.iter().any(|a| a == "IMPORTED") {
                        continue;
                    }
                    match args.get(1).zip(args.get(2)) {
                        Some((keyword, target)) if keyword == "ALIAS" => {
                            self.aliases.insert(name, expand(target, vars));
                        }
                        _ => {
                            self.own.insert(name);
                        }
                    }
                }
                "target_link_libraries" | "link_libraries" => {
                    let skip = usize::from(command.name == "target_link_libraries");
                    for arg in args.iter().skip(skip) {
                        for item in split_list(&expand(arg, vars)) {
                            self.linked.extend(library_items(&item));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn is_own(&self, name: &str) -> bool {
        self.own.contains(name)
            || self
                .aliases
                .get(name)
                .is_some_and(|target| self.own.contains(target))
    }

    fn finish(self) -> Vec<BuildLibrary> {
        let mut linked: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for item in &self.linked {
            if self.is_own(item) {
                continue;
            }
            let name = display_name(item, &self.packages);
            linked.entry(name).or_default().insert(item.clone());
        }
        let mut out: Vec<BuildLibrary> = linked
            .into_iter()
            .map(|(name, written)| BuildLibrary {
                name,
                linked_as: written.into_iter().collect(),
            })
            .collect();
        let packages: BTreeSet<&String> = self.packages.iter().collect();
        for package in packages {
            if !out.iter().any(|l| l.name.eq_ignore_ascii_case(package)) {
                out.push(BuildLibrary {
                    name: package.clone(),
                    linked_as: Vec::new(),
                });
            }
        }
        out
    }
}

/// The libraries one link item names, as written: none for a keyword, a
/// linker flag or a generator expression that links nothing.
fn library_items(item: &str) -> Vec<String> {
    let item = item.trim();
    if item.is_empty() || LINK_KEYWORDS.contains(&item) || item.starts_with("$ENV{") {
        return Vec::new();
    }
    if let Some(inner) = item.strip_prefix("$<").and_then(|i| i.strip_suffix('>')) {
        let Some((head, value)) = split_top(inner, ':') else {
            return Vec::new();
        };
        let values: Vec<&str> = match head {
            _ if NOT_LINKED.contains(&head) => return Vec::new(),
            // `$<LINK_LIBRARY:WHOLE_ARCHIVE,foo,bar>`
            "LINK_LIBRARY" | "LINK_GROUP" => split_all(value, ',').into_iter().skip(1).collect(),
            "IF" => split_all(value, ',').into_iter().skip(1).collect(),
            _ => vec![value],
        };
        return values
            .into_iter()
            .flat_map(split_list)
            .flat_map(|v| library_items(&v))
            .collect();
    }
    if item == "-pthread" {
        return vec!["Threads".to_string()];
    }
    if let Some(name) = item.strip_prefix("-l") {
        return vec![name.to_string()];
    }
    if item.starts_with('-') {
        return Vec::new();
    }
    let is_file = item.contains('/')
        || item.contains('\\')
        || [".so", ".a", ".lib", ".dylib", ".tbd"]
            .iter()
            .any(|ext| item.ends_with(ext) || item.contains(&format!("{ext}.")));
    if is_file && !item.contains("::") {
        let file = item.rsplit(['/', '\\']).next().unwrap_or(item);
        let stem = file.split('.').next().unwrap_or(file);
        let stem = stem
            .strip_prefix("lib")
            .filter(|s| !s.is_empty())
            .unwrap_or(stem);
        return if stem.is_empty() {
            Vec::new()
        } else {
            vec![stem.to_string()]
        };
    }
    vec![item.to_string()]
}

/// The name a linked item is shown under: its namespace (`OpenSSL::SSL` is
/// `OpenSSL`), spelled like a `find_package` name when one matches either
/// part (`SQLite::SQLite3` is `SQLite3` after `find_package(SQLite3)`). A
/// package's component targets without a namespace belong to the package:
/// `opencv_core` is `OpenCV`, `boost_system` is `Boost`.
fn display_name(item: &str, packages: &[String]) -> String {
    let mut parts: Vec<&str> = item.split("::").filter(|p| !p.is_empty()).collect();
    while parts.len() > 1 && GENERIC_NAMESPACES.contains(&parts[0]) {
        parts.remove(0);
    }
    for part in &parts {
        if let Some(package) = packages.iter().find(|p| p.eq_ignore_ascii_case(part)) {
            return package.clone();
        }
    }
    if let [part] = parts.as_slice() {
        let lower = part.to_ascii_lowercase();
        let component_of = |package: &&String| {
            lower
                .strip_prefix(&package.to_ascii_lowercase())
                .and_then(|rest| rest.strip_prefix(['_', '-']))
                .is_some_and(|component| !component.is_empty())
        };
        if let Some(package) = packages.iter().find(component_of) {
            return package.clone();
        }
    }
    parts.first().map_or(item, |p| p).to_string()
}

/// One command of a CMake file: its name in lowercase and its arguments,
/// unquoted.
struct Command {
    name: String,
    args: Vec<String>,
}

/// The commands of a CMake file, without comments.
fn commands(text: &str) -> Vec<Command> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'#' {
            i = skip_comment(text, i);
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let name = text[start..i].to_ascii_lowercase();
            let mut j = i;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            if bytes.get(j) == Some(&b'(') {
                let (args, end) = arguments(text, j + 1);
                out.push(Command { name, args });
                i = end;
            }
        } else if c == b'"' {
            // A stray string outside a command.
            i = quoted(text, i + 1).1;
        } else {
            i += 1;
        }
    }
    out
}

/// The arguments from `start` (just after the opening parenthesis) to the
/// matching closing one, and the position after it.
fn arguments(text: &str, start: usize) -> (Vec<String>, usize) {
    let bytes = text.as_bytes();
    let mut args = Vec::new();
    let mut depth = 0;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'#' => i = skip_comment(text, i),
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                i += 1;
                if depth == 0 {
                    return (args, i);
                }
                depth -= 1;
            }
            b'"' => {
                let (value, end) = quoted(text, i + 1);
                args.push(value);
                i = end;
            }
            b'[' if bracket_open(text, i).is_some() => {
                let (value, end) = bracket(text, i);
                args.push(value);
                i = end;
            }
            _ => {
                let begin = i;
                // A generator expression may hold parentheses-free text up
                // to its closing `>`; stop at whitespace and parentheses.
                while i < bytes.len()
                    && !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b'(' | b')')
                {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                args.push(text[begin..i.min(bytes.len())].to_string());
            }
        }
    }
    (args, i)
}

/// A quoted argument from `start` (after the opening quote): its value and
/// the position after the closing quote.
fn quoted(text: &str, start: usize) -> (String, usize) {
    let mut value = String::new();
    let mut chars = text[start..].char_indices();
    while let Some((k, c)) = chars.next() {
        match c {
            '"' => return (value, start + k + 1),
            '\\' => match chars.next() {
                Some((_, '\n')) => {}
                Some((_, 'n')) => value.push('\n'),
                Some((_, 't')) => value.push('\t'),
                Some((_, other)) => value.push(other),
                None => break,
            },
            _ => value.push(c),
        }
    }
    (value, text.len())
}

/// The number of `=` in a bracket opening `[==[` at `at`, if there is one.
fn bracket_open(text: &str, at: usize) -> Option<usize> {
    let rest = text[at..].strip_prefix('[')?;
    let equals = rest.bytes().take_while(|&b| b == b'=').count();
    (rest.as_bytes().get(equals) == Some(&b'[')).then_some(equals)
}

/// A bracket argument `[=[…]=]` at `at`: its value and the position after it.
fn bracket(text: &str, at: usize) -> (String, usize) {
    let equals = bracket_open(text, at).unwrap_or(0);
    let start = at + equals + 2;
    let close = format!("]{}]", "=".repeat(equals));
    match text[start..].find(&close) {
        Some(k) => (text[start..start + k].to_string(), start + k + close.len()),
        None => (text[start..].to_string(), text.len()),
    }
}

/// The position after a comment at `at`: to the end of the line, or past a
/// bracket comment `#[[…]]`.
fn skip_comment(text: &str, at: usize) -> usize {
    if bracket_open(text, at + 1).is_some() {
        return bracket(text, at + 1).1;
    }
    text[at..].find('\n').map_or(text.len(), |k| at + k + 1)
}

/// `text` with `${NAME}` replaced, innermost first. An unknown
/// `${Foo_LIBRARIES}` (or `_LIBS`, `_LIBRARY`, `_LIB`, `_LINK_LIBRARIES`)
/// becomes `Foo`; other unknown variables become nothing.
fn expand(text: &str, vars: &HashMap<String, String>) -> String {
    const LIBRARY_SUFFIXES: &[&str] =
        &["_LINK_LIBRARIES", "_LIBRARIES", "_LIBRARY", "_LIBS", "_LIB"];
    let mut text = text.to_string();
    for _ in 0..16 {
        let Some(open) = text.rfind("${") else { break };
        let Some(length) = text[open..].find('}') else {
            break;
        };
        let name = &text[open + 2..open + length];
        let value = match vars.get(name) {
            Some(value) => value.clone(),
            None => LIBRARY_SUFFIXES
                .iter()
                .find_map(|suffix| name.strip_suffix(suffix))
                .filter(|package| !package.is_empty())
                .unwrap_or_default()
                .to_string(),
        };
        text.replace_range(open..open + length + 1, &value);
    }
    text
}

/// A CMake list split at its `;`, except inside generator expressions.
fn split_list(text: &str) -> Vec<String> {
    split_all(text, ';')
        .into_iter()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// `text` split at every `separator` outside generator expressions.
fn split_all(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    let mut previous = '\0';
    for (k, c) in text.char_indices() {
        match c {
            '<' if previous == '$' => depth += 1,
            '>' if depth > 0 => depth -= 1,
            c if c == separator && depth == 0 => {
                parts.push(&text[start..k]);
                start = k + c.len_utf8();
            }
            _ => {}
        }
        previous = c;
    }
    parts.push(&text[start..]);
    parts
}

/// `text` split at the first `separator` outside generator expressions.
fn split_top(text: &str, separator: char) -> Option<(&str, &str)> {
    let first = split_all(text, separator).into_iter().next()?;
    let rest = text.get(first.len() + separator.len_utf8()..)?;
    Some((first, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(files: &[&str]) -> Vec<(String, Vec<String>)> {
        let files: Vec<(String, String)> = files
            .iter()
            .enumerate()
            .map(|(k, text)| (format!("{k}/CMakeLists.txt"), text.to_string()))
            .collect();
        libraries(&files)
            .into_iter()
            .map(|l| (l.name, l.linked_as))
            .collect()
    }

    fn names(files: &[&str]) -> Vec<String> {
        read(files).into_iter().map(|(name, _)| name).collect()
    }

    #[test]
    fn find_package_names_are_read() {
        let cmake =
            "find_package(Threads REQUIRED)\nFIND_PACKAGE( ZLIB 1.2 )\n# find_package(Nope)\n";
        assert_eq!(names(&[cmake]), vec!["Threads", "ZLIB"]);
    }

    #[test]
    fn linked_libraries_are_read_and_grouped() {
        let root = r#"
            cmake_minimum_required(VERSION 3.20)
            project(app CXX)
            find_package(OpenSSL REQUIRED)
            find_package(SQLite3 REQUIRED)
            find_package(Boost REQUIRED COMPONENTS system filesystem)
            find_package(Doxygen)   # found, never linked
            find_package(OpenCV CONFIG REQUIRED)
            set(EXTRA_LIBS uuid ${CMAKE_DL_LIBS})
            list(APPEND EXTRA_LIBS "-lrt")
            add_library(app_core STATIC core/a.cpp)
            add_library(app::core ALIAS app_core)
            add_library(Vendor::blob UNKNOWN IMPORTED)
            add_executable(${PROJECT_NAME} main.cpp)
            target_link_libraries(${PROJECT_NAME}
                PRIVATE
                    app::core app_core            # our own targets
                    Threads::Threads spdlog::spdlog
                    OpenSSL::SSL OpenSSL::Crypto
                    SQLite::SQLite3
                    Boost::system Boost::filesystem boost_regex
                    opencv_core opencv_imgproc
                    PkgConfig::GTK3
                    $<$<PLATFORM_ID:Linux>:atomic>
                    $<TARGET_OBJECTS:app_core>
                    $<BUILD_INTERFACE:fmt::fmt-header-only>
                    Vendor::blob
                    /opt/lib/libfoo.so.2
                    ${CURL_LIBRARIES}
                    ${EXTRA_LIBS}
                    -Wl,--as-needed
                    debug dbg_helper optimized fast_helper)
            #[[ target_link_libraries(app PRIVATE commented_out) ]]
        "#;
        let sub =
            "target_link_libraries(tool PUBLIC ${PROJECT_NAME} m)\nadd_executable(tool t.cpp)";
        let found = read(&[root, sub]);
        let linked: Vec<&str> = found
            .iter()
            .filter(|(_, written)| !written.is_empty())
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(
            linked,
            vec![
                "Boost",
                "CURL",
                "GTK3",
                "OpenCV",
                "OpenSSL",
                "SQLite3",
                "Threads",
                "Vendor",
                "atomic",
                "dbg_helper",
                "dl",
                "fast_helper",
                "fmt",
                "foo",
                "m",
                "rt",
                "spdlog",
                "uuid",
            ]
        );
        let written = |name: &str| {
            found
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, w)| w.clone())
                .unwrap_or_default()
        };
        assert_eq!(written("OpenSSL"), vec!["OpenSSL::Crypto", "OpenSSL::SSL"]);
        assert_eq!(written("SQLite3"), vec!["SQLite::SQLite3"]);
        assert_eq!(written("OpenCV"), vec!["opencv_core", "opencv_imgproc"]);
        assert_eq!(
            written("Boost"),
            vec!["Boost::filesystem", "Boost::system", "boost_regex"]
        );
        assert_eq!(written("dl"), vec!["dl"]);
        // Packages found but never linked come last, without links.
        assert_eq!(
            found.last().map(|(n, w)| (n.as_str(), w.len())),
            Some(("Doxygen", 0))
        );
    }

    #[test]
    fn arguments_are_split_like_cmake() {
        let parsed = commands(
            "set(A \"x y\" [=[raw ) text]=] b\\ c) # trailing\nmessage(STATUS \"(not a command)\")\n",
        );
        let set: Vec<&str> = parsed[0].args.iter().map(String::as_str).collect();
        assert_eq!(set, vec!["A", "x y", "raw ) text", "b\\ c"]);
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            split_list("a;$<$<CONFIG:Debug>:b;c>;d"),
            vec!["a", "$<$<CONFIG:Debug>:b;c>", "d"]
        );
        assert_eq!(library_items("$<$<CONFIG:Debug>:b;c>"), vec!["b", "c"]);
        assert_eq!(library_items("$<LINK_LIBRARY:WHOLE_ARCHIVE,x>"), vec!["x"]);
        assert!(library_items("$<INSTALL_INTERFACE:x>").is_empty());
    }
}
