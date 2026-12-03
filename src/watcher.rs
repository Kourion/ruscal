//! Watches a directory tree and reports batches of changed files.
//!
//! File-system events are debounced: after the first relevant event the
//! watcher waits until the tree has been quiet for `quiet_period`, then sends
//! every changed path of that burst as one batch. Editors that save through
//! temporary files therefore cause one batch, not five.
//!
//! On WSL, files on Windows drives (`/mnt/c/...`) do not produce inotify
//! events when Windows programs change them, so such trees are polled.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use notify::{Config, EventKind, PollWatcher, RecursiveMode, Watcher};

use crate::{info, warn};

pub struct Settings {
    pub root: PathBuf,
    /// Force polling even where inotify would work.
    pub poll: bool,
    pub poll_interval: Duration,
    pub quiet_period: Duration,
    /// Which changed paths are worth reporting.
    pub is_relevant: Box<dyn Fn(&Path) -> bool + Send>,
}

/// Keeps the watch alive; dropping it stops watching.
pub struct Watch {
    _watcher: Box<dyn Watcher + Send>,
}

pub fn spawn(settings: Settings, batches: Sender<Vec<PathBuf>>) -> Result<Watch, String> {
    let (events_tx, events_rx) = crossbeam_channel::unbounded();
    let handler = move |event: notify::Result<notify::Event>| {
        let _ = events_tx.send(event);
    };
    let poll = settings.poll || is_wsl_windows_drive(&settings.root);
    let mut watcher: Box<dyn Watcher + Send> = if poll {
        info!(
            "polling {} every {:?}",
            settings.root.display(),
            settings.poll_interval
        );
        let config = Config::default().with_poll_interval(settings.poll_interval);
        Box::new(
            PollWatcher::new(handler, config)
                .map_err(|e| format!("cannot poll {}: {e}", settings.root.display()))?,
        )
    } else {
        info!("watching {} with inotify", settings.root.display());
        Box::new(notify::recommended_watcher(handler).map_err(|e| format!("cannot watch: {e}"))?)
    };
    watcher
        .watch(&settings.root, RecursiveMode::Recursive)
        .map_err(|e| format!("cannot watch {}: {e}", settings.root.display()))?;

    let quiet_period = settings.quiet_period;
    let is_relevant = settings.is_relevant;
    std::thread::Builder::new()
        .name("watcher".into())
        .spawn(move || debounce(events_rx, batches, is_relevant, quiet_period))
        .map_err(|e| format!("cannot start watcher thread: {e}"))?;
    Ok(Watch { _watcher: watcher })
}

fn debounce(
    events: Receiver<notify::Result<notify::Event>>,
    batches: Sender<Vec<PathBuf>>,
    is_relevant: Box<dyn Fn(&Path) -> bool + Send>,
    quiet_period: Duration,
) {
    let mut batch = BTreeSet::new();
    loop {
        let event = if batch.is_empty() {
            match events.recv() {
                Ok(event) => event,
                Err(_) => return,
            }
        } else {
            match events.recv_timeout(quiet_period) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => {
                    let paths: Vec<PathBuf> = std::mem::take(&mut batch).into_iter().collect();
                    info!("{} file(s) changed", paths.len());
                    if batches.send(paths).is_err() {
                        return;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        };
        match event {
            Ok(event) if !matches!(event.kind, EventKind::Access(_)) => {
                batch.extend(event.paths.into_iter().filter(|p| is_relevant(p)));
            }
            Ok(_) => {}
            Err(err) => warn!("watch error: {err}"),
        }
    }
}

/// `/mnt/<drive letter>/…` while running under WSL.
fn is_wsl_windows_drive(root: &Path) -> bool {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut parts = root.components().skip(1);
    let on_mnt = parts.next().is_some_and(|c| c.as_os_str() == "mnt");
    let drive = parts.next().is_some_and(|c| c.as_os_str().len() == 1);
    let wsl = std::fs::read_to_string("/proc/version")
        .is_ok_and(|v| v.to_lowercase().contains("microsoft"));
    on_mnt && drive && wsl
}
