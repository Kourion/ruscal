//! A static table of function pointers, and a function returning one.

use super::Context;

struct Step {
    name: &'static str,
    action: fn(&mut Context),
}

static STEPS: &[Step] = &[
    Step { name: "prepare", action: prepare },
    Step { name: "clean", action: clean },
];

pub fn run_steps(ctx: &mut Context) {
    for step in STEPS {
        log!("step {}", step.name);
        (step.action)(ctx);
    }
}

pub fn pick(name: &str) -> fn(&mut Context) {
    match name {
        "clean" => clean,
        _ => prepare,
    }
}

fn prepare(ctx: &mut Context) {
    ctx.log.push("prepared".into());
}

fn clean(ctx: &mut Context) {
    ctx.log.clear();
}
