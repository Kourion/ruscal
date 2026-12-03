#include "devices/registry.hpp"

#include <iterator>
#include <string>

#include "devices/lamp.hpp"
#include "devices/thermostat.hpp"
#include "factories.hpp"

double devices::default_sensor() {
    return 19.5;
}

std::unique_ptr<devices::Device> devices::make_lamp(std::string_view name) {
    return std::make_unique<Lamp>(std::string(name));
}

std::unique_ptr<devices::Device> devices::make_thermostat(std::string_view name) {
    // &default_sensor flows into the Thermostat constructor's std::function.
    return std::make_unique<Thermostat>(std::string(name), &default_sensor, 21.0);
}

namespace {

struct FactoryEntry {
    std::string_view kind;
    devices::Factory make;
};

// C++20 designated initializers in a constant table of function pointers.
constexpr FactoryEntry kFactories[] = {
    {.kind = "lamp", .make = &devices::make_lamp},
    {.kind = "thermostat", .make = devices::make_thermostat},  // implicit decay to pointer
};

}  // namespace

devices::Factory devices::find_factory(std::string_view kind) {
    for (const FactoryEntry& entry : kFactories) {
        if (entry.kind == kind) {
            return entry.make;
        }
    }
    return nullptr;
}

std::unique_ptr<devices::Device> devices::create(std::string_view kind, std::string_view name) {
    if (Factory factory = find_factory(kind)) {
        return factory(name);  // indirect call through a returned function pointer
    }
    return nullptr;
}

std::size_t devices::known_kinds() {
    return std::size(kFactories);
}
