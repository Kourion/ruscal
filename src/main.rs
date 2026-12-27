//! ruscal: wiring only.
//!
//! Every top-level module is entered once, in this order:
//! cli → logging → one-shot mode: analysis → report / graph → export
//!               → window mode:   watcher → analysis → graph → launcher → ui
//! (except that the window's renderer is chosen first, before any thread starts)
//! (the window's Export menu reaches `export` through a closure built here).
//!
//! Threads and the channels between them:
//!
//! ```text
//!  watcher ──changed files──▶ analysis ──AnalysisEvent──▶ graph ──Scene──▶ ui (main thread)
//!                                                           ▲                │
//!                                                           └──ViewRequest───┘
//! ```

mod analysis;
mod cli;
mod export;
mod graph;
mod launcher;
mod logging;
mod model;
mod palette;
mod report;
mod scene;
mod ui;
mod watcher;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{bounded, unbounded};

fn main() {
    let args = cli::parse();
    logging::init(
        logging::Level::parse(&args.log_level).unwrap_or(logging::Level::Info),
        args.log_file.as_deref(),
    );

    let root = args.root.clone().unwrap_or_else(|| PathBuf::from("."));
    let root = root.canonicalize().unwrap_or(root);
    let (options, languages) = match view_options(&args).and_then(|o| Ok((o, languages(&args)?))) {
        Ok(chosen) => chosen,
        Err(message) => {
            eprintln!("ruscal: {message}");
            std::process::exit(2);
        }
    };
    let settings = analysis::Settings {
        root: root.clone(),
        compile_commands: args.compile_commands.clone(),
        extra_args: args.extra_args.clone(),
        exclude: args.exclude.clone(),
        languages,
        exclude_functions: args.exclude_functions.clone(),
    };

    if args.report || args.export.is_some() || args.dump_model.is_some() {
        if let Err(message) = one_shot(&args, &settings, &options) {
            eprintln!("ruscal: {message}");
            std::process::exit(1);
        }
        return;
    }

    // Changes the environment, so before the first thread.
    ui::renderer::choose();

    let (changes_tx, changes_rx) = unbounded();
    let (analysis_tx, analysis_rx) = unbounded();
    let (requests_tx, requests_rx) = unbounded();
    let (scenes_tx, scenes_rx) = unbounded();

    let watch = watcher::spawn(
        watcher::Settings {
            root: root.clone(),
            poll: args.poll,
            poll_interval: Duration::from_millis(1000),
            quiet_period: Duration::from_millis(300),
            is_relevant: Box::new(|path: &Path| {
                analysis::is_relevant_file(path)
                    && !path.components().any(|c| c.as_os_str() == "CMakeFiles")
            }),
        },
        changes_tx,
    );
    if let Err(message) = &watch {
        crate::warn!("live updates disabled: {message}");
    }

    // The languages to analyse: given, the only ones there, or asked for.
    let (languages_tx, languages_rx) = bounded(1);
    let mut question = None;
    if settings.languages.is_empty() {
        let found = analysis::detect(&settings);
        let mut choices = analysis::choices(&found);
        if choices.len() > 1 {
            question = Some(ui::Question {
                title: "Which part should ruscal analyse?".to_string(),
                text: format!(
                    "{} holds a {} project. Python is analysed on its own.",
                    root.display(),
                    model::Language::list(&found)
                ),
                options: choices.iter().map(|c| model::Language::list(c)).collect(),
                answer: Box::new(move |index| {
                    let _ = languages_tx.send(choices.swap_remove(index));
                }),
            });
        } else {
            let _ = languages_tx.send(choices.pop().unwrap_or_default());
        }
    } else {
        let _ = languages_tx.send(settings.languages.clone());
    }
    analysis::spawn(settings, languages_rx, changes_rx, analysis_tx);

    let first_view = match args.open.as_deref().map(scene::ViewRequest::parse) {
        Some(Some(view)) => view,
        Some(None) => {
            crate::warn!(
                "ignoring --open: expected modules, module:<dir>[#fn] or pointers[#file:line]"
            );
            scene::ViewRequest::Overview
        }
        None => scene::ViewRequest::Overview,
    };
    let _ = requests_tx.send(scene::Request {
        view: first_view,
        options: options.clone(),
    });

    let waker: ui::Waker = Arc::default();
    let graph_waker = waker.clone();
    graph::spawn(analysis_rx, requests_rx, scenes_tx, move || {
        if let Some(wake) = graph_waker.get() {
            wake();
        }
    });

    let open_source = launcher::from_template(args.editor.as_deref()).map(|launcher| {
        Box::new(move |source: &scene::SourceRef| {
            launcher.open(&source.path, source.line, source.column)
        }) as ui::SourceOpener
    });

    let export_dir = args
        .export_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    let exporter: ui::Exporter =
        Box::new(move |scene: &scene::Scene, format: scene::ExportFormat| {
            let path = export_dir.join(export::file_name(scene, format));
            export::write(scene, &path, format).map(|()| path.canonicalize().unwrap_or(path))
        });

    let window_title = format!("ruscal — {}", root.display());
    let settings = ui::Settings {
        window_title,
        options,
        open_source,
        export: exporter,
        question,
    };
    if let Err(message) = ui::run(settings, scenes_rx, requests_tx, waker) {
        eprintln!("ruscal: {message}");
        std::process::exit(1);
    }
    drop(watch);
}

/// `--language`, checked.
fn languages(args: &cli::Args) -> Result<Vec<model::Language>, String> {
    let mut languages = Vec::new();
    for text in &args.languages {
        for part in text.split(',').filter(|p| !p.trim().is_empty()) {
            let language = model::Language::parse(part)
                .ok_or(format!("--language {part:?}: expected cpp, rust or python"))?;
            if !languages.contains(&language) {
                languages.push(language);
            }
        }
    }
    analysis::check_languages(&languages)?;
    Ok(languages)
}

/// `--report`, `--export` and `--dump-model`: analyse once, write, exit.
/// `--utility`, `--libraries` and `--hide-unconnected` as view options.
fn view_options(args: &cli::Args) -> Result<scene::ViewOptions, String> {
    let libraries = scene::LibraryTags::parse(&args.libraries).ok_or(format!(
        "--libraries {:?}: expected none, added or all",
        args.libraries
    ))?;
    Ok(scene::ViewOptions {
        utilities: args
            .utility
            .iter()
            .map(|m| {
                if m == "(root)" {
                    String::new()
                } else {
                    m.trim_matches('/').to_string()
                }
            })
            .collect(),
        libraries,
        hide_unconnected: args.hide_unconnected,
    })
}

fn one_shot(
    args: &cli::Args,
    settings: &analysis::Settings,
    options: &scene::ViewOptions,
) -> Result<(), String> {
    let program = analysis::analyze_once(settings)?;
    if let Some(path) = &args.dump_model {
        std::fs::write(path, report::dump(&program))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    if args.report {
        print!("{}", report::render(&program));
    }
    if let Some(path) = &args.export {
        let format = scene::ExportFormat::for_path(path)
            .ok_or("--export needs a file name ending in .svg or .png")?;
        let view = match args.open.as_deref() {
            Some(text) => scene::ViewRequest::parse(text)
                .ok_or(format!("cannot understand --open {text:?}"))?,
            None => scene::ViewRequest::Overview,
        };
        let scene = graph::compose(&program, &view, options);
        export::write(&scene, path, format)?;
        eprintln!("wrote {} ({})", path.display(), scene.title);
    }
    Ok(())
}
