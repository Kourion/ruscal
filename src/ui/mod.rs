//! The window. Runs on the main thread (the GUI loop).
//!
//! Module group:
//! - `theme`  colours and egui style
//! - `intent` what the parts below ask the app to do
//! - `shell`  panels around the graph (navigation, inspector, log)
//! - `canvas` the graph itself
//!
//! The app holds the UI state (current scene, selection, history, view
//! options), receives scenes from the graph thread, sends requests back, and
//! applies the intents its parts return.

mod canvas;
mod intent;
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
                intents.extend(self.shell.sidebar(ui, &scene));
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
        egui::CentralPanel::no_frame().show(ui, |ui| {
            intents.extend(self.canvas.show(ui, &scene, self.selection.as_ref()));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    /// Where the text `wanted` is drawn, at its centre.
    fn find_text(shapes: &[egui::Shape], wanted: &str) -> Option<egui::Pos2> {
        shapes.iter().find_map(|shape| match shape {
            egui::Shape::Text(text) if text.galley.text() == wanted => {
                Some(text.pos + text.galley.rect.center().to_vec2())
            }
            egui::Shape::Vec(inner) => find_text(inner, wanted),
            _ => None,
        })
    }

    #[test]
    fn the_question_is_answered_with_the_option_clicked() {
        let chosen = Rc::new(Cell::new(None));
        let answer = chosen.clone();
        let (_scene_sender, scenes) = crossbeam_channel::unbounded();
        let (requests, _request_receiver) = crossbeam_channel::unbounded();
        let mut app = App::new(
            Settings {
                window_title: String::new(),
                options: ViewOptions::default(),
                open_source: None,
                export: Box::new(|_, _| Err(String::new())),
                question: Some(Question {
                    title: "Which part should ruscal analyse?".to_string(),
                    text: "The folder holds a Rust and Python project.".to_string(),
                    options: vec!["Rust".to_string(), "Python".to_string()],
                    answer: Box::new(move |index| answer.set(Some(index))),
                }),
            },
            scenes,
            requests,
        );
        let ctx = egui::Context::default();
        let mut time = 0.0;
        let mut frame = |app: &mut App, events: Vec<egui::Event>| {
            time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let output = ctx.run_pass(input, |ctx| app.ask(ctx));
            let shapes: Vec<egui::Shape> = output.shapes.into_iter().map(|c| c.shape).collect();
            shapes
        };
        let mut shapes = Vec::new();
        for _ in 0..5 {
            shapes = frame(&mut app, Vec::new());
        }
        assert!(find_text(&shapes, "Which part should ruscal analyse?").is_some());
        let python = find_text(&shapes, "Python").expect("a Python button");
        let click = |pressed| egui::Event::PointerButton {
            pos: python,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        frame(&mut app, vec![egui::Event::PointerMoved(python)]);
        frame(&mut app, vec![click(true)]);
        frame(&mut app, vec![click(false)]);
        assert_eq!(chosen.get(), Some(1));
        assert!(app.question.is_none(), "asked once");
        let shapes = frame(&mut app, Vec::new());
        assert!(find_text(&shapes, "Python").is_none(), "the popup is gone");
    }
}
