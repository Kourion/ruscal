#include "util/math/stats.hpp"

#include "stats_detail.hpp"

double util::math::sum(std::span<const double> values) {
    double total = 0.0;
    for (double v : values) total += v;
    return total;
}

double util::math::mean(std::span<const double> values) {
    return values.empty() ? 0.0 : sum(values) / static_cast<double>(values.size());
}

double util::math::power(double base, int exponent) {
    if (exponent == 0) return 1.0;
    if (exponent < 0) return 1.0 / power(base, -exponent);
    const double half = power(base, exponent / 2);  // recursion
    return exponent % 2 == 0 ? half * half : half * half * base;
}
