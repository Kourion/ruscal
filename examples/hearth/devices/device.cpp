#include "devices/device.hpp"

namespace devices {

Device::Device(std::string name) : name_(std::move(name)) {}

void Device::update(double dt) {
    (void)dt;  // most devices have no time-dependent state
}

}  // namespace devices
