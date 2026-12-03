//! Helpers: a returned closure, a closure in a struct field.

pub mod math;

pub fn label(name: &str) -> String {
    format!("<{name}>")
}

pub fn shout(text: &String) -> String {
    text.to_uppercase()
}

pub fn print_all(lines: &[String]) {
    for line in lines {
        log!("{line}");
    }
}

pub fn flaky(seed: i64) -> bool {
    seed % 2 == 0
}

pub fn counter() -> impl FnMut() -> u32 {
    let mut n = 0;
    move || {
        n += 1;
        n
    }
}

pub struct Retry<F: Fn() -> bool> {
    pub attempt: F,
}

impl<F: Fn() -> bool> Retry<F> {
    pub fn run(&self, times: u32) -> bool {
        (0..times).any(|_| (self.attempt)())
    }
}
