#include "app/controller.hpp"

#include <cstdio>
#include <cstdlib>
#include <vector>

#include "devices/registry.hpp"
#include "devices/thermostat.hpp"
#include "logging/logging.hpp"
#include "net/transport.hpp"
#include "util/math/stats.hpp"
#include "util/text.hpp"
#include "console.hpp"

void krn::app::print_line(const std::string& line) {
    logging::debug("print {} characters", line.size());
    std::printf("%s\n", line.c_str());
}

krn::app::Controller::Controller() : rules_(&Controller::resolve_device, this) {
    logging::info("new controller");
}

krn::app::Controller::~Controller() {
    logging::info("controller done after {} ticks", tick_);
    if (link_ != nullptr) {
        net::transport_close(link_);
    }
}

void krn::app::Controller::start() {
    logging::info("start");
    // An array of function pointers, iterated and called one by one.
    static constexpr Step kStartup[] = {
        &Controller::step_load_devices,
        &Controller::step_install_rules,
        &Controller::step_wire_events,
    };
    for (Step step : kStartup) {
        step(*this);
    }
}

void krn::app::Controller::run(int ticks) {
    logging::info("run {} ticks", ticks);
    for (int i = 0; i < ticks; ++i) {
        scheduler_.tick();
        net::transport_poll(link_);
    }
    report();
}

krn::devices::Device* krn::app::Controller::find_device(const std::string& name) {
    logging::info("find the device {}", name);
    for (auto& device : devices_) {
        if (util::iequals(device->name(), name)) {
            return device.get();
        }
    }
    krn::logging::error("no device {}", name);
    return nullptr;
}

void krn::app::Controller::step_load_devices(Controller& self) {
    logging::debug("load the devices");
    for (const std::string& spec : util::split("lamp:hall, lamp:desk, thermostat:living", ',')) {
        const auto parts = util::split(spec, ':');
        if (parts.size() != 2) continue;
        if (auto device = devices::create(parts[0], parts[1])) {
            self.devices_.push_back(std::move(device));
        }
    }
    // A capturing lambda flows through make_unique into Thermostat's sensor_ member.
    self.devices_.push_back(std::make_unique<devices::Thermostat>(
        "office", [&self] { return self.simulated_temperature(); }, 22.0));
}

void krn::app::Controller::step_install_rules(Controller& self) {
    logging::debug("install the rules");
    self.rules_.add_rule({.sensor = "living",
                          .device = "living",
                          .when = rules::condition_by_name("too_cold"),
                          .then = &devices::Device::turn_on});
    self.rules_.add_rule({.sensor = "living",
                          .device = "living",
                          .when = rules::condition_by_name("too_hot"),
                          .then = &devices::Device::turn_off});
    const bool night = self.tick_ % 2 == 0;
    self.rules_.add_rule({.sensor = "*",
                          .device = "hall",
                          .when = rules::condition_by_name("always"),
                          .then = night ? &devices::Device::turn_on : &devices::Device::turn_off});
}

void krn::app::Controller::step_wire_events(Controller& self) {
    logging::debug("wire the events");
    self.bus_.subscribe("reading", [&self](const core::Event& e) { self.handle_reading(e); });
    self.bus_.subscribe("command", [&self](const core::Event& e) { self.handle_command(e); });
    self.bus_.subscribe("reading", [](const core::Event& e) { print_line("reading " + e.payload); });

    self.scheduler_.add_task("thermostats", &Controller::on_tick, &self, 1);
    // A non-capturing lambda converted to a plain function pointer with unary +.
    self.scheduler_.add_task("heartbeat", +[](void*) { print_line("heartbeat"); }, nullptr, 2);

    self.link_ = net::transport_open("sim://sensors");
    net::transport_set_callback(self.link_, &Controller::on_message, &self);
}

void krn::app::Controller::on_tick(void* self) {
    auto& controller = *static_cast<Controller*>(self);
    logging::debug("on tick {}", controller.tick_);
    ++controller.tick_;
    for (auto& device : controller.devices_) {
        device->update(0.5);  // virtual dispatch
    }
}

void krn::app::Controller::on_message(const char* payload, void* self) {
    logging::debug("on message {}", payload);
    auto& controller = *static_cast<Controller*>(self);
    const auto parts = util::split(payload, ':');
    if (parts.size() < 3) {
        logging::error("malformed message {}", payload);
        return;
    }
    const core::Event event{
        .topic = parts[0] == "temp" ? "reading" : "command",
        .payload = util::join({parts[1], parts[2]}, ":"),
        .value = std::atof(parts[2].c_str()),
    };
    controller.bus_.publish(event);
}

krn::devices::Device* krn::app::Controller::resolve_device(const std::string& name, void* self) {
    logging::debug("resolve the device {}", name);
    return static_cast<Controller*>(self)->find_device(name);
}

void krn::app::Controller::handle_reading(const core::Event& event) {
    logging::debug("handle the reading {}", event.payload);
    const auto parts = util::split(event.payload, ':');
    const int fired = rules_.evaluate({.sensor = parts[0], .value = event.value});
    if (fired > 0) {
        print_line("rules fired: " + std::to_string(fired));
    }
}

void krn::app::Controller::handle_command(const core::Event& event) {
    logging::debug("handle the command {}", event.payload);
    const auto parts = util::split(event.payload, ':');
    if (devices::Device* device = find_device(parts[0])) {
        if (device->is_on()) {
            device->turn_off();  // virtual dispatch
        } else {
            device->turn_on();
        }
    }
}

void krn::app::Controller::report() const {
    logging::debug("report on {} devices", devices_.size());
    std::vector<double> temperatures;
    util::math::repeat(devices_.size(), [&](std::size_t i) {
        const auto& device = devices_[i];
        print_line(device->describe());  // virtual dispatch inside a lambda
        if (auto* thermostat = dynamic_cast<const devices::Thermostat*>(device.get())) {
            temperatures.push_back(thermostat->temperature());
        }
    });
    print_line("mean temperature: " + std::to_string(util::math::mean(temperatures)));
}

double krn::app::Controller::simulated_temperature() const {
    logging::debug("simulate the temperature at tick {}", tick_);
    return 15.0 + util::math::power(1.05, tick_);
}
