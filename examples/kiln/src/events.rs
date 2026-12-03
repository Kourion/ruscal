//! An event bus: handlers are boxed closures in a map of vectors.

use std::collections::HashMap;

pub struct Event {
    pub name: &'static str,
}

pub type Handler = Box<dyn Fn(&Event)>;

#[derive(Default)]
pub struct Bus {
    handlers: HashMap<&'static str, Vec<Handler>>,
}

impl Bus {
    pub fn subscribe(&mut self, topic: &'static str, handler: Handler) {
        self.handlers.entry(topic).or_default().push(handler);
    }

    pub fn publish(&self, event: &Event) {
        for handler in self.handlers.get("done").into_iter().flatten() {
            handler(event);
        }
    }
}
