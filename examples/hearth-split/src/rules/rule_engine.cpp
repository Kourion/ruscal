#include "rules/rule_engine.hpp"

#include "util/text.hpp"

namespace rules {
namespace {

// Runs during static initialization, before main().
const std::size_t kBuiltinConditions = builtin_condition_count();

bool applies_to(const Rule& rule, const Reading& reading) {
    return rule.sensor == "*" || util::iequals(rule.sensor, reading.sensor);
}

}  // namespace
}  // namespace rules

rules::RuleEngine::RuleEngine(Resolver resolver, void* user) : resolve_(resolver), user_(user) {}

void rules::RuleEngine::add_rule(Rule rule) {
    if (kBuiltinConditions > 0) {
        rules_.push_back(std::move(rule));
    }
}

int rules::RuleEngine::evaluate(const Reading& reading) {
    int fired = 0;
    for (const Rule& rule : rules_) {
        if (applies_to(rule, reading) && fire(rule, reading)) {
            ++fired;
        }
    }
    return fired;
}

bool rules::RuleEngine::fire(const Rule& rule, const Reading& reading) {
    if (rule.when == nullptr || !rule.when(reading)) {  // indirect: Condition pointer
        return false;
    }
    devices::Device* device = resolve_(rule.device, user_);  // indirect: Resolver callback
    if (device == nullptr) {
        return false;
    }
    (device->*rule.then)();  // indirect: pointer to (virtual) member function
    return true;
}
