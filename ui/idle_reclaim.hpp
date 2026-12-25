#pragma once

// The existing one-shot timer owns at most three readiness attempts.
// A failed burst or a hide leaves a deferred obligation. Only an already
// delivered snapshot, exposure or display readiness/swap can re-admit it,
// with no deadline if no further readiness event is delivered, and only
// while the caller proves the exact idle source and retained visuals.
namespace idle_reclaim {
struct Gate {
    bool deferred=false;
    unsigned attempts=0;

    constexpr void cancel(){deferred=false;attempts=0;}
    constexpr void defer(){deferred=true;attempts=0;}
    constexpr bool retryBusy(){
        if(++attempts<3)return true;
        defer();return false;
    }
    constexpr bool admit(bool noVideo,bool exposed,bool retained,bool nativePending,bool exactIdle){
        if(!deferred||!noVideo||!exposed||!retained||nativePending||!exactIdle)return false;
        cancel();return true;
    }
};

constexpr bool verifiedTransitions(){
    Gate g;
    // Visible confirmed stop is normally admitted by the original timer.
    if(g.admit(true,true,true,false,true))return false;
    if(!g.retryBusy()||!g.retryBusy()||g.retryBusy()||!g.deferred)return false;
    // Active playback, paused/EOF (noVideo=false), hidden, stale receipt,
    // pending upload and already-retired allocations cannot re-admit.
    if(g.admit(false,true,true,false,true)||g.admit(true,false,true,false,true)||
       g.admit(true,true,false,false,true)||g.admit(true,true,true,true,true)||
       g.admit(true,true,true,false,false))return false;
    // A same-state new UI snapshot while the exact upload is still pending
    // cannot consume the obligation. Its later display/swap event can.
    if(g.admit(true,true,true,true,true)||!g.admit(true,true,true,false,true))return false;
    // Coalesced snapshot, notifier and swap all see an admitted timer,
    // even with identical exact-ready observations.
    if(g.admit(true,true,true,false,true)||g.admit(true,true,true,false,true))return false;
    // Hiding cancels the old timer; reopening may re-admit exactly once.
    g.defer();
    if(g.admit(true,false,true,false,true)||!g.admit(true,true,true,false,true))return false;
    g.defer();g.cancel(); // reopened media/paused/EOF cannot consume old obligation
    return !g.admit(true,true,true,false,true);
}
static_assert(verifiedTransitions());
}
