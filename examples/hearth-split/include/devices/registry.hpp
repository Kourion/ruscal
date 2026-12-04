#pragma once
// Factory lookup. find_factory() returns a function pointer that create()
// then calls: the pointer travels through a table field and a return value.

#include <cstddef>
#include <memory>
#include <string_view>

#include "devices/device.hpp"

namespace krn::devices {

using Factory = std::unique_ptr<Device> (*)(std::string_view name);

// Returns the factory for a device kind, or nullptr if the kind is unknown.
Factory find_factory(std::string_view kind);

std::unique_ptr<Device> create(std::string_view kind, std::string_view name);

std::size_t known_kinds();

}  // namespace krn::devices
