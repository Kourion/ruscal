#include "util/math/stats.hpp"

#include "stats_detail.hpp"

double krn::util::math::sum(std::span<const double> values) {
    logging::debug("sum {} values", values.size());
    double total = 0.0;
    for (double v : values) total += v;
    return total;
}

double krn::util::math::mean(std::span<const double> values) {
    logging::info("mean of {} values", values.size());
    return values.empty() ? 0.0 : sum(values) / static_cast<double>(values.size());
}

double krn::util::math::power(double base, int exponent) {
    logging::info("{} to the power {}", base, exponent);
    if (exponent == 0) return 1.0;
    if (exponent < 0) return 1.0 / power(base, -exponent);
    const double half = power(base, exponent / 2);  // recursion
    return exponent % 2 == 0 ? half * half : half * half * base;
}
