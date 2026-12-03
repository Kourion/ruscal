//! Jobs: a trait with implementations, dispatched dynamically and generically.

mod builtin;
mod steps;

pub use builtin::{Compile, Package, Test};
pub use steps::{pick, run_steps};

#[derive(Default)]
pub struct Context {
    pub log: Vec<String>,
}

pub trait Job {
    fn name(&self) -> &'static str;
    fn run(&self, ctx: &mut Context);
    /// A default method: `self.name()` may reach any implementation.
    fn describe(&self) -> String {
        format!("job {}", self.name())
    }
}

pub fn pipeline() -> Vec<Box<dyn Job>> {
    vec![Box::new(Compile), Box::new(Test), Box::new(Package)]
}

pub fn run_all<J: Job>(jobs: &[J]) {
    let mut ctx = Context::default();
    for job in jobs {
        job.run(&mut ctx);
        log!("{}", job.describe());
    }
}

pub fn install_hooks(hooks: &mut Vec<fn(&str)>) {
    hooks.push(audit);
    hooks.push(builtin::announce);
}

fn audit(event: &str) {
    log!("audit {event}");
}
