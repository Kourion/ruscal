//! Reads which libraries a Python project declares, and which library an
//! import belongs to.
//!
//! Three files in the root declare libraries: `pyproject.toml` (`[project]`
//! dependencies and optional dependencies, `[dependency-groups]` and
//! `[tool.uv]` dev, override and constraint dependencies), `uv.lock` (the
//! dependencies of the project's own packages, those with an `editable` or
//! `virtual` source) and `uv.toml` (dev, override and constraint
//! dependencies). Where they disagree, every library any of them names
//! counts, with what each file says about it. `[build-system]` requirements
//! build the project; they are not libraries it uses.
//!
//! A library is declared under its distribution name (`PyYAML`) and imported
//! under a module name (`yaml`). They match when equal after normalising case
//! and `-`, `_`, `.`; when the distribution only adds a `python-`/`py`
//! prefix or a `-python` suffix (`python-dateutil` is `dateutil`); or
//! through a few well-known aliases (`sklearn` is `scikit-learn`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use super::facts::BuildLibrary;

/// Module names whose distributions are named otherwise, normalised.
const ALIASES: &[(&str, &str)] = &[
    ("attr", "attrs"),
    ("bs4", "beautifulsoup4"),
    (
        "cv2",
        "opencv-python opencv-python-headless opencv-contrib-python",
    ),
    ("dns", "dnspython"),
    ("git", "gitpython"),
    ("grpc", "grpcio"),
    ("pil", "pillow"),
    ("skimage", "scikit-image"),
    ("sklearn", "scikit-learn"),
];

const UV_KEYS: [&str; 3] = [
    "dev-dependencies",
    "override-dependencies",
    "constraint-dependencies",
];

/// The libraries a Python project declares.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Declared {
    /// Sorted by name. `linked_as` lists where and how each is declared:
    /// `pyproject.toml: requests>=2.31`.
    pub libraries: Vec<BuildLibrary>,
}

/// Reads the dependency files in `root`.
pub fn read(root: &Path) -> Declared {
    let read_toml = |name: &str| -> Option<toml::Table> {
        let path = root.join(name);
        let text = std::fs::read_to_string(&path).ok()?;
        text.parse::<toml::Table>()
            .map_err(|e| crate::warn!("cannot read {}: {e}", path.display()))
            .ok()
    };
    let mut collector = Collector::default();
    if let Some(table) = read_toml("pyproject.toml") {
        let file = "pyproject.toml";
        if let Some(name) = dig(&table, &["project", "name"]).and_then(|n| n.as_str()) {
            collector.own.insert(normalize(name));
        }
        collector.requirements(dig(&table, &["project", "dependencies"]), file);
        for groups in [
            dig(&table, &["project", "optional-dependencies"]),
            dig(&table, &["dependency-groups"]),
        ] {
            // Entries such as `{ include-group = "test" }` name no library.
            for list in groups
                .and_then(|g| g.as_table())
                .into_iter()
                .flat_map(|g| g.values())
            {
                collector.requirements(Some(list), file);
            }
        }
        for key in UV_KEYS {
            collector.requirements(dig(&table, &["tool", "uv", key]), file);
        }
    }
    if let Some(table) = read_toml("uv.lock") {
        collector.uv_lock(&table);
    }
    if let Some(table) = read_toml("uv.toml") {
        for key in UV_KEYS {
            collector.requirements(table.get(key), "uv.toml");
        }
    }
    Declared {
        libraries: collector.finish(),
    }
}

impl Declared {
    /// The library a module of no project file and outside the standard
    /// library belongs to: the declared one, else its top-level package
    /// (`numpy` for `numpy.linalg`).
    pub fn library_of(&self, module: &str) -> String {
        let declared = |name: &str| {
            let wanted = normalize(name);
            self.libraries
                .iter()
                .find(|l| normalize(&l.name) == wanted)
                .map(|l| l.name.clone())
        };
        let parts: Vec<&str> = module.split('.').collect();
        if let Some(name) = (1..=parts.len())
            .rev()
            .find_map(|n| declared(&parts[..n].join(".")))
        {
            return name;
        }
        let top = normalize(parts[0]);
        let aliased = ALIASES.iter().filter(|(alias, _)| *alias == top);
        if let Some(name) = aliased
            .flat_map(|(_, names)| names.split_whitespace())
            .find_map(declared)
        {
            return name;
        }
        for library in &self.libraries {
            let name = normalize(&library.name);
            let stems = ["python-", "py-", "py"]
                .iter()
                .filter_map(|p| name.strip_prefix(p).filter(|rest| rest.len() >= 2))
                .chain(
                    ["-python", "-py"]
                        .iter()
                        .filter_map(|s| name.strip_suffix(s)),
                );
            if name == top || stems.into_iter().any(|stem| stem == top) {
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

/// Libraries by normalised name, with the spelling first seen and every
/// declaration.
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
        let list = list.and_then(|l| l.as_array()).into_iter().flatten();
        for spec in list.filter_map(|v| v.as_str()) {
            if let Some(name) = requirement_name(spec) {
                self.add(name, format!("{file}: {}", spec.trim()));
            }
        }
    }

    fn uv_lock(&mut self, table: &toml::Table) {
        let packages: Vec<&toml::Table> = match table.get("package") {
            Some(toml::Value::Array(list)) => list.iter().filter_map(|p| p.as_table()).collect(),
            _ => Vec::new(),
        };
        let name_of = |p: &toml::Table| p.get("name").and_then(|n| n.as_str()).map(normalize);
        let versions: HashMap<String, &str> = packages
            .iter()
            .filter_map(|p| Some((name_of(p)?, p.get("version")?.as_str()?)))
            .collect();
        for package in packages {
            let source = package.get("source").and_then(|s| s.as_table());
            if !source.is_some_and(|s| s.contains_key("editable") || s.contains_key("virtual")) {
                continue;
            }
            self.own.extend(name_of(package));
            let mut lists: Vec<&toml::Value> = package.get("dependencies").into_iter().collect();
            for key in ["optional-dependencies", "dev-dependencies"] {
                if let Some(toml::Value::Table(groups)) = package.get(key) {
                    lists.extend(groups.values());
                }
            }
            for entry in lists.into_iter().filter_map(|l| l.as_array()).flatten() {
                if let Some(name) = entry.get("name").and_then(|n| n.as_str()) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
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
        };
        assert_eq!(declared.library_of("yaml"), "PyYAML");
        assert_eq!(declared.library_of("sklearn.linear_model"), "scikit-learn");
        assert_eq!(declared.library_of("dateutil.parser"), "python-dateutil");
        assert_eq!(declared.library_of("serial"), "pyserial");
        assert_eq!(declared.library_of("ruamel.yaml"), "ruamel.yaml");
        assert_eq!(declared.library_of("cv2"), "opencv-python-headless");
        assert_eq!(declared.library_of("numpy.linalg"), "numpy");
    }
}
