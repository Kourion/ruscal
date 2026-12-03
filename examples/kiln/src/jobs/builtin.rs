//! The implementations of `Job`.

use super::{Context, Job};

pub struct Compile;
pub struct Test;
pub struct Package;

impl Job for Compile {
    fn name(&self) -> &'static str {
        "compile"
    }
    fn run(&self, ctx: &mut Context) {
        ctx.log.push(compile_units(3));
    }
}

impl Job for Test {
    fn name(&self) -> &'static str {
        "test"
    }
    fn run(&self, ctx: &mut Context) {
        let passed = crate::util::math::apply(|n| n + 1, 41);
        ctx.log.push(format!("{passed} tests"));
    }
}

impl Job for Package {
    fn name(&self) -> &'static str {
        "package"
    }
    fn run(&self, ctx: &mut Context) {
        ctx.log.push("packaged".into());
    }
    fn describe(&self) -> String {
        "the package job".into()
    }
}

fn compile_units(count: usize) -> String {
    format!("{count} units")
}

pub(super) fn announce(event: &str) {
    log!("announce {event}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles() {
        assert_eq!(compile_units(1), "1 units");
    }
}
