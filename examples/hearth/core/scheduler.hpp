#pragma once
// Periodic task runner with a C-style callback: a plain function pointer plus
// an opaque context pointer, stored in a struct field.

#include <string>
#include <vector>

#include "logging/logging.hpp"

namespace krn::core {

using TaskFn = void (*)(void* context);

struct Task {
    std::string name;
    TaskFn run = nullptr;
    void* context = nullptr;
    int period = 1;  // run every `period` ticks
};

class Scheduler {
public:
    void add_task(const std::string& name, TaskFn fn, void* context, int period = 1);
    void tick();
    int ticks() const {
        logging::info("{} ticks so far", ticks_);
        return ticks_;
    }

private:
    bool due(const Task& task) const;

    std::vector<Task> tasks_;
    int ticks_ = 0;
};

}  // namespace krn::core
