//! The circular-dependencies window: lists the loops of the scene, for
//! modules or files, and picks the one the canvas highlights.

use std::collections::{HashMap, HashSet};

use eframe::egui::{self, RichText, ScrollArea, Ui};

use super::intent::Intent;
use super::theme;
use crate::scene::{Cycle, CycleKind, CycleLevel, NodeRole, Scene, ViewRequest};

/// What the canvas marks for the chosen loop: the boxes of its members and
/// the arrows between them, each arrow with whether only tricks make it.
#[derive(Debug, Default)]
pub struct Highlight {
    pub nodes: HashSet<usize>,
    pub edges: HashMap<usize, bool>,
}

/// The window's state, remembered between frames.
pub struct CyclesWindow {
    pub open: bool,
    level: CycleLevel,
    runtime_calls: bool,
    /// The key of the loop to highlight.
    chosen: Option<String>,
}

impl Default for CyclesWindow {
    fn default() -> Self {
        CyclesWindow {
            open: false,
            level: CycleLevel::Modules,
            runtime_calls: true,
            chosen: None,
        }
    }
}

impl CyclesWindow {
    /// The loops the window lists with its current settings.
    fn listed<'s>(&self, scene: &'s Scene) -> impl Iterator<Item = &'s Cycle> + 's {
        let (level, runtime_calls) = (self.level, self.runtime_calls);
        scene
            .cycles
            .iter()
            .filter(move |c| c.level == level && c.runtime_calls == runtime_calls)
    }

    /// The top bar's button: opens and closes the window, and counts the
    /// loops it lists.
    pub fn button(&mut self, ui: &mut Ui, scene: &Scene) {
        let count = self.listed(scene).count();
        let label = if count == 0 {
            "Cycles".to_string()
        } else {
            format!("Cycles ({count})")
        };
        let text = if count > 0 {
            RichText::new(label).color(theme::CYCLE)
        } else {
            RichText::new(label)
        };
        ui.toggle_value(&mut self.open, text)
            .on_hover_text("Circular dependencies between modules or files");
    }

    /// The loop to highlight, while the window is open.
    pub fn chosen<'s>(&self, scene: &'s Scene) -> Option<&'s Cycle> {
        if !self.open {
            return None;
        }
        let key = self.chosen.as_ref()?;
        self.listed(scene).find(|c| &c.key == key)
    }

    pub fn show(&mut self, ctx: &egui::Context, scene: &Scene) -> Vec<Intent> {
        let mut intents = Vec::new();
        let mut open = self.open;
        egui::Window::new("Circular dependencies")
            .open(&mut open)
            .default_size([420.0, 520.0])
            .default_pos(ctx.content_rect().left_top() + egui::vec2(290.0, 60.0))
            .show(ctx, |ui| self.contents(ui, scene, &mut intents));
        self.open = open;
        intents
    }

    fn contents(&mut self, ui: &mut Ui, scene: &Scene, intents: &mut Vec<Intent>) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.level, CycleLevel::Modules, "Modules");
            ui.selectable_value(&mut self.level, CycleLevel::Files, "Files");
            ui.separator();
            ui.checkbox(&mut self.runtime_calls, "Calls at run time")
                .on_hover_text(
                    "Count virtual calls, calls through pointers and callables, generic \
                     calls and calls found by name as links",
                );
        });
        let cycles: Vec<&Cycle> = self.listed(scene).collect();
        if self
            .chosen
            .as_ref()
            .is_some_and(|key| !cycles.iter().any(|c| &c.key == key))
        {
            self.chosen = None;
        }
        let count = |kind| cycles.iter().filter(|c| c.kind == kind).count();
        let summary = match cycles.len() {
            0 => "No circular dependencies.".to_string(),
            n => format!(
                "{n} {}: {} plain, {} partly hidden, {} hidden.",
                if n == 1 { "loop" } else { "loops" },
                count(CycleKind::Plain),
                count(CycleKind::Partly),
                count(CycleKind::Hidden),
            ),
        };
        ui.label(summary);
        ui.label(
            RichText::new(
                "Plain links are includes, imports at module level and direct calls. \
                 A hidden loop closes only through tricks: forward declarations, imports \
                 inside functions or under TYPE_CHECKING, or calls made at run time.",
            )
            .small()
            .color(theme::TEXT_FAINT),
        );
        ui.separator();
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for cycle in cycles {
                    self.cycle(ui, scene, cycle, intents);
                }
            });
    }

    fn cycle(&mut self, ui: &mut Ui, scene: &Scene, cycle: &Cycle, intents: &mut Vec<Intent>) {
        let chosen = self.chosen.as_ref() == Some(&cycle.key);
        let (badge, color) = kind_badge(cycle.kind);
        let mut loop_text: Vec<&str> = cycle.path.iter().map(|m| shown(m)).collect();
        if let Some(first) = cycle.path.first() {
            loop_text.push(shown(first));
        }
        let loop_text = loop_text.join(" → ");
        ui.horizontal(|ui| {
            ui.label(RichText::new(badge).small().strong().color(color));
            let title = RichText::new(&loop_text).monospace();
            if ui
                .selectable_label(chosen, title)
                .on_hover_text("click: highlight in the graph")
                .clicked()
            {
                self.chosen = if chosen {
                    None
                } else {
                    Some(cycle.key.clone())
                };
            }
        });
        if !chosen {
            return;
        }
        ui.indent(&cycle.key, |ui| {
            if cycle.members.len() > cycle.path.len() {
                ui.label(format!(
                    "{} members: {}",
                    cycle.members.len(),
                    names(&cycle.members)
                ));
            }
            if cycle.kind == CycleKind::Partly {
                ui.label(format!("Plain loop through: {}", names(&cycle.plain)));
            }
            if !cycle.tricks.is_empty() {
                ui.label(
                    RichText::new(format!("Tricks: {}", cycle.tricks.join(", ")))
                        .color(theme::CYCLE),
                );
            }
            if !cycle.also.is_empty() {
                ui.label(
                    RichText::new(format!("Also uses: {}", cycle.also.join(", ")))
                        .color(theme::TEXT_DIM),
                );
            }
            if let Some(note) = &cycle.note {
                ui.label(RichText::new(note).small().color(theme::TEXT_DIM));
            }
            if let Some(target) = show_target(scene, cycle)
                && ui
                    .small_button(match cycle.level {
                        CycleLevel::Modules => "Show the modules",
                        CycleLevel::Files => "Show the first module",
                    })
                    .clicked()
            {
                intents.push(Intent::Navigate(target));
            }
            for link in &cycle.links {
                ui.horizontal_wrapped(|ui| {
                    let arrow = format!("{} → {}", shown(&link.from), shown(&link.to));
                    let arrow = RichText::new(arrow).monospace();
                    ui.label(if link.hidden {
                        arrow.color(theme::CYCLE)
                    } else {
                        arrow
                    });
                    ui.label(RichText::new(&link.summary).small().color(theme::TEXT_DIM));
                });
                ui.indent((&cycle.key, &link.from, &link.to), |ui| {
                    for evidence in &link.evidence {
                        ui.horizontal(|ui| {
                            let label = RichText::new(&evidence.label).small();
                            ui.label(if evidence.trick {
                                label.color(theme::CYCLE)
                            } else {
                                label.color(theme::TEXT_FAINT)
                            });
                            if ui
                                .link(RichText::new(&evidence.source.label).small().monospace())
                                .on_hover_text("click: open in the editor")
                                .clicked()
                            {
                                intents.push(Intent::OpenSource(evidence.source.clone()));
                            }
                        });
                    }
                });
            }
        });
        ui.add_space(4.0);
    }
}

/// A member's name; the root module has none of its own.
fn shown(member: &str) -> &str {
    if member.is_empty() { "(root)" } else { member }
}

fn names(members: &[String]) -> String {
    members
        .iter()
        .map(|m| shown(m))
        .collect::<Vec<_>>()
        .join(", ")
}

fn kind_badge(kind: CycleKind) -> (&'static str, egui::Color32) {
    match kind {
        CycleKind::Plain => ("PLAIN", theme::ORANGE_SOFT),
        CycleKind::Partly => ("PARTLY HIDDEN", theme::CYCLE),
        CycleKind::Hidden => ("HIDDEN", theme::CYCLE),
    }
}

/// Where to see the loop: the overview for modules, the first member's
/// module for files. `None` when the view already shows it.
fn show_target(scene: &Scene, cycle: &Cycle) -> Option<ViewRequest> {
    let target = match cycle.level {
        CycleLevel::Modules => ViewRequest::Overview,
        CycleLevel::Files => ViewRequest::Module {
            path: cycle.modules.first()?.clone(),
            focus: None,
        },
    };
    let same = match (&scene.view, &target) {
        (ViewRequest::Module { path: a, .. }, ViewRequest::Module { path: b, .. }) => a == b,
        (a, b) => a == b,
    };
    (!same).then_some(target)
}

/// Which boxes and arrows of the scene belong to the loop. A box stands
/// for a member when it is that module, or for files a function defined in
/// that file; a module's box takes part in a loop of files through its
/// files.
pub fn highlight(scene: &Scene, cycle: &Cycle) -> Highlight {
    let members: HashSet<&str> = cycle.members.iter().map(String::as_str).collect();
    let modules: HashSet<&str> = cycle.modules.iter().map(String::as_str).collect();
    let links: HashMap<(&str, &str), bool> = cycle
        .links
        .iter()
        .map(|l| ((l.from.as_str(), l.to.as_str()), l.hidden))
        .collect();
    // The member each box stands for, and whether it is a module's box.
    let member: Vec<Option<(&str, bool)>> = scene
        .nodes
        .iter()
        .map(|node| {
            let module_box = matches!(
                node.role,
                NodeRole::Module | NodeRole::Caller | NodeRole::Utility
            );
            if node.role == NodeRole::Library {
                return None;
            }
            match (cycle.level, module_box) {
                (CycleLevel::Modules, _) | (CycleLevel::Files, true) => {
                    let module = node.module.as_deref()?;
                    modules.contains(module).then_some((module, true))
                }
                (CycleLevel::Files, false) => {
                    let label = &node.source.as_ref()?.label;
                    let file = label.rsplit_once(':').map_or(label.as_str(), |(f, _)| f);
                    members.contains(file).then_some((file, false))
                }
            }
        })
        .collect();
    let mut out = Highlight::default();
    for (i, m) in member.iter().enumerate() {
        if m.is_some() {
            out.nodes.insert(i);
        }
    }
    for (i, edge) in scene.edges.iter().enumerate() {
        let (Some((from, from_module)), Some((to, to_module))) =
            (member[edge.from], member[edge.to])
        else {
            continue;
        };
        if from == to {
            continue;
        }
        let hidden = match (cycle.level, from_module || to_module) {
            // A loop of files seen between modules' boxes: every arrow
            // between two of its modules.
            (CycleLevel::Files, true) => Some(false),
            _ => links.get(&(from, to)).copied(),
        };
        if let Some(hidden) = hidden {
            out.edges.insert(i, hidden);
        }
    }
    out
}
