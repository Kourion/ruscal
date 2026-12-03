#include "devices/registry.hpp"

#include <iterator>
#include <string>

#include "devices/lamp.hpp"
#include "devices/thermostat.hpp"

namespace devices {
namespace {

double default_sensor() {
    return 19.5;
}

std::unique_ptr<Device> make_lamp(std::string_view name) {
    return std::make_unique<Lamp>(std::string(name));
}

std::unique_ptr<Device> make_thermostat(std::string_view name) {
    // &default_sensor flows into the Thermostat constructor's std::function.
    return std::make_unique<Thermostat>(std::string(name), &default_sensor, 21.0);
}

struct FactoryEntry {
    std::string_view kind;
    Factory make;
};

// C++20 designated initializers in a constant table of function pointers.
constexpr FactoryEntry kFactories[] = {
    {.kind = "lamp", .make = &make_lamp},
    {.kind = "thermostat", .make = make_thermostat},  // implicit decay to pointer
};

}  // namespace

Factory find_factory(std::string_view kind) {
    for (const FactoryEntry& entry : kFactories) {
        if (entry.kind == kind) {
            return entry.make;
        }
    }
    return nullptr;
}

std::unique_ptr<Device> create(std::string_view kind, std::string_view name) {
    if (Factory factory = find_factory(kind)) {
        return factory(name);  // indirect call through a returned function pointer
    }
    return nullptr;
}

std::size_t known_kinds() {
    return std::size(kFactories);
}

}  // namespace devices
