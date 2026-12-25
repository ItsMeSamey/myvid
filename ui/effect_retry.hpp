#pragma once
#include <cstdint>

namespace effect_retry {
// One delayed retry after an observed failure, then wait for a real source,
// representation or explicit re-enable boundary. A paused/static paint never
// retries the failed GL pass just because another paint was requested.
struct Gate {
    unsigned failures = 0;
    std::uint64_t failedUpload = 0;
    constexpr bool admits(std::uint64_t upload) const {
        return failures == 0 || (failures == 1 && upload > failedUpload && upload - failedUpload >= 2);
    }
    constexpr void fail(std::uint64_t upload) {
        if (failures < 2) ++failures;
        failedUpload = upload;
    }
    constexpr void reset() { failures = 0; failedUpload = 0; }
    constexpr void success() { reset(); }
    constexpr bool exhausted() const { return failures >= 2; }
};
}
