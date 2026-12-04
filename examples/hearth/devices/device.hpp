#pragma once
// Abstract device interface. Calls through Device* are virtual dispatch, and
// DeviceAction is a pointer-to-member-function over this interface.

#include <string>

#include "logging/logging.hpp"

namespace krn::devices {

class Device {
public:
    explicit Device(std::string name);
    virtual ~Device() = default;

    virtual void turn_on() = 0;
    virtual void turn_off() = 0;
    virtual void update(double dt);
    virtual std::string describe() const = 0;

    const std::string& name() const {
        logging::info("the name of {}", name_);
        return name_;
    }
    bool is_on() const {
        logging::info("{} is {}", name_, on_ ? "on" : "off");
        return on_;
    }

protected:
    void set_on(bool on) {
        logging::debug("switch {} {}", name_, on ? "on" : "off");
        on_ = on;
    }

private:
    std::string name_;
    bool on_ = false;
};

// Pointer to a parameterless device operation, e.g. &Device::turn_on.
using DeviceAction = void (Device::*)();

}  // namespace krn::devices
