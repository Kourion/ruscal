#include "devices/lamp.hpp"

#include "util/math/stats.hpp"
#include "util/text.hpp"

krn::devices::Lamp::Lamp(std::string name) : Device(std::move(name)) {
    logging::info("new lamp");
}

void krn::devices::Lamp::turn_on() {
    logging::info("lamp on");
    set_on(true);
}

void krn::devices::Lamp::turn_off() {
    logging::info("lamp off");
    set_on(false);
}

void krn::devices::Lamp::set_brightness(int percent) {
    logging::info("brightness {}%", percent);
    brightness_ = util::math::clamp_value(percent, 0, 100);  // constrained template
}

std::string krn::devices::Lamp::describe() const {
    logging::info("describe a lamp");
    return util::join({"lamp", name(), is_on() ? "on" : "off", std::to_string(brightness_) + "%"}, " ");
}
