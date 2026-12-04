#include "devices/device.hpp"

namespace krn::devices {

Device::Device(std::string name) : name_(std::move(name)) {
    logging::info("new device {}", name_);
}

void Device::update(double dt) {
    // Most devices have no time-dependent state.
    logging::info("update {} by {}", name_, dt);
}

}  // namespace krn::devices
