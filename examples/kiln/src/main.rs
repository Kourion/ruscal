//! kiln: a tiny build runner. Every part exercises one case callscope's Rust
//! analysis has to get right; the README lists them.

#[macro_use]
mod log;
mod events;
mod jobs;
mod util;

use events::{Bus, Event};
use jobs::{Context, Job};

fn main() {
    log!("kiln starting");

    // Boxed closures and functions kept in a registry field.
    let mut bus = Bus::default();
    bus.subscribe("done", Box::new(|e: &Event| log!("finished {}", e.name)));
    bus.subscribe("done", Box::new(report_done));

    // Function pointers put into a vector through an out-parameter.
    let mut hooks: Vec<fn(&str)> = Vec::new();
    jobs::install_hooks(&mut hooks);
    for hook in &hooks {
        hook("start");
    }

    // A static table of function pointers; a function returning one.
    let mut ctx = Context::default();
    jobs::run_steps(&mut ctx);
    jobs::pick("clean")(&mut ctx);

    // Trait objects: dynamic dispatch.
    let pipeline = jobs::pipeline();
    for job in &pipeline {
        job.run(&mut ctx);
        bus.publish(&Event { name: job.name() });
    }
    // A generic parameter: any implementation.
    jobs::run_all(&[jobs::Compile, jobs::Compile]);

    // A closure in a local, called by name (statically known).
    let square = |x: i64| x * x;
    let area = square(4);
    // A closure and a function handed to a generic project function.
    let doubled = util::math::apply(|x| x * 2, area);
    let negated = util::math::apply(util::math::negate, doubled);
    // A closure returned from a function.
    let mut next = util::counter();
    next();

    // Library code calling project code: iterator adapters and a thread.
    let names: Vec<String> = pipeline.iter().map(|j| util::label(j.name())).collect();
    let loud: Vec<String> = names.iter().map(util::shout).collect();
    std::thread::spawn(move || util::print_all(&loud)).join().unwrap();

    // A closure kept in a field of a generic struct.
    let retry = util::Retry { attempt: || util::flaky(negated) };
    retry.run(3);
}

fn report_done(event: &Event) {
    log!("report: {}", event.name);
}
