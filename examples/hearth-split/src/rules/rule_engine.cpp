#include "rules/rule_engine.hpp"

#include "logging/logging.hpp"
#include "util/text.hpp"

namespace krn::rules {
namespace {

// Runs during static initialization, before main().
const std::size_t kBuiltinConditions = builtin_condition_count();

bool applies_to(const Rule& rule, const Reading& reading) {
    logging::debug("does the rule for {} apply to {}?", rule.sensor, reading.sensor);
    return rule.sensor == "*" || util::iequals(rule.sensor, reading.sensor);
}

}  // namespace
}  // namespace krn::rules

krn::rules::RuleEngine::RuleEngine(Resolver resolver, void* user) : resolve_(resolver), user_(user) {
    logging::info("new rule engine");
}

void krn::rules::RuleEngine::add_rule(Rule rule) {
    logging::info("add a rule for {}", rule.sensor);
    if (kBuiltinConditions > 0) {
        rules_.push_back(std::move(rule));
    }
}

int krn::rules::RuleEngine::evaluate(const Reading& reading) {
    logging::info("evaluate {} = {}", reading.sensor, reading.value);
    int fired = 0;
    for (const Rule& rule : rules_) {
        if (applies_to(rule, reading) && fire(rule, reading)) {
            ++fired;
        }
    }
    return fired;
}

bool krn::rules::RuleEngine::fire(const Rule& rule, const Reading& reading) {
    logging::debug("fire the rule for {}", rule.device);
    if (rule.when == nullptr || !rule.when(reading)) {  // indirect: Condition pointer
        return false;
    }
    devices::Device* device = resolve_(rule.device, user_);  // indirect: Resolver callback
    if (device == nullptr) {
        logging::error("no device {}", rule.device);
        return false;
    }
    (device->*rule.then)();  // indirect: pointer to (virtual) member function
    return true;
}
