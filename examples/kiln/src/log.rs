//! Logging through a macro: calls inside macro expansions count.

macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(&format!($($arg)*)) };
}

pub fn write(line: &str) {
    println!("[kiln] {line}");
}
