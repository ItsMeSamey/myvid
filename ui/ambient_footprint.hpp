#pragma once

// CPU counterpart of ambientContinued() in native_video.frag. The old
// narrow-margin footprint is unchanged; support is strictly bounded by
// 1.25 times the original cap. Distances here are logical pixels; the
// formula is homogeneous, so physical DPR yields the same source region.
namespace ambient_footprint {
inline double continued(double requested,double cap) {
    if(cap<=0.)return 0.;
    if(requested<=cap)return requested;
    const double extra=.25*cap,over=requested-cap;
    return cap+extra*over/(extra+over);
}
inline double reach(double distance,double shortSide) {
    // Kernel variance is <= 1.4 * spread plus the raw-history
    // footprint. The caller adds its existing three-cell filter halo.
    return continued(.65*distance,.30*shortSide)
         + 1.4*continued(.85*distance,.35*shortSide);
}
}
