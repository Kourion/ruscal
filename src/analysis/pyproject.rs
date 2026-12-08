//! Reads which libraries a Python project declares, and which library an
//! import belongs to.
//!
//! Three files in the root declare libraries:
//! - `pyproject.toml`: `[project] dependencies` and `optional-dependencies`,
//!   `[dependency-groups]`, `[tool.uv]` `dev-dependencies`,
//!   `override-dependencies` and `constraint-dependencies`, Poetry's
//!   `[tool.poetry]` dependency tables and PDM's `dev-dependencies`; and the
//!   same in the `pyproject.toml` of every uv workspace member;
//! - `uv.lock`: the dependencies, optional dependencies and development
//!   groups of the project's own packages (those uv installs from the
//!   project: `source = { editable = … }` or `{ virtual = … }`);
//! - `uv.toml`: its `dev-dependencies`, `override-dependencies` and
//!   `constraint-dependencies`.
//!
//! The files should agree. Where they do not, every library any of them names
//! counts, each with what every file says about it. `[build-system]`
//! requirements are tools for building the project, not libraries it uses.
//!
//! A library is declared under its distribution name (`PyYAML`) and imported
//! under a module name (`yaml`). What the project's virtual environment has
//! installed says which module belongs to which distribution (the
//! `*.dist-info/RECORD` files). Without one, names match when they are equal
//! after normalising case and `-`, `_`, `.`; when the distribution only adds
//! a `python-`/`py` prefix or a `-python`/`-binary` suffix
//! (`python-dateutil` is `dateutil`, `pyserial` is `serial`); or through a
//! short list of aliases (`sklearn` is `scikit-learn`, `cv2` is
//! `opencv-python`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::facts::BuildLibrary;

/// Module names whose distributions are named otherwise, normalised.
const ALIASES: &[(&str, &[&str])] = &[
    ("attr", &["attrs"]),
    ("bs4", &["beautifulsoup4"]),
    ("crypto", &["pycryptodome", "pycrypto"]),
    ("cryptodome", &["pycryptodomex"]),
    (
        "cv2",
        &[
            "opencv-python",
            "opencv-python-headless",
            "opencv-contrib-python",
            "opencv-contrib-python-headless",
        ],
    ),
    ("dns", &["dnspython"]),
    ("fitz", &["pymupdf"]),
    ("gi", &["pygobject"]),
    ("git", &["gitpython"]),
    ("google-protobuf", &["protobuf"]),
    ("grpc", &["grpcio"]),
    ("mysqldb", &["mysqlclient"]),
    ("pil", &["pillow"]),
    ("pkg-resources", &["setuptools"]),
    ("pythoncom", &["pywin32"]),
    ("skimage", &["scikit-image"]),
    ("sklearn", &["scikit-learn"]),
    ("telegram", &["python-telegram-bot"]),
    ("websocket", &["websocket-client"]),
    ("win32api", &["pywin32"]),
    ("win32con", &["pywin32"]),
    ("wx", &["wxpython"]),
];

/// What a Python project declares and has installed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Declared {
    /// Declared libraries, sorted by name. `linked_as` lists where and how
    /// each is declared: `pyproject.toml: requests>=2.31`.
    pub libraries: Vec<BuildLibrary>,
    /// Module name (`yaml`, `google.protobuf`) → the distribution installed
    /// in the project's virtual environment that provides it (`PyYAML`).
    installed: HashMap<String, String>,
}

/// Reads the dependency files in `root` and the project's virtual
/// environment.
pub fn read(root: &Path) -> Declared {
    let mut collector = Collector::default();
    let read_toml = |path: &Path| -> Option<toml::Table> {
        let text = std::fs::read_to_string(path).ok()?;
        match text.parse::<toml::Table>() {
            Ok(table) => Some(table),
            Err(e) => {
                crate::warn!("cannot read {}: {e}", path.display());
                None
            }
        }
    };
    if let Some(table) = read_toml(&root.join("pyproject.toml")) {
        collector.pyproject(&table, "pyproject.toml");
        let members = strings(dig(&table, &["tool", "uv", "workspace", "members"]));
        let excluded = strings(dig(&table, &["tool", "uv", "workspace", "exclude"]));
        for member in workspace_members(root, &members, &excluded) {
            let file = member.join("pyproject.toml");
            if let Some(table) = read_toml(&file) {
                let label = file
                    .strip_prefix(root)
                    .unwrap_or(&file)
                    .to_string_lossy()
                    .replace('\\', "/");
                collector.pyproject(&table, &label);
            }
        }
    }
    if let Some(table) = read_toml(&root.join("uv.lock")) {
        collector.uv_lock(&table);
    }
    if let Some(table) = read_toml(&root.join("uv.toml")) {
        for key in [
            "dev-dependencies",
            "override-dependencies",
            "constraint-dependencies",
        ] {
            collector.requirements(table.get(key), "uv.toml");
        }
    }
    Declared {
        libraries: collector.finish(),
        installed: installed(root),
    }
}

impl Declared {
    /// The library a module of no project file and outside the standard
    /// library belongs to: the declared one, else the installed distribution
    /// that provides it, else its top-level package (`numpy` for
    /// `numpy.linalg`).
    pub fn library_of(&self, module: &str) -> String {
        let parts: Vec<&str> = module.split('.').collect();
        let prefixes: Vec<String> = (1..=parts.len())
            .rev()
            .map(|n| parts[..n].join("."))
            .collect();
        let declared = |name: &str| {
            let wanted = normalize(name);
            self.libraries
                .iter()
                .find(|l| normalize(&l.name) == wanted)
                .map(|l| l.name.clone())
        };
        if let Some(distribution) = prefixes.iter().find_map(|p| self.installed.get(p)) {
            return declared(distribution).unwrap_or_else(|| distribution.clone());
        }
        if let Some(name) = prefixes.iter().find_map(|p| declared(p)) {
            return name;
        }
        let top = normalize(parts[0]);
        let two = prefixes
            .get(prefixes.len().saturating_sub(2))
            .map(|p| normalize(p))
            .unwrap_or_default();
        for (alias, distributions) in ALIASES {
            if (*alias == top || *alias == two)
                && let Some(name) = distributions.iter().find_map(|d| declared(d))
            {
                return name;
            }
        }
        for library in &self.libraries {
            if stems(&normalize(&library.name)).contains(&top) {
                return library.name.clone();
            }
        }
        parts[0].to_string()
    }
}

/// A distribution name as PEP 503 compares them: lower case, with runs of
/// `-`, `_` and `.` as one `-`.
pub fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut separator = false;
    for c in name.trim().chars() {
        if matches!(c, '-' | '_' | '.') {
            separator = true;
            continue;
        }
        if separator && !out.is_empty() {
            out.push('-');
        }
        separator = false;
        out.extend(c.to_lowercase());
    }
    out
}

/// A normalised distribution name and what it reads as without a
/// `python-`/`py` prefix or a `-python`, `-py` or `-binary` suffix.
fn stems(name: &str) -> Vec<String> {
    let mut out = vec![name.to_string()];
    for prefix in ["python-", "py-", "py"] {
        if let Some(rest) = name.strip_prefix(prefix)
            && rest.len() >= 2
        {
            out.push(rest.to_string());
        }
    }
    for suffix in ["-python", "-py", "-binary"] {
        if let Some(rest) = name.strip_suffix(suffix) {
            out.push(rest.to_string());
        }
    }
    out
}

/// The distribution a PEP 508 requirement names: `requests` in
/// `requests[socks]>=2.31; python_version >= "3.9"`.
pub fn requirement_name(text: &str) -> Option<&str> {
    let text = text.trim();
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(text.len());
    let name = &text[..end];
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        .then_some(name)
}

/// Libraries by normalised name, in the order first declared, with the
/// spelling first seen and every declaration.
#[derive(Default)]
struct Collector {
    libraries: BTreeMap<String, (String, Vec<String>)>,
    /// The project's own distributions, normalised.
    own: HashSet<String>,
}

impl Collector {
    fn add(&mut self, name: &str, declared_as: String) {
        let entry = self
            .libraries
            .entry(normalize(name))
            .or_insert_with(|| (name.to_string(), Vec::new()));
        if !entry.1.contains(&declared_as) {
            entry.1.push(declared_as);
        }
    }

    /// Requirement strings (`["requests>=2.31", …]`) from `file`.
    fn requirements(&mut self, list: Option<&toml::Value>, file: &str) {
        for spec in strings(list) {
            if let Some(name) = requirement_name(&spec) {
                self.add(name, format!("{file}: {}", spec.trim()));
            }
        }
    }

    /// A table of requirement lists (`[project.optional-dependencies]`,
    /// `[dependency-groups]`). Entries that are tables, such as
    /// `{ include-group = "test" }`, name no library.
    fn groups(&mut self, table: Option<&toml::Value>, file: &str) {
        if let Some(toml::Value::Table(groups)) = table {
            for list in groups.values() {
                self.requirements(Some(list), file);
            }
        }
    }

    fn pyproject(&mut self, table: &toml::Table, file: &str) {
        for name in [
            dig(table, &["project", "name"]),
            dig(table, &["tool", "poetry", "name"]),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(name) = name.as_str() {
                self.own.insert(normalize(name));
            }
        }
        self.requirements(dig(table, &["project", "dependencies"]), file);
        self.groups(dig(table, &["project", "optional-dependencies"]), file);
        self.groups(dig(table, &["dependency-groups"]), file);
        for key in [
            "dev-dependencies",
            "override-dependencies",
            "constraint-dependencies",
        ] {
            self.requirements(dig(table, &["tool", "uv", key]), file);
        }
        self.groups(dig(table, &["tool", "pdm", "dev-dependencies"]), file);
        // Poetry: `name = "^2.31"` or `name = { version = "^2.31", … }`.
        let mut poetry = vec![
            dig(table, &["tool", "poetry", "dependencies"]),
            dig(table, &["tool", "poetry", "dev-dependencies"]),
        ];
        if let Some(toml::Value::Table(groups)) = dig(table, &["tool", "poetry", "group"]) {
            poetry.extend(groups.values().map(|g| g.get("dependencies")));
        }
        for list in poetry.into_iter().flatten() {
            let Some(list) = list.as_table() else {
                continue;
            };
            for (name, value) in list {
                if name.eq_ignore_ascii_case("python") {
                    continue;
                }
                let version = match value {
                    toml::Value::String(v) => Some(v.as_str()),
                    toml::Value::Table(t) => t.get("version").and_then(|v| v.as_str()),
                    _ => None,
                };
                let text = match version {
                    Some(v) => format!("{file}: {name} {v}"),
                    None => format!("{file}: {name}"),
                };
                self.add(name, text);
            }
        }
    }

    fn uv_lock(&mut self, table: &toml::Table) {
        let packages: Vec<&toml::Table> = match table.get("package") {
            Some(toml::Value::Array(list)) => list.iter().filter_map(|p| p.as_table()).collect(),
            _ => Vec::new(),
        };
        let name_of = |p: &toml::Table| p.get("name").and_then(|n| n.as_str()).map(str::to_string);
        let versions: HashMap<String, String> = packages
            .iter()
            .filter_map(|p| {
                let version = p.get("version").and_then(|v| v.as_str())?;
                Some((normalize(&name_of(p)?), version.to_string()))
            })
            .collect();
        let members: HashSet<String> = strings(dig(table, &["manifest", "members"]))
            .iter()
            .map(|m| normalize(m))
            .collect();
        let own: Vec<&toml::Table> = packages
            .iter()
            .copied()
            .filter(|p| {
                let source = p.get("source").and_then(|s| s.as_table());
                source.is_some_and(|s| s.contains_key("editable") || s.contains_key("virtual"))
                    || name_of(p).is_some_and(|n| members.contains(&normalize(&n)))
            })
            .collect();
        for package in &own {
            if let Some(name) = name_of(package) {
                self.own.insert(normalize(&name));
            }
        }
        for package in own {
            let mut lists: Vec<&toml::Value> = Vec::new();
            lists.extend(package.get("dependencies"));
            for key in ["optional-dependencies", "dev-dependencies"] {
                if let Some(toml::Value::Table(groups)) = package.get(key) {
                    lists.extend(groups.values());
                }
            }
            lists.extend(dig(package, &["metadata", "requires-dist"]));
            if let Some(toml::Value::Table(groups)) = dig(package, &["metadata", "requires-dev"]) {
                lists.extend(groups.values());
            }
            for list in lists {
                let Some(list) = list.as_array() else {
                    continue;
                };
                for entry in list {
                    let Some(name) = entry.get("name").and_then(|n| n.as_str()) else {
                        continue;
                    };
                    let text = match versions.get(&normalize(name)) {
                        Some(version) => format!("uv.lock: {name} {version}"),
                        None => format!("uv.lock: {name}"),
                    };
                    self.add(name, text);
                }
            }
        }
    }

    fn finish(self) -> Vec<BuildLibrary> {
        let mut libraries: Vec<BuildLibrary> = self
            .libraries
            .into_iter()
            .filter(|(normalized, _)| !self.own.contains(normalized))
            .map(|(_, (name, linked_as))| BuildLibrary { name, linked_as })
            .collect();
        libraries.sort_by_key(|library| library.name.to_lowercase());
        libraries
    }
}

/// The value at a path of keys.
fn dig<'t>(table: &'t toml::Table, path: &[&str]) -> Option<&'t toml::Value> {
    let (first, rest) = path.split_first()?;
    let mut value = table.get(*first)?;
    for key in rest {
        value = value.as_table()?.get(*key)?;
    }
    Some(value)
}

/// The strings of an array; nothing for anything else.
fn strings(value: Option<&toml::Value>) -> Vec<String> {
    match value {
        Some(toml::Value::Array(list)) => list
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// The directories of a uv workspace's members: `members` are paths
/// relative to the root, where a component may hold `*` and `?`.
fn workspace_members(root: &Path, members: &[String], excluded: &[String]) -> Vec<PathBuf> {
    let expand = |patterns: &[String]| -> Vec<PathBuf> {
        let mut out = Vec::new();
        for pattern in patterns {
            let mut dirs = vec![root.to_path_buf()];
            for component in pattern.split('/').filter(|c| !c.is_empty() && *c != ".") {
                let mut next = Vec::new();
                for dir in &dirs {
                    if !component.contains(['*', '?']) {
                        next.push(dir.join(component));
                        continue;
                    }
                    let Ok(entries) = std::fs::read_dir(dir) else {
                        continue;
                    };
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if entry.path().is_dir() && wildcard(component, &name) {
                            next.push(entry.path());
                        }
                    }
                }
                dirs = next;
            }
            out.extend(dirs.into_iter().filter(|d| d != root && d.is_dir()));
        }
        out.sort();
        out.dedup();
        out
    };
    let excluded = expand(excluded);
    expand(members)
        .into_iter()
        .filter(|m| !excluded.contains(m))
        .collect()
}

/// Whether `name` matches `pattern`, where `*` stands for any run of
/// characters and `?` for one.
fn wildcard(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if let Some((sp, sn)) = star {
            p = sp + 1;
            n = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// Module name → distribution, from the `*.dist-info` directories of the
/// virtual environments in the root (`.venv/`, `venv/`, any directory with a
/// `pyvenv.cfg`). A top-level name two distributions provide, such as the
/// namespace package `google`, is left out; their second-level names
/// (`google.protobuf`) stay.
fn installed(root: &Path) -> HashMap<String, String> {
    let mut provided: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return HashMap::new();
    };
    let environments: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|dir| dir.join("pyvenv.cfg").is_file())
        .collect();
    for environment in environments {
        for site in site_packages(&environment) {
            let Ok(entries) = std::fs::read_dir(&site) else {
                continue;
            };
            for entry in entries.flatten() {
                let dir = entry.path();
                if !dir.extension().is_some_and(|e| e == "dist-info") {
                    continue;
                }
                let Some(distribution) = distribution_name(&dir) else {
                    continue;
                };
                for module in provided_modules(&dir) {
                    let names = provided.entry(module).or_default();
                    if !names.contains(&distribution) {
                        names.push(distribution.clone());
                    }
                }
            }
        }
    }
    provided
        .into_iter()
        .filter_map(|(module, names)| match <[String; 1]>::try_from(names) {
            Ok([only]) => Some((module, only)),
            Err(_) => None,
        })
        .collect()
}

/// `lib/python3.x/site-packages` (and `lib64/…`) on Linux and macOS,
/// `Lib/site-packages` on Windows.
fn site_packages(environment: &Path) -> Vec<PathBuf> {
    let mut out = vec![environment.join("Lib/site-packages")];
    for lib in ["lib", "lib64"] {
        if let Ok(entries) = std::fs::read_dir(environment.join(lib)) {
            out.extend(entries.flatten().map(|e| e.path().join("site-packages")));
        }
    }
    out.retain(|dir| dir.is_dir());
    out.sort();
    out.dedup();
    out
}

/// The `Name:` in a dist-info's `METADATA`, else the name in the directory's
/// name (`PyYAML-6.0.1.dist-info`).
fn distribution_name(dir: &Path) -> Option<String> {
    if let Ok(text) = std::fs::read_to_string(dir.join("METADATA")) {
        for line in text.lines() {
            if line.is_empty() {
                break;
            }
            if let Some(name) = line.strip_prefix("Name:") {
                return Some(name.trim().to_string());
            }
        }
    }
    let stem = dir.file_stem()?.to_string_lossy().to_string();
    Some(stem.split('-').next().unwrap_or(&stem).to_string())
}

/// The modules a distribution installs: its `top_level.txt`, else the
/// top-level packages and modules its `RECORD` lists, with the second level
/// of namespace packages (directories without `__init__.py`).
fn provided_modules(dir: &Path) -> Vec<String> {
    if let Ok(text) = std::fs::read_to_string(dir.join("top_level.txt")) {
        let names: Vec<String> = text
            .lines()
            .map(|l| l.trim().replace('/', "."))
            .filter(|l| !l.is_empty())
            .collect();
        if !names.is_empty() {
            return names;
        }
    }
    let Ok(record) = std::fs::read_to_string(dir.join("RECORD")) else {
        return Vec::new();
    };
    let paths: Vec<&str> = record
        .lines()
        .filter_map(|line| line.split(',').next())
        .filter(|p| !p.is_empty())
        .collect();
    let module = |file: &str| -> Option<String> {
        let (stem, extension) = file.split_once('.')?;
        matches!(extension.rsplit('.').next(), Some("py" | "so" | "pyd")).then(|| stem.to_string())
    };
    let mut out: Vec<String> = Vec::new();
    for path in &paths {
        let parts: Vec<&str> = path.split('/').collect();
        let first = parts[0];
        if first.starts_with("..")
            || first.ends_with(".dist-info")
            || first.ends_with(".data")
            || first == "__pycache__"
        {
            continue;
        }
        let name = match parts.len() {
            1 => module(first),
            _ => Some(first.to_string()),
        };
        let Some(name) = name else { continue };
        if !out.contains(&name) {
            out.push(name.clone());
        }
        let namespace = parts.len() > 2
            && !paths
                .iter()
                .any(|p| *p == format!("{first}/__init__.py").as_str());
        if namespace {
            let second = if parts.len() == 2 {
                module(parts[1])
            } else {
                Some(parts[1].to_string())
            };
            if let Some(second) = second.filter(|s| s != "__pycache__") {
                let dotted = format!("{name}.{second}");
                if !out.contains(&dotted) {
                    out.push(dotted);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("ruscal-test-py-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("writable");
            std::fs::write(path, text).expect("writable");
        }
        root
    }

    fn names(declared: &Declared) -> Vec<&str> {
        declared.libraries.iter().map(|l| l.name.as_str()).collect()
    }

    #[test]
    fn normalises_and_reads_requirement_names() {
        assert_eq!(normalize("PyYAML"), "pyyaml");
        assert_eq!(normalize("ruamel.yaml"), "ruamel-yaml");
        assert_eq!(normalize("typing__Extensions"), "typing-extensions");
        assert_eq!(
            requirement_name("requests[socks] >= 2.31 ; python_version >= '3.9'"),
            Some("requests")
        );
        assert_eq!(requirement_name("zope.interface>5"), Some("zope.interface"));
        assert_eq!(requirement_name("pkg @ https://x/y.whl"), Some("pkg"));
        assert_eq!(requirement_name("-e ."), None);
        assert!(wildcard("pack*", "packages") && wildcard("a?c", "abc") && !wildcard("a*", "ba"));
    }

    #[test]
    fn the_three_files_add_up() {
        // pyproject says requests and PyYAML; the lock is older and also has
        // httpx; uv.toml constrains urllib3. All four are libraries.
        let root = project(
            "superset",
            &[
                (
                    "pyproject.toml",
                    r#"[project]
name = "pantry"
dependencies = ["requests>=2.31", "PyYAML>=6"]
[project.optional-dependencies]
fast = ["orjson>=3", "pantry[cli]"]
[dependency-groups]
dev = ["pytest>=8", { include-group = "lint" }]
lint = ["ruff"]
[build-system]
requires = ["hatchling"]
[tool.uv]
dev-dependencies = ["mypy"]
"#,
                ),
                (
                    "uv.lock",
                    r#"version = 1
requires-python = ">=3.11"

[[package]]
name = "pantry"
version = "0.1.0"
source = { editable = "." }
dependencies = [
    { name = "httpx" },
    { name = "pyyaml" },
    { name = "requests" },
]

[package.optional-dependencies]
fast = [{ name = "orjson" }]

[package.dev-dependencies]
dev = [{ name = "pytest" }]

[package.metadata]
requires-dist = [{ name = "requests", specifier = ">=2.31" }]

[[package]]
name = "requests"
version = "2.32.3"
source = { registry = "https://pypi.org/simple" }
dependencies = [{ name = "certifi" }]

[[package]]
name = "certifi"
version = "2024.8.30"
source = { registry = "https://pypi.org/simple" }
"#,
                ),
                ("uv.toml", "constraint-dependencies = [\"urllib3<2\"]\n"),
            ],
        );
        let declared = read(&root);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            names(&declared),
            vec![
                "httpx", "mypy", "orjson", "pytest", "PyYAML", "requests", "ruff", "urllib3"
            ]
        );
        let requests = &declared.libraries[5];
        assert_eq!(
            requests.linked_as,
            vec!["pyproject.toml: requests>=2.31", "uv.lock: requests 2.32.3"]
        );
        // Neither the project itself, nor a library only the lock's other
        // packages need, nor the build backend.
        assert!(
            !names(&declared)
                .iter()
                .any(|n| ["pantry", "certifi", "hatchling"].contains(n))
        );
    }

    #[test]
    fn poetry_pdm_and_workspace_members_declare_libraries_too() {
        let root = project(
            "poetry",
            &[
                (
                    "pyproject.toml",
                    r#"[tool.poetry]
name = "app"
[tool.poetry.dependencies]
python = "^3.11"
numpy = "^2"
rich = { version = "^13", optional = true }
[tool.poetry.group.test.dependencies]
hypothesis = "*"
[tool.pdm.dev-dependencies]
lint = ["black"]
[tool.uv.workspace]
members = ["packages/*"]
exclude = ["packages/skipped"]
"#,
                ),
                (
                    "packages/core/pyproject.toml",
                    "[project]\nname = \"core\"\ndependencies = [\"attrs\"]\n",
                ),
                (
                    "packages/skipped/pyproject.toml",
                    "[project]\nname = \"skipped\"\ndependencies = [\"left-out\"]\n",
                ),
                (
                    "packages/web/pyproject.toml",
                    "[project]\nname = \"web\"\ndependencies = [\"core\", \"flask\"]\n",
                ),
            ],
        );
        let declared = read(&root);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            names(&declared),
            vec!["attrs", "black", "flask", "hypothesis", "numpy", "rich"]
        );
        let flask = declared.libraries.iter().find(|l| l.name == "flask");
        assert_eq!(
            flask.map(|l| l.linked_as.clone()),
            Some(vec!["packages/web/pyproject.toml: flask".to_string()])
        );
    }

    #[test]
    fn imports_find_their_distribution() {
        let declared = Declared {
            libraries: [
                "PyYAML",
                "scikit-learn",
                "python-dateutil",
                "pyserial",
                "ruamel.yaml",
                "opencv-python-headless",
            ]
            .iter()
            .map(|n| BuildLibrary {
                name: n.to_string(),
                linked_as: Vec::new(),
            })
            .collect(),
            installed: HashMap::new(),
        };
        assert_eq!(declared.library_of("yaml"), "PyYAML");
        assert_eq!(declared.library_of("sklearn.linear_model"), "scikit-learn");
        assert_eq!(declared.library_of("dateutil.parser"), "python-dateutil");
        assert_eq!(declared.library_of("serial"), "pyserial");
        assert_eq!(declared.library_of("ruamel.yaml"), "ruamel.yaml");
        assert_eq!(declared.library_of("cv2"), "opencv-python-headless");
        assert_eq!(declared.library_of("numpy.linalg"), "numpy");
    }

    #[test]
    fn a_virtual_environment_says_which_distribution_installs_a_module() {
        let root = project(
            "venv",
            &[
                ("pyproject.toml", "[project]\ndependencies = [\"PyYAML\"]\n"),
                (".venv/pyvenv.cfg", "home = /usr/bin\n"),
                (
                    ".venv/lib/python3.12/site-packages/PyYAML-6.0.1.dist-info/METADATA",
                    "Metadata-Version: 2.1\nName: PyYAML\nVersion: 6.0.1\n\nbody\n",
                ),
                (
                    ".venv/lib/python3.12/site-packages/PyYAML-6.0.1.dist-info/RECORD",
                    "yaml/__init__.py,sha256=x,1\n_yaml/__init__.py,sha256=x,1\nPyYAML-6.0.1.dist-info/RECORD,,\n",
                ),
                (
                    ".venv/lib/python3.12/site-packages/protobuf-5.0.dist-info/RECORD",
                    "google/protobuf/__init__.py,,\ngoogle/protobuf/message.py,,\n",
                ),
                (
                    ".venv/lib/python3.12/site-packages/google_auth-2.0.dist-info/RECORD",
                    "google/auth/__init__.py,,\n",
                ),
                (
                    ".venv/lib/python3.12/site-packages/six-1.16.0.dist-info/RECORD",
                    "six.py,,\n__pycache__/six.cpython-312.pyc,,\n",
                ),
            ],
        );
        let declared = read(&root);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(declared.library_of("yaml"), "PyYAML");
        assert_eq!(declared.library_of("_yaml"), "PyYAML");
        assert_eq!(declared.library_of("six"), "six");
        assert_eq!(declared.library_of("google.protobuf.message"), "protobuf");
        assert_eq!(declared.library_of("google.auth"), "google_auth");
        assert_eq!(declared.library_of("google"), "google");
    }
}
