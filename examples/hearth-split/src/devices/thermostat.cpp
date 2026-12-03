#include "devices/thermostat.hpp"

#include "util/math/stats.hpp"
#include "util/text.hpp"

devices::Thermostat::Thermostat(std::string name, Sensor sensor, double target)
    : Device(std::move(name)), sensor_(std::move(sensor)), target_(target) {}

void devices::Thermostat::turn_on() {
    set_on(true);
}

void devices::Thermostat::turn_off() {
    set_on(false);
}

double devices::Thermostat::heat_flow(double t) const {
    return (target_ - temperature_) * 0.1 * (1.0 - t);
}

void devices::Thermostat::update(double dt) {
    temperature_ = sensor_();  // indirect call through a std::function member
    // A capturing lambda passed into a constrained template; the template calls it.
    const double gained = util::math::integrate([this](double t) { return heat_flow(t); }, 0.0, dt, 8);
    temperature_ += is_on() ? gained : -gained * 0.5;
}

std::string devices::Thermostat::describe() const {
    return util::join({"thermostat", name(), std::to_string(temperature_), is_on() ? "heating" : "idle"});
}
