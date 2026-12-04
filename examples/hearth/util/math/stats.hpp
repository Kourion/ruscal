#pragma once
// Numeric helpers. The templates call their callable parameters, which the
// analyzer must resolve from the call sites that instantiate them.

#include <concepts>
#include <cstddef>
#include <functional>
#include <span>
#include <type_traits>

#include "logging/logging.hpp"

namespace krn::util::math {

template <typename F>
concept RealFunction =
    std::invocable<F&, double> && std::convertible_to<std::invoke_result_t<F&, double>, double>;

// Trapezoidal integration of f over [a, b].
template <RealFunction F>
double integrate(F&& f, double a, double b, int steps) {
    logging::info("integrate over [{}, {}] in {} steps", a, b, steps);
    const double h = (b - a) / steps;
    double sum = 0.5 * (f(a) + f(b));  // call through a template parameter
    for (int i = 1; i < steps; ++i) {
        sum += f(a + i * h);
    }
    return sum * h;
}

// Calls f(i) for every i in [0, n).
template <std::invocable<std::size_t> F>
void repeat(std::size_t n, F&& f) {
    logging::info("repeat {} times", n);
    for (std::size_t i = 0; i < n; ++i) {
        std::invoke(f, i);  // call through std::invoke
    }
}

template <std::totally_ordered T>
T clamp_value(T value, T lo, T hi) {
    logging::info("clamp {} to [{}, {}]", value, lo, hi);  // arguments of a template type
    return value < lo ? lo : (hi < value ? hi : value);
}

double mean(std::span<const double> values);
double power(double base, int exponent);  // recursive

}  // namespace krn::util::math
