#pragma once

#include "devices/device.hpp"

namespace krn::devices {

class Lamp : public Device {
public:
    explicit Lamp(std::string name);

    void turn_on() override;
    void turn_off() override;
    std::string describe() const override;

    void set_brightness(int percent);

private:
    int brightness_ = 100;
};

}  // namespace krn::devices
