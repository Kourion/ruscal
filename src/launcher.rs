//! Opens a source location in an external editor.
//!
//! The command comes from a template such as `code -g {file}:{line}:{column}`.
//! Without a template, VS Code is used when `code` is on the PATH (on WSL this
//! is the Windows VS Code with its WSL integration).

use std::path::Path;
use std::process::{Command, Stdio};

pub struct Launcher {
    template: Vec<String>,
}

/// A launcher for `template`, or for VS Code if available; `None` otherwise.
pub fn from_template(template: Option<&str>) -> Option<Launcher> {
    let words = match template {
        Some(template) => shlex::split(template)?,
        None if on_path("code") => {
            vec!["code".into(), "-g".into(), "{file}:{line}:{column}".into()]
        }
        None => return None,
    };
    (!words.is_empty()).then_some(Launcher { template: words })
}

impl Launcher {
    pub fn open(&self, file: &Path, line: u32, column: u32) -> Result<(), String> {
        let fill = |word: &String| {
            word.replace("{file}", &file.display().to_string())
                .replace("{line}", &line.to_string())
                .replace("{column}", &column.to_string())
        };
        let words: Vec<String> = self.template.iter().map(fill).collect();
        Command::new(&words[0])
            .args(&words[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("{}: {e}", words[0]))
    }
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}
