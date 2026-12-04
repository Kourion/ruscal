#include "devices/thermostat.hpp"

#include "util/math/stats.hpp"
#include "util/text.hpp"

krn::devices::Thermostat::Thermostat(std::string name, Sensor sensor, double target)
    : Device(std::move(name)), sensor_(std::move(sensor)), target_(target) {
    logging::info("new thermostat, target {}", target_);
}

void krn::devices::Thermostat::turn_on() {
    logging::info("heating on");
    set_on(true);
}

void krn::devices::Thermostat::turn_off() {
    logging::info("heating off");
    set_on(false);
}

double krn::devices::Thermostat::heat_flow(double t) const {
    logging::debug("heat flow at {}", t);
    return (target_ - temperature_) * 0.1 * (1.0 - t);
}

void krn::devices::Thermostat::update(double dt) {
    logging::info("update the thermostat by {}", dt);
    temperature_ = sensor_();  // indirect call through a std::function member
    // A capturing lambda passed into a constrained template; the template calls it.
    const double gained = util::math::integrate([this](double t) { return heat_flow(t); }, 0.0, dt, 8);
    temperature_ += is_on() ? gained : -gained * 0.5;
}

std::string krn::devices::Thermostat::describe() const {
    logging::info("describe a thermostat");
    return util::join({"thermostat", name(), std::to_string(temperature_), is_on() ? "heating" : "idle"});
}
