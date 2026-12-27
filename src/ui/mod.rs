//! The window. Runs on the main thread (the GUI loop).
//!
//! Module group:
//! - `theme`  colours and egui style
//! - `intent` what the parts below ask the app to do
//! - `shell`  panels around the graph (navigation, inspector, log)
//! - `canvas` the graph itself
//! - `cycles` the window of circular dependencies
//! - `renderer` which OpenGL renderer to ask Mesa for
//!
//! The app holds the UI state (current scene, selection, history, view
//! options), receives scenes from the graph thread, sends requests back, and
//! applies the intents its parts return.

mod canvas;
mod cycles;
mod intent;
pub mod renderer;
mod shell;
mod theme;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use eframe::egui;

use crate::scene::{ExportFormat, Request, Scene, SourceRef, ViewOptions, ViewRequest};
use crate::{info, warn};
use canvas::Canvas;
use cycles::CyclesWindow;
use intent::{Intent, Selection};
use shell::Shell;

/// Wakes the GUI from another thread; filled in once the window exists.
pub type Waker = Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>;

/// Opens a source location in an editor.
pub type SourceOpener = Box<dyn Fn(&SourceRef) -> Result<(), String>>;

/// Writes a scene to a file and returns where it went.
pub type Exporter = Box<dyn Fn(&Scene, ExportFormat) -> Result<PathBuf, String>>;

pub struct Settings {
    pub window_title: String,
    /// The options the first request was sent with.
    pub options: ViewOptions,
    pub open_source: Option<SourceOpener>,
    pub export: Exporter,
    /// Asked in a popup as soon as the window opens.
    pub question: Option<Question>,
}

/// A question the window asks before anything else, such as which of the
/// project's languages to analyse.
pub struct Question {
    pub title: String,
    pub text: String,
    /// One button each.
    pub options: Vec<String>,
    /// Called once, with the index of the option chosen.
    pub answer: Box<dyn FnOnce(usize)>,
}

/// How long a notice stays in the top bar.
const NOTICE_SECONDS: u64 = 10;

pub fn run(
    settings: Settings,
    scenes: Receiver<Arc<Scene>>,
    requests: Sender<Request>,
    waker: Waker,
) -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(settings.window_title.clone())
            .with_inner_size([1480.0, 900.0])
            .with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native(
        "ruscal",
        options,
        Box::new(move |creation| {
            theme::apply(&creation.egui_ctx);
            let ctx = creation.egui_ctx.clone();
            let _ = waker.set(Box::new(move || ctx.request_repaint()));
            Ok(Box::new(App::new(settings, scenes, requests)))
        }),
    )
    .map_err(|e| format!("cannot open the window: {e}"))
}

struct App {
    scenes: Receiver<Arc<Scene>>,
    requests: Sender<Request>,
    open_source: Option<SourceOpener>,
    scene: Arc<Scene>,
    selection: Option<Selection>,
    history: Vec<ViewRequest>,
    options: ViewOptions,
    canvas: Canvas,
    shell: Shell,
    log_open: bool,
    cycles: CyclesWindow,
    export: Exporter,
    notice: Option<(shell::Notice, Instant)>,
    question: Option<Question>,
}

impl App {
    fn new(settings: Settings, scenes: Receiver<Arc<Scene>>, requests: Sender<Request>) -> Self {
        App {
            scenes,
            requests,
            options: settings.options,
            open_source: settings.open_source,
            export: settings.export,
            question: settings.question,
            notice: None,
            scene: Arc::new(Scene::default()),
            selection: None,
            history: Vec::new(),
            canvas: Canvas::new(),
            shell: Shell::default(),
            log_open: false,
            cycles: CyclesWindow::default(),
        }
    }

    fn accept(&mut self, scene: Arc<Scene>) {
        let same_view = scene.view == self.scene.view;
        let was_empty = self.scene.nodes.is_empty();
        if !same_view || was_empty {
            self.canvas.request_fit();
        }
        // Keep the selection if its node or edge still exists.
        let still_there = match &self.selection {
            Some(Selection::Node(key)) => scene.nodes.iter().any(|n| &n.key == key),
            Some(Selection::Edge(key)) => scene.edges.iter().any(|e| &e.key == key),
            None => true,
        };
        if !still_there || !same_view {
            self.selection = None;
        }
        self.scene = scene;
    }

    fn send(&self, view: ViewRequest) {
        let _ = self.requests.send(Request {
            view,
            options: self.options.clone(),
        });
    }

    fn apply(&mut self, intent: Intent, ctx: &egui::Context) {
        match intent {
            Intent::Navigate(request) => {
                if request != self.scene.view {
                    self.history.push(self.scene.view.clone());
                    self.history.truncate(200);
                    self.send(request);
                }
            }
            Intent::Back => {
                if let Some(request) = self.history.pop() {
                    self.send(request);
                }
            }
            Intent::ToggleUtility(module) => {
                if !self.options.utilities.remove(&module) {
                    info!("treating {module} as a utility module");
                    self.options.utilities.insert(module);
                }
                self.send(self.scene.view.clone());
            }
            Intent::SetLibraries(libraries) => {
                self.options.libraries = libraries;
                self.send(self.scene.view.clone());
            }
            Intent::ToggleUnconnected => {
                self.options.hide_unconnected = !self.options.hide_unconnected;
                self.send(self.scene.view.clone());
            }
            Intent::Select(selection) => self.selection = selection,
            Intent::OpenSource(source) => match &self.open_source {
                Some(open) => match open(&source) {
                    Ok(()) => info!("opened {}", source.label),
                    Err(err) => warn!("cannot open {}: {err}", source.label),
                },
                None => ctx.copy_text(format!("{}:{}", source.path.display(), source.line)),
            },
            Intent::Copy(text) => {
                info!("copied {text}");
                ctx.copy_text(text);
            }
            Intent::Fit => self.canvas.request_fit(),
            Intent::Export(format) => {
                let notice = match (self.export)(&self.scene, format) {
                    Ok(path) => {
                        info!("exported {}", path.display());
                        let text = format!(
                            "exported {}",
                            path.file_name()
                                .map_or_else(String::new, |n| n.to_string_lossy().to_string())
                        );
                        shell::Notice {
                            text,
                            copy: path.display().to_string(),
                            error: false,
                        }
                    }
                    Err(message) => {
                        warn!("export failed: {message}");
                        shell::Notice {
                            text: format!("export failed: {message}"),
                            copy: message,
                            error: true,
                        }
                    }
                };
                self.notice = Some((notice, Instant::now()));
            }
        }
    }
}

impl App {
    /// Shows the open question until one of its options is chosen.
    fn ask(&mut self, ctx: &egui::Context) {
        let Some(question) = &self.question else {
            return;
        };
        let mut chosen = None;
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(egui::Margin::same(18));
        egui::Modal::new(egui::Id::unique("question"))
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.heading(&question.title);
                ui.add_space(6.0);
                ui.label(&question.text);
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    for (index, option) in question.options.iter().enumerate() {
                        if ui.button(option).clicked() {
                            chosen = Some(index);
                        }
                    }
                });
            });
        if let Some(index) = chosen
            && let Some(question) = self.question.take()
        {
            info!("chose {}", question.options[index]);
            (question.answer)(index);
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(scene) = self.scenes.try_recv() {
            self.accept(scene);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let scene = self.scene.clone();
        let mut intents = Vec::new();
        if ctx.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::ArrowLeft)) {
            intents.push(Intent::Back);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            intents.push(Intent::Select(None));
        }
        // egui zooms the window in on Ctrl+= and Ctrl+Plus only. On a Japanese
        // keyboard + is Shift+;, so browsers there zoom in on Ctrl+;, as they
        // do on Ctrl+= with a US keyboard. Under WSLg such a keyboard often
        // gets a US keymap, where Shift+; is not + at all.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Semicolon)) {
            egui::gui_zoom::zoom_in(&ctx);
        }
        let bar = egui::Frame::new()
            .fill(theme::PANEL)
            .inner_margin(egui::Margin::symmetric(10, 7));
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed().as_secs() >= NOTICE_SECONDS)
        {
            self.notice = None;
        }
        let notice = self.notice.as_ref().map(|(n, _)| n);
        egui::Panel::top("top").frame(bar).show(ui, |ui| {
            intents.extend(self.shell.top_bar(
                ui,
                &scene,
                &self.options,
                !self.history.is_empty(),
                &mut self.log_open,
                &mut self.cycles,
                notice,
            ));
        });
        let side = egui::Frame::new()
            .fill(theme::PANEL)
            .inner_margin(egui::Margin::same(10));
        if self.log_open {
            egui::Panel::bottom("log")
                .frame(side)
                .resizable(true)
                .default_size(190.0)
                .show(ui, |ui| {
                    self.shell.log_panel(ui, &scene);
                });
        }
        egui::Panel::left("navigation")
            .frame(side)
            .resizable(true)
            .default_size(270.0)
            .show(ui, |ui| {
                intents.extend(self.shell.sidebar(ui, &scene, &self.options));
            });
        egui::Panel::right("inspector")
            .frame(side)
            .resizable(true)
            .default_size(340.0)
            .show(ui, |ui| {
                intents.extend(self.shell.inspector(
                    ui,
                    &scene,
                    &self.options,
                    self.selection.as_ref(),
                    self.open_source.is_some(),
                ));
            });
        intents.extend(self.cycles.show(&ctx, &scene));
        let highlight = self
            .cycles
            .chosen(&scene)
            .map(|cycle| cycles::highlight(&scene, cycle));
        egui::CentralPanel::no_frame().show(ui, |ui| {
            intents.extend(self.canvas.show(
                ui,
                &scene,
                self.selection.as_ref(),
                highlight.as_ref(),
            ));
        });
        for intent in intents {
            self.apply(intent, &ctx);
        }
        self.ask(&ctx);
        // Keeps the "updated … ago" text and the spinner moving.
        ctx.request_repaint_after(Duration::from_millis(if scene.status.busy {
            100
        } else {
            1000
        }));
    }
}
