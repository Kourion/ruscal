#pragma once
// Rules pair a condition (plain function pointer) with an action
// (pointer-to-member-function on the virtual Device interface).

#include <cstddef>
#include <string>
#include <string_view>
#include <vector>

#include "devices/device.hpp"

namespace krn::rules {

struct Reading {
    std::string sensor;
    double value = 0.0;
};

using Condition = bool (*)(const Reading&);

struct Rule {
    std::string sensor;  // "*" matches every sensor
    std::string device;
    Condition when = nullptr;
    devices::DeviceAction then = nullptr;
};

// Looks up one of the built-in conditions: "too_cold", "too_hot" or "always".
Condition condition_by_name(std::string_view name);

std::size_t builtin_condition_count();

class RuleEngine {
public:
    // Callback used to turn a device name into a device.
    using Resolver = devices::Device* (*)(const std::string& name, void* user);

    RuleEngine(Resolver resolver, void* user);

    void add_rule(Rule rule);
    int evaluate(const Reading& reading);

private:
    bool fire(const Rule& rule, const Reading& reading);

    std::vector<Rule> rules_;
    Resolver resolve_;
    void* user_;
};

}  // namespace krn::rules
