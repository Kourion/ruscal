// Built-in conditions. They live in an anonymous namespace, so no other module
// can call them directly; they escape only as function pointers.

#include <array>
#include <utility>

#include "rules/rule_engine.hpp"

namespace rules {
namespace {

bool too_cold(const Reading& reading) {
    return reading.value < 18.0;
}

bool too_hot(const Reading& reading) {
    return reading.value > 24.0;
}

bool always(const Reading&) {
    return true;
}

using NamedCondition = std::pair<std::string_view, Condition>;

const std::array<NamedCondition, 3>& table() {
    static const std::array<NamedCondition, 3> conditions = {{
        {"too_cold", &too_cold},
        {"too_hot", &too_hot},
        {"always", always},
    }};
    return conditions;
}

}  // namespace
}  // namespace rules

rules::Condition rules::condition_by_name(std::string_view name) {
    for (const auto& [key, condition] : table()) {  // structured binding
        if (key == name) {
            return condition;
        }
    }
    return nullptr;
}

std::size_t rules::builtin_condition_count() {
    return table().size();
}
