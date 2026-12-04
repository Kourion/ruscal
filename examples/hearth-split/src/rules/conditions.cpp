// Built-in conditions. They live in an anonymous namespace, so no other module
// can call them directly; they escape only as function pointers.

#include <array>
#include <utility>

#include "logging/logging.hpp"
#include "rules/rule_engine.hpp"

namespace krn::rules {
namespace {

bool too_cold(const Reading& reading) {
    logging::debug("is {} too cold?", reading.value);
    return reading.value < 18.0;
}

bool too_hot(const Reading& reading) {
    logging::debug("is {} too hot?", reading.value);
    return reading.value > 24.0;
}

bool always(const Reading&) {
    logging::debug("always");
    return true;
}

using NamedCondition = std::pair<std::string_view, Condition>;

const std::array<NamedCondition, 3>& table() {
    logging::debug("the table of conditions");
    static const std::array<NamedCondition, 3> conditions = {{
        {"too_cold", &too_cold},
        {"too_hot", &too_hot},
        {"always", always},
    }};
    return conditions;
}

}  // namespace
}  // namespace krn::rules

krn::rules::Condition krn::rules::condition_by_name(std::string_view name) {
    logging::info("the condition {}", name);
    for (const auto& [key, condition] : table()) {  // structured binding
        if (key == name) {
            return condition;
        }
    }
    logging::error("no condition {}", name);
    return nullptr;
}

std::size_t krn::rules::builtin_condition_count() {
    logging::info("count the conditions");
    return table().size();
}
