#pragma once
// Private to the devices module: the factories behind devices::create.

#include <memory>
#include <string_view>

#include "devices/device.hpp"

namespace krn::devices {

double default_sensor();
std::unique_ptr<Device> make_lamp(std::string_view name);
std::unique_ptr<Device> make_thermostat(std::string_view name);

}  // namespace krn::devices
