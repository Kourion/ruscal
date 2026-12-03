#include "devices/lamp.hpp"

#include "util/math/stats.hpp"
#include "util/text.hpp"

devices::Lamp::Lamp(std::string name) : Device(std::move(name)) {}

void devices::Lamp::turn_on() {
    set_on(true);
}

void devices::Lamp::turn_off() {
    set_on(false);
}

void devices::Lamp::set_brightness(int percent) {
    brightness_ = util::math::clamp_value(percent, 0, 100);  // constrained template
}

std::string devices::Lamp::describe() const {
    return util::join({"lamp", name(), is_on() ? "on" : "off", std::to_string(brightness_) + "%"}, " ");
}
