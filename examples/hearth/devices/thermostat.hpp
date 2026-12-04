#pragma once
// A thermostat reads its temperature through a std::function sensor that is
// handed in through the constructor and stored in a member.

#include <functional>

#include "devices/device.hpp"

namespace krn::devices {

class Thermostat : public Device {
public:
    using Sensor = std::function<double()>;

    Thermostat(std::string name, Sensor sensor, double target);

    void turn_on() override;
    void turn_off() override;
    void update(double dt) override;
    std::string describe() const override;

    double temperature() const {
        logging::info("temperature {}", temperature_);
        return temperature_;
    }

private:
    double heat_flow(double t) const;

    Sensor sensor_;
    double target_;
    double temperature_ = 0.0;
};

}  // namespace krn::devices
