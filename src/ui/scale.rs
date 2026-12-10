//! The window's scale: everything in the window, text, panels and graph,
//! grows with Ctrl+= (or Ctrl++) and shrinks with Ctrl+-, in a browser's
//! steps; Ctrl+0 goes back to 100%. The scale multiplies the one the desktop
//! sets, and is kept between runs in `$XDG_CONFIG_HOME/ruscal/scale`
//! (`~/.config/ruscal/scale`).

use std::path::PathBuf;

use eframe::egui::{self, Key, Modifiers};

use super::intent::Scale;
use crate::warn;

/// The scales Ctrl+= and Ctrl+- step through, as in a browser.
const STEPS: [f32; 13] = [
    0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0,
];

/// The scale after one step from `current`. A scale between two steps, as in
/// an edited file, goes to the nearer step in that direction.
pub fn next(current: f32, step: Scale) -> f32 {
    const SLACK: f32 = 0.001;
    match step {
        Scale::Reset => 1.0,
        Scale::Larger => STEPS
            .into_iter()
            .find(|&s| s > current + SLACK)
            .unwrap_or(STEPS[STEPS.len() - 1]),
        Scale::Smaller => STEPS
            .into_iter()
            .rev()
            .find(|&s| s < current - SLACK)
            .unwrap_or(STEPS[0]),
    }
}

pub fn can_grow(current: f32) -> bool {
    next(current, Scale::Larger) > current
}

pub fn can_shrink(current: f32) -> bool {
    next(current, Scale::Smaller) < current
}

/// Takes this frame's Ctrl+=, Ctrl++, Ctrl+- or Ctrl+0, before any widget
/// sees it. The keypad's + and - count too.
pub fn shortcut(ctx: &egui::Context) -> Option<Scale> {
    ctx.input_mut(|i| {
        if i.consume_key(Modifiers::COMMAND, Key::Num0) {
            Some(Scale::Reset)
        } else if i.consume_key(Modifiers::COMMAND, Key::Plus)
            || i.consume_key(Modifiers::COMMAND, Key::Equals)
        {
            Some(Scale::Larger)
        } else if i.consume_key(Modifiers::COMMAND, Key::Minus) {
            Some(Scale::Smaller)
        } else {
            None
        }
    })
}

/// The scale kept from the last run, or 100%.
pub fn load() -> f32 {
    file()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| text.trim().parse::<f32>().ok())
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .map_or(1.0, |scale| scale.clamp(STEPS[0], STEPS[STEPS.len() - 1]))
}

/// Keeps `scale` for the next run.
pub fn save(scale: f32) {
    let Some(path) = file() else {
        return;
    };
    let written = match path.parent() {
        Some(dir) => std::fs::create_dir_all(dir),
        None => Ok(()),
    }
    .and_then(|()| std::fs::write(&path, format!("{scale}\n")));
    if let Err(err) = written {
        warn!("cannot keep the window scale in {}: {err}", path.display());
    }
}

fn file() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("ruscal").join("scale"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_like_a_browser() {
        let mut scale = 1.0;
        let mut seen = Vec::new();
        for _ in 0..5 {
            scale = next(scale, Scale::Larger);
            seen.push(scale);
        }
        assert_eq!(seen, [1.1, 1.25, 1.5, 1.75, 2.0]);
        assert_eq!(next(2.0, Scale::Smaller), 1.75);
        assert_eq!(next(1.0, Scale::Smaller), 0.9);
        assert_eq!(next(2.5, Scale::Reset), 1.0);
    }

    #[test]
    fn stops_at_the_ends() {
        assert_eq!(next(3.0, Scale::Larger), 3.0);
        assert_eq!(next(0.5, Scale::Smaller), 0.5);
        assert!(!can_grow(3.0) && can_shrink(3.0));
        assert!(!can_shrink(0.5) && can_grow(0.5));
    }

    #[test]
    fn a_scale_between_steps_goes_to_the_nearer_step() {
        assert_eq!(next(1.3, Scale::Larger), 1.5);
        assert_eq!(next(1.3, Scale::Smaller), 1.25);
    }
}
