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
// A seek deliberately skips encoded-border classification for its actual
// paints. A static retained frame needs one coalesced repaint when that
// suppression ends, but only if a paint really skipped the encoded route.
struct SeekResume {
    bool suppressed = false;
    constexpr bool painted(bool ambient, bool seeking, int knownAxis) {
        suppressed = ambient && seeking;
        return ambient && (!suppressed || knownAxis != 0);
    }
    constexpr void clear() { suppressed = false; }
    template<class Eligible>
    constexpr bool settle(Eligible eligible) {
        const bool pending = suppressed;
        clear();
        return pending && eligible();
    }
};
// The hidden edge strip is non-recreatable evidence only while its exact
// authoritative still survives. No additional detector votes are earned by
// exposure, geometry changes, or a superseding upload.
constexpr bool holdEncodedProof(bool authoritativeStill, bool ambient, bool ready,
                                bool sourceSuppressed, bool sameFrame, bool sameGeometry,
                                bool texturePresent) {
    return authoritativeStill && ambient && ready && !sourceSuppressed &&
           sameFrame && sameGeometry && texturePresent;
}
// Independent detector evidence belongs to a raster stream, not viewport
// geometry. Same upload reprojection requires current authoritative surface;
// real later uploads carry prior evidence but must rebuild geometry colors.
constexpr bool sameDetectorStream(bool ready, bool sameEpochRaster, bool sameSuppression, bool texturePresent) {
    return ready && sameEpochRaster && sameSuppression && texturePresent;
}
constexpr bool reprojectEncoded(bool exactUpload, bool geometryChanged, bool currentSurface) {
    return exactUpload && geometryChanged && currentSurface;
}
// Re-exposure may acquire a genuinely newer frame of the same stream. A held
// strip may become ordinary previous detector state, but only with a current
// authoritative unsuppressed upload. Never preserve it across a source,
// representation, suppression or visibility-owner loss.
constexpr bool resumeHeldEncoded(bool held, bool sameStream, bool newerUpload,
                                 bool currentSurface, bool suppressed) {
    return held && sameStream && newerUpload && currentSurface && !suppressed;
}
// The direct external-margin fallback is independent of encoded-bar
// classification. A source may first present with its previous aspect and
// only later receive the new metadata. Exhausting either GL route must not
// permanently suppress the other, but oscillating viewport modes must not
// earn a fresh retry budget for each change.
class EdgeGate {
    Gate modes[2]{};
    unsigned active = 0;
public:
    constexpr Gate& select(int knownAxis) {
        active = knownAxis != 0;
        return modes[active];
    }
    constexpr const Gate& current() const { return modes[active]; }
    constexpr void reset() { modes[0].reset(); modes[1].reset(); }
};
}
