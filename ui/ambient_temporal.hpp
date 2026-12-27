#pragma once
#include <algorithm>
#include <cmath>
namespace ambient_temporal {
struct Rates { float slow,fast; };
constexpr bool preserveReadSlot(bool ready,bool present,unsigned slot,unsigned read){
    return ready&&present&&slot==read;
}
constexpr bool retireOldSpare(bool held,bool reproject,bool resume,bool formatChanged){
    return held&&(reproject||(resume&&formatChanged));
}
inline Rates rates(double seconds,bool previous){
    if(!previous)return {1.f,1.f};
    const double dt=std::clamp(seconds,.001,1.);
    // Evaluate once per newly uploaded frame, not per edge cell/fragment.
    // The small-error tail retains the accepted time constant. Large
    // changes use a faster rate and ease back into the ordinary tail.
    return {float(-std::expm1(-dt/.20)),float(-std::expm1(-dt/.14))};
}
}
