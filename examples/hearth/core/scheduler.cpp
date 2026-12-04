#include "core/scheduler.hpp"

namespace krn::core {

void Scheduler::add_task(const std::string& name, TaskFn fn, void* context, int period) {
    logging::info("add the task {}, every {} ticks", name, period);
    Task task;
    task.name = name;
    task.run = fn;  // the pointer is stored in the field Task::run
    task.context = context;
    task.period = period;
    tasks_.push_back(task);
}

bool Scheduler::due(const Task& task) const {
    logging::debug("is {} due?", task.name);
    return task.period > 0 && ticks_ % task.period == 0;
}

void Scheduler::tick() {
    logging::info("tick {}", ticks_ + 1);
    ++ticks_;
    for (Task& task : tasks_) {
        if (due(task)) {
            task.run(task.context);  // indirect call through a function pointer field
        }
    }
}

}  // namespace krn::core
