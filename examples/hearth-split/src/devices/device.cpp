#include "devices/device.hpp"

devices::Device::Device(std::string name) : name_(std::move(name)) {}

void devices::Device::update(double dt) {
    (void)dt;  // most devices have no time-dependent state
}
