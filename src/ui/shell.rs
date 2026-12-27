//! The application chrome around the graph: top bar, module tree and
//! call-site list, inspector, and log. Every function draws one region from
//! the current scene and returns intents; none of them changes app state.

use std::time::SystemTime;

use eframe::egui::{self, RichText, ScrollArea, Ui};

use super::cycles::CyclesWindow;
use super::intent::{Intent, Selection};
use super::theme;
use crate::logging::{self, Level};
use crate::scene::{
    Detail, EdgeStyle, ExportFormat, LibraryTags, NodeRole, Scene, TagKind, ViewOptions,
    ViewRequest,
};

/// A short message in the top bar, e.g. where an export went.
pub struct Notice {
    pub text: String,
    /// What clicking the notice copies.
    pub copy: String,
    pub error: bool,
}

/// Remembered between frames: the cached log and the call-site filter.
#[derive(Default)]
pub struct Shell {
    log_revision: u64,
    log: Vec<logging::Record>,
    site_filter: String,
}

impl Shell {
    #[allow(clippy::too_many_arguments)]
    pub fn top_bar(
        &mut self,
        ui: &mut Ui,
        scene: &Scene,
        options: &ViewOptions,
        can_go_back: bool,
        log_open: &mut bool,
        cycles: &mut CyclesWindow,
        notice: Option<&Notice>,
    ) -> Vec<Intent> {
        let mut intents = Vec::new();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("ruscal")
                    .monospace()
                    .strong()
                    .size(16.0)
                    .color(theme::ORANGE),
            );
            ui.add_space(10.0);
            if ui
                .add_enabled(can_go_back, egui::Button::new("←"))
                .on_hover_text("Back (Alt+←)")
                .clicked()
            {
                intents.push(Intent::Back);
            }
            let in_pointers = matches!(scene.view, ViewRequest::Pointers { .. });
            if ui.selectable_label(!in_pointers, "Modules").clicked() && in_pointers {
                intents.push(Intent::Navigate(ViewRequest::Overview));
            }
            if ui
                .selectable_label(in_pointers, "Function pointers")
                .clicked()
                && !in_pointers
            {
                intents.push(Intent::Navigate(ViewRequest::Pointers { focus: None }));
            }
            ui.separator();
            for (i, crumb) in scene.crumbs.iter().enumerate() {
                if i > 0 {
                    ui.label(RichText::new("›").color(theme::TEXT_FAINT));
                }
                let last = i + 1 == scene.crumbs.len();
                let text = RichText::new(&crumb.label).color(if last {
                    theme::TEXT
                } else {
                    theme::ORANGE_SOFT
                });
                if ui
                    .add(egui::Label::new(text).sense(egui::Sense::click()))
                    .clicked()
                    && !last
                {
                    intents.push(Intent::Navigate(crumb.target.clone()));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.toggle_value(log_open, "Log");
                cycles.button(ui, scene);
                ui.menu_button("Export", |ui| {
                    ui.label(
                        RichText::new("Editable in draw.io")
                            .small()
                            .color(theme::TEXT_FAINT),
                    );
                    if ui.button("draw.io SVG  (.drawio.svg)").clicked() {
                        intents.push(Intent::Export(ExportFormat::DrawioSvg));
                        ui.close();
                    }
                    if ui.button("draw.io PNG  (.drawio.png)").clicked() {
                        intents.push(Intent::Export(ExportFormat::DrawioPng));
                        ui.close();
                    }
                });
                ui.menu_button("View", |ui| view_menu(ui, options, &mut intents));
                if ui
                    .button("Fit")
                    .on_hover_text("Fit the graph to the window (or double-click empty space)")
                    .clicked()
                {
                    intents.push(Intent::Fit);
                }
                unconnected_button(ui, scene, options, &mut intents);
                ui.separator();
                match notice {
                    Some(notice) => {
                        let color = if notice.error {
                            theme::ERROR
                        } else {
                            theme::ORANGE_SOFT
                        };
                        let response = ui
                            .add(
                                egui::Label::new(RichText::new(&notice.text).color(color))
                                    .sense(egui::Sense::click()),
                            )
                            .on_hover_text("click: copy");
                        if response.clicked() {
                            intents.push(Intent::Copy(notice.copy.clone()));
                        }
                    }
                    None => status(ui, scene),
                }
            });
        });
        intents
    }

    pub fn sidebar(&mut self, ui: &mut Ui, scene: &Scene, options: &ViewOptions) -> Vec<Intent> {
        let mut intents = Vec::new();
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                section_title(ui, "MODULES");
                let overview = matches!(scene.view, ViewRequest::Overview);
                if ui
                    .selectable_label(overview, RichText::new("◆ all modules").monospace())
                    .clicked()
                {
                    intents.push(Intent::Navigate(ViewRequest::Overview));
                }
                for entry in &scene.nav {
                    ui.horizontal(|ui| {
                        ui.add_space(entry.depth as f32 * 14.0 + 4.0);
                        match &entry.target {
                            None => {
                                let response = ui
                                    .add(
                                        egui::Label::new(
                                            RichText::new(format!("{}/", entry.label))
                                                .monospace()
                                                .color(theme::TEXT_FAINT),
                                        )
                                        .sense(egui::Sense::click()),
                                    )
                                    .on_hover_text("right-click: treat as a utility module");
                                utility_menu(&response, &entry.path, options, &mut intents);
                            }
                            Some(target) => {
                                let text = RichText::new(format!("{}/", entry.label)).monospace();
                                let text = if entry.current {
                                    text.color(theme::ORANGE)
                                } else {
                                    text
                                };
                                let response = ui.selectable_label(entry.current, text);
                                if response.clicked() {
                                    intents.push(Intent::Navigate(target.clone()));
                                }
                                utility_menu(&response, &entry.path, options, &mut intents);
                                let mut counts = format!("{} · {}", entry.public, entry.internal);
                                let mut hint = "public · internal functions".to_string();
                                if !entry.folded.is_empty() {
                                    counts.push_str(&format!(" · +{} folded", entry.folded.len()));
                                    hint.push_str(&format!(
                                        ", with the utility's submodules: {}",
                                        entry.folded.join(", ")
                                    ));
                                }
                                ui.label(RichText::new(counts).small().color(theme::TEXT_FAINT))
                                    .on_hover_text(hint);
                            }
                        }
                    });
                }
                ui.add_space(12.0);
                section_title(ui, &format!("INDIRECT CALLS ({})", scene.sites.len()));
                ui.add(
                    egui::TextEdit::singleline(&mut self.site_filter)
                        .hint_text("filter…")
                        .desired_width(f32::INFINITY),
                );
                let filter = self.site_filter.to_lowercase();
                for site in &scene.sites {
                    if !filter.is_empty()
                        && !site.text.to_lowercase().contains(&filter)
                        && !site.location.to_lowercase().contains(&filter)
                    {
                        continue;
                    }
                    let color = if site.current {
                        theme::ORANGE
                    } else {
                        theme::TEXT
                    };
                    let response = ui.selectable_label(
                        site.current,
                        RichText::new(&site.text).monospace().color(color),
                    );
                    if response.clicked() {
                        intents.push(Intent::Navigate(site.target.clone()));
                    }
                    let targets = if site.targets == 0 {
                        RichText::new("no target found").color(theme::ERROR)
                    } else {
                        RichText::new(format!(
                            "→ {} target{}",
                            site.targets,
                            if site.targets == 1 { "" } else { "s" }
                        ))
                        .color(theme::ORANGE_SOFT)
                    };
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label(targets.small());
                        ui.label(
                            RichText::new(format!("{} · {}", site.kind, site.location))
                                .small()
                                .color(theme::TEXT_FAINT),
                        );
                    });
                }
                if scene.sites_hidden > 0 {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("{} more in utility modules", scene.sites_hidden))
                            .small()
                            .color(theme::TEXT_FAINT),
                    )
                    .on_hover_text("Open a utility module to list the indirect calls it makes");
                }
            });
        intents
    }

    pub fn inspector(
        &mut self,
        ui: &mut Ui,
        scene: &Scene,
        options: &ViewOptions,
        selection: Option<&Selection>,
        can_open: bool,
    ) -> Vec<Intent> {
        let mut intents = Vec::new();
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let selected = selection.and_then(|s| match s {
                Selection::Node(key) => scene.nodes.iter().find(|n| &n.key == key).map(|n| {
                    let extra = n.open.clone().map(|open| ("Open view", open));
                    (n.title.clone(), theme::role_label(n.role).to_string(), &n.details, extra, n.source.clone(), n.module.clone())
                }),
                Selection::Edge(key) => scene.edges.iter().find(|e| &e.key == key).map(|e| {
                    let title = format!("{} → {}", scene.nodes[e.from].title, scene.nodes[e.to].title);
                    let kinds: Vec<String> = e.strands.iter().map(|s| format!("{} {}", s.count, s.style.label())).collect();
                    (title, kinds.join(", "), &e.details, None, None, None)
                }),
            });
            match selected {
                Some((title, subtitle, details, open, source, module)) => {
                    ui.label(RichText::new(title).monospace().strong().size(15.0).color(theme::ORANGE));
                    ui.label(RichText::new(subtitle).color(theme::TEXT_DIM));
                    ui.horizontal(|ui| {
                        if let Some((label, target)) = open
                            && ui.button(label).clicked()
                        {
                            intents.push(Intent::Navigate(target));
                        }
                        if let Some(source) = source {
                            if can_open && ui.button("Open in editor").clicked() {
                                intents.push(Intent::OpenSource(source.clone()));
                            }
                            if ui.button("Copy location").clicked() {
                                intents.push(Intent::Copy(format!("{}:{}", source.path.display(), source.line)));
                            }
                        }
                    });
                    if let Some(module) = module {
                        let shown = if module.is_empty() { "(root)" } else { module.as_str() };
                        let (label, hint) = if options.utilities.contains(&module) {
                            (format!("Show {shown} with arrows"), "back into the graph")
                        } else {
                            (format!("Treat {shown} as utility"), "tags on its callers instead of arrows")
                        };
                        if ui.button(label).on_hover_text(hint).clicked() {
                            intents.push(Intent::ToggleUtility(module));
                        }
                    }
                    ui.add_space(6.0);
                    details_list(ui, details, can_open, &mut intents);
                }
                None => {
                    ui.label(RichText::new(&scene.title).strong().size(15.0).color(theme::ORANGE));
                    ui.label(RichText::new(&scene.description).color(theme::TEXT_DIM));
                    ui.add_space(8.0);
                    legend(ui, scene);
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Click to inspect · double-click to open · drag to pan · wheel to zoom")
                            .small()
                            .color(theme::TEXT_FAINT),
                    );
                }
            }
        });
        intents
    }

    pub fn log_panel(&mut self, ui: &mut Ui, scene: &Scene) {
        let revision = logging::revision();
        if revision != self.log_revision {
            self.log_revision = revision;
            self.log = logging::recent(400);
        }
        ui.horizontal(|ui| {
            section_title(ui, "LOG");
            if !scene.diagnostics.is_empty() {
                ui.label(
                    RichText::new(format!("{} parse errors", scene.diagnostics.len()))
                        .color(theme::ERROR),
                );
            }
        });
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for diagnostic in &scene.diagnostics {
                    ui.label(
                        RichText::new(diagnostic)
                            .monospace()
                            .small()
                            .color(theme::ERROR),
                    );
                }
                for record in &self.log {
                    let color = match record.level {
                        Level::Error => theme::ERROR,
                        Level::Warn => theme::AMBER,
                        Level::Info => theme::TEXT_DIM,
                        Level::Debug => theme::TEXT_FAINT,
                    };
                    let line = format!(
                        "{:8.2}  {:<16} {}",
                        record.seconds, record.source, record.message
                    );
                    ui.label(RichText::new(line).monospace().small().color(color));
                }
            });
    }
}

fn section_title(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .small()
            .strong()
            .color(theme::TEXT_FAINT),
    );
}

fn status(ui: &mut Ui, scene: &Scene) {
    let s = &scene.status;
    if !s.message.is_empty() {
        let color = if s.busy {
            theme::ORANGE_SOFT
        } else {
            theme::ERROR
        };
        ui.label(RichText::new(&s.message).color(color));
    }
    if s.busy {
        ui.spinner();
    }
    let age = s
        .updated
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map(|d| match d.as_secs() {
            0..=59 => format!("{}s ago", d.as_secs()),
            60..=3599 => format!("{}m ago", d.as_secs() / 60),
            n => format!("{}h ago", n / 3600),
        })
        .unwrap_or_default();
    let summary = format!(
        "gen {} · {} modules · {} fns · {} calls · {} indirect{}",
        s.generation,
        s.modules,
        s.functions,
        s.calls,
        s.indirect_sites,
        if age.is_empty() {
            String::new()
        } else {
            format!(" · {age}")
        }
    );
    ui.label(RichText::new(summary).small().color(theme::TEXT_DIM));
    if s.errors > 0 {
        ui.label(
            RichText::new(format!("{} errors", s.errors))
                .small()
                .color(theme::ERROR),
        );
    }
    if s.open_sites > 0 {
        ui.label(
            RichText::new(format!("{} unresolved indirect", s.open_sites))
                .small()
                .color(theme::AMBER),
        );
    }
}

fn details_list(ui: &mut Ui, details: &[Detail], can_open: bool, intents: &mut Vec<Intent>) {
    for detail in details {
        if detail.heading {
            ui.add_space(6.0);
            ui.label(
                RichText::new(&detail.text)
                    .strong()
                    .color(theme::ORANGE_SOFT),
            );
            continue;
        }
        ui.horizontal_wrapped(|ui| {
            if !detail.label.is_empty() {
                ui.label(
                    RichText::new(&detail.label)
                        .small()
                        .color(theme::TEXT_FAINT),
                );
            }
            let text = RichText::new(&detail.text).monospace();
            match &detail.link {
                Some(link) => {
                    if ui.link(text.color(theme::TEXT)).clicked() {
                        intents.push(Intent::Navigate(link.clone()));
                    }
                }
                None => {
                    ui.label(text);
                }
            }
            if let Some(source) = &detail.source {
                let response = ui
                    .add(
                        egui::Label::new(
                            RichText::new(&source.label).small().color(theme::TEXT_DIM),
                        )
                        .sense(egui::Sense::click()),
                    )
                    .on_hover_text(if can_open {
                        "click: open in editor"
                    } else {
                        "click: copy location"
                    });
                if response.clicked() {
                    intents.push(if can_open {
                        Intent::OpenSource(source.clone())
                    } else {
                        Intent::Copy(format!("{}:{}", source.path.display(), source.line))
                    });
                }
            }
        });
    }
}

/// The context menu of a sidebar tree entry: treat the module or directory
/// at `path` as a utility, or stop.
fn utility_menu(
    response: &egui::Response,
    path: &str,
    options: &ViewOptions,
    intents: &mut Vec<Intent>,
) {
    response.context_menu(|ui| {
        let shown = if path.is_empty() { "(root)" } else { path };
        let label = if options.utilities.contains(path) {
            format!("Show {shown} with arrows")
        } else {
            format!("Treat {shown} as utility")
        };
        if ui.button(label).clicked() {
            intents.push(Intent::ToggleUtility(path.to_string()));
            ui.close();
        }
    });
}

/// Shows or hides the functions of a module's view that have no arrow to or
/// from them; enabled in a module's view only.
fn unconnected_button(
    ui: &mut Ui,
    scene: &Scene,
    options: &ViewOptions,
    intents: &mut Vec<Intent>,
) {
    let in_module = matches!(scene.view, ViewRequest::Module { .. });
    let hidden = scene.unconnected_hidden;
    let label = if options.hide_unconnected && hidden > 0 {
        format!("Hide unconnected ({hidden})")
    } else {
        "Hide unconnected".to_string()
    };
    let hover = match (options.hide_unconnected, hidden) {
        (false, _) => "Hide the functions with no arrow to or from them".to_string(),
        (true, 0) => "No function is hidden here. Click to show all functions".to_string(),
        (true, 1) => "1 function with no arrow is hidden. Click to show it".to_string(),
        (true, n) => format!("{n} functions with no arrow are hidden. Click to show them"),
    };
    if ui
        .add_enabled(
            in_module,
            egui::Button::selectable(options.hide_unconnected, label),
        )
        .on_hover_text(hover)
        .on_disabled_hover_text("Open a module to hide its functions with no arrow")
        .clicked()
    {
        intents.push(Intent::ToggleUnconnected);
    }
}

/// Library tags, unconnected functions and the utility modules.
fn view_menu(ui: &mut Ui, options: &ViewOptions, intents: &mut Vec<Intent>) {
    ui.label(
        RichText::new("Library tags")
            .small()
            .color(theme::TEXT_FAINT),
    );
    for (value, label) in [
        (LibraryTags::None, "none"),
        (LibraryTags::Added, "added libraries (packages, crates)"),
        (LibraryTags::All, "all, with std and libc"),
    ] {
        if ui.radio(options.libraries == value, label).clicked() {
            intents.push(Intent::SetLibraries(value));
            ui.close();
        }
    }
    ui.separator();
    let mut hide = options.hide_unconnected;
    if ui
        .checkbox(&mut hide, "Hide unconnected functions")
        .on_hover_text("In a module's view, leave out the functions with no arrow to or from them")
        .clicked()
    {
        intents.push(Intent::ToggleUnconnected);
        ui.close();
    }
    ui.separator();
    ui.label(
        RichText::new("Utility modules (tags, no arrows)")
            .small()
            .color(theme::TEXT_FAINT),
    );
    if options.utilities.is_empty() {
        ui.label(
            RichText::new(concat!(
                "none: select a module and choose\n",
                "\"Treat as utility\", or right-click\n",
                "a directory in the sidebar",
            ))
            .small()
            .color(theme::TEXT_DIM),
        );
    }
    for module in &options.utilities {
        let shown = if module.is_empty() {
            "(root)"
        } else {
            module.as_str()
        };
        if ui
            .button(format!("×  {shown}"))
            .on_hover_text("show with arrows again")
            .clicked()
        {
            intents.push(Intent::ToggleUtility(module.clone()));
            ui.close();
        }
    }
}

fn legend(ui: &mut Ui, scene: &Scene) {
    section_title(ui, "LEGEND");
    let mut roles: Vec<NodeRole> = Vec::new();
    for node in &scene.nodes {
        if !roles.contains(&node.role) {
            roles.push(node.role);
        }
    }
    for role in roles {
        let look = theme::node(role);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(26.0, 14.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, 3.0, look.fill);
            ui.painter().rect_stroke(
                rect,
                3.0,
                egui::Stroke::new(1.5, look.border),
                egui::StrokeKind::Inside,
            );
            ui.label(theme::role_label(role));
        });
    }
    let mut styles: Vec<EdgeStyle> = Vec::new();
    for edge in &scene.edges {
        for strand in &edge.strands {
            if !styles.contains(&strand.style) {
                styles.push(strand.style);
            }
        }
    }
    let mut kinds: Vec<(TagKind, bool)> = Vec::new();
    for tag in scene.nodes.iter().flat_map(|n| &n.tags) {
        if !kinds.contains(&(tag.kind, tag.include_only)) {
            kinds.push((tag.kind, tag.include_only));
        }
    }
    kinds.sort_by_key(|(k, include_only)| (*k as u8, *include_only));
    for (kind, include_only) in kinds {
        let (fill, border, text) = theme::tag(kind, include_only);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(26.0, 14.0), egui::Sense::hover());
            let pill = egui::Rect::from_center_size(rect.center(), egui::vec2(24.0, 11.0));
            ui.painter().rect_filled(pill, 3.0, fill);
            ui.painter().rect_stroke(
                pill,
                3.0,
                egui::Stroke::new(1.0, border),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                pill.center(),
                egui::Align2::CENTER_CENTER,
                "ab",
                egui::FontId::monospace(8.0),
                text,
            );
            if include_only {
                let (circle, letter) = theme::include_mark();
                let center = pill.right_top() + egui::vec2(-1.0, 1.0);
                ui.painter().circle_filled(center, 4.0, circle);
                ui.painter().text(
                    center,
                    egui::Align2::CENTER_CENTER,
                    "i",
                    egui::FontId::proportional(7.0),
                    letter,
                );
            }
            ui.label(match (kind, include_only) {
                (TagKind::Utility, _) => "calls this utility module",
                (TagKind::Library, false) => "calls into this library",
                (TagKind::Library, true) if scene.imports => {
                    "imports this library, calls nothing in it"
                }
                (TagKind::Library, true) => "includes this library, calls nothing in it",
            });
        });
    }
    styles.sort();
    for style in styles {
        let look = theme::edge(style);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(26.0, 14.0), egui::Sense::hover());
            let line = [rect.left_center(), rect.right_center()];
            let stroke = egui::Stroke::new(look.width + 0.4, look.color);
            match look.dash {
                None => {
                    ui.painter().line_segment(line, stroke);
                }
                Some((dash, gap)) => {
                    ui.painter()
                        .extend(egui::Shape::dashed_line(&line, stroke, dash, gap));
                }
            }
            ui.label(style.label());
        });
    }
}
