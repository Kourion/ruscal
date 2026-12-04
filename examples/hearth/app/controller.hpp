#pragma once
// The controller wires every other module together. It hands several of its
// private static functions and lambdas to other modules as callbacks.

#include <memory>
#include <string>
#include <vector>

#include "core/event_bus.hpp"
#include "core/scheduler.hpp"
#include "devices/device.hpp"
#include "rules/rule_engine.hpp"

namespace krn::net {
struct transport;
}

namespace krn::app {

class Controller {
public:
    Controller();
    ~Controller();

    void start();
    void run(int ticks);
    devices::Device* find_device(const std::string& name);

private:
    // Startup steps, executed through a table of function pointers.
    static void step_load_devices(Controller& self);
    static void step_install_rules(Controller& self);
    static void step_wire_events(Controller& self);

    // C-style trampolines handed to other modules.
    static void on_tick(void* self);
    static void on_message(const char* payload, void* self);
    static devices::Device* resolve_device(const std::string& name, void* self);

    void handle_reading(const core::Event& event);
    void handle_command(const core::Event& event);
    void report() const;
    double simulated_temperature() const;

    core::EventBus bus_;
    core::Scheduler scheduler_;
    rules::RuleEngine rules_;
    net::transport* link_ = nullptr;
    std::vector<std::unique_ptr<devices::Device>> devices_;
    int tick_ = 0;
};

}  // namespace krn::app
