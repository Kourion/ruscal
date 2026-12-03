#include "core/scheduler.hpp"

void core::Scheduler::add_task(const std::string& name, TaskFn fn, void* context, int period) {
    Task task;
    task.name = name;
    task.run = fn;  // the pointer is stored in the field Task::run
    task.context = context;
    task.period = period;
    tasks_.push_back(task);
}

bool core::Scheduler::due(const Task& task) const {
    return task.period > 0 && ticks_ % task.period == 0;
}

void core::Scheduler::tick() {
    ++ticks_;
    for (Task& task : tasks_) {
        if (due(task)) {
            task.run(task.context);  // indirect call through a function pointer field
        }
    }
}
