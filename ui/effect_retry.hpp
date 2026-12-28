#pragma once
#include <cstdint>
#include <memory>
#include <utility>

namespace effect_retry {
// The owning admission Gate already bounds failed effect attempts. Cache
// only a successful program: a null factory result must remain retryable
// on a later admitted call, never poison a context until its destruction.
// Callers must check their Gate before ensure(); no timer or paint retry
// happens here, and queue/representation changes retain the valid object.
template<class Program>
class ProgramSlot {
    std::unique_ptr<Program> value;
public:
    template<class Factory>
    Program* ensure(Factory&& factory) {
        if (!value) value = std::forward<Factory>(factory)();
        return value.get();
    }
    void reset() { value.reset(); }
};
// Drain an owned pass's remaining GL error flags only when its operation
// failed. A clean steady draw needs one query, and no inactive pass polls
// GL. If the bounded queue cannot be cleared, the next independent pass
// must not spend its own failure admission on these unowned errors.
template<class ReadError>
bool drainErrorBoundary(ReadError&& read) {
    for (unsigned n=0; n<8; ++n) if (read()==0) return true;
    return false;
}
class CompactErrorFence {
    bool pending=false;
public:
    template<class ReadError>
    bool afterFailure(ReadError&& read) {
        pending=!drainErrorBoundary(read);
        return !pending;
    }
    template<class ReadError>
    bool beforeEffects(bool demanded,ReadError&& read) {
        if(!pending)return true; // ordinary inactive or steady pass, no query
        // An exceptionally uncleared queue still belongs to the previous
        // compact failure. Never hand it to an edge pass on the next paint.
        return demanded&&afterFailure(read);
    }
    void resetContext(){pending=false;}
};
struct CompactBoundary { bool committed, edgeSafe; };
template<class ReadError, class RetireFailure>
CompactBoundary finishCompactDraw(ReadError&& read, RetireFailure&& retire) {
    if (read()==0) return {true,true};
    // The owner clears its resources before draining, so cleanup errors
    // are included in this boundary rather than the subsequent edge pass.
    return {false,retire()};
}
// One delayed retry after an observed failure, then wait for a real source,
// representation or explicit re-enable boundary. A paused/static paint never
// retries the failed GL pass just because another paint was requested.
struct Gate {
    unsigned failures = 0;
    std::uint64_t failedUpload = 0;
private:
    std::uint64_t failureTicket = 0;
    bool staticQueued = false, staticPermitted = false;
    constexpr void nextTicket(){if(++failureTicket==0)++failureTicket;}
public:
    constexpr bool admits(std::uint64_t upload,bool staticFrame=false) const {
        return failures == 0 || (failures == 1 && ((upload > failedUpload && upload - failedUpload >= 2)||
            (staticFrame&&staticPermitted&&upload==failedUpload)));
    }
    constexpr void fail(std::uint64_t upload) {
        if (failures < 2) ++failures;
        failedUpload = upload;staticQueued=staticPermitted=false;nextTicket();
    }
    // The ordinary active path still requires two newer uploads. Only an
    // explicitly seated, still-current static surface may authorize the
    // original failed upload once. A late callback cannot renew a reset
    // or another failure even when that exact upload number is unchanged.
    constexpr std::uint64_t queueStatic(std::uint64_t upload){
        if(failures!=1||upload!=failedUpload||staticQueued||staticPermitted)return 0;
        staticQueued=true;nextTicket();return failureTicket;
    }
    constexpr bool staticPending(std::uint64_t ticket,std::uint64_t upload)const{
        return ticket&&ticket==failureTicket&&failures==1&&upload==failedUpload&&staticQueued&&!staticPermitted;
    }
    constexpr bool permitStatic(std::uint64_t ticket,std::uint64_t upload){
        if(!staticPending(ticket,upload))return false;
        staticPermitted=true;return true;
    }
    constexpr void cancelStatic(std::uint64_t ticket){if(ticket&&ticket==failureTicket&&!staticPermitted){staticQueued=false;nextTicket();}}
    constexpr void retireStatic(){if(staticQueued||staticPermitted){staticQueued=staticPermitted=false;nextTicket();}}
    constexpr void reset() {
        if(!failures&&!failedUpload&&!staticQueued&&!staticPermitted)return;
        failures=0;failedUpload=0;staticQueued=staticPermitted=false;nextTicket();
    }
    constexpr void success() { reset(); }
    constexpr bool exhausted() const { return failures >= 2; }
};
// The compact blur allocation belongs to the aggregate of real overlay
// owners, not their current rectangles. Losing the last owner admits a
// future demand even when close/reopen coalesces before the next paint.
// Geometry/viewport clipping must never replenish an exhausted retry.
enum class OverlayOwner : std::uint8_t { Popup=1, Tooltip=2, Osd=4, Strip=8 };
class CompactGate {
    Gate retries;
    std::uint8_t owners = 0;
public:
    constexpr void setOwner(OverlayOwner owner, bool visible) {
        const auto bit = static_cast<std::uint8_t>(owner);
        const auto previous = owners;
        if (visible) owners |= bit;
        else owners &= static_cast<std::uint8_t>(~bit);
        if(previous!=owners)retries.retireStatic();
        if (previous && !owners) retries.reset();
    }
    constexpr bool demanded() const { return owners != 0; }
    constexpr std::uint8_t ownerMask()const{return owners;}
    constexpr bool admits(bool geometryReady, std::uint64_t upload,bool staticFrame=false) const {
        return demanded() && geometryReady && retries.admits(upload,staticFrame);
    }
    constexpr std::uint64_t queueStatic(std::uint64_t upload){return demanded()?retries.queueStatic(upload):0;}
    constexpr bool staticPending(std::uint64_t ticket,std::uint64_t upload)const{return demanded()&&retries.staticPending(ticket,upload);}
    constexpr bool permitStatic(std::uint64_t ticket,std::uint64_t upload){return demanded()&&retries.permitStatic(ticket,upload);}
    constexpr void cancelStatic(std::uint64_t ticket){retries.cancelStatic(ticket);}
    constexpr void retireStatic(){retries.retireStatic();}
    constexpr void fail(std::uint64_t upload) { retries.fail(upload); }
    constexpr void success() { retries.success(); }
    // Source/representation, explicit enable, or actual visual resource
    // retirement resets retries but not the still-owned overlay demand.
    constexpr void reset() { retries.reset(); }
    constexpr bool exhausted() const { return retries.exhausted(); }
    constexpr unsigned failureCount() const { return retries.failures; }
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
    constexpr Gate& current() { return modes[active]; }
    constexpr const Gate& current() const { return modes[active]; }
    constexpr void retireStatic(){modes[0].retireStatic();modes[1].retireStatic();}
    constexpr void reset() { modes[0].reset(); modes[1].reset(); }
};
}
