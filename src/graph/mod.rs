//! The graph thread: turns analysed programs and view requests into
//! laid-out scenes for the UI.
//!
//! Module group:
//! - `views`  decides what a view shows (nodes, edges, inspector details)
//! - `layout` positions boxes and routes edges, knowing nothing else
//! - `labels` finds free spots for the call-count labels on the routes
//! - `cycles` finds circular dependencies between modules and files
//!
//! This file runs the loop: it keeps the latest program and the latest
//! request (view and options), rebuilds the scene whenever either changes,
//! and forwards the analysis status (busy / failed) without rebuilding. It
//! also places what is not laid out as a graph: the tags inside boxes and
//! the utility modules and libraries in the corner.

mod cycles;
mod labels;
mod layout;
mod views;

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Instant, SystemTime};

use crossbeam_channel::{Receiver, Sender, select};

use crate::debug;
use crate::model::{AnalysisEvent, Program};
use crate::scene::{NodeRole, Panel, Request, Scene, Tag, ViewOptions, ViewRequest};

/// Starts the graph thread. `notify` is called after every scene sent, so
/// the UI can wake up.
pub fn spawn(
    analysis: Receiver<AnalysisEvent>,
    requests: Receiver<Request>,
    scenes: Sender<Arc<Scene>>,
    notify: impl Fn() + Send + 'static,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("graph".into())
        .spawn(move || {
            let mut state = State::default();
            send(&scenes, &notify, state.placeholder());
            loop {
                let mut changed = select! {
                    recv(analysis) -> event => match event {
                        Ok(event) => state.apply(event),
                        Err(_) => return,
                    },
                    recv(requests) -> request => match request {
                        Ok(request) => state.request(request),
                        Err(_) => return,
                    },
                };
                // Coalesce whatever else is already queued.
                while let Ok(event) = analysis.try_recv() {
                    changed = changed.max(state.apply(event));
                }
                while let Ok(request) = requests.try_recv() {
                    changed = changed.max(state.request(request));
                }
                let scene = match changed {
                    Change::Nothing => continue,
                    Change::Status => state.restamp(),
                    Change::Scene => state.rebuild(),
                };
                send(&scenes, &notify, scene);
            }
        })
        .expect("spawn graph thread")
}

fn send(scenes: &Sender<Arc<Scene>>, notify: &impl Fn(), scene: Scene) {
    if scenes.send(Arc::new(scene)).is_ok() {
        notify();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Change {
    Nothing,
    Status,
    Scene,
}

#[derive(Default)]
struct State {
    program: Option<Arc<Program>>,
    updated: Option<SystemTime>,
    request: ViewRequest,
    options: ViewOptions,
    busy: Option<String>,
    failure: Option<String>,
    last: Option<Scene>,
}

impl State {
    fn apply(&mut self, event: AnalysisEvent) -> Change {
        match event {
            AnalysisEvent::Started { reason } => {
                self.busy = Some(reason);
                Change::Status
            }
            AnalysisEvent::Finished(program) => {
                self.program = Some(program);
                self.updated = Some(SystemTime::now());
                self.busy = None;
                self.failure = None;
                Change::Scene
            }
            AnalysisEvent::Failed(message) => {
                self.busy = None;
                self.failure = Some(message);
                Change::Status
            }
        }
    }

    fn request(&mut self, request: Request) -> Change {
        if request.view == self.request && request.options == self.options && self.last.is_some() {
            return Change::Nothing;
        }
        self.request = request.view;
        self.options = request.options;
        Change::Scene
    }

    fn rebuild(&mut self) -> Scene {
        let Some(program) = self.program.clone() else {
            return self.placeholder();
        };
        let started = Instant::now();
        let mut scene = compose(&program, &self.request, &self.options);
        self.stamp(&mut scene);
        debug!(
            "scene '{}': {} nodes, {} edges in {:.1} ms",
            scene.title,
            scene.nodes.len(),
            scene.edges.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
        if scene.view != self.request {
            debug!("request resolved to {:?}", scene.view);
            self.request = scene.view.clone();
        }
        self.last = Some(scene.clone());
        scene
    }

    /// The last scene with fresh status.
    fn restamp(&mut self) -> Scene {
        let mut scene = self.last.clone().unwrap_or_else(|| self.placeholder());
        self.stamp(&mut scene);
        scene
    }

    fn stamp(&self, scene: &mut Scene) {
        scene.status.busy = self.busy.is_some();
        scene.status.updated = self.updated;
        scene.status.message = match (&self.busy, &self.failure) {
            (Some(reason), _) => format!("analysing: {reason}"),
            (None, Some(failure)) => format!("analysis failed: {failure}"),
            (None, None) => String::new(),
        };
    }

    fn placeholder(&self) -> Scene {
        let mut scene = Scene {
            view: self.request.clone(),
            title: "ruscal".into(),
            description: "Waiting for the first analysis to finish.".into(),
            ..Scene::default()
        };
        self.stamp(&mut scene);
        if self.program.is_none() && self.failure.is_none() {
            scene.status.busy = true;
            if scene.status.message.is_empty() {
                scene.status.message = "analysing…".into();
            }
        }
        scene
    }
}

/// Builds the view and lays it out. Used by the graph thread and for
/// one-shot exports.
///
/// Every box of a view gets the same size (the largest one's), so boxes line
/// up on the layout grid; each kind of call in an edge becomes its own strand
/// running parallel to the others.
pub fn compose(program: &Program, request: &ViewRequest, options: &ViewOptions) -> Scene {
    let mut view = views::build(program, request, options);
    let graph = view.corner_from;
    let tag_row = if view.scene.nodes[..graph].iter().any(|n| !n.tags.is_empty()) {
        views::TAG_ROW
    } else {
        0.0
    };
    let mut cell = view.scene.nodes[..graph]
        .iter()
        .fold([0.0f32, 0.0f32], |acc, n| {
            [acc[0].max(n.size[0]), acc[1].max(n.size[1])]
        });
    cell[1] += tag_row;
    for node in &mut view.scene.nodes[..graph] {
        node.size = cell;
    }
    let blocks = view.scene.nodes[..graph]
        .iter()
        .zip(&view.placements)
        .map(|(node, placement)| layout::Block {
            size: node.size,
            band: match placement.band {
                views::Band::First => layout::Band::First,
                views::Band::Middle => layout::Band::Middle,
                views::Band::Last => layout::Band::Last,
            },
            order: placement.order,
        })
        .collect();
    let input = layout::Input {
        blocks,
        edges: view.scene.edges.iter().map(|e| (e.from, e.to)).collect(),
        flow: match view.direction {
            views::Direction::TopDown => layout::Flow::Down,
            views::Direction::LeftRight => layout::Flow::Right,
        },
    };
    let output = layout::layout(&input);
    crate::debug!(
        "layout '{}': {} crossings drawn, {} in the layer order",
        view.scene.title,
        layout::count_crossings(&output.routes),
        output.crossings
    );
    let mut scene = view.scene;
    for (node, center) in scene.nodes.iter_mut().zip(output.centers) {
        node.center = center;
    }
    for (edge, route) in scene.edges.iter_mut().zip(output.routes) {
        let count = edge.strands.len() as f32;
        for (k, strand) in edge.strands.iter_mut().enumerate() {
            let offset = (k as f32 - (count - 1.0) / 2.0) * STRAND_SPACING;
            strand.points = layout::parallel(&route, offset);
        }
        edge.points = route;
    }
    let sizes: Vec<Option<[f32; 2]>> = scene
        .edges
        .iter()
        .map(|e| (e.total() > 1).then(|| labels::size(e.total().to_string().len())))
        .collect();
    let boxes: Vec<[f32; 4]> = scene.nodes[..graph]
        .iter()
        .map(|n| {
            let [w, h] = n.size;
            [
                n.center[0] - w / 2.0,
                n.center[1] - h / 2.0,
                n.center[0] + w / 2.0,
                n.center[1] + h / 2.0,
            ]
        })
        .collect();
    let routes: Vec<Vec<[f32; 2]>> = scene.edges.iter().map(|e| e.points.clone()).collect();
    for (edge, label) in scene
        .edges
        .iter_mut()
        .zip(labels::place(&routes, &sizes, &boxes))
    {
        edge.label = label;
    }
    for node in &mut scene.nodes[..graph] {
        place_tags(node);
    }
    scene.tag_row = tag_row;
    scene.size = place_corner(&mut scene, graph, output.size);
    scene.cycles = cycles::find(program, options);
    scene
}

/// Tags go in a row along the bottom of their box, left to right; a "+N"
/// tag stands in for those that do not fit.
fn place_tags(node: &mut crate::scene::Node) {
    if node.tags.is_empty() {
        return;
    }
    let [w, h] = node.size;
    let left = node.center[0] - w / 2.0 + 12.0;
    let right = node.center[0] + w / 2.0 - 8.0;
    let bottom = node.center[1] + h / 2.0 - 5.0;
    let top = bottom - views::TAG_HEIGHT;
    let tags = std::mem::take(&mut node.tags);
    let mut placed: Vec<Tag> = Vec::new();
    let mut x = left;
    for (i, tag) in tags.iter().enumerate() {
        let width = views::tag_width(&tag.label, tag.include_only);
        if x + width <= right {
            placed.push(Tag {
                rect: [x, top, x + width, bottom],
                ..tag.clone()
            });
            x += width + views::TAG_GAP;
            continue;
        }
        // Make room for "+N" by taking back tags until it fits.
        let mut hidden = tags.len() - i;
        loop {
            let label = format!("+{hidden}");
            let width = views::tag_width(&label, false);
            let start = placed.last().map_or(left, |t| t.rect[2] + views::TAG_GAP);
            if start + width <= right || placed.is_empty() {
                let rest: Vec<&str> = tags[tags.len() - hidden..]
                    .iter()
                    .map(|t| t.label.as_str())
                    .collect();
                placed.push(Tag {
                    label,
                    kind: tags[tags.len() - hidden].kind,
                    include_only: false,
                    tooltip: format!("also: {}", rest.join(", ")),
                    rect: [start, top, start + width, bottom],
                });
                break;
            }
            placed.pop();
            hidden += 1;
        }
        break;
    }
    node.tags = placed;
}

/// Puts the utility modules and libraries (nodes from `from` on) into framed
/// panels to the right of the graph, top-aligned. A panel that would reach
/// below the graph wraps into more columns. Returns the scene size.
fn place_corner(scene: &mut Scene, from: usize, graph_size: [f32; 2]) -> [f32; 2] {
    const PAD: f32 = 14.0;
    const TITLE: f32 = 26.0;
    const GAP: f32 = 8.0;
    const MARGIN: f32 = 40.0;
    if from == scene.nodes.len() {
        return graph_size;
    }
    let width = scene.nodes[from..]
        .iter()
        .map(|n| n.size[0])
        .fold(0.0, f32::max);
    let height = scene.nodes[from..]
        .iter()
        .map(|n| n.size[1])
        .fold(0.0, f32::max);
    let x = graph_size[0];
    let mut y = MARGIN;
    let mut right = x;
    for (role, title) in [
        (NodeRole::Utility, "Utility modules"),
        (NodeRole::Library, "Libraries"),
    ] {
        let members: Vec<usize> = (from..scene.nodes.len())
            .filter(|&i| scene.nodes[i].role == role)
            .collect();
        if members.is_empty() {
            continue;
        }
        let room = graph_size[1] - MARGIN - y - TITLE - PAD;
        let rows = ((room + GAP) / (height + GAP)).floor().max(4.0) as usize;
        let rows = rows.min(members.len());
        let columns = members.len().div_ceil(rows);
        let bottom = y + TITLE + rows as f32 * (height + GAP) - GAP + PAD;
        let panel_right = x + columns as f32 * (width + GAP) - GAP + 2.0 * PAD;
        scene.panels.push(Panel {
            title: title.to_string(),
            rect: [x, y, panel_right, bottom],
        });
        for (k, &i) in members.iter().enumerate() {
            let (column, row) = (k / rows, k % rows);
            let node = &mut scene.nodes[i];
            node.size = [width, height];
            node.center = [
                x + PAD + column as f32 * (width + GAP) + width / 2.0,
                y + TITLE + row as f32 * (height + GAP) + height / 2.0,
            ];
        }
        right = right.max(panel_right);
        y = bottom + 18.0;
    }
    [right + MARGIN, graph_size[1].max(y - 18.0 + MARGIN)]
}

/// Distance between the parallel strands of one edge.
const STRAND_SPACING: f32 = 3.0;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{LibraryTags, TagKind};
    use std::collections::BTreeSet;
    use std::path::Path;

    fn sample(name: &str) -> Program {
        sample_at(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("examples")
                .join(name),
        )
    }

    pub(super) fn sample_at(root: &Path) -> Program {
        let settings = crate::analysis::Settings {
            root: root.to_path_buf(),
            compile_commands: None,
            extra_args: Vec::new(),
            exclude: Vec::new(),
            languages: Vec::new(),
            jobs: 0,
            shared_headers: true,
            exclude_functions: Vec::new(),
        };
        crate::analysis::analyze_once(&settings).expect("the sample analyses")
    }

    #[test]
    fn utility_modules_become_tags_and_move_to_the_corner() {
        let program = sample("kiln");
        let options = ViewOptions {
            utilities: ["log".to_string()].into(),
            libraries: LibraryTags::None,
            ..ViewOptions::default()
        };
        let scene = compose(&program, &ViewRequest::Overview, &options);
        let log = scene
            .nodes
            .iter()
            .position(|n| n.key == "u:log")
            .expect("log in the corner");
        assert!(scene.nodes[log].in_corner());
        assert!(
            !scene.nodes.iter().any(|n| n.key == "m:log"),
            "log is not a graph box"
        );
        assert!(
            scene.edges.iter().all(|e| e.from != log && e.to != log),
            "no arrows to a utility module"
        );
        let root = scene
            .nodes
            .iter()
            .find(|n| n.key == "m:")
            .expect("crate root");
        assert!(
            root.tags
                .iter()
                .any(|t| t.label == "log" && t.kind == TagKind::Utility)
        );
        // Tags lie inside their box, in the strip kept for them.
        for node in scene.nodes.iter().filter(|n| !n.tags.is_empty()) {
            let bottom = node.center[1] + node.size[1] / 2.0;
            for tag in &node.tags {
                assert!(tag.rect[3] <= bottom && tag.rect[1] >= bottom - scene.tag_row);
                assert!(tag.rect[0] >= node.center[0] - node.size[0] / 2.0);
                assert!(tag.rect[2] <= node.center[0] + node.size[0] / 2.0);
            }
        }
        // The corner panel sits right of every graph box.
        let panel = &scene.panels[0];
        assert!(
            scene
                .nodes
                .iter()
                .filter(|n| !n.in_corner())
                .all(|n| n.center[0] + n.size[0] / 2.0 <= panel.rect[0])
        );

        // Viewing the utility module itself shows it normally.
        let own = compose(
            &program,
            &ViewRequest::Module {
                path: "log".into(),
                focus: None,
            },
            &options,
        );
        assert!(
            own.nodes
                .iter()
                .any(|n| n.title == "log::write" && !n.in_corner())
        );
    }

    #[test]
    fn a_utility_module_takes_in_the_modules_below_it() {
        let program = sample("hearth");
        let options = ViewOptions {
            utilities: ["util".to_string()].into(),
            libraries: LibraryTags::None,
            ..ViewOptions::default()
        };
        let scene = compose(&program, &ViewRequest::Overview, &options);
        assert!(
            !scene.nodes.iter().any(|n| n.title == "util/math"),
            "util/math is part of util"
        );
        let util = scene
            .nodes
            .iter()
            .find(|n| n.key == "u:util")
            .expect("util in the corner");
        assert!(util.details.iter().any(|d| d.text == "util/math"));
        assert!(
            util.details.iter().any(|d| d.text == "util/math/stats.cpp"),
            "util lists the files of util/math"
        );
        // Whoever called into util/math carries the util tag.
        let math = program.module_by_path("util/math").expect("util/math");
        let callers: BTreeSet<&str> = program
            .calls
            .iter()
            .filter(|c| program.functions[c.callee].module == math)
            .map(|c| {
                program.modules[program.functions[c.caller].module]
                    .path
                    .as_str()
            })
            .filter(|path| !path.starts_with("util"))
            .collect();
        assert!(!callers.is_empty());
        for caller in callers {
            let node = scene
                .nodes
                .iter()
                .find(|n| n.title == caller)
                .expect("a box for the caller");
            let tags: Vec<&str> = node.tags.iter().map(|t| t.label.as_str()).collect();
            assert_eq!(tags, ["util"], "{caller}");
        }
        assert!(
            scene
                .edges
                .iter()
                .all(|e| { !scene.nodes[e.from].in_corner() && !scene.nodes[e.to].in_corner() })
        );

        // The sidebar counts util/math's functions under util.
        let functions = |path: &str| {
            let module = program.module_by_path(path).expect("module");
            program
                .functions
                .iter()
                .filter(|f| f.module == module)
                .count()
        };
        assert!(!scene.nav.iter().any(|e| e.label == "math"));
        let entry = scene
            .nav
            .iter()
            .find(|e| e.label == "util")
            .expect("util listed");
        assert_eq!(entry.folded, ["util/math"]);
        assert_eq!(
            entry.public + entry.internal,
            functions("util") + functions("util/math")
        );

        // Opening util/math opens util, with the functions of both.
        let own = compose(
            &program,
            &ViewRequest::Module {
                path: "util/math".into(),
                focus: None,
            },
            &options,
        );
        assert_eq!(
            own.view,
            ViewRequest::Module {
                path: "util".into(),
                focus: None
            }
        );
        for name in ["trim", "mean"] {
            assert!(
                own.nodes
                    .iter()
                    .any(|n| n.title.ends_with(name) && !n.in_corner()),
                "{name}"
            );
        }
        // A call from util into util/math stays inside the module.
        assert!(
            own.nodes
                .iter()
                .all(|n| n.role != NodeRole::External || !n.subtitle.contains("util")),
        );

        // Without the option, util/math is a module of its own again.
        let plain = compose(&program, &ViewRequest::Overview, &ViewOptions::default());
        assert!(plain.nodes.iter().any(|n| n.title == "util/math"));
    }

    #[test]
    fn a_utility_directory_without_files_takes_in_the_modules_below_it() {
        let root =
            std::env::temp_dir().join(format!("ruscal-test-util-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        write_files(
            &root,
            &[
                ("third_party/a/a.h", "#pragma once\nint a_fn(int x);\n"),
                (
                    "third_party/a/a.cpp",
                    "#include \"third_party/a/a.h\"\nint a_fn(int x) { return x + 1; }\n",
                ),
                ("third_party/b/deep/b.h", "#pragma once\nint b_fn(int x);\n"),
                (
                    "third_party/b/deep/b.cpp",
                    "#include \"third_party/b/deep/b.h\"\n\
                     #include \"third_party/a/a.h\"\n\
                     int b_fn(int x) { return a_fn(x) * 2; }\n",
                ),
                ("core/core.h", "#pragma once\nint core_fn(int x);\n"),
                (
                    "core/core.cpp",
                    "#include \"core/core.h\"\n#include \"third_party/a/a.h\"\n\
                     int core_fn(int x) { return a_fn(x); }\n",
                ),
                (
                    "app/main.cpp",
                    "#include \"core/core.h\"\n#include \"third_party/b/deep/b.h\"\n\
                     int main() { return core_fn(1) + b_fn(2); }\n",
                ),
            ],
        );
        let program = sample_at(&root);
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            program.module_by_path("third_party").is_none(),
            "no files of its own"
        );
        let options = ViewOptions {
            // The inner one folds into the outer one too.
            utilities: ["third_party".to_string(), "third_party/b".to_string()].into(),
            libraries: LibraryTags::None,
            ..ViewOptions::default()
        };
        let scene = compose(&program, &ViewRequest::Overview, &options);
        let titles: BTreeSet<&str> = scene.nodes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(titles, ["app", "core", "third_party"].into());
        let corner = scene
            .nodes
            .iter()
            .find(|n| n.key == "u:third_party")
            .expect("third_party in the corner");
        assert!(corner.in_corner());
        assert_eq!(corner.subtitle, "used by 2 modules");
        for folded in [
            "third_party/a",
            "third_party/b/deep",
            "third_party/b/deep/b.cpp",
        ] {
            assert!(corner.details.iter().any(|d| d.text == folded), "{folded}");
        }
        for caller in ["app", "core"] {
            let node = scene
                .nodes
                .iter()
                .find(|n| n.title == caller)
                .expect("a box");
            let tags: Vec<&str> = node.tags.iter().map(|t| t.label.as_str()).collect();
            assert_eq!(tags, ["third_party"], "{caller}");
        }
        assert_eq!(
            scene.status.modules,
            program.modules.len(),
            "no module added"
        );

        // The sidebar lists the directory as the utility module, with its
        // submodules folded in.
        let entry = scene
            .nav
            .iter()
            .find(|e| e.path == "third_party")
            .expect("third_party listed");
        assert!(entry.target.is_some());
        assert_eq!(entry.folded, ["third_party/a", "third_party/b/deep"]);
        assert_eq!(entry.public, 2);
        assert!(!scene.nav.iter().any(|e| e.path.starts_with("third_party/")));

        // Opening a folded module opens the directory, with both functions.
        let own = compose(
            &program,
            &ViewRequest::Module {
                path: "third_party/b/deep".into(),
                focus: None,
            },
            &options,
        );
        assert_eq!(
            own.view,
            ViewRequest::Module {
                path: "third_party".into(),
                focus: None
            }
        );
        for name in ["a_fn", "b_fn"] {
            assert!(
                own.nodes.iter().any(|n| n.title == name && !n.in_corner()),
                "{name}"
            );
        }

        // Without the option, the directory is only a heading in the sidebar.
        let plain = compose(&program, &ViewRequest::Overview, &ViewOptions::default());
        assert!(plain.nodes.iter().any(|n| n.title == "third_party/a"));
        let heading = plain
            .nav
            .iter()
            .find(|e| e.path == "third_party")
            .expect("a heading");
        assert!(heading.target.is_none());
        // A utility that names no directory of modules changes nothing.
        let unknown = ViewOptions {
            utilities: ["third".to_string()].into(),
            libraries: LibraryTags::None,
            ..ViewOptions::default()
        };
        assert_eq!(
            shape(&compose(&program, &ViewRequest::Overview, &unknown)),
            shape(&plain)
        );
    }

    #[test]
    fn a_utility_modules_indirect_calls_leave_the_sidebar() {
        let program = sample("hearth");
        let options = ViewOptions {
            utilities: ["util".to_string()].into(),
            libraries: LibraryTags::None,
            ..ViewOptions::default()
        };
        let all = program.indirect_sites.len();
        let in_util: Vec<_> = program
            .indirect_sites
            .iter()
            .filter(|s| {
                let path = &program.modules[program.functions[s.caller].module].path;
                path == "util" || path.starts_with("util/")
            })
            .collect();
        assert!(!in_util.is_empty());
        let listed = |request: &ViewRequest| {
            let scene = compose(&program, request, &options);
            (scene.sites, scene.sites_hidden)
        };

        let (sites, hidden) = listed(&ViewRequest::Overview);
        assert_eq!((sites.len(), hidden), (all - in_util.len(), in_util.len()));
        assert!(sites.iter().all(|s| !s.location.starts_with("util/")));
        let (sites, hidden) = listed(&ViewRequest::Pointers { focus: None });
        assert_eq!((sites.len(), hidden), (all - in_util.len(), in_util.len()));

        // Opening util, or util/math, which is part of it, lists them all.
        for path in ["util", "util/math"] {
            let (sites, hidden) = listed(&ViewRequest::Module {
                path: path.into(),
                focus: None,
            });
            assert_eq!((sites.len(), hidden), (all, 0), "{path}");
        }

        // The call in focus stays listed.
        let key = program.slots[in_util[0].slot].key.clone();
        let (sites, hidden) = listed(&ViewRequest::Pointers {
            focus: Some(key.clone()),
        });
        assert_eq!(hidden, in_util.len() - 1);
        assert!(sites.iter().any(|s| s.current));

        let plain = compose(&program, &ViewRequest::Overview, &ViewOptions::default());
        assert_eq!((plain.sites.len(), plain.sites_hidden), (all, 0));
    }

    /// What a scene shows, without positions or source locations: boxes by
    /// role, title, badge and tags (plus the counts on module boxes), edges by
    /// the titles at their ends and their strands.
    fn shape(scene: &Scene) -> (Vec<String>, Vec<String>) {
        let mut nodes: Vec<String> = scene
            .nodes
            .iter()
            .map(|n| {
                let counts = match n.role {
                    NodeRole::Module | NodeRole::Utility | NodeRole::Library => n.subtitle.as_str(),
                    _ => "",
                };
                let tags: Vec<&str> = n.tags.iter().map(|t| t.label.as_str()).collect();
                format!("{:?} {} {counts} {:?} {tags:?}", n.role, n.title, n.badge)
            })
            .collect();
        nodes.sort();
        let mut edges: Vec<String> = scene
            .edges
            .iter()
            .map(|e| {
                let strands: Vec<String> = e
                    .strands
                    .iter()
                    .map(|s| format!("{:?}x{}", s.style, s.count))
                    .collect();
                format!(
                    "{} -> {} {strands:?}",
                    scene.nodes[e.from].title, scene.nodes[e.to].title
                )
            })
            .collect();
        edges.sort();
        (nodes, edges)
    }

    /// Checks that every view of `other` shows what the same view of
    /// `original` shows: the overview, each module, the pointer view, each
    /// named function in focus and each indirect call. `rename` turns names
    /// in `other` into `original`'s spelling.
    fn assert_same_graphs(original: &Program, other: &Program, rename: &dyn Fn(&str) -> String) {
        let options = ViewOptions::default();
        let same = |a: &ViewRequest, b: &ViewRequest| {
            let left = shape(&compose(original, a, &options));
            let (nodes, edges) = shape(&compose(other, b, &options));
            let mut right = (
                nodes.iter().map(|n| rename(n)).collect::<Vec<_>>(),
                edges.iter().map(|e| rename(e)).collect::<Vec<_>>(),
            );
            right.0.sort();
            right.1.sort();
            assert_eq!(left, right, "{a:?}");
            assert!(!left.0.is_empty(), "{a:?} is empty");
        };
        let paths: Vec<&str> = original.modules.iter().map(|m| m.path.as_str()).collect();
        let other_paths: Vec<&str> = other.modules.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(paths, other_paths);

        let mut views = vec![ViewRequest::Overview, ViewRequest::Pointers { focus: None }];
        views.extend(paths.iter().map(|p| ViewRequest::Module {
            path: p.to_string(),
            focus: None,
        }));
        for view in &views {
            same(view, view);
        }
        // Every named function in focus (lambdas are named by file and line).
        let mut focused = 0;
        for f in original
            .functions
            .iter()
            .filter(|f| !f.qualified.starts_with('λ'))
        {
            // The signature tells overloads apart; a static initialiser's
            // names its file, whose path differs.
            let named: Vec<_> = other
                .functions
                .iter()
                .filter(|g| rename(&g.qualified) == f.qualified)
                .collect();
            let g = match named.as_slice() {
                [only] => *only,
                _ => *named
                    .iter()
                    .find(|g| g.signature == f.signature)
                    .unwrap_or_else(|| panic!("{} is missing", f.qualified)),
            };
            let path = original.modules[f.module].path.clone();
            same(
                &ViewRequest::Module {
                    path: path.clone(),
                    focus: Some(f.key.clone()),
                },
                &ViewRequest::Module {
                    path,
                    focus: Some(g.key.clone()),
                },
            );
            focused += 1;
        }
        // Everything that reaches each indirect call.
        for site in &original.indirect_sites {
            let theirs = other
                .indirect_sites
                .iter()
                .find(|s| s.text == site.text)
                .unwrap_or_else(|| panic!("no call {}", site.text));
            same(
                &ViewRequest::Pointers {
                    focus: Some(original.slots[site.slot].key.clone()),
                },
                &ViewRequest::Pointers {
                    focus: Some(other.slots[theirs.slot].key.clone()),
                },
            );
        }
        assert!(focused > 60, "{focused} functions compared");
    }

    #[test]
    fn split_layout_gives_the_same_graphs() {
        assert_same_graphs(&sample("hearth"), &sample("hearth-split"), &|s| {
            s.to_string()
        });
    }

    /// A copy of a sample in a temporary directory, with `.cc` sources and
    /// `.h` headers instead of `.cpp` and `.hpp`, and its includes changed to
    /// match.
    fn renamed_copy(name: &str) -> std::path::PathBuf {
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("examples")
            .join(name);
        let to =
            std::env::temp_dir().join(format!("ruscal-test-{name}-cc-h-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&to);
        let mut stack = vec![from.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("readable sample").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if entry.file_name() != "build" {
                        stack.push(path);
                    }
                    continue;
                }
                let relative = path.strip_prefix(&from).expect("inside the sample");
                let target = match path.extension().and_then(|e| e.to_str()) {
                    Some("cpp") => to.join(relative).with_extension("cc"),
                    Some("hpp") => to.join(relative).with_extension("h"),
                    _ => to.join(relative),
                };
                std::fs::create_dir_all(target.parent().expect("has a parent")).expect("writable");
                let text = std::fs::read_to_string(&path).expect("text file");
                std::fs::write(&target, text.replace(".hpp\"", ".h\"")).expect("writable");
            }
        }
        to
    }

    #[test]
    fn cc_sources_and_h_headers_give_the_same_graphs() {
        let root = renamed_copy("hearth-split");
        let program = sample_at(&root);
        let mut stack = vec![root.clone()];
        let mut extensions = std::collections::BTreeSet::new();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("readable copy").flatten() {
                if entry.path().is_dir() {
                    stack.push(entry.path());
                } else if let Some(ext) = entry.path().extension() {
                    extensions.insert(ext.to_string_lossy().to_string());
                }
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            extensions,
            ["cc", "h", "txt"].map(String::from).into(),
            "only .cc and .h sources"
        );
        // Only a static initialiser's name mentions its file.
        assert_same_graphs(&sample("hearth"), &program, &|s| s.replace(".cc", ".cpp"));
    }

    #[test]
    fn libraries_are_tags_without_arrows() {
        let program = sample("hearth");
        let app = program.module_by_path("app").expect("app");
        let threads = program
            .libraries
            .iter()
            .position(|l| l.name == "Threads")
            .expect("Threads (find_package)");
        assert!(program.library_calls.iter().any(|c| c.library == threads
            && program.functions[c.caller].module == app
            && c.function == "pthread_self"));
        let added = ViewOptions::default();
        let scene = compose(&program, &ViewRequest::Overview, &added);
        let app_box = scene
            .nodes
            .iter()
            .find(|n| n.key == "m:app")
            .expect("app box");
        let labels: Vec<&str> = app_box.tags.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["Threads"],
            "std and libc only with --libraries all"
        );
        assert!(
            scene
                .nodes
                .iter()
                .any(|n| n.key == "l:Threads" && n.in_corner())
        );
        let all = ViewOptions {
            libraries: LibraryTags::All,
            ..ViewOptions::default()
        };
        let scene = compose(&program, &ViewRequest::Overview, &all);
        let app_box = scene
            .nodes
            .iter()
            .find(|n| n.key == "m:app")
            .expect("app box");
        assert!(app_box.tags.iter().any(|t| t.label == "std"));

        // logging includes spdlog: called where its headers are installed,
        // include-only where they are not.
        let scene = compose(&program, &ViewRequest::Overview, &added);
        let logging = scene
            .nodes
            .iter()
            .find(|n| n.key == "m:logging")
            .expect("logging box");
        let spdlog = logging
            .tags
            .iter()
            .find(|t| t.label == "spdlog")
            .expect("spdlog tag on logging");
        let called = program
            .library_calls
            .iter()
            .any(|c| program.libraries[c.library].name == "spdlog");
        assert_eq!(spdlog.include_only, !called);
    }

    /// Writes `files` (path, text) below `root`.
    fn write_files(root: &Path, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().expect("has a parent")).expect("writable");
            std::fs::write(path, text).expect("writable");
        }
    }

    #[test]
    fn linked_and_included_libraries_are_listed_even_when_not_called() {
        let base = std::env::temp_dir().join(format!("ruscal-test-linked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, deps) = (base.join("project"), base.join("deps"));
        write_files(
            &deps,
            &[
                (
                    "gamma/gamma.h",
                    "#pragma once\nstruct gamma_cfg { int level; };\nint gamma_run(int level);\n",
                ),
                (
                    "delta.h",
                    "#pragma once\n#define DELTA_OK 0\ntypedef int delta_t;\n",
                ),
            ],
        );
        write_files(
            &root,
            &[
                (
                    "CMakeLists.txt",
                    "project(demo CXX)\nfind_package(Gamma REQUIRED)\n\
                     add_library(demo_core STATIC core/core.cpp)\n\
                     add_executable(demo a/a.cpp b/b.cpp)\n\
                     target_link_libraries(demo PRIVATE demo_core Gamma::gamma delta\n\
                         Acme::widgets unused_lib tools)\n",
                ),
                ("core/core.cpp", "int core_value() { return 1; }\n"),
                // A target the build files define in a way not read: its
                // name is a module's, so it is no library.
                ("tools/tool.cpp", "int tool_value() { return 2; }\n"),
                (
                    "a/a.cpp",
                    "#include <gamma/gamma.h>\nint a_run() { return gamma_run(1); }\n",
                ),
                (
                    "b/b.cpp",
                    "#include <gamma/gamma.h>\n#include <delta.h>\n#include <acme/widgets.hpp>\n\
                     int b_level() { gamma_cfg cfg{DELTA_OK}; delta_t d = cfg.level; return d; }\n",
                ),
            ],
        );
        let settings = crate::analysis::Settings {
            root: root.clone(),
            compile_commands: None,
            extra_args: vec!["-isystem".to_string(), deps.display().to_string()],
            exclude: Vec::new(),
            languages: Vec::new(),
            jobs: 0,
            shared_headers: true,
            exclude_functions: Vec::new(),
        };
        let program = crate::analysis::analyze_once(&settings).expect("analyses");
        let _ = std::fs::remove_dir_all(&base);

        let names: Vec<&str> = program
            .libraries
            .iter()
            .map(|l| l.name.as_str())
            .filter(|n| !["std", "libc"].contains(n))
            .collect();
        assert_eq!(names, vec!["Acme", "Gamma", "delta", "unused_lib"]);
        let gamma = program
            .libraries
            .iter()
            .position(|l| l.name == "Gamma")
            .expect("Gamma");
        assert_eq!(program.libraries[gamma].linked_as, vec!["Gamma::gamma"]);
        assert!(program.library_calls.iter().any(|c| c.library == gamma
            && c.function == "gamma_run"
            && program.modules[program.functions[c.caller].module].path == "a"));
        let acme = program
            .library_includes
            .iter()
            .find(|i| program.libraries[i.library].name == "Acme")
            .expect("the include of a header not found");
        assert!(!acme.found && acme.header == "acme/widgets.hpp");

        // The overview: a calls Gamma; b only includes Gamma, delta and Acme.
        let scene = compose(&program, &ViewRequest::Overview, &ViewOptions::default());
        let tags = |key: &str| -> Vec<(String, bool)> {
            let node = scene.nodes.iter().find(|n| n.key == key).expect(key);
            node.tags
                .iter()
                .map(|t| (t.label.clone(), t.include_only))
                .collect()
        };
        assert_eq!(tags("m:a"), vec![("Gamma".to_string(), false)]);
        assert_eq!(
            tags("m:b"),
            vec![
                ("Acme".to_string(), true),
                ("Gamma".to_string(), true),
                ("delta".to_string(), true),
            ]
        );
        let b = scene.nodes.iter().find(|n| n.key == "m:b").expect("b");
        let acme_tag = b.tags.iter().find(|t| t.label == "Acme").expect("Acme");
        assert!(
            acme_tag.tooltip.contains("not found"),
            "{}",
            acme_tag.tooltip
        );
        for tag in &b.tags {
            let ([x, y], radius) = tag.mark().expect("an include-only tag has a mark");
            assert!(x + radius <= b.center[0] + b.size[0] / 2.0);
            assert!(y - radius >= b.center[1] - b.size[1] / 2.0);
        }
        let corner = |scene: &Scene, title: &str| -> String {
            scene
                .nodes
                .iter()
                .find(|n| n.key == format!("l:{title}") && n.in_corner())
                .unwrap_or_else(|| panic!("{title} in the corner"))
                .subtitle
                .clone()
        };
        assert_eq!(corner(&scene, "Gamma"), "used by 1 module · 1 include only");
        assert_eq!(corner(&scene, "delta"), "included by 1 module, no calls");
        assert_eq!(corner(&scene, "unused_lib"), "linked, not used");
        // Called first, then included, then only linked.
        let order: Vec<&str> = scene
            .nodes
            .iter()
            .filter(|n| n.role == NodeRole::Library)
            .map(|n| n.title.as_str())
            .collect();
        assert_eq!(order, vec!["Gamma", "Acme", "delta", "unused_lib"]);

        // A module view lists what the module includes, and nothing else.
        let b_view = compose(
            &program,
            &ViewRequest::Module {
                path: "b".into(),
                focus: None,
            },
            &ViewOptions::default(),
        );
        assert_eq!(corner(&b_view, "Gamma"), "included, no calls");
        assert!(!b_view.nodes.iter().any(|n| n.key == "l:unused_lib"));
    }

    #[test]
    fn python_libraries_read_imported_and_declared() {
        let program = sample("pantry");
        let scene = compose(&program, &ViewRequest::Overview, &ViewOptions::default());
        assert!(scene.imports);
        let corner = |scene: &Scene, title: &str| -> String {
            scene
                .nodes
                .iter()
                .find(|n| n.key == format!("l:{title}") && n.in_corner())
                .unwrap_or_else(|| panic!("{title} in the corner"))
                .subtitle
                .clone()
        };
        assert_eq!(corner(&scene, "requests"), "used by 1 module");
        assert_eq!(corner(&scene, "PyYAML"), "imported by 1 module, no calls");
        assert_eq!(corner(&scene, "httpx"), "declared, not used");
        let kitchen = scene
            .nodes
            .iter()
            .find(|n| n.key == "m:pantry/kitchen")
            .expect("the kitchen package");
        let yaml = kitchen
            .tags
            .iter()
            .find(|t| t.label == "PyYAML")
            .expect("a PyYAML tag");
        assert!(yaml.include_only);
        assert!(
            yaml.tooltip.contains("imported, nothing in it called"),
            "{}",
            yaml.tooltip
        );
        let pyyaml = scene
            .nodes
            .iter()
            .find(|n| n.key == "l:PyYAML")
            .expect("PyYAML");
        let text: Vec<String> = pyyaml
            .details
            .iter()
            .map(|d| format!("{} {}", d.label, d.text))
            .collect();
        assert!(
            text.iter()
                .any(|t| t.contains("Declared by the project as")),
            "{text:?}"
        );
        assert!(
            text.iter().any(|t| t.contains("pyproject.toml: PyYAML>=6")),
            "{text:?}"
        );

        // A module view names its functions with dots and its module code.
        let view = compose(
            &program,
            &ViewRequest::Module {
                path: "pantry/kitchen".into(),
                focus: None,
            },
            &ViewOptions::default(),
        );
        assert_eq!(corner(&view, "PyYAML"), "imported, no calls");
        assert!(
            view.nodes.iter().any(|n| n.title == "Stove.heat"),
            "{:?}",
            view.nodes.iter().map(|n| &n.title).collect::<Vec<_>>()
        );
    }

    /// A project that uses a JSON library the nlohmann way: `to_json` and
    /// `from_json` free functions, some written by hand and some by the
    /// library's macro, that only the library's templates call.
    fn json_hooks(name: &str, exclude_functions: &[&str]) -> Program {
        let base = std::env::temp_dir().join(format!("ruscal-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, deps) = (base.join("project"), base.join("deps"));
        write_files(
            &deps,
            &[(
                "nlohmann/json.hpp",
                "#pragma once\n\
                 namespace nlohmann {\n\
                 struct json {\n\
                     template <typename T> void set(const char* key, const T& value);\n\
                     template <typename T> void get_to(const char* key, T& value) const;\n\
                 };\n\
                 }\n\
                 #define NLOHMANN_DEFINE_TYPE_NON_INTRUSIVE(Type, field) \\\n\
                     inline void to_json(nlohmann::json& j, const Type& t) { j.set(#field, t.field); } \\\n\
                     inline void from_json(const nlohmann::json& j, Type& t) { j.get_to(#field, t.field); }\n",
            )],
        );
        write_files(
            &root,
            &[
                (
                    "model/person.hpp",
                    "#pragma once\n#include <nlohmann/json.hpp>\n\
                     namespace app {\n\
                     struct Person { int age; };\n\
                     NLOHMANN_DEFINE_TYPE_NON_INTRUSIVE(Person, age)\n\
                     struct Address { int zip; };\n\
                     inline void to_json(nlohmann::json& j, const Address& a) { j.set(\"zip\", a.zip); }\n\
                     inline void from_json(const nlohmann::json& j, Address& a) { j.get_to(\"zip\", a.zip); }\n\
                     int greet(const Person& p);\n\
                     }\n",
                ),
                (
                    "model/person.cpp",
                    "#include \"person.hpp\"\n\
                     namespace app {\n\
                     static int years(const Person& p) { return p.age; }\n\
                     static int countdown(int n) { return n > 0 ? countdown(n - 1) : 0; }\n\
                     int greet(const Person& p) { return years(p); }\n\
                     }\n",
                ),
                (
                    "app/main.cpp",
                    "#include \"../model/person.hpp\"\n\
                     int main() { app::Person p{3}; return app::greet(p); }\n",
                ),
            ],
        );
        let settings = crate::analysis::Settings {
            root: root.clone(),
            compile_commands: None,
            extra_args: vec!["-isystem".to_string(), deps.display().to_string()],
            exclude: Vec::new(),
            languages: Vec::new(),
            jobs: 0,
            shared_headers: true,
            exclude_functions: exclude_functions.iter().map(|s| s.to_string()).collect(),
        };
        let program = crate::analysis::analyze_once(&settings).expect("analyses");
        let _ = std::fs::remove_dir_all(&base);
        program
    }

    /// The titles of a module's function boxes, sorted.
    fn functions_shown(scene: &Scene) -> Vec<String> {
        let mut titles: Vec<String> = scene
            .nodes
            .iter()
            .filter(|n| matches!(n.role, NodeRole::Interface | NodeRole::Internal))
            .map(|n| n.title.clone())
            .collect();
        titles.sort();
        titles
    }

    #[test]
    fn unconnected_functions_can_be_hidden_in_a_module_view() {
        let program = json_hooks("unconnected", &[]);
        let model = ViewRequest::Module {
            path: "model".into(),
            focus: None,
        };
        let all = compose(&program, &model, &ViewOptions::default());
        let shown = functions_shown(&all);
        for hook in ["to_json", "from_json"] {
            assert_eq!(
                shown.iter().filter(|t| t.ends_with(hook)).count(),
                2,
                "{hook} for Person (macro) and Address (by hand): {shown:?}"
            );
        }
        assert_eq!(all.unconnected_hidden, 0);

        let hiding = ViewOptions {
            hide_unconnected: true,
            ..ViewOptions::default()
        };
        let linked = compose(&program, &model, &hiding);
        let shown = functions_shown(&linked);
        assert!(
            shown.iter().any(|t| t.ends_with("::greet"))
                && shown.iter().any(|t| t.ends_with("::years")),
            "greet is called from app and calls years: {shown:?}"
        );
        assert!(
            !shown.iter().any(|t| t.contains("_json")),
            "the hooks have no arrow: {shown:?}"
        );
        assert!(
            !shown.iter().any(|t| t.ends_with("::countdown")),
            "a call to itself connects nothing: {shown:?}"
        );
        assert_eq!(linked.unconnected_hidden, 5, "{shown:?}");
        let ends: BTreeSet<usize> = linked.edges.iter().flat_map(|e| [e.from, e.to]).collect();
        for (i, node) in linked.nodes.iter().enumerate() {
            assert!(
                node.in_corner() || ends.contains(&i),
                "{} has no arrow",
                node.title
            );
        }

        // A focused function stays, though nothing connects it.
        let hook = program
            .functions
            .iter()
            .find(|f| f.name == "to_json")
            .expect("a to_json hook");
        let focused = compose(
            &program,
            &ViewRequest::Module {
                path: "model".into(),
                focus: Some(hook.key.clone()),
            },
            &hiding,
        );
        assert_eq!(functions_shown(&focused).len(), 1);

        // Other views are left as they are.
        let overview = compose(&program, &ViewRequest::Overview, &hiding);
        assert_eq!(
            shape(&overview),
            shape(&compose(
                &program,
                &ViewRequest::Overview,
                &ViewOptions::default()
            ))
        );
    }

    #[test]
    fn excluded_functions_leave_every_view() {
        let program = json_hooks("exclude", &["to_json", "app::from_*"]);
        let names: Vec<&str> = program.functions.iter().map(|f| f.name.as_str()).collect();
        assert!(!names.iter().any(|n| n.ends_with("_json")), "{names:?}");
        assert!(
            names.contains(&"greet") && names.contains(&"years"),
            "{names:?}"
        );
        let model = compose(
            &program,
            &ViewRequest::Module {
                path: "model".into(),
                focus: None,
            },
            &ViewOptions::default(),
        );
        let shown = functions_shown(&model);
        assert!(!shown.iter().any(|t| t.contains("_json")), "{shown:?}");
        let overview = compose(&program, &ViewRequest::Overview, &ViewOptions::default());
        let model_box = overview
            .nodes
            .iter()
            .find(|n| n.key == "m:model")
            .expect("the model module");
        assert_eq!(model_box.subtitle, "1 public · 2 internal");
    }
}
