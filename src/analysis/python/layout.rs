//! Where each file belongs: its module, import name and package; source text and positions.

use super::builtins::{STDLIB, listed};
use super::*;

impl<'t> Analysis<'t> {
    pub(super) fn new(sources: &'t BTreeMap<String, Source>, declared: &'t Declared) -> Self {
        let is_package = |dir: &str| sources.contains_key(&join(dir, "__init__.py"));
        let to_dotted = |path: &str| -> String {
            let path = path.strip_suffix(".py").unwrap_or(path);
            let path = path.strip_suffix("__init__").unwrap_or(path);
            path.trim_end_matches('/').replace('/', ".")
        };
        let mut files = Vec::new();
        let mut by_relative = HashMap::new();
        let mut by_dotted: HashMap<String, FileId> = HashMap::new();
        let mut packages = HashSet::new();
        for (relative, source) in sources {
            let (dir, name) = split_file(relative);
            let is_init = name == "__init__.py";
            // The package the file is in, and the directory its top package
            // is in: import names start there.
            let mut module_dir = Some(dir);
            while let Some(d) = module_dir.filter(|d| !is_package(d)) {
                module_dir = parent_dir(d);
            }
            let (dotted, module, submodule) = match module_dir {
                Some(m) => {
                    let mut top = m;
                    while let Some(p) = parent_dir(top).filter(|p| is_package(p)) {
                        top = p;
                    }
                    let base = parent_dir(top).unwrap_or("");
                    let strip = |path: &'t str| {
                        path.strip_prefix(base)
                            .map_or(path, |p| p.trim_start_matches('/'))
                    };
                    let dotted = to_dotted(strip(relative));
                    let rest = relative[m.len()..].trim_start_matches('/');
                    let first = rest.split('/').next().unwrap_or(rest);
                    let submodule = if is_init && m == dir { "" } else { first };
                    let submodule = submodule.strip_suffix(".py").unwrap_or(submodule);
                    (
                        dotted,
                        to_dotted(strip(m)).replace('.', "/"),
                        submodule.to_string(),
                    )
                }
                None => (to_dotted(relative), String::new(), String::new()),
            };
            let id = files.len();
            if module_dir.is_some() {
                by_dotted.entry(dotted.clone()).or_insert(id);
                let parts: Vec<&str> = dotted.split('.').collect();
                packages.extend((1..parts.len()).map(|n| parts[..n].join(".")));
            }
            let package = module_dir.map(|_| match dotted.rsplit_once('.') {
                _ if is_init => dotted.clone(),
                Some((parent, _)) => parent.to_string(),
                None => String::new(),
            });
            by_relative.insert(relative.clone(), id);
            files.push(File {
                relative: relative.clone(),
                src: &source.text,
                root: source.tree.root_node(),
                init_key: format!("py:{dotted}.[module code]"),
                dotted,
                package,
                script_dir: module_dir.is_none().then(|| dir.to_string()),
                module,
                submodule,
                is_init,
                init: module_dir.map(|m| join(m, "__init__.py")),
                bindings: HashMap::new(),
                assigned: HashSet::new(),
                all: None,
                stars: Vec::new(),
            });
        }
        for (id, file) in files.iter().enumerate() {
            by_dotted.entry(to_dotted(&file.relative)).or_insert(id);
        }
        Analysis {
            declared,
            files,
            by_relative,
            by_dotted,
            packages,
            funcs: Vec::new(),
            classes: Vec::new(),
            fn_of_node: HashMap::new(),
            class_of_node: HashMap::new(),
            keys: HashSet::new(),
            overriders: HashMap::new(),
            subclasses: HashMap::new(),
            methods_by_name: HashMap::new(),
            extra_attrs: HashSet::new(),
            exported: Vec::new(),
            slot_tys: HashMap::new(),
            record: false,
            file: 0,
            frames: Vec::new(),
            owners: Vec::new(),
            facts: TuFacts::default(),
            slots: HashSet::new(),
            lambdas: HashSet::new(),
            used_inits: BTreeSet::new(),
            includes: HashSet::new(),
        }
    }

    pub(super) fn text(&self, file: FileId, node: Node) -> &'t str {
        let src: &'t str = self.files[file].src;
        src.get(node.byte_range()).unwrap_or("")
    }

    pub(super) fn loc_in(&self, file: FileId, node: Node) -> Loc {
        let p = node.start_position();
        Loc {
            file: self.files[file].relative.clone(),
            line: p.row as u32 + 1,
            column: p.column as u32 + 1,
        }
    }

    pub(super) fn loc(&self, node: Node) -> Loc {
        self.loc_in(self.file, node)
    }

    pub(super) fn library_of(&self, dotted: &str) -> String {
        let top = dotted.split('.').next().unwrap_or(dotted);
        if listed(STDLIB, top) {
            "std".to_string()
        } else {
            self.declared.library_of(dotted)
        }
    }
}

/// `a.b` → `a`; `a` → `` (`None` for the root).
fn parent_dir(dir: &str) -> Option<&str> {
    if dir.is_empty() {
        None
    } else {
        Some(dir.rsplit_once('/').map_or("", |(parent, _)| parent))
    }
}

/// `dir/name`, or `name` in the root.
fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn split_file(relative: &str) -> (&str, &str) {
    relative.rsplit_once('/').unwrap_or(("", relative))
}
